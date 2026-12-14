"""Verify Skill merging and publication inputs without touching a live center."""
from __future__ import annotations

import base64
import copy
import hashlib
import io
import unittest
import zipfile

from managed_workspace import managed_root
from publish_screenshot_skill import assemble, canonical


def file(path: str, data: bytes, executable: bool = False) -> dict:
    return {"path": path, "data": base64.b64encode(data).decode(), "executable": executable}


def source(files: list[dict] | None = None) -> dict:
    bundle = {"schemaVersion": 1, "name": "mobile-localized-screenshots", "files": files or [
        file("SKILL.md", b"original instructions"),
        file("scripts/screenshots.py", b"original helper bytes", True),
        file("references/ios.md", b"original iOS rules"),
        file("references/android.md", b"original Android rules"),
    ]}
    return {"manifest": {"version": hashlib.sha256(canonical(bundle)).hexdigest()}, "bundle": bundle}


class SkillPublicationTests(unittest.TestCase):
    def test_duo_addition_preserves_all_other_helpers_and_execution_bits(self):
        original = source()
        before = copy.deepcopy(original)
        patches = {"SKILL.md": b"new routing", "references/iphone-duo.md": b"Duo instructions"}
        bundle, archive, expected, changed = assemble(original, original["manifest"]["version"], patches)
        self.assertEqual(original, before, "assembling a candidate must not mutate the active source")
        self.assertEqual(expected, hashlib.sha256(canonical(bundle)).hexdigest())
        self.assertEqual(changed, ["SKILL.md", "references/iphone-duo.md"])
        files = {f["path"]: f for f in bundle["files"]}
        for item in before["bundle"]["files"]:
            if item["path"] != "SKILL.md":
                self.assertEqual(files[item["path"]], item)
        with zipfile.ZipFile(io.BytesIO(archive)) as z:
            self.assertEqual(z.read("references/iphone-duo.md"), b"Duo instructions")
            self.assertEqual(z.read("scripts/screenshots.py"), b"original helper bytes")
            self.assertEqual((z.getinfo("scripts/screenshots.py").external_attr >> 16) & 0o777, 0o755)
            self.assertEqual((z.getinfo("references/iphone-duo.md").external_attr >> 16) & 0o777, 0o644)

    def test_identical_inputs_produce_identical_archive_and_version(self):
        item = source()
        patch = {"SKILL.md": b"new", "references/iphone-duo.md": b"Duo"}
        self.assertEqual(assemble(item, item["manifest"]["version"], patch),
                         assemble(item, item["manifest"]["version"], dict(reversed(list(patch.items())))))

    def test_changed_active_version_or_corrupted_source_is_rejected(self):
        item = source()
        with self.assertRaises(AssertionError):
            assemble(item, "0" * 64, {"SKILL.md": b"new"})
        digest = item["manifest"]["version"]
        item["bundle"]["files"][0]["data"] = base64.b64encode(b"tampered").decode()
        with self.assertRaises(AssertionError):
            assemble(item, digest, {"SKILL.md": b"new"})

    def test_unsafe_duplicate_or_ambiguous_file_paths_are_rejected(self):
        for names in [("../escape",), ("/escape",), ("a/../escape",), ("a\\escape",),
                      ("same", "same"), ("Same", "same")]:
            with self.subTest(names=names):
                item = source([file("SKILL.md", b"base"), *[file(n, b"test") for n in names]])
                with self.assertRaises(AssertionError):
                    assemble(item, item["manifest"]["version"], {"SKILL.md": b"new"})

    def test_out_of_scope_patch_and_oversized_skill_are_rejected(self):
        item = source()
        for patch in [{"SKILL.md": b"new", "scripts/screenshots.py": b"modified helper"},
                      {"SKILL.md": b"x" * 65537}]:
            with self.subTest(paths=list(patch)):
                with self.assertRaises(AssertionError):
                    assemble(item, item["manifest"]["version"], patch)


if __name__ == "__main__":
    managed_root()
    unittest.main()
