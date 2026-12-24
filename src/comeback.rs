//! The return event (specs/events.md section 11): the comeback login bonus, the return missions and
//! the hexagon map. Offline the comeback is always on: when no run is going, the next login starts
//! one, which lasts the BackBonus_C row's countdown (30 days) and starts fresh.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};

use crate::accounts::Accounts;
use crate::api::{self, decode, fail, ok};
use crate::mission::Tab;
use crate::pb::{activity, bonus, mission, model};
use crate::player::{Player, Players, Reply, empty, game_day, player_id};
use crate::tables::Rd;

const DAY: i64 = 86400;

/// A BackBonus_C row (`TLoginSpRewardData`): one reward per day, a run lasting `countdown` days
/// (`Duration`), offered until `end`.
pub struct Back {
    pub id: u32,
    pub countdown: u32,
    pub end: i64,
    pub days: Vec<model::Prize>,
}

/// A Hexagon_C point (`THexagonPointData`): the stage it holds (0 for none), what clearing it
/// gives and what unlocking it costs.
pub struct Point {
    pub id: u32,
    pub x: i32,
    pub y: i32,
    pub stage: u32,
    pub rewards: Vec<model::Prize>,
    pub costs: Vec<model::Prize>,
}

/// A Hexagon_C map (`THexagonData`): the start tile's position and the points by id.
pub struct Map {
    pub start: (i32, i32),
    pub points: Vec<Point>,
}

impl Map {
    fn start_point(&self) -> u32 {
        self.points.iter().find(|p| (p.x, p.y) == self.start).map_or(1, |p| p.id)
    }
}

/// A comeback run in the save: started at `start`, `days` bonus days claimed, the last on game day
/// `last`.
#[derive(Clone, Copy, Default, Serialize, Deserialize, PartialEq, Debug)]
#[serde(default)]
pub struct Run {
    pub start: i64,
    pub days: u32,
    pub last: i64,
}

/// A hexagon map in the save: the map, the tile the player stands on and each point's state by
/// point id - 1 (`EHexagonState`: 0 locked, 1 unlocked, 2 cleared).
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Debug)]
#[serde(default)]
pub struct Hexagon {
    pub map: u32,
    pub now: u32,
    pub flags: Vec<u8>,
}

static BACKS: OnceLock<Vec<Back>> = OnceLock::new();
/// item id -> the comeback it belongs to (Item_C time type 3, time = BackBonus_C id)
static ITEMS: OnceLock<BTreeMap<u32, u32>> = OnceLock::new();
static MAPS: OnceLock<BTreeMap<u32, Map>> = OnceLock::new();

fn prize(r: &mut Rd) -> Result<model::Prize, String> {
    let (kind, rarity, pra1, pra2) = (r.u8()?, r.u8()?, r.i32()? as u32, r.i32()? as u32);
    Ok(model::Prize { kind, rarity, pra1, pra2 })
}

/// BackBonus_C (`GData.mBackBonusDic`), until the data ends: i32 > 0, then u16 id, u16 ally, u8, u8
/// emotion, u16 banner, u16 background, u16 countdown days, the end date, i32 count and per day u8
/// day and an item.
fn read_backs(b: &[u8]) -> Result<Vec<Back>, String> {
    let mut r = Rd { b, p: 0 };
    let mut out = Vec::new();
    while r.more()? {
        let id = r.u16()?;
        r.take(2 + 1 + 1 + 2 + 2)?;
        let countdown = r.u16()?;
        let end = r.date()?;
        let mut days = Vec::new();
        for _ in 0..r.i32()? {
            r.u8()?;
            days.push(prize(&mut r)?);
        }
        out.push(Back { id, countdown, end, days });
    }
    Ok(out)
}

/// Hexagon_C (`GData.LoadHexagonData`), written for version 8: u8 version, i32 maps, then per map
/// u16 id, u16, u8, u16 background, f32 scale, i16 x and i16 y of the start tile, u8, i32 count
/// and that many u16 (the map's items); i32 areas, each u16 id, a date, u16, u8 has a check point,
/// i16 x, i16 y; i32 points, each u16 id, i16 x, i16 y, u16 area, u8, u16 icon, u16 stage, i32
/// count and that many u8, i32 count and that many rewards, u16, i32 count and that many costs.
fn read_maps(b: &[u8]) -> Result<BTreeMap<u32, Map>, String> {
    let mut r = Rd { b, p: 0 };
    let version = r.u8()?;
    if version != 8 {
        return Err(format!("version {version}, read as 8"));
    }
    let i16 = |r: &mut Rd| -> Result<i32, String> { Ok(r.u16()? as u16 as i16 as i32) };
    let mut out = BTreeMap::new();
    for _ in 0..r.i32()? {
        let id = r.u16()?;
        r.take(2 + 1 + 2 + 4)?;
        let start = (i16(&mut r)?, i16(&mut r)?);
        r.u8()?;
        for _ in 0..r.i32()? {
            r.u16()?;
        }
        for _ in 0..r.i32()? {
            r.u16()?;
            r.date()?;
            r.take(2 + 1 + 2 + 2)?;
        }
        let mut points = Vec::new();
        for _ in 0..r.i32()? {
            let pid = r.u16()?;
            let (x, y) = (i16(&mut r)?, i16(&mut r)?);
            r.take(2 + 1 + 2)?;
            let stage = r.u16()?;
            let n = r.i32()?;
            r.take(n.max(0) as usize)?;
            let rewards = (0..r.i32()?).map(|_| prize(&mut r)).collect::<Result<Vec<_>, _>>()?;
            r.u16()?;
            let costs = (0..r.i32()?).map(|_| prize(&mut r)).collect::<Result<Vec<_>, _>>()?;
            points.push(Point { id: pid, x, y, stage, rewards, costs });
        }
        out.insert(id, Map { start, points });
    }
    Ok(out)
}

/// Item_C: i32 count, 40-byte records; byte 12 is the time type (`TItemData.timeType`) and the
/// u32 after it the time. Time type 3 marks an item of one comeback run (the Map Survey items):
/// the client keeps it in the bag under `run end x 100000 + id` (`GFunction.SetBagCount`).
fn read_items(b: &[u8]) -> Result<BTreeMap<u32, u32>, String> {
    let mut r = Rd { b, p: 0 };
    let mut out = BTreeMap::new();
    for _ in 0..r.i32()? {
        let rec = r.take(40)?;
        if rec[12] == 3 {
            let id = u32::from(u16::from_le_bytes([rec[0], rec[1]]));
            out.insert(id, u32::from_le_bytes([rec[13], rec[14], rec[15], rec[16]]));
        }
    }
    Ok(out)
}

pub fn load(dir: &Path) {
    match std::fs::read(dir.join("Item_C.bytes")).map_err(|e| e.to_string()).and_then(|b| read_items(&b)) {
        Ok(i) => {
            crate::detail!("comeback items: {:?}", i);
            let _ = ITEMS.set(i);
        }
        Err(e) => crate::detail!("comeback items: not loaded ({e})"),
    }
    match std::fs::read(dir.join("BackBonus_C.bytes")).map_err(|e| e.to_string()).and_then(|b| read_backs(&b)) {
        Ok(b) => {
            let now = api::now();
            let open: Vec<(u32, Option<u32>)> =
                b.iter().filter(|x| now < x.end).map(|x| (x.id, return_event(x.id))).collect();
            crate::detail!("comeback bonuses: {} in the table, open now (with their return event): {open:?}", b.len());
            let _ = BACKS.set(b);
        }
        Err(e) => crate::detail!("comeback bonuses: not loaded ({e})"),
    }
    match std::fs::read(dir.join("Hexagon_C.bytes")).map_err(|e| e.to_string()).and_then(|b| read_maps(&b)) {
        Ok(m) => {
            crate::detail!("hexagon maps: {:?}", m.iter().map(|(id, m)| (*id, m.points.len())).collect::<Vec<_>>());
            let _ = MAPS.set(m);
        }
        Err(e) => crate::detail!("hexagon maps: not loaded ({e})"),
    }
}

/// The return event (Event_C type 17) whose `parm2` names this BackBonus_C row
/// (`GData.BackIdToEventId`).
fn return_event(back: u32) -> Option<u32> {
    crate::event::events().iter().find(|(_, e)| e.kind == 17 && e.parm2 == back).map(|(&id, _)| id)
}

fn run_end(back: &Back, run: &Run) -> i64 {
    run.start + i64::from(back.countdown) * DAY
}

/// The comeback runs going at `now`, with their table rows.
fn active(p: &Player, now: i64) -> impl Iterator<Item = (&'static Back, Run)> + '_ {
    BACKS
        .get()
        .into_iter()
        .flatten()
        .filter_map(move |b| p.backs.get(&b.id).filter(|r| now < run_end(b, r)).map(|r| (b, *r)))
}

/// The start of the comeback run of BackBonus_C row `back` going at `now`, if one is.
pub fn run_start(p: &Player, back: u32, now: i64) -> Option<i64> {
    active(p, now).find(|(b, _)| b.id == back).map(|(_, r)| r.start)
}

/// A new run: the comeback's missions, items and hexagon maps start over.
fn start_run(p: &mut Player, back: &Back, now: i64) {
    p.backs.insert(back.id, Run { start: now, days: 0, last: 0 });
    for (item, _) in ITEMS.get().into_iter().flatten().filter(|(_, b)| **b == back.id) {
        p.items.remove(item);
    }
    crate::mission::reset(p, Tab::Recall);
    if let Some(event) = return_event(back.id) {
        let subs: Vec<u32> = crate::event::events().iter().filter(|(_, e)| e.main == event).map(|(&id, _)| id).collect();
        for id in subs {
            p.hexagons.remove(&id);
        }
    }
}

/// The BackBonus_C rows still offered and tied to a return event.
fn offered(now: i64) -> impl Iterator<Item = &'static Back> {
    BACKS.get().into_iter().flatten().filter(move |b| now < b.end && return_event(b.id).is_some())
}

/// Starts a run for each offered comeback that has none going. Called by the login reply (whose
/// mission save must already list the run's deeds) and by `game/bonus`.
pub fn start_runs(p: &mut Player, now: i64) {
    for back in offered(now) {
        if !p.backs.get(&back.id).is_some_and(|r| now < run_end(back, r)) {
            start_run(p, back, now);
        }
    }
}

/// The comeback part of `gs/game/bonus` (`salmon`, read into `GData.mPlayerBackEventData`). A
/// BackBonus_C row still offered and tied to a return event gets a run if none is going; a run
/// pays its next day once per game day while days are left. Each running comeback is listed with
/// `day` the days claimed and `start_unix` its start; the client ends it at start + countdown days
/// and opens `UI_BackBonus` when a record carries prizes.
pub fn login(p: &mut Player, now: i64) -> Vec<bonus::BonusRec> {
    start_runs(p, now);
    let today = game_day(now);
    let mut out = Vec::new();
    for back in offered(now) {
        let Some(mut run) = p.backs.get(&back.id).copied() else { continue };
        let mut prize = Vec::new();
        if run.last < today && (run.days as usize) < back.days.len() {
            let z = back.days[run.days as usize];
            p.give(&z);
            prize.push(z);
            run.days += 1;
            run.last = today;
            p.backs.insert(back.id, run);
        }
        out.push(bonus::BonusRec {
            id: back.id,
            sn: run.start as u64,
            day: run.days,
            prize,
            start_unix: run.start,
            ..Default::default()
        });
    }
    out
}

/// The return missions for the mission save (`MissionResponse.recall`): while a comeback runs,
/// every recall deed (ids 20001 to 25000) with its value and the run's end. The client keeps those
/// whose Mission row names the running comeback and today's day of it (`UI_ReturnMission`).
pub fn recall(p: &Player) -> mission::EventRecs {
    let Some(end) = active(p, api::now()).map(|(b, r)| run_end(b, &r)).max() else {
        return Default::default();
    };
    let rec = crate::mission::deeds()
        .keys()
        .filter(|&&id| crate::mission::tab(id) == Tab::Recall)
        .map(|&id| mission::EventMissionRec { id, val: p.missions.get(&id).copied().unwrap_or(0), endunix: end, sn: 0 })
        .collect();
    let flag = crate::mission::pack(p.mission_claimed.iter().copied().filter(|&id| crate::mission::tab(id) == Tab::Recall));
    mission::EventRecs { rec, flag }
}

/// How the login bag lists an item: `Some(0)` for an ordinary item, `Some(run end)` for an item of
/// a running comeback (`Bag.Item.exp_unix`, which the client turns into the bag key), `None` for
/// an item of a comeback not running (left out).
pub fn bag_exp(p: &Player, item: u32) -> Option<i64> {
    let Some(&back) = ITEMS.get().and_then(|i| i.get(&item)) else { return Some(0) };
    active(p, api::now()).find(|(b, _)| b.id == back).map(|(b, r)| run_end(b, &r))
}

/// The hexagon map of a type 18 event: its Hexagon_C map from `parm1`.
fn event_map(event: u32) -> Option<(u32, &'static Map)> {
    let e = crate::event::events().get(&event).filter(|e| e.kind == 18)?;
    MAPS.get()?.get(&e.parm1).map(|m| (e.parm1, m))
}

/// The player's map for `event`, made on first use: the player stands on the start tile, which is
/// unlocked when it holds a stage (map 50's opening story; playing it clears the tile) and cleared
/// otherwise.
fn hexagon<'a>(p: &'a mut Player, event: u32) -> Option<(&'a mut Hexagon, &'static Map)> {
    let (map_id, map) = event_map(event)?;
    let h = p.hexagons.entry(event).or_insert_with(|| {
        let mut flags = vec![0; map.points.len()];
        let start = map.start_point();
        let held = map.points.iter().find(|x| x.id == start).is_some_and(|x| x.stage != 0);
        if let Some(f) = flags.get_mut(start as usize - 1) {
            *f = if held { 1 } else { 2 };
        }
        Hexagon { map: map_id, now: start, flags }
    });
    Some((h, map))
}

fn record(event: u32, h: &Hexagon) -> activity::HexagonMap {
    activity::HexagonMap { event_id: event, map_id: h.map, now_point: h.now, point_flag: h.flags.iter().map(|&f| u32::from(f)).collect() }
}

/// The maps for the login save (`EventSave.hexagon_map_recs`).
pub fn hexagon_recs(p: &Player) -> Vec<activity::HexagonMap> {
    p.hexagons.iter().map(|(&event, h)| record(event, h)).collect()
}

/// The stage clears of each hexagon map's stages, by event (`Stage.event_chapter_recs`): the client
/// checks a map stage's earlier stage there (`GStageMgr.IsPassStage` for a type 18 event looks in
/// `GData.mPlayerEventChapterDic`), not in the main chapters.
pub fn event_chapter_recs(p: &Player) -> Vec<crate::pb::save::EventChapterRec> {
    p.hexagons
        .iter()
        .filter_map(|(&event, h)| {
            let map = MAPS.get()?.get(&h.map)?;
            let mut chapters: BTreeMap<u32, Vec<crate::pb::save::stage::Rec>> = BTreeMap::new();
            for pt in map.points.iter().filter(|x| x.stage != 0) {
                if let Some(&flag) = p.stages.get(&pt.stage) {
                    chapters.entry(pt.stage - pt.stage % 100).or_default().push(crate::pb::save::stage::Rec {
                        id: pt.stage,
                        flag,
                        ..Default::default()
                    });
                }
            }
            let chapters = chapters
                .into_iter()
                .map(|(id, mut stage_recs)| {
                    stage_recs.sort_by_key(|r| r.id);
                    crate::pb::save::stage::ChapterRec { id, flag: 0, stage_recs }
                })
                .collect();
            Some(crate::pb::save::EventChapterRec { event_id: event, chapters })
        })
        .collect()
}

/// Unlocks a locked point: takes its cost and sets it unlocked if it holds a stage (the stage
/// clears it), otherwise cleared with its rewards given. Returns the new state, the rewards and
/// the cost items' new counts.
fn unlock(p: &mut Player, event: u32, point: u32) -> Result<(u8, Vec<model::Prize>, Vec<model::Item>), &'static str> {
    let (_, map) = hexagon(p, event).ok_or("no such hexagon map")?;
    unlock_map(p, event, map, point)
}

fn unlock_map(p: &mut Player, event: u32, map: &Map, point: u32) -> Result<(u8, Vec<model::Prize>, Vec<model::Item>), &'static str> {
    let pt = map.points.iter().find(|x| x.id == point).ok_or("no such point")?;
    let idx = point as usize - 1;
    match p.hexagons.get(&event).and_then(|h| h.flags.get(idx)) {
        Some(0) => {}
        Some(_) => return Err("point already unlocked"),
        None => return Err("no such point"),
    }
    if pt.costs.iter().any(|c| c.kind != 4 || p.items.get(&c.pra1).copied().unwrap_or(0) < c.pra2) {
        return Err("not enough items");
    }
    let flag = if pt.stage != 0 { 1 } else { 2 };
    if let Some(h) = p.hexagons.get_mut(&event) {
        h.flags[idx] = flag;
    }
    let mut last = Vec::new();
    for c in &pt.costs {
        let held = p.items.entry(c.pra1).or_default();
        *held -= c.pra2;
        last.push(model::Item { id: c.pra1, qty: *held, exp_unix: 0 });
    }
    let mut prizes = Vec::new();
    if flag == 2 {
        for z in &pt.rewards {
            p.give(z);
            prizes.push(*z);
        }
    }
    Ok((flag, prizes, last))
}

/// A won stage clears the unlocked hexagon point that holds it.
pub fn stage_won(p: &mut Player, stage: u32) {
    let events: Vec<u32> = p.hexagons.keys().copied().collect();
    for event in events {
        let Some((h, map)) = hexagon(p, event) else { continue };
        for pt in map.points.iter().filter(|x| x.stage == stage) {
            if let Some(f) = h.flags.get_mut(pt.id as usize - 1).filter(|f| **f == 1) {
                *f = 2;
            }
        }
    }
}

/// `GET gs/event/hexagon/save/{event}` -> `HexagonMap` (`CustomProtocol.GetHexagonEventData`).
pub async fn save(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, UrlPath(event): UrlPath<u32>) -> Reply {
    let id = player_id(&acc, &headers)?;
    let rec = players.with(id, |p| hexagon(p, event).map(|(h, _)| record(event, h)));
    let rec = rec.ok_or_else(|| fail(StatusCode::NOT_FOUND, "no such hexagon map"))?;
    Ok(ok(&rec))
}

/// `POST gs/event/hexagon/unlock_point`, `UnlockHexagonPointRequest{event_id, point_id}` ->
/// `UnlockHexagonPointResponse` (`UI_SummerLattice.GetUnlockPoint` sets the state, sets each
/// `last_item` count and shows the prizes when the state is 2).
pub async fn unlock_point(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::UnlockHexagonPointRequest = decode(&headers, &body)?;
    let (point_flag, prize, last_item) =
        players.with(id, |p| unlock(p, req.event_id, req.point_id)).map_err(|e| fail(StatusCode::BAD_REQUEST, e))?;
    println!("hexagon: player {id} unlocked point {} of event {} -> state {point_flag}", req.point_id, req.event_id);
    Ok(ok(&activity::UnlockHexagonPointResponse {
        event_id: req.event_id,
        point_id: req.point_id,
        point_flag: u32::from(point_flag),
        prize,
        last_item,
    }))
}

/// `POST gs/event/hexagon/update_point`, `UpdateNowHexagonPoint{event_id, point_id}`: the tile the
/// player now stands on. No reply body (the client reads none).
pub async fn update_point(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::UpdateNowHexagonPoint = decode(&headers, &body)?;
    players.with(id, |p| {
        if let Some((h, _)) = hexagon(p, req.event_id) {
            h.now = req.point_id;
        }
    });
    Ok(empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tables() -> Option<(Vec<u8>, Vec<u8>)> {
        Some((std::fs::read("../local/tables/BackBonus_C.bytes").ok()?, std::fs::read("../local/tables/Hexagon_C.bytes").ok()?))
    }

    #[test]
    fn reads_the_tables() {
        let Some((backs, maps)) = tables() else { return };
        let backs = read_backs(&backs).unwrap();
        let b = backs.iter().find(|b| b.id == 102).unwrap();
        assert_eq!((b.countdown, b.days.len()), (30, 7));
        let maps = read_maps(&maps).unwrap();
        assert_eq!(maps.keys().copied().collect::<Vec<_>>(), vec![1, 2, 3, 50]);
        let m = &maps[&50];
        assert_eq!((m.start, m.points.len()), ((1, -4), 50));
        assert_eq!(m.points[4].stage, 34954);
    }

    #[test]
    fn unlocking_takes_the_cost_and_clears_or_opens() {
        let map = Map {
            start: (0, 0),
            points: vec![
                Point { id: 1, x: 0, y: 0, stage: 0, rewards: vec![], costs: vec![] },
                Point {
                    id: 2,
                    x: 1,
                    y: 0,
                    stage: 0,
                    rewards: vec![model::Prize { kind: 4, rarity: 4, pra1: 50033, pra2: 1 }],
                    costs: vec![model::Prize { kind: 4, rarity: 4, pra1: 50032, pra2: 40 }],
                },
                Point { id: 3, x: 2, y: 0, stage: 34954, rewards: vec![], costs: vec![] },
            ],
        };
        let mut p = Player::default();
        let mut h = Hexagon { map: 9, now: 1, flags: vec![2, 0, 0] };
        p.items.insert(50032, 50);
        // the map is given directly: the event table is not loaded in tests
        let r = unlock_on(&mut p, &mut h, &map, 2).unwrap();
        assert_eq!(r.0, 2);
        assert_eq!(p.items[&50032], 10);
        assert_eq!(p.items.get(&50033), Some(&1));
        assert_eq!(r.2, vec![model::Item { id: 50032, qty: 10, exp_unix: 0 }]);
        assert!(unlock_on(&mut p, &mut h, &map, 2).is_err());
        let r = unlock_on(&mut p, &mut h, &map, 3).unwrap();
        assert_eq!((r.0, h.flags.clone()), (1, vec![2, 2, 1]));
    }

    /// `unlock` on a given map and save, for the tests.
    fn unlock_on(p: &mut Player, h: &mut Hexagon, map: &Map, point: u32) -> Result<(u8, Vec<model::Prize>, Vec<model::Item>), &'static str> {
        p.hexagons.insert(1, h.clone());
        let res = unlock_map(p, 1, map, point);
        *h = p.hexagons[&1].clone();
        res
    }
}
