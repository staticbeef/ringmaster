"""Download the game's content files from its public CDN into cdn/, so the local server can serve them.

    python -I tools/fetch_data.py [--yes] [--workers 6] [--dest <folder>] [--check]
    python -I tools/fetch_data.py --make-list       (whoever makes the kit: writes the list)

The files and their checksums are named in tools/cdn_files.txt, which pins the exact content
of game version 5.6.0 that the server was built against (the bundle files; the small version
and config files are written by the server itself). Every file is checked against the
list after it arrives. Files that are already here and have the right size are skipped, so the
download can be stopped and started again. --check also compares the checksum of files that
are already here (slow: it reads everything).

Only plain downloads of public files, the same ones the game asks for. No account is used and
nothing is sent. This needs Python and nothing else. The game's APK is not on the CDN: bring
your own copy.

If the CDN no longer has a file, it is named at the end; the content then has to come from
someone who has the data package.
"""
import concurrent.futures
import hashlib
import os
import shutil
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
LIST = os.path.join(ROOT, "tools", "cdn_files.txt")
HOST = "bb-download.pinkcore.net"
UA = "UnityPlayer/2022.3.62f3 (UnityWebRequest/1.0, libcurl/8.10.1-DEV)"


def opt(name, default=None):
    a = sys.argv[1:]
    return a[a.index(name) + 1] if name in a and a.index(name) + 1 < len(a) else default


def sha256_of(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


def make_list(dest):
    """Write the list from the mirror on this PC (sorted, so it is the same every time)."""
    base = os.path.join(dest, HOST)
    rows = []
    for folder, _, names in os.walk(base):
        for n in names:
            if n.endswith(".part"):
                continue
            p = os.path.join(folder, n)
            if not os.path.relpath(p, base).replace(os.sep, "/").startswith("bundle/"):
                continue  # version and config files: the server writes those itself
            rows.append((os.path.relpath(p, base).replace(os.sep, "/"), os.path.getsize(p), p))
    rows.sort()
    if not rows:
        sys.exit(f"no files under {base}")
    with open(LIST, "w", encoding="utf-8", newline="\n") as f:
        f.write(f"# {HOST}: sha256, size, path. Made by fetch_data.py --make-list.\n")
        for i, (rel, size, p) in enumerate(rows, 1):
            f.write(f"{sha256_of(p)} {size} {rel}\n")
            if i % 500 == 0:
                print(f"  {i}/{len(rows)}", flush=True)
    print(f"wrote {LIST}: {len(rows)} files, {sum(r[1] for r in rows) / 1e9:.2f} GB")


def read_list():
    if not os.path.exists(LIST):
        sys.exit("tools/cdn_files.txt is missing: this kit does not carry the file list")
    rows = []
    with open(LIST, encoding="utf-8") as f:
        for line in f:
            if line.startswith("#") or not line.strip():
                continue
            digest, size, rel = line.rstrip("\n").split(" ", 2)
            parts = rel.split("/")
            if rel.startswith("/") or ".." in parts or "\\" in rel or ":" in rel or len(digest) != 64:
                sys.exit(f"bad line in tools/cdn_files.txt: {rel[:60]}")
            rows.append((digest, int(size), rel))
    return rows


class Progress:
    def __init__(self, files, size):
        self.lock = threading.Lock()
        self.files, self.size = files, size
        self.done_files = self.done_bytes = 0
        self.failed = []
        self.start = self.last = time.time()

    def add(self, n):
        with self.lock:
            self.done_bytes += n
            now = time.time()
            if now - self.last >= 1:
                self.last = now
                self.show()

    def show(self, end="\r"):
        dt = max(time.time() - self.start, 1e-3)
        left = (self.size - self.done_bytes) / max(self.done_bytes / dt, 1)
        eta = f"{int(left // 3600)}h {int(left % 3600 // 60):02}m" if left >= 3600 else f"{int(left // 60)}m {int(left % 60):02}s"
        print(f"  {self.done_files}/{self.files} files  {self.done_bytes / 1e9:6.2f} of {self.size / 1e9:.2f} GB  "
              f"{self.done_bytes / 1e6 / dt:5.1f} MB/s  about {eta} left   ", end=end, flush=True)


def fetch_one(dest, row, prog, stop):
    digest, size, rel = row
    path = os.path.join(dest, HOST, *rel.split("/"))
    url = f"https://{HOST}/{urllib.parse.quote(rel)}"
    os.makedirs(os.path.dirname(path), exist_ok=True)
    tmp, why = path + ".part", ""
    for attempt in range(4):
        if stop.is_set():
            return
        got, h = 0, hashlib.sha256()
        try:
            req = urllib.request.Request(url, headers={"User-Agent": UA, "X-Unity-Version": "2022.3.62f3"})
            with urllib.request.urlopen(req, timeout=120) as r, open(tmp, "wb") as out:
                while not stop.is_set():
                    block = r.read(1 << 18)
                    if not block:
                        break
                    out.write(block)
                    h.update(block)
                    got += len(block)
                    prog.add(len(block))
            if stop.is_set():
                break
            if got != size or h.hexdigest() != digest:
                raise IOError("the file on the CDN differs from the list" if got == size else f"got {got} of {size} bytes")
            os.replace(tmp, path)
            with prog.lock:
                prog.done_files += 1
            return
        except urllib.error.HTTPError as e:
            why = f"HTTP {e.code}"
            prog.add(-got)
            if e.code in (403, 404, 410):
                break  # gone: trying again does not help
        except Exception as e:  # noqa: BLE001
            why = str(e)[:120]
            prog.add(-got)
        time.sleep(2 * (attempt + 1))
    if os.path.exists(tmp):
        os.remove(tmp)
    if not stop.is_set():
        with prog.lock:
            prog.failed.append((rel, why))


def main():
    if "-h" in sys.argv[1:] or "--help" in sys.argv[1:]:
        sys.exit(__doc__)
    dest = os.path.abspath(opt("--dest", os.path.join(ROOT, "cdn")))
    if "--make-list" in sys.argv[1:]:
        return make_list(dest)
    rows = read_list()
    limit = opt("--limit")
    if limit:  # for trying the tool out: only the N smallest files
        rows = sorted(rows, key=lambda r: r[1])[:int(limit)]
    check = "--check" in sys.argv[1:]

    todo, have = [], 0
    print(f"checking what is already in {dest} ...", flush=True)
    for row in rows:
        path = os.path.join(dest, HOST, *row[2].split("/"))
        if os.path.exists(path) and os.path.getsize(path) == row[1] and (not check or sha256_of(path) == row[0]):
            have += 1
        else:
            todo.append(row)
    size = sum(r[1] for r in todo)
    print(f"{len(rows)} files in the list, {have} already here, {len(todo)} to download ({size / 1e9:.2f} GB)")
    if not todo:
        print("Everything is here.")
        return
    os.makedirs(dest, exist_ok=True)
    free = shutil.disk_usage(dest).free
    if free < size + (1 << 30):
        sys.exit(f"not enough room on this drive: {free / 1e9:.1f} GB free, {size / 1e9:.1f} GB needed")
    if "--yes" not in sys.argv[1:]:
        print(f"This downloads {size / 1e9:.2f} GB from the game's public CDN ({HOST}).")
        if input("Start? [Y/n] ").strip().lower() not in ("", "y", "yes"):
            sys.exit("nothing downloaded")

    todo.sort(key=lambda r: r[1])
    prog, stop = Progress(len(todo), size), threading.Event()
    workers = max(1, min(16, int(opt("--workers", "6"))))
    with concurrent.futures.ThreadPoolExecutor(workers) as ex:
        futures = [ex.submit(fetch_one, dest, row, prog, stop) for row in todo]
        try:
            for f in concurrent.futures.as_completed(futures):
                f.result()
        except KeyboardInterrupt:
            stop.set()
            for f in futures:
                f.cancel()
            print("\nstopped: run it again to go on where it left off")
            sys.exit(1)
    prog.show(end="\n")
    if prog.failed:
        gone = [rel for rel, why in prog.failed if why in ("HTTP 403", "HTTP 404", "HTTP 410")]
        print(f"{len(prog.failed)} files did not arrive:")
        for rel, why in prog.failed[:20]:
            print(f"  {rel.rsplit('/', 1)[-1]}: {why}")
        if len(prog.failed) > 20:
            print(f"  ... and {len(prog.failed) - 20} more")
        if gone:
            print(f"{len(gone)} of them are no longer on the CDN: they have to come from someone with the data package.")
        if len(gone) < len(prog.failed):
            print("Run this again to retry the others.")
        sys.exit(1)
    print(f"Done: {prog.done_files} files. The server reads the game tables from them on its next start.")


if __name__ == "__main__":
    main()
