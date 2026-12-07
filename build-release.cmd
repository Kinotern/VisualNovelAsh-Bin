@echo off
rem ===============================================================
rem  vnab release build launcher (this file is ASCII-only on purpose:
rem  cmd.exe parses .cmd files with the console codepage, so any UTF-8
rem  CJK text here would be mangled and break the commands).
rem  All logic + Chinese messages live in scripts\build-release.ps1
rem
rem  usage:
rem    build-release.cmd            interactive menu: 0 exit / 1 incremental / 2 full rebuild
rem    build-release.cmd zip        incremental build + zip package (no menu)
rem    build-release.cmd clean      wipe old Release + target, rebuild from scratch
rem    build-release.cmd clean zip  wipe + rebuild + zip
rem ===============================================================

setlocal
set "ROOT=%~dp0"
if "%ROOT:~-1%"=="\" set "ROOT=%ROOT:~0,-1%"
cd /d "%ROOT%"

chcp 65001 >nul 2>nul

set "PSEXE=pwsh"
where pwsh >nul 2>nul
if errorlevel 1 set "PSEXE=powershell"

set "SCRIPT=%ROOT%\scripts\build-release.ps1"
if not exist "%SCRIPT%" (
    echo [ERROR] missing scripts\build-release.ps1
    pause
    exit /b 1
)

"%PSEXE%" -NoProfile -ExecutionPolicy Bypass -File "%SCRIPT%" %*
set "RC=%ERRORLEVEL%"

echo.
if "%RC%"=="0" (
    echo [OK] done.
) else (
    echo [FAILED] exit code %RC%
)
pause
exit /b %RC%
