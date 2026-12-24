"""Where adb and the emulator are, shared by the device tools.

Each value is taken from the first place that has it:
  adb     local/device.json "adb", NUC_ADB, the adb MuMu ships, adb on PATH
  device  NUC_DEVICE (for one run on another device), local/device.json "device",
          127.0.0.1:16480 (MuMu instance 3)

tools/setup.py writes local/device.json. MuMu's adb port is 16384 + 32 x instance number.

The game's uid is never guessed: game_uid() asks the device, because the network block is set per
uid and a wrong one would leave the game open to the internet.
"""
import glob
import json
import os
import shutil
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PKG = "com.pinkcore.bb.erolabs"
CONFIG = os.path.join(ROOT, "local", "device.json")
DEFAULT_DEV = "127.0.0.1:16480"


def _config():
    try:
        with open(CONFIG, encoding="utf-8") as f:
            return json.load(f)
    except (OSError, ValueError):
        return {}


def find_adb():
    c = _config().get("adb") or os.environ.get("NUC_ADB")
    if c:
        return c
    for base in (os.environ.get("ProgramFiles", r"C:\Program Files"), r"D:\Program Files"):
        for sub in ("nx_main", "shell"):
            hits = glob.glob(os.path.join(base, "Netease", "*", sub, "adb.exe"))
            if hits:
                return hits[0]
    return shutil.which("adb") or "adb"


ADB = find_adb()
DEV = os.environ.get("NUC_DEVICE") or _config().get("device") or DEFAULT_DEV


def adb(*args, dev=None, check=True):
    """Run adb against the device; returns stdout as text."""
    try:
        r = subprocess.run([ADB, "-s", dev or DEV, *args], capture_output=True, text=True)
    except FileNotFoundError:
        sys.exit(f"adb not found ({ADB}); run tools/setup.py or set \"adb\" in local/device.json")
    if check and r.returncode:
        sys.exit(f"adb {' '.join(args)} failed: {r.stderr.strip()}")
    return r.stdout


def su(cmd, dev=None):
    return adb("exec-out", f"su -c '{cmd}'", dev=dev, check=False)


def game_uid(dev=None):
    """The installed game's Linux uid, read from the owner of its data folder."""
    out = su(f"stat -c %u /data/data/{PKG}", dev=dev).strip()
    if not out.isdigit() or int(out) < 10000:
        sys.exit(f"could not read the game's uid (got {out!r}): is the game installed and root allowed?")
    return int(out)
