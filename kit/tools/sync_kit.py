"""Copy the files a kit is made of into the server repository's kit/ folder, so they are under
version control with the server.

    python -I tools/sync_kit.py

The working copies stay where they are (next to server/); kit/ in the repository is a copy with
the same layout: kit/SETUP.md, kit/guide/, kit/*.cmd, kit/*.sh, kit/tools/... Files that are no longer part
of the kit are removed from kit/. Game files, keys and analysis tools are never copied.
"""
import os
import shutil
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import make_bundle as mb  # noqa: E402  (the kit's file lists)

ROOT = mb.ROOT
DEST = os.path.join(ROOT, "server", "kit")


def wanted():
    rels = ["SETUP.md", "start-server.sh", "download-data.sh", *mb.CLICK]
    rels += [os.path.join("tools", t) for t in mb.TOOLS]
    rels += [os.path.join("tools", n) for n in ("make_bundle.py", "sync_kit.py")]
    for folder in ("guide", os.path.join("tools", "device"), os.path.join("tools", "patcher", "src")):
        rels += [os.path.join(folder, n) for n in sorted(os.listdir(os.path.join(ROOT, folder)))]
    rels += [os.path.join("tools", "patcher", n) for n in ("Cargo.toml", "Cargo.lock")]
    return rels


def main():
    rels = wanted()
    for rel in rels:
        src = os.path.join(ROOT, rel)
        if not os.path.isfile(src):
            sys.exit(f"missing: {rel}")
        if rel.lower().endswith(mb.SECRET_ENDS):
            sys.exit(f"refused: {rel} looks like a secret")
        dst = os.path.join(DEST, rel)
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        shutil.copyfile(src, dst)
    keep = {os.path.normcase(os.path.join(DEST, r)) for r in rels}
    keep.add(os.path.normcase(os.path.join(DEST, "README.md")))
    removed = 0
    for folder, _, names in os.walk(DEST):
        for n in names:
            p = os.path.join(folder, n)
            if os.path.normcase(p) not in keep:
                os.remove(p)
                removed += 1
    print(f"kit/: {len(rels)} files copied, {removed} old ones removed")


if __name__ == "__main__":
    main()
