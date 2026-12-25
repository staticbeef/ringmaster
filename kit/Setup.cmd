@echo off
setlocal
cd /d "%~dp0"
title Ringmaster setup
call :py
if errorlevel 1 goto end
rem Once per PC: emulator checks, keys and tables. The kit's Python has its packages already.
if "%PY%"=="python\python.exe" goto run
%PY% -m pip install -r tools\requirements.txt
if errorlevel 1 goto end
:run
%PY% -I tools\setup.py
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
