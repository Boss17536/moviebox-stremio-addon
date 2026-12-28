
@echo off
title MovieBox Stremio Launcher Setup
cd /d "%~dp0.."

echo.
echo MovieBox On-Demand Stremio Launcher
echo ====================================
echo.

powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0setup-stremio-launcher.ps1"

echo.
if errorlevel 1 (
    echo Setup failed. Check the error above.
) else (
    echo Setup finished.
)

pause
