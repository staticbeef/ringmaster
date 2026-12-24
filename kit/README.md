# Kit files

Everything a release kit holds besides the server program: the guide, the one-click start
files, the tools they run, and the source of the patcher app.

In a kit these files sit one level up, next to the `server` folder:

```
SETUP.md, *.cmd, *.sh      guide and one-click starts
tools/                     setup, play, serve, download, patch, kit builder
tools/patcher/             the patcher app (Rust, window and command line)
tools/client-helper/       the small library the patched game carries, source and build
server/                    the server program and its files
```

The scripts look for `server`, `local`, `cdn` and `apk` beside the `tools` folder, so they
are not run from here. `tools/make_bundle.py` builds a kit for one system; `tools/sync_kit.py`
copies the working files into this folder. `SETUP.md` is the guide for whoever uses a kit.

No game files, keys or saves are in here. `tools/cdn_files.txt` lists the names, sizes and
checksums of the game's public content files for the download tool; it holds no content.
