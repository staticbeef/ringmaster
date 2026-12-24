@echo off
setlocal
cd /d "%~dp0"
title Ringmaster server (network)
call :py
if errorlevel 1 goto end
rem The server alone, also answering other devices on the same network.
%PY% -I tools\serve.py --network %*
:end
echo.
pause
exit /b

:py
if exist ".venv\Scripts\python.exe" (
  set "PY=.venv\Scripts\python.exe"
  exit /b 0
)
where python >nul 2>nul
if errorlevel 1 (
  echo Python is not installed. Get Python 3.11 or newer from python.org
  echo and tick "Add python.exe to PATH" in its installer.
  exit /b 1
)
set "PY=python"
exit /b 0
