#!/usr/bin/env python3
"""Verify embedded-hil-debugger skill documentation matches MCP schemas & mirrors."""

import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DAEMON_PY = ROOT / "src-tauri" / "daemon"
DAEMON_TOOLS = DAEMON_PY / "mcp-tools.json"
BINARIES_TOOLS = ROOT / "src-tauri" / "binaries" / "mcp-tools.json"
SKILL_CANONICAL = ROOT / "skills" / "embedded-hil-debugger" / "SKILL.md"
SKILL_MIRROR = ROOT / ".agents" / "skills" / "embedded-hil-debugger" / "SKILL.md"


def main() -> int:
    sys.path.insert(0, str(DAEMON_PY))
    import daemon_entry

    daemon_catalog = json.loads(DAEMON_TOOLS.read_text(encoding="utf-8"))
    binaries_catalog = json.loads(BINARIES_TOOLS.read_text(encoding="utf-8"))
    code_tools = daemon_entry.MCP_TOOLS

    if daemon_catalog.get("tools") != code_tools:
        print("[check_skills] ERROR: src-tauri/daemon/mcp-tools.json differs from daemon_entry.MCP_TOOLS")
        return 1
    if binaries_catalog.get("tools") != code_tools:
        print("[check_skills] ERROR: src-tauri/binaries/mcp-tools.json differs from daemon_entry.MCP_TOOLS")
        return 1

    canonical_text = SKILL_CANONICAL.read_text(encoding="utf-8")
    mirror_text = SKILL_MIRROR.read_text(encoding="utf-8")
    if canonical_text != mirror_text:
        print("[check_skills] ERROR: skills/embedded-hil-debugger/SKILL.md != .agents/skills/embedded-hil-debugger/SKILL.md")
        return 1

    tool_names = [t["name"] for t in code_tools]
    missing = [name for name in tool_names if f"`{name}`" not in canonical_text]
    if missing:
        print(f"[check_skills] ERROR: Tools missing from SKILL.md: {missing}")
        return 1

    required_keywords = [
        "control_mode",
        "resource_busy",
        "set_serial_lines",
        "reconfigure_serial",
        "include_tx",
        "hil_probe",
        "hil_diagnose",
        "hil_serial",
        "hil_flash",
        "hil_svd",
        "hil_test",
        "hil_analyze",
        "hil_stream",
        "batch_read_mem",
        "send_and_expect",
    ]
    missing_kw = [kw for kw in required_keywords if kw not in canonical_text]
    if missing_kw:
        print(f"[check_skills] ERROR: Required bridge/compact guidance missing from SKILL.md: {missing_kw}")
        return 1

    print(f"[check_skills] OK ({len(tool_names)} legacy + 8 compact MCP tools documented, canonical == mirror)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
