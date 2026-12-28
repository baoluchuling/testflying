"""Deploy verified center releases and stage Connector packages without upgrading nodes."""
from __future__ import annotations

import argparse
import datetime
import hashlib
import http.client
import io
import json
import os
import shlex
import ssl
import subprocess
import tarfile
import time
import urllib.parse
import zipfile

from verify_store_refactor import PROJECT, managed_root, source_hashes
from release_catalog import deployment_outputs,git_source,installer_asset_names
from github_release import download_release, store_release_archives, tag_component
from store_package_retention import DEPLOYMENT, INSTALLERS, PROGRAMS


def deployment_url(public_url: str, path: str, scheme: str = "https", web_url: str | None = None) -> str:
    public = urllib.parse.urlsplit(public_url)
    if web_url and path.startswith("/connector-setup/"):
        web = urllib.parse.urlsplit(web_url)
        if (web.scheme != "https" or web.hostname != public.hostname or web.port != 8443
                or web.username or web.password or web.path != "/testflying/" or web.query or web.fragment):
            raise RuntimeError("Unexpected management website publication")
        return web_url + path[len("/connector-setup/"):]
    return scheme + "://" + public.netloc + public.path.rstrip("/") + path


def expected_platform_screenshots(snapshot: dict) -> list[list]:
    if ["platform_screenshots_v1"] in snapshot["migrationMarkers"]:
        return snapshot["platformScreenshotBindings"]
    explicit = dict(snapshot["accountScreenshotBindings"])
    expected = []
    for store, mode, _enabled in snapshot["connectors"]:
        if mode == "screenshot":
            continue
        accounts = [row for row in snapshot["accounts"] if row[3] == store]
        first = accounts[0][4] if accounts else None
        consistent = all(row[4] == first and row[6] is None for row in accounts)
        for platform in ("ios", "android"):
            own = next((row[4] for row in accounts if row[2] == platform), None)
            selected = explicit[store] if store in explicit else first if consistent else own
            expected.append([store, platform, selected, int(store in explicit)])
    return sorted(expected)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", nargs="?", default="changed")
    parser.add_argument("--github-release", action="append", default=[], metavar="TAG")
    parser.add_argument("--verify-only", action="store_true", help="Verify GitHub assets without opening SSH")
    package_maintenance = parser.add_mutually_exclusive_group()
    package_maintenance.add_argument("--prune-store-packages", action="store_true")
    package_maintenance.add_argument("--restore-store-packages", metavar="DEPLOYMENT")
    args = parser.parse_args()
    maintenance = args.prune_store_packages or args.restore_store_packages
    if maintenance and (args.github_release or args.verify_only or args.mode != "changed"):
        parser.error("Store package maintenance is a separate operation")
    if args.github_release:
        kinds = [tag_component(tag)[0] for tag in args.github_release]
        if args.mode != "changed" or len(kinds) != len(set(kinds)):
            parser.error("Give one GitHub Release tag per component without a local deployment mode")
    elif args.verify_only:
        parser.error("--verify-only requires a GitHub Release tag")
    root = managed_root()
    documents_only = True
    integrations_only = True
    tmp = root / "tmp"
    tmp.mkdir(exist_ok=True)
    ssh = ["ssh", "-F", os.path.expanduser("~/.ssh/servers/testflying-prod/config"),
           "-o", "BatchMode=yes", "-o", "ConnectTimeout=8", "-o",
           "StrictHostKeyChecking=yes", "-o", "LogLevel=ERROR", "testflying-prod"]

    def remote(code: str, data: bytes | None = None) -> bytes:
        # A combined release can take several minutes to transmit over SSH.
        timeout = 600 if data else 90
        transport = [*ssh[:1], "-C", *ssh[1:]] if data else ssh
        result = subprocess.run(transport + ["python3 -c " + shlex.quote(code)], input=data,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=timeout)
        if result.returncode:
            raise RuntimeError("Verified deployment SSH operation failed")
        return result.stdout

    def routing_snapshot() -> dict:
        # Read-only transaction: never copy secret values into local reports.
        # Registration may update base_url during restart, so identity excludes it.
        return json.loads(remote("""
import os,json,hashlib,sqlite3,urllib.parse
env=dict(l.strip().split('=',1) for l in open('/etc/testflying-store-api/service.env') if '=' in l and not l.startswith('#'))
p=env.get('STORE_API_DATABASE','/var/lib/testflying-store-api/registry.sqlite3')
assert os.path.isabs(p) and os.path.isfile(p)
db=sqlite3.connect('file:'+urllib.parse.quote(p,safe='/')+'?mode=ro',uri=True)
db.execute('PRAGMA query_only=ON');db.execute('BEGIN')
tables={r[0] for r in db.execute("SELECT name FROM sqlite_master WHERE type='table'")}
def rows(table,columns='*',order='1'):
 return [list(r) for r in db.execute('SELECT '+columns+' FROM '+table+' ORDER BY '+order)] if table in tables else []
def digest(value):
 def encode(v):
  if isinstance(v,bytes): return {'blobHex':v.hex()}
  raise TypeError('unsupported database value')
 return hashlib.sha256(json.dumps(value,default=encode,sort_keys=True,separators=(',',':')).encode()).hexdigest()
store=rows('app_bindings','platform,bundle_identifier,connector_id','1,2')
shot=rows('screenshot_app_bindings','platform,bundle_identifier,connector_id','1,2')
accounts=rows('accounts','id,name,platform,store_connector_id,screenshot_connector_id,enabled,migration_error','1')
skill_rows=[(v,m,hashlib.sha256(b).hexdigest()) for v,m,b in db.execute('SELECT version,manifest,bundle FROM screenshot_skill_versions ORDER BY version')] if 'screenshot_skill_versions' in tables else []
out={'legacyStoreBindings':store,'legacyScreenshotBindings':shot,
 'legacyStoreSha256':digest(store),'legacyScreenshotSha256':digest(shot),
 'forwarding':rows('platform_forwarding','platform,enabled','1'),
 'connectorIdentitySha256':digest(rows('connectors','id,name,mode,enabled,nonce','1')),
 'connectors':rows('connectors','id,mode,enabled','1'),
 'integrationsSha256':digest(rows('integrations','id,name','1')),
 'integrationGrantsSha256':digest(rows('integration_connectors','integration_id,connector_id','1,2')),
 'screenshotSettingsSha256':digest(rows('screenshot_settings','id,encrypted','1')),
 'screenshotSkillSha256':digest(skill_rows),
 'screenshotSkillActive':rows('screenshot_skill_current','*','1'),
 'accountScreenshotBindings':rows('store_account_screenshot_bindings','store_connector_id,screenshot_connector_id','1'),
 'platformScreenshotBindings':rows('platform_screenshot_bindings','store_connector_id,platform,screenshot_connector_id,explicit','1,2'),
 'accountApps':rows('account_apps','account_id,bundle_identifier','1,2'),
 'accountAppDetails':rows('account_apps','account_id,bundle_identifier,name,store_app_id','1,2'),
 'accountAppSources':rows('account_apps','account_id,bundle_identifier,source','1,2') if 'source' in {r[1] for r in db.execute('PRAGMA table_info(account_apps)')} else [],
 'accountAppRemovals':rows('account_app_removals','account_id,bundle_identifier','1,2'),
 'playReportSourceSha256':digest(rows('play_report_sources','account_id,settings','1')),
 'legacyAndroidCandidates':[list(r) for r in db.execute('''SELECT a.id,b.bundle_identifier FROM app_bindings b
  JOIN accounts a ON a.platform=b.platform AND a.store_connector_id=b.connector_id
  JOIN account_bindings ab ON ab.platform=b.platform AND ab.bundle_identifier=b.bundle_identifier AND ab.account_id=a.id
  JOIN connectors c ON c.id=b.connector_id
  WHERE b.platform='android' AND ab.provisional=1 AND c.mode!='screenshot' AND a.catalog_status!='identity_changed'
    AND NOT EXISTS(SELECT 1 FROM account_app_removals r WHERE r.account_id=a.id AND r.bundle_identifier=b.bundle_identifier)
    AND NOT EXISTS(SELECT 1 FROM account_apps p JOIN accounts other ON other.id=p.account_id
      WHERE other.platform='android' AND p.bundle_identifier=b.bundle_identifier AND p.account_id!=a.id)
  ORDER BY a.id,b.bundle_identifier''')] if 'account_app_removals' in tables else [],
 'accountStates':rows('accounts','id,platform,catalog_status','1'),
 'applicationSwitches':rows('account_bindings','platform,bundle_identifier,suppressed','1,2'),
 'accounts':accounts,'migrationMarkers':rows('account_migrations','name','1'),
 'migrationIssues':rows('account_migration_issues','platform,bundle_identifier,code','1,2')}
db.rollback();db.close()
print(json.dumps(out))
"""))

    def git(*args: str) -> bytes:
        return subprocess.check_output(["git", *args], cwd=PROJECT, stderr=subprocess.DEVNULL)

    commit = git("rev-parse", "HEAD").decode().strip()
    if git("diff", "--name-only", "HEAD", "--", *source_hashes()).strip():
        raise RuntimeError("Commit the Store API source before deploying")
    if git("branch", "--show-current").decode().strip() != "main":
        raise RuntimeError("Deploy the reviewed main branch")
    pushed = subprocess.check_output(["gh", "api", "repos/baoluchuling/testflying/git/ref/heads/main",
                                      "--jq", ".object.sha"], cwd=PROJECT, text=True).strip()
    if pushed != commit:
        raise RuntimeError("Push the deployment commit first")
    previous_publication=json.loads((PROJECT/"docs/setup-deployment-verification.json").read_text())
    if args.restore_store_packages and not DEPLOYMENT.fullmatch(args.restore_store_packages):
        parser.error("Use the exact inactive deployment directory name")

    def retention_source() -> str:
        return git_source(commit, "scripts/store_package_retention.py").decode()

    def package_action(action: str, data: dict, payload: bytes | None = None) -> dict:
        code = retention_source() + "\nexecute(" + repr(action) + ",json.loads(" + repr(json.dumps(data)) + "))"
        return json.loads(remote(code, payload))

    def prune_store_packages(expected: str, center: dict) -> dict:
        marker = b"pub(crate) async fn lock_store_package_reads("
        if marker not in git_source(center["sourceCommit"], "crates/store-api/src/releases.rs"):
            return {"status": "requires_lock_supported_center"}
        healthy = json.loads(remote("""
import hashlib,json,os,subprocess
pid = int(subprocess.check_output(['systemctl','show','testflying-store-api','-p','MainPID','--value']).strip())
with open('/proc/'+str(pid)+'/exe','rb') as source:
    digest = hashlib.sha256(source.read()).hexdigest()
with open('/proc/'+str(pid)+'/environ','rb') as source:
    configured = b'STORE_API_CONNECTOR_RELEASE_ROOT=/opt/testflying-store-api/current/releases' in source.read().split(b'\\x00')
print(json.dumps({'current':os.path.basename(os.path.realpath('/opt/testflying-store-api/current')),'sha256':digest,'guarded':configured}))
"""))
        if healthy != {"current": expected, "sha256": center["sha256"], "guarded": True}:
            raise RuntimeError("Live center differs from the verified publication")
        return {"status": "checked", **package_action("prune", {"current": expected,
                                                                "archives": store_release_archives()})}

    if args.prune_store_packages:
        checked = previous_publication.get("deploymentDirectory")
        if previous_publication.get("stage") != "deployed-and-verified" or not isinstance(checked, str) or not DEPLOYMENT.fullmatch(checked):
            raise RuntimeError("Store cleanup requires a completed publication receipt")
        package_action("finish", {"current": checked})
        result = prune_store_packages(checked, previous_publication["publishedOutputs"]["releases/linux-amd64/store-api"])
        print(json.dumps(result))
        return
    if args.restore_store_packages:
        deployment = args.restore_store_packages
        origin = package_action("describe", {"deployment": deployment})
        tag = origin["tag"]
        if tag_component(tag)[0] != "store":
            raise RuntimeError("Only a registered Store Connector release can be restored")
        outputs, paths, release_origin = download_release(tag, tmp / tag)
        if {name: outputs["releases/" + name]["sha256"] for name in PROGRAMS if "releases/" + name in outputs} != origin["sha256"]:
            raise RuntimeError("Signed release programs differ from the recorded rollback origin")
        assets = {name: git_source(release_origin["sourceCommit"], "packaging/connector/" + name.rsplit("/", 1)[1])
                  for name in INSTALLERS}
        hashes = {name: hashlib.sha256(data).hexdigest() for name, data in assets.items()}
        payload = io.BytesIO()
        with tarfile.open(fileobj=payload, mode="w") as archive:
            for name in (*origin["sha256"], *INSTALLERS):
                data = paths["releases/" + name].read_bytes() if name in PROGRAMS else assets[name]
                entry = tarfile.TarInfo(name)
                entry.size = len(data)
                archive.addfile(entry, io.BytesIO(data))
        print(json.dumps(package_action("restore", {"deployment": deployment, "origin": origin,
                                                   "installerHashes": hashes}, payload.getvalue())))
        return
    github_releases=[]
    binary_paths={}
    if args.github_release:
        candidates={}
        for tag in args.github_release:
            outputs,paths,origin=download_release(tag,tmp/tag)
            candidates.update(outputs)
            binary_paths.update(paths)
            github_releases.append(origin)
        published,changed_components=deployment_outputs(
            args.mode,previous_publication,candidates=candidates,binaries=binary_paths)
        if args.verify_only:
            print(json.dumps({"githubReleases":github_releases,
                              "selectedComponents":sorted({v["component"] for v in candidates.values()}),
                              "wouldChange":sorted(changed_components),"sshOpened":False}))
            return
    else:
        verified=json.loads((PROJECT/"docs/verification.json").read_text())
        if source_hashes()!=verified["sourceHashes"]:
            raise RuntimeError("Deployment source differs from the final verified source")
        published,changed_components=deployment_outputs(args.mode,previous_publication)
    if not changed_components:
        raise RuntimeError("No newly built selected component differs from the publication")
    replace_connectors="store" in changed_components
    restart_center="center" in changed_components
    center_output=published["releases/linux-amd64/store-api"]
    store_output=published["releases/linux-amd64/store-connector"]
    screenshot_output=published["releases/darwin-arm64/screenshot-connector"]
    release_version=store_output["version"]
    release_fingerprint=store_output["sourceFingerprint"]
    release_versions={"center":center_output["version"],"store":release_version,"screenshot":screenshot_output["version"]}
    def program(relative):
        return binary_paths.get(relative,PROJECT/relative)

    api=program("releases/linux-amd64/store-api")
    expected_api=center_output["sha256"]
    worker_relative="releases/darwin-arm64/screenshot-connector"
    worker=screenshot_output if "screenshot" in changed_components else None
    center_source=lambda relative:git_source(center_output["sourceCommit"],relative)
    snapshot = json.loads(remote("""
import os,json,hashlib,subprocess
e=open('/etc/testflying-store-api/service.env','rb').read()
v=dict(l.strip().split('=',1)for l in e.decode().splitlines()if '='in l and not l.startswith('#'))
current=os.path.realpath('/opt/testflying-store-api/current')
hashes={}
for target,name in [('linux-amd64','store-connector'),('darwin-arm64','store-connector'),('windows-amd64','store-connector.exe')]:
 p=os.path.join(current,'releases',target,name)
 if target=='darwin-arm64' and not os.path.exists(p): continue
 hashes[target]=hashlib.sha256(open(p,'rb').read()).hexdigest()
worker=os.path.join(current,'releases/darwin-arm64/screenshot-connector')
print(json.dumps({'current':current,'environmentSha256':hashlib.sha256(e).hexdigest(),
 'proxySha256':hashlib.sha256(open('/etc/bugsmith/zentao-tls/nginx.conf','rb').read()).hexdigest(),
 'url':v['STORE_API_PUBLIC_URL'],'admin':v['STORE_API_ADMIN_TOKEN'],'token':v['STORE_API_TOKEN'],
 'screenshotUploadConfigured':bool(v.get('STORE_API_SCREENSHOT_UPLOAD_URL')),
 'screenshotConnectorSha256':hashlib.sha256(open(worker,'rb').read()).hexdigest() if os.path.isfile(worker) else None,
 'apiSha256':hashlib.sha256(open(os.path.join(current,'bin/store-api'),'rb').read()).hexdigest(),
 'servicePid':int(subprocess.check_output(['systemctl','show','testflying-store-api','--property=MainPID','--value']).strip()),
 'binaries':hashes,'available':int(subprocess.check_output(['df','--output=avail','-B1','/opt']).decode().splitlines()[-1])}))
"""))
    routing_before = routing_snapshot() if documents_only else None
    if snapshot["apiSha256"]!=previous_publication["apiSha256"]:
        raise RuntimeError("Running API differs from the last verified publication")
    if snapshot["screenshotConnectorSha256"]!=previous_publication["screenshotConnectorSha256"]:
        raise RuntimeError("Published Screenshot Connector differs from its last verified publication")
    if snapshot["binaries"]!=previous_publication["connectorBinarySha256"]:
        raise RuntimeError("Published Store programs differ from their last verified publication")
    if snapshot["available"]<=21474836480:
        raise RuntimeError("Server free-space reserve is insufficient")
    skip_macos = "releases/darwin-arm64/store-connector" not in published
    replacements={}
    for target in ("linux-amd64","darwin-arm64","windows-amd64"):
        name="store-connector.exe" if target.startswith("windows") else "store-connector"
        relative=f"releases/{target}/{name}"
        if target == "darwin-arm64" and skip_macos:
            continue
        output=published[relative]
        if output["sha256"]!=snapshot["binaries"].get(target):
            replacements[target]={"relative":relative,"sha256":output["sha256"],"name":name}
    source_archive = git("archive", "--format=tar", "--prefix=source/", commit + ":store-service")
    archive = io.BytesIO()
    with tarfile.open(fileobj=archive, mode="w") as output:
        with tarfile.open(fileobj=io.BytesIO(source_archive), mode="r:") as source:
            for member in source:
                if not (member.isfile() or member.isdir()) or ".." in member.name.split("/"):
                    raise RuntimeError("Unexpected committed source member")
                output.addfile(member, source.extractfile(member) if member.isfile() else None)
        for kind,node_output in (("store",store_output),("screenshot",screenshot_output)):
            source_directory="connector" if kind=="store" else "screenshot-connector"
            for name in installer_asset_names(kind):
                data=git_source(node_output["sourceCommit"],"packaging/"+source_directory+"/"+name)
                member=tarfile.TarInfo("node-assets/"+kind+"/"+name)
                member.size,member.mode=len(data),0o644
                output.addfile(member,io.BytesIO(data))
        if restart_center:
            member=tarfile.TarInfo("bin/store-api")
            member.size,member.mode=api.stat().st_size,0o755
            with api.open("rb") as stream:output.addfile(member,stream)
        if worker:
            executable = program(worker_relative)
            member = tarfile.TarInfo("bin/screenshot-connector")
            member.size, member.mode = executable.stat().st_size, 0o755
            with executable.open("rb") as stream:
                output.addfile(member, stream)
        for target, replacement in replacements.items():
            executable = program(replacement["relative"])
            member = tarfile.TarInfo("bin/connector-" + target)
            member.size, member.mode = executable.stat().st_size, 0o755
            with executable.open("rb") as stream:
                output.addfile(member, stream)
    payload = archive.getvalue()
    if len(payload) > 64 * 1024 * 1024:
        raise RuntimeError("Deployment archive exceeds the reviewed upload budget")
    release = "/opt/testflying-store-api/versions/" + commit
    if github_releases:
        digests={path:output["sha256"] for path,output in published.items()}
        release += "-gh-" + hashlib.sha256(json.dumps(digests,sort_keys=True).encode()).hexdigest()[:16]
    previous = snapshot["current"]
    if not previous.startswith("/opt/testflying-store-api/versions/") or previous == release:
        raise RuntimeError("Review the current deployment before replacing it")
    remote(retention_source() + """
import os,sys,tarfile,io,shutil,hashlib,json
final=""" + repr(release) + """
p=final+""" + repr(".staging-" + root.name) + """
old=""" + repr(previous) + """
assert os.path.realpath('/opt/testflying-store-api/current')==old
assert not os.path.lexists(final)
os.mkdir(p,493)
with open(os.path.join(p,PENDING),'x'): pass
with tarfile.open(fileobj=io.BytesIO(sys.stdin.buffer.read()),mode='r:')as t:
 for m in t.getmembers():
  assert (m.isfile()or m.isdir())and not m.name.startswith('/')and '..'not in m.name.split('/')
 t.extractall(p)
catalog=""" + repr({"store":release_versions["store"],"screenshot":release_versions["screenshot"]}) + """
copy_release_assets(Path(old)/'releases',Path(p)/'releases',catalog['store'],skip_macos=""" + repr(skip_macos) + """)
assets=os.path.join(p,'releases/installer-assets')
if os.path.exists(assets): shutil.rmtree(assets)
os.replace(os.path.join(p,'node-assets'),assets)
if not os.path.isfile(os.path.join(p,'bin/store-api')):
 shutil.copy2(os.path.join(old,'bin/store-api'),os.path.join(p,'bin/store-api'))
with open(os.path.join(p,'releases/connector-versions.json'),'w') as f: json.dump(catalog,f)
assert hashlib.sha256(open(os.path.join(p,'bin/store-api'),'rb').read()).hexdigest()==""" + repr(expected_api) + """
worker_sha=""" + repr(worker["sha256"] if worker else None) + """
if worker_sha:
 staged=os.path.join(p,'bin/screenshot-connector')
 assert hashlib.sha256(open(staged,'rb').read()).hexdigest()==worker_sha
 target=os.path.join(p,'releases/darwin-arm64')
 os.makedirs(target,exist_ok=True)
 os.replace(staged,os.path.join(target,'screenshot-connector'))
replacements=""" + repr(replacements) + """
for target,entry in replacements.items():
 staged=os.path.join(p,'bin/connector-'+target)
 assert hashlib.sha256(open(staged,'rb').read()).hexdigest()==entry['sha256']
 os.replace(staged,os.path.join(p,entry['relative']))
with publication_lock(ROOT):
 assert os.path.realpath('/opt/testflying-store-api/current')==old
 assert not os.path.lexists(final)
 os.rename(p,final)
""", payload)
    checks = []
    connections = {}
    ca = ssl.create_default_context(cafile=str(PROJECT / "deploy/testflying-prod-ca.crt"))
    gateway = previous_publication.get("webGatewayPublication", {})
    web_url = gateway.get("webUrl") if gateway.get("legacyManagementRemoved") else None

    def endpoint(path, scheme):
        target = urllib.parse.urlsplit(deployment_url(snapshot["url"], path, scheme, web_url))
        return target, (target.scheme, target.hostname, target.port)

    def request(path: str, token: str | None = None, method: str = "GET", data: dict | None = None,
                scheme: str = "https", *, setup_session: str | None = None,
                cookies: list[str] | None = None) -> tuple[int, bytes]:
        try:
            return request_once(path, token, method, data, scheme, setup_session, cookies)
        except (http.client.RemoteDisconnected, TimeoutError):
            connection = connections.pop(endpoint(path, scheme)[1], None)
            if connection is not None:
                connection.close()
            if method != "GET":
                raise
            return request_once(path, token, method, data, scheme, setup_session, cookies)

    def request_once(path: str, token: str | None, method: str, data: dict | None,
                     scheme: str, setup_session: str | None,
                     cookies: list[str] | None) -> tuple[int, bytes]:
        timeout = 180 if method == "GET" and "/installer/" in path else 45
        target, key = endpoint(path, scheme)
        if key not in connections:
            context = ssl.create_default_context() if target.port == 8443 else ca
            connections[key] = (http.client.HTTPSConnection(target.hostname, target.port, context=context, timeout=timeout)
                                if target.scheme == "https" else http.client.HTTPConnection(target.hostname, target.port, timeout=timeout))
        connection = connections[key]
        connection.timeout = timeout
        if connection.sock is not None:
            connection.sock.settimeout(timeout)
        headers = {"Content-Type": "application/json"}
        if token:
            headers["Authorization"] = "Bearer " + token
        if setup_session is not None:
            headers["X-Testflying-Setup"] = "1"
            if setup_session:
                headers["Cookie"] = setup_session
        connection.request(method, target.path + ("?" + target.query if target.query else ""), headers=headers,
                           body=None if data is None else json.dumps(data).encode())
        response = connection.getresponse()
        if cookies is not None:
            cookies.extend(value for key, value in response.getheaders() if key.lower() == "set-cookie")
        body = response.read(16 * 1024 * 1024 + 1)
        if len(body) > 16 * 1024 * 1024:
            raise RuntimeError("Deployment response budget exceeded")
        if response.will_close:
            connection.close()
            connections.pop(key)
        return response.status, body

    def check(condition: bool, label: str) -> None:
        if not condition:
            raise RuntimeError(label)
        checks.append(label)

    def select(target: str, expected: str) -> None:
        remote(retention_source() + """
import os,subprocess
p='/opt/testflying-store-api/setup-selector-""" + root.name + """'
with publication_lock(ROOT):
 current=os.path.realpath('/opt/testflying-store-api/current')
 assert current in (""" + repr(expected) + "," + repr(target) + """ )
 assert not os.path.lexists(p)
 os.symlink(""" + repr(target) + """,p)
 os.replace(p,'/opt/testflying-store-api/current')
if """ + repr(restart_center) + """ :
 subprocess.check_call(['systemctl','restart','testflying-store-api'])
""")

    changed = success = False
    report_path = PROJECT / "docs/setup-deployment-verification.json"
    try:
        status, body = request("/v1/connectors", snapshot["admin"])
        check(status == 200, "node connection inventory readable before rollout")
        previously_connected = {node["connectorId"] for node in json.loads(body)["connectors"] if node["connected"]}
        routing_baseline = []
        routing_excluded = []
        expected_legacy_android = []
        if routing_before is not None:
            node_states = {row[0]: row[1:] for row in routing_before["connectors"]}
            account_rows = {row[0]: row for row in routing_before["accounts"]}
            states = {row[0]: row[2] for row in routing_before["accountStates"]}
            switches = {(p, app): off for p, app, off in routing_before["applicationSwitches"]}
            candidates = {}
            if ["android_legacy_bindings_v1"] not in routing_before["migrationMarkers"]:
                existing_apps = {tuple(row) for row in routing_before["accountApps"]}
                for account_id, identifier in routing_before["legacyAndroidCandidates"]:
                    valid = (1 <= len(identifier) <= 180 and not identifier.startswith('.')
                             and not identifier.endswith('.') and '..' not in identifier
                             and all(c.isascii() and (c.isalnum() or c in '._-') for c in identifier))
                    if valid and (account_id, identifier) not in existing_apps:
                        expected_legacy_android.append([account_id, identifier])
            for account_id, identifier in routing_before["accountApps"] + expected_legacy_android:
                account = account_rows[account_id]
                candidates.setdefault((account[2], identifier), []).append(account)
            keys = set(candidates) | {(p, app) for p, app, _ in routing_before["legacyStoreBindings"]}
            for platform, identifier in sorted(keys):
                owners = candidates.get((platform, identifier), [])
                account = owners[0] if len(owners) == 1 else None
                error = ("app_not_found" if not owners else "account_ambiguous" if len(owners) > 1 else
                         "app_forwarding_disabled" if switches.get((platform, identifier), False) else
                         "account_disabled" if not account[5] else
                         "identity_changed" if states[account[0]] == "identity_changed" else None)
                status = 503 if error in ("app_forwarding_disabled", "account_disabled") else 409 if error in ("account_ambiguous", "identity_changed") else 404 if error else 200
                store_id, screenshot_id = (account[3], account[4]) if account else (None, None)
                store_error = error or ("connector_disabled" if not node_states.get(store_id, [None, False])[1] else None)
                shot_error = error or (("legacy_screenshot_conflict" if account and account[6] else "screenshot_app_not_found") if not screenshot_id else
                                      "screenshot_connector_disabled" if not node_states.get(screenshot_id, [None, False])[1] else None)
                routing_baseline.append({"platform": platform, "bundleIdentifier": identifier,
                    "appPath": "/v1/apps/" + urllib.parse.quote(platform, safe="") + "/" + urllib.parse.quote(identifier, safe=""),
                    "accountId": account[0] if account else None, "ownershipStatus": status, "ownershipError": error,
                    "storeConnectorId": store_id, "storeError": store_error,
                    "screenshotConnectorId": screenshot_id, "screenshotError": shot_error})
        management = "/v1/integrations"
        existing_token = None
        if integrations_only:
            status, body = request(management, snapshot["admin"])
            check(status == 200, "existing integration inventory readable before rollout")
            existing = json.loads(body)["integrations"]
            if existing:
                status, body = request(management + "/" + existing[0]["id"] + "/token", snapshot["admin"])
                check(status == 200, "existing credential retrieved for continuity check")
                existing_token = json.loads(body)["token"]
            for connection in connections.values():
                connection.close()
            connections.clear()
        changed = True
        select(release, previous)
        healthy = False
        for _ in range(20):
            try:
                if request("/health", scheme="http")[0] == 200:
                    healthy = True
                    break
            except (OSError, http.client.HTTPException):
                for connection in connections.values():
                    connection.close()
                connections.clear()
            time.sleep(0.5)
        check(healthy, "HTTP health after API-only rollout")
        check(request("/health", scheme="https")[0] == 200, "HTTPS health with certificate verification")
        if documents_only:
            status, body = request("/v1/screenshot-settings", snapshot["admin"])
            screenshot_settings = json.loads(body)
            execution = screenshot_settings.get("execution", {})
            check(status == 200 and set(execution) == {"preparationMinutes", "perImageMinutes"}
                  and type(execution["preparationMinutes"]) is int and 0 <= execution["preparationMinutes"] <= 1440
                  and type(execution["perImageMinutes"]) is int and 1 <= execution["perImageMinutes"] <= 1440,
                  "administrator can read bounded dynamic screenshot execution budget")
            status, body = request("/connector-setup/api/screenshot-settings", snapshot["admin"])
            check(status == 200 and json.loads(body) == screenshot_settings,
                  "screenshot budget mirrors HTTPS developer session route")
            check(request("/v1/screenshot-settings", snapshot["token"])[0] == 401,
                  "business credentials cannot read screenshot execution and destination settings")
            status, body = request("/v1/logs?limit=20", snapshot["admin"])
            logs = json.loads(body)
            check(status == 200 and logs["retentionDays"] == 7 and logs["storageHealthy"],
                  "seven-day persistent center log store available")
            status, body = request("/v1/logs?event=service.started&limit=1", snapshot["admin"])
            check(status == 200 and bool(json.loads(body)["entries"]),
                  "center startup and subsequent HTTP requests recorded")
            check(request("/v1/logs", snapshot["token"])[0] == 401,
                  "business credentials cannot read administrator logs")
            for asset in ("logs.mjs", "app.mjs", "accounts.mjs", "workspace.mjs", "nodes.mjs", "versions.mjs", "skills.mjs", "store-upgrades.mjs", "packager.mjs", "index.html", "style.css", "forwarding.mjs", "screenshot-settings.mjs"):
                path = "/connector-setup/" + ("" if asset == "index.html" else asset)
                status, content = request(path)
                check(status == 200 and content == center_source("crates/store-api/src/setup/"+asset),
                      "exact deployed log viewer asset " + asset)
            recovered = not previously_connected
            for _ in range(40):
                status, body = request("/v1/connectors", snapshot["admin"])
                connected = {node["connectorId"] for node in json.loads(body)["connectors"] if node["connected"]}
                if previously_connected <= connected:
                    recovered = True
                    break
                time.sleep(0.5)
            check(recovered, "previously connected nodes recovered after center restart")
            status, body = request("/v1/connectors", snapshot["admin"])
            version_response=json.loads(body)
            node_versions=version_response.get("connectors",[])
            check(version_response.get("versions")==release_versions and version_response.get("centerVersion")==release_versions["center"],
                  "center and each node kind expose their own published version")
            check(status == 200 and all(node.get("latestConnectorVersion") == release_versions["screenshot" if node.get("kind")=="screenshot" else "store"]
                  and node.get("versionStatus") in ("current", "outdated", "newer", "unknown")
                  and ((node.get("connectorVersion") is None) == (node.get("versionStatus") == "unknown"))
                  for node in node_versions),
                  "authenticated node version fields distinguish unknown old programs from published version")
            # Inspect management metadata only. Never create a production upgrade batch.
            status, body = request("/v1/store-node-upgrades", snapshot["admin"])
            upgrade_overview = json.loads(body)
            upgrade_node_fields = {"connectorId", "name", "kind", "online", "enabled", "version", "target", "supported", "reason"}
            check(status == 200 and isinstance(upgrade_overview, dict)
                  and set(upgrade_overview) == {"latestVersion", "nodes", "latestBatch"}
                  and upgrade_overview["latestVersion"] == release_versions["store"]
                  and isinstance(upgrade_overview["nodes"], list)
                  and all(isinstance(node, dict) and set(node) == upgrade_node_fields
                          and isinstance(node["connectorId"], str) and isinstance(node["name"], str)
                          and node["kind"] == "store"
                          and all(type(node[field]) is bool for field in ("online", "enabled", "supported"))
                          and all(node[field] is None or isinstance(node[field], str) for field in ("version", "target", "reason"))
                          for node in upgrade_overview["nodes"]),
                  "administrator read-only store upgrade overview exposes published version and store-only capability metadata")
            upgrade_batch = upgrade_overview["latestBatch"]
            check(upgrade_batch is None or (isinstance(upgrade_batch, dict)
                  and set(upgrade_batch) == {"batchId", "version", "createdAt", "expiresAt", "state", "nodes"}
                  and isinstance(upgrade_batch["batchId"], str) and isinstance(upgrade_batch["version"], str)
                  and all(type(upgrade_batch[field]) is int for field in ("createdAt", "expiresAt"))
                  and upgrade_batch["state"] in ("active", "completed")
                  and isinstance(upgrade_batch["nodes"], list)),
                  "administrator read-only store upgrade overview contains null or a persisted batch snapshot without triggering upgrades")
            # Never query a real Firebase account during rollout. A missing node proves
            # route/auth wiring while failing before any provider command is dispatched.
            for suffix in ("projects", "projects/firebase-probe/android-apps"):
                probe = "/v1/connectors/00000000-0000-0000-0000-000000000000/firebase/" + suffix
                check(request(probe, snapshot["token"])[0] == 401,
                      "business token cannot call Firebase administrator diagnostic " + suffix)
                status, body = request(probe, snapshot["admin"])
                check(status == 404 and json.loads(body).get("error", {}).get("code") == "connector_not_found",
                      "Firebase administrator route rejects an absent node without provider access " + suffix)
            docs = "/v1/store-management/api-docs"
            report_prefix = "/v1/store-management/apps/{platform}/{bundleIdentifier}/reports"
            direct_report_path = report_prefix + "/download"
            apple_instances_path = report_prefix + "/instances"
            report_catalog_source = center_source("crates/store-api/src/api_docs.rs")
            auto_reports = b'"automaticObjectDiscovery"' in report_catalog_source
            contract_version = "2026-12-28" if auto_reports else "2026-12-15"
            direct_reports = b'"query-and-download-store-reports"' in report_catalog_source
            apple_instances = b'"list-apple-report-instances"' in report_catalog_source
            expected_report_routes = {("GET", report_prefix), ("GET", report_prefix + "/{fileId}")}
            if direct_reports:
                expected_report_routes.add(("GET", direct_report_path))
            if apple_instances:
                expected_report_routes.add(("GET", apple_instances_path))
            report_count = len(expected_report_routes)
            store_count = 14 if b'"store-reviews/{reviewId}/reply"' in report_catalog_source else 11
            endpoint_counts = {"store": store_count, "binary": 2, "node": 2, "screenshot": 6, "account": 4, "reports": report_count, "uploads": 4}
            core_endpoint_count = sum(endpoint_counts.values()) - endpoint_counts["uploads"]
            for asset in ("start.cmd", "install.ps1", "install.sh"):
                status, content = request("/connector-setup/" + asset)
                check(status == 200 and content == git_source(store_output["sourceCommit"],"packaging/connector/"+asset),
                      "exact deployed installation asset " + asset)
            if replacements:
                status, body = request("/v1/connectors", snapshot["admin"])
                check(status == 200, "existing Connector inventory available for download verification")
                connector_id = next(node["connectorId"] for node in json.loads(body)["connectors"]
                                    if node["enabled"] and node.get("kind", "store") == "store")
                for target, replacement in replacements.items():
                    status, package = request(f"/v1/connectors/{connector_id}/installer/{target}", snapshot["admin"])
                    check(status == 200, target + " updated installation package available")
                    with zipfile.ZipFile(io.BytesIO(package)) as archive:
                        check(hashlib.sha256(archive.read(replacement["name"])).hexdigest() == replacement["sha256"],
                              target + " downloaded native installer preparation program verified")
            for scheme in ("http", "https"):
                status, body = request(docs, snapshot["token"], scheme=scheme)
                catalog = json.loads(body)
                check(status == 200 and catalog["contractVersion"] == contract_version,
                      scheme + " business-token documentation available")
                if auto_reports:
                    google = catalog["storeReports"]["google"]
                    check(google["promotion"]["downloadFormat"] == "application/zip"
                          and google["automaticObjectDiscovery"]["minimumStoreConnectorVersion"] == "0.2.27"
                          and google["sourceFields"] == ["bucket"],
                          scheme + " Google Play automatic paths and promotional ZIP documented")
                check(catalog["sync"]["multiLocaleSync"]["android"]["commitCount"] == 1
                      and catalog["sync"]["multiLocaleSync"]["minimumStoreConnectorVersion"] == "0.2.9"
                      and catalog["sync"]["multiLocaleSync"]["platforms"] == ["ios","android"]
                      and catalog["sync"]["multiLocaleSync"]["ios"]["autoSubmitForReview"] is False
                      and catalog["sync"]["multiLocaleSync"]["async"] is True,
                      scheme + " multi-language iOS and Google sync contract available")
                check(catalog["sync"]["releaseNotes"]["field"] == "metadata.releaseNotes"
                      and catalog["sync"]["releaseNotes"]["optional"] is True
                      and catalog["sync"]["releaseNotes"]["minimumStoreConnectorVersion"] == "0.2.10"
                      and catalog["sync"]["releaseNotes"]["standaloneOperationSupported"] is False
                      and "update_release_notes" not in catalog["sync"]["operations"],
                      scheme + " optional version notes are part of metadata sync")
                endpoints = catalog["endpoints"]
                check(len(endpoints) == core_endpoint_count
                      and sum(row["group"] == "store" for row in endpoints) == store_count
                      and sum(row["group"] == "binary" for row in endpoints) == 2
                      and sum(row["group"] == "node" for row in endpoints) == 2
                      and sum(row["group"] == "screenshot" for row in endpoints) == 6
                      and sum(row["group"] == "account" for row in endpoints) == 4
                      and sum(row["group"] == "reports" for row in endpoints) == report_count
                      and catalog["endpointCounts"] == endpoint_counts
                      and len(catalog["uploadEndpoints"]) == 4
                      and catalog["androidBinaryUploads"]["autoSubmitForReview"] is False
                      and catalog["androidBinaryUploads"]["releaseStatus"] == "draft",
                      scheme + " complete store, binary, node, screenshot, account and report API catalog")
                report_contract = {(row["method"], row["path"]) for row in endpoints if row["group"] == "reports"}
                check(report_contract == expected_report_routes
                      and (not direct_reports or (
                          catalog["storeReports"]["queryAndDownload"]["path"] == direct_report_path
                          and catalog["storeReports"]["queryAndDownload"]["multipleFiles"] == "application/zip"))
                      and (not apple_instances or (
                          catalog["storeReports"]["apple"]["instances"]["path"] == apple_instances_path
                          and catalog["storeReports"]["cache"]["querySeconds"] == 21600
                          and catalog["storeReports"]["cache"]["fileSeconds"] == 21600))
                      and catalog["storeReports"]["minimumStoreConnectorVersion"] == "0.2.14"
                      and catalog["storeReports"]["centerRetainsFiles"] is False,
                      scheme + " exact report query and download contract")
                diagnostics = catalog["adminDiagnostics"]
                check(diagnostics["sources"] == ["connector", "upgrade"]
                      and diagnostics["upgradeManager"]["target"] == "windows-amd64"
                      and diagnostics["upgradeManager"]["minimumStoreConnectorVersion"] == "0.2.15"
                      and diagnostics["upgradeManager"]["transport"] == "wss",
                      scheme + " administrator upgrade manager log download contract")
                account_contract = {(row["method"], row["path"]) for row in endpoints if row["group"] == "account"}
                check(account_contract == {("GET", "/v1/store-management/accounts"),
                                           ("GET", "/v1/store-management/accounts/{accountId}/apps"),
                                           ("GET", "/v1/apps/{platform}/{bundleIdentifier}/account"),
                                           ("PUT", "/v1/apps/{platform}/{bundleIdentifier}/account")}
                      and catalog["accounts"]["queryCallsProviders"] is False
                      and catalog["accounts"]["lastCatalogAtUnit"] == "unix_seconds",
                      scheme + " exact four account endpoints and cached directory contract")
                check(catalog["imageQuery"]["parameters"][1]["enum"] == ["phone", "tablet", "foldable"]
                      and "foldable" not in catalog["imageQuery"]["android"]["devices"],
                      scheme + " language and device options with platform limits")
                for format_name, relative in (("markdown", "docs/store-api.md"), ("openapi", "docs/openapi.yaml")):
                    status, content = request(docs + "?format=" + format_name, snapshot["token"], scheme=scheme)
                    check(status == 200 and content == center_source(relative),
                          scheme + " exact deployed " + format_name + " document")
                check(request(docs, scheme=scheme)[0] == 401,
                      scheme + " anonymous documentation denied")
            status, body = request(docs + "?format=html", snapshot["token"])
            check(status == 422 and json.loads(body)["error"]["code"] == "invalid_document_format",
                  "unsupported documentation format rejected")
            if existing_token:
                check(request(docs, existing_token)[0] == 200,
                      "existing HTTPS integration token can discover API documentation")
                check(request(docs, existing_token, scheme="http")[0] == 403,
                      "integration documentation access still requires HTTPS")
            after = json.loads(remote("""
import json,hashlib,os,subprocess
p=os.path.realpath('/opt/testflying-store-api/current')
sha=lambda p:hashlib.sha256(open(p,'rb').read()).hexdigest()
print(json.dumps({'current':p,'apiSha256':sha(p+'/bin/store-api'),
 'servicePid':int(subprocess.check_output(['systemctl','show','testflying-store-api','--property=MainPID','--value']).strip()),
 'environmentSha256':sha('/etc/testflying-store-api/service.env'),
 'proxySha256':sha('/etc/bugsmith/zentao-tls/nginx.conf'),
 'screenshotConnectorSha256':sha(p+'/releases/darwin-arm64/screenshot-connector'),
 'binaries':{t:sha(p+'/releases/'+t+'/'+n) for t,n in [('linux-amd64','store-connector'),('darwin-arm64','store-connector'),('windows-amd64','store-connector.exe')] if t!='darwin-arm64' or os.path.isfile(p+'/releases/'+t+'/'+n)}}))
"""))
            check(after["current"] == release and after["apiSha256"] == expected_api,
                  "verified center release selected")
            check(after["environmentSha256"] == snapshot["environmentSha256"]
                  and after["proxySha256"] == snapshot["proxySha256"],
                  "persistent service and HTTP HTTPS proxy configuration preserved")
            if not restart_center:
                check(after["servicePid"]==snapshot["servicePid"],"node-only publication preserves the running center process")
            expected_connectors = {**snapshot["binaries"],**{target:entry["sha256"] for target,entry in replacements.items()}}
            if skip_macos:
                expected_connectors.pop("darwin-arm64", None)
            check(after["binaries"] == expected_connectors
                  and after["screenshotConnectorSha256"] == (worker["sha256"] if worker else snapshot["screenshotConnectorSha256"]),
                  "store and screenshot Connector publication hashes verified")
            account_migration = None
            if routing_before is not None:
                routing_after = routing_snapshot()
                for key in ("legacyStoreBindings", "legacyScreenshotBindings", "forwarding",
                            "connectorIdentitySha256", "integrationsSha256",
                            "integrationGrantsSha256", "screenshotSettingsSha256", "screenshotSkillSha256", "screenshotSkillActive", "applicationSwitches", "accountScreenshotBindings", "accountAppRemovals", "playReportSourceSha256"):
                    check(routing_after[key] == routing_before[key], "read-only migration preserves " + key)
                check(all(row in routing_after["accounts"] for row in routing_before["accounts"]),
                      "preexisting account IDs, names, node relations and enabled states preserved")
                check(["accounts_v1"] in routing_after["migrationMarkers"],
                      "transactional account migration marker recorded")
                check(["android_manual_apps_v1"] in routing_after["migrationMarkers"],
                      "Android manual directory migration recorded")
                check(["android_legacy_bindings_v1"] in routing_after["migrationMarkers"],
                      "legacy Android directory backfill marker recorded")
                check(["platform_screenshots_v1"] in routing_after["migrationMarkers"],
                      "platform screenshot migration marker recorded")
                check(routing_after["platformScreenshotBindings"] == expected_platform_screenshots(routing_before),
                      "both platform selections retain the previous screenshot choice without changing split settings")
                check({tuple(row) for row in routing_after["accountApps"]}
                      == {tuple(row) for row in routing_before["accountApps"] + expected_legacy_android},
                      "application membership changes only by audited legacy Android additions")
                after_details = {(a, b): (name, store_id) for a, b, name, store_id in routing_after["accountAppDetails"]}
                after_source_map = {(a, b): source for a, b, source in routing_after["accountAppSources"]}
                check(all(after_details.get((a, b)) == (b, None) and after_source_map.get((a, b)) == "retained"
                          for a, b in expected_legacy_android), "restored legacy Android membership keeps exact account and identifier")
                check(all(row in routing_after["accountAppDetails"] for row in routing_before["accountAppDetails"]),
                      "preexisting application names, identifiers and store IDs preserved")
                android_ids = {row[0] for row in routing_before["accounts"] if row[2] == "android"}
                before_sources = {(a, b): source for a, b, source in routing_before["accountAppSources"]}
                after_sources = {(a, b): source for a, b, source in routing_after["accountAppSources"]}
                check(all(after_sources.get((a, b)) == (before_sources.get((a, b), "catalog") if routing_before["accountAppSources"] else "retained")
                          for a, b in routing_before["accountApps"] if a in android_ids),
                      "existing Android apps retained across future discovery")
                status, content = request("/v1/accounts", snapshot["admin"])
                check(status == 200, "administrator account migration inventory readable")
                account_inventory = json.loads(content)
                status, content = request("/v1/screenshot-skill", snapshot["admin"])
                skill_inventory = json.loads(content)
                check(status == 200 and set(skill_inventory) == {"active", "versions"}
                      and isinstance(skill_inventory["versions"], list), "administrator Skill publication inventory readable")
                status, content = request("/connector-setup/api/screenshot-skill", snapshot["admin"])
                check(status == 200 and json.loads(content) == skill_inventory, "Skill inventory mirrors HTTPS developer session route")
                check(request("/v1/screenshot-skill", snapshot["token"])[0] == 401, "business token cannot manage Skill versions")
                account_by_id = {account["id"]: account for account in account_inventory["accounts"]}
                status, content = request("/connector-setup/api/accounts", snapshot["admin"])
                check(status == 200 and json.loads(content)["accounts"] == account_inventory["accounts"],
                      "developer account inventory mirrors administrator relations")
                status, content = request("/v1/store-management/accounts", snapshot["token"])
                public_accounts = json.loads(content).get("accounts", [])
                check(status == 200 and {row["id"] for row in public_accounts} == set(account_by_id)
                      and all(set(row) == {"id", "name", "platform", "enabled", "catalogStatus", "catalogError", "lastCatalogAt"}
                              for row in public_accounts), "public cached account inventory omits node IDs and secrets")
                for account_id in account_by_id:
                    status, content = request("/v1/store-management/accounts/" + urllib.parse.quote(account_id, safe="") + "/apps", snapshot["token"])
                    rows = json.loads(content).get("apps", [])
                    check(status == 200 and all(set(row) == {"platform", "bundleIdentifier", "name", "storeAppId", "accountId", "source", "enabled", "resolutionStatus", "screenshotEnabled", "screenshotResolutionStatus"}
                                                and row["source"] in ("catalog", "manual", "retained")
                                                and isinstance(row["enabled"], bool) and isinstance(row["screenshotEnabled"], bool)
                                                and isinstance(row["screenshotResolutionStatus"], str) for row in rows),
                          "cached account app schema includes separate screenshot resolution " + account_id)
                verified_routes = []
                for route in routing_baseline:
                    status, content = request(route["appPath"] + "/account", snapshot["token"])
                    resolved_body = json.loads(content)
                    check(status == route["ownershipStatus"] and
                          (resolved_body.get("error", {}).get("code") == route["ownershipError"] if route["ownershipError"]
                           else resolved_body.get("account", {}).get("id") == route["accountId"]),
                          "directory-only ownership and application switch " + route["appPath"])
                    for suffix, error_key, id_key in [("/connector", "storeError", "storeConnectorId"),
                                                      ("/screenshot-connector", "screenshotError", "screenshotConnectorId")]:
                        status, content = request(route["appPath"] + suffix, snapshot["admin"])
                        body = json.loads(content)
                        error = route[error_key]
                        expected_status = (503 if error in ("app_forwarding_disabled", "account_disabled", "connector_disabled", "screenshot_connector_disabled")
                                           else 409 if error in ("account_ambiguous", "identity_changed", "legacy_screenshot_conflict")
                                           else 404 if error else 200)
                        actual_id = body.get("connectorId") if suffix == "/connector" else body.get("connector", {}).get("connectorId")
                        check(status == expected_status and
                              (body.get("error", {}).get("code") == error if error else actual_id == route[id_key]),
                              "exact catalog route or expected blocked result " + route["appPath"] + suffix)
                    verified_routes.append({key: value for key, value in route.items() if key != "appPath"})
                account_migration = {
                    "verificationMode": "read-only cached GET and SQLite query-only transaction",
                    "providerCalls": 0, "refreshRequests": 0, "accountsCreatedByChecks": 0, "bindingsWrittenByChecks": 0,
                    "legacyStoreBindings": routing_before["legacyStoreBindings"],
                    "legacyScreenshotBindings": routing_before["legacyScreenshotBindings"],
                    "preservedHashes": {key: routing_after[key] for key in ("legacyStoreSha256", "legacyScreenshotSha256", "connectorIdentitySha256", "integrationsSha256", "integrationGrantsSha256", "screenshotSettingsSha256")},
                    "forwarding": routing_after["forwarding"], "accountsBefore": len(routing_before["accounts"]),
                    "accountsAfter": len(routing_after["accounts"]), "migrationMarkers": routing_after["migrationMarkers"],
                    "legacyAndroidRestored": [{"accountId": a, "bundleIdentifier": b} for a, b in expected_legacy_android],
                    "migrationIssues": account_inventory["migrationIssues"],
                    "accountMigrationErrors": [{"accountId": account["id"], "code": account["migrationError"]}
                                               for account in account_by_id.values() if account["migrationError"]],
                    "platformScreenshotBindings": routing_after["platformScreenshotBindings"],
                    "verifiedOriginalRoutes": verified_routes, "unavailableOrInconsistentBeforeRollout": routing_excluded,
                }
            previous_report = json.loads(report_path.read_text())
            report = {"runId": root.name, "stage": "deployed-and-verified", "production": True,
                      "finishedAt": datetime.datetime.now(datetime.timezone.utc).isoformat(),
                      "deploymentCommit": commit, "deploymentDirectory": os.path.basename(release),
                      "binarySourceCommit": center_output["sourceCommit"],
                      "apiSha256": expected_api, "connectorBinarySha256": expected_connectors,
                      "connectorVersion": release_version, "connectorSourceFingerprint": release_fingerprint,
                      "centerVersion":release_versions["center"],"screenshotConnectorVersion":release_versions["screenshot"],
                      "componentVersions":release_versions,"publishedOutputs":published,
                      "changedComponents":sorted(changed_components),"centerRestarted":restart_center,
                      "firebaseDiagnostics": {"minimumConnectorVersion": "0.2.1", "publishedConnectorVersion": release_version,
                                              "readOnly": True, "actualFirebaseAccountsQueried": False,
                                              "automaticMembershipChanges": False},
                      "screenshotConnectorSha256": worker["sha256"] if worker else snapshot["screenshotConnectorSha256"],
                      "screenshotUploadConfigured": snapshot["screenshotUploadConfigured"],
                      "screenshotExecution": {**execution, "timingProtocol": 1, "deliveryGraceSeconds": 360,
                                              "productionScreenshotTasksCreated": 0},
                      "checks": checks, "testNodesCreated": 0, "appBindingsWritten": 0,
                      "actualStoreAccountsUsed": False,
                      "storeNodeUpgrades": {"verificationMode": "read-only administrator GET",
                                            "overviewShapeVerified": True, "upgradeRequestsCreatedByChecks": 0},
                      "apiDocumentation": {"contractVersion": contract_version, "coreEndpoints": core_endpoint_count, "uploadHelpers": 4, "formats": ["json", "markdown", "openapi"],
                                           "existingIntegrationTokenVerified": bool(existing_token)},
                      "cleanup": "See the supervisor cleanup report for this runId"}
            if account_migration is not None:
                report["accountMigration"] = account_migration
            if github_releases:
                report["githubReleases"] = github_releases
            if "storeConnectorPublication" in previous_report:
                report["storeConnectorPublication"] = previous_report["storeConnectorPublication"]
            for key in ("screenshotSkillPublication", "screenshotSkillLiveTest", "accountScreenshotBinding", "webGatewayPublication"):
                if key in previous_report:
                    report[key] = previous_report[key]
            if replacements:
                report["storeConnectorPublication"] = {"runId": root.name, "sourceCommit": commit,
                    "downloadVerified": expected_connectors, "serviceConfigPreserved": True,
                    "screenshotBinaryPreserved": worker is None, "configurationMergeSupported": True,
                    "actualStoreAccountsUsed": False}
            report_path.write_text(json.dumps(report, indent=2) + "\n")
            success = True
            try:
                selected = os.path.basename(release)
                package_action("finish", {"current": selected})
                report["storePackageRetention"] = prune_store_packages(selected, center_output)
            except (OSError, RuntimeError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
                # Publication passed. A cleanup or GitHub lookup failure must not roll it back.
                report["storePackageRetention"] = {"status": "retry_required", "error": type(error).__name__}
                print("Store package cleanup needs a separate retry", flush=True)
            report_path.write_text(json.dumps(report, indent=2) + "\n")
            return

    finally:
        if changed and not success:
            select(previous,release)



if __name__ == "__main__":
    main()
