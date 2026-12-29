#!/usr/bin/env python3
"""Collect Android's unmodified PNG bytes, then validate the collected batch.

Navigation, language setup, fresh installation and visual review belong to the
operator. This helper never performs those actions or claims visual acceptance.
Only Python's standard library is required; Pillow decoding is optional.
"""
from __future__ import annotations

import argparse
import datetime as dt
import hashlib
import json
import re
import struct
import subprocess
import sys
import time
import zlib
from pathlib import Path


SIGNATURE = b"\x89PNG\r\n\x1a\n"
SHA40 = re.compile(r"[0-9a-fA-F]{40}\Z")
SHA64 = re.compile(r"[0-9a-fA-F]{64}\Z")
PACKAGE = re.compile(r"[A-Za-z_][A-Za-z0-9_]*(?:\.[A-Za-z_][A-Za-z0-9_]*)+\Z")
COMPONENT = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,127}\Z")
MAX_PNG_BYTES = 256 * 1024 * 1024


class CaptureError(ValueError):
    pass


def require(condition, message):
    if not condition:
        raise CaptureError(message)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def canonical(data):
    return json.dumps(data, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode("utf-8")


def utc_now():
    return dt.datetime.now(dt.timezone.utc).isoformat()


def timestamp(value):
    require(isinstance(value, str), "installedAt/capturedAt must be an ISO 8601 string with timezone")
    try:
        parsed = dt.datetime.fromisoformat(value.replace("Z", "+00:00"))
    except ValueError:
        raise CaptureError("invalid ISO 8601 timestamp") from None
    require(parsed.tzinfo is not None, "timestamp timezone is required")
    return parsed.timestamp()


def safe_component(value, label):
    require(isinstance(value, str) and COMPONENT.fullmatch(value) is not None
            and value not in (".", ".."), f"invalid {label} path component")
    return value


def validate_receipt(value):
    require(isinstance(value, dict), "installation receipt must be a JSON object")
    keys = ("serial", "packageId", "sourceSHA", "version", "build", "packageSHA256", "installedAt")
    for key in keys:
        require(isinstance(value.get(key), str) and value[key].strip(), f"receipt requires string {key}")
    require(not any(ord(c) < 32 for c in value["serial"]), "invalid receipt serial")
    require(PACKAGE.fullmatch(value["packageId"]) is not None, "invalid receipt packageId")
    require(value["sourceSHA"] == "unknown" or SHA40.fullmatch(value["sourceSHA"]) is not None,
            "receipt sourceSHA must be a full 40-digit Git SHA or literal 'unknown'")
    require(SHA64.fullmatch(value["packageSHA256"]) is not None, "receipt packageSHA256 must be SHA256")
    timestamp(value["installedAt"])
    # Freeze only the identity fields, never arbitrary receipt content or secrets.
    return {key: value[key] for key in keys}


def load_json(path):
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        raise CaptureError(f"cannot read valid JSON: {path.name}") from None


def png_header(raw):
    require(len(raw) >= 33 and raw[:8] == SIGNATURE, "not a complete PNG header")
    require(raw[8:16] == b"\x00\x00\x00\rIHDR", "PNG must start with IHDR")
    width, height = struct.unpack(">II", raw[16:24])
    require(0 < width <= 100000 and 0 < height <= 100000
            and width * height <= 100000000, "invalid or excessive PNG dimensions")
    return [width, height]


def png_crc(raw):
    dimensions = png_header(raw)
    offset = 8
    saw_idat = False
    saw_ihdr = False
    while offset < len(raw):
        require(offset + 12 <= len(raw), "truncated PNG chunk")
        length, kind = struct.unpack(">I4s", raw[offset:offset + 8])
        require(length <= MAX_PNG_BYTES and offset + 12 + length <= len(raw), "truncated or excessive PNG chunk")
        payload = raw[offset + 8:offset + 8 + length]
        crc = struct.unpack(">I", raw[offset + 8 + length:offset + 12 + length])[0]
        require(zlib.crc32(kind + payload) & 0xffffffff == crc, "PNG chunk CRC mismatch")
        if kind == b"IHDR":
            require(not saw_ihdr and offset == 8 and length == 13, "invalid/duplicate IHDR")
            saw_ihdr = True
        elif kind == b"IDAT":
            saw_idat = True
        offset += length + 12
        if kind == b"IEND":
            require(length == 0 and saw_idat and offset == len(raw), "invalid IEND or trailing PNG data")
            return dimensions
    raise CaptureError("PNG is missing IEND")


def contained(root, path):
    try:
        path.resolve().relative_to(root.resolve())
    except ValueError:
        raise CaptureError("output path escapes run root") from None
    return path


def adb(args, *command):
    try:
        result = subprocess.run([args.adb, "-s", args.serial, *command],
                                capture_output=True, timeout=40, check=False)
    except subprocess.TimeoutExpired:
        raise CaptureError("ADB command timed out") from None
    except FileNotFoundError:
        raise CaptureError("ADB executable is missing; install Android platform-tools or provide its real path with --adb") from None
    except PermissionError:
        raise CaptureError("ADB executable is not executable; fix its execute permission or provide a usable --adb path") from None
    except OSError:
        raise CaptureError("cannot execute requested ADB binary; check platform-tools compatibility") from None
    # Avoid dumping device logs, raw UI, paths, or diagnostic stderr.
    require(result.returncode == 0, "ADB command failed: " + " ".join(command[:2]))
    return result.stdout


def foreground_package(raw):
    text = raw.decode("utf-8", errors="replace")
    for marker in ("topResumedActivity", "mResumedActivity", "ResumedActivity"):
        matches = re.findall(r"\b" + marker + r"[^\n]*?\b([A-Za-z_][A-Za-z0-9_.]*)/", text)
        if matches:
            return matches[-1]
    raise CaptureError("cannot identify a resumed foreground activity")


def capture(args):
    require(2 <= args.settle_seconds <= 120, "settle-seconds must be between 2 and 120; every capture requires at least two extra seconds")
    safe_component(args.language, "language")
    safe_component(args.page, "page")
    require(args.serial.strip() == args.serial and args.serial
            and not any(ord(c) < 32 for c in args.serial), "explicit valid serial is required")
    require(PACKAGE.fullmatch(args.package_id) is not None, "invalid package ID")
    size = re.fullmatch(r"([1-9][0-9]*)[xX]([1-9][0-9]*)", args.expected_size)
    require(size is not None, "expected size must be WIDTHxHEIGHT")
    expected = [int(size[1]), int(size[2])]
    receipt = validate_receipt(load_json(Path(args.install_evidence)))
    require(receipt["serial"] == args.serial, "receipt serial differs from requested serial")
    require(receipt["packageId"] == args.package_id, "receipt packageId differs from requested package")
    require(timestamp(receipt["installedAt"]) <= dt.datetime.now(dt.timezone.utc).timestamp(), "installation receipt is dated in the future")
    root = Path(args.output).expanduser().resolve()
    image = contained(root, root / "android" / args.form_factor / args.language / (args.page + ".png"))
    sidecar = image.with_suffix(".capture.json")
    require(not image.exists() and not sidecar.exists() and not image.is_symlink()
            and not sidecar.is_symlink(), "capture target already exists; original and baseline will not be overwritten")
    require(adb(args, "get-state").strip() == b"device", "requested device is not online")
    installed = adb(args, "shell", "pm", "path", args.package_id)
    require(any(line.startswith(b"package:") for line in installed.splitlines()), "requested package is not installed")
    foreground = foreground_package(adb(args, "shell", "dumpsys", "activity", "activities"))
    require(foreground == args.package_id, "requested package is not in the foreground")
    settled_at = time.monotonic()
    time.sleep(args.settle_seconds)
    actual_settle_seconds = time.monotonic() - settled_at
    require(actual_settle_seconds >= args.settle_seconds, "extra settling wait did not complete; capture was not taken")
    raw = adb(args, "exec-out", "screencap", "-p")
    require(len(raw) <= MAX_PNG_BYTES, "PNG exceeds capture size limit")
    dimensions = png_header(raw)  # CRC/full decode belong to batch validation.
    require(dimensions == expected, "native PNG dimensions differ from explicit expected size")
    record = {
        "schemaVersion": 1, "platform": "android", "formFactor": args.form_factor,
        "language": args.language, "languageEvidence": "operator-declared; helper does not change or verify system language",
        "page": args.page, "path": image.relative_to(root).as_posix(),
        "serial": args.serial, "packageId": args.package_id,
        "sourceSHA": receipt["sourceSHA"], "version": receipt["version"], "build": receipt["build"],
        "packageSHA256": receipt["packageSHA256"], "capturedAt": utc_now(),
        "expectedDimensions": expected, "nativeDimensions": dimensions,
        "sha256": digest(raw), "status": "collected", "visualReview": "pending",
        "installReceipt": receipt, "installReceiptSHA256": digest(canonical(receipt)),
        "collectionChecks": {"deviceOnline": True, "packageInstalled": True, "foregroundPackage": foreground},
        "automatedBatchValidation": "pending", "pixelHandling": "unmodified adb exec-out screencap -p bytes",
        "settleSecondsRequested": args.settle_seconds, "settleSecondsActual": actual_settle_seconds,
    }
    image.parent.mkdir(parents=True, exist_ok=True)
    contained(root, image)
    # Exclusive creation protects originals and the comparison baseline. A write
    # failure preserves any bytes already written for diagnosis; batch validation
    # rejects incomplete/orphaned files. Never silently erase the sole capture.
    with image.open("xb") as stream:
        stream.write(raw)
    with sidecar.open("x", encoding="utf-8") as stream:
        json.dump(record, stream, indent=2, ensure_ascii=False)
        stream.write("\n")
    print(json.dumps({"status": "collected", "path": record["path"], "visualReview": "pending"}))
    return 0


def validate_record(root, sidecar):
    contained(root, sidecar)
    require(not sidecar.is_symlink(), "capture baseline must not be a symlink")
    record = load_json(sidecar)
    require(isinstance(record, dict) and record.get("schemaVersion") == 1, "unsupported capture record")
    relative = sidecar.relative_to(root)
    require(len(relative.parts) == 4 and relative.parts[0] == "android"
            and relative.parts[1] in ("phone", "tablet") and relative.name.endswith(".capture.json"), "invalid capture sidecar location")
    form, language = relative.parts[1:3]
    page = relative.name[:-len(".capture.json")]
    safe_component(language, "language"); safe_component(page, "page")
    image = contained(root, sidecar.with_name(page + ".png"))
    require(not image.is_symlink() and image.is_file(), "original PNG missing or is a symlink")
    require(record.get("platform") == "android" and record.get("formFactor") == form
            and record.get("language") == language and record.get("page") == page,
            "capture identity differs from its directory/page")
    require(record.get("path") == image.relative_to(root).as_posix(), "PNG path differs from frozen capture record")
    require(record.get("status") == "collected" and record.get("visualReview") == "pending", "invalid collection/visual review state")
    require(isinstance(record.get("settleSecondsRequested"), (float, int))
            and 2 <= record["settleSecondsRequested"] <= 120
            and isinstance(record.get("settleSecondsActual"), (float, int))
            and record["settleSecondsActual"] >= record["settleSecondsRequested"], "missing or insufficient pre-capture settling evidence")
    receipt = validate_receipt(record.get("installReceipt"))
    require(record.get("installReceiptSHA256") == digest(canonical(receipt)), "installation receipt identity hash mismatch")
    for field in ("serial", "packageId", "sourceSHA", "version", "build", "packageSHA256"):
        require(record.get(field) == receipt[field], f"capture/installation {field} mismatch")
    require(timestamp(record.get("capturedAt")) >= timestamp(receipt["installedAt"]), "capture predates installation")
    checks = record.get("collectionChecks", {})
    require(checks.get("deviceOnline") is True and checks.get("packageInstalled") is True
            and checks.get("foregroundPackage") == receipt["packageId"], "missing online/install/foreground evidence")
    require(image.stat().st_size <= MAX_PNG_BYTES, "PNG exceeds validation size limit")
    raw = image.read_bytes()
    require(isinstance(record.get("sha256"), str) and SHA64.fullmatch(record["sha256"]) is not None
            and digest(raw) == record["sha256"], "PNG SHA differs from frozen capture baseline")
    dimensions = png_crc(raw)
    require(dimensions == record.get("nativeDimensions") == record.get("expectedDimensions"), "PNG dimensions differ from frozen expected/captured dimensions")
    decoding = "not-run: Pillow unavailable; signature/chunk CRC/dimensions/SHA checked"
    try:
        from PIL import Image
    except ImportError:
        pass
    else:
        try:
            with Image.open(image) as opened:
                require(opened.format == "PNG", "Pillow did not identify PNG")
                opened.verify()
            with Image.open(image) as opened:
                opened.load()
        except Exception:
            raise CaptureError("Pillow PNG decode failed") from None
        decoding = "passed: Pillow verify and full pixel decode"
    return {"path": record["path"], "status": "file-checks-passed", "sha256": record["sha256"],
            "nativeDimensions": dimensions, "decode": decoding, "visualReview": "pending"}


def validate(args):
    root = Path(args.output).expanduser().resolve()
    require(root.is_dir(), "run output directory does not exist")
    android = contained(root, root / "android")
    require(android.is_dir(), "no Android capture directory")
    sidecars = sorted(android.rglob("*.capture.json"))
    records, failures = [], []
    for sidecar in sidecars:
        label = sidecar.relative_to(root).as_posix()
        try:
            row = validate_record(root, sidecar)
            records.append(row)
        except (CaptureError, OSError, ValueError, TypeError, KeyError, AttributeError) as exc:
            reason = str(exc) if isinstance(exc, CaptureError) else "cannot read capture or malformed record"
            failures.append({"path": label, "issue": reason})
    for image in sorted(android.rglob("*.png")):
        label = image.relative_to(root).as_posix()
        sidecar = image.with_suffix(".capture.json")
        if not sidecar.is_file():
            failures.append({"path": label, "issue": "original PNG lacks a frozen capture sidecar"})
    if not sidecars:
        failures.append({"path": "android", "issue": "no capture sidecars found"})
    report = {"schemaVersion": 1, "validatedAt": utc_now(),
              "status": "failed" if failures else "file-checks-passed-visual-pending",
              "captureCount": len(sidecars), "fileChecksPassed": len(records),
              "visualReview": "pending", "visualAcceptance": "not-performed",
              "scope": "existing Android captures only; does not prove requested matrix completeness or fresh install on a real device",
              "records": records, "failures": failures}
    path = contained(root, root / "file-validation-android.json")
    require(not path.is_symlink(), "validation report must not be a symlink")
    path.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(json.dumps({"status": report["status"], "captureCount": len(sidecars),
                      "fileChecksPassed": len(records), "failures": len(failures), "visualReview": "pending"}))
    return 1 if failures else 0


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    collect = commands.add_parser("capture", help="capture an already navigated, ready native page")
    collect.add_argument("--adb", required=True, help="explicit adb executable path")
    collect.add_argument("--serial", required=True)
    collect.add_argument("--form-factor", choices=("phone", "tablet"), required=True)
    collect.add_argument("--language", required=True, help="operator-confirmed language code; no automatic language switching")
    collect.add_argument("--page", required=True)
    collect.add_argument("--package-id", required=True)
    collect.add_argument("--expected-size", required=True, metavar="WIDTHxHEIGHT")
    collect.add_argument("--install-evidence", required=True, metavar="RECEIPT_JSON")
    collect.add_argument("--settle-seconds", type=float, default=2, help="extra wait immediately before screencap, after operator-confirmed ready (2..120, default 2)")
    collect.add_argument("--output", required=True, metavar="RUNROOT")
    collect.set_defaults(action=capture)
    batch = commands.add_parser("validate", help="batch file validation; visual review remains pending")
    batch.add_argument("--output", required=True, metavar="RUNROOT")
    batch.set_defaults(action=validate)
    args = parser.parse_args(argv)
    try:
        return args.action(args)
    except (CaptureError, OSError) as exc:
        print("error: " + (str(exc) if isinstance(exc, CaptureError) else "file operation failed"), file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
