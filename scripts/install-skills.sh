#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
APP_EXE=""

if [[ -x "${SCRIPT_DIR}/ai-hil-debugger" ]]; then
    APP_EXE="${SCRIPT_DIR}/ai-hil-debugger"
elif [[ -x "${SCRIPT_DIR}/ai-hil-debugger-gpui" ]]; then
    APP_EXE="${SCRIPT_DIR}/ai-hil-debugger-gpui"
elif [[ -x "${SCRIPT_DIR}/../src-tauri/target/release/ai-hil-debugger-gpui" ]]; then
    APP_EXE="${SCRIPT_DIR}/../src-tauri/target/release/ai-hil-debugger-gpui"
elif command -v ai-hil-debugger-gpui >/dev/null 2>&1; then
    APP_EXE="$(command -v ai-hil-debugger-gpui)"
fi

if [[ -z "${APP_EXE}" ]]; then
    echo "[ERROR] Cannot locate ai-hil-debugger or ai-hil-debugger-gpui binary next to install-skills.sh." >&2
    exit 1
fi

echo "============================================================================"
echo "  AI-HIL Debugger — 1-Click AI Skills & Hardware MCP Installer (Zero Python)"
echo "============================================================================"
"${APP_EXE}" --install-skills "$@"
echo
echo "[SUCCESS] AI Skills & MCP registration complete. Restart your AI coding agent to activate."
