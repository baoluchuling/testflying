import hashlib
import io
import json
from pathlib import Path
import tarfile
import tempfile
import unittest

from store_package_retention import (
    INSTALLERS, ORIGIN, PENDING, PROGRAMS, copy_release_assets, describe, finish_publication, prune, restore,
)


class StorePackageRetentionTest(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.base = Path(self.temp.name)
        self.current = "a" * 40
        self.old = "b" * 40
        self.unarchived = "c" * 40
        self.legacy = "d" * 40
        self.active_root = self.add_deployment(self.current, "0.2.17")
        self.old_root = self.add_deployment(self.old, "0.2.16")
        self.unarchived_root = self.add_deployment(self.unarchived, "0.2.15")
        self.legacy_root = self.add_deployment(self.legacy, "0.2.12")
        (self.base / "current").symlink_to(self.active_root.parent)
        self.archives = {version: self.origin(version) for version in ("0.2.16", "0.2.17")}

    @staticmethod
    def content(name, version):
        return f"{name} for {version}".encode()

    def origin(self, version):
        tag = "store-connector-v" + version
        return {"tag": tag, "url": "https://github.com/baoluchuling/testflying/releases/tag/" + tag,
                "sha256": {name: hashlib.sha256(self.content(name, version)).hexdigest() for name in PROGRAMS}}

    def add_deployment(self, name, version):
        root = self.base / "versions" / name / "releases"
        for relative in PROGRAMS + INSTALLERS + ("darwin-arm64/screenshot-connector", "installer-assets/screenshot/install.sh"):
            path = root / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(self.content(relative, version))
        (root / "connector-versions.json").write_text(json.dumps({"store": version, "screenshot": "0.2.12"}))
        return root

    def archive_payload(self):
        installers = {}
        buffer = io.BytesIO()
        with tarfile.open(fileobj=buffer, mode="w") as archive:
            for name in PROGRAMS + INSTALLERS:
                data = self.content(name, "0.2.16")
                entry = tarfile.TarInfo(name)
                entry.size = len(data)
                archive.addfile(entry, io.BytesIO(data))
                if name in INSTALLERS:
                    installers[name] = hashlib.sha256(data).hexdigest()
        return installers, buffer.getvalue()

    def test_prune_only_obsolete_store_assets_and_record_recoverable_release(self):
        batch = self.base / "registry.sqlite3"
        batch.write_bytes(b"upgrade batch and persisted ZIP")
        result = prune(self.base, self.current, self.archives)

        self.assertEqual(result["removedFiles"], 2 * (len(PROGRAMS) + len(INSTALLERS)))
        self.assertEqual(result["retainedDeployments"], [self.unarchived])
        for name in PROGRAMS + INSTALLERS:
            self.assertTrue((self.active_root / name).is_file())
            self.assertTrue((self.unarchived_root / name).is_file())
            self.assertFalse((self.old_root / name).exists())
            self.assertFalse((self.legacy_root / name).exists())
        self.assertTrue((self.old_root / "darwin-arm64/screenshot-connector").is_file())
        self.assertTrue((self.old_root / "installer-assets/screenshot/install.sh").is_file())
        self.assertEqual(batch.read_bytes(), b"upgrade batch and persisted ZIP")
        self.assertEqual(describe(self.base, self.old), self.archives["0.2.16"])
        self.assertFalse((self.legacy_root / ORIGIN).exists())
        self.assertEqual(prune(self.base, self.current, self.archives)["removedFiles"], 0)

    def test_restore_verified_assets_into_inactive_deployment(self):
        prune(self.base, self.current, self.archives)
        hashes, payload = self.archive_payload()
        args = self.base, self.old, self.archives["0.2.16"], hashes, payload
        self.assertEqual(restore(*args)["restoredFiles"], len(PROGRAMS) + len(INSTALLERS))
        self.assertEqual(restore(*args)["restoredFiles"], 0)
        self.assertEqual((self.old_root / PROGRAMS[0]).read_bytes(), self.content(PROGRAMS[0], "0.2.16"))
        self.assertEqual((self.base / "current").resolve(), self.active_root.parent)

    def test_copy_release_assets_only_carries_origin_for_the_same_store_version(self):
        origin = self.active_root / ORIGIN
        origin.write_text(json.dumps(self.archives["0.2.17"]))
        legacy_screenshot = self.active_root / "darwin-universal/screenshot-connector"
        legacy_screenshot.parent.mkdir()
        legacy_screenshot.write_bytes(b"legacy screenshot")
        site_release = self.base / "site-release"
        store_release = self.base / "store-release"

        copy_release_assets(self.active_root, site_release, "0.2.17")
        copy_release_assets(self.active_root, store_release, "0.2.18")

        self.assertEqual((site_release / ORIGIN).read_bytes(), origin.read_bytes())
        self.assertFalse((store_release / ORIGIN).exists())
        self.assertTrue((store_release / PROGRAMS[0]).is_file())
        self.assertFalse((store_release / "darwin-universal/screenshot-connector").exists())
        self.assertTrue(legacy_screenshot.is_file())

    def test_prune_waits_for_publication_receipt_and_leaves_staged_packages(self):
        current_marker = self.active_root.parent / PENDING
        current_marker.touch()
        (self.old_root.parent / PENDING).touch()
        with self.assertRaisesRegex(ValueError, "has not finished verification"):
            prune(self.base, self.current, self.archives)
        finish_publication(self.base, self.current)
        self.assertFalse(current_marker.exists())
        result = prune(self.base, self.current, self.archives)
        self.assertIn(self.old, result["retainedDeployments"])
        self.assertTrue((self.old_root / PROGRAMS[0]).is_file())

    def test_prune_preserves_digest_mismatch_and_refuses_symlinks(self):
        (self.old_root / PROGRAMS[0]).write_bytes(b"unarchived binary")
        outside = self.base / "external"
        outside.write_bytes(b"external file")
        legacy = self.legacy_root / PROGRAMS[0]
        legacy.unlink()
        legacy.symlink_to(outside)
        result = prune(self.base, self.current, self.archives)
        self.assertEqual(result["retainedDeployments"], [self.old, self.unarchived, self.legacy])
        self.assertTrue((self.old_root / PROGRAMS[1]).is_file())
        self.assertEqual(outside.read_bytes(), b"external file")
        with self.assertRaisesRegex(ValueError, "Active deployment changed"):
            prune(self.base, self.old, self.archives)
