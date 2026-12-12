@echo off
setlocal
cd /d "%~dp0\.."
echo [BUILD] Building AI-HIL Debugger (GPUI Native Edition)...
python scripts\package_gpui_release.py %*
if errorlevel 1 exit /b 1
echo [OK] Build & packaging completed!
endlocal
