@echo off
setlocal
cd /d "%~dp0"
title Ringmaster setup
call :py
if errorlevel 1 goto end
rem Once per PC: Python packages, then emulator checks, keys and tables.
%PY% -m pip install -r tools\requirements.txt
if errorlevel 1 goto end
%PY% -I tools\setup.py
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
