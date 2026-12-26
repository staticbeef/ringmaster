"""Start everything and launch the game against the local server. Run it every time you play.

    python -I tools/play.py [--no-launch] [server options, e.g. --unlocks on]

1. Starts the local server in its own window if nothing listens on the port yet.
2. Closes the game, then runs tools/nuc_device.py: network block, hosts, CA, port redirect. If the
   block check fails, the game is NOT launched.
3. Copies the event files (the patched bundles of local/patched) into the game's folder when it
   lacks them. The game reads those tables from its own folder before its downloader runs, so
   without them its text is blank (specs/client_patch.md). On the first start the game has no
   folder yet: the server then runs without the event files once, and the next start copies them.
4. Launches the game and waits for it to load.
5. Swaps our server key into the running game (tools/swap_pin.py). Log in only after this says so.

Other options are handed to the server (see server/README.md). --no-launch stops after step 3.
"""
import glob
import os
import socket
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))  # -I leaves the script folder out
import nucenv

ROOT, PKG = nucenv.ROOT, nucenv.PKG
PY = [sys.executable, "-I"]
GAME_DATA = f"/storage/emulated/0/Android/data/{PKG}/files/data"
# Neither exists: the server then serves the mirror alone and runs no reruns (first start).
NO_OVERLAY = os.path.join(ROOT, "local", "first-start-no-overlay")
NO_RERUNS = os.path.join(ROOT, "local", "first-start-no-reruns.json")


def patched_bundles():
    """The bundles tools/patch_tables.py wrote to local/patched (event reruns, Bulletin banners)."""
    folders = sorted(glob.glob(os.path.join(ROOT, "local", "patched", "bundle", "*", "*", "Android")))
    return sorted(glob.glob(os.path.join(folders[-1], "*.bundle"))) if folders else []


def device_answers():
    r = subprocess.run([nucenv.ADB, "-s", nucenv.DEV, "get-state"], capture_output=True, text=True)
    return r.stdout.strip() == "device"


def game_has_folder():
    """The game makes its download folder on its first content download."""
    return nucenv.adb("shell", f"[ -d {GAME_DATA} ] && echo yes", check=False).strip() == "yes"


def sizes_on_device(names):
    out = nucenv.adb("shell", f"stat -c '%s %n' {' '.join(f'{GAME_DATA}/{n}' for n in names)} 2>/dev/null",
                     check=False)
    have = {}
    for line in out.splitlines():
        size, _, path = line.strip().partition(" ")
        if size.isdigit():
            have[path.rsplit("/", 1)[-1]] = int(size)
    return have


def push_event_files(bundles):
    """Copies the bundles the game's folder lacks or holds in another size; returns how many."""
    want = {os.path.basename(b): b for b in bundles}
    have = sizes_on_device(want)
    todo = [b for n, b in want.items() if have.get(n) != os.path.getsize(b)]
    for b in todo:
        r = subprocess.run([nucenv.ADB, "-s", nucenv.DEV, "push", b, GAME_DATA + "/"], capture_output=True, text=True)
        if r.returncode:
            sys.exit(f"could not copy {os.path.basename(b)} to the emulator: {r.stderr.strip()}\n"
                     "the game was NOT launched")
    if todo:
        have = sizes_on_device(want)
        bad = [os.path.basename(b) for b in todo if have.get(os.path.basename(b)) != os.path.getsize(b)]
        if bad:
            sys.exit(f"the copy on the emulator differs for {', '.join(bad)}: the game was NOT launched")
    return len(todo)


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
        sys.exit("no keys in local/tls: run Setup.cmd first")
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

    subprocess.run([nucenv.ADB, "connect", nucenv.DEV], capture_output=True)
    bundles = patched_bundles()
    first_start = bool(bundles) and device_answers() and not game_has_folder()

    if listening(port):
        print(f"server: already running on port {port} (its options are not changed)")
        if first_start:
            print("NOTE: first start on this emulator. If the game's text is blank after its download,\n"
                  "close the game and the server window, then run this again.")
    else:
        if first_start:
            if "--overlay" not in opts:
                opts += ["--overlay", NO_OVERLAY]
            if "--reruns" not in opts:
                opts += ["--reruns", NO_RERUNS]
        start_server(port, opts)
        print(f"server: started on port {port} in its own window")
        if first_start:
            print("first start on this emulator: no event reruns or custom banners this time. After you\n"
                  "close the game and the server, the next start copies their files to the emulator.")

    nucenv.adb("shell", "am", "force-stop", PKG)
    r = subprocess.run(PY + [os.path.join(ROOT, "tools", "nuc_device.py"), "--port", str(port)], cwd=ROOT)
    if r.returncode:
        sys.exit("device setup failed: the game was NOT launched")
    if bundles and not first_start:
        n = push_event_files(bundles)
        print(f"event files: copied {n} to the emulator" if n else "event files: already on the emulator")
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
