@echo off
setlocal
cd /d "%~dp0"
title Ringmaster (unlocked)
call :py
if errorlevel 1 goto end
rem Every login gets top level, maxed allies and the story cleared. Every time you play: server, network block, game, key swap.
if not exist "local\tls\server.key" (
  echo Run Setup.cmd once first.
  goto end
)
%PY% -I tools\play.py --unlocks on %*
:end
echo.
pause
exit /b

:py
rem The kit brings its own Python in python\. A copy of the source folder uses its own.
if exist "python\python.exe" (
  set "PY=python\python.exe"
  exit /b 0
)
if exist ".venv\Scripts\python.exe" (
  set "PY=.venv\Scripts\python.exe"
  exit /b 0
)
where python >nul 2>nul
if errorlevel 1 (
  echo The python folder is missing. Unpack the kit again, with all its folders.
  exit /b 1
)
set "PY=python"
exit /b 0
