@echo off
setlocal
cd /d "%~dp0"
title Ringmaster
call :py
if errorlevel 1 goto end
rem Every time you play: server, network block, game, key swap.
if not exist "local\tls\server.key" (
  echo Run Setup.cmd once first.
  goto end
)
%PY% -I tools\play.py %*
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
