#!/bin/sh
# Build the event and banner files from local/reruns.json and local/banners.json and copy
# them to the device adb reaches (NUC_DEVICE names it, for a phone on USB debugging).
cd "$(dirname "$0")" || exit 1
PY=python3
[ -x .venv/bin/python ] && PY=.venv/bin/python
command -v "$PY" >/dev/null 2>&1 || { echo "python3 is not installed"; exit 1; }
exec "$PY" -I tools/patch_tables.py --push "$@"
