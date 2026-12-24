"""Make the two packages a friend needs to run the local server.

    python -I tools/make_bundle.py kit  <new folder> [--zip] [--os <system>] [--image <image>]
    python -I tools/make_bundle.py data <new folder> [--no-cdn] [--no-apk]
    python -I tools/make_bundle.py all  <new folder> [--no-cdn] [--no-apk]

kit   Our own files, about 20 MB. Fine to attach to a release of the private repository.
        SETUP.md, kit.sha256, the one-click start files, the patcher program
        server/   the server program, news.json, mail.json, codes.example.json, README.md,
                  CHANGELOG.md, LICENSE, .env.example
        tools/    setup.py, play.py, serve.py, patch_apk.py, verify_pack.py and what they use
        local/    reruns.json, banners.json
      --os windows (default) | linux | macos-arm | macos-intel picks the system the program is
      built for. Windows is built here; the others are built in a container (Docker), Linux in
      rust:1-bookworm, macOS in the cross-build image named by --image or NUC_MAC_IMAGE.
      --zip also writes <new folder>.zip (Windows) or <new folder>.tar.gz (the others).

data  The game's own files, about 12 GB. Not ours: hand it over privately, never upload it to
      GitHub or any public place.
        data.sha256
        local/    tables/, login_bg.jpg (picture behind the login page)
        apk/      the game APK (--no-apk leaves it out)
        cdn/      the CDN mirror (--no-cdn leaves it out)

all   Both in one folder, for a drive handed over in person.

Both packages unpack into the same folder; the layout is the one used here, so every default
path works. kit.sha256 and data.sha256 list every file with its SHA-256; tools/verify_pack.py
checks them on the other PC.

Never copied: local/tls (keys; each PC makes its own with tools/setup.py), local/device.json,
local/patched (rebuilt by setup.py so its dates can be changed first), server/data (saves and
accounts: nuc.db and the old JSON files), .env, captures, analysis files and specs.
"""
import hashlib
import os
import shutil
import subprocess
import sys
import tarfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOOLS = ["nucenv.py", "setup.py", "play.py", "serve.py", "fetch_data.py", "cdn_files.txt", "verify_pack.py", "nuc_device.py", "swap_pin.py", "make_ca.py",
         "make_server_key.py", "extract_tables.py", "patch_tables.py", "patch_apk.py", "requirements.txt",
         os.path.join("client-helper", "libnuchelper.so"), os.path.join("client-helper", "nuchelper.c"),
         os.path.join("client-helper", "build.cmd")]
SERVER = ["news.json", "mail.json", "codes.example.json", "README.md", "CHANGELOG.md", ".env.example", "LICENSE"]
LOCAL = ["reruns.json", "banners.json"]
CLICK = ["Setup.cmd", "Play.cmd", "Start server.cmd", "Start server for phones.cmd", "Check files.cmd",
         "Download game data.cmd"]
UNIX = {"linux": None, "macos-arm": "aarch64", "macos-intel": "x86_64"}
SECRET_ENDS = (".key", ".pem", "accounts.json", "players.json", "sdk.json", ".json.imported", ".db", ".db-wal",
               ".db-shm", ".env")


def copy(rel, dest, required=True):
    src = os.path.join(ROOT, rel)
    if not os.path.exists(src):
        if required:
            sys.exit(f"missing: {rel}")
        print(f"skipped (not here): {rel}")
        return
    dst = os.path.join(dest, rel)
    os.makedirs(os.path.dirname(dst), exist_ok=True)
    if os.path.isdir(src):
        shutil.copytree(src, dst, ignore=shutil.ignore_patterns("__pycache__", "*.log"))
    else:
        shutil.copy2(src, dst)
    print(f"copied {rel}")


def build_windows(crate, name):
    """A Windows program of ours (crate folder under the project, program name), built here."""
    sdir = os.path.join(ROOT, crate)
    # A separate build whose program does not carry this PC's folder names (they hold the
    # Windows user name): the compiler is told to write short stand-ins instead.
    home = os.path.expanduser("~")
    cargo_home = os.environ.get("CARGO_HOME") or os.path.join(home, ".cargo")
    rustup_home = os.environ.get("RUSTUP_HOME") or os.path.join(home, ".rustup")
    target = os.path.join(sdir, "target", "kit")
    env = dict(os.environ, CARGO_TARGET_DIR=target,
               RUSTFLAGS=" ".join(f"--remap-path-prefix={a}={b}" for a, b in
                                  ((cargo_home, "cargo"), (rustup_home, "rustup"), (home, "home"), (ROOT, "."))))
    print(f"building {name} for the kit (several minutes the first time) ...")
    if subprocess.run(["cargo", "build", "--release", "--locked"], cwd=sdir, env=env).returncode != 0:
        sys.exit("the build failed")
    return os.path.join(target, "release", name + ".exe")


def build_unix(system, crate, name):
    """A Linux or macOS program of ours, built in a container from packages fetched here (the
    container needs no network). The crate's parent folder is what the container sees."""
    sdir = os.path.join(ROOT, crate)
    base = os.path.basename(sdir)
    # Fetched once per Cargo.lock: rewriting the folder right before a container reads it has
    # made builds fail on Windows, where the container sees the change late.
    lock, stamp = os.path.join(sdir, "Cargo.lock"), os.path.join(sdir, "target", "vendor.lock")
    same = os.path.exists(stamp) and open(stamp, "rb").read() == open(lock, "rb").read()
    if not same or not os.path.isdir(os.path.join(sdir, "target", "vendor")):
        print("fetching the packages for the container build ...")
        if subprocess.run(["cargo", "vendor", "--locked", os.path.join(sdir, "target", "vendor")], cwd=sdir,
                          capture_output=True).returncode != 0:
            sys.exit("cargo vendor failed")
        shutil.copyfile(lock, stamp)
    with open(os.path.join(sdir, "target", "vendor.toml"), "w", newline="\n") as f:
        f.write(f'[source.crates-io]\nreplace-with = "vendored"\n\n[source.vendored]\ndirectory = "/src/{base}/target/vendor"\n')
    cargo = ["cargo", "build", "--release", "--locked", "--offline", "--config", f"/src/{base}/target/vendor.toml"]
    arch = UNIX[system]
    if arch is None:
        image, sub, env, out = "rust:1-bookworm", "linux", [], os.path.join("linux", "release")
    else:
        image = opt("--image") or os.environ.get("NUC_MAC_IMAGE") or sys.exit(
            "macOS needs a cross-build image (Rust with the Apple targets and an osxcross toolchain): name it with --image or NUC_MAC_IMAGE")
        tool = opt("--toolchain", "apple-darwin23.5")
        env = ["-e", f"CARGO_TARGET_{arch.upper()}_APPLE_DARWIN_LINKER={arch}-{tool}-clang",
               "-e", f"CC_{arch}_apple_darwin={arch}-{tool}-clang", "-e", f"AR_{arch}_apple_darwin={arch}-{tool}-ar"]
        cargo += ["--target", f"{arch}-apple-darwin"]
        sub, out = "mac", os.path.join("mac", f"{arch}-apple-darwin", "release")
    print(f"building {name} for {system} in {image} (several minutes the first time) ...")
    run = ["docker", "run", "--rm", "-v", f"{os.path.dirname(sdir)}:/src", "-e", f"CARGO_TARGET_DIR=/src/{base}/target/{sub}",
           *env, "-w", f"/src/{base}", image, *cargo]
    if subprocess.run(run, env=dict(os.environ, MSYS_NO_PATHCONV="1")).returncode != 0:
        sys.exit("the container build failed")
    return os.path.join(sdir, "target", out, name)


def build(system, crate, name):
    """Builds one program and refuses it if it still carries this PC's folder or user names."""
    exe = build_windows(crate, name) if system == "windows" else build_unix(system, crate, name)
    if not os.path.exists(exe):
        sys.exit(f"no {name} after the build")
    home = os.path.expanduser("~")
    blob = open(exe, "rb").read().lower()
    for word in {home, ROOT, os.sep + os.path.basename(home) + os.sep}:
        for form in {word, word.replace("\\", "/")}:
            if form.lower().encode() in blob:
                sys.exit(f"STOP: {name} still carries {form!r} from this PC; do not share it")
    return exe


def opt(name, default=None):
    a = sys.argv[1:]
    return a[a.index(name) + 1] if name in a and a.index(name) + 1 < len(a) else default


def kit(dest, system):
    sdir = os.path.join(ROOT, "server")
    exe = build(system, "server", "nuc-server")
    patcher = build(system, os.path.join("tools", "patcher"), "ringmaster-patcher")
    head = subprocess.run(["git", "-C", sdir, "log", "-1", "--format=%h"], capture_output=True, text=True).stdout.split()
    dirty = subprocess.run(["git", "-C", sdir, "status", "--porcelain"], capture_output=True, text=True).stdout.strip()
    if dirty:
        print("WARNING: server/ has uncommitted changes; the exe may not match any commit")

    os.makedirs(os.path.join(dest, "server"), exist_ok=True)
    name = "nuc-server.exe" if system == "windows" else "nuc-server"
    shutil.copy2(exe, os.path.join(dest, "server", name))
    print(f"copied server/{name} for {system}" + (f" (commit {head[0]})" if head else ""))
    pname = "Ringmaster Patcher.exe" if system == "windows" else "ringmaster-patcher"
    shutil.copy2(patcher, os.path.join(dest, pname))
    print(f"copied {pname}")
    copy("SETUP.md", dest)
    for n in (CLICK if system == "windows" else ["start-server.sh", "download-data.sh"]):
        copy(n, dest)
    for n in SERVER:
        copy(os.path.join("server", n), dest)
    for n in TOOLS:
        copy(os.path.join("tools", n), dest)
    copy(os.path.join("tools", "device"), dest)
    for n in LOCAL:
        copy(os.path.join("local", n), dest, required=False)


def data(dest):
    copy(os.path.join("local", "tables"), dest)
    copy(os.path.join("local", "login_bg.jpg"), dest, required=False)
    if "--no-apk" not in sys.argv:
        copy("apk", dest)
    if "--no-cdn" not in sys.argv:
        print("copying cdn (about 12 GB) ...")
        copy(os.path.join("cdn", "bb-download.pinkcore.net"), dest)
        copy(os.path.join("cdn", "cdn-aussetzen-bb.pinkcore.net"), dest)


def files_under(dest):
    out = []
    for d, _, fs in os.walk(dest):
        out += [os.path.relpath(os.path.join(d, f), dest).replace(os.sep, "/") for f in fs]
    return sorted(out)


def write_sums(dest, name, rels):
    """One line per file: SHA-256, two spaces, path with forward slashes (the sha256sum format)."""
    total = 0
    with open(os.path.join(dest, name), "w", encoding="utf-8", newline="\n") as out:
        for rel in rels:
            h = hashlib.sha256()
            with open(os.path.join(dest, rel), "rb") as f:
                while chunk := f.read(1 << 20):
                    h.update(chunk)
                    total += len(chunk)
            out.write(f"{h.hexdigest()}  {rel}\n")
    print(f"wrote {name}: {len(rels)} files, {total / 1e6:,.0f} MB")


def main():
    raw, args, skip = sys.argv[1:], [], False
    for a in raw:
        if skip:
            skip = False
        elif a in ("--os", "--image", "--toolchain"):
            skip = True
        elif not a.startswith("--"):
            args.append(a)
    if len(args) != 2 or args[0] not in ("kit", "data", "all"):
        sys.exit(__doc__)
    what, dest = args[0], os.path.abspath(args[1])
    drive = os.path.splitdrive(dest)[0]
    if drive and not os.path.exists(drive + os.sep):
        sys.exit(f"there is no drive {drive} on this PC; give a folder on a drive that exists")
    if os.path.exists(dest) and os.listdir(dest):
        sys.exit(f"{dest} exists and is not empty; give a new folder")

    done = []
    system = opt("--os", "windows")
    if system != "windows" and system not in UNIX:
        sys.exit("--os takes windows, linux, macos-arm or macos-intel")
    if what in ("kit", "all"):
        kit(dest, system)
        done = files_under(dest)
        write_sums(dest, "kit.sha256", done)
    if what in ("data", "all"):
        data(dest)
        skip = set(done) | {"kit.sha256"}
        write_sums(dest, "data.sha256", [r for r in files_under(dest) if r not in skip])

    bad = [os.path.join(d, f) for d, _, fs in os.walk(dest) for f in fs if f.lower().endswith(SECRET_ENDS)]
    if bad:
        sys.exit("STOP, do not share this folder; secret or save files were copied:\n" + "\n".join(bad))
    print(f"\n{what} ready: {dest}\nno keys, saves or accounts are in it")
    if what != "kit":
        print("the data package holds the game's own files: hand it over privately, never upload it publicly")
    if what == "kit" and "--zip" in sys.argv:
        if system == "windows":
            print("wrote " + shutil.make_archive(dest, "zip", dest))
        else:
            def mode(info):  # made on Windows: say which files are programs
                info.uid = info.gid = 0
                info.uname = info.gname = ""
                info.mode = 0o755 if info.isdir() or info.name.endswith(("/nuc-server", "/ringmaster-patcher", ".sh")) else 0o644
                return info
            with tarfile.open(dest + ".tar.gz", "w:gz") as tar:
                tar.add(dest, arcname=os.path.basename(dest), filter=mode)
            print("wrote " + dest + ".tar.gz")


if __name__ == "__main__":
    main()
