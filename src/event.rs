//! Events (specs/events.md): the events running by Event_C's dates, and their calls.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};

use crate::accounts::Accounts;
use crate::api::{self, decode, fail, ok};
use crate::pb::{activity, model, save};
use crate::player::{Player, Players, Reply, player_id};
use crate::tables::{Rd, Reward};

#[derive(Clone, Default)]
pub struct EventRow {
    /// the event this one belongs to (its own id for a main event)
    pub main: u32,
    /// `EEventKind`: 98 multi-team stages, 99 tower, 2 stage event, 17 return event, 18 hexagon
    /// map, ...
    pub kind: u32,
    /// for stage events, the event's chapter in Stage_C; for a hexagon map, its Hexagon_C map
    pub parm1: u32,
    /// for a return event, its BackBonus_C row
    pub parm2: u32,
    pub start: i64,
    /// the exchange shop stays open until this time
    pub exchange: i64,
    /// CharacterBonus group: allies that raise this event's points
    pub allies: u32,
    /// the event's end (its stages and deeds close; the exchange stays open until `exchange`)
    pub end: i64,
}

static EVENTS: OnceLock<BTreeMap<u32, EventRow>> = OnceLock::new();
/// event id -> seconds its dates moved (reruns, and the rows naming a rerun as main event)
static SHIFTS: OnceLock<BTreeMap<u32, i64>> = OnceLock::new();

/// How far a rerun moved this event's dates (0 if it is not moved). Tables dated with the event
/// (its deeds) move by the same amount.
/// How many events run again on moved dates.
pub fn rerun_count() -> usize {
    SHIFTS.get().map_or(0, |s| s.values().filter(|v| **v != 0).count())
}

pub fn rerun_shift(event: u32) -> i64 {
    SHIFTS.get().and_then(|s| s.get(&event)).copied().unwrap_or(0)
}

pub fn events() -> &'static BTreeMap<u32, EventRow> {
    EVENTS.get_or_init(BTreeMap::new)
}

/// The quiz event and the box event that hosts it while it is rerun (specs/quiz.md section 7.3).
pub const QUIZ: u32 = 85;
pub const QUIZ_HOST: u32 = 142;
/// The host's first story stage, the quiz's new limit stage.
const QUIZ_HOST_STAGE: u32 = 43101;

/// Local rule, matching `tools/patch_tables.py`: quiz 85 belongs to box event 84, whose stage
/// chapter 44300 is missing from 5.6.0's Stage_C, so 84's screen never opens and the quiz button
/// with it. While box event 142 is a rerun, row 85 becomes a sub-event of 142: main 142, limit
/// stage 43101, and 142's dates, so that the rerun then moves it with 142 (and `reset_in` for 142
/// reaches the quiz). Returns whether the row was changed.
fn host_quiz(rows: &mut BTreeMap<u32, EventRow>, reruns: &str) -> bool {
    let hosted = serde_json::from_str::<serde_json::Value>(reruns)
        .ok()
        .and_then(|v| v.get("reruns").and_then(|r| r.as_array()).cloned())
        .is_some_and(|list| list.iter().any(|r| r.get("event").and_then(|e| e.as_u64()) == Some(u64::from(QUIZ_HOST))));
    let Some(host) = rows.get(&QUIZ_HOST).map(|h| (h.start, h.end, h.exchange)) else { return false };
    match rows.get_mut(&QUIZ) {
        Some(q) if hosted => {
            q.main = QUIZ_HOST;
            q.parm2 = QUIZ_HOST_STAGE;
            (q.start, q.end, q.exchange) = host;
            true
        }
        _ => false,
    }
}

/// Event_C (`GData.LoadEventData`): i32 count, then u16 id, u16 main event, u8 sort, u16 picture,
/// u16 music, u8 type (`EEventKind`), u32 parm1, u8 limit, u32 parm2, u16 ally group, u8 special
/// exchange, u16 icon, start, end and exchange-end dates.
pub fn load(dir: &Path, reruns: &Path) {
    let read = || -> Result<BTreeMap<u32, EventRow>, String> {
        let b = std::fs::read(dir.join("Event_C.bytes")).map_err(|e| format!("Event_C: {e}"))?;
        let mut r = Rd { b: &b, p: 0 };
        let mut out = BTreeMap::new();
        for _ in 0..r.i32()? {
            let id = r.u16()?;
            let main = r.u16()?;
            r.take(1 + 2 + 2)?;
            let kind = r.u8()?;
            let parm1 = r.u32()?;
            r.u8()?;
            let parm2 = r.u32()?;
            let allies = r.u16()?;
            r.take(1 + 2)?;
            let (start, end, exchange) = (r.date()?, r.date()?, r.date()?);
            out.insert(id, EventRow { main, kind, parm1, parm2, start, exchange: exchange.max(end), allies, end });
        }
        Ok(out)
    };
    let e = match read() {
        Ok(mut e) => {
            match std::fs::read_to_string(reruns) {
                Ok(text) => {
                    if host_quiz(&mut e, &text) {
                        crate::detail!("event reruns: quiz {QUIZ} hosted by box event {QUIZ_HOST} (its box event 84 has no stages in 5.6.0)");
                    }
                    let (lines, shifts) = apply_reruns(&mut e, &text);
                    for line in lines {
                        crate::detail!("event reruns: {line}");
                    }
                    let _ = SHIFTS.set(shifts);
                }
                Err(_) => println!("event reruns: none ({} not found)", reruns.display()),
            }
            let now = api::now();
            let live: Vec<u32> = e.iter().filter(|(_, r)| r.is_running(now)).map(|(&id, _)| id).collect();
            crate::detail!("events: {} in the table, running now: {live:?}", e.len());
            e
        }
        Err(e) => {
            crate::detail!("events: not loaded ({e})");
            BTreeMap::new()
        }
    };
    let _ = EVENTS.set(e);
    let _ = ALLY_BONUS.set(read_ally_bonus(dir));
    let x = match load_exchanges(dir) {
        Ok(x) => {
            crate::detail!("event exchanges: {} events", x.len());
            x
        }
        Err(e) => {
            crate::detail!("event exchanges: not loaded ({e})");
            BTreeMap::new()
        }
    };
    let _ = EXCHANGES.set(x);
}

/// CharacterBonus: group id -> rows of (ally, kind, percent).
static ALLY_BONUS: OnceLock<BTreeMap<u32, Vec<(u32, u32, u32)>>> = OnceLock::new();

/// CharacterBonus (`GData.GetBonusCharList`): blocks of i32 count, then per group u16 id, i32
/// count and rows of u16 ally, u8 kind, u32 percent.
pub(crate) fn read_ally_bonus(dir: &Path) -> BTreeMap<u32, Vec<(u32, u32, u32)>> {
    let mut out = BTreeMap::new();
    let Ok(b) = std::fs::read(dir.join("CharacterBonus.bytes")) else { return out };
    let mut r = Rd { b: &b, p: 0 };
    let mut read = || -> Result<(), String> {
        while r.p < b.len() {
            for _ in 0..r.i32()? {
                let id = r.u16()?;
                let mut rows = vec![];
                for _ in 0..r.i32()? {
                    rows.push((r.u16()?, r.u8()?, r.u32()?));
                }
                out.insert(id, rows);
            }
        }
        Ok(())
    };
    if let Err(e) = read() {
        println!("event ally bonus: CharacterBonus not read ({e})");
    }
    out
}

/// Percent added to event `event`'s points for a clear by `team` with star flag `flag`
/// (specs/events.md section 13). Allies: `EventPointBonusCalculator.Calc`, the percent of each team
/// slot whose ally is in the event's CharacterBonus group, counted only when the group's first row
/// has kind 1. Stars: in a point event (kind 8), each star condition met adds its StarGroup bonus,
/// as `UI_TanabataPointResult` lists them.
pub fn point_boost(event: u32, team: &[u32], flag: u32, star_group: u32) -> u32 {
    let Some(row) = events().get(&event) else { return 0 };
    let rows = ALLY_BONUS.get().and_then(|g| g.get(&row.allies)).map(Vec::as_slice).unwrap_or(&[]);
    let stars = if row.kind == 8 {
        crate::tables::get().and_then(|t| t.star_groups.get(&star_group)).map_or(0, |c| star_bonus(c, flag))
    } else {
        0
    };
    ally_bonus(rows, team) + stars
}

/// `points` raised by `boost` percent, rounded up as the client's Assault estimate does
/// (`UI_StageInfo.ClickedSkip`: `Mathf.CeilToInt((100 + bonus) * points / 100f)`).
pub fn boosted(points: u32, boost: u32) -> u32 {
    (points * (100 + boost)).div_ceil(100)
}

fn ally_bonus(rows: &[(u32, u32, u32)], team: &[u32]) -> u32 {
    if rows.first().map(|r| r.1) != Some(1) {
        return 0;
    }
    team.iter().take(5).filter_map(|c| rows.iter().find(|r| r.0 == *c)).map(|r| r.2).sum()
}

fn star_bonus(conds: &[crate::tables::StarCond; 3], flag: u32) -> u32 {
    conds.iter().enumerate().filter(|(i, _)| flag >> (i + 1) & 1 == 1).map(|(_, c)| c.bonus).sum()
}

/// `local/reruns.json` (specs/events.md section 12): `{"reruns": [{"event", "start"}]}`. Each
/// rerun's start moves to `start` (game-local `YYYY-MM-DD HH:MM`) and its other dates keep their
/// lengths; rows naming it as main event move with it. The client gets the same dates from
/// `tools/patch_tables.py`. Returns one line per rerun, or per refusal.
fn apply_reruns(rows: &mut BTreeMap<u32, EventRow>, text: &str) -> (Vec<String>, BTreeMap<u32, i64>) {
    #[derive(serde::Deserialize)]
    struct Rerun {
        event: u32,
        start: String,
    }
    #[derive(serde::Deserialize)]
    struct File {
        #[serde(default)]
        reruns: Vec<Rerun>,
    }
    let file: File = match serde_json::from_str(text) {
        Ok(f) => f,
        Err(e) => return (vec![format!("not read ({e})")], BTreeMap::new()),
    };
    let mut out = vec![];
    let mut shifts = BTreeMap::new();
    let mut seen = std::collections::BTreeSet::new();
    for r in file.reruns {
        let ev = r.event;
        let Some(row) = rows.get(&ev) else {
            out.push(format!("{ev}: no such Event_C row, skipped"));
            continue;
        };
        if !seen.insert(ev) {
            out.push(format!("{ev}: listed twice, skipped"));
            continue;
        }
        if row.main != ev {
            out.push(format!("{ev}: a sub-event of {}, skipped (move {} instead)", row.main, row.main));
            continue;
        }
        if row.start == 0 {
            out.push(format!("{ev}: undated, skipped"));
            continue;
        }
        let Some(start) = parse_local(&r.start) else {
            out.push(format!("{ev}: start {:?} is not YYYY-MM-DD HH:MM, skipped", r.start));
            continue;
        };
        let delta = start - row.start;
        let moved: Vec<u32> = rows.iter().filter(|(id, x)| **id == ev || x.main == ev).map(|(id, _)| *id).collect();
        for id in &moved {
            shifts.insert(*id, delta);
            let x = rows.get_mut(id).expect("listed");
            if x.start != 0 {
                x.start += delta;
            }
            if x.exchange != 0 {
                x.exchange += delta;
            }
            if x.end != 0 {
                x.end += delta;
            }
        }
        let days = (rows[&ev].exchange - start) as f64 / 86400.0;
        out.push(format!("{ev} (rows {moved:?}) moved to start {}, open {days:.1} days with the exchange", r.start));
    }
    (out, shifts)
}

/// "2026-12-15 15:00" (game-local time) -> unix seconds.
pub fn parse_local(s: &str) -> Option<i64> {
    let (d, t) = s.trim().split_once(' ').unwrap_or((s.trim(), "00:00"));
    let d: Vec<i64> = d.split('-').map(|x| x.parse().ok()).collect::<Option<_>>()?;
    let t: Vec<i64> = t.split(':').map(|x| x.parse().ok()).collect::<Option<_>>()?;
    match (d.as_slice(), t.as_slice()) {
        ([y, mo, da], [h, mi]) => Some(crate::tables::local_to_unix(*y, *mo, *da, *h, *mi)),
        _ => None,
    }
}

/// Unix seconds -> "2026-12-15 15:00" (game-local time); 0 -> "-".
pub fn fmt_local(t: i64) -> String {
    if t == 0 {
        return "-".into();
    }
    let s = t + 8 * 3600;
    let (days, rem) = (s.div_euclid(86400), s.rem_euclid(86400));
    // days since 1970-01-01 to a civil date (Howard Hinnant's algorithm)
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}", rem / 3600, rem % 3600 / 60)
}

/// An EventChange_C entry: `give` for `need`. A need of event points (kind 9) is a milestone: the
/// points are not spent. Any other need (the event's shop item) is paid each time.
pub struct Exchange {
    /// times it can be taken, 0 = no limit
    pub limit: u32,
    pub give: Reward,
    pub need: Reward,
}

static EXCHANGES: OnceLock<BTreeMap<u32, BTreeMap<u32, Exchange>>> = OnceLock::new();

fn exchanges() -> &'static BTreeMap<u32, BTreeMap<u32, Exchange>> {
    EXCHANGES.get_or_init(BTreeMap::new)
}

/// EventChange_C (`GData.LoadEventChangeData`), until the data ends: i32, u16 event id, u8 type
/// (`EExchangeType`), u8 special, 8 x u16 item ids, i32 count, then per entry u16 exchange id, u8
/// limit, the item given and the item needed (10 bytes each), u8 target flag.
fn load_exchanges(dir: &Path) -> Result<BTreeMap<u32, BTreeMap<u32, Exchange>>, String> {
    let b = std::fs::read(dir.join("EventChange_C.bytes")).map_err(|e| format!("EventChange_C: {e}"))?;
    let mut r = Rd { b: &b, p: 0 };
    let mut out = BTreeMap::new();
    while r.p < b.len() {
        r.i32()?;
        let event = r.u16()?;
        r.take(1 + 1 + 8 * 2)?;
        let mut list = BTreeMap::new();
        for _ in 0..r.i32()? {
            let id = r.u16()?;
            let limit = r.u8()?;
            let give = crate::alchemy::reward(&mut r)?;
            let need = crate::alchemy::reward(&mut r)?;
            r.u8()?;
            list.insert(id, Exchange { limit, give, need });
        }
        out.insert(event, list);
    }
    Ok(out)
}

/// Login's `Basic.event_exchange_recs`: each event's points (`score`) and exchanges taken.
pub fn exchange_recs(p: &Player) -> Vec<save::basic::EventExchangeRec> {
    let ids: std::collections::BTreeSet<u32> = p.event_points.keys().chain(p.event_exchanges.keys()).copied().collect();
    ids.into_iter()
        .map(|id| save::basic::EventExchangeRec {
            id,
            score: p.event_points.get(&id).copied().unwrap_or(0),
            infos: p
                .event_exchanges
                .get(&id)
                .into_iter()
                .flatten()
                .map(|(&id, &times)| activity::EventExchangeInfo { id, times })
                .collect(),
        })
        .collect()
}

/// `POST gs/event/exchange`, `EventExchangeRequest{id, infos: {id, times}}` ->
/// `EventExchangeResponse{prizes, items, infos}`: takes each exchange `times` more times. Milestones
/// need the points reached; shop entries are paid with their item. `infos` are the new totals and
/// `items` the counts of the items paid.
pub async fn exchange(
    State(acc): State<Accounts>,
    State(players): State<Players>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::EventExchangeRequest = decode(&headers, &body)?;
    println!("event/exchange: event {} {:?}", req.id, req.infos.iter().map(|i| (i.id, i.times)).collect::<Vec<_>>());
    let table = exchanges().get(&req.id).ok_or_else(|| fail(StatusCode::BAD_REQUEST, "no such event exchange"))?;
    players.with(id, |p| {
        let mut out = activity::EventExchangeResponse::default();
        let mut paid = std::collections::BTreeSet::new();
        for info in &req.infos {
            let x = table.get(&info.id).ok_or_else(|| fail(StatusCode::BAD_REQUEST, "no such exchange"))?;
            let taken = p.event_exchanges.get(&req.id).and_then(|m| m.get(&info.id)).copied().unwrap_or(0);
            let times = info.times.max(1);
            if x.limit > 0 && taken + times > x.limit {
                return Err(fail(StatusCode::BAD_REQUEST, "exchange limit reached"));
            }
            match x.need.kind {
                9 => {
                    if p.event_points.get(&x.need.pra1).copied().unwrap_or(0) < x.need.pra2 {
                        return Err(fail(StatusCode::BAD_REQUEST, "not enough event points"));
                    }
                }
                4 => {
                    let cost = x.need.pra2 * times;
                    let have = p.items.entry(x.need.pra1).or_default();
                    if *have < cost {
                        return Err(fail(StatusCode::BAD_REQUEST, "not enough items"));
                    }
                    *have -= cost;
                    paid.insert(x.need.pra1);
                }
                // chapter stars, a milestone like event points. Seasons reuse each other's tables,
                // so the chapter named can be another season's: a tower counts the stars of its
                // own chapter and Lost Relics the relics of its own season cleared, as the client
                // shows them.
                11 => {
                    let have = match events().get(&req.id) {
                        Some(e) if e.kind == 99 => chapter_stars(p, e.parm1),
                        Some(e) if e.kind == 98 => crate::relics::cleared(p, req.id),
                        _ => chapter_stars(p, x.need.pra1),
                    };
                    if have < x.need.pra2 {
                        return Err(fail(StatusCode::BAD_REQUEST, "not enough stars"));
                    }
                }
                k => {
                    println!("event/exchange: cost kind {k} is not known; refused");
                    return Err(fail(StatusCode::BAD_REQUEST, "unknown cost"));
                }
            }
            let prize = crate::shop::prize(&x.give, times);
            p.give(&prize);
            out.prizes.push(prize);
            let total = taken + times;
            p.event_exchanges.entry(req.id).or_default().insert(info.id, total);
            out.infos.push(activity::EventExchangeInfo { id: info.id, times: total });
        }
        out.items = paid
            .into_iter()
            .map(|id| model::Item { id, qty: p.items.get(&id).copied().unwrap_or(0), ..Default::default() })
            .collect();
        Ok(ok(&out))
    })
}

/// Events running at `now`, their exchange week included.
pub fn running(now: i64) -> Vec<u32> {
    events().iter().filter(|(_, r)| r.is_running(now)).map(|(&id, _)| id).collect()
}

impl EventRow {
    /// From its start until its exchange end. A row with no dates (event 1, the permanent daily
    /// stages) always runs: the client opens an EventStage_C stage only when its event is listed
    /// in `gs/events` (`TEventStageData.inTimeServer`).
    pub fn is_running(&self, now: i64) -> bool {
        (self.start == 0 && self.exchange == 0) || (self.start <= now && now < self.exchange)
    }
}

/// The running event of one kind, with its row.
fn running_kind(kind: u32) -> Option<(u32, &'static EventRow)> {
    let now = api::now();
    events().iter().find(|(_, r)| r.kind == kind && r.is_running(now)).map(|(&id, r)| (id, r))
}

/// A rerun starts fresh (specs/events.md section 12): the first login at or after a moved event's
/// start clears that event's old progress once, for it and every row naming it as main event:
/// the stages of its chapter (kinds 2, 7, 8, 98 and 99; three chapters for a map event, kind 15) or of its parts (kind 6, with their part
/// records) and their star claims, its EventStage_C clears,
/// its points, exchanges (special exchange groups too) and deeds; for a vote event (kind 9) its votes and
/// every chapter that names it (`vote::forget`); for a DMMD event (kind 23) its chapters, branches,
/// map position and talks (`explore::forget`); its minigame records (Catch, Shooting, Push-block,
/// Quiz, Rowing, Item making, Music, item collection), its fund record, its building levels (kind 7)
/// and its pixel decor (`eightbits::forget`). The start is kept in `rerun_seen`, so a later login, or the
/// same rerun after a restart, keeps the new progress; moving the rerun again clears again.
/// Returns the events cleared, each with a short count of what went.
pub fn reset_reruns(p: &mut Player, now: i64) -> Vec<(u32, String)> {
    match SHIFTS.get() {
        Some(shifts) => reset_in(p, now, shifts, events()),
        None => vec![],
    }
}

fn reset_in(p: &mut Player, now: i64, shifts: &BTreeMap<u32, i64>, events: &BTreeMap<u32, EventRow>) -> Vec<(u32, String)> {
    let mut out = vec![];
    for (&event, _) in shifts.iter().filter(|(_, s)| **s != 0) {
        let Some(row) = events.get(&event) else { continue };
        if now < row.start || p.rerun_seen.get(&event) == Some(&row.start) {
            continue;
        }
        p.rerun_seen.insert(event, row.start);
        let (mut stages, mut points, mut exchanges, mut deeds, mut chats, mut votes, mut minigames) = (0, 0, 0, 0, 0, 0, 0);
        let mut funds = 0;
        let mut builds = 0;
        let mut decor = 0;
        for (&id, r) in events.iter().filter(|(id, r)| **id == event || r.main == event) {
            // a map event (kind 15, specs/rowing.md) has three chapters: story (parm1), battle
            // (parm1 + 100) and the map's own stages (parm1 + 200)
            let chapters = match r.kind {
                2 | 7 | 8 | 98 | 99 => 1,
                15 => 3,
                _ => 0,
            };
            for chapter in (0..chapters).map(|k| r.parm1 + 100 * k).filter(|_| r.parm1 > 0) {
                let ids: Vec<u32> = p.stages.range(chapter + 1..chapter + 100).map(|(&s, _)| s).collect();
                stages += ids.len();
                for s in ids {
                    p.stages.remove(&s);
                }
                p.chapter_flags.remove(&chapter);
            }
            // a box event's parts are chapters of their own (BoxEvent)
            stages += crate::box_event::forget(p, id);
            for s in crate::stage::event_stage_ids(id) {
                stages += usize::from(p.event_stages.remove(&s).is_some());
            }
            points += p.event_points.remove(&id).unwrap_or(0);
            exchanges += p.event_exchanges.remove(&id).map(|m| m.len()).unwrap_or(0);
            exchanges += crate::ninebox::forget(p, id); // special exchange groups
            chats += p.chat_unlocks.remove(&id).map(|l| l.len()).unwrap_or(0);
            deeds += crate::scenario_deed::forget(p, id);
            chats += crate::board::forget(p, id);
            chats += crate::catch::forget(p, id);
            let (vote_stages, groups) = crate::vote::forget(p, id, r.kind == 9);
            stages += vote_stages;
            votes += groups;
            minigames += crate::shooting::forget(p, id);
            minigames += crate::sokoban::forget(p, id);
            // a DMMD event (type 23): its chapters' stages, branches, map position and talks
            stages += crate::explore::forget(p, id);
            decor += crate::eightbits::forget(p, id); // pixel decor figures, board and walk-in
            minigames += crate::quiz::forget(p, id);
            minigames += crate::rowing::forget(p, id);
            minigames += crate::makeitem::forget(p, id);
            minigames += crate::common::forget(p, id); // chosen home picture
            minigames += crate::leaderboard::forget(p, id); // rank rewards taken
            minigames += crate::music::forget(p, id);
            funds += crate::fund::forget(p, id);
            builds += crate::buildings::forget(p, id);
            minigames += crate::itemcoll::forget(p, id); // item collection queues
            let event_deed = |d: u32| crate::mission::tab(d) == crate::mission::Tab::Event && d <= 1000;
            for (&d, _) in crate::mission::loaded_deeds().into_iter().flatten().filter(|(d, x)| x.serial == id && event_deed(**d)) {
                let had = p.missions.remove(&d).is_some();
                deeds += usize::from(p.mission_claimed.remove(&d) || had);
            }
        }
        let chats = if chats > 0 { format!(", {chats} chats") } else { String::new() };
        let votes = if votes > 0 { format!(", {votes} vote groups") } else { String::new() };
        let minigames = if minigames > 0 { format!(", {minigames} minigame records") } else { String::new() };
        let funds = if funds > 0 { format!(", {funds} fund records") } else { String::new() };
        let builds = if builds > 0 { format!(", {builds} building records") } else { String::new() };
        let decor = if decor > 0 { format!(", {decor} pixel decor records") } else { String::new() };
        out.push((event, format!("{stages} stages, {points} points, {exchanges} exchanges, {deeds} deeds{chats}{votes}{minigames}{funds}{builds}{decor}")));
    }
    out
}

/// Stars won in a chapter: bits 1 to 3 of each stage's flag.
pub fn chapter_stars(p: &Player, chapter: u32) -> u32 {
    p.stages.range(chapter + 1..chapter + 100).map(|(_, &f)| (f >> 1 & 7).count_ones()).sum()
}

/// A chapter's record from the save: its stages (ids `chapter + 1` to `chapter + 99`) and claims.
/// The login save's `Stage.map_event` (`GData.SetMapEventData`): the running map event (kind 15,
/// the latest started) with its three chapters (story parm1, battle parm1 + 100, map parm1 + 200).
/// The client keeps one map event record and checks a map event's stages only there
/// (`TEventData.get_CheckLimit`), so without it story clears are lost at every login and
/// sub-events gated on them (item making 66 on stage 49701) stay locked.
pub fn map_event_rec(p: &Player, now: i64) -> save::CommonEventRec {
    map_event_rec_in(p, now, events())
}

fn map_event_rec_in(p: &Player, now: i64, events: &BTreeMap<u32, EventRow>) -> save::CommonEventRec {
    let latest = events
        .iter()
        .filter(|(_, r)| r.kind == 15 && r.parm1 > 0 && r.is_running(now))
        .max_by_key(|(id, r)| (r.start, **id));
    match latest {
        Some((&event_id, r)) => save::CommonEventRec {
            event_id,
            chapter_recs: (0..3).map(|k| chapter_rec(p, r.parm1 + 100 * k)).collect(),
            home_pic: 0,
        },
        None => Default::default(),
    }
}

pub fn chapter_rec(p: &Player, chapter: u32) -> save::stage::ChapterRec {
    save::stage::ChapterRec {
        id: chapter,
        flag: p.chapter_flags.get(&chapter).copied().unwrap_or(0),
        stage_recs: p
            .stages
            .range(chapter + 1..chapter + 100)
            .map(|(&id, &flag)| save::stage::Rec { id, flag, ..Default::default() })
            .collect(),
    }
}

/// `GET gs/stage/multi_team_stage` -> `GetMultiTeamStageRec`: the running multi-team event
/// (`EEventKind` 98), its chapter's stage records and the runs of its relics.
pub async fn multi_team_stage(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    let out = players.with(id, |p| match running_kind(98) {
        Some((event_id, row)) => crate::pb::stage::GetMultiTeamStageRec {
            event_id,
            chapter_recs: vec![chapter_rec(p, row.parm1)],
            multiteam_recs: crate::relics::recs(p, Some(event_id)),
        },
        None => Default::default(),
    });
    Ok(ok(&out))
}

/// `GET gs/stage/tower/recs` -> `GetTowerRec`: the running tower event (`EEventKind` 99) and its
/// chapter's stage records.
pub async fn tower_recs(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    let out = players.with(id, |p| match running_kind(99) {
        Some((tower_id, row)) => {
            crate::pb::stage::GetTowerRec { tower_id, chapter_recs: Some(chapter_rec(p, row.parm1)) }
        }
        None => Default::default(),
    });
    Ok(ok(&out))
}

/// `GET gs/stage/point_event` -> `GetPointEvent`: the running point event (`EEventKind` 8) and its
/// chapter's stage records (specs/events.md section 13). The client (`UI_TanabataMain.AskEventPoint`)
/// takes the reply only when `event_id` is the event its screen opened for, then passes each
/// stage record to `GStageMgr.PassStage`.
pub async fn point_event(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    let out = players.with(id, |p| match running_kind(8) {
        Some((event_id, row)) => crate::pb::stage::GetPointEvent { event_id, chapter_recs: vec![chapter_rec(p, row.parm1)] },
        None => Default::default(),
    });
    Ok(ok(&out))
}

/// `GET gs/event/common/save` -> `CommonEventRec{event_id, chapter_recs, home_pic}`
/// (`CustomProtocol.GetCommonEventData`). Sent with no event id by the Sand Summer screen
/// (`UI_SandSummer`, CommonEvent_C kind 1) as it opens; the client refuses a reply whose
/// `event_id` is not the event it opened (message 0x9eff) and otherwise stores the record
/// (`GData.SetCommonEventData`). Local rule: the screen that asks is the music event's, so the
/// answer is the running common event (kind 12) that has a music sub-event (kind 13), with its
/// chapter. The login save's `Stage.common_event` carries the same record.
pub async fn common_save(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    let out = players.with(id, |p| common_event_rec(p, api::now()));
    println!("event/common/save: player {id} -> event {}", out.event_id);
    Ok(ok(&out))
}

/// See `common_save`.
pub fn common_event_rec(p: &Player, now: i64) -> save::CommonEventRec {
    common_event_rec_in(p, now, events(), true)
}

/// The login save's `Stage.common_event`, a single record: the running common event that started
/// last, whatever its screen (common event 91's screen reads its `home_pic` from here;
/// specs/explore.md section 10). `event/common/save` stays on the music event (`common_save`).
pub fn login_common_event_rec(p: &Player, now: i64) -> save::CommonEventRec {
    common_event_rec_in(p, now, events(), false)
}

fn common_event_rec_in(p: &Player, now: i64, events: &BTreeMap<u32, EventRow>, music_only: bool) -> save::CommonEventRec {
    let has_music = |main: u32| events.iter().any(|(&id, r)| id != main && r.main == main && r.kind == 13);
    let latest = events
        .iter()
        .filter(|(id, r)| r.kind == 12 && r.is_running(now) && (!music_only || has_music(**id)))
        .max_by_key(|(id, r)| (r.start, **id));
    match latest {
        Some((&event_id, r)) => save::CommonEventRec {
            event_id,
            chapter_recs: if r.parm1 > 0 { vec![chapter_rec(p, r.parm1)] } else { vec![] },
            home_pic: crate::common::home_pic(p, event_id),
        },
        None => Default::default(),
    }
}

/// The running point events' chapter records, for the login save's `Stage.point_event`.
pub fn point_event_recs(p: &Player) -> Vec<save::stage::ChapterRec> {
    let now = api::now();
    events().values().filter(|r| r.kind == 8 && r.is_running(now)).map(|r| chapter_rec(p, r.parm1)).collect()
}

/// `GET gs/events` -> `GetNowEvents`: the events running by the table's dates and the daily stages
/// open today.
pub async fn now_events(State(acc): State<Accounts>, headers: HeaderMap) -> Reply {
    player_id(&acc, &headers)?;
    Ok(ok(&now_events_pb(api::now())))
}

/// `GetNowEvents`: the running events, then the EventStage_C stages open now. The client
/// (`GData.SetEventData`) reads an id from 10001 to 60063 as an event stage and opens only listed
/// ones (`TEventStageData.inTimeServer`); smaller and larger ids are events.
pub fn now_events_pb(now: i64) -> activity::GetNowEvents {
    let events = running(now);
    let stages = crate::stage::open_event_stages(now, &events);
    activity::GetNowEvents { events: events.into_iter().chain(stages).map(|id| activity::Event { id }).collect() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_dates_print_back() {
        for s in ["2026-12-15 15:00", "2024-02-29 00:05", "2023-06-10 00:00", "1999-12-31 23:59"] {
            assert_eq!(fmt_local(parse_local(s).unwrap()), s);
        }
        assert_eq!(fmt_local(0), "-");
    }

    #[test]
    fn point_bonuses_follow_the_client() {
        use crate::tables::StarCond;
        // event 63's CharacterBonus group 23 (part) and team 1 of the test save: +16%
        let rows = [(13704, 1, 20), (12006, 1, 8), (12002, 1, 8), (12003, 1, 8)];
        assert_eq!(ally_bonus(&rows, &[12002, 12003, 13707, 13003, 11007]), 16);
        // a group whose first row is not kind 1 counts nothing (`EventPointBonusCalculator.Calc`)
        assert_eq!(ally_bonus(&[(12002, 2, 8)], &[12002]), 0);
        // only the first five slots count
        assert_eq!(ally_bonus(&rows, &[1, 2, 3, 4, 5, 12002]), 0);
        let c = |bonus| StarCond { kind: 0, parm: 0, bonus };
        let conds = [c(10), c(10), c(10)];
        assert_eq!(star_bonus(&conds, 15), 30);
        assert_eq!(star_bonus(&conds, 1 | 4), 10);
        // 24 base points with +46%: 35.04, rounded up to 36 as the client's Assault hint says
        assert_eq!(boosted(24, 46), 36);
        assert_eq!(boosted(24, 50), 36);
        assert_eq!(boosted(24, 0), 24);
    }

    #[test]
    fn a_rerun_clears_old_progress_once() {
        let row = |main, start| EventRow { main, kind: 2, parm1: 23700, parm2: 0, start, exchange: start + 100, allies: 0, end: start + 50 };
        let events = BTreeMap::from([(141, row(141, 1000)), (146, EventRow { parm1: 23900, ..row(146, 0) })]);
        let shifts = BTreeMap::from([(141, 500)]);
        let mut p = Player::default();
        p.stages.extend([(23701, 15), (23751, 15), (23901, 15), (101, 15)]);
        p.chapter_flags.insert(23700, 1);
        p.event_points.extend([(141, 55), (146, 1055)]);
        p.event_exchanges.insert(141, BTreeMap::from([(1, 1)]));
        p.sokoban.insert(141, crate::sokoban::Rec { entrances: [1].into(), cleared: [1].into() });
        // before the rerun starts nothing changes
        assert!(reset_in(&mut p, 999, &shifts, &events).is_empty());
        assert_eq!(p.event_points[&141], 55);
        let out = reset_in(&mut p, 1000, &shifts, &events);
        assert_eq!(out, vec![(141, "2 stages, 55 points, 1 exchanges, 0 deeds, 2 minigame records".to_string())]);
        assert!(p.sokoban.is_empty());
        assert_eq!(p.stages.keys().copied().collect::<Vec<_>>(), vec![101, 23901]);
        assert!(p.chapter_flags.is_empty() && !p.event_exchanges.contains_key(&141));
        assert_eq!(p.event_points.get(&146), Some(&1055));
        // new progress in the same rerun stays
        p.event_points.insert(141, 85);
        assert!(reset_in(&mut p, 1050, &shifts, &events).is_empty());
        assert_eq!(p.event_points[&141], 85);
        // the rerun moved again: cleared again
        let events = BTreeMap::from([(141, row(141, 2000))]);
        assert_eq!(reset_in(&mut p, 2000, &shifts, &events).len(), 1);
        assert!(!p.event_points.contains_key(&141));
        // a sub-event's Shooting record goes with its main event (DMMD 136 and Shooting 137)
        let events = BTreeMap::from([(136, EventRow { kind: 23, parm1: 0, ..row(136, 3000) }), (137, EventRow { kind: 24, parm1: 0, ..row(136, 3000) })]);
        p.shooting.insert(137, crate::shooting::Rec { star: 3, score: 45 });
        crate::eightbits::grant(&mut p, 136, 4);
        let out = reset_in(&mut p, 3000, &BTreeMap::from([(136, 9), (137, 9)]), &events);
        assert_eq!(out[0], (136, "0 stages, 0 points, 0 exchanges, 0 deeds, 1 minigame records, 1 pixel decor records".to_string()));
        assert!(p.shooting.is_empty() && p.eight_bits.is_empty());
        // a music event's record goes with its common event (30 and music 31)
        let events = BTreeMap::from([(30, EventRow { kind: 12, parm1: 0, ..row(30, 4000) }), (31, EventRow { kind: 13, parm1: 0, ..row(30, 4000) })]);
        p.music.insert(31, crate::music::Rec { total: 500, ..Default::default() });
        p.music_run = Some(crate::music::Run { event: 31, sheet: 40011, sn: 7 });
        let out = reset_in(&mut p, 4000, &BTreeMap::from([(30, 9), (31, 9)]), &events);
        assert_eq!(out[0].1, "0 stages, 0 points, 0 exchanges, 0 deeds, 1 minigame records");
        assert!(p.music.is_empty() && p.music_run.is_none());
    }

    #[test]
    fn the_common_event_save_is_the_one_with_a_music_sub_event() {
        let mut ev = BTreeMap::new();
        ev.insert(30, EventRow { main: 30, kind: 12, parm1: 36000, start: 100, exchange: 1000, ..Default::default() });
        ev.insert(31, EventRow { main: 30, kind: 13, start: 100, exchange: 1000, ..Default::default() });
        ev.insert(95, EventRow { main: 95, kind: 12, parm1: 50000, start: 200, exchange: 1000, ..Default::default() });
        ev.insert(96, EventRow { main: 95, kind: 10, start: 200, exchange: 1000, ..Default::default() });
        let mut p = Player::default();
        p.stages.insert(36001, 15);
        let rec = common_event_rec_in(&p, 500, &ev, true);
        assert_eq!(rec.event_id, 30);
        assert_eq!(rec.chapter_recs[0].id, 36000);
        assert_eq!(rec.chapter_recs[0].stage_recs.len(), 1);
        assert_eq!(common_event_rec_in(&p, 2000, &ev, true).event_id, 0);
        assert_eq!(common_event_rec_in(&p, 500, &ev, false).event_id, 95, "login: the latest common event");
    }

    #[test]
    fn the_running_map_event_sends_its_three_chapters_at_login() {
        let mut ev = BTreeMap::new();
        ev.insert(109, EventRow { main: 109, kind: 15, parm1: 49700, start: 100, exchange: 1000, ..Default::default() });
        ev.insert(5, EventRow { main: 5, kind: 15, parm1: 40000, start: 10, exchange: 50, ..Default::default() });
        let mut p = Player::default();
        p.stages.insert(49701, 15);
        p.stages.insert(49801, 7);
        let rec = map_event_rec_in(&p, 500, &ev);
        assert_eq!(rec.event_id, 109);
        let ids: Vec<u32> = rec.chapter_recs.iter().map(|c| c.id).collect();
        assert_eq!(ids, vec![49700, 49800, 49900]);
        assert_eq!(rec.chapter_recs[0].stage_recs[0].id, 49701);
        assert_eq!(rec.chapter_recs[1].stage_recs[0].flag, 7);
        assert_eq!(map_event_rec_in(&p, 2000, &ev).event_id, 0);
    }

    #[test]
    fn a_map_event_rerun_clears_its_three_chapters_and_rowing() {
        // map event 109 (kind 15, chapter 49700) and its rowing event 110 (kind 14)
        let row = |main, kind, parm1| EventRow { main, kind, parm1, parm2: 202, start: 1000, exchange: 1100, allies: 0, end: 1050 };
        let events = BTreeMap::from([(109, row(109, 15, 49700)), (110, row(109, 14, 0))]);
        let mut p = Player::default();
        p.stages.extend([(49703, 15), (49851, 15), (49901, 1), (50001, 1), (101, 15)]);
        p.rowing.insert(110, crate::rowing::Rec { passed: 16, played: 16, ..Default::default() });
        let out = reset_in(&mut p, 1000, &BTreeMap::from([(109, 9), (110, 9)]), &events);
        assert_eq!(out[0], (109, "3 stages, 0 points, 0 exchanges, 0 deeds, 1 minigame records".to_string()));
        assert_eq!(p.stages.keys().copied().collect::<Vec<_>>(), vec![101, 50001]);
        assert!(p.rowing.is_empty());
    }

    #[test]
    fn a_common_event_rerun_clears_its_item_making_record() {
        // common event 65 (kind 12) and its item making event 66 (kind 16)
        let row = |main, kind, parm1, parm2| EventRow { main, kind, parm1, parm2, start: 1000, exchange: 1100, allies: 0, end: 1050 };
        let events = BTreeMap::from([(65, row(65, 12, 49700, 202)), (66, row(65, 16, 0, 49701))]);
        let mut p = Player::default();
        p.make_item.insert(66, crate::makeitem::Rec { flag: 3, best: 65, total: 300 });
        p.make_item_try = Some(crate::makeitem::Try { event: 66, auto: 0, sn: 7 });
        p.event_points.insert(66, 300);
        let out = reset_in(&mut p, 1000, &BTreeMap::from([(65, 9), (66, 9)]), &events);
        assert_eq!(out[0], (65, "0 stages, 300 points, 0 exchanges, 0 deeds, 1 minigame records".to_string()));
        assert!(p.make_item.is_empty() && p.make_item_try.is_none());
    }

    #[test]
    fn a_vote_rerun_clears_votes() {
        let row = EventRow { main: 126, kind: 9, parm1: 35100, parm2: 202, start: 1000, exchange: 1100, allies: 41, end: 1050 };
        let events = BTreeMap::from([(126, row)]);
        let shifts = BTreeMap::from([(126, 500)]);
        let mut p = Player::default();
        p.votes.entry(126).or_default().insert(11, crate::vote::Vote { score: 40, pic: 711 });
        p.stages.extend([(35101, 1), (101, 15)]);
        let out = reset_in(&mut p, 1000, &shifts, &events);
        assert_eq!(out.len(), 1);
        assert!(out[0].1.starts_with("1 stages") && out[0].1.ends_with(", 1 vote groups"), "{out:?}");
        assert!(p.votes.is_empty());
        assert_eq!(p.stages.keys().copied().collect::<Vec<_>>(), vec![101]);
    }

    #[test]
    fn a_box_rerun_clears_its_quiz() {
        // quiz event 85 is a sub-event of box event 84: moving 84 clears 85's quiz record
        let row = |main, kind| EventRow { main, kind, parm1: 44300, parm2: 0, start: 1000, exchange: 1100, allies: 0, end: 1050 };
        let events = BTreeMap::from([(84, row(84, 6)), (85, row(84, 11))]);
        let mut p = Player::default();
        let mut rec = crate::quiz::Rec::default();
        rec.pages.insert(1, crate::quiz::PageRec { now: 101, nodes: BTreeMap::from([(101, 0)]) });
        p.quiz.insert(85, rec);
        let out = reset_in(&mut p, 1000, &BTreeMap::from([(84, 500), (85, 500)]), &events);
        assert_eq!(out[0].0, 84);
        assert!(out[0].1.ends_with(", 1 minigame records"), "{out:?}");
        assert!(p.quiz.is_empty());
    }

    #[test]
    fn a_build_rerun_clears_its_chapter_and_levels() {
        // build event 47 (kind 7): its chapter 32100 and its building levels go
        let row = EventRow { main: 47, kind: 7, parm1: 32100, parm2: 202, start: 1000, exchange: 1100, allies: 0, end: 1050 };
        let events = BTreeMap::from([(47, row)]);
        let mut p = Player::default();
        p.stages.extend([(32101, 1), (32117, 3), (101, 15)]);
        p.buildings.entry(47).or_default().insert(331, 5);
        p.event_points.insert(47, 200);
        let out = reset_in(&mut p, 1000, &BTreeMap::from([(47, 500)]), &events);
        assert_eq!(out.len(), 1);
        assert!(out[0].1.starts_with("2 stages, 200 points") && out[0].1.ends_with(", 1 building records"), "{out:?}");
        assert!(p.buildings.is_empty());
        assert_eq!(p.stages.keys().copied().collect::<Vec<_>>(), vec![101]);
    }

    #[test]
    fn the_quiz_moves_under_its_host_only_when_the_host_is_rerun() {
        let mut rows = BTreeMap::new();
        rows.insert(QUIZ, EventRow { main: 84, kind: 11, parm2: 44301, start: 10, end: 20, exchange: 30, ..Default::default() });
        rows.insert(QUIZ_HOST, EventRow { main: QUIZ_HOST, kind: 6, start: 100, end: 200, exchange: 300, ..Default::default() });
        assert!(!host_quiz(&mut rows.clone(), r#"{"reruns":[{"event":84,"start":"2026-12-16 15:00"}]}"#));
        assert!(host_quiz(&mut rows, r#"{"reruns":[{"event":142,"start":"2026-12-16 15:00"}]}"#));
        let q = &rows[&QUIZ];
        assert_eq!((q.main, q.parm2, q.start, q.end, q.exchange), (QUIZ_HOST, QUIZ_HOST_STAGE, 100, 200, 300));
    }

    #[test]
    fn reruns_move_dates_and_count_as_running() {
        let at = |y, mo, d, h, mi| crate::tables::local_to_unix(y, mo, d, h, mi);
        let row = |main, start, exchange| EventRow { main, kind: 2, parm1: 0, parm2: 0, start, exchange, allies: 0, end: exchange };
        let mut rows = BTreeMap::new();
        // event 141 as in Event_C: 2026-10-22 15:00, exchange until 2026-11-12 12:00
        rows.insert(141, row(141, at(2026, 10, 22, 15, 0), at(2026, 11, 12, 12, 0)));
        rows.insert(142, row(141, at(2026, 10, 23, 0, 0), at(2026, 11, 5, 12, 0)));
        rows.insert(1, row(1, 0, 0));
        rows.insert(143, row(141, 0, 0));
        let now = at(2026, 12, 20, 0, 0);
        assert!(!rows[&141].is_running(now));
        let text = r#"{"reruns": [{"event": 141, "start": "2026-12-15 15:00"}, {"event": 141, "start": "2027-01-01 00:00"},
            {"event": 1, "start": "2027-01-01 00:00"}, {"event": 142, "start": "2027-01-01 00:00"}]}"#;
        let (lines, shifts) = apply_reruns(&mut rows, text);
        assert_eq!(shifts[&141], at(2026, 12, 15, 15, 0) - at(2026, 10, 22, 15, 0));
        assert_eq!(shifts.get(&142), shifts.get(&141));
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert!(rows[&141].is_running(now));
        assert_eq!(rows[&141].start, at(2026, 12, 15, 15, 0));
        assert_eq!(rows[&141].exchange, at(2027, 1, 5, 12, 0));
        // a row naming 141 as main moves by the same amount; undated rows stay undated
        assert_eq!(rows[&142].start, at(2026, 12, 16, 0, 0));
        assert_eq!((rows[&143].start, rows[&143].exchange), (0, 0));
        assert_eq!((rows[&1].start, rows[&1].exchange), (0, 0));
        assert!(lines[1].contains("twice") && lines[2].contains("undated") && lines[3].contains("sub-event"));
    }

    #[test]
    fn exchange_recs_carry_points_and_counts() {
        let mut p = Player::default();
        p.give(&model::Prize { kind: 9, rarity: 0, pra1: 146, pra2: 55 });
        p.give(&model::Prize { kind: 9, rarity: 0, pra1: 146, pra2: 85 });
        p.event_exchanges.entry(146).or_default().insert(3, 1);
        let recs = exchange_recs(&p);
        assert_eq!(recs.len(), 1);
        assert_eq!((recs[0].id, recs[0].score), (146, 140));
        assert_eq!((recs[0].infos[0].id, recs[0].infos[0].times), (3, 1));
    }
}
