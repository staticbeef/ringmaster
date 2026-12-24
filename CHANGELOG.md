# Changelog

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
