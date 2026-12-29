@echo off
setlocal
chcp 65001 >nul
title Shiori (Dev)
cd /d "%~dp0.."
echo [Shiori Dev] Tauri 版を起動します...
call npm.cmd run tauri:dev -- --no-watch
if errorlevel 1 (
    echo [Shiori Dev] 起動できませんでした。上のメッセージを確認してください。
    pause
    exit /b 1
)
