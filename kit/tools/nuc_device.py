"""Prepare the emulator (tools/nucenv.py says which) for an offline run against the local server.

    python -I tools/nuc_device.py [--port 8443]

Run before launching the game, and after every MuMu restart. Pushes tools/device/nuc_setup.sh and our
CA (local/tls/<hash>.0) to the device, runs the script as root, sets up adb reverse for the port, and
checks the result: the game's uid must not reach the internet, and every name in
tools/device/hosts.txt must resolve to 127.0.0.1. On the PC side, something must listen on
127.0.0.1:<port> (HTTPS with local/tls/hosts.crt).
"""
import argparse
import glob
import os
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))  # -I leaves the script folder out
import nucenv

ADB, DEV = nucenv.ADB, nucenv.DEV
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
REMOTE = "/data/local/tmp/nuc"


def adb(*args, check=True):
    r = subprocess.run([ADB, "-s", DEV, *args], capture_output=True, text=True)
    if check and r.returncode:
        sys.exit(f"adb {' '.join(args)} failed: {r.stderr.strip()}")
    return r.stdout


def su(cmd):
    return adb("exec-out", f"su -c '{cmd}'", check=False)


def host_names():
    with open(os.path.join(ROOT, "tools", "device", "hosts.txt"), encoding="utf-8") as f:
        return [l.strip() for l in f if l.strip() and not l.startswith("#")]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=8443)
    a = ap.parse_args()

    cas = glob.glob(os.path.join(ROOT, "local", "tls", "*.0"))
    if len(cas) != 1:
        sys.exit("expected one <hash>.0 in local/tls (run tools/make_ca.py)")
    ca = os.path.basename(cas[0])

    subprocess.run([ADB, "connect", DEV], capture_output=True)
    uid = nucenv.game_uid()
    print(f"device {DEV}, game uid {uid}")
    su(f"mkdir -p {REMOTE}")
    adb("push", os.path.join(ROOT, "tools", "device", "nuc_setup.sh"), "/data/local/tmp/nuc_setup.sh")
    adb("push", cas[0], f"/data/local/tmp/{ca}")
    adb("push", os.path.join(ROOT, "tools", "device", "hosts.txt"), "/data/local/tmp/hosts.txt")
    su(f"mv /data/local/tmp/nuc_setup.sh /data/local/tmp/{ca} /data/local/tmp/hosts.txt {REMOTE}/")
    print(su(f"sh {REMOTE}/nuc_setup.sh {ca} {a.port} {uid}").strip())

    adb("reverse", f"tcp:{a.port}", f"tcp:{a.port}")
    print(f"adb reverse tcp:{a.port} -> PC 127.0.0.1:{a.port}")

    net = su(f'su {uid} -c "ping -c1 -W2 1.1.1.1 >/dev/null 2>&1 && echo OPEN || echo blocked"').strip()
    print(f"internet from game uid: {net}")
    if net != "blocked":
        sys.exit("NETWORK BLOCK NOT ACTIVE: do not launch the game")
    bad = []
    for h in host_names():
        dns = su(f'su {uid} -c "ping -c1 -W2 {h}" 2>&1 | head -1').strip()
        ok = "(127.0.0.1)" in dns
        print(f"lookup {h}: {'127.0.0.1' if ok else dns}")
        if not ok:
            bad.append(h)
    if bad:
        sys.exit(f"not resolving to 127.0.0.1: {', '.join(bad)}")
    print("ready: start the PC listener, then launch the game")


if __name__ == "__main__":
    main()
