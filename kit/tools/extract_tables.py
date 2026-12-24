"""Write the game's data tables from the local CDN mirror to local/tables, for the local server.

    .venv\\Scripts\\python.exe -I tools/extract_tables.py [mirror_root] [out_dir]

The maindata bundle has one extra byte before its UnityFS header; with it dropped UnityPy reads it.
Each TextAsset is written as <name>.bytes. Nothing here goes into the server repo.
"""
import glob, os, sys
import UnityPy

root = sys.argv[1] if len(sys.argv) > 1 else 'cdn/bb-download.pinkcore.net/bundle'
out = sys.argv[2] if len(sys.argv) > 2 else 'local/tables'
found = sorted(glob.glob(os.path.join(root, '*', '*', 'Android', 'maindata_assets_all_*.bundle')))
if not found:
    sys.exit(f'no maindata bundle under {root}')
os.makedirs(out, exist_ok=True)
env = UnityPy.load(open(found[-1], 'rb').read()[1:])
n = 0
for o in env.objects:
    if o.type.name == 'TextAsset':
        d = o.read()
        s = d.m_Script
        b = s.encode('utf-8', 'surrogateescape') if isinstance(s, str) else bytes(s)
        open(os.path.join(out, d.m_Name + '.bytes'), 'wb').write(b)
        n += 1
print(f'{n} tables from {os.path.basename(found[-1])} -> {out}')
