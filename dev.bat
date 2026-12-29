@echo off
setlocal
set "ELECTRON_RUN_AS_NODE="
set "SHIORI_FRAME_DIAGNOSTICS_DIR=%~dp0frame-diag"
cd /d "%~dp0app"
if exist "%~dp0frame-test" (
    node -e "require('net').connect(8790,'127.0.0.1').on('connect',()=>process.exit(0)).on('error',()=>process.exit(1))"
    if errorlevel 1 start "" /b node scripts\frame-test.cjs serve
)
call "%~dp0tauri\scripts\start-dev.cmd"
exit /b %errorlevel%
