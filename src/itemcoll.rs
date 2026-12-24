//! Item collection (`UI_EventItemCollect`, `EEventType.ItemCollect` 19; specs/itemcoll.md): the
//! "Resources" screen of a build event (Event_C kind 7, `UI_FirstSummer`, and its hexagon map
//! `UI_SummerLattice`). The player queues up to 8 items to gather; they are gathered one after the
//! other, each taking its row's time, by an event team (team slot 15). Finished items are taken
//! with `event/itemcoll/prize`; an unfinished one can be finished at once for gems (its row's gems
//! per whole hour left), or dropped from the queue with `event/itemcoll/remove`.
//!
//! Table: EventItemCollect_C, one group per build event (15 and 47 in 5.6.0). The screen asks for
//! the build event's sub-event of type 19 (`GData.GetSubEventId(event, ItemCollect)`), and 5.6.0's
//! Event_C has none, so the stock client opens it with event 0 and an empty list. A rerun adds the
//! sub-event as row `SUB_BASE + build event` (specs/itemcoll.md section 6); this server finds the
//! group for either id.
//!
//! Local rules (no table says): gems are kept full anyway (`shop::top_up`); a team ally whose
//! CharacterBonus skill is a gather bonus (Skill_C effect 184: percent x 100, then item ids) adds
//! that share of the item, rounded down. Page 2 items need the build event's buildings at their
//! levels (`building_level`, a stub until the buildings module is merged).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};

use crate::accounts::Accounts;
use crate::api::{decode, fail, ok};
use crate::pb::{activity, model};
use crate::player::{Player, Players, Reply, player_id};
use crate::tables::Rd;

/// The id a rerun gives the build event's item collection sub-event (Event_C kind 19): this plus
/// the build event's id (19047 for event 47).
pub const SUB_BASE: u32 = 19000;
/// Queue length (`UI_EventItemCollect.SEARCH_LIST_COUNT`).
pub const SLOTS: usize = 8;
/// Event team slot + 1 the client sends (`NewItemCollRequest.team_idx`, `GFunction.GetTeam(14)`).
pub const TEAM: u32 = 15;
/// Skill_C effect id of a gather bonus.
const GATHER_SKILL: u32 = 184;

/// One collectible (`TBuildCollectData`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub id: u32,
    pub item: u32,
    /// 1 materials, 2 the page that needs building levels
    pub page: u32,
    pub minutes: u32,
    /// how many of `item` one gathering brings
    pub get: u32,
    /// times it can be gathered in all (0: no limit)
    pub max: u32,
    /// gems per whole hour left to finish it at once (0: cannot be finished early)
    pub gems: u32,
    /// stage that must be cleared first (0: none)
    pub stage: u32,
    /// (building, level) the build event's buildings must reach first
    pub builds: Vec<(u32, u32)>,
}

pub struct Data {
    /// build event -> collect id -> item
    pub groups: BTreeMap<u32, BTreeMap<u32, Item>>,
    /// build event -> its CharacterBonus rows: ally -> skill
    pub allies: BTreeMap<u32, BTreeMap<u32, u32>>,
    /// gather bonus skills: skill -> (percent x 100, items)
    pub skills: BTreeMap<u32, (u32, Vec<u32>)>,
}

static DATA: OnceLock<Data> = OnceLock::new();

fn empty() -> Data {
    Data { groups: BTreeMap::new(), allies: BTreeMap::new(), skills: BTreeMap::new() }
}

fn data() -> &'static Data {
    DATA.get_or_init(|| {
        // tests run in any order: whichever touches the data first loads the real tables
        #[cfg(test)]
        if let Ok(d) = read(Path::new("../local/tables")) {
            return d;
        }
        empty()
    })
}

pub fn load(dir: &Path) {
    let d = match read(dir) {
        Ok(d) => {
            let groups: Vec<(u32, usize)> = d.groups.iter().map(|(&e, g)| (e, g.len())).collect();
            crate::detail!("item collection: groups (build event, items) {groups:?}, {} gather bonus skills", d.skills.len());
            d
        }
        Err(e) => {
            crate::detail!("item collection: not loaded ({e})");
            empty()
        }
    };
    let _ = DATA.set(d);
}

fn read(dir: &Path) -> Result<Data, String> {
    let file = |name: &str| std::fs::read(dir.join(format!("{name}.bytes"))).map_err(|e| format!("{name}: {e}"));
    let groups = parse_groups(&file("EventItemCollect_C")?)?;
    let event_allies = parse_event_allies(&file("Event_C")?)?;
    let bonus = crate::event::read_ally_bonus(dir);
    let mut allies = BTreeMap::new();
    for &event in groups.keys() {
        let rows = event_allies.get(&event).and_then(|g| bonus.get(g)).cloned().unwrap_or_default();
        allies.insert(event, rows.into_iter().map(|(ally, _, skill)| (ally, skill)).collect());
    }
    let skills = parse_skills(&file("Skill_C")?)?;
    Ok(Data { groups, allies, skills })
}

/// EventItemCollect_C (`GData.LoadBuildCollectData`), until the data ends: i32 (unused), u16
/// build event, i32 n rows of u16 collect id, u16 item, u16 page, u16 minutes, u8 amount, u8 limit,
/// u16 gems per hour, u16 stage, then 6 x (u16 building, u8 level) (building 0 = none).
fn parse_groups(b: &[u8]) -> Result<BTreeMap<u32, BTreeMap<u32, Item>>, String> {
    let mut r = Rd { b, p: 0 };
    let mut out = BTreeMap::new();
    while r.p < b.len() {
        r.i32()?;
        let event = r.u16()?;
        let mut g = BTreeMap::new();
        for _ in 0..r.i32()? {
            let (id, item, page, minutes) = (r.u16()?, r.u16()?, r.u16()?, r.u16()?);
            let (get, max, gems, stage) = (r.u8()?, r.u8()?, r.u16()?, r.u16()?);
            let mut builds = vec![];
            for _ in 0..6 {
                let (build, lv) = (r.u16()?, r.u8()?);
                if build != 0 {
                    builds.push((build, lv));
                }
            }
            g.insert(id, Item { id, item, page, minutes, get, max, gems, stage, builds });
        }
        // the client keeps the first group of an event (`ContainsKey` before `Add`)
        out.entry(event).or_insert(g);
    }
    Ok(out)
}

/// Event_C (layout in event.rs): event id -> CharacterBonus group.
fn parse_event_allies(b: &[u8]) -> Result<BTreeMap<u32, u32>, String> {
    let mut r = Rd { b, p: 0 };
    let mut out = BTreeMap::new();
    for _ in 0..r.i32()? {
        let id = r.u16()?;
        r.take(2 + 1 + 2 + 2 + 1 + 4 + 1 + 4)?;
        let allies = r.u16()?;
        r.take(1 + 2 + 30)?;
        out.insert(id, allies);
    }
    Ok(out)
}

/// Skill_C (`GData.LoadSkilldata`): i32 count, rows of u32 id, u8 cooldown, u8 target, u16 effect,
/// u8 limit property, u8 limit kind, 6 x u32 parameters, u8 effect position, u16, u16, string (u16
/// length), u16 sound. Keeps the gather bonuses (effect 184: parameter 0 the percent x 100, the
/// rest item ids).
fn parse_skills(b: &[u8]) -> Result<BTreeMap<u32, (u32, Vec<u32>)>, String> {
    let mut r = Rd { b, p: 0 };
    let mut out = BTreeMap::new();
    for _ in 0..r.i32()? {
        let id = r.u32()?;
        r.take(2)?;
        let effect = r.u16()?;
        r.take(2)?;
        let mut parms = vec![];
        for _ in 0..6 {
            parms.push(r.u32()?);
        }
        r.take(1 + 2 + 2)?;
        r.string()?;
        r.u16()?;
        if effect == GATHER_SKILL {
            out.insert(id, (parms[0], parms[1..].iter().copied().filter(|&i| i != 0).collect()));
        }
    }
    if r.p != b.len() {
        return Err(format!("Skill_C: {} bytes left over", b.len() - r.p));
    }
    Ok(out)
}

/// The build event whose group serves `event`: the event itself, or the build event of its
/// sub-event (`SUB_BASE + id`, or an Event_C row of kind 19 naming it).
pub fn group_of(d: &Data, event: u32) -> Option<u32> {
    if d.groups.contains_key(&event) {
        return Some(event);
    }
    if event > SUB_BASE && d.groups.contains_key(&(event - SUB_BASE)) {
        return Some(event - SUB_BASE);
    }
    crate::event::events().get(&event).filter(|r| r.kind == 19 && d.groups.contains_key(&r.main)).map(|r| r.main)
}

// ---------------------------------------------------------------------------------------------
// Saved state

/// A player's queue for one event (`ItemColl`, the client's `TSearchRecData`).
#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rec {
    /// collect ids, in gathering order
    pub queue: Vec<u32>,
    /// how many at the front are done
    pub finished: u32,
    /// when the item at `finished` started (0: nothing is being gathered)
    pub start: i64,
    /// collect id -> times taken (`limit_items`)
    pub got: BTreeMap<u32, u32>,
    /// team slot + 1 named by the last `new`
    pub team: u32,
}

/// Moves finished items along: each starts when the one before ends.
fn advance(rec: &mut Rec, items: &BTreeMap<u32, Item>, now: i64) {
    while (rec.finished as usize) < rec.queue.len() && rec.start > 0 {
        let secs = items.get(&rec.queue[rec.finished as usize]).map_or(0, |i| i64::from(i.minutes) * 60);
        if rec.start + secs > now {
            return;
        }
        rec.start += secs;
        rec.finished += 1;
    }
    if rec.finished as usize >= rec.queue.len() {
        rec.finished = rec.queue.len() as u32;
        rec.start = 0;
    }
}

fn to_pb(event: u32, rec: &Rec) -> activity::ItemColl {
    activity::ItemColl {
        event_id: event,
        queue: rec.queue.clone(),
        finished_cnt: rec.finished,
        now_item_start_unix: rec.start,
        limit_items: rec.got.iter().map(|(&id, &cnt)| activity::item_coll::LimitItemRec { id, cnt }).collect(),
    }
}

/// The record of `event` brought up to `now` (an empty one for an event without a group).
fn current(p: &mut Player, d: &Data, event: u32, now: i64) -> activity::ItemColl {
    let Some(items) = group_of(d, event).and_then(|g| d.groups.get(&g)) else {
        return activity::ItemColl { event_id: event, ..Default::default() };
    };
    let rec = p.item_coll.entry(event).or_default();
    advance(rec, items, now);
    to_pb(event, rec)
}

/// `EventSave.item_coll_recs` of the login save (`GData.SetSearchData`): every queue kept.
pub fn recs(p: &Player) -> Vec<activity::ItemColl> {
    let d = data();
    let now = crate::api::now();
    p.item_coll
        .iter()
        .filter_map(|(&event, rec)| {
            let items = d.groups.get(&group_of(d, event)?)?;
            let mut rec = rec.clone();
            advance(&mut rec, items, now);
            Some(to_pb(event, &rec))
        })
        .collect()
}

/// For a rerun of build event `event`: forgets its queues (its own and its sub-event's). Returns
/// how many went.
pub fn forget(p: &mut Player, event: u32) -> usize {
    let d = data();
    let gone: Vec<u32> = p.item_coll.keys().copied().filter(|&k| k == event || group_of(d, k) == Some(event)).collect();
    for k in &gone {
        p.item_coll.remove(k);
    }
    gone.len()
}

/// The level of `building` of build event `event` (1 if never raised; src/buildings.rs).
fn building_level(p: &Player, event: u32, building: u32) -> u32 {
    p.buildings.get(&event).and_then(|b| b.get(&building)).copied().unwrap_or(1)
}

fn cleared(p: &Player, stage: u32) -> bool {
    stage == 0 || p.stages.get(&stage).is_some_and(|f| f & 1 != 0)
}

/// Percent x 100 the team adds to `item` (gather bonus skills of the event's allies).
fn bonus(p: &Player, d: &Data, group: u32, team: u32, item: u32) -> u32 {
    let (Some(allies), Some(chars)) = (d.allies.get(&group), p.teams.get(&team)) else { return 0 };
    chars
        .iter()
        .filter_map(|c| allies.get(c))
        .filter_map(|s| d.skills.get(s))
        .filter(|(_, items)| items.contains(&item))
        .map(|(pct, _)| pct)
        .sum()
}

/// Takes gems, free ones first (`UI_CrsBack.ClickedOk`).
fn spend_gems(p: &mut Player, n: i64) -> bool {
    if p.gamept_free + p.gamept_paid < n {
        return false;
    }
    let free = n.min(p.gamept_free);
    p.gamept_free -= free;
    p.gamept_paid -= n - free;
    true
}

// ---------------------------------------------------------------------------------------------
// Calls

fn new_in(p: &mut Player, d: &Data, event: u32, ids: &[u32], team: u32, now: i64) -> Result<activity::NewItemCollResponse, &'static str> {
    let group = group_of(d, event).ok_or("no item collection for this event")?;
    let items = &d.groups[&group];
    if ids.is_empty() {
        return Err("nothing to queue");
    }
    for id in ids {
        let it = items.get(id).ok_or("no such item")?;
        if !cleared(p, it.stage) {
            return Err("the item's stage is not cleared");
        }
        if it.builds.iter().any(|&(b, lv)| building_level(p, group, b) < lv) {
            return Err("the item's buildings are not high enough");
        }
    }
    let rec = p.item_coll.entry(event).or_default();
    advance(rec, items, now);
    if rec.queue.len() + ids.len() > SLOTS {
        return Err("the queue is full");
    }
    for id in ids {
        let it = &items[id];
        let queued = rec.queue.iter().chain(ids).filter(|q| *q == id).count() as u32;
        if it.max > 0 && rec.got.get(id).copied().unwrap_or(0) + queued > it.max {
            return Err("the item's limit is reached");
        }
    }
    // nothing being gathered: the first new item starts now
    if rec.finished as usize >= rec.queue.len() {
        rec.start = now;
    }
    rec.queue.extend_from_slice(ids);
    rec.team = team;
    Ok(activity::NewItemCollResponse { item_coll: Some(to_pb(event, rec)) })
}

/// `POST gs/event/itemcoll/new`, `NewItemCollRequest{event_id, coll_id, team_idx}` ->
/// `NewItemCollResponse{item_coll}` (`UI_EventItemCollect.ClickedNew`: the items picked in the
/// list, in order; `team_idx` is always 15). The client replaces its queue with the reply.
pub async fn new(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::NewItemCollRequest = decode(&headers, &body)?;
    let res = players.with(id, |p| new_in(p, data(), req.event_id, &req.coll_id, req.team_idx, crate::api::now()));
    match res {
        Ok(r) => {
            let q = r.item_coll.as_ref().map(|c| (c.queue.clone(), c.finished_cnt, c.now_item_start_unix));
            println!("event/itemcoll/new: event {} queues {:?} (team {}) -> queue, finished, start {q:?}", req.event_id, req.coll_id, req.team_idx);
            Ok(ok(&r))
        }
        Err(why) => Err(refuse("new", req.event_id, why)),
    }
}

fn remove_in(p: &mut Player, d: &Data, event: u32, idx: u32, now: i64) -> Result<activity::RemoveItemCollResponse, &'static str> {
    let items = group_of(d, event).and_then(|g| d.groups.get(&g)).ok_or("no item collection for this event")?;
    let rec = p.item_coll.entry(event).or_default();
    advance(rec, items, now);
    let i = idx as usize;
    if i >= rec.queue.len() {
        return Err("no such queue entry");
    }
    rec.queue.remove(i);
    if i < rec.finished as usize {
        rec.finished -= 1;
    } else if i == rec.finished as usize {
        // the one being gathered: the next starts now
        rec.start = if i < rec.queue.len() { now } else { 0 };
    }
    advance(rec, items, now);
    Ok(activity::RemoveItemCollResponse { item_coll: Some(to_pb(event, rec)) })
}

/// `POST gs/event/itemcoll/remove`, `RemoveItemCollRequest{event_id, queue_idx}` ->
/// `RemoveItemCollResponse{item_coll}` (`UI_EventItemCollect.ClickedDelet`, after a yes/no box:
/// 0x9fd3 for the item being gathered, 0x9fd4 for a waiting one). Nothing is paid back (queuing
/// costs nothing).
pub async fn remove(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::RemoveItemCollRequest = decode(&headers, &body)?;
    let res = players.with(id, |p| remove_in(p, data(), req.event_id, req.queue_idx, crate::api::now()));
    match res {
        Ok(r) => {
            let q = r.item_coll.as_ref().map(|c| (c.queue.clone(), c.finished_cnt));
            println!("event/itemcoll/remove: event {} entry {} -> queue, finished {q:?}", req.event_id, req.queue_idx);
            Ok(ok(&r))
        }
        Err(why) => Err(refuse("remove", req.event_id, why)),
    }
}

fn prize_in(p: &mut Player, d: &Data, event: u32, num: u32, now: i64) -> Result<activity::ReceiveItemCollResponse, &'static str> {
    let group = group_of(d, event).ok_or("no item collection for this event")?;
    let items = &d.groups[&group];
    let mut rec = p.item_coll.get(&event).cloned().unwrap_or_default();
    advance(&mut rec, items, now);
    let n = (num as usize).min(rec.queue.len());
    if n == 0 {
        return Err("nothing to take");
    }
    // the unfinished ones among the first n are finished now for gems
    let done = rec.finished as usize;
    let mut cost = 0i64;
    for (i, id) in rec.queue.iter().enumerate().take(n).skip(done) {
        let it = &items[id];
        if it.gems == 0 {
            return Err("this item cannot be finished early");
        }
        let total = i64::from(it.minutes) * 60;
        let left = if i == done { (rec.start + total - now).clamp(0, total) } else { total };
        cost += left / 3600 * i64::from(it.gems);
    }
    if !spend_gems(p, cost) {
        return Err("not enough gems");
    }
    let taken: Vec<u32> = rec.queue.drain(..n).collect();
    if n > done {
        rec.finished = 0;
        rec.start = if rec.queue.is_empty() { 0 } else { now };
    } else {
        rec.finished -= n as u32;
    }
    advance(&mut rec, items, now);
    let team = if rec.team == 0 { TEAM } else { rec.team };
    let mut coll_prizes = vec![];
    for id in taken {
        let it = &items[&id];
        let bonus_num = it.get * bonus(p, d, group, team, it.item) / 10_000;
        let prize = model::Prize { kind: 4, rarity: 0, pra1: it.item, pra2: it.get + bonus_num };
        p.give(&prize);
        *rec.got.entry(id).or_default() += 1;
        coll_prizes.push(activity::receive_item_coll_response::CollPrize { coll_id: id, prize: Some(prize), bonus_num });
    }
    let item_coll = Some(to_pb(event, &rec));
    p.item_coll.insert(event, rec);
    Ok(activity::ReceiveItemCollResponse { item_coll, coll_prizes, last_res1: p.gamept_free, last_res2: p.gamept_paid })
}

/// `POST gs/event/itemcoll/prize`, `ReceiveItemCollRequest{event_id, num, force_num}` ->
/// `ReceiveItemCollResponse{item_coll, coll_prizes, last_res1, last_res2}`. `num` items are taken
/// from the front of the queue; `force_num` of them are unfinished and paid for in gems (Take all:
/// num = finished, force 0; Finish now: num = finished + 1, force 1; Finish all: num = queue,
/// force = queue - finished). This server counts the unfinished ones itself. The client adds each
/// `coll_prizes[].prize` itself (`GFunction.AddReward`), shows them, and sets the gems to
/// `last_res1` (free) and `last_res2` (paid).
pub async fn prize(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::ReceiveItemCollRequest = decode(&headers, &body)?;
    let res = players.with(id, |p| prize_in(p, data(), req.event_id, req.num, crate::api::now()));
    match res {
        Ok(r) => {
            let got: Vec<(u32, u32, u32)> =
                r.coll_prizes.iter().map(|c| (c.coll_id, c.prize.as_ref().map_or(0, |z| z.pra1), c.prize.as_ref().map_or(0, |z| z.pra2))).collect();
            println!("event/itemcoll/prize: event {} takes {} (forced {}) -> (collect id, item, count) {got:?}", req.event_id, req.num, req.force_num);
            Ok(ok(&r))
        }
        Err(why) => Err(refuse("prize", req.event_id, why)),
    }
}

/// `GET gs/event/itemcoll/save/{event}` -> `ItemColl` (`CustomProtocol.AskCollect`, sent by
/// `UI_EventItemCollect.OpenCollectUI` with the sub-event id; the client stores the reply with
/// `GData.SetSearchData` and then opens the screen). An event without a group gets an empty record.
pub async fn save(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, UrlPath(event): UrlPath<u32>) -> Reply {
    let id = player_id(&acc, &headers)?;
    let d = data();
    let rec = players.with(id, |p| current(p, d, event, crate::api::now()));
    match group_of(d, event) {
        Some(g) => println!("event/itemcoll/save: event {event} (group {g}) -> queue {:?}, finished {}", rec.queue, rec.finished_cnt),
        None => println!("event/itemcoll/save: event {event} has no item collection; empty record"),
    }
    Ok(ok(&rec))
}

fn refuse(call: &str, event: u32, why: &str) -> axum::response::Response {
    println!("event/itemcoll/{call}: event {event} refused: {why}");
    fail(StatusCode::BAD_REQUEST, why)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tables() -> Option<Data> {
        let dir = Path::new("../local/tables");
        if !dir.join("EventItemCollect_C.bytes").exists() {
            return None;
        }
        Some(read(dir).unwrap())
    }

    #[test]
    fn groups_of_events_15_and_47() {
        let Some(d) = tables() else { return };
        assert_eq!(d.groups.keys().copied().collect::<Vec<_>>(), vec![15, 47]);
        let g = &d.groups[&47];
        let rows: Vec<(u32, u32, u32, u32, u32, u32, u32, u32)> =
            g.values().map(|i| (i.id, i.item, i.page, i.minutes, i.get, i.max, i.gems, i.stage)).collect();
        assert_eq!(
            rows,
            vec![
                (1, 50020, 1, 90, 75, 0, 50, 0),
                (2, 50021, 1, 90, 75, 0, 50, 32103),
                (3, 50022, 1, 90, 75, 0, 50, 32116),
                (4, 50023, 1, 90, 75, 0, 50, 32117),
                (5, 40036, 2, 90, 3, 0, 0, 0),
                (6, 40037, 2, 90, 3, 0, 0, 0),
                (7, 40038, 2, 90, 3, 0, 0, 0),
                (8, 40039, 2, 90, 3, 0, 0, 0),
            ]
        );
        assert_eq!(g[&5].builds, vec![(331, 15), (332, 15)]);
        assert_eq!(g[&8].builds, vec![(331, 15), (332, 15), (333, 15), (334, 15)]);
        assert_eq!(d.groups[&15][&1].item, 50001);
        // event 15's allies carry gather bonuses; event 47's do not
        assert_eq!(d.allies[&15].get(&13204), Some(&51001));
        assert_eq!(d.skills.get(&51001), Some(&(2000, vec![50001, 50002, 50003, 50004])));
        assert!(d.allies[&47].values().all(|s| !d.skills.contains_key(s)));
        assert_eq!((group_of(&d, 47), group_of(&d, 19047), group_of(&d, 0), group_of(&d, 19048)), (Some(47), Some(47), None, None));
        assert!(data().groups.contains_key(&47));
    }

    #[test]
    fn queue_gathers_in_order_and_takes_prizes() {
        let Some(d) = tables() else { return };
        let ev = SUB_BASE + 47;
        let t0 = 1_800_000_000;
        let mut p = Player::default();
        p.stages.insert(32103, 1);
        p.stages.insert(32116, 1);
        assert!(new_in(&mut p, &d, 0, &[1], TEAM, t0).is_err(), "event 0 has no group");
        assert!(new_in(&mut p, &d, ev, &[4], TEAM, t0).is_err(), "stage 32117 not cleared");
        assert!(new_in(&mut p, &d, ev, &[5], TEAM, t0).is_err(), "buildings 331 and 332 below level 15");
        assert!(new_in(&mut p, &d, ev, &[9], TEAM, t0).is_err(), "no item 9");
        let r = new_in(&mut p, &d, ev, &[1, 1, 2], TEAM, t0).unwrap().item_coll.unwrap();
        assert_eq!((r.event_id, r.queue.clone(), r.finished_cnt, r.now_item_start_unix), (ev, vec![1, 1, 2], 0, t0));
        assert!(new_in(&mut p, &d, ev, &[1; 6], TEAM, t0).is_err(), "only 8 slots");
        // 90 minutes each: after 100 minutes one is done and the second started at t0 + 90 min
        let c = current(&mut p, &d, ev, t0 + 100 * 60);
        assert_eq!((c.finished_cnt, c.now_item_start_unix), (1, t0 + 90 * 60));
        assert_eq!(recs(&p).len(), 1);
        // take the finished one: 75 of item 50020, nothing forced, the second keeps its start
        let gems = (p.gamept_free, p.gamept_paid);
        let r = prize_in(&mut p, &d, ev, 1, t0 + 100 * 60).unwrap();
        let got: Vec<(u32, u32, u32, u32)> =
            r.coll_prizes.iter().map(|c| (c.coll_id, c.prize.as_ref().unwrap().pra1, c.prize.as_ref().unwrap().pra2, c.bonus_num)).collect();
        assert_eq!(got, vec![(1, 50020, 75, 0)]);
        assert_eq!(p.items.get(&50020), Some(&75));
        assert_eq!((r.last_res1, r.last_res2), gems);
        let c = r.item_coll.unwrap();
        assert_eq!((c.queue, c.finished_cnt, c.now_item_start_unix), (vec![1, 2], 0, t0 + 90 * 60));
        assert_eq!(c.limit_items, vec![activity::item_coll::LimitItemRec { id: 1, cnt: 1 }]);
        // nothing finished: finishing both now costs 100 gems, and there are none
        assert!(prize_in(&mut p, &d, ev, 2, t0 + 100 * 60).is_err());
        assert_eq!(p.items.get(&50020), Some(&75), "a refused call changes nothing");
        // finish the running one now: 80 of 90 minutes left, 1 whole hour, 50 gems
        p.gamept_free = 30;
        p.gamept_paid = 100;
        let r = prize_in(&mut p, &d, ev, 1, t0 + 100 * 60).unwrap();
        assert_eq!((r.last_res1, r.last_res2), (0, 80));
        let c = r.item_coll.unwrap();
        assert_eq!((c.queue, c.finished_cnt, c.now_item_start_unix), (vec![2], 0, t0 + 100 * 60));
        assert_eq!(p.items.get(&50020), Some(&150));
        // all done after another 90 minutes: idle (start 0)
        let c = current(&mut p, &d, ev, t0 + 190 * 60);
        assert_eq!((c.finished_cnt, c.now_item_start_unix), (1, 0));
        // a new item while the queue is all done starts now
        let r = new_in(&mut p, &d, ev, &[1], TEAM, t0 + 200 * 60).unwrap().item_coll.unwrap();
        assert_eq!((r.queue, r.finished_cnt, r.now_item_start_unix), (vec![2, 1], 1, t0 + 200 * 60));
        let r = prize_in(&mut p, &d, ev, 1, t0 + 200 * 60).unwrap();
        assert_eq!(r.coll_prizes[0].prize.as_ref().map(|z| (z.pra1, z.pra2)), Some((50021, 75)));
        assert_eq!(r.item_coll.unwrap().now_item_start_unix, t0 + 200 * 60);
    }

    #[test]
    fn remove_drops_entries_and_restarts_the_next() {
        let Some(d) = tables() else { return };
        let ev = SUB_BASE + 47;
        let t0 = 1_800_000_000;
        let mut p = Player::default();
        p.stages.insert(32103, 1);
        p.stages.insert(32116, 1);
        new_in(&mut p, &d, ev, &[1, 2, 3], TEAM, t0).unwrap();
        // drop a waiting one
        let c = remove_in(&mut p, &d, ev, 2, t0 + 60).unwrap().item_coll.unwrap();
        assert_eq!((c.queue, c.finished_cnt, c.now_item_start_unix), (vec![1, 2], 0, t0));
        // drop the one being gathered: the next starts now
        let c = remove_in(&mut p, &d, ev, 0, t0 + 120).unwrap().item_coll.unwrap();
        assert_eq!((c.queue, c.finished_cnt, c.now_item_start_unix), (vec![2], 0, t0 + 120));
        assert!(remove_in(&mut p, &d, ev, 1, t0 + 120).is_err());
        let c = remove_in(&mut p, &d, ev, 0, t0 + 180).unwrap().item_coll.unwrap();
        assert_eq!((c.queue.len(), c.now_item_start_unix), (0, 0));
    }

    #[test]
    fn team_allies_add_their_gather_bonus() {
        let Some(d) = tables() else { return };
        let t0 = 1_800_000_000;
        let mut p = Player::default();
        // event 15: 13204 adds 20 % to 50001-50004, 12004 10 % to 50001
        p.teams.insert(TEAM, vec![13204, 12004, 12006]);
        p.stages.insert(30101, 1); // event 15's item 1 needs its first stage
        new_in(&mut p, &d, 15, &[1], TEAM, t0).unwrap();
        let r = prize_in(&mut p, &d, 15, 1, t0 + 3600).unwrap();
        let c = &r.coll_prizes[0];
        assert_eq!((c.prize.as_ref().unwrap().pra1, c.prize.as_ref().unwrap().pra2, c.bonus_num), (50001, 65, 15));
    }

    #[test]
    fn a_rerun_forgets_the_queues_of_the_build_event() {
        let Some(d) = tables() else { return };
        let mut p = Player::default();
        p.stages.insert(30101, 1);
        new_in(&mut p, &d, SUB_BASE + 47, &[1], TEAM, 1000).unwrap();
        new_in(&mut p, &d, 15, &[1], TEAM, 1000).unwrap();
        assert_eq!(forget(&mut p, 47), 1);
        assert_eq!(p.item_coll.keys().copied().collect::<Vec<_>>(), vec![15]);
    }
}
