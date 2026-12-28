
@echo off
title Restore Original Stremio Shortcut
cd /d "%~dp0.."

echo.
echo Restoring original Stremio configuration
echo ========================================
echo.

powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0restore-stremio-shortcut.ps1"

echo.
pause

