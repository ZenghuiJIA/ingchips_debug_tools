"""Validate GPUI portable archive integrity (Windows .zip / Linux .tar.gz), SHA-256 sidecar, and bundled binaries."""
from __future__ import annotations
import hashlib
import re
import sys
import tarfile
import zipfile
from pathlib import Path

archive = Path(sys.argv[1]).resolve()
root = Path(__file__).resolve().parents[1]

sha_sidecar = archive.with_name(archive.name + ".sha256")
if sha_sidecar.is_file():
    expected_hash = sha_sidecar.read_text(encoding="utf-8").strip().split()[0].lower()
    actual_hash = hashlib.sha256(archive.read_bytes()).hexdigest().lower()
    assert actual_hash == expected_hash, f"Archive SHA-256 mismatch: {actual_hash} != {expected_hash}"

if archive.suffix.lower() == ".zip":
    with zipfile.ZipFile(archive) as package:
        assert package.testzip() is None, "ZIP CRC validation failed"
        names = set(package.namelist())
    required_entries = [
        "AI-HIL-Debugger.exe",
        "bin/hil-native.exe",
        "bin/hil-protocol.exe",
        "bin/hil-python-worker.exe",
        "bin/mcp-tools.json",
        "bin/mcp-tools-compact.json",
        "mcp/README.md",
        "skills/embedded-hil-debugger/SKILL.md",
        "install-skills.cmd",
    ]
    kind = "ZIP"
elif archive.name.endswith(".tar.gz") or archive.suffix.lower() == ".tgz":
    with tarfile.open(archive, "r:gz") as tf:
        names = set(tf.getnames())
    required_entries = [
        "ai-hil-debugger",
        "bin/hil-native",
        "bin/hil-protocol",
        "bin/hil-python-worker",
        "bin/mcp-tools.json",
        "bin/mcp-tools-compact.json",
        "mcp/README.md",
        "skills/embedded-hil-debugger/SKILL.md",
        "install-skills.sh",
    ]
    kind = "TAR.GZ"
else:
    raise SystemExit(f"Unsupported archive format: {archive.name}")

for entry in required_entries:
    matched = any(n == entry or n.endswith("/" + entry) for n in names)
    assert matched, f"Missing required release entry: {entry}"

# Verify version consistency against gpui-app/Cargo.toml
cargo_text = (root / "src-tauri/gpui-app/Cargo.toml").read_text(encoding="utf-8")
m = re.search(r'^version\s*=\s*"([^"]+)"\s*$', cargo_text, re.MULTILINE)
assert m, "Cannot parse version from src-tauri/gpui-app/Cargo.toml"
version = m.group(1)
assert version in archive.name, f"Archive filename {archive.name} does not match Cargo.toml version {version}"

print(f"PASS {archive.name}: {kind} integrity, required GPUI & MCP sidecar binaries ({len(names)} entries), v{version}")
