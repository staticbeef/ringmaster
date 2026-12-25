#!/bin/sh
# Start the server on Linux or macOS. Add --network to answer other devices too
# (a phone with the patched game). Other options go to the server.
cd "$(dirname "$0")" || exit 1
PY=python3
[ -x .venv/bin/python ] && PY=.venv/bin/python
command -v "$PY" >/dev/null 2>&1 || { echo "python3 is not installed"; exit 1; }
exec "$PY" -I tools/serve.py "$@"
