@echo off
setlocal
chcp 65001 >nul
title Shiori (Dev)

echo [Shiori Dev] 既存の Shiori プロセスを停止しています...
taskkill /IM shiori.exe /F >nul 2>&1
timeout /t 1 /nobreak >nul

cd /d "%~dp0.."
echo [Shiori Dev] Dev 版を起動します...
echo （終了するときはこのウィンドウを閉じるか、タスクトレイから終了してください）
echo.
call npx tauri dev --no-watch
if errorlevel 1 (
    echo.
    echo [Shiori Dev] エラーで終了しました。上のメッセージを確認してください。
    pause
)
