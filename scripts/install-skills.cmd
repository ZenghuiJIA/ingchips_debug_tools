@echo off
setlocal EnableExtensions
chcp 65001 >nul 2>&1

set "SCRIPT_DIR=%~dp0"
set "APP_EXE="

if exist "%SCRIPT_DIR%AI-HIL-Debugger.exe" (
    set "APP_EXE=%SCRIPT_DIR%AI-HIL-Debugger.exe"
) else if exist "%SCRIPT_DIR%ai-hil-debugger-gpui.exe" (
    set "APP_EXE=%SCRIPT_DIR%ai-hil-debugger-gpui.exe"
) else if exist "%SCRIPT_DIR%..\src-tauri\target\release\ai-hil-debugger-gpui.exe" (
    set "APP_EXE=%SCRIPT_DIR%..\src-tauri\target\release\ai-hil-debugger-gpui.exe"
)

if not defined APP_EXE (
    echo [ERROR] 未找到 AI-HIL-Debugger.exe 或 ai-hil-debugger-gpui.exe，请将本脚本置于软件安装目录中运行。
    exit /b 1
)

set "REPORT_FILE=%TEMP%\ai_hil_skills_install_%RANDOM%.log"
echo ============================================================================
echo   AI-HIL Debugger — 一键部署 AI Skills 与硬件 MCP 配置 (免 Python)
echo ============================================================================
echo 正在通过 "%APP_EXE%" 执行一键安装...
echo.

start "" /wait "%APP_EXE%" --install-skills --report-file "%REPORT_FILE%" %*
set "EXIT_CODE=%ERRORLEVEL%"

if exist "%REPORT_FILE%" (
    type "%REPORT_FILE%"
    del /f /q "%REPORT_FILE%" >nul 2>&1
)

echo.
if not "%EXIT_CODE%"=="0" (
    echo [ERROR] 安装未成功完成 (退出码: %EXIT_CODE%)。
    if "%~1"=="" pause
    exit /b %EXIT_CODE%
)

echo [SUCCESS] AI Skills 与 MCP 服务已就绪！重启 Claude / Cursor / Antigravity / Codex / Gemini 即可生效。
if "%~1"=="" pause
exit /b 0
