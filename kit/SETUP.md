# NUC local server: setup

This folder runs NUCarnival 5.6.0 on your own PC against a local server. The game is cut off from
the internet the whole time; nothing goes to the real servers and no real account is used.

Two commands do everything: `setup.py` once, `play.py` every time.

## What you need

- Windows 10 or 11 with room for this folder (about 12 GB), the emulator, and the game's own
  download inside the emulator on top of that.
- **MuMu Player** (the version with Android 15; that is what this was tested on).
- **Python 3.11 or newer** from python.org. Tick "Add python.exe to PATH" in its installer.
- Both packages, the small **kit** and the large **data** package, unpacked into the same folder,
  anywhere on disk. Do not rename the folders inside it. To check that nothing was lost or
  damaged on the way:

  ```powershell
  python -I tools\verify_pack.py
  ```

  It should end with "all files are complete" for both packages.

You do not need Rust, adb or openssl. The server is already built (`server\nuc-server.exe`) and
MuMu brings its own adb.

## One-time setup

1. **Make an emulator.** In MuMu, create a new Android 15 instance and start it. Use a fresh one
   just for this.
2. **Turn on root.** In the instance's MuMu settings, switch on the root permission option (under
   "Other" in the version tested) and restart the instance. Then open the root manager app inside
   Android (KernelSU in the version tested) and allow "Shell" as a superuser. `setup.py` tells you
   if this is still missing.
3. **Install the Python packages.** Open PowerShell in this folder:

   ```powershell
   python -m pip install -r tools\requirements.txt
   ```

4. **Run setup.**

   ```powershell
   python -I tools\setup.py
   ```

   It finds adb and the emulator, checks root, installs the game from `apk\` (without starting
   it), makes your own certificates and keys in `local\tls`, and builds the patched event files.
   It ends with "Setup done". If it stops, it says what to fix; run it again afterwards.

   Steps 3 and 4 in one go: double-click **`Setup.cmd`**.

Never start the game from its icon. Always use `play.py`, which puts the network block on first.

## Getting the game content without the data package

The server hands the game its content files (about 13 GB). If nobody gave you the data
package, download them from the game's public CDN: double-click **`Download game data.cmd`**,
or on Linux and macOS run `./download-data.sh`. The same as a command:

```powershell
python -I tools\fetch_data.py
```

- It downloads exactly the files of game version 5.6.0 named in `tools\cdn_files.txt` and
  checks every one against its checksum. It can be stopped and started again.
- Only whoever runs the server needs this. Players who connect to that server need nothing.
- It needs Python and nothing else. No account is used and nothing is sent.
- The game's APK is not part of it: bring your own copy and put it in `apk\`.
- If the CDN stops carrying a file one day, the tool names it, and the content then has to
  come from someone who has the data package.

## Playing

With the emulator running:

```powershell
python -I tools\play.py
```

Or double-click **`Play.cmd`**, which does the same.

It starts the server in its own window, blocks the game's network, launches the game and prepares
it. Wait for **"Ready: tap the title screen and log in"**, then tap the screen.

- The first launch downloads about 1.4 GB of game data from your PC (from `cdn\`).
- On the login page, type a player name and, if you like, a password, or choose guest. It is a
  local page; nothing leaves the PC. The first password typed for a name becomes its password
  and is asked for from then on. A server started for the network (`Start server for
  phones.cmd`) wants a password for every name. Forgot it? The host runs
  `nuc-server admin password <name> --clear` in the `server` folder, and the next password
  typed for the name becomes the new one.
- By default every screen is open at once (top level, story cleared, allies maxed). For a normal
  playthrough from the start, use `python -I tools\play.py --unlocks off`. The shop is free and
  gems stay full either way.
- To stop: close the game, then press Ctrl+C in the server window. Your save is in
  `server\data\nuc.db`. For a copy of it while the server runs:
  `server\nuc-server.exe admin backup my-save.db` (run inside the `server` folder).

Run `play.py` again after every restart of the emulator or the game. The network block and the
key swap do not survive a restart, and `play.py` redoes both.

### After the first download: push the event files once

The reruns and custom banners need a few files copied onto the emulator. After the first launch
has finished downloading, close the game and run:

```powershell
python -I tools\patch_tables.py --push
```

Then start again with `play.py`. Do the same after any change to `local\reruns.json` or
`local\banners.json`.

## Playing on a phone (no root, same network) - experimental

This has only been tested on an emulator so far, not on a real phone. Read the limits first.

**Whoever runs the server:**

1. Start the server open to the network: double-click **`Start server for phones.cmd`**
   (Linux and macOS: `./start-server.sh --network`).
2. It prints this machine's addresses, the two ports, and a **server code**: one long line
   that starts with `RM1-`. The code holds the address, the ports and the server's public key.
   It is safe to send to whoever will patch the game; the `.key` files in `local\tls` never are.
   Allow the server in the Windows Firewall prompt for private networks only.

**Whoever makes the patched game** (any PC; nothing to install):

1. Start **`Ringmaster Patcher.exe`** (Linux and macOS: `ringmaster-patcher`).
2. Pick the game's APK file, or drop it on the window.
3. Press **Paste code** and paste the server code. That fills in the address, the ports and
   the key. You can also type them in: the key is the text of the server's
   `local\tls\pin_hex.txt`.
4. Press **Patch game**. It takes a few seconds and writes a new file next to the original.

The patched game carries that server's address and key, so it works with that one server and
connects to nothing else. Make a new one if the address or the key changes. A name instead of
an address works, but it is looked up once, when patching, and today's address is stored.

The patcher signs the game with a key it makes on first use and keeps on that computer.
Android only installs an update over an installed game when both were signed with the same
key, so patch updates on the same computer, or uninstall the game on the phone first.

The same from a command line, for scripts:

```powershell
& ".\Ringmaster Patcher.exe" --apk game.apk --out game-local.apk --code RM1-...
```

`tools\patch_apk.py` is the older Python patcher. It does the same but needs Python, Java and
the Android build tools, and it signs with its own, different key.

**On the phone** (arm64, on the same Wi-Fi):

1. Uninstall the original game if it is installed, then install `nuc-local.apk`.
2. Start it. The first run downloads about 1.4 GB from the PC.
3. If the server runs reruns or custom banners: after that first download, close the game and,
   with the phone on USB debugging, run on the PC
   `python -I tools\patch_tables.py --push` (set `NUC_DEVICE` to the phone's adb serial). Then
   start the game again. Without this the title screen hangs on "LOADING".

**Limits, honestly:**

- The emulator setup blocks the game's network in the system itself. A phone has no such block.
  The patched game refuses outside connections from inside its own process, which covers ordinary
  code but not code that talks to the system directly. Treat it as "very likely contained", not
  "guaranteed".
- Only use it on the home network with the server running. Away from it the game simply fails to
  connect, but that has not been tested either.
- Do not tap links that leave the game.

## Events and dates

`local\reruns.json` lists which past events run and from when (game time, UTC+8). An event runs for
its original length from the start date given, so the dates in the copy you received may already
be over. To run them again, move the `start` dates to today or a few days back, then:

```powershell
python -I tools\patch_tables.py --push
```

and restart the server (close its window, run `play.py`). `local\banners.json` holds the banners on
the Bulletin board with their own start and end dates.

## If something goes wrong

| What you see | What to do |
| --- | --- |
| `no emulator answers on adb` | Start the MuMu instance, wait for its home screen, run again. |
| `more than one emulator is running` | Put the right one in `local\device.json`, e.g. `{"device": "127.0.0.1:16384"}`. The port is 16384 + 32 x the instance number in MuMu's multi-instance window. |
| `adb has no root` | Step 2 above: root on, restart, allow "Shell" in the root manager app. |
| `NETWORK BLOCK NOT ACTIVE` or `device setup failed` | The game was not launched. Do not start it by hand. Check root, restart the emulator, run `play.py` again. |
| `could not swap the key` | Close the game and run `play.py` again. If it keeps failing, your MuMu or game version differs from the tested one; send the message it printed. |
| Login says the connection failed | You tapped before "Ready". Run `play.py` again and wait for it. |
| `the server did not start` | Read the server window. Most often another program holds port 8443, or `setup.py` was not run. |
| A screen shows an error or hangs | Note what you tapped. `server\data\requests.log` has every call the game made; lines with 404 or `UNHANDLED` are what to report. |

## Rules

- Do not tap links that leave the game (Discord, Facebook, X, the official website, the Privacy
  page). They open in the emulator's browser, which is not behind the game's block.
- Do not sign in with a real game account anywhere. There is no need to and no way to use one.
- `local\tls` holds your private keys. Never share that folder. Everyone makes their own.
- Use the emulator instance for this only.

## The server alone, and on Linux or macOS

The emulator steps (`Setup.cmd`, `Play.cmd`) are for Windows with MuMu. The server itself also
runs on Linux and macOS, for example to host it for phones with the patched game. Each system
has its own kit with the program built for it.

- Windows: double-click **`Start server.cmd`** (this PC only) or
  **`Start server for phones.cmd`** (the network).
- Linux and macOS, in the unpacked folder:

  ```
  python3 -m pip install -r tools/requirements.txt
  ./start-server.sh --network
  ```

  Leave out `--network` to answer this machine only.

On its first start it makes that machine's own keys in `local/tls` and reads the game tables
from the data package. Other options go to the server, for example `--unlocks off`.
On macOS the first start may be stopped by Gatekeeper because the program is not signed by
Apple: allow it under System Settings, Privacy & Security, or run
`xattr -d com.apple.quarantine server/nuc-server` once.

## What is in the folder

| Folder | What |
| --- | --- |
| `server\` | The server program, `news.json` and `mail.json` (in-game news and mail, re-read live), `README.md` (every feature and option). After the first run, `data\` with saves and the request log. |
| `Ringmaster Patcher.exe` | The patcher: makes a copy of the game that connects to a server you name. Needs nothing installed. |
| `tools\` | `setup.py`, `play.py`, `serve.py`, `patch_apk.py`, `verify_pack.py` and the scripts they call. |
| `*.cmd`, `start-server.sh` | One-click starts: `Setup`, `Play`, `Start server`, `Start server for phones`, `Check files`. |
| `local\` | `reruns.json`, `banners.json`, the game tables. After setup: `tls\` (keys), `patched\`, `device.json`. |
| `cdn\` | Copy of the game's download files, served by the local server. |
| `apk\` | The game, version 5.6.0. Other versions will not work. |

## For whoever makes the packages

There are two packages, and they unpack into the same folder. Use any new folder on a drive
with room for it; the paths below are examples:

```powershell
python -I tools\make_bundle.py kit I:\nuc-release\kit --zip
```

```powershell
python -I tools\make_bundle.py data I:\nuc-release\data
```

- **kit** (about 20 MB): the server program, the tools, the one-click files and this guide.
  These are our own files. `--os linux`, `--os macos-arm` and `--os macos-intel` make the kit
  for another system (built in Docker; the macOS ones need a cross-build image, named with
  `--image`).
  `--zip` also writes `I:\nuc-release\kit.zip`, which can be attached to a release of the private
  repository.
- **data** (about 12 GB): the game's files, that is `cdn\`, `apk\`, `local\tables` and the login
  background picture. They are not ours. Hand this package over privately (a drive, a share on
  your own network, a private link) and never upload it to GitHub or any public place.
  `--no-cdn` and `--no-apk` skip the two large parts.
- `all` in place of `kit` or `data` puts both in one folder, for a drive handed over in person.

Keys, saves, accounts and analysis files are left out of both. The tool builds the server
itself first, so stop a running server before making the kit.
