"""Inspect the program formats accepted by the production release catalog."""
from __future__ import annotations

import re
import subprocess
from pathlib import Path


WINDOWS_DLLS = {
    "advapi32.dll", "bcrypt.dll", "bcryptprimitives.dll", "crypt32.dll", "kernel32.dll",
    "msvcrt.dll", "ntdll.dll", "ole32.dll", "secur32.dll", "shell32.dll", "user32.dll",
    "userenv.dll", "ws2_32.dll", "iphlpapi.dll", "synchronization.dll", "kernelbase.dll",
}


def windows_imports(binary: Path, objdump: str) -> list[str]:
    details = subprocess.check_output([objdump, "-p", str(binary)], text=True)
    imports = sorted(set(re.findall(r"DLL Name:\s*(\S+)", details)))
    if not imports:
        raise RuntimeError("Windows import table is empty")
    unexpected = [name for name in imports if name.lower() not in WINDOWS_DLLS
                  and not name.lower().startswith("api-ms-win-")]
    if unexpected:
        raise RuntimeError("Unexpected Windows DLL imports: " + ", ".join(unexpected))
    return imports


def binary_format(relative: str, binary: Path) -> str:
    description = subprocess.check_output(["file", "-b", str(binary)], text=True).strip()
    targets = {
        "windows-amd64": ("PE32+ executable", ("x86-64",)),
        "linux-amd64": ("ELF 64-bit", ("x86-64",)),
        "darwin-arm64": ("Mach-O 64-bit", ("executable", "arm64")),
    }
    prefix, markers = targets[Path(relative).parent.name]
    if not description.startswith(prefix) or not all(
        re.search(r"\b" + re.escape(marker) + r"\b", description) for marker in markers
    ):
        raise RuntimeError("Unexpected release architecture: " + description)
    return description
