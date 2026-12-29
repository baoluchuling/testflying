"""Offline helper tests. No ADB, emulator, device, build, or live service is used."""
import argparse
import contextlib
import importlib.util
import io
import json
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import unittest
from unittest import mock
import zlib

sys.dont_write_bytecode = True
SCRIPT = Path(__file__).resolve().with_name("android_screenshots.py")
SPEC = importlib.util.spec_from_file_location("android_screenshots", SCRIPT)
helper = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(helper)


def chunk(kind, payload):
    return struct.pack(">I", len(payload)) + kind + payload + struct.pack(">I", zlib.crc32(kind + payload) & 0xffffffff)


PNG = (helper.SIGNATURE + chunk(b"IHDR", struct.pack(">IIBBBBB", 1, 1, 8, 6, 0, 0, 0))
       + chunk(b"IDAT", zlib.compress(b"\x00\x11\x22\x33\xff")) + chunk(b"IEND", b""))


class OfflineCaptureTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.receipt = {"serial": "emulator-5556", "packageId": "app.snapflix.android",
                        "sourceSHA": "a" * 40, "version": "1.0.0", "build": "7",
                        "packageSHA256": "b" * 64, "installedAt": "2026-01-01T00:00:00+00:00"}
        self.receipt_path = self.root / "installation.json"
        self.receipt_path.write_text(json.dumps(self.receipt))
        self.args = argparse.Namespace(adb="/offline/platform-tools/adb", serial="emulator-5556",
                                       form_factor="phone", language="en", page="01-discover",
                                       package_id="app.snapflix.android", expected_size="1x1",
                                       install_evidence=str(self.receipt_path), output=str(self.root / "run"),
                                       settle_seconds=2)
        self.calls = []
        self.foreground = "app.snapflix.android"
        self.online = b"device\n"
        self.installed = True
        self.raw_png = PNG

    def fake_run(self, argv, **kwargs):
        self.calls.append(argv)
        self.assertEqual(argv[:3], [self.args.adb, "-s", self.args.serial])
        self.assertFalse(kwargs.get("shell", False))
        self.assertLessEqual(kwargs["timeout"], 40)
        command = argv[3:]
        if command == ["get-state"]:
            out = self.online
        elif command == ["shell", "pm", "path", self.args.package_id]:
            out = b"package:/data/app/offline/base.apk\n" if self.installed else b""
        elif command == ["shell", "dumpsys", "activity", "activities"]:
            out = ("mResumedActivity: ActivityRecord{abc u0 " + self.foreground + "/.MainActivity t13}\n").encode()
        elif command == ["exec-out", "screencap", "-p"]:
            out = self.raw_png
        else:
            self.fail("unexpected ADB command: " + repr(command))
        return subprocess.CompletedProcess(argv, 0, stdout=out, stderr=b"")

    @property
    def image(self):
        return Path(self.args.output) / "android/phone/en/01-discover.png"

    @property
    def sidecar(self):
        return self.image.with_suffix(".capture.json")

    def collect(self):
        with mock.patch.object(helper.subprocess, "run", side_effect=self.fake_run), \
                mock.patch.object(helper.time, "sleep") as sleep, \
                mock.patch.object(helper.time, "monotonic", side_effect=[100.0, 102.25]), \
                contextlib.redirect_stdout(io.StringIO()):
            result = helper.capture(self.args)
        sleep.assert_called_once_with(2)
        self.assertEqual(result, 0)

    def validate(self):
        with contextlib.redirect_stdout(io.StringIO()):
            code = helper.validate(argparse.Namespace(output=self.args.output))
        report = json.loads((Path(self.args.output) / "file-validation-android.json").read_text())
        return code, report

    def test_exact_binary_png_argv_receipt_binding_and_batch_validation(self):
        self.collect()
        self.assertEqual(self.image.read_bytes(), PNG)
        self.assertIn([self.args.adb, "-s", self.args.serial, "exec-out", "screencap", "-p"], self.calls)
        record = json.loads(self.sidecar.read_text())
        for key in ("serial", "sourceSHA", "version", "build", "packageId", "packageSHA256"):
            self.assertEqual(record[key], self.receipt[key])
        self.assertEqual(record["installReceipt"], self.receipt)
        self.assertEqual(record["installReceiptSHA256"], helper.digest(helper.canonical(self.receipt)))
        self.assertEqual(record["sha256"], helper.digest(PNG))
        self.assertEqual(record["settleSecondsActual"], 2.25)
        self.assertEqual(record["visualReview"], "pending")
        frozen = self.sidecar.read_bytes()
        code, report = self.validate()
        self.assertEqual(code, 0)
        self.assertEqual(report["status"], "file-checks-passed-visual-pending")
        self.assertEqual(report["visualAcceptance"], "not-performed")
        self.assertEqual(self.image.read_bytes(), PNG)
        self.assertEqual(self.sidecar.read_bytes(), frozen)

    def test_duplicate_capture_refused_without_adb_or_baseline_changes(self):
        self.collect()
        frozen = self.sidecar.read_bytes()
        with mock.patch.object(helper.subprocess, "run") as run:
            with self.assertRaisesRegex(helper.CaptureError, "already exists"):
                helper.capture(self.args)
            run.assert_not_called()
        self.assertEqual(self.image.read_bytes(), PNG)
        self.assertEqual(self.sidecar.read_bytes(), frozen)

    def test_unknown_source_sha_is_preserved_and_validated(self):
        self.receipt["sourceSHA"] = "unknown"
        self.receipt_path.write_text(json.dumps(self.receipt))
        self.collect()
        record = json.loads(self.sidecar.read_text())
        self.assertEqual(record["sourceSHA"], "unknown")
        self.assertEqual(record["installReceipt"]["sourceSHA"], "unknown")
        code, report = self.validate()
        self.assertEqual(code, 0)
        self.assertEqual(report["visualReview"], "pending")

    def test_malformed_source_sha_is_rejected_before_adb(self):
        for value in ("abc123", "g" * 40, "UNKNOWN", "unknown "):
            with self.subTest(sourceSHA=value):
                self.receipt["sourceSHA"] = value
                self.receipt_path.write_text(json.dumps(self.receipt))
                with mock.patch.object(helper.subprocess, "run") as run:
                    with self.assertRaisesRegex(helper.CaptureError, "sourceSHA"):
                        helper.capture(self.args)
                    run.assert_not_called()

    def test_wrong_receipt_package_rejected_before_adb(self):
        self.args.package_id = "app.some.other"
        with mock.patch.object(helper.subprocess, "run") as run:
            with self.assertRaisesRegex(helper.CaptureError, "receipt packageId"):
                helper.capture(self.args)
            run.assert_not_called()

    def test_wrong_receipt_serial_rejected_before_adb(self):
        self.args.serial = "emulator-9999"
        with mock.patch.object(helper.subprocess, "run") as run:
            with self.assertRaisesRegex(helper.CaptureError, "receipt serial"):
                helper.capture(self.args)
            run.assert_not_called()

    def test_wrong_foreground_rejected_without_screencap(self):
        self.foreground = "com.android.launcher"
        with self.assertRaisesRegex(helper.CaptureError, "not in the foreground"):
            self.collect()
        self.assertFalse(any("screencap" in argv for argv in self.calls))
        self.assertFalse(self.image.exists())

    def test_uninstalled_package_rejected(self):
        self.installed = False
        with self.assertRaisesRegex(helper.CaptureError, "not installed"):
            self.collect()
        self.assertFalse(self.image.exists())

    def test_offline_device_rejected(self):
        self.online = b"offline\n"
        with self.assertRaisesRegex(helper.CaptureError, "not online"):
            self.collect()
        self.assertFalse(self.image.exists())

    def test_png_altered_after_capture_fails_frozen_sha(self):
        self.collect()
        damaged = bytearray(PNG); damaged[45] ^= 1
        self.image.write_bytes(damaged)
        code, report = self.validate()
        self.assertEqual(code, 1)
        self.assertIn("frozen capture baseline", report["failures"][0]["issue"])
        self.assertEqual(self.image.read_bytes(), damaged)

    def test_changed_sidecar_sha_fails(self):
        self.collect()
        record = json.loads(self.sidecar.read_text()); record["sha256"] = "0" * 64
        self.sidecar.write_text(json.dumps(record))
        code, report = self.validate()
        self.assertEqual(code, 1)
        self.assertIn("frozen capture baseline", report["failures"][0]["issue"])

    def test_crc_detected_even_if_sidecar_sha_was_replaced(self):
        self.collect()
        damaged = bytearray(PNG); damaged[45] ^= 1
        self.image.write_bytes(damaged)
        record = json.loads(self.sidecar.read_text()); record["sha256"] = helper.digest(damaged)
        self.sidecar.write_text(json.dumps(record))
        code, report = self.validate()
        self.assertEqual(code, 1)
        self.assertIn("CRC mismatch", report["failures"][0]["issue"])

    def test_install_receipt_identity_tampering_fails(self):
        self.collect()
        record = json.loads(self.sidecar.read_text()); record["installReceipt"]["sourceSHA"] = "c" * 40
        self.sidecar.write_text(json.dumps(record))
        code, report = self.validate()
        self.assertEqual(code, 1)
        self.assertIn("receipt identity hash mismatch", report["failures"][0]["issue"])

    def test_path_traversal_rejected_before_adb(self):
        self.args.page = "../../outside"
        with mock.patch.object(helper.subprocess, "run") as run:
            with self.assertRaisesRegex(helper.CaptureError, "path component"):
                helper.capture(self.args)
            run.assert_not_called()

    def test_wait_below_two_seconds_rejected_before_adb(self):
        self.args.settle_seconds = 1.99
        with mock.patch.object(helper.subprocess, "run") as run:
            with self.assertRaisesRegex(helper.CaptureError, "at least two"):
                helper.capture(self.args)
            run.assert_not_called()

    def test_corrupt_crc_is_collected_then_fails_batch_check(self):
        damaged = bytearray(PNG); damaged[45] ^= 1
        self.raw_png = bytes(damaged)
        self.collect()
        self.assertEqual(self.image.read_bytes(), self.raw_png)
        code, report = self.validate()
        self.assertEqual(code, 1)
        self.assertIn("CRC mismatch", report["failures"][0]["issue"])

    def test_missing_adb_has_actionable_short_error(self):
        with mock.patch.object(helper.subprocess, "run", side_effect=FileNotFoundError):
            with self.assertRaisesRegex(helper.CaptureError, "platform-tools"):
                helper.capture(self.args)

    def test_cli_help_is_offline_and_successful(self):
        with mock.patch.object(helper.subprocess, "run") as run, contextlib.redirect_stdout(io.StringIO()):
            with self.assertRaises(SystemExit) as caught:
                helper.main(["--help"])
            self.assertEqual(caught.exception.code, 0)
            run.assert_not_called()


if __name__ == "__main__":
    unittest.main(verbosity=2)
