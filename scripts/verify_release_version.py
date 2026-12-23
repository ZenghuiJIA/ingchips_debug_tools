"""Validate that a release tag, GPUI workspace metadata, and functional release notes agree."""
from __future__ import annotations
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def check_toml_version(relative: str, expected: str) -> None:
    text = (ROOT / relative).read_text(encoding="utf-8")
    if not re.search(rf'^version\s*=\s*"{re.escape(expected)}"\s*$', text, re.MULTILINE):
        raise SystemExit(f"{relative} does not contain version = \"{expected}\"")


def main() -> int:
    if len(sys.argv) != 2:
        raise SystemExit("usage: verify_release_version.py vX.Y.Z[-rc.N]")
    tag = sys.argv[1]
    m_tag = re.fullmatch(r"v(\d+\.\d+\.\d+)(?:-[0-9A-Za-z.]+)?", tag)
    if not m_tag:
        raise SystemExit(f"Invalid release tag: {tag!r}; expected vX.Y.Z or vX.Y.Z-rc.N")
    # WiX MSI / NSIS require numeric Major.Minor.Patch (no -rc suffix) in Cargo.toml & Packager.toml
    version = m_tag.group(1)

    for relative in (
        "src-tauri/gpui-app/Cargo.toml",
        "src-tauri/gpui-app/Packager.toml",
        "src-tauri/desktop-core/Cargo.toml",
        "src-tauri/runtime/Cargo.toml",
        "src-tauri/debug-core/Cargo.toml",
    ):
        check_toml_version(relative, version)

    cargo_lock = (ROOT / "src-tauri/Cargo.lock").read_text(encoding="utf-8")
    for pkg_name in ("ai-hil-debugger-gpui", "hil-desktop-core", "hil-runtime", "hil-debug-core"):
        m = re.search(rf'\[\[package\]\]\s+name = "{re.escape(pkg_name)}"\s+version = "([^"]+)"', cargo_lock)
        if not m or m.group(1) != version:
            raise SystemExit(f"Cargo.lock {pkg_name} version {m.group(1) if m else None} != {version}")

    daemon_text = (ROOT / "src-tauri/daemon/daemon_entry.py").read_text(encoding="utf-8")
    m_daemon = re.search(
        r'^MCP_SERVER_VERSION\s*=\s*(?:os\.environ\.get\(\s*"MCP_SERVER_VERSION"\s*,\s*"([^"]+)"\s*\)|"([^"]+)")',
        daemon_text,
        re.MULTILINE,
    )
    daemon_ver = (m_daemon.group(1) or m_daemon.group(2)) if m_daemon else None
    if daemon_ver != version:
        raise SystemExit(f"daemon_entry.py MCP_SERVER_VERSION {daemon_ver} != {version}")

    notes = ROOT / "docs" / f"RELEASE_NOTES_{tag}.md"
    if not notes.is_file():
        raise SystemExit(f"Missing functional release notes: {notes}")
    content = notes.read_text(encoding="utf-8")
    if not re.search(rf'^# .*{re.escape(tag)}', content, re.MULTILINE):
        raise SystemExit(f"Release notes title does not name {tag}")
    forbidden = ("## 验证边界", "## Validation boundary", "未上板", "未进行真实")
    if any(marker in content for marker in forbidden):
        raise SystemExit("Release notes must contain functional updates only; move validation limits to audit docs")
    print(f"PASS release metadata and functional notes: {tag}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
