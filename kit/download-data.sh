#!/bin/sh
# Download the game content (about 13 GB) from the game's public CDN into cdn/.
# It can be stopped and started again.
cd "$(dirname "$0")" || exit 1
PY=python3
[ -x .venv/bin/python ] && PY=.venv/bin/python
command -v "$PY" >/dev/null 2>&1 || { echo "python3 is not installed"; exit 1; }
exec "$PY" -I tools/fetch_data.py "$@"
