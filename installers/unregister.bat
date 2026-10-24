@echo off
echo Removing startup daemon registry entry...
reg delete "HKCU\Software\Microsoft\Windows\CurrentVersion\Run" /v "HyperCopyDaemon" /f >nul 2>nul

echo Terminating running HyperCopy processes...
taskkill /F /IM HyperCopy.exe >nul 2>nul
taskkill /F /IM hypercopy-ui.exe >nul 2>nul

echo Cleaning up context menu registry keys...
reg delete "HKCU\Software\Classes\*\shell\HyperCopy" /f >nul 2>nul
reg delete "HKCU\Software\Classes\Directory\shell\HyperCopy" /f >nul 2>nul
reg delete "HKCU\Software\Classes\Directory\Background\shell\HyperCopy" /f >nul 2>nul

echo ✓ HyperCopy context menu and daemon unregistered and stopped successfully!
