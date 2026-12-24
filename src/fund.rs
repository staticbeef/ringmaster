//! The fund event (`EEventKind` 10, `UI_FundEvent`; specs/fund.md). The player sends one of three
//! event characters to one of six locations for 1, 6, 12 or 22 hours, calls the team back for the
//! location's hourly rewards, levels the locations up with the reward item, claims a prize for
//! every location brought to its top level, and finds story "eggs" that open short stories.
//!
//! Tables (5.6.0 holds one fund event, 96, under common event 95): FundEvent_C (the max-level
//! prizes), FundProbability_C (characters, egg stories, per location the trip lengths and the
//! hourly rewards and bonus by level) and the event's rows of BuildingLvUp_C (locations and their
//! level-up costs).
//!
//! Local rules (no table says): the special character sits at one location (`edlocationid`); a
//! trip there pays the level's bonus rewards too (per hour, like the rewards) and finds the next
//! story egg not found yet, and the character then moves to another location. The level-up item
//! is kept full while the event runs (`shop::top_up`).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};

use crate::accounts::Accounts;
use crate::api::{self, decode, fail, ok};
use crate::pb::{activity, model, save};
use crate::player::{Player, Players, Reply, player_id};
use crate::tables::{Rd, Reward};

/// One level of a location: the rewards per hour of a trip, and the bonus per hour.
pub struct Level {
    pub rewards: Vec<Reward>,
    pub bonus: Vec<Reward>,
}

/// A location (a building of the event in BuildingLvUp_C, a group of FundProbability_C).
pub struct Location {
    /// the four trip lengths in hours (`TFundProbGrpData.time`), chosen by `time_idx`
    pub hours: Vec<u32>,
    /// level -> hourly rewards
    pub levels: BTreeMap<u32, Level>,
    /// level -> items and counts it takes to reach that level (level 1 costs nothing)
    pub costs: BTreeMap<u32, Vec<(u32, u32)>>,
}

impl Location {
    pub fn top(&self) -> u32 {
        self.costs.keys().next_back().copied().unwrap_or(1)
    }
}

/// A max-level prize (FundEvent_C row): paid once `need` locations are at their top level.
pub struct MaxPrize {
    pub rewards: Vec<Reward>,
    pub need: u32,
}

pub struct Fund {
    pub event: u32,
    /// the three characters that can be sent (`charIdAry`)
    pub chars: Vec<u32>,
    /// the special character shown at `edlocationid` (`EdId`)
    pub ed_char: u32,
    /// gems per whole hour left to finish a trip at once (`count`)
    pub speed_cost: u32,
    /// egg id -> its story (`avgDic`)
    pub eggs: BTreeMap<u32, u32>,
    pub locations: BTreeMap<u32, Location>,
    /// FundEvent_C row id -> prize
    pub max_prizes: BTreeMap<u32, MaxPrize>,
}

static DATA: OnceLock<Option<Fund>> = OnceLock::new();

/// The tables as loaded at start-up; unit tests read `../local/tables` (nothing if missing).
fn data() -> Option<&'static Fund> {
    DATA.get_or_init(|| if cfg!(test) { read(Path::new("../local/tables")).ok() } else { None }).as_ref()
}

pub fn load(dir: &Path) {
    let f = match read(dir) {
        Ok(f) => {
            let locs: Vec<(u32, u32, Vec<u32>)> = f.locations.iter().map(|(&id, l)| (id, l.top(), l.hours.clone())).collect();
            crate::detail!(
                "fund event: {} with characters {:?} (special {}), {} eggs, {} max-level prizes, locations (id, top level, hours) {locs:?}",
                f.event,
                f.chars,
                f.ed_char,
                f.eggs.len(),
                f.max_prizes.len()
            );
            Some(f)
        }
        Err(e) => {
            crate::detail!("fund event: not loaded ({e})");
            None
        }
    };
    let _ = DATA.set(f);
}

fn read(dir: &Path) -> Result<Fund, String> {
    let file = |name: &str| std::fs::read(dir.join(format!("{name}.bytes"))).map_err(|e| format!("{name}: {e}"));
    let (event, max_prizes) = parse_prizes(&file("FundEvent_C")?)?;
    let mut f = parse_prob(&file("FundProbability_C")?)?;
    if f.event != event {
        return Err(format!("FundEvent_C is event {event}, FundProbability_C event {}", f.event));
    }
    f.max_prizes = max_prizes;
    let builds = parse_builds(&file("BuildingLvUp_C")?)?;
    let costs = builds.get(&event).ok_or_else(|| format!("BuildingLvUp_C has no rows of event {event}"))?;
    for (id, loc) in f.locations.iter_mut() {
        loc.costs = costs.get(id).cloned().ok_or_else(|| format!("BuildingLvUp_C has no location {id}"))?;
    }
    Ok(f)
}

fn some(rs: Vec<Reward>) -> Vec<Reward> {
    rs.into_iter().filter(|r| r.kind != 0 && r.pra2 != 0).collect()
}

/// FundEvent_C (`GData.LoadFundData`): i32 (skipped), u16 event, u16 map background, i32 count,
/// then rows of u16 id, two rewards (10 bytes each), u16 locations at top level needed.
fn parse_prizes(b: &[u8]) -> Result<(u32, BTreeMap<u32, MaxPrize>), String> {
    let mut r = Rd { b, p: 0 };
    r.i32()?;
    let event = r.u16()?;
    r.u16()?;
    let mut out = BTreeMap::new();
    for _ in 0..r.i32()? {
        let id = r.u16()?;
        let rewards = some(vec![crate::alchemy::reward(&mut r)?, crate::alchemy::reward(&mut r)?]);
        let need = r.u16()?;
        out.insert(id, MaxPrize { rewards, need });
    }
    if r.p != b.len() {
        return Err(format!("FundEvent_C: {} bytes left over", b.len() - r.p));
    }
    Ok((event, out))
}

/// FundProbability_C (`GData.LoadFundProbData`): i32 (skipped), u16 event, u16 gems per hour of
/// speed-up, 3 x u16 characters, u16 special character, i32 n and n x (u16 egg, u16 story); then
/// until the data ends, i32 marker and a location: u16 id, 4 x u8 hours, i32 n and n levels of
/// u16 level, 4 rewards, 4 bonus rewards.
fn parse_prob(b: &[u8]) -> Result<Fund, String> {
    let mut r = Rd { b, p: 0 };
    r.i32()?;
    let event = r.u16()?;
    let speed_cost = r.u16()?;
    let chars = vec![r.u16()?, r.u16()?, r.u16()?];
    let ed_char = r.u16()?;
    let mut eggs = BTreeMap::new();
    for _ in 0..r.i32()? {
        eggs.insert(r.u16()?, r.u16()?);
    }
    let mut locations = BTreeMap::new();
    while r.more()? {
        let id = r.u16()?;
        let hours = vec![r.u8()?, r.u8()?, r.u8()?, r.u8()?];
        let mut levels = BTreeMap::new();
        for _ in 0..r.i32()? {
            let lv = r.u16()?;
            let mut rs = vec![];
            for _ in 0..8 {
                rs.push(crate::alchemy::reward(&mut r)?);
            }
            let bonus = some(rs.split_off(4));
            levels.insert(lv, Level { rewards: some(rs), bonus });
        }
        locations.insert(id, Location { hours, levels, costs: BTreeMap::new() });
    }
    if r.p != b.len() {
        return Err(format!("FundProbability_C: {} bytes left over", b.len() - r.p));
    }
    Ok(Fund { event, chars, ed_char, speed_cost, eggs, locations, max_prizes: BTreeMap::new() })
}

/// BuildingLvUp_C (`GData.LoadBuildData`), until the data ends: i32, u16 event and 6 more u16,
/// i32 n buildings (u16 id, u16 text, u8 sort, three conditions of u8 kind, u16, u16 around a u16
/// story), i32 n level rows (u16 building, u8 level, u16 picture, u16 points, u16 stage, 5 x (u16
/// item, u32 count), u32 skill). Returns event -> building -> level -> cost.
type Costs = BTreeMap<u32, BTreeMap<u32, BTreeMap<u32, Vec<(u32, u32)>>>>;

fn parse_builds(b: &[u8]) -> Result<Costs, String> {
    let mut r = Rd { b, p: 0 };
    let mut out: Costs = BTreeMap::new();
    while r.p < b.len() {
        r.i32()?;
        let event = r.u16()?;
        r.take(6 * 2)?;
        let ev = out.entry(event).or_default();
        for _ in 0..r.i32()? {
            r.take(2 + 2 + 1 + 5 + 2 + 5 + 5)?;
        }
        for _ in 0..r.i32()? {
            let build = r.u16()?;
            let lv = r.u8()?;
            r.take(2 + 2 + 2)?;
            let mut cost = vec![];
            for _ in 0..5 {
                let (item, n) = (r.u16()?, r.u32()?);
                if item != 0 && n != 0 {
                    cost.push((item, n));
                }
            }
            r.u32()?;
            ev.entry(build).or_default().insert(lv, cost);
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Saved state

/// A location's record: its level and the team out there (`character` 0 = none).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Loc {
    pub lv: u32,
    pub character: u32,
    pub time_idx: u32,
    pub end: i64,
    /// 1 when the team out there will come back with a story egg
    pub egg: u32,
}

/// The player's record of one fund event (`FundStatusRec`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    /// where the special character is
    pub ed: u32,
    /// eggs found (`storyflag`) and eggs whose story was opened (`readflag`)
    pub found: Vec<u32>,
    pub read: Vec<u32>,
    /// FundEvent_C rows claimed (`lv_max_reward`)
    pub claimed: Vec<u32>,
    pub locs: BTreeMap<u32, Loc>,
}

/// A fresh record: every location at level 1, the special character at the first location.
fn fresh(f: &Fund) -> Saved {
    Saved {
        ed: f.locations.keys().next().copied().unwrap_or(0),
        locs: f.locations.keys().map(|&id| (id, Loc { lv: 1, ..Default::default() })).collect(),
        ..Default::default()
    }
}

fn rec<'a>(p: &'a mut Player, f: &Fund) -> &'a mut Saved {
    p.fund.entry(f.event).or_insert_with(|| fresh(f))
}

/// The running fund event that has table data.
fn current() -> Option<&'static Fund> {
    let f = data()?;
    crate::event::running(api::now()).contains(&f.event).then_some(f)
}

/// The fund table for a request naming `event`, if that event is the running one.
fn for_event(event: u32) -> Result<&'static Fund, &'static str> {
    match current() {
        Some(f) if f.event == event => Ok(f),
        Some(_) => Err("not the running fund event"),
        None => Err("no fund event running"),
    }
}

/// Level-up items of the running fund event, kept full by `shop::top_up`.
pub fn cost_items() -> Vec<u32> {
    let mut ids: Vec<u32> = current()
        .into_iter()
        .flat_map(|f| f.locations.values())
        .flat_map(|l| l.costs.values().flatten().map(|&(item, _)| item))
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// For a rerun: forgets the event's record. Returns 1 if there was one.
pub fn forget(p: &mut Player, event: u32) -> usize {
    usize::from(p.fund.remove(&event).is_some())
}

fn status(p: &Player, f: &Fund) -> activity::FundStatusRec {
    let s = p.fund.get(&f.event).cloned().unwrap_or_else(|| fresh(f));
    activity::FundStatusRec {
        edlocationid: s.ed,
        storyflag: s.found.clone(),
        readflag: s.read.clone(),
        lv_max_reward: s.claimed.clone(),
        fund_info: f
            .locations
            .keys()
            .map(|&id| {
                let l = s.locs.get(&id).copied().unwrap_or(Loc { lv: 1, ..Default::default() });
                activity::FundLocInfoRec {
                    id,
                    lv: l.lv.max(1),
                    storyegg: l.egg,
                    character: l.character,
                    timeindex: l.time_idx,
                    endtime: if l.character == 0 { 0 } else { l.end },
                }
            })
            .collect(),
    }
}

fn event_rec(p: &Player, f: &Fund) -> save::FundEventRec {
    let chapter = crate::event::events().get(&f.event).map_or(0, |r| r.parm1);
    save::FundEventRec {
        event_id: f.event,
        chapter_recs: if chapter > 0 { vec![crate::event::chapter_rec(p, chapter)] } else { vec![] },
        fund_rec: Some(status(p, f)),
    }
}

/// The login save's `Stage.fund_event`: the running fund event's record (the client checks the
/// replies of its calls against this `event_id`), or an empty record.
pub fn login_rec(p: &Player) -> save::FundEventRec {
    match current() {
        Some(f) => event_rec(p, f),
        None => save::FundEventRec { fund_rec: Some(Default::default()), ..Default::default() },
    }
}

fn prize(r: &Reward, times: u32) -> model::Prize {
    model::Prize { kind: r.kind, rarity: r.rarity, pra1: r.pra1, pra2: r.pra2.saturating_mul(times) }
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

fn send_in(p: &mut Player, f: &Fund, location: u32, character: u32, time_idx: u32, now: i64) -> Result<activity::FundSendTeamResponse, &'static str> {
    let t = f.locations.get(&location).ok_or("no such location")?;
    let hours = t.hours.get(time_idx as usize).copied().filter(|&h| h > 0).ok_or("no such trip length")?;
    if !f.chars.contains(&character) {
        return Err("not a character of this event");
    }
    let s = rec(p, f);
    if s.locs.values().any(|l| l.character == character) {
        return Err("that character is out already");
    }
    let pending = s.locs.values().filter(|l| l.character != 0 && l.egg == 1).count();
    let unfound = f.eggs.keys().filter(|e| !s.found.contains(e)).count();
    let egg = u32::from(location == s.ed && pending < unfound);
    let end = now + i64::from(hours) * 3600;
    let l = s.locs.entry(location).or_insert(Loc { lv: 1, ..Default::default() });
    if l.character != 0 {
        return Err("a team is at that location");
    }
    *l = Loc { lv: l.lv.max(1), character, time_idx, end, egg };
    Ok(activity::FundSendTeamResponse { error_code: 0, event_id: f.event, location_id: location, character_id: character, end_time: end, egg })
}

/// `POST gs/event/fund/sendteam`, `FundSendTeamRequest{event_id, location_id, character_id,
/// time_idx}` -> `FundSendTeamResponse{error_code, event_id, location_id, character_id, end_time,
/// egg}` (`UI_FundEvent.AskSendTeam`). The client keeps `end_time` and `egg` on the location.
pub async fn send_team(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::FundSendTeamRequest = decode(&headers, &body)?;
    let res = for_event(req.event_id).and_then(|f| players.with(id, |p| send_in(p, f, req.location_id, req.character_id, req.time_idx, api::now())));
    match res {
        Ok(r) => {
            println!(
                "event/fund/sendteam: event {} character {} to location {} (length {}), back at {}, egg {}",
                req.event_id, req.character_id, req.location_id, req.time_idx, r.end_time, r.egg
            );
            Ok(ok(&r))
        }
        Err(why) => {
            println!("event/fund/sendteam: event {} location {} refused: {why}", req.event_id, req.location_id);
            Err(fail(StatusCode::BAD_REQUEST, why))
        }
    }
}

fn callback_in(p: &mut Player, f: &Fund, location: u32, speed: bool, now: i64) -> Result<activity::FundCallbackResponse, &'static str> {
    let t = f.locations.get(&location).ok_or("no such location")?;
    let l = rec(p, f).locs.get(&location).copied().ok_or("no such location")?;
    if l.character == 0 {
        return Err("no team at that location");
    }
    let mut res = activity::FundCallbackResponse { event_id: f.event, location_id: location, ..Default::default() };
    if now < l.end && speed {
        // finish now for gems; the team still has to be called back (`error_code` 1)
        let cost = (l.end - now) / 3600 * i64::from(f.speed_cost);
        if !spend_gems(p, cost) {
            return Err("not enough gems");
        }
        let s = rec(p, f);
        s.locs.entry(location).or_default().end = now;
        res.error_code = 1;
    } else if now < l.end {
        // called back early: no rewards (`error_code` 2)
        let s = rec(p, f);
        *s.locs.entry(location).or_default() = Loc { lv: l.lv, ..Default::default() };
        res.error_code = 2;
    } else {
        let hours = t.hours.get(l.time_idx as usize).copied().unwrap_or(0);
        let level = t.levels.get(&l.lv).or_else(|| t.levels.range(..=l.lv).next_back().map(|(_, v)| v));
        let s = rec(p, f);
        let at_ed = location == s.ed;
        res.prizes = level.map(|v| v.rewards.iter().map(|r| prize(r, hours)).collect()).unwrap_or_default();
        if at_ed {
            res.bonus = level.map(|v| v.bonus.iter().map(|r| prize(r, hours)).collect()).unwrap_or_default();
        }
        if l.egg == 1
            && let Some(&egg) = f.eggs.keys().find(|e| !s.found.contains(e))
        {
            s.found.push(egg);
            res.egg = egg;
        }
        if at_ed {
            let others: Vec<u32> = f.locations.keys().copied().filter(|&id| id != location).collect();
            if !others.is_empty() {
                s.ed = others[crate::gacha::roll(others.len() as u32) as usize];
            }
        }
        *s.locs.entry(location).or_default() = Loc { lv: l.lv, ..Default::default() };
        for z in res.prizes.iter().chain(&res.bonus) {
            p.give(z);
        }
    }
    res.ed_location_id = rec(p, f).ed;
    res.last_res1 = p.gamept_free;
    res.last_res2 = p.gamept_paid;
    Ok(res)
}

/// `POST gs/event/fund/callback`, `FundCallbackRequest{event_id, location_id, speed}` ->
/// `FundCallbackResponse` (`UI_FundEvent.AskTeamBack`). `error_code` 1: the trip was finished
/// for gems (the client sets the end to now and calls again); 0: back with `prizes`, `bonus` and
/// maybe an `egg` (the client adds the prizes itself); 2: called back early with nothing. Every
/// reply carries the gem totals (`last_res1` free, `last_res2` paid) and `ed_location_id`.
pub async fn callback(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::FundCallbackRequest = decode(&headers, &body)?;
    let res = for_event(req.event_id).and_then(|f| players.with(id, |p| callback_in(p, f, req.location_id, req.speed != 0, api::now())));
    match res {
        Ok(r) => {
            println!(
                "event/fund/callback: event {} location {} speed {} -> code {}, prizes {:?}, bonus {:?}, egg {}, special character at {}",
                req.event_id,
                req.location_id,
                req.speed,
                r.error_code,
                r.prizes.iter().map(|z| (z.pra1, z.pra2)).collect::<Vec<_>>(),
                r.bonus.iter().map(|z| (z.pra1, z.pra2)).collect::<Vec<_>>(),
                r.egg,
                r.ed_location_id
            );
            Ok(ok(&r))
        }
        Err(why) => {
            println!("event/fund/callback: event {} location {} refused: {why}", req.event_id, req.location_id);
            Err(fail(StatusCode::BAD_REQUEST, why))
        }
    }
}

fn level_up_in(p: &mut Player, f: &Fund, location: u32, target: u32) -> Result<activity::FundLocationLvUpResponse, &'static str> {
    let t = f.locations.get(&location).ok_or("no such location")?;
    let lv = rec(p, f).locs.get(&location).map_or(1, |l| l.lv.max(1));
    if target != lv + 1 {
        return Err("not the next level");
    }
    let cost = t.costs.get(&target).ok_or("at the top level")?;
    if cost.iter().any(|&(item, n)| p.items.get(&item).copied().unwrap_or(0) < n) {
        return Err("not enough items");
    }
    let mut items = vec![];
    for &(item, n) in cost {
        let left = p.items.entry(item).or_default();
        *left -= n;
        items.push(model::Item { id: item, qty: *left, ..Default::default() });
    }
    rec(p, f).locs.entry(location).or_default().lv = target;
    Ok(activity::FundLocationLvUpResponse { error_code: 0, event_id: f.event, location_id: location, locavion_lv: target, items })
}

/// `POST gs/event/fund/loclvup`, `FundLocationLvUpRequest{event_id, location_id, location_lv}`
/// -> `FundLocationLvUpResponse{error_code, event_id, location_id, locavion_lv, items}`
/// (`UI_FundEvent.AskBuildLvUp`, `location_lv` = the new level). The client sets each item's
/// count to `qty` (totals left).
pub async fn level_up(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::FundLocationLvUpRequest = decode(&headers, &body)?;
    let res = for_event(req.event_id).and_then(|f| players.with(id, |p| level_up_in(p, f, req.location_id, req.location_lv)));
    match res {
        Ok(r) => {
            println!("event/fund/loclvup: event {} location {} -> level {}", req.event_id, req.location_id, r.locavion_lv);
            Ok(ok(&r))
        }
        Err(why) => {
            println!("event/fund/loclvup: event {} location {} level {} refused: {why}", req.event_id, req.location_id, req.location_lv);
            Err(fail(StatusCode::BAD_REQUEST, why))
        }
    }
}

fn max_reward_in(p: &mut Player, f: &Fund, ids: &[u32]) -> Result<activity::FundLocationLvMaxRewardResponse, &'static str> {
    let s = rec(p, f).clone();
    let maxed = f.locations.iter().filter(|(id, t)| s.locs.get(id).is_some_and(|l| l.lv >= t.top())).count() as u32;
    let mut res = activity::FundLocationLvMaxRewardResponse { event_id: f.event, ..Default::default() };
    for &id in ids {
        let Some(m) = f.max_prizes.get(&id) else { continue };
        if s.claimed.contains(&id) || res.exchange_id.contains(&id) || maxed < m.need {
            continue;
        }
        res.exchange_id.push(id);
        res.prizes.extend(m.rewards.iter().map(|r| prize(r, 1)));
    }
    if res.exchange_id.is_empty() {
        return Err("nothing to claim");
    }
    rec(p, f).claimed.extend(res.exchange_id.iter().copied());
    for z in &res.prizes {
        p.give(z);
    }
    Ok(res)
}

/// `POST gs/event/fund/getlvmax`, `FundLocationLvMaxRewardRequest{event_id, exchange_id}` ->
/// `FundLocationLvMaxRewardResponse{error_code, event_id, exchange_id, prizes}`
/// (`CustomProtocol.GetBuildLvMaxReward`, from the event's reward screen). The client adds the
/// prizes itself and marks the ids claimed.
pub async fn max_reward(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::FundLocationLvMaxRewardRequest = decode(&headers, &body)?;
    let res = for_event(req.event_id).and_then(|f| players.with(id, |p| max_reward_in(p, f, &req.exchange_id)));
    match res {
        Ok(r) => {
            println!("event/fund/getlvmax: event {} claimed {:?}", req.event_id, r.exchange_id);
            Ok(ok(&r))
        }
        Err(why) => {
            println!("event/fund/getlvmax: event {} {:?} refused: {why}", req.event_id, req.exchange_id);
            Err(fail(StatusCode::BAD_REQUEST, why))
        }
    }
}

fn read_egg_in(p: &mut Player, f: &Fund, egg: u32) -> u32 {
    let s = rec(p, f);
    if !s.found.contains(&egg) {
        return 0;
    }
    if !s.read.contains(&egg) {
        s.read.push(egg);
    }
    egg
}

/// `POST gs/event/fund/egg`, `FundReadEggRequest{egg_id}` -> `FundReadEggResponse{egg_id}`
/// (`CustomProtocol.AskFundReadStory`, before an egg's story plays). The client marks `egg_id`
/// read unless it is 0.
pub async fn read_egg(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::FundReadEggRequest = decode(&headers, &body)?;
    let f = current().ok_or_else(|| fail(StatusCode::BAD_REQUEST, "no fund event running"))?;
    let egg = players.with(id, |p| read_egg_in(p, f, req.egg_id));
    println!("event/fund/egg: egg {} -> {egg}", req.egg_id);
    Ok(ok(&activity::FundReadEggResponse { egg_id: egg }))
}

/// `GET gs/event/fund/locrec` -> `FundStatusRec` (`UI_FundEvent.GetFundLocalData`, when the
/// location screen opens).
pub async fn locrec(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    let out = players.with(id, |p| current().map(|f| status(p, f)).unwrap_or_default());
    Ok(ok(&out))
}

/// `GET gs/event/fund/save` -> `FundEventRec` (`UI_FundMain.GetFundData`, the main screen of a
/// fund event that is a main event; the client takes it only if `event_id` is its event).
pub async fn fund_save(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    let out = players.with(id, |p| login_rec(p));
    Ok(ok(&out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fund() -> Option<&'static Fund> {
        data()
    }

    #[test]
    fn tables_of_event_96() {
        let Some(f) = fund() else { return };
        assert_eq!(f.event, 96);
        assert_eq!(f.chars, vec![64039, 64038, 64037]);
        assert_eq!((f.ed_char, f.speed_cost), (64036, 50));
        assert_eq!(f.eggs.len(), 8);
        assert_eq!((f.eggs[&1], f.eggs[&8]), (49, 56));
        assert_eq!(f.locations.keys().copied().collect::<Vec<_>>(), vec![311, 312, 313, 314, 315, 316]);
        let l = &f.locations[&311];
        assert_eq!(l.hours, vec![1, 6, 12, 22]);
        assert_eq!(l.top(), 10);
        let lv1: Vec<(u32, u32)> = l.levels[&1].rewards.iter().map(|r| (r.pra1, r.pra2)).collect();
        assert_eq!(lv1, vec![(50035, 5), (50038, 20)]);
        let b10: Vec<(u32, u32)> = l.levels[&10].bonus.iter().map(|r| (r.pra1, r.pra2)).collect();
        assert_eq!(b10, vec![(50035, 2), (50038, 2)]);
        assert_eq!(f.locations[&316].levels[&1].rewards[0].pra1, 50037);
        assert_eq!(l.costs[&1], vec![]);
        assert_eq!(l.costs[&2], vec![(50038, 100)]);
        assert_eq!(l.costs[&10], vec![(50038, 280)]);
        assert_eq!(f.max_prizes.len(), 6);
        let m6 = &f.max_prizes[&6];
        assert_eq!(m6.need, 6);
        let r: Vec<(u32, u32, u32)> = m6.rewards.iter().map(|r| (r.kind, r.pra1, r.pra2)).collect();
        assert_eq!(r, vec![(1, 0, 70000), (2, 1, 800)]);
    }

    #[test]
    fn truncated_tables_are_refused() {
        let Some(_) = fund() else { return };
        let b = std::fs::read("../local/tables/FundProbability_C.bytes").unwrap();
        assert!(parse_prob(&b[..b.len() - 1]).is_err());
        let b = std::fs::read("../local/tables/FundEvent_C.bytes").unwrap();
        assert!(parse_prizes(&b[..b.len() - 1]).is_err());
    }

    #[test]
    fn a_trip_pays_by_the_hour() {
        let Some(f) = fund() else { return };
        let mut p = Player::default();
        let st = status(&p, f);
        assert_eq!(st.edlocationid, 311);
        assert!(st.fund_info.iter().all(|l| l.lv == 1 && l.character == 0));
        // location 312 is not the special character's: no bonus, no egg
        let r = send_in(&mut p, f, 312, 64038, 1, 1000).unwrap();
        assert_eq!((r.end_time, r.egg, r.event_id), (1000 + 6 * 3600, 0, 96));
        assert!(send_in(&mut p, f, 313, 64038, 0, 1000).is_err(), "character out already");
        assert!(send_in(&mut p, f, 312, 64037, 0, 1000).is_err(), "location busy");
        assert!(send_in(&mut p, f, 313, 1, 0, 1000).is_err(), "not an event character");
        assert!(send_in(&mut p, f, 313, 64037, 4, 1000).is_err(), "no such length");
        let back = callback_in(&mut p, f, 312, false, 1000 + 6 * 3600).unwrap();
        assert_eq!(back.error_code, 0);
        let prizes: Vec<(u32, u32)> = back.prizes.iter().map(|z| (z.pra1, z.pra2)).collect();
        assert_eq!(prizes, vec![(50035, 30), (50038, 120)]);
        assert!(back.bonus.is_empty() && back.egg == 0);
        assert_eq!(back.ed_location_id, 311);
        assert_eq!((p.items[&50035], p.items[&50038]), (30, 120));
        assert_eq!(p.fund[&96].locs[&312], Loc { lv: 1, ..Default::default() });
        assert!(callback_in(&mut p, f, 312, false, 1000 + 6 * 3600).is_err(), "nobody there now");
    }

    #[test]
    fn the_special_location_pays_a_bonus_and_an_egg() {
        let Some(f) = fund() else { return };
        let mut p = Player::default();
        let r = send_in(&mut p, f, 311, 64039, 0, 0).unwrap();
        assert_eq!(r.egg, 1);
        let back = callback_in(&mut p, f, 311, false, 3600).unwrap();
        let bonus: Vec<(u32, u32)> = back.bonus.iter().map(|z| (z.pra1, z.pra2)).collect();
        assert_eq!(bonus, vec![(50035, 1), (50038, 1)]);
        assert_eq!(back.egg, 1);
        assert_ne!(back.ed_location_id, 311, "the special character moves on");
        assert_eq!(p.fund[&96].found, vec![1]);
        assert_eq!((p.items[&50035], p.items[&50038]), (6, 21));
        // the egg's story: read once found
        assert_eq!(read_egg_in(&mut p, f, 2), 0);
        assert_eq!(read_egg_in(&mut p, f, 1), 1);
        assert_eq!(read_egg_in(&mut p, f, 1), 1);
        assert_eq!(p.fund[&96].read, vec![1]);
        let st = status(&p, f);
        assert_eq!((st.storyflag, st.readflag, st.edlocationid), (vec![1], vec![1], back.ed_location_id));
        // no egg is promised once all are found or promised
        let s = p.fund.get_mut(&96).unwrap();
        s.found = (1..=8).collect();
        let ed = s.ed;
        assert_eq!(send_in(&mut p, f, ed, 64039, 0, 0).unwrap().egg, 0);
    }

    #[test]
    fn speeding_up_costs_gems_per_whole_hour() {
        let Some(f) = fund() else { return };
        let mut p = Player { gamept_free: 100, gamept_paid: 1000, ..Default::default() };
        send_in(&mut p, f, 313, 64037, 3, 0).unwrap();
        // 22 h trip, 2.5 h left: 2 whole hours, 100 gems, free ones first
        let now = 22 * 3600 - 9000;
        let r = callback_in(&mut p, f, 313, true, now).unwrap();
        assert_eq!((r.error_code, r.last_res1, r.last_res2), (1, 0, 1000));
        assert!(r.prizes.is_empty());
        assert_eq!(p.fund[&96].locs[&313].end, now);
        let back = callback_in(&mut p, f, 313, false, now).unwrap();
        assert_eq!(back.error_code, 0);
        assert_eq!(back.prizes[0].pra2, 5 * 22);
        // not enough gems
        let mut q = Player::default();
        send_in(&mut q, f, 313, 64037, 3, 0).unwrap();
        assert!(callback_in(&mut q, f, 313, true, 0).is_err());
        // under an hour left is free
        let r = callback_in(&mut q, f, 313, true, 22 * 3600 - 100).unwrap();
        assert_eq!(r.error_code, 1);
    }

    #[test]
    fn an_early_recall_pays_nothing() {
        let Some(f) = fund() else { return };
        let mut p = Player::default();
        send_in(&mut p, f, 311, 64039, 2, 0).unwrap();
        let r = callback_in(&mut p, f, 311, false, 3600).unwrap();
        assert_eq!((r.error_code, r.egg, r.prizes.len(), r.ed_location_id), (2, 0, 0, 311));
        assert_eq!(p.fund[&96].locs[&311].character, 0);
        assert!(p.items.is_empty());
    }

    #[test]
    fn levels_cost_the_reward_item_and_maxed_locations_pay() {
        let Some(f) = fund() else { return };
        let mut p = Player::default();
        p.items.insert(50038, 150);
        assert!(level_up_in(&mut p, f, 311, 3).is_err(), "one level at a time");
        let r = level_up_in(&mut p, f, 311, 2).unwrap();
        assert_eq!((r.locavion_lv, r.items.len(), r.items[0].id, r.items[0].qty), (2, 1, 50038, 50));
        assert!(level_up_in(&mut p, f, 311, 3).is_err(), "150 needed, 50 left");
        assert_eq!(p.fund[&96].locs[&311].lv, 2);
        assert!(max_reward_in(&mut p, f, &[1]).is_err(), "nothing at the top yet");
        p.items.insert(50038, 100_000);
        for lv in 3..=10 {
            level_up_in(&mut p, f, 311, lv).unwrap();
        }
        assert!(level_up_in(&mut p, f, 311, 11).is_err(), "at the top");
        let r = max_reward_in(&mut p, f, &[1, 2]).unwrap();
        assert_eq!(r.exchange_id, vec![1], "row 2 needs two locations");
        let prizes: Vec<(u32, u32, u32)> = r.prizes.iter().map(|z| (z.kind, z.pra1, z.pra2)).collect();
        assert_eq!(prizes, vec![(1, 0, 20000), (4, 21003, 20)]);
        assert_eq!((p.money, p.items[&21003]), (20000, 20));
        assert!(max_reward_in(&mut p, f, &[1]).is_err(), "claimed already");
        assert_eq!(status(&p, f).lv_max_reward, vec![1]);
        // trips pay by the location's level
        send_in(&mut p, f, 311, 64039, 0, 0).unwrap();
        let back = callback_in(&mut p, f, 311, false, 3600).unwrap();
        assert_eq!(back.prizes[0].pra2, 15);
    }

    #[test]
    fn a_rerun_forgets_the_record() {
        let Some(f) = fund() else { return };
        let mut p = Player::default();
        send_in(&mut p, f, 312, 64038, 0, 0).unwrap();
        assert_eq!(forget(&mut p, 96), 1);
        assert_eq!(forget(&mut p, 96), 0);
        assert!(p.fund.is_empty());
    }
}
