@echo off
setlocal
cd /d "%~dp0\.."

echo ========================================================
echo     AI-HIL Embedded Debugger v1.4+ (Native GPUI Mode)
echo ========================================================
echo [INFO] v1.4 migrated from Tauri/Vite to Native Rust GPUI.
echo [INFO] Launching: cargo run --manifest-path src-tauri/Cargo.toml -p ai-hil-debugger-gpui

cargo run --manifest-path src-tauri/Cargo.toml -p ai-hil-debugger-gpui --bin ai-hil-debugger-gpui

pause
