# Ringmaster: setup, step by step

Ringmaster is a private server for NUCarnival 5.6.0 that runs on your own computer. The game
talks to it and to nothing else: it is cut off from the internet the whole time, nothing goes
to the real servers, and no real game account is used.

Pick the part that fits you. You don't need to read the rest.

| You want to | Read |
| --- | --- |
| Play on your own Windows PC, in the MuMu emulator | Part 1 (step 3 sends you to part 2 and back) |
| Play on your phone on a server a friend runs | Part 4 |
| Run a server for friends' phones | Part 2, then part 3 |
| Run only the server, on Linux or macOS | Part 5 |

Parts 6 and 7 (signing in, and what to do when something goes wrong) are for everyone.

What has been tested: everything in parts 1 and 2 on Windows 11 with MuMu Player on Android 15.
The patched game in part 4 has been tested on one real phone (a Pixel 8 Pro on Android 14)
and on an emulator. The
Linux server was started once in a clean container, and `setup.sh` and `start-server.sh` were
run once on Ubuntu 26.04 under WSL. The macOS programs were built and have
never been run. The full 12.7 GB download in part 2 has been tried on a sample of files, not
from start to finish.

## Part 1: play on your own Windows PC

You need Windows 10 or 11 and room on the disk for three things: the game content (about
13 GB), the emulator, and the game's own download inside the emulator (about 1.4 GB at the
first start).

### 1. Install the emulator

Install MuMu Player, the version that offers Android 15.

You don't need anything else. The server is already built, the kit carries the Python its
tools run on, and MuMu brings the tool that talks to the emulator.

### 2. Unpack the kit

The kit is the small file for your system, for example `ringmaster-1.0.3-windows-x64.zip`.
Unpack it anywhere, into a folder of its own. Don't rename the folders inside it.

You should now see `Setup.cmd`, `Play.cmd`, `Ringmaster Patcher.exe`, this guide, and the
folders `server`, `tools`, `python`, `guide` and `local`.

![The unpacked kit folder](guide/01-kit-folder.png)

### 3. Add the game

Two things are still missing: the game itself, and its content.

The game is one file, the APK of version 5.6.0. Other versions will not work. It is not part
of the kit: ask whoever invited you for it.

Make a folder called `apk` next to `Setup.cmd` and put the file in it. It has to be the only
`.apk` in that folder.

The content is about 13 GB. Part 2 has the two ways to get it. Do part 2 now and come back.

With both in place the folder has two more entries, `apk` and `cdn`:

![The kit folder with the game and its content added](guide/02-game-added.png)

### 4. Make the emulator

1. In MuMu, create a new Android 15 instance and start it. Use a fresh one for this only.
2. Open the instance's menu (the three dots at the top of its window) and choose
   "Device Settings".

   ![The emulator's menu with Device Settings](guide/03-emulator-menu.png)

3. Go to "Developer options", switch "Enable root" on, and restart the instance. (This is
   where it was in the version tested; other versions may have it on another page.)

   ![Enable root under Developer options](guide/04-enable-root.png)

4. Inside Android, open the root manager app (KernelSU in the version tested), go to
   "Superuser" and allow "Shell". It should then show ROOT next to it.

   ![Shell allowed as a superuser](guide/05-superuser-shell.png)

Root is what lets the tools cut the game off from the internet. If you skip it, the next step
stops and tells you so.

### 5. Run setup, once

With the emulator running and showing its home screen, double-click `Setup.cmd`.

It works through five numbered steps: it finds the
emulator, checks root, installs the game without starting it, makes your own keys in
`local\tls`, and reads the game tables out of the content. That last step can take a while.

When it works, the last lines are:

```
Setup done. To play:   double-click Play.cmd
```

![The setup window when it has finished](guide/06-setup-done.png)

If it stops earlier, the last line says what to fix. Fix it and double-click `Setup.cmd`
again; it only redoes what is still missing.

### 6. Play

Double-click `Play.cmd`. Do this every time, and never start the game from its icon:
`Play.cmd` is what puts the network block on before the game starts.

A second window opens with the server in it. The first window prints a few lines, among them
`internet from game uid: blocked`, then starts the game and waits. After about a minute it
says:

```
Ready: tap the title screen and log in.
```

![The Play window with the Ready line](guide/07-play-ready.png)

Only tap the game's title screen after that line. If you tap earlier, the login fails.

The server window looks like this, with one line for every request the game makes:

![The server window](guide/08-server-window.png)

The very first start downloads about 1.4 GB inside the emulator. It comes from your own PC,
so it is quick.

To stop, close the game, then press Ctrl+C in the server window. Your save is in
`server\data\nuc.db`.

Run `Play.cmd` again after every restart of the emulator or the game. The block and the key
swap don't survive a restart, and `Play.cmd` redoes both.

### 7. The event files: Play.cmd copies them

The kit comes with a list of past events to run again (`local\reruns.json`) and banners for
the Bulletin board. They need a few files copied onto the emulator, and that can only happen
after the game's first download, so `Play.cmd` does it for you:

- On the very first start the server runs without these events and banners, and the Play
  window says so. The game works as normal, just without them.
- From the next start on, `Play.cmd` copies the files before it launches the game and says
  `event files: copied ...` (or `already on the emulator`).

So after your first session, close the game and the server window, then start with
`Play.cmd` again to get the events. If the events' dates have passed, see "Events and dates"
near the end.

## Part 2: get the game content

Whoever runs the server needs the game's content files, about 13 GB. Players who join that
server from a phone don't need them.

There are two ways.

### From someone who has the data package

If a friend gave you the data package (a drive, a private share), unpack it into the same
folder as the kit. It brings the folders `cdn`, `apk` and `local\tables`, so you can skip the
APK step in part 1 too.

To make sure nothing was lost on the way, double-click `Check files.cmd`. It should end with
"all files are complete" for both the server kit and the game data.

![The file check window](guide/12-check-files.png)

(In the picture the content was downloaded, not unpacked from the data package, so only the
server kit has a list to check against.)

### From the game's public download servers

Double-click `Download game data.cmd`. On Linux and macOS run `./download-data.sh`.

It first shows how much is missing and asks before it starts:

```
3629 files in the list, 0 already here, 3629 to download (12.73 GB)
This downloads 12.73 GB from the game's public CDN (bb-download.pinkcore.net).
Start? [Y/n]
```

![The download window asking before it starts](guide/11-download-prompt.png)

Press Enter. It shows its progress as it goes and checks every file when it arrives. You can
close the window at any point and start it again later; it carries on where it stopped. When
everything is there it says `Done:` with the number of files, or `Everything is here.` if you
run it again.

These are plain downloads of the same public files the game asks for. No account is used and
nothing is sent. On Linux and macOS the download needs Python 3 and nothing else.

Two things to know. The APK is not part of this download; get it as described in part 1.
And `Check files.cmd` will tell you that `data.sha256` is not here, which is normal when you
downloaded the content yourself: the download tool has already checked every file.

If the game's servers stop carrying a file one day, the tool names it at the end. The content
then has to come from someone who has the data package.

### When the content is in place

Playing on your own PC: go back to part 1 and carry on with step 4, "Make the emulator".
Running a server for friends' phones: go on to part 3.

## Part 3: run a server for friends

Your friends can play on their phones against your server, as long as the phones can reach
your computer (the same Wi-Fi is the simple case).

1. Get the content first (part 2). You don't need the emulator for this.
2. Double-click `Start server for phones.cmd`. On Linux and macOS run
   `./start-server.sh --network`.
3. Windows asks whether the server may use the network. Allow it for private networks only.

Before the server's own banner, the window prints something like this:

```
This server will answer other devices on the network.
  address of this machine: 192.168.1.50
  ports: 8080 (plain) and 8443 (TLS); allow both in the firewall
  server code for the patcher: one line per address. ...

  for 192.168.1.50:
RM1-AB9Q...
```

Below the code comes the server's own banner. On a server for phones it says that passwords
are required and that the network is open:

![The server window when it answers the network](guide/13-server-for-phones.png)

The long line that starts with `RM1-` is the server code. Send it to your friends, together
with the game's APK. The code holds your address, the two ports and the server's
public key. Nothing in it is secret.

What is secret is the folder `local\tls`. It holds your private keys. Never send it to anyone.

A server started this way asks every player for a password (part 6). Leave the window open
while people play, and press Ctrl+C in it to stop.

If your computer's address changes (routers do that now and then), the code changes with it
and your friends have to patch the game again. Giving your computer a fixed address in the
router avoids that.

## Part 4: join a friend's server with your phone

This part has been tested on one real phone, a Pixel 8 Pro on Android 14. It needs an Android phone
(arm64, which is nearly every phone from the last years) and any computer to prepare the game
on. Nothing has to be installed on the computer.

You need three things: the kit for your computer (for the patcher in it), the game's APK
(see part 1, step 3), and the server code from your host.

1. Unpack the kit and start `Ringmaster Patcher.exe` (on Linux and macOS: `ringmaster-patcher`).

   ![The patcher window](guide/14-patcher.png)

2. Under "1 GAME FILE", press Browse and pick the APK, or drop the file on the window. It
   should say "not patched yet. Good to go."
3. Press "Paste code" and paste the line your host sent. It answers "Filled in from the code."
   and the address, the ports and the key are filled in.

   ![The patcher with the game file and the server code filled in](guide/16-patcher-filled.png)

4. Press "Patch game". It takes a few seconds and ends with "The patched game is ready". The
   new file sits next to the original, with `-local` added to its name.

   ![The patcher when the patched game is ready](guide/17-patcher-ready.png)

5. On the phone, uninstall the original game if it is installed. The two cannot sit side by
   side.
6. Copy the patched file to the phone and install it. Android will ask you to allow installs
   from that source.
7. With the host's server running, start the game. The first start downloads about 1.4 GB
   from the server.

Your original APK is not changed. The patched copy carries that one server's address and key,
so it connects to that server and to nothing else. If the host's address or key changes,
patch again with the new code.

The patcher signs the game with a key it makes on first use and keeps on that computer.
Android only installs an update over an installed game when both were signed with the same
key. So patch on the same computer every time, or uninstall the game on the phone first.
Your save is on the server, so a save with a name is still there when you sign in again. A
guest save is tied to the installed game and cannot be reached after an uninstall.

If the title screen hangs on "LOADING" after the first download, the host's server is handing
out changed event files that your phone doesn't have yet. That is the host's to fix: see
"Events and dates".

The limits, plainly. On the emulator the game's network is blocked by the system itself. A
phone has no such block. The patched game asks the phone's system to hold every connection it
tries and refuses each one that isn't to the server, which covers everything inside the game,
also code that talks to the system directly. It doesn't cover the phone's own name lookups, so
your home network sees the names of the game's servers being looked up, but nothing connects to
them. So read it as contained, though only tested on one phone. On the phone, your password also travels
unencrypted across the home network, like everything else the patched game sends. Use it at
home, with the server running, and don't tap links that leave the game.

## Part 5: the server alone, on Linux or macOS

Each system has its own kit (`linux-x64`, `macos-arm64`, `macos-intel`) with the server built
for it. The emulator steps are Windows only, so on these systems you run the server for phones
or for another machine.

In the unpacked folder:

```
./setup.sh
```

```
./download-data.sh
```

```
./start-server.sh --network
```

The first line is needed once. It puts the Python packages the tools use into a folder of
their own, `.venv`, next to the scripts; nothing is added to the system's Python. Python 3
itself has to be on the system. On Debian and Ubuntu it may stop and ask for one package
first (`sudo apt install python3-venv`); install it and run `./setup.sh` again. The second is part 2 (skip it if you unpacked the data
package). Leave out `--network` and the server answers this machine only.

On its first start the server makes this machine's own keys in `local/tls` and reads the game
tables out of the content, which can take a while. After that it prints its banner and a
line with `ready` and its address.

![The server started on Linux](guide/15-linux-server.png)

The Linux program needs glibc 2.34 or newer (Ubuntu 22.04, Debian 12 and later).

macOS has not been tested. The first start will probably be stopped by Gatekeeper, because the
program is not signed by Apple. Allow it under System Settings, Privacy & Security, or run
this once:

```
xattr -d com.apple.quarantine server/nuc-server
```

## Part 6: signing in

When you tap the title screen, a small page called "Local Server" opens. It is the server's
own page; nothing leaves your network.

![The Local Server sign-in page](guide/09-sign-in.png)

Type a player name (letters, digits, `_` and `-`, up to 24 characters) and press Play. A new
name starts a new save, an existing name loads its save. "Guest" starts a save without a name.

A name can have a password. The first password you type for a name becomes its password, and
from then on the name only opens with it. It needs 6 characters or more. Until a name has a
password, anybody who types the name gets the save, so on a shared server set one right away.

On your own PC the password is optional. A server started with `Start server for phones.cmd`
wants one for every name, and tells you "Choose a password for this new name." if you leave
it empty.

Five wrong passwords in a row lock the name for a minute.

There is no "change password" on the page. If you forget yours, ask the host. The host stops
the server, opens PowerShell in the `server` folder and runs:

```powershell
.\nuc-server.exe admin password yourname --clear
```

(On Linux and macOS: `./nuc-server admin password yourname --clear`.) That removes the
password and signs the name's devices out. The next password typed for the name becomes its
new one, so sign in again soon after.

By default the game is a normal playthrough: you start from the beginning and earn your level, your
allies' strength and the story by playing. The shop is free and gems stay full either way.

To have every screen open from the start instead (top level, story cleared, owned allies
maxed), the host starts with `Play unlocked.cmd` in place of `Play.cmd`, or
`Start server for phones unlocked.cmd` for phones (on Linux and macOS:
`./start-server.sh --unlocks on`). Every name that signs in while the server runs that way is
raised, and stays raised afterwards: going back to `Play.cmd` does not take anything away.

## Part 7: if something goes wrong

Look for the message you got.

| What you see | What to do |
| --- | --- |
| `The python folder is missing.` | The kit was not unpacked completely. Unpack the zip again, into a new folder, and leave its folders where they are. |
| `Run Setup.cmd once first.` | `Play.cmd` found no keys. Run `Setup.cmd` until it ends with "Setup done". |
| `no emulator answers on adb` | Start the MuMu instance, wait for its home screen, run again. |
| `more than one emulator is running` | Close the others, or put the right one in `local\device.json`, for example `{"device": "127.0.0.1:16384"}`. The port is 16384 plus 32 times the instance number in MuMu's multi-instance window. |
| `adb has no root on the emulator.` | Part 1, step 4: "Enable root" on, restart the instance, allow "Shell" in the root manager app. |
| `the game is not installed and apk/ does not hold exactly one .apk` | Put the 5.6.0 APK in the `apk` folder, and only that one. |
| `no game content here yet` | Part 2: download the content or unpack the data package. |
| `not enough room on this drive` | The download needs the free space it names. Make room and start it again. |
| `stopped: run it again to go on where it left off` | The download was interrupted. Start it again. |
| `NETWORK BLOCK NOT ACTIVE` or `device setup failed: the game was NOT launched` | The game was not started, on purpose. Check root, restart the emulator, run `Play.cmd` again. Don't start the game by hand. |
| `could not swap the key` | Close the game and run `Play.cmd` again. If it keeps failing, your MuMu or game version differs from the tested one; send the host the message it printed. |
| The login says the connection failed | You tapped before "Ready". Run `Play.cmd` again and wait for the line. |
| `the server did not start` | Read the server window. Most often another program holds port 8443, or setup was never run. |
| `Wrong password for this name.` | The name has a password and this was not it. A forgotten one is cleared by the host (part 6). |
| `Too many wrong tries. Wait 60 seconds.` | Wait, then try again. |
| The patcher says `This file cannot be used: this file is already patched` | Pick the original game file, not a patched copy. |
| The patcher says `This file cannot be used: this is not the game` | The file is another app, or a build without the arm64 part. Use the 5.6.0 APK. |
| Android refuses to install the patched game | The original game, or a copy patched on another computer, is still installed. Uninstall it first. |
| A screen in the game shows an error or hangs | Note what you tapped and tell the host. `server\data\requests.log` has every call the game made; lines with 404 or `UNHANDLED` are the ones to report. |

## Rules

- Don't tap links that leave the game (Discord, Facebook, X, the official website, the
  Privacy page). They open in a browser, which is not behind the game's block.
- Don't sign in with a real game account anywhere. There is no need to, and no way to use one.
- Never share `local\tls`. Every host makes their own keys.
- Use the emulator instance for this and nothing else.

## Events and dates

This is for hosts. `local\reruns.json` lists which past events run and from when (game time,
UTC+8). An event runs for its original length from the start date given, so the dates in the
copy you received may already be over. To run them again, move the `start` dates to today or
a few days back, then double-click `Push event files.cmd` (on Linux and macOS:
`./push-event-files.sh`) and restart the server. `local\banners.json` holds the banners on the Bulletin board with
their own start and end dates.

That file copies the changed files to the emulator (`Play.cmd` also copies them whenever the
emulator lacks them). The game reads them before its own
downloader runs, which is why a device without them hangs on "LOADING" when reruns are on. For
a phone, connect it with USB debugging, set `NUC_DEVICE` to its adb serial and start the same
file. If you would sooner skip all that for phones, stop the server, rename the folder
`local\patched` to something else and start again: the server then hands out the unchanged
files and phones play without the reruns. (That is how the server behaves on a machine where
`Setup.cmd` never ran; it has not been tried on a real phone.)

## What is in the folder

| Name | What it is |
| --- | --- |
| `Setup.cmd`, `Play.cmd` | Part 1: once per PC, and every time you play. |
| `Play unlocked.cmd`, `Start server for phones unlocked.cmd` | The same as the files they are named after, with everything unlocked for whoever signs in (part 6). |
| `Start server.cmd`, `Start server for phones.cmd` | The server alone: for this PC only, or for the network. |
| `Download game data.cmd`, `Check files.cmd` | Part 2: download the content, check the packages. |
| `Push event files.cmd` | Rebuilds the event and banner files and copies them to the emulator ("Events and dates"). `Play.cmd` copies them by itself when they are missing (part 1, step 7). |
| `start-server.sh`, `download-data.sh`, `setup.sh`, `push-event-files.sh` | The same for Linux and macOS. |
| `Ringmaster Patcher.exe` | Part 4: makes a copy of the game that connects to a server you name. |
| `server\` | The server program, `news.json` and `mail.json` (in-game news and mail, read again on every request), and `README.md` with every feature and option. After the first run, `data\` with the saves and the request log. |
| `tools\` | The scripts behind the one-click files. |
| `guide\` | The pictures of this guide. |
| `python\` | Windows kit only: the Python those scripts run on, with its packages. Nothing is installed on your PC. |
| `local\` | `reruns.json`, `banners.json`. After setup: `tls\` (your keys), `tables\`, `patched\`, `device.json`. |
| `cdn\` | The game content, served by the server. |
| `apk\` | The game, version 5.6.0. |

For a copy of your saves while the server runs, open PowerShell in the `server` folder and run
`.\nuc-server.exe admin backup my-save.db`.

`tools\patch_apk.py` is the older Python patcher. It does what the patcher app does but needs
Python, Java and the Android build tools, and it signs with a different key. The patcher app
can also be run from a command line, for scripts:

```powershell
& ".\Ringmaster Patcher.exe" --apk game.apk --out game-local.apk --code RM1-...
```

## For whoever makes the packages

There are two packages, and they unpack into the same folder. Use any new folder on a drive
with room for it; the paths below are examples.

```powershell
& ".\Make packages.cmd" kit C:\ringmaster-release\kit --zip
```

```powershell
& ".\Make packages.cmd" data C:\ringmaster-release\data
```

`Make packages.cmd` is in the source folder, not in a kit.

The kit holds the server program, the patcher, the tools, the one-click files and this guide.
These are our own files. The Windows kit (about 37 MB) also carries Python from python.org
with the two packages the tools need, fetched into `local\cache` the first time; the other
kits are about 10 MB. `--os linux`, `--os macos-arm` and `--os macos-intel`
make the kit for another system (built in Docker; the macOS ones need a cross-build image,
named with `--image`). `--zip` also writes the kit as one archive next to the folder.

The data package (about 13 GB) holds the game's files: `cdn\`, `apk\`, `local\tables` and the
picture behind the login page. They are not ours. Hand this package over privately and never
upload it to GitHub or any public place. `--no-cdn` and `--no-apk` skip the two large parts.

`all` in place of `kit` or `data` puts both in one folder, for a drive handed over in person.
Keys, saves, accounts and analysis files are left out of both. The tool builds the server
itself first, so stop a running server before making the kit.
