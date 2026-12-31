# Changelog

## 1.1.2 (2026-12-31)

- The patched game starts on a real phone. On arm64 phones it closed a few seconds after start
  with "security policy violation has been detected! [Code:00000006]": the game's protection
  noticed that the phone helper had changed the system library's code to hold back outside
  connections. The helper now has the kernel hold every connection the game tries instead
  (seccomp), with no code changed: ports 80 and 443 go to the server, everything else is
  refused. That also covers code that talks to the system directly. Host names are looked up
  normally now, so the home network sees the names, but nothing connects to them. Tested on a
  Pixel 8 Pro with Android 14: download, login page, new account and title screen. Patch the
  game again with the new patcher; patched on the same computer, it installs over the old one.

## 1.1.1 (2026-12-26)

- `Play.cmd` copies the event files to the emulator itself; the guide's "after the first
  download" step is gone. On a fresh install the game's text stayed blank (the name box, buttons
  that seemed to do nothing) until `Push event files.cmd` had run. Now the first start runs
  without the event reruns and banners, and the next start copies their files before it
  launches the game.

## 1.1.0 (2026-12-24)

- `--unlocks` is `off` by default: level, allies and story are earned by playing. `--unlocks on`
  (or `Play unlocked.cmd`, `Start server for phones unlocked.cmd`) opens everything at login as
  before. Saves that were already raised keep what they have.
- The Windows kit carries its own Python; nothing has to be installed besides the emulator.
- Every step has a file to start: `Push event files.cmd`, `push-event-files.sh` and `setup.sh`
  are new. `setup.sh` keeps the Python packages in `.venv` next to the scripts.
- The setup guide has a picture for each step.

## 1.0.3 (2026-12-24)

Accounts
- Login names can be protected by a password, set the first time one is typed for the name.
  `--passwords required` makes every name carry one; the default is `optional`.
- The login and bind pages post their forms, so a password is in no address or log line.
- Five wrong passwords lock a name for a minute.
- After "log out" in the game the login page is asked for once, not twice.
- A protected player's game account is only opened for a device that signed in on the login
  page; the game's own account password alone is no longer enough.
- `admin password <name> --clear` for a forgotten password; `admin players` shows which names
  are protected.

## 1.0.2 (2026-12-24)

Kit (the server itself is unchanged)
- The files a kit is made of are now in the repository, under `kit/`.
- Programs for Windows, Linux and macOS (Apple Silicon and Intel).
- One-click starts: `Setup.cmd`, `Play.cmd`, `Start server.cmd`,
  `Start server for phones.cmd`, `Check files.cmd`, `Download game data.cmd`, and
  `start-server.sh` and `download-data.sh` on Linux and macOS.
- A download tool that fetches the game's content files from its public CDN, checks each
  against a pinned list, and can be stopped and started again.
- A patcher app with a window: makes a copy of the game that connects to a server of your
  choice, with no Java, Android tools or Python needed. The server's address, ports and key
  can be pasted as one "server code", which the network start of the server prints.
- The Python patch tool takes any server: `--host`, both ports and `--pin`, or `--ask`.

## 1.0.1 (2026-12-24)

Console
- A start-up banner with the project name and a short summary (storage, content, events,
  unlocks, address) in place of some 70 table lines; `--verbose on` brings those back.
- Request lines are coloured by method and status. `data/requests.log` stays plain.
- The output adapts to where it goes: colour and block letters in Windows Terminal, the
  Windows 10 console, and Linux and macOS terminals with a UTF-8 locale; plain 7-bit ASCII
  into a file or pipe, with `NO_COLOR`, with `TERM=dumb` or on an old Windows console; a
  one-line banner in a window narrower than 70 columns. `--color auto|always|never`.

## 1.0.0 (2026-12-23)

Storage
- Saves, accounts and login names are kept in a database instead of JSON files: SQLite by default
  (`data/nuc.db`), Postgres when `DATABASE_URL` is set in the environment or in `.env`.
- A save is split over tables (118 in all); only the rows that changed are written, in one
  transaction per request.
- Old `players.json`, `accounts.json` and `sdk.json` are imported on the first start and renamed
  to `*.json.imported`.
- Passwords are stored as Argon2id hashes, tokens as SHA-256.
- Only one server can use a database at a time.
- A failed write answers 503 instead of losing progress silently, and is undone in memory.
- At every start the server checks that each save field has its table column and refuses to
  run otherwise.

Login
- The login and bind pages follow the look of the game's dialogs, with an optional background
  picture from `--login-bg` (default `../local/login_bg.jpg`). Nothing is fetched from outside.

Running
- `nuc-server admin players | export | import | delete | backup`.
- Ctrl+C lets running requests finish before the server stops.
- `--host <address>` sets the address to listen on.
- `Dockerfile` and `docker-compose.yml` (server with Postgres 17).
- `--lan-http <port>` for the patched client on a phone.

Limits
- Postgres connections are plain unless the address ends in `?sslmode=require`, which turns on
  TLS with a checked certificate (`DATABASE_CA_FILE` for a private authority).
- `admin backup` is for SQLite; use `pg_dump` for Postgres.
