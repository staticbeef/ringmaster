@echo off
rem Build libnuchelper.so (arm64). Needs the Android NDK; set NDK to its folder if it is elsewhere.
if "%NDK%"=="" echo Set NDK to the folder of the Android NDK first.& exit /b 1
call "%NDK%\toolchains\llvm\prebuilt\windows-x86_64\bin\aarch64-linux-android24-clang.cmd" -shared -fPIC -O2 -Wall -Wextra -Wl,-soname,libmain.so -Wl,-z,max-page-size=16384 -o "%~dp0libnuchelper.so" "%~dp0nuchelper.c" -llog -ldl
