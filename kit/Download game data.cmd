@echo off
setlocal
cd /d "%~dp0"
title Ringmaster data download
call :py
if errorlevel 1 goto end
rem Downloads the game content (about 13 GB) from the game public CDN into cdn\.
%PY% -I tools\fetch_data.py %*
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
