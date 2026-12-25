# NUC local server

A private local server for NUCarnival, so the game can be played offline on our own emulator.

**Clean room.** This code is written only from the plain-language specs (`../specs/`) and the message
definitions in `proto/`. Nothing from the analysis side (decompiled code, dumps, game data) goes into
this repo, and no game files, tables or keys are committed. Keys and certificates live in
`../local/tls/`, outside the repo.

## What it does so far

One HTTPS listener (default `127.0.0.1:8443`) that stands in for:

- **CDN**: discovery, version file, config pointer file and the four config parts.
- **Account SDK**: its config, the login host check, a small login page (type a player name, or
  play as a guest) and the profile request. Login names are kept in the database. A guest can bind
  to a player name from Settings, Other, "Bind your account": the bind page signs the name in and
  `ls/acc/binding` moves the guest's save to it (refused if the name already has a game account).
  See `../specs/startup_and_login.md` section 4.7.
- **Game and login servers**: reached by the client as `https://127.0.0.1/gs/` and
  `https://127.0.0.1/ls/`. Account creation, sign-in, game login, token refresh and server time are
  answered; every other request is logged in full and gets 404.

Every request is logged to the console and `data/requests.log`.

## Storage

Saves, accounts and login names are kept in a database (`../specs/storage.md`):

- **SQLite** by default: `data/nuc.db`. Nothing to set up.
- **Postgres** when `DATABASE_URL` is set. Copy `.env.example` to `.env` (in the folder the
  server starts in) and fill it in:
  `DATABASE_URL=postgres://user:password@host:5432/database`. The password is never printed.
  For a Postgres server on another machine add `?sslmode=require`: the connection is then
  encrypted and the server's certificate checked (`DATABASE_CA_FILE` names a private
  authority's certificate). Without it the connection is plain, for a database on this PC.

Passwords are stored hashed (Argon2id) and tokens as SHA-256. One server per database: a second
one refuses to start. The JSON files of earlier versions (`players.json`, `accounts.json`,
`sdk.json`) are imported on the first start and renamed to `*.json.imported`.

Admin commands (same `--data` and `.env` as the server):

```
nuc-server admin players                 list every save
nuc-server admin export <id> [file]      one save as JSON
nuc-server admin import <file>           store a save from JSON (server stopped)
nuc-server admin delete <id> --yes       remove a save and its account (server stopped)
nuc-server admin backup <file>           copy of the SQLite database, safe while the server runs
```

To edit a save by hand: stop the server, `export`, change the file, `import`.

## Docker

`Dockerfile` and `docker-compose.yml` run the server with a Postgres 17 database on this PC. The
folders `../local` (keys, tables, patched bundles) and `../cdn` must exist; they are mounted
read-only and never built into the image.

```
copy .env.example .env        (then set POSTGRES_PASSWORD in it)
docker compose up -d --build
docker compose logs -f server
docker compose run --rm server admin players
```

Ports 8443 and 8080 are published on `127.0.0.1`. Server options go in `command:` of the compose
file. To move saves from the SQLite file into the container, `admin export` each save, then
`docker compose stop server` and `docker compose run --rm -v <folder>:/in:ro server admin import /in/<file>`.

Certificates: names the device resolves to us get `hosts.crt` (signed by our own CA, which the device
trusts as a system CA). Connections without a server name (the game and login servers at
`127.0.0.1`) get `server.crt`, whose public key is swapped into the running client at launch.

## Running it

```
cargo run --release -- [--port 8443] [--tls ../local/tls] [--data data] [--tables ../local/tables] [--news news.json] [--mail mail.json]
    [--codes codes.json]
    [--overlay ../local/patched]
    [--unlocks on|off]
    [--lan-http 8080]
    [--host 127.0.0.1]
    [--login-bg ../local/login_bg.jpg]
    [--passwords optional|required]
    [--verbose on|off] [--color auto|always|never]
```

At start the server prints a banner and a short summary (storage, content, events, unlocks, the
address). `--verbose on` adds one line per loaded table, as earlier versions printed. Colour
and the block letters are used only when the output is a terminal that can show them: Windows
Terminal and the Windows 10 console, and Linux and macOS terminals with a UTF-8 locale. Into a
file or a pipe, with `NO_COLOR` set, with `TERM=dumb` or on an old Windows console the same
text comes out as plain 7-bit ASCII. A window narrower than 70 columns gets a one-line banner.
`--color always` or `never` overrules the guess. `data/requests.log` is always plain.

A login name can be protected by a password: the first password typed for a name becomes
its password and is asked for from then on. `--passwords required` makes every name carry one
(use it when other people can reach the server); the default `optional` leaves names without
one open. Passwords are stored as Argon2id hashes, five wrong tries lock a name for a minute,
and for a protected player the login server also wants the device to have signed in on the
page, since the game's own account password can be worked out from the user id.
`nuc-server admin password <name> --clear` is the way out of a forgotten password.

The login and bind pages are drawn in the style of the game's own dialogs. `--login-bg` names an
optional picture (JPEG) shown behind them; it is read from disk per request and is not part of
this repository. Without the file the pages have a plain dark ground.

`--host <address>` sets the address to listen on (default `127.0.0.1`; the container uses
`0.0.0.0`). Ctrl+C stops the server after the requests in progress have finished.

`--lan-http <port>` opens the server to other devices on the network, for a phone with the patched
client (`specs/client_patch.md`): it listens on every address instead of `127.0.0.1`, and also on
that port without TLS. Clients on the plain port get `http://` in the URLs the server hands out
(CDN base, account SDK hosts). Without the option the server answers this PC only.

`--unlocks` (default `off`) decides what a login gives: with `off`, level, allies and story
progress are earned by playing; the shop stays free and gems and shop materials stay full. With
`on`, the player is raised to the top level, owned allies are maxed and the main story is marked
cleared, so every screen is open at once. A save raised that way stays raised when the server
runs with `off` again.

Then, from the folder that holds `server` and `tools`:

Double-click `Play.cmd`, before every launch and after every MuMu restart. It does three things
in order:

1. Network block, hosts, CA, port redirect, adb reverse.
2. Launches the game.
3. Swaps the server's key into the running game, before the login.

## Status

- CDN, content update and the account SDK work: the game downloads its update from the mirror,
  reaches the title screen, and signs in through the local login page.
- Login: `acc/new`, `acc/auth`, `login`, `auth/refresh_token` and `server_time` work. The game
  logs in and reaches the home screen with the player data from the database.
- Day boundary: every daily, weekly and monthly reset, and `server_time.next_crossday_unix`, use
  05:00 UTC+8 (21:00 UTC), as the client does; past that time the client's next call returns it to
  login ("The date has changed"). Table weekday masks are read for that game day, bit 0 Monday.

Content: the server serves `--content` (default `../cdn/bb-download.pinkcore.net`, a mirror made
outside this repo) unchanged under `/bundle/`, and finds the catalog there at start-up.

Bulletin Board: the News tab shows the notices in `--news` (default `news.json`). The server
reads it on every request; restart the game to see changes. Format: `../specs/bulletin.md`.

Custom Events banners and event reruns: `tools/patch_tables.py` (outside this repo) writes patched
table bundles and catalog to `--overlay`, which the server serves ahead of the mirror. The server
reads the same `--reruns` file (default `../local/reruns.json`): a moved event counts as running,
a moved card contract can be drawn, a moved step-up pack group (`phase_packs`) can be bought and
claimed and a moved marketing campaign (`mkt_events`) shows its hidden code. Card contract tickets
are kept full at login. The first login of each rerun clears that event's old progress (stages,
points, exchanges, deeds). See `../specs/bulletin.md` and `../specs/events.md` section 12.

Event points: a cleared stage's event points get the bonus of the team's event allies
(CharacterBonus) and, in a point event, of the star conditions met, rounded up. Point events
(event 63, as a rerun) are served by `stage/point_event`. See `../specs/events.md` section 13.

Chessboard: the Heart Tile board opens, its points unlock with the event's action item, prize
points pay, and battle points are played through ordinary stages: a loss marks the point finished
(the next points open), a win also marks it cleared, as the client does. See `../specs/events.md`
section 15.

Catch game: a board's catch points play `event/minigame/catch/start` and `end` (CatchGame_C,
`src/catch.rs`); each stage collects its target item up to the stage's limit over all plays, and
reaching the limit clears the point. See `../specs/catch.md`.

Box event: `stage/box_event` sends every part of the running box events with its stage clears
and star claims; the login save carries them too (`Stage.box_event`). The part prize call is
served but no 5.6.0 part has a prize. See `../specs/box_event.md`.

Shooting and push-block puzzle (the Dmmd event's minigames): `event/minigame/shooting/*` and
`event/minigame/sokoban/*` are served with first-clear rewards and records. Both open from the
Dmmd explore map. See `../specs/shooting.md` and `../specs/sokoban.md`.

Dmmd explore map: `event/explore/*` and `event/branch/unlock` are served for event 136. The map opens
once story stage 55010 is cleared; the event's type 23 stage clears go out in
`Stage.event_chapter_recs` at login, or the client forgets them. Talks, position and branch
unlocks are kept; branches open by their stage times. See `../specs/explore.md`.

Vote event: `stage/vote_event`, `event/vote/all_score`, `set_score` and `set_pic` are served for
the vote event the client's vote table names. That table holds one event, and three features want
it: common event 65's ranking (67), common event 91's screen (93) and 126 itself. Of those three
running, the one that started last gets it, else 126; `tools/patch_tables.py` writes the same
choice into the client's table. When the table is on 93, the patcher also fills in its groups'
characters (Kuya, Dante, Rei) and gift sizes (1, 3, 5), which the table keeps from 126 as zeros,
and points the screen's missing per-character art at stand-ins (`../specs/explore.md` section
10.6). The player is the only voter, so a group's total is the
player's own votes; the ticket item is kept full while a vote event runs. See `../specs/vote.md`.

Special exchanges (NineBoxChange_C): the nine-box board, the puzzles (event 126's "Memory
Fragment"), the card poke and the vote-count rewards are served by `event/ninebox/exchange` and
`event/ninebox/reward`, with the records in the login save. Each cell is taken once; the items
they cost are kept full while the event runs; the chest comes once every cell is taken. A rerun
clears them. The puzzles open by their own table dates, which `tools/patch_tables.py` must move
with the rerun. See `../specs/ninebox.md`.

Quiz event: `stage/quiz_event`, `check/page`, `node`, `node/over` and `re_quiz` are served for the
quiz in the table (85). Its box event 84 has no stages in 5.6.0, so 84's screen stops with
"Incorrect data". While box event 142 is a rerun, 85 is made a sub-event of 142 (main 142, limit
stage 43101, 142's dates; the patcher does the same to the client's Event_C), and its button shows
on 142's screen. Pages open by their own dates, moved with the quiz's start, nodes take the step item (kept full while the quiz runs) and pay their
answer's reward, battle nodes are won by the battle result, and the results reached are kept. See
`../specs/quiz.md`.

Rowing: `stage/kyotei_event/*` serves Kyotei event 110 under map event 109. Courses open by their
story stages, races are free, the first race and first finish pay gems, bottles pay the event item,
and a daily chest comes after a finished race. See `../specs/rowing.md`.

Fund: `event/fund/*` serves fund event 96, reached from common event 95's Prayer screen: send a
team to a location for 1 to 22 hours, call it back for rewards, level locations with the reward
item and claim the top-level prizes and story eggs. See `../specs/fund.md`.

Build events: `event/buildings/save/{event}` and `event/buildings/lvup` serve build event 47
(BuildingLvUp_C). A level costs the items the table names, which are kept full while the event
runs, and pays its event points. The event's story stages are played on a hexagon map that the
5.6.0 tables lack, so the server counts them cleared at login, and it sends build events' chapters
in the login save's per-event chapter records, where the client checks them. 5.6.0 has no
event-list entry for 47; a Bulletin Board banner opens it. See `../specs/buildings.md`.

Item collection: `event/itemcoll/*` serves the build event's Excavation screen (EventItemCollect_C,
sub-event 19047, added by the table patcher): queue digs, finish one at once for gems, cancel,
and collect. See `../specs/itemcoll.md`.

Item making: `event/makeitem/*` serves make-item event 66 under common event 65 (MakeItem_C), . The
pictures the 5.6.0 build lacks (`MakeItem_66_*`, `StoryIcon1101`..) are catalog aliases of other
in-game pictures added by `tools/patch_tables.py`. See `../specs/makeitem.md`.

Music: `event/music/*` serves music events 31 and 92 (MusicEvent_C, MusicBattle_C), and
`event/common/save` answers with the running common event that has a music sub-event. The patcher
switches off a leftover panel in the Sunburst Fever screen that took every tap, and aliases the
missing battle pictures (`MugBattle*`, `MugCover*`) to other in-game art. Event 31's sheets use
rank group 0, which GameRank_C lacks in 5.6.0; the patcher adds five rows for it (group 1's least
scores, no rewards) and the server counts stars and difficulty locks with the same rows. See
`../specs/music.md`.

Common events: `event/common/homepage` saves the story icon chosen as a common event's home
picture (only a running common event's own icons, and only once its points or music total unlock
it; anything else is answered with the current choice). It comes back as `home_pic`, as the
icon's index for the Sunburst Fever screen (CommonEvent_C kind 1) and as the icon id for the
others. A rerun clears it. See `src/common.rs`.

Pixel decor: `event/8bits/*` serves the Dmmd event's pixel figures (EightBitsItem_C, event 136).
Figures come from the event's sticker deeds (prize kind 17); the 7-slot board and the walk-in
flag are kept and sent at login. See `../specs/eightbits.md`.

Leaderboards: `event/common/lb`, `event/lb/info` and `event/lb/reward` answer for one player, who
is rank 1 once they have a score; rank rewards follow RankList_C (vote event 67 only) and are
claimed once per stage. The make screen's ranking window needs the vote table on 67 (see Vote
event above). See
`../specs/leaderboard.md`.

The login save's `Stage.map_event` and `Stage.common_event` carry the running map event's and
common event's chapters (the common event that started last, whatever its screen); pages locked on those stages need them.

Scenario chats: the Chessboard event's Theater Collection unlocks chats through `event/chatlist`
for event items, which are kept full while the event runs. `event/scenario_board/{event}` answers
with an empty board so the screen opens; the board itself is not built. See `../specs/events.md`
section 14.

Shop: every purchase is free. Store goods and character fragments are given without taking the
price; packs arrive in the mailbox. The currencies the shop asks for are set to 99,999,999 at
each login so the client's own price check passes. Being in a guild unlocks the Guild Shop. The
gem refills (energy, Intimacy energy, skip tickets, Cabin energy and tickets) list from
`mall/store/daily` and count per game day up to their limit. See `../specs/shop.md`.

Mail: pack mail and custom mail. Each mail in `--mail` (default `mail.json`) is sent once to each
player; change its id to send it again. Prizes can be coins, gems, allies, items, or lucky bags,
which open the game's pick-one or random screen. Item prizes that would overflow storage are
trimmed, collected mail stays in the Old tab for 30 days, and Delete works. See
`../specs/mail.md`.

Story: once the tutorial is cleared, every main story stage is marked cleared at login (no
rewards given), which opens the home menus. Stage rewards come from the stage table
(`--tables`). See `../specs/stages.md`.

Workshop: timed and instant mixes, cancel, collect, and up to 4 delivery orders that refresh
every 6 hours. Delivering an order takes the item it asks for; materials and order items are kept
full at login. See `../specs/workshop.md`.

Cabin: rooms, layouts, furniture making and unlocks, poses, outfits, Essence and the Cabin market,
all free. Cabin coins and unlock items are kept full. Daily and Progress Deeds count as you play
and pay their rewards; the Cabin starts at level 0 and goes up a level when every Progress Deed
of its level is claimed, and each level's rewards can be claimed once. See `../specs/house.md`.

Exploration: send, abandon and collect teams; reports give coins, the territory bonus prize and
territory exp. See `../specs/exploration.md`.

Guild: every save starts as Guild Master of its own guild. The player can disband it, search
for guilds by name or id, join the Local Guild (an open guild nobody leads) and leave it, or found
a new guild for 100,000 coins; membership is saved. Settings are saved, and the Elemental Charm
track is kept full with its chests claimable once a week. The own guild holds stand-ins, made-up
members and applicants saved with the player that never act on their own: at each login (and on
founding a guild) a new stand-in applies when none is pending, and one joins as a member when there
is none. Accept moves an applicant into the members (up to 30), Reject drops it, remove drops a
member, and the position drop-down makes a member Vice Guild Master (at most 2, a local rule) or a
plain member; handing over Guild Master is refused. `game/info/basic` and `game/info/detail` answer
stand-in ids so their rows and name cards draw. See `../specs/guild.md` section 6.

Friends are the other saves on this server: a request is accepted at once, each friend gives
10 friend points a day, and any save's player id works as a Friend Code. Galleria's Fragment
Conversion turns maxed allies' fragments into Memory Crystals. Memories event stories, voice
clips and the Special Collection albums are all unlocked at login.

Storage items can be used: energy Boosts, Essence Vials and gift and ally boxes (pick-one boxes
give the chosen entry). Daily Gift follows the game's monthly calendar, one reward per login day,
with paid make-ups for missed days. The blue gem button exchanges Sorcery Gems for Spirit Gems,
and the redeem code box takes the codes in `--codes` (default `codes.json`, untracked; copy
`codes.example.json`), read on each try. Each player can use a code once and its prizes arrive by
mail; codes can have start and end dates and a total use limit. See `../specs/social.md`.

Real-money calls get safe answers (`../specs/payments.md`): a pending purchase retry
(`moneyflow/payment/retry`) succeeds for a purchase the free shop already delivered and is refused
for anything else, giving nothing either way; the DMM store calls are always refused.

VIP (Sorcerer's Mojo): free cash purchases give their official VIP exp, as do VIP exp prizes.
Levels go up as in the game, each level's rewards arrive by mail, and the perks the server counts
follow the level: Deluxe (Pay) contracts a day, the Intimacy energy cap, energy and Express pass
refill limits, the Express pass price (the table's percent of the full 10 gems, rounded up: 10 at
VIP 0 and 1 down to 2 at VIP 13 to 15) and Mojo Mart renews. See `../specs/vip.md`.

First Purchase Gift (Pack Gift tab): a cash purchase starts every gift open at that time, and its
three days are claimed one per game day. Step-up packs (the Packs screen's pre-order tab) are
built: buying the start pack opens the stages, each stage's rewards are claimed once (one at a
time or Get All), the seen flag is kept, and leftovers are mailed after the claim deadline. The
only group has ended; `phase_packs` in `--reruns` moves it (server and patcher alike). Spending
rewards (the return event's "Return Rituals", AccumulateCost_C row 8, while a comeback run goes;
limited rows by their dates, all ended): every free cash purchase adds its listed shop price as
points, login and purchase replies carry the running rows, and each reached tier's prizes can be
claimed once (`moneyflow/accumulate_cost/prize`). BGM discs can be bought for Buyer's Permits in the home
Change Theme screen. Monthly passes (Grand Sorcerer's Club, VIP Club) are kept: they pay one day
per game day at login and can be renewed for a bonus. See `../specs/shop.md` sections 9 to 13.

Special login bonuses (the Welcome Bonus and event bonuses) come from LoginBonusSp_C: one day's
reward per game day until the bonus is done. Small calls (the energy list, item counts, the gem
expiry log, trigger stories, hidden codes and the title background) are answered. The Options
"Other" tab campaign button shows only while a marketing campaign runs (`mkt_events` in
`--reruns` moves the only one, from 2023); its hidden code is a fixed local code then. See
`../specs/social.md` sections 6 and 10.

Scenario cards (the home Project button): card fragments and card prizes follow the client's
rules, and fusion, Breakthrough rank-ups, favourite and picture flags and story replays work. The
card contract is built to the tables and can be drawn when moved as a rerun: each row comes at the
chance its Rates page shows, the card is certain on the 100th contract since the last one, every
card drawn brings 5 Sound Shadow Crystals and every contract 1 Sound Shadow Fragment. Its Visuals
Shop sells its goods (they are ordinary period goods). See
`../specs/scenario_cards.md`.

Contracts: banners open by the game's dates (Gacha_C). Draws take Spirit Gems, tickets or friend
points; pity, Target Contract and step rewards follow the tables, and duplicates become fragments
and Memory Crystals. Free draws, the daily Pay contract and per-player time limits follow the
client's rules; no free-draw event or time-limited banner is running now. The Pay (Deluxe)
contract opens from VIP 1. See `../specs/contracts.md`.

Mystery Box: the home button opens the boxes running by the game's dates (Roulette_C). The boxes
on the shelf show the looks of the next draws, keys pay by RoulettePrice_C, prizes, draw counts
and step rewards are saved, and a special box runs out. A prize already held at its maximum turns
into the reward CommonRewardChange lists ("MAX" on screen), on every reward path (mail, shops,
deeds, stages and the rest). See `../specs/contracts.md` section 11.

Ally growth: Level Up with exp potions (up to the player's level), potential, Intimacy rooms with
gifts and keys, outfits, and the home scene, background, music, intro and name card settings.
Potions and gifts are kept stocked at 99,000,000, leaving room for rewards. Each room fills at the
game's points for the ally's rarity, gifts spend Intimacy energy (one point back every 10 minutes),
and rooms opened with a key stay open. At login the player
is raised to level 60 and every owned ally to level 60, full stars and full potential. See
`../specs/growth.md`.

Deeds: progress the client reports is saved, every tab shows its deeds and claimed marks, and
Collect pays each reward once. Daily, weekly and monthly deeds reset on time. Event deeds are
listed while their event runs, reruns included. A card event's Limited Quests list their daily
and event deeds, count login, energy and event currency spent, and pay once. Stage energy is
halved only during the game's energy campaigns. See `../specs/deeds.md`.

Events: the events running by the game's own dates (Event_C), their story and battle stages, drop
groups, event points, the milestone rewards and event shop (`event/exchange`), and chapter star
rewards for main and event chapters (`stage/ch_prize`). Lost Relics keeps a team per battle,
each relic's progress and best turns, its chest, the Reset button and the relics-cleared
milestones. Sorcerer's Trials gives stars from each stage's conditions (deaths, turns, and the
elements and classes of the team sent with `stage/over`) and pays the star milestones. Daily
Quests and Collection Pass stages pay their drop groups; on the days the game labels a Collection
Pass group "Drop Rate x2" its drop chances are doubled. See `../specs/events.md` and
`../specs/stages.md`.

Return event: every login without a running comeback starts a 30-day run, which gives the seven
comeback login rewards, opens the home Return Event button and its Return Deeds, and the Return
Adventures hexagon map (unlocking points with Map Survey items, story and battle points). Return
Blessings, Rituals and Contracts are not built. See `../specs/events.md` section 11.

## Kit

`kit/` holds what a release kit ships besides the server program: the guide (`SETUP.md`), the
one-click start files, the tools they run, the download tool for the game's content files, and
the patcher app. See `kit/README.md`.

## Licence

MIT, see `LICENSE`. It covers this server's own code only. The game, its tables, art and other
files are not part of this repository and are not covered.
