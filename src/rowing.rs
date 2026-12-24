//! The Rowing minigame (specs/rowing.md): Event_C kind 14 "Kyotei", a sub-event of a kind 15
//! map event whose screen is `UI_RunningMain` (MapEvent_C `uiKind` 1). In 5.6.0 the only data is
//! event 110 under map event 109 (2026-02-24 to 2026-03-19). Each MapEvent_C entry of type 1
//! opens one rowing course (`UI_RunningStage`, the course id in `enterPram2`) once its story stage
//! (`preStage`) is cleared. A race is free: the boat must cover the course's distance in time; the
//! client reports the time (0 = failed) and the bottles picked up. The first race of a course pays
//! its play rewards, the first finish its pass rewards; every race pays the drop for each bottle.
//! One finished race a day opens the daily chest (`stage/kyotei_event/daily`).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};

use crate::accounts::Accounts;
use crate::api::{decode, fail, ok};
use crate::pb::{activity, model, save};
use crate::player::{Player, Players, Reply, game_day, player_id};
use crate::tables::{Rd, Reward};

/// One course (`TKyoteiRowingData`).
pub struct Course {
    /// race time limit, seconds (buffs can add time)
    pub time: u32,
    pub bottle_max: u32,
    /// story stage that must be cleared first
    pub pre_stage: u32,
    /// paid once per bottle picked up
    pub drop: Reward,
    /// paid by the first finish
    pub pass: Vec<Reward>,
    /// paid by the first race
    pub play: Vec<Reward>,
}

/// Kyotei_C: one event's rowing data (`TKyoteiEventData` and the course list).
pub struct Game {
    pub event: u32,
    pub daily: Reward,
    pub courses: BTreeMap<u32, Course>,
}

/// A player's rowing record for one event (`KyoteiEventRec`).
#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rec {
    /// course id -> best finishing time in seconds
    #[serde(default)]
    pub best: BTreeMap<u32, u32>,
    /// bit (course - 1): finished once (`evt_flag`, the client's `fstPassFlag`)
    #[serde(default)]
    pub passed: u32,
    /// bit (course - 1): raced once (`kyotei_flag` / `rowing_flag`, the client's `fstPlayFlag`)
    #[serde(default)]
    pub played: u32,
    /// game day of the last finished race (`day_play`)
    #[serde(default)]
    pub play_day: i64,
    /// game day the daily chest was last opened (`day_reward`)
    #[serde(default)]
    pub reward_day: i64,
}

/// The race in progress (`stage/kyotei_event/rowing_start`).
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Try {
    pub event: u32,
    pub course: u32,
    pub sn: u64,
}

static GAME: OnceLock<Option<Game>> = OnceLock::new();

fn game() -> Option<&'static Game> {
    GAME.get_or_init(|| {
        // tests run in any order: whichever touches the data first loads the real tables
        #[cfg(test)]
        if let Ok(g) = read(Path::new("../local/tables")) {
            return Some(g);
        }
        None
    })
    .as_ref()
}

pub fn load(dir: &Path) {
    let g = match read(dir) {
        Ok(g) => {
            let limits: Vec<(u32, u32)> = g.courses.iter().map(|(&id, c)| (id, c.time)).collect();
            crate::detail!("rowing: event {}, courses (id, time limit) {limits:?}", g.event);
            Some(g)
        }
        Err(e) => {
            crate::detail!("rowing: not loaded ({e})");
            None
        }
    };
    let _ = GAME.set(g);
}

/// Kyotei_C (`GData.LoadKyoteiRowingData`): i32 (unused), u16 event, daily reward (10 bytes);
/// i32 n courses of u16 id, u16 ally group, i32 name, i32 time, u8 boat hp, u8 dizzy seconds,
/// u16 obstacle group, i32 speed, i32 distance, u8 bottle min and max, u8 checkpoint min and max,
/// u16 game background, background and music, u16 pre-stage, drop reward, 3 pass rewards and
/// 3 play rewards; then i32 n ally rows (u8 group, u16 stage ally, u16 game ally, u16 sound),
/// i32 n obstacle rows (u8 group, u16 obstacle) and i32 n buff rows (i32 id, type, value).
fn read(dir: &Path) -> Result<Game, String> {
    let b = std::fs::read(dir.join("Kyotei_C.bytes")).map_err(|e| format!("Kyotei_C: {e}"))?;
    let mut r = Rd { b: &b, p: 0 };
    r.i32()?;
    let event = r.u16()?;
    let daily = crate::alchemy::reward(&mut r)?;
    let mut courses = BTreeMap::new();
    for _ in 0..r.i32()? {
        let id = r.u16()?;
        r.take(2 + 4)?;
        let time = r.i32()?.max(0) as u32;
        r.take(1 + 1 + 2 + 4 + 4 + 1)?;
        let bottle_max = r.u8()?;
        r.take(2 + 2 * 3)?;
        let pre_stage = r.u16()?;
        let drop = crate::alchemy::reward(&mut r)?;
        let rewards = |r: &mut Rd| -> Result<Vec<Reward>, String> {
            let mut v = vec![];
            for _ in 0..3 {
                let w = crate::alchemy::reward(r)?;
                if w.kind != 0 {
                    v.push(w);
                }
            }
            Ok(v)
        };
        let pass = rewards(&mut r)?;
        let play = rewards(&mut r)?;
        courses.insert(id, Course { time, bottle_max, pre_stage, drop, pass, play });
    }
    for _ in 0..r.i32()? {
        r.take(7)?;
    }
    for _ in 0..r.i32()? {
        r.take(3)?;
    }
    for _ in 0..r.i32()? {
        r.take(12)?;
    }
    if r.p != b.len() {
        return Err(format!("Kyotei_C: {} bytes left over", b.len() - r.p));
    }
    Ok(Game { event, daily, courses })
}

fn prize(w: &Reward, times: u32) -> model::Prize {
    crate::shop::prize(w, times)
}

fn bit(course: u32) -> u32 {
    if (1..=32).contains(&course) { 1 << (course - 1) } else { 0 }
}

/// The record message. `event` is the id the client asked with (the map event, 109, when the
/// screen opens; the client checks the reply carries it). Best times sit at index course - 1,
/// as the client reads them (`TPlayerRowingData.bestTime`).
fn record(p: &Player, g: &Game, event: u32, now: i64) -> save::KyoteiEventRec {
    let r = p.rowing.get(&g.event).cloned().unwrap_or_default();
    let last = g.courses.keys().max().copied().unwrap_or(0);
    let today = game_day(now);
    save::KyoteiEventRec {
        event_id: event,
        kyotei_score: (1..=last).map(|c| r.best.get(&c).copied().unwrap_or(0)).collect(),
        kyotei_flag: r.played,
        evt_flag: r.passed,
        day_play: u32::from(r.play_day == today),
        day_reward: u32::from(r.reward_day == today),
    }
}

/// The ids the client uses for the game: the rowing event itself (start) or its map event (the
/// screen, the daily chest and the end, which sends the id of the last record).
fn owns(g: &Game, event: u32) -> bool {
    event == g.event || crate::event::events().get(&g.event).is_some_and(|r| r.main == event && r.main != 0)
}

fn running() -> bool {
    game().is_some_and(|g| crate::event::running(crate::api::now()).contains(&g.event))
}

/// The game of a running event named by `event` (the rowing event or its map event), or why not.
fn running_game(event: u32) -> Result<&'static Game, &'static str> {
    let g = game().ok_or("no rowing data")?;
    if !owns(g, event) {
        return Err("no such rowing event");
    }
    if !running() {
        return Err("the event is not running");
    }
    Ok(g)
}

/// `Stage.kyotei_event_recs` of the login save (`GData.SetStageData` -> `SetRowingData`): the
/// running event's record under its map event id, so the map screen opens without asking.
pub fn login_rec(p: &Player) -> save::KyoteiEventRec {
    match game().filter(|_| running()) {
        Some(g) => {
            let main = crate::event::events().get(&g.event).map_or(g.event, |r| if r.main != 0 { r.main } else { g.event });
            record(p, g, main, crate::api::now())
        }
        None => Default::default(),
    }
}

/// For a rerun: forgets the event's record. Returns how many records went.
pub fn forget(p: &mut Player, event: u32) -> usize {
    usize::from(p.rowing.remove(&event).is_some())
}

fn refuse(call: &str, why: &str) -> axum::response::Response {
    println!("stage/kyotei_event/{call}: refused: {why}");
    fail(StatusCode::BAD_REQUEST, why)
}

/// `GET gs/stage/kyotei_event/{event}` -> `KyoteiEventRec` (`CustomProtocol.AskKyoteiEventRecs`,
/// sent by `UI_RunningMain.OpenUI` when the stored record is for another event).
pub async fn get(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, UrlPath(event): UrlPath<u32>) -> Reply {
    let id = player_id(&acc, &headers)?;
    let g = running_game(event).map_err(|w| refuse("", w))?;
    Ok(ok(&players.with(id, |p| record(p, g, event, crate::api::now()))))
}

/// `POST gs/stage/kyotei_event/rowing_start`, `RowingStartRequest{event_id, stage_id}` ->
/// `RowingStartResponse{sn}` (`UI_RunningStage.ClickedChallenge`, after its own pre-stage check).
pub async fn start(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::RowingStartRequest = decode(&headers, &body)?;
    let g = running_game(req.event_id).map_err(|w| refuse("rowing_start", w))?;
    let res = players.with(id, |p| start_in(p, g, req.stage_id)).map_err(|w| refuse("rowing_start", w))?;
    println!("stage/kyotei_event/rowing_start: player {id} races course {} as {}", req.stage_id, res.sn);
    Ok(ok(&res))
}

fn start_in(p: &mut Player, g: &Game, course: u32) -> Result<activity::RowingStartResponse, &'static str> {
    let c = g.courses.get(&course).ok_or("no such course")?;
    if c.pre_stage != 0 && p.stages.get(&c.pre_stage).is_none_or(|f| f & 1 == 0) {
        return Err("the course's story stage is not cleared");
    }
    let sn = u64::from_str_radix(&crate::api::random_hex(8), 16).unwrap_or(1) | 1;
    p.rowing_try = Some(Try { event: g.event, course, sn });
    Ok(activity::RowingStartResponse { sn })
}

/// `POST gs/stage/kyotei_event/rowing_end`, `RowingEndRequest{event_id, stage_id, sn, time,
/// bottle}` -> `RowingEndResponse{best_time, evt_flag, rowing_flag, prizes}`
/// (`UI_RunningGame.ClickedGameOver`). `time` is the finishing time in whole seconds, 0 for a
/// failed race. The client stores `best_time` at index course - 1 when it is not 0, takes both
/// flags, marks the day played when it sent a time, and adds every prize itself
/// (`GReward.ShowAndAddRewardList`); the server does the same.
pub async fn end(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::RowingEndRequest = decode(&headers, &body)?;
    let g = running_game(req.event_id).map_err(|w| refuse("rowing_end", w))?;
    let now = crate::api::now();
    let res = players
        .with(id, |p| {
            match p.rowing_try {
                Some(t) if t.event == g.event && t.course == req.stage_id && t.sn == req.sn => {}
                _ => return Err("no such race"),
            }
            p.rowing_try = None;
            end_in(p, g, req.stage_id, req.time, req.bottle, now)
        })
        .map_err(|w| refuse("rowing_end", w))?;
    println!(
        "stage/kyotei_event/rowing_end: player {id} course {} time {} bottles {} -> best {}, {} prizes",
        req.stage_id,
        req.time,
        req.bottle,
        res.best_time,
        res.prizes.len()
    );
    Ok(ok(&res))
}

fn end_in(p: &mut Player, g: &Game, course: u32, time: u32, bottles: u32, now: i64) -> Result<activity::RowingEndResponse, &'static str> {
    let c = g.courses.get(&course).ok_or("no such course")?;
    let bottles = bottles.min(c.bottle_max);
    let r = p.rowing.entry(g.event).or_default();
    let mut prizes: Vec<model::Prize> = vec![];
    if r.played & bit(course) == 0 {
        prizes.extend(c.play.iter().map(|w| prize(w, 1)));
    }
    r.played |= bit(course);
    if time > 0 {
        if r.passed & bit(course) == 0 {
            prizes.extend(c.pass.iter().map(|w| prize(w, 1)));
        }
        r.passed |= bit(course);
        let best = r.best.entry(course).or_insert(time);
        *best = (*best).min(time);
        r.play_day = game_day(now);
    }
    if bottles > 0 && c.drop.kind != 0 {
        prizes.push(prize(&c.drop, bottles));
    }
    let res = activity::RowingEndResponse {
        best_time: r.best.get(&course).copied().unwrap_or(0),
        evt_flag: r.passed,
        rowing_flag: r.played,
        prizes,
    };
    for z in &res.prizes {
        p.give(z);
    }
    Ok(res)
}

/// `POST gs/stage/kyotei_event/daily`, `RowingDailyRewardRequest{event_id}` ->
/// `RowingDailyRewardResponse{prizes}` (`UI_RunningMain.ClickedReward`, sent only when the day is
/// played and the chest not yet opened). Pays Kyotei_C's daily reward once a game day.
pub async fn daily(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::RowingDailyRewardRequest = decode(&headers, &body)?;
    let g = running_game(req.event_id).map_err(|w| refuse("daily", w))?;
    let res = players.with(id, |p| daily_in(p, g, crate::api::now())).map_err(|w| refuse("daily", w))?;
    println!("stage/kyotei_event/daily: player {id} opens the daily chest");
    Ok(ok(&res))
}

fn daily_in(p: &mut Player, g: &Game, now: i64) -> Result<activity::RowingDailyRewardResponse, &'static str> {
    let today = game_day(now);
    let r = p.rowing.entry(g.event).or_default();
    if r.play_day != today {
        return Err("no race finished today");
    }
    if r.reward_day == today {
        return Err("the daily chest is already open");
    }
    r.reward_day = today;
    let prizes = vec![prize(&g.daily, 1)];
    for z in &prizes {
        p.give(z);
    }
    Ok(activity::RowingDailyRewardResponse { prizes })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game_110() -> Option<Game> {
        let dir = Path::new("../local/tables");
        if !dir.join("Kyotei_C.bytes").exists() {
            return None;
        }
        Some(read(dir).unwrap())
    }

    #[test]
    fn table_of_event_110() {
        let Some(g) = game_110() else { return };
        assert_eq!(g.event, 110);
        assert_eq!((g.daily.kind, g.daily.pra1, g.daily.pra2), (4, 40102, 20));
        assert_eq!(g.courses.keys().copied().collect::<Vec<_>>(), vec![5, 6, 7, 8]);
        let got: Vec<(u32, u32, u32)> = g.courses.values().map(|c| (c.time, c.bottle_max, c.pre_stage)).collect();
        assert_eq!(got, vec![(50, 3, 49703), (50, 4, 49706), (45, 6, 49709), (45, 2, 49713)]);
        for c in g.courses.values() {
            assert_eq!((c.drop.kind, c.drop.pra1, c.drop.pra2), (4, 40102, 30));
            assert_eq!(c.pass.iter().map(|w| (w.kind, w.pra2)).collect::<Vec<_>>(), vec![(2, 100)]);
            assert_eq!(c.play.iter().map(|w| (w.kind, w.pra2)).collect::<Vec<_>>(), vec![(2, 30)]);
        }
        assert!(game().is_some_and(|x| x.event == 110));
    }

    #[test]
    fn races_pay_first_rewards_once_and_the_daily_chest_once_a_day() {
        let Some(g) = game_110() else { return };
        let now = 1_781_000_000;
        let mut p = Player::default();
        let gems = p.gamept_free;
        assert!(start_in(&mut p, &g, 4).is_err(), "no course 4");
        assert!(start_in(&mut p, &g, 5).is_err(), "story stage 49703 not cleared");
        p.stages.insert(49703, 1);
        let s = start_in(&mut p, &g, 5).unwrap();
        assert_eq!(p.rowing_try, Some(Try { event: 110, course: 5, sn: s.sn }));
        assert!(s.sn != 0);
        assert!(daily_in(&mut p, &g, now).is_err(), "nothing finished yet");

        // a failed race with 2 bottles: play reward and 2 x 30 tokens, no time, no pass
        let r = end_in(&mut p, &g, 5, 0, 2, now).unwrap();
        assert_eq!((r.best_time, r.evt_flag, r.rowing_flag), (0, 0, 1 << 4));
        let got: Vec<(u32, u32, u32)> = r.prizes.iter().map(|z| (z.kind, z.pra1, z.pra2)).collect();
        assert_eq!(got, vec![(2, 1, 30), (4, 40102, 60)]);
        assert_eq!(p.gamept_free, gems + 30);
        assert!(daily_in(&mut p, &g, now).is_err(), "a failed race does not count");

        // a finish in 41 s with 9 bottles reported (3 at most): pass reward, best 41
        let r = end_in(&mut p, &g, 5, 41, 9, now).unwrap();
        assert_eq!((r.best_time, r.evt_flag, r.rowing_flag), (41, 1 << 4, 1 << 4));
        let got: Vec<(u32, u32, u32)> = r.prizes.iter().map(|z| (z.kind, z.pra1, z.pra2)).collect();
        assert_eq!(got, vec![(2, 1, 100), (4, 40102, 90)]);
        assert_eq!(p.items[&40102], 150);
        // a slower finish keeps the best and pays only bottles
        let r = end_in(&mut p, &g, 5, 47, 1, now).unwrap();
        assert_eq!((r.best_time, r.prizes.len()), (41, 1));
        let r = end_in(&mut p, &g, 5, 38, 0, now).unwrap();
        assert_eq!((r.best_time, r.prizes.len()), (38, 0));

        let rec = record(&p, &g, 109, now);
        assert_eq!((rec.event_id, rec.kyotei_flag, rec.evt_flag, rec.day_play, rec.day_reward), (109, 16, 16, 1, 0));
        assert_eq!(rec.kyotei_score, vec![0, 0, 0, 0, 38, 0, 0, 0]);

        let d = daily_in(&mut p, &g, now).unwrap();
        assert_eq!(d.prizes.iter().map(|z| (z.kind, z.pra1, z.pra2)).collect::<Vec<_>>(), vec![(4, 40102, 20)]);
        assert_eq!(p.items[&40102], 150 + 30 + 20);
        assert!(daily_in(&mut p, &g, now).is_err(), "once a day");
        assert_eq!(record(&p, &g, 109, now).day_reward, 1);
        // the next game day starts fresh
        let tomorrow = now + 86_400;
        let rec = record(&p, &g, 109, tomorrow);
        assert_eq!((rec.day_play, rec.day_reward), (0, 0));
        assert!(daily_in(&mut p, &g, tomorrow).is_err());
        end_in(&mut p, &g, 5, 40, 0, tomorrow).unwrap();
        assert!(daily_in(&mut p, &g, tomorrow).is_ok());

        assert_eq!(forget(&mut p, 110), 1);
        assert_eq!(record(&p, &g, 109, now).kyotei_score, vec![0; 8]);
        assert_eq!(forget(&mut p, 110), 0);
    }
}
