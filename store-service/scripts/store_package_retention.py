"""Production helper for pruning or restoring Store-only deployment assets."""
import fcntl
import hashlib
import io
import json
import os
from pathlib import Path
import re
import shutil
import stat
import sys
import tarfile
import tempfile
import time
from contextlib import contextmanager

ROOT = Path("/opt/testflying-store-api")
DEPLOYMENT = re.compile(r"[0-9a-f]{40}(?:-gh-[0-9a-f]{16})?")
VERSION = re.compile(r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)")
MIN_ARCHIVED = (0, 2, 13)
PROGRAMS = (
    "linux-amd64/store-connector",
    "darwin-arm64/store-connector",
    "windows-amd64/store-connector.exe",
)
LEGACY = ("linux-arm64/store-connector", "darwin-amd64/store-connector",
          "darwin-universal/store-connector")
INSTALLERS = tuple("installer-assets/store/" + name for name in (
    "start.cmd", "start.sh", "install.cmd", "install.ps1", "install.sh", "README.md"
))
ORIGIN = "store-connector-github-release.json"
PENDING = ".store-publication-pending"
MAX_PAYLOAD = 64 * 1024 * 1024


@contextmanager
def publication_lock(base):
    deadline = time.monotonic() + 30
    fd = os.open(str(base), os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        while True:
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                break
            except BlockingIOError:
                if time.monotonic() >= deadline:
                    raise RuntimeError("Store package requests are still running")
                time.sleep(0.25)
        yield
    finally:
        os.close(fd)


def directory(path, device):
    details = path.lstat()
    if not stat.S_ISDIR(details.st_mode) or details.st_dev != device:
        raise ValueError("Unsafe deployment directory")
    return path


def deployment_releases(base, name):
    if not DEPLOYMENT.fullmatch(name):
        raise ValueError("Invalid deployment directory name")
    device = base.stat().st_dev
    versions = directory(base / "versions", device)
    deployment = directory(versions / name, device)
    return directory(deployment / "releases", device)


def package_path(root, relative, create=False):
    path = root / relative
    parent = root
    device = root.stat().st_dev
    for part in Path(relative).parts[:-1]:
        parent = parent / part
        if create:
            parent.mkdir(exist_ok=True)
        directory(parent, device)
    try:
        details = path.lstat()
    except FileNotFoundError:
        return path, False
    if not stat.S_ISREG(details.st_mode) or details.st_dev != device:
        raise ValueError("Unsafe Store package file")
    return path, True


def small_json(root, name):
    path, exists = package_path(root, name)
    if not exists:
        return None
    with path.open("rb") as stream:
        data = stream.read(16385)
    if len(data) > 16384:
        raise ValueError("Deployment metadata exceeds size limit")
    return json.loads(data)


def store_version(root):
    catalog = small_json(root, "connector-versions.json")
    if catalog is None:
        return None
    version = catalog.get("store")
    if not isinstance(version, str) or not VERSION.fullmatch(version):
        raise ValueError("Invalid Store version catalog")
    return version


def copy_release_assets(source, destination, next_store_version, skip_macos=False):
    version_changed = store_version(source) != next_store_version

    def excluded(directory, _names):
        directory = Path(directory)
        if directory == source and version_changed:
            return {ORIGIN}
        if directory == source / "darwin-universal":
            return {"screenshot-connector"}
        if directory == source / "darwin-arm64" and skip_macos:
            return {"store-connector"}
        return set()

    shutil.copytree(source, destination, symlinks=True, ignore=excluded)


def validate_origin(record, version):
    if not isinstance(record, dict):
        raise ValueError("Missing registered GitHub Release")
    tag = "store-connector-v" + version
    url = "https://github.com/baoluchuling/testflying/releases/tag/" + tag
    if record.get("tag") != tag or record.get("url") != url:
        raise ValueError("GitHub Release does not match the deployment")
    hashes = record.get("sha256", {})
    if set(hashes) not in (set(PROGRAMS), set(PROGRAMS) - {"darwin-arm64/store-connector"}) or not all(
        isinstance(value, str) and re.fullmatch(r"[0-9a-f]{64}", value) for value in hashes.values()
    ):
        raise ValueError("Incomplete GitHub program hashes")
    return record


def digest_file(path):
    digest = hashlib.sha256()
    fd = os.open(str(path), os.O_RDONLY | os.O_NOFOLLOW)
    with os.fdopen(fd, "rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def write_atomic(path, data, mode):
    fd, filename = tempfile.mkstemp(prefix=".store-release-", dir=str(path.parent))
    try:
        with os.fdopen(fd, "wb") as stream:
            stream.write(data)
            os.fchmod(stream.fileno(), mode)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(filename, path)
    finally:
        if os.path.exists(filename):
            os.unlink(filename)


def remember_origin(root, record):
    old = small_json(root, ORIGIN)
    if old is not None and old != record:
        raise ValueError("Historical Store release identity changed")
    if old is None:
        write_atomic(root / ORIGIN, json.dumps(record, sort_keys=True).encode() + b"\n", 0o644)


def installed_assets(root):
    paths = {}
    for relative in PROGRAMS + LEGACY + INSTALLERS:
        try:
            path, exists = package_path(root, relative)
        except FileNotFoundError:
            continue
        if exists:
            paths[relative] = path
    return paths


def compare_programs(paths, record):
    if any(digest_file(paths[name]) != expected for name, expected in record["sha256"].items()
           if name in paths):
        raise ValueError("Local Store program differs from the archived program")


def finish_publication(base, expected):
    with publication_lock(base):
        current = deployment_releases(base, expected)
        if (base / "current").resolve(strict=True) != current.parent:
            raise ValueError("Active deployment changed before publication verification")
        marker, exists = package_path(current.parent, PENDING)
        if exists:
            marker.unlink()
    return {}


def prune(base, expected, archives):
    with publication_lock(base):
        current = deployment_releases(base, expected)
        if (base / "current").resolve(strict=True) != current.parent:
            raise ValueError("Active deployment changed before Store package cleanup")
        if package_path(current.parent, PENDING)[1]:
            raise ValueError("Active deployment has not finished verification")
        version = store_version(current)
        record = validate_origin(archives.get(version), version)
        current_paths = installed_assets(current)
        if not (set(record["sha256"]) | set(INSTALLERS)) <= current_paths.keys():
            raise ValueError("Active Store deployment is incomplete")
        if set(PROGRAMS).intersection(current_paths) != set(record["sha256"]):
            raise ValueError("Unexpected Store platform program")
        compare_programs(current_paths, record)
        remember_origin(current, record)
        removed = 0
        retained = []
        for candidate in sorted((base / "versions").iterdir()):
            if candidate.name == expected or not DEPLOYMENT.fullmatch(candidate.name):
                continue
            try:
                root = deployment_releases(base, candidate.name)
            except FileNotFoundError:
                continue
            except ValueError:
                retained.append(candidate.name)
                continue
            try:
                if package_path(root.parent, PENDING)[1]:
                    retained.append(candidate.name)
                    continue
                paths = installed_assets(root)
                if not paths:
                    continue
                version = store_version(root)
                if version is not None and tuple(map(int, version.split("."))) >= MIN_ARCHIVED:
                    record = validate_origin(archives.get(version), version)
                    compare_programs(paths, record)
                    remember_origin(root, record)
            except (OSError, ValueError):
                retained.append(candidate.name)
                continue
            for path in paths.values():
                path.unlink()
                removed += 1
        return {"removedFiles": removed, "retainedDeployments": retained}


def describe(base, name):
    root = deployment_releases(base, name)
    version = store_version(root)
    if version is None:
        raise ValueError("Store deployment has no recorded version")
    return validate_origin(small_json(root, ORIGIN), version)


def restore(base, name, origin, installer_hashes, payload):
    if len(payload) > MAX_PAYLOAD or set(installer_hashes) != set(INSTALLERS):
        raise ValueError("Invalid Store restore inputs")
    expected = {**origin["sha256"], **installer_hashes}
    with tarfile.open(fileobj=io.BytesIO(payload), mode="r:") as archive:
        members = archive.getmembers()
        if (len(members) != len(expected) or {m.name for m in members} != set(expected)
                or any(not m.isfile() or not 0 < m.size <= MAX_PAYLOAD for m in members)):
            raise ValueError("Unexpected Store release recovery archive")
        files = {m.name: archive.extractfile(m).read() for m in members}
    if any(hashlib.sha256(data).hexdigest() != expected[name] for name, data in files.items()):
        raise ValueError("Store recovery file checksum mismatch")
    with publication_lock(base):
        root = deployment_releases(base, name)
        if root.parent == (base / "current").resolve(strict=True):
            raise ValueError("Store recovery requires an inactive deployment")
        if describe(base, name) != origin:
            raise ValueError("Store release identity changed before recovery")
        targets = {}
        for relative in files:
            path, exists = package_path(root, relative, create=True)
            if exists and digest_file(path) != expected[relative]:
                raise ValueError("Existing Store recovery file differs")
            targets[relative] = path, exists
        for relative, (path, exists) in targets.items():
            if not exists:
                write_atomic(path, files[relative], 0o755 if relative in PROGRAMS else 0o644)
    return {"restoredFiles": sum(not exists for _, exists in targets.values()), "release": origin["url"]}


def execute(action, options):
    if action == "finish":
        result = finish_publication(ROOT, options["current"])
    elif action == "prune":
        result = prune(ROOT, options["current"], options["archives"])
    elif action == "describe":
        result = describe(ROOT, options["deployment"])
    elif action == "restore":
        result = restore(ROOT, options["deployment"], options["origin"], options["installerHashes"],
                         sys.stdin.buffer.read(MAX_PAYLOAD + 1))
    else:
        raise ValueError("Unknown Store package operation")
    print(json.dumps(result))
