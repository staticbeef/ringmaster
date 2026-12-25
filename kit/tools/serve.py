"""Start the local server by itself (no emulator steps), on Windows, Linux or macOS.

    python -I tools/serve.py [--network] [server options, e.g. --unlocks on]

1. Makes this machine's certificates and keys in local/tls if they are missing.
2. Writes the game tables to local/tables if they are missing and the CDN mirror is here.
3. Starts the server program and stays with it until it stops (Ctrl+C).

--network also answers other devices on the same network (a phone with the patched game): it
adds --lan-http 8080 and prints the addresses of this machine and what a patched game needs.
Without it the server only answers this machine. Other options go to the server unchanged
(see server/README.md). To play on the emulator of this PC use tools/play.py instead.
"""
import base64
import glob
import hashlib
import os
import socket
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOOLS = os.path.join(ROOT, "tools")
PY = [sys.executable, "-I"]


def run(script, *args):
    if subprocess.run(PY + [os.path.join(TOOLS, script), *args]).returncode != 0:
        sys.exit(f"{script} failed")


def addresses():
    """This machine's IPv4 addresses on its networks (no packet is sent)."""
    found = []
    try:
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
            s.connect(("192.0.2.1", 9))  # a documentation address: only picks the outgoing interface
            found.append(s.getsockname()[0])
    except OSError:
        pass
    try:
        found += [a[4][0] for a in socket.getaddrinfo(socket.gethostname(), None, socket.AF_INET)]
    except OSError:
        pass
    return [a for a in dict.fromkeys(found) if not a.startswith("127.")]


def server_code(host, http, https, pin_hex):
    """The one line a patcher takes in place of address, ports and key (layout: the patcher's
    code.rs): RM1- then base64 of the two ports, the key, the address and a 4-byte check."""
    body = int(http).to_bytes(2, "big") + int(https).to_bytes(2, "big") + bytes.fromhex(pin_hex) + host.encode()
    body += hashlib.sha256(body).digest()[:4]
    return "RM1-" + base64.urlsafe_b64encode(body).decode().rstrip("=")


def main():
    if "-h" in sys.argv[1:] or "--help" in sys.argv[1:]:
        sys.exit(__doc__)
    opts = [a for a in sys.argv[1:] if a != "--network"]
    network = "--network" in sys.argv[1:]

    tls = os.path.join(ROOT, "local", "tls")
    if not os.path.exists(os.path.join(tls, "server.key")) or not os.path.exists(os.path.join(tls, "ca.crt")):
        try:
            import cryptography  # noqa: F401
        except ImportError:
            sys.exit("a Python package is missing: run ./setup.sh (Linux, macOS); on Windows the kit's python folder is\n"
                     "incomplete, unpack the kit again")
        os.makedirs(tls, exist_ok=True)
        if not os.path.exists(os.path.join(tls, "ca.crt")):
            run("make_ca.py", tls)
        if not os.path.exists(os.path.join(tls, "pin_hex.txt")):
            run("make_server_key.py", tls)
    if not glob.glob(os.path.join(ROOT, "local", "tables", "*.bytes")):
        if os.path.isdir(os.path.join(ROOT, "cdn", "bb-download.pinkcore.net")):
            run("extract_tables.py")
        else:
            sys.exit("no game content here yet: run \"Download game data.cmd\" (./download-data.sh on Linux and macOS) first,\n"
                     "or unpack the game data package into this folder")

    sdir = os.path.join(ROOT, "server")
    names = ("nuc-server.exe", os.path.join("target", "release", "nuc-server.exe")) if os.name == "nt" \
        else ("nuc-server", os.path.join("target", "release", "nuc-server"))
    exe = next((os.path.join(sdir, n) for n in names if os.path.exists(os.path.join(sdir, n))), None)
    if not exe:
        sys.exit("no server program in server/: this package is for another system, or the server is not built")
    if os.name != "nt" and not os.access(exe, os.X_OK):
        os.chmod(exe, 0o755)

    if network:
        if "--lan-http" not in opts:
            opts += ["--lan-http", "8080"]
        if "--passwords" not in opts:
            opts += ["--passwords", "required"]  # other people can reach it: every name needs one
        http = opts[opts.index("--lan-http") + 1]
        port = opts[opts.index("--port") + 1] if "--port" in opts else "8443"
        print("This server will answer other devices on the network.")
        for a in addresses():
            print(f"  address of this machine: {a}")
        print(f"  ports: {http} (plain) and {port} (TLS); allow both in the firewall")
        with open(os.path.join(tls, "pin_hex.txt"), encoding="ascii") as f:
            pin = "".join(f.read().split())
        print("  server code for the patcher: one line per address. Send the one for the address the")
        print("  phone can reach. It holds the address, the ports and this server's public key,")
        print("  nothing secret.")
        for a in addresses():
            print()
            print(f"  for {a}:")
            print(server_code(a, http, port, pin))
        print()
    sys.stdout.flush()
    try:
        sys.exit(subprocess.call([exe, *opts], cwd=sdir))
    except KeyboardInterrupt:
        sys.exit(0)


if __name__ == "__main__":
    main()
