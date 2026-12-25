"""Patch the game tables (custom banners and event reruns) and write a patched catalog for the server.

    .venv\\Scripts\\python.exe -I tools/patch_tables.py [--push | --restore] [--reruns=FILE] [banners.json] [mirror_root] [out_root]

Defaults: local/banners.json, local/reruns.json, cdn/bb-download.pinkcore.net, local/patched. A
missing banners or reruns file means none of that kind; at least one must exist. The mirror is not
changed. The output mirrors its layout (bundle/<id>/<stamp>/Android/...) and holds only:
- the maindata bundle with the Loginnews table extended and the dates of reruns moved (Event_C,
  the event's deeds in Mission and its stage open times in StageControl_C; card contracts in
  ScenarioGacha_C; step-up packs in PhasePackGroup_C and PhasePackSetting_C; marketing campaigns
  in MKTEvent_C),
- the stringdata bundle with LoginnewsStr_<lang> extended,
- the banner bundles of a rerun box event listed in BANNER_DATES, with the date line printed on
  its evsp<id>_<lang> banner (the event screen header) repainted with the rerun's dates
  (specs/box_event.md section 5),
- catalog_<v>.json pointing at the new bundles (CRC check off), and a new catalog .hash.
  No stand-in art: events whose art 5.6.0 lacks are not rerun (backup of the alias code:
  local/merge/patch_tables.before-artdrop.py).
Also in maindata: the vote table Halloween_C follows the running vote rerun (see VOTE_EVENTS),
and when box event 142 is rerun, quiz 85 becomes its sub-event (specs/quiz.md section 7.3).
The local server serves this folder ahead of the mirror (--overlay). Formats: specs/bulletin.md
(banners), specs/events.md section 12 (reruns).

Optional keys of the reruns file besides "reruns" (events) and "card_contracts" (by contract id),
each a list of {"id": n, "start": "YYYY-MM-DD HH:MM"} in game-local time (UTC+8):
- "phase_packs": step-up pack groups (PhasePackGroup_C, by group id). Listing moves to start; the
  purchase and claim deadlines and the group's stage unlock dates (PhasePackSetting_C rows of
  condition 1, whose five params are a date) move by the same amount (specs/shop.md section 10).
- "mkt_events": marketing campaigns (MKTEvent_C, by event id; the Options "Other" tab hidden code
  button). Start moves to start, the end keeps the length (specs/social.md section 10).
Row lengths never change. The server reads the same keys at startup (phasepack.rs, mkt.rs).

The game loads these tables from its download folder before its downloader runs, so a new bundle
name is never fetched in time. --push copies every patched bundle there over adb (MuMu, as
nuc_device.py); the box event header banners need it too (the game looks for them there and does
not download them).
Once the patched catalog is in use the game deletes the original two bundles. --restore undoes
everything: it deletes the patched folder and pushes the mirror's original bundles back.
"""
import base64, datetime, glob, hashlib, json, os, struct, sys
import subprocess
import UnityPy

LANGS = ['en', 'jp', 'kr', 'sc', 'tc']
FIRST_ID = 60000  # custom ids start here, far above the game's (1424 in 5.6.0)

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))  # -I leaves the script folder out
import nucenv
ADB, DEV = nucenv.ADB, nucenv.DEV
GAME_DATA = "/storage/emulated/0/Android/data/com.pinkcore.bb.erolabs/files/data/"

args = [a for a in sys.argv[1:] if a not in ('--push', '--restore') and not a.startswith('--reruns=')]
push = '--push' in sys.argv[1:]
restore = '--restore' in sys.argv[1:]
reruns_src = next((a.split('=', 1)[1] for a in sys.argv[1:] if a.startswith('--reruns=')), 'local/reruns.json')
src = args[0] if len(args) > 0 else 'local/banners.json'
mirror = args[1] if len(args) > 1 else 'cdn/bb-download.pinkcore.net'
out_root = args[2] if len(args) > 2 else 'local/patched'


def u16s(s):
    b = s.encode('utf-8')
    return struct.pack('<H', len(b)) + b


def tdate(text):
    """'2026-12-14 15:00' (UTC+8, as the game's tables) -> 5 x u16."""
    d, t = (text.strip().split(' ') + ['00:00'])[:2]
    y, mo, da = map(int, d.split('-'))
    h, mi = map(int, t.split(':'))
    return struct.pack('<5H', y, mo, da, h, mi)


def row(i, pic, b):
    return (struct.pack('<H', i) + u16s(pic) + struct.pack('<BBH', b.get('sort', 1), b['kind'], b.get('pram', 0))
            + tdate(b['start']) + tdate(b['end']) + bytes([b.get('condition', 0)]))


def skip_table(data, p):
    n, = struct.unpack_from('<i', data, p)
    p += 4
    for _ in range(n):
        _, ln = struct.unpack_from('<HH', data, p)
        p += 4 + ln + 4 + 20 + 1
    return n, p


def patch_loginnews(data, banners, ids):
    """Two lists: the home carousel (pictures with an 's' suffix), then the Events tab."""
    n1, p1 = skip_table(data, 0)
    n2, p2 = skip_table(data, p1)
    assert p2 == len(data), 'Loginnews layout changed'
    home = [row(i, b['pic'] + 's', b) for i, b in zip(ids, banners) if b.get('home', False)]
    events = [row(i, b['pic'], b) for i, b in zip(ids, banners)]
    return (struct.pack('<i', n1 + len(home)) + data[4:p1] + b''.join(home)
            + struct.pack('<i', n2 + len(events)) + data[p1 + 4:] + b''.join(events))


def patch_strings(data, banners, ids, lang):
    n, = struct.unpack_from('<i', data)
    extra = b''
    for i, b in zip(ids, banners):
        text = b['text'].get(lang) or b['text']['en'] if isinstance(b['text'], dict) else b['text']
        extra += struct.pack('<H', i) + u16s(text)
    return struct.pack('<i', n + len(banners)) + data[4:] + extra


EVENT_ROW = 24 + 3 * 10  # Event_C: u16 id, u16 main, u8, u16, u16, u8 type, u32, u8, u32, u16, u8, u16, 3 dates


def parse_date(text):
    d, t = (text.strip().split(' ') + ['00:00'])[:2]
    return datetime.datetime.strptime(d + ' ' + t, '%Y-%m-%d %H:%M')


MOVES = {}  # event id -> timedelta, filled by patch_events for the tables that follow
STARTS = {}  # event id -> its new start (datetime), for every row patch_events moved
SPANS = {}  # rerun (main) event id -> (new start, new exchange end, position in reruns.json)
EVENT_ENDS = {}  # (y, m, d, h, mi) of a moved event's end or exchange end -> its shift
SHOWN = {}  # rerun event id -> (new start, new end), for the date line on its banner


def shift(buf, src, q):
    """Moves one 5 x u16 date at q by the delta in shift.delta; a zero date stays zero."""
    t = struct.unpack_from('<5H', src, q)
    if t[0]:
        nt = datetime.datetime(*t) + shift.delta
        struct.pack_into('<5H', buf, q, nt.year, nt.month, nt.day, nt.hour, nt.minute)


def patch_events(data, reruns):
    """Moves each rerun's Event_C dates (and those of rows naming it as main event); lengths kept."""
    n, = struct.unpack_from('<i', data)
    assert len(data) == 4 + n * EVENT_ROW, 'Event_C layout changed'
    out = bytearray(data)
    rows = {}
    for k in range(n):
        p = 4 + k * EVENT_ROW
        i, main = struct.unpack_from('<HH', data, p)
        rows[i] = (p, main)
    seen = set()
    for pos, r in enumerate(reruns):
        ev = r['event']
        if ev in seen:
            sys.exit(f'rerun {ev} listed twice')
        seen.add(ev)
        if ev not in rows:
            sys.exit(f'rerun {ev}: no such Event_C row')
        p, main = rows[ev]
        if main != ev:
            sys.exit(f'rerun {ev}: a sub-event of {main}; move {main} instead')
        old = struct.unpack_from('<5H', data, p + 24)
        for k in (1, 2):  # items that expire with the event (ItemEXP) move with it
            EVENT_ENDS[struct.unpack_from('<5H', data, p + 24 + 10 * k)] = parse_date(r['start']) - datetime.datetime(*old)
        if old[0] == 0:
            sys.exit(f'rerun {ev}: undated, nothing to move')
        delta = parse_date(r['start']) - datetime.datetime(*old)
        moved = [i for i, (_, m) in rows.items() if i == ev or m == ev]
        shift.delta = delta
        for i in moved:
            MOVES[i] = delta
            for k in range(3):
                shift(out, data, rows[i][0] + 24 + 10 * k)
            t = struct.unpack_from('<5H', out, rows[i][0] + 24)
            if t[0]:
                STARTS[i] = datetime.datetime(*t)
        dates = [struct.unpack_from('<5H', out, p + 24 + 10 * k) for k in range(3)]
        last = dates[2] if dates[2][0] else dates[1]  # exchange end, else end
        SPANS[ev] = (datetime.datetime(*dates[0]), datetime.datetime(*last) if last[0] else datetime.datetime.max, pos)
        if dates[1][0]:
            SHOWN[ev] = (datetime.datetime(*dates[0]), datetime.datetime(*dates[1]))
        shown = ['%04d-%02d-%02d %02d:%02d' % t for t in dates]
        print(f'rerun {ev} (rows {moved}): start {shown[0]}, end {shown[1]}, exchange end {shown[2]}')
    return bytes(out)


def patch_missions(data):
    """Mission: 52-byte rows; an event deed's serial (+5) is its event, start and end at +32, +42."""
    n, = struct.unpack_from('<i', data)
    assert len(data) == 4 + n * 52, 'Mission layout changed'
    out = bytearray(data)
    count = {}
    for k in range(n):
        p = 4 + k * 52
        serial, = struct.unpack_from('<H', data, p + 5)
        if serial in MOVES:
            shift.delta = MOVES[serial]
            shift(out, data, p + 32)
            shift(out, data, p + 42)
            count[serial] = count.get(serial, 0) + 1
    if MOVES:
        print(f'deeds moved: {count or "none"}')
    return bytes(out)


def patch_point_events(data):
    """PointEvent_C: i32 count, then per event u16 event, u16 background, i32 count and 28-byte
    stages (u16 stage, u16 picture, i32 points, start and end dates at +8 and +18). Each stage has
    its own dates (TPointEventSubData.InTime), so a rerun point event moves them too."""
    out = bytearray(data)
    n, = struct.unpack_from('<i', data)
    p, count = 4, 0
    for _ in range(n):
        ev, _, m = struct.unpack_from('<HHi', data, p)
        p += 8
        for _ in range(m):
            if ev in MOVES:
                shift.delta = MOVES[ev]
                shift(out, data, p + 8)
                shift(out, data, p + 18)
                count += 1
            p += 28
    assert p == len(data), 'PointEvent_C layout changed'
    if count:
        print(f'point event stages moved: {count}')
    return bytes(out)


def patch_stage_control(data):
    """StageControl_C: until the end, i32, u16 event, i32 count, then 34-byte stage rows (u16 kind,
    u16 stage, a 10-byte item, start and end dates)."""
    out = bytearray(data)
    p = 0
    count = {}
    while p < len(data):
        ev, n = struct.unpack_from('<Hi', data, p + 4)
        p += 10
        for _ in range(n):
            if ev in MOVES:
                shift.delta = MOVES[ev]
                shift(out, data, p + 14)
                shift(out, data, p + 24)
                count[ev] = count.get(ev, 0) + 1
            p += 34
    assert p == len(data), 'StageControl_C layout changed'
    if MOVES:
        print(f'stage open times moved: {count or "none"}')
    return bytes(out)


def patch_card_contracts(data, moves):
    """ScenarioGacha_C: i32 count, 48-byte rows (u16 id first, start and end dates at +28, +38)."""
    n, = struct.unpack_from('<i', data)
    assert len(data) == 4 + n * 48, 'ScenarioGacha_C layout changed'
    out = bytearray(data)
    rows = {struct.unpack_from('<H', data, 4 + k * 48)[0]: 4 + k * 48 for k in range(n)}
    seen = set()
    for m in moves:
        cid = m['id']
        if cid in seen:
            sys.exit(f'card contract {cid} listed twice')
        seen.add(cid)
        if cid not in rows:
            sys.exit(f'card contract {cid}: no such ScenarioGacha_C row')
        p = rows[cid]
        old = struct.unpack_from('<5H', data, p + 28)
        if old[0] == 0:
            sys.exit(f'card contract {cid}: undated, nothing to move')
        shift.delta = parse_date(m['start']) - datetime.datetime(*old)
        shift(out, data, p + 28)
        shift(out, data, p + 38)
        shown = ['%04d-%02d-%02d %02d:%02d' % struct.unpack_from('<5H', out, p + q) for q in (28, 38)]
        print(f'card contract {cid}: start {shown[0]}, end {shown[1]}')
        TICKET_MOVES[struct.unpack_from('<H', data, p + 9)[0]] = shift.delta  # price id
        STORE_MOVES[struct.unpack_from('<H', data, p + 16)[0]] = shift.delta  # exchange shop id
    return bytes(out)


STORE_MOVES = {}  # card contract exchange shop id (10001 to 10008) -> timedelta

PHASE_GROUP_ROW = 4 * 2 + 3 * 10  # PhasePackGroup_C: u16 group, sort, start pack, claim mail; 3 dates
PHASE_SETTING_ROW = 76  # PhasePackSetting_C: u16 group, stage, condition, 5 x i32, 5 x 10-byte rewards
PHASE_MOVES = {}  # step-up pack group id -> timedelta, filled by patch_phase_groups


def patch_phase_groups(data, moves):
    """PhasePackGroup_C: listing moves to the new start, both deadlines by the same amount."""
    n, = struct.unpack_from('<i', data)
    assert len(data) == 4 + n * PHASE_GROUP_ROW, 'PhasePackGroup_C layout changed'
    out = bytearray(data)
    rows = {struct.unpack_from('<H', data, 4 + k * PHASE_GROUP_ROW)[0]: 4 + k * PHASE_GROUP_ROW for k in range(n)}
    for m in moves:
        gid = m['id']
        if gid in PHASE_MOVES:
            sys.exit(f'step-up pack group {gid} listed twice')
        if gid not in rows:
            sys.exit(f'step-up pack group {gid}: no such PhasePackGroup_C row')
        p = rows[gid]
        old = struct.unpack_from('<5H', data, p + 8)
        if old[0] == 0:
            sys.exit(f'step-up pack group {gid}: no listing date, nothing to move')
        shift.delta = parse_date(m['start']) - datetime.datetime(*old)
        for q in (8, 18, 28):
            shift(out, data, p + q)
        PHASE_MOVES[gid] = shift.delta
        shown = ['%04d-%02d-%02d %02d:%02d' % struct.unpack_from('<5H', out, p + q) for q in (8, 18, 28)]
        print(f'step-up pack group {gid}: listed {shown[0]}, buy until {shown[1]}, claim until {shown[2]}')
    return bytes(out)


def patch_phase_settings(data):
    """PhasePackSetting_C: a moved group's condition 1 stages unlock at a date (the five i32
    params, y m d h mi); those dates move with the group."""
    n, = struct.unpack_from('<i', data)
    assert len(data) == 4 + n * PHASE_SETTING_ROW, 'PhasePackSetting_C layout changed'
    out = bytearray(data)
    for k in range(n):
        p = 4 + k * PHASE_SETTING_ROW
        gid, stage, cond = struct.unpack_from('<3H', data, p)
        if gid not in PHASE_MOVES:
            continue
        if cond != 1:
            print(f'WARNING: step-up pack group {gid} stage {stage}: condition {cond} not moved')
            continue
        t = struct.unpack_from('<5i', data, p + 6)
        if t[0] == 0:
            continue
        nt = datetime.datetime(*t) + PHASE_MOVES[gid]
        struct.pack_into('<5i', out, p + 6, nt.year, nt.month, nt.day, nt.hour, nt.minute)
        print(f'step-up pack group {gid} stage {stage}: unlocks {nt:%Y-%m-%d %H:%M}')
    return bytes(out)


MKT_ROW = 3 * 2 + 2 * 10  # MKTEvent_C: u16 id, text id, pack id; start and end dates


def patch_mkt_events(data, moves):
    """MKTEvent_C: start moves to the new start, the end keeps the length."""
    n, = struct.unpack_from('<i', data)
    assert len(data) == 4 + n * MKT_ROW, 'MKTEvent_C layout changed'
    out = bytearray(data)
    rows = {struct.unpack_from('<H', data, 4 + k * MKT_ROW)[0]: 4 + k * MKT_ROW for k in range(n)}
    seen = set()
    for m in moves:
        mid = m['id']
        if mid in seen:
            sys.exit(f'marketing campaign {mid} listed twice')
        seen.add(mid)
        if mid not in rows:
            sys.exit(f'marketing campaign {mid}: no such MKTEvent_C row')
        p = rows[mid]
        old = struct.unpack_from('<5H', data, p + 6)
        if old[0] == 0:
            sys.exit(f'marketing campaign {mid}: undated, nothing to move')
        shift.delta = parse_date(m['start']) - datetime.datetime(*old)
        shift(out, data, p + 6)
        shift(out, data, p + 16)
        shown = ['%04d-%02d-%02d %02d:%02d' % struct.unpack_from('<5H', out, p + q) for q in (6, 16)]
        print(f'marketing campaign {mid}: start {shown[0]}, end {shown[1]}')
    return bytes(out)


def patch_special_stores(data):
    """RouletteStore (`GData.LoadSpecialStoreData`): blocks of i32 n rows; a row is u16 shop id,
    u8 ui kind, start and end dates (5 x u16 each), i32 m, then m x {u16 kind, u16 id}. A moved card
    contract's exchange shop (its row in ScenarioGacha_C, +16) opens and closes with the same move."""
    out = bytearray(data)
    p = 0
    while p < len(data):
        n, = struct.unpack_from('<i', data, p)
        p += 4
        for _ in range(n):
            sid, = struct.unpack_from('<H', data, p)
            if sid in STORE_MOVES and struct.unpack_from('<H', data, p + 3)[0]:
                shift.delta = STORE_MOVES[sid]
                shift(out, data, p + 3)
                shift(out, data, p + 13)
                shown = ['%04d-%02d-%02d %02d:%02d' % struct.unpack_from('<5H', out, p + q) for q in (3, 13)]
                print(f'card exchange shop {sid}: open {shown[0]}, close {shown[1]}')
            m, = struct.unpack_from('<i', data, p + 23)
            p += 27 + m * 4
    assert p == len(data), 'RouletteStore layout changed'
    STORE_MOVES.clear()
    return bytes(out)


TICKET_MOVES = {}  # card contract price id, then ticket item id -> timedelta


def patch_ticket_prices(data):
    """RoulettePrice_C: maps each moved card contract's price id to its ticket items."""
    n, = struct.unpack_from('<i', data)
    moves = {}
    for k in range(n):
        p = 4 + k * 29
        pid, = struct.unpack_from('<H', data, p)
        if pid in TICKET_MOVES:
            for b in range(2):
                kind, item = struct.unpack_from('<BI', data, p + 4 + b * 10 + 3)
                if kind == 4 and item:
                    moves[item] = TICKET_MOVES[pid]
    TICKET_MOVES.clear()
    TICKET_MOVES.update(moves)
    return data


def patch_item_expiry(data):
    """ItemEXP: i32 count, 25-byte rows (u16 item, limit date at +2); a rerun's ticket expires later."""
    n, = struct.unpack_from('<i', data)
    assert len(data) == 4 + n * 25, 'ItemEXP layout changed'
    out = bytearray(data)
    for k in range(n):
        p = 4 + k * 25
        item, = struct.unpack_from('<H', data, p)
        limit = struct.unpack_from('<5H', data, p + 2)
        if item in TICKET_MOVES:
            shift.delta = TICKET_MOVES[item]
            shift(out, data, p + 2)
            print(f'ticket {item}: expires %04d-%02d-%02d %02d:%02d' % struct.unpack_from('<5H', out, p + 2))
        elif limit in EVENT_ENDS:
            # an event item expiring at a moved event's end or exchange end; the client counts an
            # expired item as 0 and greys out what it pays for
            shift.delta = EVENT_ENDS[limit]
            shift(out, data, p + 2)
            print(f'event item {item}: expires %04d-%02d-%02d %02d:%02d' % struct.unpack_from('<5H', out, p + 2))
    return bytes(out)


def patch_nine_box(data):
    """NineBoxChange_C (`GData.LoadNineBoxChangeData`): i32 n, then per event u16 event, a string
    (u16 length + bytes) and 6 x {u16 group, string}; then until the end, groups: i32 flag, u16
    group, a 10-byte chest, 8 x u16 items, u16 story stage, start and end dates at +34 and +44,
    i32 m at +54, then m 54-byte cells. The puzzle, nine-box and card poke groups of a rerun open
    and close by these dates (UI_Jigsaw locks a group outside them), so they move with the event."""
    def string(p):
        return p + 2 + struct.unpack_from('<H', data, p)[0]
    out = bytearray(data)
    n, = struct.unpack_from('<i', data)
    p, owner = 4, {}
    for _ in range(n):
        ev, = struct.unpack_from('<H', data, p)
        p = string(p + 2)
        for _ in range(6):
            g, = struct.unpack_from('<H', data, p)
            if g and ev in MOVES:
                # groups 11 to 13 belong to both 65 and 91: the one that starts last owns them
                if g not in owner or STARTS.get(ev, datetime.datetime.min) > STARTS.get(owner[g], datetime.datetime.min):
                    owner[g] = ev
            p = string(p + 2)
    count = {}
    while p < len(data):
        g, = struct.unpack_from('<H', data, p + 4)
        m, = struct.unpack_from('<i', data, p + 54)
        if g in owner:
            # the group opens at its owner's new start (its table dates may be the other owner's,
            # so the owner's own move could land it a year off), and keeps its length
            ev = owner[g]
            shift.delta = (STARTS[ev] - datetime.datetime(*struct.unpack_from('<5H', data, p + 34))) if ev in STARTS else MOVES[ev]
            shift(out, data, p + 34)
            shift(out, data, p + 44)
            count.setdefault(owner[g], []).append(g)
            print(f'special exchange group {g}: open %04d-%02d-%02d %02d:%02d' % struct.unpack_from('<5H', out, p + 34)
                  + ', close %04d-%02d-%02d %02d:%02d' % struct.unpack_from('<5H', out, p + 44))
        p += 58 + m * 54
    assert p == len(data), 'NineBoxChange_C layout changed'
    if MOVES:
        print(f'special exchange groups moved: {count or "none"}')
    return bytes(out)


def patch_game_rank(data):
    """GameRank_C (`GData.LoadGameRankRewardData`): i32 n, then 25-byte rows (u16 group, u8 rank,
    u16 least score, two 10-byte rewards). Music event 31's sheets use rank group 0, which has no
    rows in 5.6.0; GFunction.MugGiftOpen then reads row getGift-1 of an empty list and throws,
    which stops UI_MugMain's setup (the song cards stay an unfilled, locked template). Add five
    group 0 rows with group 1's least scores and no rewards (specs/music.md section 9.9); the
    server adds the same rows (music.rs GROUP0_SCORES)."""
    n, = struct.unpack_from('<i', data)
    assert len(data) == 4 + 25 * n, 'GameRank_C layout changed'
    if any(struct.unpack_from('<H', data, 4 + 25 * k)[0] == 0 for k in range(n)):
        return data
    rows = b''.join(struct.pack('<HBH', 0, k, score) + bytes(20) for k, score in enumerate((1, 8, 550, 870, 1750)))
    print('rank group 0: 5 rows added (music event 31)')
    return struct.pack('<i', n + 5) + data[4:] + rows


def patch_rank_list(data):
    """RankList_C (`GData.LoadRankRewardData`): while an i32 marker is above 0, u16 event, three
    dates (start, step, end), i32 n and n 35-byte tiers. The make screen's ranking window shows
    "results already calculated" past these dates, so a moved vote event's ranking moves with it
    (the server shifts its copy the same way, `event::rerun_shift`)."""
    out = bytearray(data)
    p = 0
    while p < len(data) and struct.unpack_from('<i', data, p)[0] > 0:
        ev, = struct.unpack_from('<H', data, p + 4)
        if ev in MOVES:
            shift.delta = MOVES[ev]
            for k in range(3):
                shift(out, data, p + 6 + 10 * k)
            print(f'ranking {ev}: ' + ', '.join('%04d-%02d-%02d %02d:%02d' % struct.unpack_from('<5H', out, p + 6 + 10 * k) for k in range(3)))
        n, = struct.unpack_from('<i', data, p + 36)
        p += 40 + 35 * n
    assert p == len(data), 'RankList_C layout changed'
    return bytes(out)


def patch_quiz(data):
    """Quiz_C (`GData.LoadQuizEventData`): i32, u16 event, u16 step item, i32 n and n 9-byte
    results; then pages until the end, each an i32 marker, u16 id, u16 previous page, u16 previous
    node, u16 background, u32 power, u8 rarity, u8 level, the start date (+18 from the marker), u16
    spine, i32 m and m 8-byte nodes. A moved quiz event's pages open by the same move (the client
    checks the page date itself, `UI_Quiz.ClickedRight`, `TQuizPageData.IsTimeOpen`).
    The shift is the quiz event's new start minus page 1's date (page 1 opens at the event's own
    start in the table), not MOVES[ev]: with patch_quiz_host, 85 takes 142's dates first, so its
    move would be 142's (specs/quiz.md section 7.3)."""
    out = bytearray(data)
    ev, = struct.unpack_from('<H', data, 4)
    n, = struct.unpack_from('<i', data, 8)
    p, count = 12 + n * 9, 0
    if ev in MOVES and ev in STARTS and p < len(data):
        page1 = struct.unpack_from('<5H', data, p + 18)
        delta = STARTS[ev] - datetime.datetime(*page1) if page1[0] else MOVES[ev]
    while p < len(data):
        m, = struct.unpack_from('<i', data, p + 30)
        if ev in MOVES:
            shift.delta = delta if ev in STARTS else MOVES[ev]
            shift(out, data, p + 18)
            count += 1
            print(f'quiz {ev} page {struct.unpack_from("<H", data, p + 4)[0]}: opens %04d-%02d-%02d %02d:%02d'
                  % struct.unpack_from('<5H', out, p + 18))
        p += 34 + m * 8
    assert p == len(data), 'Quiz_C layout changed'
    return bytes(out)


def patch_music_events(data):
    """MusicEvent_C (`GData.LoadMusicEventData`): until the end, i32, u16 event, u16 background,
    i32 n and n 33-byte songs (u16 id, bgm, short bgm, name; u8 boss; u16 picture, u16 story
    stage; start and end dates at +13 and +23), then i32 m and m 12-byte star rewards. The client
    opens a song only between its own dates, so a moved music event (31 under 30) moves them."""
    out = bytearray(data)
    p, count = 0, 0
    while p < len(data):
        ev, = struct.unpack_from('<H', data, p + 4)
        n, = struct.unpack_from('<i', data, p + 8)
        p += 12
        for _ in range(n):
            if ev in MOVES:
                shift.delta = MOVES[ev]
                shift(out, data, p + 13)
                shift(out, data, p + 23)
                count += 1
                print(f'music event {ev} song {struct.unpack_from("<H", data, p)[0]}: open %04d-%02d-%02d %02d:%02d' % struct.unpack_from('<5H', out, p + 13)
                      + ', close %04d-%02d-%02d %02d:%02d' % struct.unpack_from('<5H', out, p + 23))
            p += 33
        m, = struct.unpack_from('<i', data, p)
        p += 4 + m * 12
    assert p == len(data), 'MusicEvent_C layout changed'
    if MOVES:
        print(f'music event songs moved: {count or "none"}')
    return bytes(out)


QUIZ_HOST = (85, 142, 43101)  # quiz event, box event whose screen opens it, limit stage


def patch_quiz_host(data):
    """Event_C: quiz 85 opens only from its main box event's screen, and 84 has no BoxEvent
    parts; make it a sub-event of box event 142 with 142's dates and limit stage 43101
    (specs/quiz.md section 7.3). Run before patch_events so that 85 then moves with 142."""
    quiz, host, stage = QUIZ_HOST
    n, = struct.unpack_from('<i', data)
    assert len(data) == 4 + n * EVENT_ROW, 'Event_C layout changed'
    rows = {struct.unpack_from('<H', data, 4 + k * EVENT_ROW)[0]: 4 + k * EVENT_ROW for k in range(n)}
    q, h = rows[quiz], rows[host]
    out = bytearray(data)
    struct.pack_into('<H', out, q + 2, host)
    struct.pack_into('<I', out, q + 15, stage)
    out[q + 24:q + 54] = data[h + 24:h + 54]
    print(f'quiz {quiz}: sub-event of {host}, limit stage {stage}')
    return bytes(out)


# Vote table rule (Halloween_C holds one vote event, u16 at byte 4; 126 in 5.6.0). The client's
# common event screens only find their ranking when that id is one of their own sub-events
# (specs/makeitem.md section 9.2), so it follows the rerun that is running at patch time:
#   - candidates: common event 65 -> vote event 67, common event 91 -> 93, event 126 -> 126;
#   - a candidate is running when it is in the reruns file and now (UTC+8) lies between its
#     moved start and its moved exchange end (end if it has no exchange end), both inclusive;
#   - several running: the one with the latest moved start wins; on a tie the higher vote event
#     id wins (the server's rule, src/vote.rs table_event); the others are named in a warning;
#   - none running: 126 (the table's own value).
# The server applies the same rule to its own copy of the table.
VOTE_EVENTS = {65: 67, 91: 93, 126: 126}
VOTE_DEFAULT = 126


def vote_choice(now=None):
    now = now or (datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(hours=8)).replace(tzinfo=None)
    running = [(SPANS[ev][0], VOTE_EVENTS[ev], ev) for ev in VOTE_EVENTS if ev in SPANS
               and SPANS[ev][0] <= now <= SPANS[ev][1]]
    if not running:
        return VOTE_DEFAULT, None, []
    running.sort()
    ev = running[-1][2]
    return VOTE_EVENTS[ev], ev, [r[2] for r in running[:-1]]


def patch_vote_table(data):
    old, = struct.unpack_from('<H', data, 4)
    vote, ev, others = vote_choice()
    if others:
        print(f'WARNING: vote table: reruns {others} are running too; their vote screens read event {vote}')
    why = f'rerun {ev} is running' if ev else 'no vote rerun is running'
    print(f'vote table (Halloween_C): event {old} -> {vote} ({why})')
    out = bytearray(data)
    struct.pack_into('<H', out, 4, vote)
    # The table's groups 11 to 13 carry 126's values: gift sizes (count, 3 x u16 at byte 17) 0 and
    # group pictures (pic, u16 at bytes 29, 203, 377) 0. Common event 91's vote screen
    # (UI_OiranExchange) takes each group's character from pic (ExchangeChar card) and the gift
    # sizes from count, so with zeros it draws no character and never sends set_score. While the
    # table names 93: Kuya 14008, Dante 13912, Rei 13811 and gifts 1 / 3 / 5 (specs/explore.md
    # section 10.6); otherwise the zeros 126's screen expects.
    counts, pics = ((1, 3, 5), OIRAN_PICS) if vote == 93 else ((0, 0, 0), (0, 0, 0))
    struct.pack_into('<3H', out, 17, *counts)
    for at, pic in zip((29, 203, 377), pics):
        struct.pack_into('<H', out, at, pic)
    if vote == 93:
        print(f'vote table: event 93 groups 11..13 pictures {OIRAN_PICS}, gifts {counts}')
    return bytes(out)


OIRAN_PICS = (14008, 13912, 13811)  # groups 11, 12, 13 of vote event 93: Kuya, Dante, Rei


ITEMCOLL_SUB = 19000  # src/itemcoll.rs SUB_BASE: sub-event id = 19000 + build event id


def patch_itemcoll_event(data, build=47):
    """Event_C: adds the build event's item collection sub-event (kind 19, id 19000 + build) as a
    copy of the build event's row (dates included, so run after patch_events)."""
    n, = struct.unpack_from('<i', data)
    assert len(data) == 4 + n * EVENT_ROW, 'Event_C layout changed'
    sub = ITEMCOLL_SUB + build
    rows = {struct.unpack_from('<H', data, 4 + k * EVENT_ROW)[0]: 4 + k * EVENT_ROW for k in range(n)}
    if sub in rows:
        return data
    if build not in rows:
        sys.exit(f'item collection: no Event_C row {build}')
    row = bytearray(data[rows[build]:rows[build] + EVENT_ROW])
    struct.pack_into('<HH', row, 0, sub, build)   # id, main event
    row[9] = 19                                   # kind: ItemCollect
    struct.pack_into('<I', row, 10, 0)            # parm1: no chapter
    print(f'item collection: Event_C row {sub} (kind 19 under {build})')
    return struct.pack('<i', n + 1) + data[4:] + bytes(row)


def patch_itemcoll_groups(data, build=47):
    """EventItemCollect_C: appends a copy of the build event's group under the sub-event id.
    Groups: i32, u16 key, i32 n, n rows of 32 bytes."""
    sub, p, found = ITEMCOLL_SUB + build, 0, None
    while p < len(data):
        key, n = struct.unpack_from('<Hi', data, p + 4)
        end = p + 10 + 32 * n
        if key == sub:
            return data
        if key == build and found is None:
            found = (p, end)
        p = end
    assert p == len(data), 'EventItemCollect_C layout changed'
    if found is None:
        sys.exit(f'item collection: no EventItemCollect_C group {build}')
    g = bytearray(data[found[0]:found[1]])
    struct.pack_into('<H', g, 4, sub)
    print(f'item collection: EventItemCollect_C group {sub} ({(len(g) - 10) // 32} items)')
    return data + bytes(g)


def patch_itemcoll_background(data, build=47):
    """BuildingLvUp_C (optional): a header-only copy of the build event's header under the
    sub-event id, for the screen's background. Blocks: i32, u16 event, 6 x u16, i32 n buildings
    of 22 bytes, i32 n levels of 43 bytes."""
    sub, p, head = ITEMCOLL_SUB + build, 0, None
    while p < len(data):
        ev, = struct.unpack_from('<H', data, p + 4)
        q = p + 18
        nb, = struct.unpack_from('<i', data, q)
        q += 4 + 22 * nb
        nl, = struct.unpack_from('<i', data, q)
        q += 4 + 43 * nl
        if ev == sub:
            return data
        if ev == build:
            head = data[p:p + 18]
        p = q
    assert p == len(data), 'BuildingLvUp_C layout changed'
    if head is None:
        return data
    h = bytearray(head)
    struct.pack_into('<H', h, 4, sub)
    return data + bytes(h) + struct.pack('<ii', 0, 0)


# Box event banners: UI_BoxEvent.SetUI puts GFunction.GetEventBanner(event) ("evsp{0:D3}", with the
# language suffix when that texture exists) on the header. The event's dates are part of the art
# ("2026/11/05 15:00~2026/11/26 12:00 (UTC+8)"); no table or reply field feeds them. For a rerun
# the date line is cleared and drawn again with the new Event_C start and end. Per event, measured
# on the 2048 x 512 banner (the same on all five languages): the banner bundle (one per language,
# <bundle><lang>), the strip area to clear (x0, y0, x1, y1; every row is filled with its own
# colour at ref_x, the strip being a plain vertical gradient), the text box (x0, digit top, x1,
# bottom), the digit height, the text colour and the white outline width.
BANNER_DATES = {
    142: dict(bundle='26evgp68sf', strip=(476, 449, 1572, 490), ref_x=505, box=(530, 460, 1519, 489),
              digit_h=21, fill=(68, 68, 138, 255), stroke=3),
}
BANNER_FONT = os.path.join(os.environ.get('WINDIR', r'C:\Windows'), 'Fonts', 'verdanab.ttf')


def draw_banner_dates(img, text, strip, ref_x, box, digit_h, fill, stroke, **_):
    """Clears the strip and draws text in it: Verdana Bold with a white outline, scaled so the
    digits are digit_h high and the line fills the text box width, centred on the box."""
    from PIL import Image, ImageDraw, ImageFont
    img = img.convert('RGBA')
    px = img.load()
    x0, y0, x1, y1 = strip
    for y in range(y0, y1):
        c = px[ref_x, y]
        for x in range(x0, x1):
            px[x, y] = c
    font = ImageFont.truetype(BANNER_FONT, 160)
    _, top, _, bottom = font.getbbox('0123456789')
    sw = round(stroke * (bottom - top) / digit_h)
    l, t, r, b = font.getbbox(text, stroke_width=sw)
    layer = Image.new('RGBA', (r - l, b - t), (0, 0, 0, 0))
    ImageDraw.Draw(layer).text((-l, -t), text, font=font, fill=fill, stroke_width=sw,
                               stroke_fill=(255, 255, 255, 255))
    k = digit_h / (bottom - top)
    w = box[2] - box[0]
    layer = layer.resize((w, round(layer.height * k)), Image.LANCZOS)
    img.alpha_composite(layer, (box[0], box[1] - round((top - t) * k)))
    return img


def repaint_banner_dates(env, ev, lang):
    """evsp<ev>_<lang> in a banner bundle: the date line shows the rerun's start and end."""
    start, end = SHOWN[ev]
    text = f'{start:%Y/%m/%d %H:%M}~{end:%Y/%m/%d %H:%M} (UTC+8)'
    name = f'evsp{ev:03d}_{lang}'
    for o in env.objects:
        if o.type.name == 'Texture2D':
            d = o.read()
            if d.m_Name == name:
                d.set_image(draw_banner_dates(d.image, text, **BANNER_DATES[ev]))
                d.save()
                print(f'banner {name}: date line -> {text}')
                return
    sys.exit(f'{name} not found')


def set_text(env, name, fn):
    for o in env.objects:
        if o.type.name == 'TextAsset':
            d = o.read()
            if d.m_Name == name:
                old = d.m_Script.encode('utf-8', 'surrogateescape')
                d.m_Script = fn(old).decode('utf-8', 'surrogateescape')
                d.save()
                return
    sys.exit(f'{name} not found')


def device_ready():
    """Stops with a plain message when the files cannot be copied to the device."""
    if ':' in DEV:
        subprocess.run([ADB, 'connect', DEV], capture_output=True)
    state = subprocess.run([ADB, '-s', DEV, 'get-state'], capture_output=True, text=True).stdout.strip()
    if state != 'device':
        sys.exit('no emulator answers on adb: start MuMu Player, wait for its home screen, then run this again')
    if subprocess.run([ADB, '-s', DEV, 'shell', 'ls', GAME_DATA], capture_output=True).returncode:
        sys.exit('the game has not downloaded its files on this device yet: play once with Play.cmd,\n'
                 'close the game, then run this again')


def restore_original():
    import shutil
    device_ready()
    android = sorted(glob.glob(os.path.join(mirror, 'bundle', '*', '*', 'Android')))[-1]
    if os.path.isdir(out_root):
        shutil.rmtree(out_root)
        print(f'deleted {out_root}')
    # every bundle this script may patch: tables, eventui and the box event header banners
    kinds = ['maindata', 'stringdata', 'eventui'] + [f"{b['bundle']}{l}" for b in BANNER_DATES.values() for l in LANGS]
    for kind in kinds:
        found = glob.glob(os.path.join(android, f'{kind}_assets_all_*.bundle'))
        if not found:
            continue
        path = found[0]
        subprocess.run([ADB, '-s', DEV, 'push', path, GAME_DATA], check=True, stdout=subprocess.DEVNULL)
        print(f'pushed original {os.path.basename(path)}')
    print('restart the server and the game')


def main():
    if push:
        device_ready()
    banners = json.load(open(src, encoding='utf-8'))['banners'] if os.path.exists(src) else []
    schedule = json.load(open(reruns_src, encoding='utf-8')) if os.path.exists(reruns_src) else {}
    reruns = schedule.get('reruns', [])
    cards = schedule.get('card_contracts', [])
    phase_packs = schedule.get('phase_packs', [])
    mkt_events = schedule.get('mkt_events', [])
    if not banners and not reruns and not cards and not phase_packs and not mkt_events:
        sys.exit(f'nothing to patch: neither {src} nor {reruns_src} lists anything')
    ids = [b.get('id') or FIRST_ID + k for k, b in enumerate(banners)]
    # build event 47's Resources screen needs a kind 19 sub-event row (specs/itemcoll.md section 6)
    itemcoll = any(r.get('event') == 47 for r in reruns)
    itemcoll_event = patch_itemcoll_event if itemcoll else (lambda d: d)
    rerun_ids = {r.get('event') for r in reruns}
    # quiz 85 is hosted on box event 142 (specs/quiz.md section 7.3)
    quiz_host = patch_quiz_host if QUIZ_HOST[1] in rerun_ids else (lambda d: d)
    # rerun box events: the dates on the header banner (BANNER_DATES)
    banner_edits = [(f"{BANNER_DATES[ev]['bundle']}{l}", lambda env, ev=ev, l=l: repaint_banner_dates(env, ev, l))
                    for ev in sorted(rerun_ids & BANNER_DATES.keys()) for l in LANGS]
    android = sorted(glob.glob(os.path.join(mirror, 'bundle', '*', '*', 'Android')))[-1]
    rel = os.path.relpath(android, mirror)
    out = os.path.join(out_root, rel)
    os.makedirs(out, exist_ok=True)
    for old in glob.glob(os.path.join(out, '*')):
        os.remove(old)

    new_names = {}
    for kind, edit in [
        ('maindata', lambda env: [set_text(env, 'Loginnews', lambda d: patch_loginnews(d, banners, ids)),
                                  set_text(env, 'Event_C', lambda d: itemcoll_event(patch_events(quiz_host(d), reruns))),
                                  set_text(env, 'Halloween_C', patch_vote_table),
                                  set_text(env, 'Mission', patch_missions),
                                  set_text(env, 'StageControl_C', patch_stage_control),
                                  set_text(env, 'PointEvent_C', patch_point_events),
                                  set_text(env, 'ScenarioGacha_C', lambda d: patch_card_contracts(d, cards)),
                                  set_text(env, 'PhasePackGroup_C', lambda d: patch_phase_groups(d, phase_packs)),
                                  set_text(env, 'PhasePackSetting_C', patch_phase_settings),
                                  set_text(env, 'MKTEvent_C', lambda d: patch_mkt_events(d, mkt_events)),
                                  set_text(env, 'RoulettePrice_C', patch_ticket_prices),
                                  set_text(env, 'RouletteStore', patch_special_stores),
                                  set_text(env, 'ItemEXP', patch_item_expiry),
                                  set_text(env, 'NineBoxChange_C', patch_nine_box),
                                  set_text(env, 'Quiz_C', patch_quiz),
                                  set_text(env, 'RankList_C', patch_rank_list),
                                  set_text(env, 'GameRank_C', patch_game_rank),
                                  set_text(env, 'MusicEvent_C', patch_music_events),
                                  *([set_text(env, 'EventItemCollect_C', patch_itemcoll_groups),
                                     set_text(env, 'BuildingLvUp_C', patch_itemcoll_background)] if itemcoll else [])]),
        ('stringdata', lambda env: [set_text(env, f'LoginnewsStr_{l}', lambda d, l=l: patch_strings(d, banners, ids, l))
                                    for l in LANGS]),
        *banner_edits,
    ]:
        path = glob.glob(os.path.join(android, f'{kind}_assets_all_*.bundle'))[0]
        raw = open(path, 'rb').read()
        env = UnityPy.load(raw[1:])
        edit(env)
        data = raw[:1] + env.file.save(packer='lz4')
        h = hashlib.md5(data).hexdigest()
        name = f'{kind}_assets_all_{h}.bundle'
        open(os.path.join(out, name), 'wb').write(data)
        new_names[os.path.basename(path)] = (name, h, len(data))
        print(f'{kind}: {len(data)} bytes -> {name}')

    cat_path = glob.glob(os.path.join(android, 'catalog_*.json'))[0]
    cat = json.load(open(cat_path, encoding='utf-8'))
    extra = bytearray(base64.b64decode(cat['m_ExtraDataString']))
    entries = base64.b64decode(cat['m_EntryDataString'])
    ids_list = cat['m_InternalIds']
    n, = struct.unpack_from('<i', entries)
    for k in range(n):
        iid, _, _, _, di, _, _ = struct.unpack_from('<7i', entries, 4 + 28 * k)
        base = ids_list[iid].rsplit('/', 1)[-1]
        if base not in new_names:
            continue
        name, h, size = new_names[base]
        ids_list[iid] = ids_list[iid].rsplit('/', 1)[0] + '/' + name
        # options JSON, UTF-16 with a byte-length prefix: keep the length, pad with spaces
        j = extra.find('{'.encode('utf-16-le'), di)
        ln, = struct.unpack_from('<i', extra, j - 4)
        opts = json.loads(extra[j:j + ln].decode('utf-16-le'))
        opts.update(m_Hash=h, m_Crc=0, m_BundleSize=size)
        text = json.dumps(opts, separators=(',', ':'))
        enc = text[:-1].encode('utf-16-le')
        pad = ln - len(enc) - 2
        assert pad >= 0, 'options grew'
        extra[j:j + ln] = enc + ' '.encode('utf-16-le') * (pad // 2) + '}'.encode('utf-16-le')
    cat['m_ExtraDataString'] = base64.b64encode(bytes(extra)).decode()
    body =json.dumps(cat, separators=(',', ':')).encode('utf-8')
    name = os.path.basename(cat_path)
    open(os.path.join(out, name), 'wb').write(body)
    open(os.path.join(out, name[:-5] + '.hash'), 'w').write(hashlib.md5(body).hexdigest())
    print(f'{len(banners)} banners' + (f', ids {ids[0]}..{ids[-1]}' if ids else '')
          + f'; {len(reruns)} reruns, {len(cards)} card contracts, {len(phase_packs)} step-up packs, '
          + f'{len(mkt_events)} marketing campaigns; catalog -> {out}')
    if push:
        for name, _, _ in new_names.values():
            subprocess.run([ADB, '-s', DEV, 'push', os.path.join(out, name), GAME_DATA], check=True,
                           stdout=subprocess.DEVNULL)
            print(f'pushed {name}')


restore_original() if restore else main()
