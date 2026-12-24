//! The build event (`EEventKind` 7, `UI_FirstSummer`; specs/buildings.md). The event screen shows
//! the event's buildings; the player spends the event's resource items to raise a building's
//! level. Each level gives event points (added by the client itself from the table, and by the
//! server to the save) and a battle skill for the event's stages (client side only).
//!
//! Table: BuildingLvUp_C, shared with the fund event (whose locations are its rows of event 96).
//! 5.6.0 holds one build event, 47 (2024-02-01 to 2024-03-14): building 101 (the exchange
//! building, level 1 only) and 331 to 334 (levels 1 to 15, opened by stage clears).
//!
//! The client keeps a building's level in a list indexed by the building's `sort`
//! (`TPlayerBuildings.GetBuildLv`); an index past the list reads as level 1 and cannot be set
//! (`SetBuildLv` does nothing), so the server always sends one entry per sort, level 1 when
//! untouched. Local rule: the level-up items are kept full while the event runs (`shop::top_up`).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::http::{HeaderMap, StatusCode};

use crate::accounts::Accounts;
use crate::api::{self, decode, fail, ok};
use crate::pb::{activity, model};
use crate::player::{Player, Players, Reply, player_id};
use crate::tables::Rd;

/// A building's unlock or story condition (`TBuildConditon`): kind 1 = stage `parm1` cleared
/// (`UI_FirstSummer.CheckCondition`), 0 = none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cond {
    pub kind: u32,
    pub parm1: u32,
    pub parm2: u32,
}

/// One level of a building (`TBuildLvData`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Level {
    /// items and counts it takes to reach this level (none for level 1)
    pub cost: Vec<(u32, u32)>,
    /// event points it gives (the client adds them itself on the reply)
    pub points: u32,
    /// battle skill of the level (client side)
    pub skill: u32,
}

/// A building (`TBuildData`).
#[derive(Clone, Debug, Default)]
pub struct Building {
    /// index in the player's level list (`TBuildData.sort`)
    pub sort: u32,
    /// unlock condition (`buildCond`), checked by the client only
    pub cond: Cond,
    /// level -> its data, levels 1 to top
    pub levels: BTreeMap<u32, Level>,
}

impl Building {
    pub fn top(&self) -> u32 {
        self.levels.keys().next_back().copied().unwrap_or(1)
    }
}

/// An event's rows of BuildingLvUp_C (`TBuildEventData`).
#[derive(Clone, Debug, Default)]
pub struct BuildEvent {
    /// card contract of the screen's summon button (`gachaID`)
    pub gacha: u32,
    /// stage that opens the resources button (`resStageID`)
    pub res_stage: u32,
    pub buildings: BTreeMap<u32, Building>,
}

impl BuildEvent {
    /// Length of the level list: one entry per sort.
    fn slots(&self) -> usize {
        self.buildings.values().map(|b| b.sort as usize + 1).max().unwrap_or(0)
    }
}

static DATA: OnceLock<BTreeMap<u32, BuildEvent>> = OnceLock::new();

/// The table as loaded at start-up; unit tests read `../local/tables` (nothing if missing).
fn data() -> &'static BTreeMap<u32, BuildEvent> {
    DATA.get_or_init(|| if cfg!(test) { read(Path::new("../local/tables")).unwrap_or_default() } else { BTreeMap::new() })
}

pub fn load(dir: &Path) {
    let d = match read(dir) {
        Ok(d) => {
            let kinds = |id: &u32| crate::event::events().get(id).map_or(0, |r| r.kind);
            for (id, e) in d.iter().filter(|(id, _)| kinds(id) == 7) {
                let b: Vec<(u32, u32, u32)> = e.buildings.iter().map(|(&b, x)| (b, x.top(), x.cond.parm1)).collect();
                crate::detail!(
                    "build event {id}: card contract {}, resources open after stage {}, buildings (id, top level, opening stage) {b:?}",
                    e.gacha, e.res_stage
                );
            }
            crate::detail!("build events: {} events in BuildingLvUp_C", d.len());
            d
        }
        Err(e) => {
            crate::detail!("build events: not loaded ({e})");
            BTreeMap::new()
        }
    };
    let _ = DATA.set(d);
}

fn read(dir: &Path) -> Result<BTreeMap<u32, BuildEvent>, String> {
    let b = std::fs::read(dir.join("BuildingLvUp_C.bytes")).map_err(|e| format!("BuildingLvUp_C: {e}"))?;
    parse(&b)
}

fn cond(r: &mut Rd) -> Result<Cond, String> {
    Ok(Cond { kind: r.u8()?, parm1: r.u16()?, parm2: r.u16()? })
}

/// BuildingLvUp_C (`GData.LoadBuildData`), until the data ends: i32 (skipped), u16 event, u16
/// card contract, u16 background, u16 unused, u16 banner, u16 bgm, u16 resources stage; i32 n
/// buildings of u16 id, u16 text, u8 sort, condition (u8 kind, u16, u16), u16 story, two story
/// conditions; i32 n level rows of u16 building, u8 level, u16 picture, u16 points, u16 stage,
/// 5 x (u16 item, u32 count), u32 skill.
fn parse(b: &[u8]) -> Result<BTreeMap<u32, BuildEvent>, String> {
    let mut r = Rd { b, p: 0 };
    let mut out = BTreeMap::new();
    while r.p < b.len() {
        r.i32()?;
        let event = r.u16()?;
        let gacha = r.u16()?;
        r.take(2 * 4)?;
        let res_stage = r.u16()?;
        let mut ev = BuildEvent { gacha, res_stage, buildings: BTreeMap::new() };
        for _ in 0..r.i32()? {
            let id = r.u16()?;
            r.u16()?;
            let sort = r.u8()?;
            let c = cond(&mut r)?;
            r.u16()?;
            cond(&mut r)?;
            cond(&mut r)?;
            ev.buildings.insert(id, Building { sort, cond: c, levels: BTreeMap::new() });
        }
        for _ in 0..r.i32()? {
            let id = r.u16()?;
            let lv = r.u8()?;
            r.u16()?;
            let points = r.u16()?;
            r.u16()?;
            let mut cost = vec![];
            for _ in 0..5 {
                let (item, n) = (r.u16()?, r.u32()?);
                if item != 0 && n != 0 {
                    cost.push((item, n));
                }
            }
            let skill = r.u32()?;
            let building = ev.buildings.get_mut(&id).ok_or_else(|| format!("BuildingLvUp_C: event {event} has a level of unknown building {id}"))?;
            building.levels.insert(lv, Level { cost, points, skill });
        }
        out.insert(event, ev);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Saved state: `Player.buildings`, event id -> building id -> level (missing = 1)

fn level(p: &Player, event: u32, building: u32) -> u32 {
    p.buildings.get(&event).and_then(|m| m.get(&building)).copied().unwrap_or(1).max(1)
}

/// The event's record (`Buildings{event_id, building_lv}`): one level per sort.
fn record(p: &Player, event: u32, e: &BuildEvent) -> activity::Buildings {
    let mut lv = vec![1; e.slots()];
    for (&id, b) in &e.buildings {
        lv[b.sort as usize] = level(p, event, id);
    }
    activity::Buildings { event_id: event, building_lv: lv }
}

/// The running build events that have table data.
fn running() -> Vec<(u32, &'static BuildEvent)> {
    let now = api::now();
    let live = crate::event::running(now);
    let events = crate::event::events();
    data()
        .iter()
        .filter(|(id, _)| live.contains(id) && events.get(id).is_some_and(|r| r.kind == 7))
        .map(|(&id, e)| (id, e))
        .collect()
}

/// `EventSave.buildings_recs` of the login save (`GData.SetBuildingsRecs`): the running build
/// events' records.
pub fn login_recs(p: &Player) -> Vec<activity::Buildings> {
    running().into_iter().map(|(id, e)| record(p, id, e)).collect()
}

/// The running build events' story chapters for the login save's `Stage.event_chapter_recs`. The
/// client checks a stage of a type 7 event in its per-event chapter records (`GStageMgr.IsPassStage`,
/// specs/explore.md section 4), not in `Stage.main`, so without this a cleared 32101 still leaves
/// building 331 and the resources button locked.
pub fn chapter_recs(p: &Player) -> Vec<crate::pb::save::EventChapterRec> {
    let events = crate::event::events();
    running()
        .into_iter()
        .filter_map(|(id, _)| events.get(&id).filter(|r| r.parm1 > 0).map(|r| (id, r.parm1)))
        .map(|(event_id, chapter)| crate::pb::save::EventChapterRec { event_id, chapters: vec![crate::event::chapter_rec(p, chapter)] })
        .collect()
}

/// Level-up items of the running build events, kept full by `shop::top_up`.
pub fn cost_items() -> Vec<u32> {
    let mut ids: Vec<u32> = running()
        .into_iter()
        .flat_map(|(_, e)| e.buildings.values())
        .flat_map(|b| b.levels.values())
        .flat_map(|l| l.cost.iter().map(|&(item, _)| item))
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// Local rule, run at login after rerun resets: a build event's story stages (its Event_C chapter,
/// `parm1 + 1` to `parm1 + 99`) are played on its hexagon map, a kind 18 sub-event. The 5.6.0
/// tables have no such sub-event for event 47 and Hexagon_C holds no map for it, so those stages
/// cannot be reached, yet buildings and the resources screen open only after them (32101, 32103,
/// 32116, 32117). For a running build event without a map sub-event, its story stages count as
/// cleared (3 stars), without rewards. Returns how many stages were newly marked.
pub fn open_story(p: &mut Player) -> usize {
    let Some(t) = crate::tables::get() else { return 0 };
    let events = crate::event::events();
    let mut marked = 0;
    for (id, _) in running() {
        let Some(row) = events.get(&id) else { continue };
        if row.parm1 == 0 || events.iter().any(|(&sub, r)| sub != id && r.main == id && r.kind == 18) {
            continue;
        }
        marked += mark_story(&mut p.stages, t.stages.keys().copied(), row.parm1);
    }
    marked
}

fn mark_story(stages: &mut BTreeMap<u32, u32>, ids: impl Iterator<Item = u32>, chapter: u32) -> usize {
    let mut marked = 0;
    for id in ids.filter(|&id| id > chapter && id < chapter + 100) {
        let flag = stages.entry(id).or_default();
        if *flag & 15 != 15 {
            *flag |= 15;
            marked += 1;
        }
    }
    marked
}

/// For a rerun: forgets the event's building levels. Returns 1 if there were any.
pub fn forget(p: &mut Player, event: u32) -> usize {
    usize::from(p.buildings.remove(&event).is_some())
}

// ---------------------------------------------------------------------------------------------
// Calls

/// `GET gs/event/buildings/save/{event}` -> `Buildings` (`CustomProtocol.GetBuildEvent`, sent by
/// `GFunction.GotoEvent` before the screen opens). The client stores the record under
/// `event_id` and then reads it by the event it opens, so `event_id` must be the asked one.
pub async fn save(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, UrlPath(event): UrlPath<u32>) -> Reply {
    let id = player_id(&acc, &headers)?;
    let out = match data().get(&event) {
        Some(e) => players.with(id, |p| record(p, event, e)),
        None => {
            println!("event/buildings/save: event {event} has no BuildingLvUp_C rows; empty record");
            activity::Buildings { event_id: event, building_lv: vec![] }
        }
    };
    println!("event/buildings/save: event {event} levels {:?}", out.building_lv);
    Ok(ok(&out))
}

fn level_up_in(p: &mut Player, event: u32, e: &BuildEvent, building: u32, target: u32) -> Result<activity::BuildingsLvUpResponse, &'static str> {
    let b = e.buildings.get(&building).ok_or("no such building")?;
    let lv = level(p, event, building);
    if target != lv + 1 {
        return Err("not the next level");
    }
    let next = b.levels.get(&target).ok_or("at the top level")?;
    if next.cost.iter().any(|&(item, n)| p.items.get(&item).copied().unwrap_or(0) < n) {
        return Err("not enough items");
    }
    let mut items = vec![];
    for &(item, n) in &next.cost {
        let left = p.items.entry(item).or_default();
        *left -= n;
        items.push(model::Item { id: item, qty: *left, ..Default::default() });
    }
    if next.points > 0 {
        p.give(&model::Prize { kind: 9, rarity: 0, pra1: event, pra2: next.points });
    }
    p.buildings.entry(event).or_default().insert(building, target);
    Ok(activity::BuildingsLvUpResponse { building_id: building, building_lv: target, items })
}

/// `POST gs/event/buildings/lvup`, `BuildingsLvUpRequest{event_id, building_id, building_lv}` ->
/// `BuildingsLvUpResponse{building_id, building_lv, items}` (`UI_FirstSummer.AskBuildLvUp`, with
/// `building_lv` = the next level, after the client checked it holds the items). The client
/// (`GetBuildLvUp`) sets the level, sets each item's count to `qty` (totals left) and adds the
/// level's event points itself.
pub async fn level_up(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::BuildingsLvUpRequest = decode(&headers, &body)?;
    let res = match running().into_iter().find(|(ev, _)| *ev == req.event_id) {
        Some((ev, e)) => players.with(id, |p| level_up_in(p, ev, e, req.building_id, req.building_lv)),
        None => Err("not a running build event"),
    };
    match res {
        Ok(r) => {
            println!(
                "event/buildings/lvup: event {} building {} -> level {}, items left {:?}",
                req.event_id,
                r.building_id,
                r.building_lv,
                r.items.iter().map(|i| (i.id, i.qty)).collect::<Vec<_>>()
            );
            Ok(ok(&r))
        }
        Err(why) => {
            println!("event/buildings/lvup: event {} building {} level {} refused: {why}", req.event_id, req.building_id, req.building_lv);
            Err(fail(StatusCode::BAD_REQUEST, why))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev47() -> Option<&'static BuildEvent> {
        data().get(&47)
    }

    #[test]
    fn tables_of_event_47() {
        let Some(e) = ev47() else { return };
        assert_eq!(data().keys().copied().collect::<Vec<_>>(), vec![47, 96]);
        assert_eq!((e.gacha, e.res_stage), (64, 32101));
        assert_eq!(e.buildings.keys().copied().collect::<Vec<_>>(), vec![101, 331, 332, 333, 334]);
        let sorts: Vec<u32> = e.buildings.values().map(|b| b.sort).collect();
        assert_eq!(sorts, vec![0, 1, 2, 3, 4]);
        assert_eq!(e.slots(), 5);
        assert_eq!(e.buildings[&101].top(), 1);
        assert_eq!(e.buildings[&101].cond, Cond::default());
        let b = &e.buildings[&331];
        assert_eq!(b.cond, Cond { kind: 1, parm1: 32101, parm2: 0 });
        assert_eq!(e.buildings[&333].cond.parm1, 32117);
        assert_eq!(b.top(), 15);
        assert_eq!(b.levels[&1], Level { cost: vec![], points: 0, skill: 50026 });
        assert_eq!(b.levels[&2], Level { cost: vec![(50020, 100)], points: 50, skill: 50027 });
        assert_eq!(b.levels[&8].cost, vec![(50020, 140), (50021, 100)]);
        assert_eq!(e.buildings[&334].levels[&15].cost, vec![(50021, 120), (50022, 120), (50023, 150)]);
        // the fund event's locations share the table (sorts 1 to 6, levels 1 to 10)
        let f = &data()[&96];
        assert_eq!(f.buildings.keys().copied().collect::<Vec<_>>(), vec![311, 312, 313, 314, 315, 316]);
        assert_eq!(f.buildings[&311].top(), 10);
    }

    #[test]
    fn the_story_chapter_is_marked_cleared_once() {
        let mut stages = BTreeMap::new();
        stages.insert(32101, 1);
        let ids = [32100, 32101, 32102, 32117, 32200, 33101];
        assert_eq!(mark_story(&mut stages, ids.into_iter(), 32100), 3);
        assert_eq!(stages.get(&32101), Some(&15));
        assert_eq!(stages.get(&32117), Some(&15));
        assert!(!stages.contains_key(&32100) && !stages.contains_key(&32200) && !stages.contains_key(&33101));
        assert_eq!(mark_story(&mut stages, ids.into_iter(), 32100), 0);
    }

    #[test]
    fn a_truncated_table_is_refused() {
        let Some(_) = ev47() else { return };
        let b = std::fs::read("../local/tables/BuildingLvUp_C.bytes").unwrap();
        assert!(parse(&b).is_ok());
        assert!(parse(&b[..b.len() - 1]).is_err());
    }

    #[test]
    fn a_fresh_record_has_level_1_per_sort() {
        let Some(e) = ev47() else { return };
        let mut p = Player::default();
        assert_eq!(record(&p, 47, e), activity::Buildings { event_id: 47, building_lv: vec![1; 5] });
        p.buildings.entry(47).or_default().insert(333, 7);
        assert_eq!(record(&p, 47, e).building_lv, vec![1, 1, 1, 7, 1]);
        assert_eq!((level(&p, 47, 333), level(&p, 47, 334)), (7, 1));
    }

    #[test]
    fn levels_cost_items_and_give_points() {
        let Some(e) = ev47() else { return };
        let mut p = Player::default();
        p.items.insert(50020, 150);
        assert!(level_up_in(&mut p, 47, e, 331, 3).is_err(), "one level at a time");
        assert!(level_up_in(&mut p, 47, e, 999, 2).is_err(), "no such building");
        assert!(level_up_in(&mut p, 47, e, 101, 2).is_err(), "the exchange building has one level");
        let r = level_up_in(&mut p, 47, e, 331, 2).unwrap();
        assert_eq!((r.building_id, r.building_lv), (331, 2));
        assert_eq!(r.items.iter().map(|i| (i.id, i.qty)).collect::<Vec<_>>(), vec![(50020, 50)]);
        assert_eq!(p.event_points[&47], 50);
        assert!(level_up_in(&mut p, 47, e, 331, 3).is_err(), "100 needed, 50 left");
        assert_eq!(p.items[&50020], 50, "nothing taken on a refusal");
        assert_eq!(record(&p, 47, e).building_lv, vec![1, 2, 1, 1, 1]);
        // two items at level 8, up to the top
        p.items.insert(50020, 100_000);
        p.items.insert(50021, 100_000);
        for lv in 3..=15 {
            level_up_in(&mut p, 47, e, 331, lv).unwrap();
        }
        assert!(level_up_in(&mut p, 47, e, 331, 16).is_err(), "at the top");
        assert_eq!(p.event_points[&47], 14 * 50);
        let spent_a: u32 = (3..=15).map(|lv| e.buildings[&331].levels[&lv].cost.iter().find(|c| c.0 == 50020).map_or(0, |c| c.1)).sum();
        assert_eq!(p.items[&50020], 100_000 - spent_a);
        assert_eq!(p.items[&50021], 100_000 - (3 * 100 + 5 * 120));
        assert_eq!(record(&p, 47, e).building_lv, vec![1, 15, 1, 1, 1]);
    }

    #[test]
    fn a_rerun_forgets_the_levels() {
        let Some(e) = ev47() else { return };
        let mut p = Player::default();
        p.items.insert(50022, 100);
        level_up_in(&mut p, 47, e, 333, 2).unwrap();
        assert_eq!(forget(&mut p, 47), 1);
        assert_eq!(forget(&mut p, 47), 0);
        assert_eq!(record(&p, 47, e).building_lv, vec![1; 5]);
    }
}
