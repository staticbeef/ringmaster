"""First-time setup on a new PC. Safe to run again: it only does what is still missing.

    python -I tools/setup.py

1. Finds adb and the emulator that has (or will get) the game; writes local/device.json.
2. Checks that adb has root on the emulator.
3. Installs the game from apk/ if it is not installed. The game is not started.
4. Makes this PC's own certificates and keys in local/tls (never copied from anyone else).
5. Writes the game tables to local/tables and the patched bundles to local/patched if missing.

It never launches the game. tools/play.py does that, behind the network block.
"""
import glob
import json
import os
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))  # -I leaves the script folder out
import nucenv

ROOT, PKG = nucenv.ROOT, nucenv.PKG
PY = [sys.executable, "-I"]


def step(n, text):
    print(f"\n[{n}] {text}")


def has_game(dev):
    return f"package:{PKG}" in nucenv.adb("shell", "pm", "list", "packages", PKG, dev=dev, check=False)


def reachable(dev):
    subprocess.run([nucenv.ADB, "connect", dev], capture_output=True)
    return nucenv.adb("get-state", dev=dev, check=False).strip() == "device"


def pick_device():
    """The configured device if it answers; else the MuMu instance that has the game; else the only
    one running."""
    if reachable(nucenv.DEV):
        return nucenv.DEV
    up = [d for d in (f"127.0.0.1:{16384 + 32 * i}" for i in range(8)) if reachable(d)]
    if not up:
        sys.exit("no emulator answers on adb: start MuMu Player first, then run this again")
    with_game = [d for d in up if has_game(d)]
    if len(with_game) == 1:
        return with_game[0]
    if len(up) == 1:
        return up[0]
    sys.exit("more than one emulator is running: " + ", ".join(up)
             + '\nput the one to use in local/device.json as {"device": "127.0.0.1:PORT"} and run this again')


def run(script, *args):
    r = subprocess.run(PY + [os.path.join(ROOT, "tools", script), *args], cwd=ROOT)
    if r.returncode:
        sys.exit(f"{script} failed")


def main():
    if "-h" in sys.argv[1:] or "--help" in sys.argv[1:]:
        sys.exit(__doc__)
    step(1, "adb and emulator")
    try:
        subprocess.run([nucenv.ADB, "version"], capture_output=True, check=True)
    except (OSError, subprocess.CalledProcessError):
        sys.exit(f'adb not found ({nucenv.ADB}): put its full path in local/device.json as {{"adb": "..."}}')
    dev = pick_device()
    os.makedirs(os.path.join(ROOT, "local"), exist_ok=True)
    with open(nucenv.CONFIG, "w", encoding="utf-8") as f:
        json.dump({"adb": nucenv.ADB, "device": dev}, f, indent=2)
    print(f"adb: {nucenv.ADB}\ndevice: {dev}  (saved in local/device.json)")

    step(2, "root")
    if "uid=0" not in nucenv.su("id", dev=dev):
        sys.exit("adb has no root on the emulator.\n"
                 "Turn on the root permission option in the instance's MuMu settings, restart it, and allow\n"
                 "\"Shell\" as a superuser in the root manager app inside Android. Then run this again.")
    print("root: ok")

    step(3, "game")
    if has_game(dev):
        print("game: installed")
    else:
        apks = glob.glob(os.path.join(ROOT, "apk", "*.apk"))
        if len(apks) != 1:
            sys.exit("the game is not installed and apk/ does not hold exactly one .apk")
        print(f"installing {os.path.basename(apks[0])} (not starting it) ...")
        nucenv.adb("install", apks[0], dev=dev)
    print(f"game uid: {nucenv.game_uid(dev)}")

    step(4, "certificates and keys (this PC's own)")
    try:
        import cryptography  # noqa: F401
    except ImportError:
        sys.exit("Python package missing: run   python -m pip install -r tools/requirements.txt")
    tls = os.path.join(ROOT, "local", "tls")
    os.makedirs(tls, exist_ok=True)
    if os.path.exists(os.path.join(tls, "ca.crt")):
        print("CA: present")
    else:
        run("make_ca.py", tls)
    if os.path.exists(os.path.join(tls, "pin_hex.txt")):
        print("server key: present")
    else:
        run("make_server_key.py", tls)

    step(5, "game tables and patched bundles")
    tables = os.path.join(ROOT, "local", "tables")
    if glob.glob(os.path.join(tables, "*.bytes")):
        print("tables: present")
    else:
        run("extract_tables.py")
    if glob.glob(os.path.join(ROOT, "local", "patched", "bundle", "*", "*", "Android", "catalog_*.json")):
        print("patched bundles: present")
    elif os.path.exists(os.path.join(ROOT, "local", "reruns.json")) \
            or os.path.exists(os.path.join(ROOT, "local", "banners.json")):
        run("patch_tables.py")
    else:
        print("no local/reruns.json or local/banners.json: no reruns or custom banners")

    exe = [p for p in (os.path.join(ROOT, "server", "nuc-server.exe"),
                       os.path.join(ROOT, "server", "target", "release", "nuc-server.exe")) if os.path.exists(p)]
    if not exe:
        print("\nNOTE: no server program found. Build it:  cd server  then  cargo build --release")
    click = os.name == "nt" and os.path.exists(os.path.join(ROOT, "Play.cmd"))
    print("\nSetup done. To play:   " + ("double-click Play.cmd" if click else "python -I tools/play.py"))


if __name__ == "__main__":
    main()
