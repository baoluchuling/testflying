"""Archive and retrieve independently versioned Testflying GitHub releases."""
from __future__ import annotations

import argparse
import datetime
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
from urllib.parse import quote

from component_release import (
    component_metadata_at, guard_component, normalize_report, verify_output_binary,
)
from connector_release import version_tuple
from managed_workspace import PROJECT
from release_binary import binary_format, windows_imports
from release_catalog import report_paths


REPOSITORY = "baoluchuling/testflying"
WORKFLOW = ".github/workflows/store-release.yml"
TAG_PREFIX = {
    "center": "store-center-v",
    "store": "store-connector-v",
    "screenshot": "screenshot-connector-v",
}
ASSETS = {
    "center": {"releases/linux-amd64/store-api": "store-api-linux-amd64"},
    "screenshot": {"releases/darwin-arm64/screenshot-connector": "screenshot-connector-darwin-arm64"},
    "store": {
        "releases/linux-amd64/store-connector": "store-connector-linux-amd64",
        "releases/darwin-arm64/store-connector": "store-connector-darwin-arm64",
        "releases/windows-amd64/store-connector.exe": "store-connector-windows-amd64.exe",
    },
}
MANIFEST = "release-manifest.json"
MAC_STORE = "releases/darwin-arm64/store-connector"


def release_assets(kind, skip_macos=False):
    if skip_macos and kind != "store":
        raise ValueError("Only Store releases may omit macOS")
    return {path: name for path, name in ASSETS[kind].items()
            if not skip_macos or path != MAC_STORE}


MAX_DOWNLOAD = 64 * 1024 * 1024
MAX_MANIFEST = 1024 * 1024
STORE_ARCHIVE_MINIMUM = (0, 2, 13)


def tag_component(tag: str) -> tuple[str, str]:
    for kind, prefix in TAG_PREFIX.items():
        if tag.startswith(prefix):
            version = tag[len(prefix):]
            version_tuple(version)
            return kind, version
    raise RuntimeError("Choose an explicit center, Store Connector or Screenshot Connector release tag")


def github_read(*args: str):
    result = subprocess.check_output(["gh", *args], cwd=PROJECT, timeout=60)
    return json.loads(result)


def store_release_archives() -> dict:
    pages = github_read("api", "--paginate", "--slurp", f"repos/{REPOSITORY}/releases?per_page=100")
    archives = {}
    for release in (release for page in pages for release in page):
        tag = release["tag_name"]
        if release["draft"] or release["prerelease"] or not tag.startswith(TAG_PREFIX["store"]):
            continue
        _, version = tag_component(tag)
        if version_tuple(version) < STORE_ARCHIVE_MINIMUM:
            continue
        assets = {asset["name"]: asset.get("digest") for asset in release["assets"]}
        if MANIFEST not in assets:
            continue
        programs = {
            relative.removeprefix("releases/"): assets.get(name)
            for relative, name in release_assets("store", ASSETS["store"][MAC_STORE] not in assets).items()
        }
        if not all(isinstance(digest, str) and re.fullmatch(r"sha256:[0-9a-f]{64}", digest)
                   for digest in programs.values()):
            continue
        url = f"https://github.com/{REPOSITORY}/releases/tag/{tag}"
        archives[version] = {"tag": tag, "url": url,
                             "sha256": {name: digest[7:] for name, digest in programs.items()}}
    return archives


def release_identity(kind: str, commit: str) -> str:
    if not (
        os.environ.get("GITHUB_ACTIONS") == "true"
        and os.environ.get("GITHUB_REPOSITORY") == REPOSITORY
        and os.environ.get("GITHUB_REF") == "refs/heads/main"
        and os.environ.get("GITHUB_SHA") == commit
        and os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted"
        and subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=PROJECT, text=True).strip() == commit
    ):
        raise RuntimeError("Release builds require the GitHub-hosted runner for the exact Testflying main commit")
    metadata = guard_component(kind, report_paths())
    if metadata != component_metadata_at(kind, commit):
        raise RuntimeError("Release component inputs differ from the committed source")
    return TAG_PREFIX[kind] + metadata["version"]


def prepare(kind: str, commit: str) -> None:
    tag = release_identity(kind, commit)
    runs = github_read("run", "list", "--repo", REPOSITORY, "--workflow", "store.yml",
                       "--branch", "main", "--commit", commit,
                       "--limit", "10", "--json", "conclusion,headSha")
    if not any(run["conclusion"] == "success" and run["headSha"] == commit for run in runs):
        raise RuntimeError("The exact main commit must pass Independent Store Service CI before release")
    print(tag)


def write_manifest(kind: str, commit: str, directory: Path, objdump: str, skip_macos=False) -> None:
    tag = release_identity(kind, commit)
    root = Path(os.environ["RUNNER_TEMP"]).resolve(strict=True)
    directory = directory.absolute()
    if directory.resolve(strict=True) != directory or directory == root or not directory.is_relative_to(root):
        raise RuntimeError("Release staging must be inside the GitHub runner temporary directory")
    assets = release_assets(kind, skip_macos)
    if {file.name for file in directory.iterdir()} != set(assets.values()):
        raise RuntimeError("Release staging must contain exactly the selected component programs")
    metadata = component_metadata_at(kind, commit)
    outputs = {}
    built_at = datetime.datetime.now(datetime.timezone.utc).isoformat()
    for relative, asset in assets.items():
        binary = directory / asset
        if binary.is_symlink() or not binary.is_file() or not 0 < binary.stat().st_size <= MAX_DOWNLOAD:
            raise RuntimeError("Invalid program in release staging: " + asset)
        with binary.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        outputs[relative] = {
            **metadata, "sourceCommit": commit, "builtAt": built_at,
            "sha256": digest, "bytes": binary.stat().st_size, "format": binary_format(relative, binary),
        }
        if relative.startswith("releases/windows-amd64/"):
            outputs[relative]["importedDlls"] = windows_imports(binary, objdump)
    manifest = {"schemaVersion": 2, "tag": tag, "component": kind, "sourceCommit": commit,
                "workflowRunId": int(os.environ["GITHUB_RUN_ID"]), "outputs": outputs}
    if skip_macos:
        manifest["skipMacos"] = True
    (directory / MANIFEST).write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n")
    print(tag)


def read_verified_bundle(tag: str, commit: str, directory: Path, project: Path = PROJECT) -> tuple[dict, dict]:
    """Validate the staged programs after the caller verifies the manifest signature."""
    kind, version = tag_component(tag)
    manifest = json.loads((directory / MANIFEST).read_text())
    assets = release_assets(kind, manifest.get("skipMacos") is True)
    if (manifest.get("tag"), manifest.get("component"), manifest.get("sourceCommit")) != (tag, kind, commit):
        raise RuntimeError("Signed release manifest differs from the selected tag")
    if manifest.get("schemaVersion") != 2 or set(manifest.get("outputs", {})) != set(assets):
        raise RuntimeError("Signed release does not contain the complete component")
    outputs = normalize_report(manifest, project)["outputs"]
    paths = {}
    for relative, output in outputs.items():
        if (output["version"], output["sourceCommit"]) != (version, commit):
            raise RuntimeError("Signed program identity differs from the selected tag")
        binary = directory / assets[relative]
        verify_output_binary(relative, output, project, binary=binary)
        paths[relative] = binary
    return outputs, paths


def download_release(tag: str, directory: Path) -> tuple[dict, dict, dict]:
    kind, _ = tag_component(tag)
    release = github_read("release", "view", tag, "--repo", REPOSITORY,
                          "--json", "tagName,isDraft,isPrerelease,assets")
    if release["tagName"] != tag or release["isDraft"] or release["isPrerelease"]:
        raise RuntimeError("Choose a published formal GitHub Release")
    sizes = {asset["name"]: asset["size"] for asset in release["assets"]}
    names = {MANIFEST, *release_assets(kind, kind == "store" and ASSETS["store"][MAC_STORE] not in sizes).values()}
    if (not names <= sizes.keys() or not 0 < sizes[MANIFEST] <= MAX_MANIFEST
            or any(sizes[name] <= 0 for name in names) or sum(sizes[name] for name in names) > MAX_DOWNLOAD):
        raise RuntimeError("GitHub Release assets are incomplete or exceed the download limit")
    commit = github_read("api", f"repos/{REPOSITORY}/commits/{quote(tag, safe='')}")["sha"]
    if re.fullmatch(r"[0-9a-f]{40}", commit) is None:
        raise RuntimeError("GitHub Release tag did not resolve to an exact commit")
    directory.mkdir(mode=0o700)

    def download(assets: set[str]) -> None:
        command = ["gh", "release", "download", tag, "--repo", REPOSITORY, "--dir", str(directory)]
        for asset in sorted(assets):
            command.extend(["--pattern", asset])
        subprocess.run(command, check=True, timeout=120)
        for asset in assets:
            binary = directory / asset
            if binary.is_symlink() or not binary.is_file() or binary.stat().st_size != sizes[asset]:
                raise RuntimeError("Downloaded asset size differs from GitHub Release: " + asset)

    download({MANIFEST})
    manifest = directory / MANIFEST
    subprocess.run(["gh", "attestation", "verify", str(manifest), "--repo", REPOSITORY,
                    "--signer-workflow", f"{REPOSITORY}/{WORKFLOW}", "--source-ref", "refs/heads/main",
                    "--source-digest", commit, "--deny-self-hosted-runners"], check=True, timeout=90)
    download(names - {MANIFEST})
    outputs, paths = read_verified_bundle(tag, commit, directory)
    if {MANIFEST, *(p.name for p in paths.values())} != names:
        raise RuntimeError("GitHub assets do not match the signed platform selection")
    return outputs, paths, {"tag": tag, "sourceCommit": commit}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    actions = parser.add_subparsers(dest="action", required=True)
    for operation in ("prepare", "manifest"):
        command = actions.add_parser(operation)
        command.add_argument("component", choices=ASSETS)
        command.add_argument("commit")
        if operation == "manifest":
            command.add_argument("directory", type=Path)
            command.add_argument("--objdump", default="llvm-objdump")
            command.add_argument("--skip-macos", action="store_true")
    args = parser.parse_args()
    if args.action == "prepare":
        prepare(args.component, args.commit)
    else:
        write_manifest(args.component, args.commit, args.directory, args.objdump, args.skip_macos)
