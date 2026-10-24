@echo off
setlocal enabledelayedexpansion

set "EXE_NAME=HyperCopy.exe"
set "EXE_PATH="

:: Check current folder
if exist "%~dp0%EXE_NAME%" (
    set "EXE_PATH=%~dp0%EXE_NAME%"
) else if exist "%~dp0..\%EXE_NAME%" (
    :: Get absolute path of parent directory
    pushd "%~dp0.."
    set "EXE_PATH=!CD!\%EXE_NAME%"
    popd
) else if exist "%CD%\%EXE_NAME%" (
    set "EXE_PATH=%CD%\%EXE_NAME%"
)

if not defined EXE_PATH (
    echo Error: Could not find %EXE_NAME%.
    exit /b 1
)

echo Found HyperCopy at: %EXE_PATH%

:: Clean up old file menus if they existed
reg delete "HKCU\Software\Classes\*\shell\HyperCopy" /f >nul 2>nul

:: Register daemon startup
echo Registering background daemon for startup...
reg add "HKCU\Software\Microsoft\Windows\CurrentVersion\Run" /v "HyperCopyDaemon" /t REG_SZ /d "\"%EXE_PATH%\" --daemon" /f >nul

echo Starting background daemon...
start "" "%EXE_PATH%" --daemon

echo ✓ HyperCopy background daemon registered and started successfully!
