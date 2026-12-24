"""Check the files of the two packages against their lists (kit.sha256, data.sha256).

    python -I tools/verify_pack.py

Run it in the folder both packages were unpacked into. It reads every file a list names and
says which are missing or damaged. Files that are in no list (your keys, saves, patched
bundles) are not looked at.
"""
import hashlib
import os
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def main():
    problems = 0
    for name, what in (("kit.sha256", "server kit"), ("data.sha256", "game data")):
        path = os.path.join(ROOT, name)
        if not os.path.exists(path):
            print(f"{what}: {name} is not here, so this package is missing or was unpacked elsewhere")
            problems += 1
            continue
        lines = [l.rstrip("\n").split("  ", 1) for l in open(path, encoding="utf-8") if l.strip()]
        print(f"{what}: checking {len(lines)} files ...", flush=True)
        missing, damaged = [], []
        for want, rel in lines:
            full = os.path.join(ROOT, *rel.split("/"))
            if not os.path.isfile(full):
                missing.append(rel)
                continue
            h = hashlib.sha256()
            with open(full, "rb") as f:
                while chunk := f.read(1 << 20):
                    h.update(chunk)
            if h.hexdigest() != want:
                damaged.append(rel)
        for label, rels in (("missing", missing), ("damaged", damaged)):
            for rel in rels[:20]:
                print(f"  {label}: {rel}")
            if len(rels) > 20:
                print(f"  ... and {len(rels) - 20} more {label}")
        if missing or damaged:
            print(f"{what}: {len(missing)} missing, {len(damaged)} damaged. Copy the package again.")
            problems += 1
        else:
            print(f"{what}: all files are complete")
    sys.exit(1 if problems else 0)


if __name__ == "__main__":
    main()
