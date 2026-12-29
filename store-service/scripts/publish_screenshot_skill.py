"""Merge maintained Connector guidance into the active Skill without replacing its helpers."""
from __future__ import annotations

import base64
import argparse
import copy
import datetime
import hashlib
import io
import json
import os
from pathlib import Path, PurePosixPath
import re
import shlex
import subprocess
import sys
import zipfile

from verify_store_refactor import PROJECT, managed_root, source_hashes

PATCHES = ("SKILL.md", "references/connector-protocol.md", "references/store-content-review.md",
           "references/device-sizes.md", "references/iphone-duo.md")

REMOTE_PREFIX = """
import base64,hashlib,http.client,json,os,sqlite3,sys,urllib.parse
env=dict(l.strip().split('=',1) for l in open('/etc/testflying-store-api/service.env') if '=' in l and not l.startswith('#'))
db=sqlite3.connect('file:'+urllib.parse.quote(env.get('STORE_API_DATABASE','/var/lib/testflying-store-api/registry.sqlite3'),safe='/')+'?mode=ro',uri=True)
db.execute('PRAGMA query_only=ON')
def active():
 m,b=db.execute('SELECT v.manifest,v.bundle FROM screenshot_skill_versions v JOIN screenshot_skill_current c ON c.version=v.version WHERE c.id=1').fetchone()
 return {'manifest':json.loads(m),'bundle':json.loads(b)}
"""

def remote(code: str, data: bytes | None = None, *, ssh_config: Path) -> dict:
    info = ssh_config.lstat()
    assert ssh_config.is_file() and not ssh_config.is_symlink() and info.st_uid == os.getuid() and info.st_mode & 0o077 == 0
    p = subprocess.run(["ssh", "-F", str(ssh_config), "-o", "BatchMode=yes", "-o", "ConnectTimeout=8",
                        "-o", "StrictHostKeyChecking=yes", "-o", "LogLevel=ERROR",
                        "testflying-prod", "python3 -c " + shlex.quote(REMOTE_PREFIX + code)],
                       input=data, capture_output=True, timeout=90)
    if p.returncode:
        raise RuntimeError("Skill operation failed; active version must be checked before retry")
    return json.loads(p.stdout)

def canonical(bundle: dict) -> bytes:
    ordered = {"schemaVersion":bundle["schemaVersion"], "name":bundle["name"],
               "files":[{"path":f["path"],"data":f["data"],"executable":f["executable"]}
                        for f in sorted(bundle["files"], key=lambda f:f["path"])]}
    return json.dumps(ordered, separators=(",", ":"), ensure_ascii=False).encode()


def assemble(source: dict, base_version: str, patches: dict[str, bytes]) -> tuple[dict, bytes, str, list[str]]:
    assert re.fullmatch(r"[a-f0-9]{64}", base_version), "Invalid expected base version"
    assert source["manifest"]["version"] == base_version, "Active Skill changed; review the new base"
    original_bundle = source["bundle"]
    assert hashlib.sha256(canonical(original_bundle)).hexdigest() == base_version, "Base Skill hash differs"
    assert original_bundle["schemaVersion"] == 1 and original_bundle["name"] == "mobile-localized-screenshots"
    assert set(patches) <= set(PATCHES) and "SKILL.md" in patches
    bundle = copy.deepcopy(original_bundle)
    original = {f["path"]: f for f in original_bundle["files"]}
    assert len(original) == len(original_bundle["files"]), "Duplicate Skill file"
    files = dict(original)
    for path, data in patches.items():
        files[path] = {"path": path, "data": base64.b64encode(data).decode(),
                       "executable": original.get(path, {}).get("executable", False)}
    assert "SKILL.md" in files and len(files) <= 256
    folded = set()
    total = 0
    archive = io.BytesIO()
    with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED, allowZip64=False) as out:
        for path, file in sorted(files.items()):
            relative = PurePosixPath(path)
            assert path and not relative.is_absolute() and ".." not in relative.parts and str(relative) == path and "\\" not in path
            assert path.casefold() not in folded, "Case-insensitive duplicate Skill file"
            folded.add(path.casefold())
            assert type(file["executable"]) is bool
            data = base64.b64decode(file["data"], validate=True)
            assert len(data) <= (65536 if path == "SKILL.md" else 1024 * 1024)
            total += len(data)
            assert total <= 4 * 1024 * 1024
            info = zipfile.ZipInfo(path, (2026, 11, 25, 0, 0, 0))
            info.create_system = 3
            info.external_attr = (0o100755 if file["executable"] else 0o100644) << 16
            info.compress_type = zipfile.ZIP_DEFLATED
            out.writestr(info, data)
    bundle["files"] = [files[path] for path in sorted(files)]
    encoded = canonical(bundle)
    assert len(encoded) <= 8 * 1024 * 1024 and len(archive.getvalue()) <= 2 * 1024 * 1024
    expected = hashlib.sha256(encoded).hexdigest()
    changed = sorted(path for path, file in files.items() if original.get(path) != file)
    for path, file in original.items():
        if path not in patches:
            assert files[path] == file
    return bundle, archive.getvalue(), expected, changed

def main() -> None:
    root = managed_root()
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--check", action="store_true")
    mode.add_argument("--publish", action="store_true")
    parser.add_argument("--base-version", required=True, help="Exact reviewed active Skill SHA-256")
    parser.add_argument("--ssh-config", type=Path, default=Path.home()/".ssh/servers/testflying-prod/config")
    args = parser.parse_args()
    base_version = args.base_version
    baseline = source_hashes()
    source = remote("print(json.dumps(active()))", ssh_config=args.ssh_config)
    patches = {path: (PROJECT/"packaging/screenshot-skill"/path).read_bytes() for path in PATCHES}
    bundle, archive, expected, changed = assemble(source, base_version, patches)
    original = {f["path"]:dict(f) for f in bundle["files"]}
    temporary = root / "tmp" / "mobile-localized-screenshots"
    temporary.mkdir(parents=True)
    for f in bundle["files"]:
        target = temporary / f["path"]
        target.parent.mkdir(parents=True,exist_ok=True)
        target.write_bytes(base64.b64decode(f["data"],validate=True))
        target.chmod(0o700 if f["executable"] else 0o600)
    subprocess.run([sys.executable,"-B",os.path.expanduser("~/.codex/skills/.system/skill-creator/scripts/quick_validate.py"),str(temporary)],check=True)
    # Only inspect reference links; never execute scripts supplied by the active bundle.
    for path in PATCHES:
        for link in re.findall(r"\]\(([^)]+)\)",(temporary/path).read_text()):
            if link.startswith(("https://", "http://")):
                continue
            assert (temporary/path).parent.joinpath(link).is_file(), "Missing Skill reference"
    assert source_hashes() == baseline
    if args.check:
        report_path = PROJECT/"docs/verification.json"
        report = json.loads(report_path.read_text())
        report["iphoneDuoSkillPackageCheck"] = {"runId":root.name,"status":"Pass","baseVersion":base_version,
            "expectedVersion":expected,"unchangedFiles":len(original)-len(changed),"updatedFiles":changed,
            "sourceHashes":baseline,"skillValidatorPassed":True,"referencesResolved":True}
        report_path.write_text(json.dumps(report,indent=2)+"\n")
        print(json.dumps({"baseVersion":base_version,"expectedVersion":expected,"updatedFiles":changed,"validated":True}))
        return
    verification = json.loads((PROJECT/"docs/setup-deployment-verification.json").read_text())
    assert verification["stage"] == "deployed-and-verified"
    # Skill releases are independent of the workspace build. Require the exact
    # inputs and package identity validated by the Skill preflight, not an older build.
    checked = json.loads((PROJECT/"docs/verification.json").read_text())["iphoneDuoSkillPackageCheck"]
    if (checked.get("status") != "Pass" or checked.get("sourceHashes") != baseline
            or checked.get("baseVersion") != base_version or checked.get("expectedVersion") != expected
            or checked.get("updatedFiles") != changed or checked.get("skillValidatorPassed") is not True
            or checked.get("referencesResolved") is not True):
        raise RuntimeError("Run the Skill package check again for these exact inputs")
    response = remote("""
request=json.load(sys.stdin)
assert active()['manifest']['version']==request['baseVersion'], 'Active Skill changed'
listen=env.get('STORE_API_LISTEN','127.0.0.1:8200')
host,port=listen.rsplit(':',1)
assert host in ('127.0.0.1','localhost')
connection=http.client.HTTPConnection(host,int(port),timeout=45)
headers={'Authorization':'Bearer '+env['STORE_API_ADMIN_TOKEN'],'X-Forwarded-Proto':'https','Content-Type':'application/zip'}
connection.request('POST','/v1/screenshot-skill',base64.b64decode(request['zip']),headers)
reply=connection.getresponse()
body=reply.read(1024*1024)
assert reply.status==201, 'Skill publication rejected'
after=active()
assert after['manifest']['version']==request['expectedVersion'], 'Published Skill hash differs'
assert after['bundle']==request['bundle'], 'Published Skill content differs'
assert db.execute('SELECT count(*) FROM screenshot_skill_versions WHERE version=?',(request['baseVersion'],)).fetchone()[0]==1
print(json.dumps({'active':after['manifest'],'previousVersionRetained':True}))
""", json.dumps({"baseVersion":base_version,"expectedVersion":expected,"bundle":bundle,
        "zip":base64.b64encode(archive).decode()}).encode(), ssh_config=args.ssh_config)
    assert source_hashes() == baseline
    verification["screenshotSkillPublication"] = {
        "runId":root.name,"finishedAt":datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "baseVersion":base_version,"active":response["active"],
        "previousVersionRetained":response["previousVersionRetained"],
        "unchangedFiles":len(original)-len(changed),"updatedFiles":changed,
        "realScreenshotTasksCreated":False,"externalCallbacksSent":False,
    }
    (PROJECT/"docs/setup-deployment-verification.json").write_text(json.dumps(verification,ensure_ascii=False,indent=2)+"\n")
    print("Skill published and exact content verified: "+expected,flush=True)

if __name__ == "__main__":
    main()
