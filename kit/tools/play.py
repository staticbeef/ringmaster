"""Start everything and launch the game against the local server. Run it every time you play.

    python -I tools/play.py [--no-launch] [server options, e.g. --unlocks off]

1. Starts the local server in its own window if nothing listens on the port yet.
2. Closes the game, then runs tools/nuc_device.py: network block, hosts, CA, port redirect. If the
   block check fails, the game is NOT launched.
3. Launches the game and waits for it to load.
4. Swaps our server key into the running game (tools/swap_pin.py). Log in only after this says so.

Other options are handed to the server (see server/README.md). --no-launch stops after step 2.
"""
import os
import socket
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))  # -I leaves the script folder out
import nucenv

ROOT, PKG = nucenv.ROOT, nucenv.PKG
PY = [sys.executable, "-I"]


def listening(port):
    with socket.socket() as s:
        s.settimeout(1)
        return s.connect_ex(("127.0.0.1", port)) == 0


def start_server(port, opts):
    sdir = os.path.join(ROOT, "server")
    exe = next((p for p in (os.path.join(sdir, "nuc-server.exe"),
                            os.path.join(sdir, "target", "release", "nuc-server.exe")) if os.path.exists(p)), None)
    if not exe:
        sys.exit("no server program: build it with  cd server  then  cargo build --release")
    if not os.path.exists(os.path.join(ROOT, "local", "tls", "server.key")):
        sys.exit("no keys in local/tls: run  python -I tools/setup.py  first")
    flags = subprocess.CREATE_NEW_CONSOLE if os.name == "nt" else 0
    subprocess.Popen([exe, "--port", str(port), *opts], cwd=sdir, creationflags=flags)
    for _ in range(30):
        if listening(port):
            return
        time.sleep(1)
    sys.exit("the server did not start: look at its window for the reason")


def main():
    if "-h" in sys.argv[1:] or "--help" in sys.argv[1:]:
        sys.exit(__doc__)
    opts = [a for a in sys.argv[1:] if a != "--no-launch"]
    launch = "--no-launch" not in sys.argv[1:]
    port = int(opts[opts.index("--port") + 1]) if "--port" in opts else 8443
    opts = [a for i, a in enumerate(opts) if a != "--port" and (i == 0 or opts[i - 1] != "--port")]

    if listening(port):
        print(f"server: already running on port {port} (its options are not changed)")
    else:
        start_server(port, opts)
        print(f"server: started on port {port} in its own window")

    subprocess.run([nucenv.ADB, "connect", nucenv.DEV], capture_output=True)
    nucenv.adb("shell", "am", "force-stop", PKG)
    r = subprocess.run(PY + [os.path.join(ROOT, "tools", "nuc_device.py"), "--port", str(port)], cwd=ROOT)
    if r.returncode:
        sys.exit("device setup failed: the game was NOT launched")
    if not launch:
        return

    nucenv.adb("shell", "monkey", "-p", PKG, "-c", "android.intent.category.LAUNCHER", "1")
    print("game launched; waiting for it to load (do not log in yet) ...")
    time.sleep(30)
    pin = os.path.join(ROOT, "local", "tls", "pin_hex.txt")
    last = ""
    for _ in range(24):
        r = subprocess.run(PY + [os.path.join(ROOT, "tools", "swap_pin.py"), pin], capture_output=True, text=True)
        last = (r.stdout + r.stderr).strip()
        if r.returncode == 0 and "swapped" in last:
            print(last.splitlines()[-1])
            print("\nReady: tap the title screen and log in.")
            return
        time.sleep(5)
    sys.exit(f"could not swap the key; do not log in (it would only fail). Last message:\n{last}")


if __name__ == "__main__":
    main()
