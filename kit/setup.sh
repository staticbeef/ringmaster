#!/bin/sh
# Once per machine, on Linux or macOS: the Python packages the tools need, in a folder of
# their own (.venv) next to this file. Nothing is added to the system's Python.
cd "$(dirname "$0")" || exit 1
command -v python3 >/dev/null 2>&1 || { echo "python3 is not installed"; exit 1; }
if ! .venv/bin/python -m pip --version >/dev/null 2>&1; then
  rm -rf .venv
  if ! python3 -m venv .venv >/dev/null 2>&1; then
    rm -rf .venv
    echo "python3 cannot make a package folder yet. On Debian and Ubuntu, install this first:"
    echo "    sudo apt install python3-venv"
    echo "Then run ./setup.sh again."
    exit 1
  fi
fi
.venv/bin/python -m pip install -r tools/requirements.txt || exit 1
echo
echo "Setup done. Next: ./download-data.sh, then ./start-server.sh"
