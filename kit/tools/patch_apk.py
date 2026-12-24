"""Make a copy of the game APK that connects to a local server of your choice, for a phone
without root.

    python -I tools/patch_apk.py --host <server address> [--http-port 8080] [--port 8443]
                                 [--pin <key text or file>] [--out <file>.apk]
                                 [--helper tools/client-helper/libnuchelper.so] [--apk apk/<file>.apk]
    python -I tools/patch_apk.py --ask        asks for the address, ports and key

The server can be this PC or any other machine that runs the local server with --lan-http:
- --host is its address: an IPv4 address, or a name, which is looked up now and stored as the
  address it has today (the game itself never looks names up).
- --http-port and --port are that server's --lan-http and --port values.
- --pin is that server's public key: the text of its local/tls/pin_hex.txt, or a file holding
  it. Left out, this PC's own local/tls/pin_hex.txt is used.

What changes in the copy (the original APK is not touched):
- lib/arm64-v8a/libmain.so (Unity's small loader library) is replaced by our helper, and the
  original is kept beside it as libmain_orig.so. The helper loads the original, so the game starts
  as before, with the helper running inside it (tools/client-helper/nuchelper.c says what it does).
- The account SDK's bundled host list (a small file under assets/bin/Data) says http instead of
  https, for the same reason as the game's first address: a phone cannot be made to trust our CA.
- The helper's settings block is filled in: the server's address, the two ports and its key.
- The APK is realigned and signed with the throwaway key in local/apk-sign (made on first use).
  A phone that has the original game installed must uninstall it first: the signer differs.

The patched APK only works with the server whose address and key it carries; to move to another
server, patch again. The helper lets the game connect to that one address and nothing else.
Needs Java and the Android build tools (zipalign, apksigner); see find_build_tools().
"""
import glob
import json
import os
import re
import secrets
import socket
import subprocess
import sys
import zipfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SIGN_DIR = os.path.join(ROOT, "local", "apk-sign")
LIB = "lib/arm64-v8a/"
MARK = b"NUCCFG1:"          # start of the settings block inside the helper
CFG_SIZE = 1024             # bytes after the mark, zero padded


def opt(name, default=None):
    a = sys.argv[1:]
    return a[a.index(name) + 1] if name in a else default


def local_sdk():
    """The Android SDK folder named in local/device.json ("android_sdk"), if any."""
    try:
        with open(os.path.join(ROOT, "local", "device.json"), encoding="utf-8") as f:
            return json.load(f).get("android_sdk")
    except (OSError, ValueError):
        return None


def find_build_tools():
    for base in (os.environ.get("ANDROID_HOME"), os.environ.get("ANDROID_SDK_ROOT"),
                 local_sdk(),
                 os.path.join(os.environ.get("LOCALAPPDATA", ""), "Android", "Sdk")):
        if base:
            hits = sorted(glob.glob(os.path.join(base, "build-tools", "*", "zipalign*")))
            if hits:
                return os.path.dirname(hits[-1])
    sys.exit("Android build tools not found: set ANDROID_HOME to an SDK that has build-tools")


def fill_settings(helper, text):
    i = helper.find(MARK)
    if i < 0 or helper.find(MARK, i + 1) >= 0:
        sys.exit("the helper does not hold exactly one settings block")
    body = text.encode("ascii")
    if len(body) >= CFG_SIZE:
        sys.exit("settings too long")
    start = i + len(MARK)
    return helper[:start] + body + bytes(CFG_SIZE - len(body)) + helper[start + CFG_SIZE:]


def signing_key():
    os.makedirs(SIGN_DIR, exist_ok=True)
    ks, pw = os.path.join(SIGN_DIR, "test.keystore"), os.path.join(SIGN_DIR, "pass.txt")
    if not os.path.exists(ks):
        with open(pw, "w") as f:
            f.write(secrets.token_hex(12))
        subprocess.run(["keytool", "-genkeypair", "-keystore", ks, "-storepass:file", pw, "-alias", "nuctest",
                        "-keyalg", "RSA", "-keysize", "2048", "-validity", "3650", "-dname", "CN=NUC local test"],
                       check=True, capture_output=True)
        print("made a signing key in local/apk-sign (keep it: updates must use the same key)")
    return ks, pw


def main():
    if "-h" in sys.argv[1:] or "--help" in sys.argv[1:]:
        sys.exit(__doc__)
    apks = glob.glob(os.path.join(ROOT, "apk", "*.apk"))
    src = opt("--apk") or (apks[0] if len(apks) == 1 else sys.exit("give --apk: apk/ does not hold exactly one"))
    out = os.path.abspath(opt("--out", os.path.join(SIGN_DIR, "nuc-local.apk")))
    helper_path = opt("--helper", os.path.join(ROOT, "tools", "client-helper", "libnuchelper.so"))
    with open(helper_path, "rb") as f:
        helper = f.read()
    settings_in, sdk_done = MARK in helper, False
    if settings_in:
        host, http, https, pin_arg = opt("--host"), opt("--http-port", "8080"), opt("--port", "8443"), opt("--pin")
        own_pin = os.path.join(ROOT, "local", "tls", "pin_hex.txt")
        if "--ask" in sys.argv[1:]:
            print("Which server should the patched game connect to?")
            host = input("  server address (for example 192.168.1.50): ").strip()
            http = input(f"  plain port, the server's --lan-http [{http}]: ").strip() or http
            https = input(f"  TLS port, the server's --port [{https}]: ").strip() or https
            hint = "empty = this PC's own key" if os.path.exists(own_pin) else "the text of its local/tls/pin_hex.txt, or a file"
            pin_arg = input(f"  that server's key ({hint}): ").strip().strip('"') or None
        if not host:
            sys.exit("give --host: the server's address on the network, e.g. 192.168.1.50 (or use --ask)")
        try:
            addr = socket.gethostbyname(host)
        except OSError:
            sys.exit(f"cannot find an address for {host!r}")
        for name, value in (("--http-port", http), ("--port", https)):
            if not value.isdigit() or not 0 < int(value) < 65536:
                sys.exit(f"{name} must be a port number, not {value!r}")
        if pin_arg and os.path.isfile(pin_arg):
            with open(pin_arg, encoding="ascii") as f:
                pin_arg = f.read()
        elif not pin_arg:
            if not os.path.exists(own_pin):
                sys.exit("give --pin: the text of the server's local/tls/pin_hex.txt (this PC has no key of its own)")
            with open(own_pin, encoding="ascii") as f:
                pin_arg = f.read()
        pin = "".join(pin_arg.split()).upper()
        if len(pin) != 540 or re.fullmatch(r"[0-9A-F]+", pin) is None:
            sys.exit("the key must be the 540 hex characters of the server's local/tls/pin_hex.txt")
        settings = f"host={addr}\nhttp_port={http}\nhttps_port={https}\npin={pin}\n"
        helper = fill_settings(helper, settings)
        looked_up = "" if addr == host else f" (the address {host} has today)"
        print(f"settings: server {addr}{looked_up}, plain port {http}, TLS port {https}, key ...{pin[-8:]}")

    tools = find_build_tools()
    ks, pw = signing_key()
    tmp = out + ".unsigned"
    os.makedirs(os.path.dirname(out), exist_ok=True)
    with zipfile.ZipFile(src) as zin, zipfile.ZipFile(tmp, "w") as zout:
        names = zin.namelist()
        if LIB + "libmain.so" not in names or LIB + "libmain_orig.so" in names:
            sys.exit("this APK has no arm64 libmain.so, or is already patched")
        for info in zin.infolist():
            n = info.filename
            if n.startswith("META-INF/") and n.rsplit(".", 1)[-1] in ("SF", "RSA", "DSA", "EC", "MF"):
                continue
            data = zin.read(n)
            if settings_in and n.startswith("assets/bin/Data/") and b"erolabs_domain_v1" in data \
                    and b"https://" in data:
                # The account SDK's bundled host list: plain http, each entry padded to keep its length.
                new = re.sub(rb'"https://([^"]*)"', rb'"http://\1" ', data)
                if len(new) != len(data) or new == data:
                    sys.exit("could not rewrite the account SDK host list")
                data, sdk_done = new, True
            if n == LIB + "libmain.so":
                orig = zipfile.ZipInfo(LIB + "libmain_orig.so", info.date_time)
                orig.compress_type, orig.external_attr = info.compress_type, info.external_attr
                zout.writestr(orig, data)
                data = helper
            keep = zipfile.ZipInfo(n, info.date_time)
            keep.compress_type, keep.external_attr = info.compress_type, info.external_attr
            zout.writestr(keep, data)
    if settings_in and not sdk_done:
        sys.exit("the account SDK host list was not found in this APK")
    aligned = out + ".aligned"
    subprocess.run([os.path.join(tools, "zipalign.exe" if os.name == "nt" else "zipalign"), "-p", "-f", "4", tmp, aligned], check=True)
    os.remove(tmp)
    r = subprocess.run(["java", "-jar", os.path.join(tools, "lib", "apksigner.jar"), "sign", "--ks", ks,
                        "--ks-pass", "file:" + pw, "--out", out, aligned], capture_output=True, text=True)
    os.remove(aligned)
    if r.returncode:
        sys.exit("signing failed: " + r.stderr.strip()[:400])
    if os.path.exists(out + ".idsig"):
        os.remove(out + ".idsig")
    print(f"wrote {out} ({os.path.getsize(out) // (1 << 20)} MB)")


if __name__ == "__main__":
    main()
