//! The Cabin (specs/house.md): rooms, furniture, poses, outfits and the Cabin's own missions.
//! House coins and mana are kept full at login, so making and learning cost nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::HeaderMap;
use serde::{Deserialize, Serialize};

use crate::accounts::Accounts;
use crate::api::{decode, ok};
use crate::pb::{house, model, save};
use crate::player::{DATA, Player, Players, Reply, empty, player_id};
use crate::shop::FULL;
use crate::tables::{Rd, Reward};

/// Cabin items (bag id = type * 100000 + id) and bag items that unlocking, making and learning ask
/// for, read from MakeCondition_C and PoseStudy_C.
#[derive(Default)]
pub struct Needs {
    pub house_items: BTreeSet<u32>,
    pub items: BTreeSet<u32>,
    /// Cabin Market goods (LittlehouseStore_C): good id -> what it gives
    pub goods: BTreeMap<u32, Reward>,
    /// good id -> what it costs (the 10 bytes after the item)
    pub prices: BTreeMap<u32, Reward>,
    /// furniture id -> Cabin coins to make one (MakeCondition_C)
    pub make_coins: BTreeMap<u32, u32>,
    /// furniture id -> furniture type (LittlehouseFurniture_C; 2 = Chairs)
    pub furniture_type: BTreeMap<u32, u32>,
    /// Cabin deeds (LittlehouseMission_C)
    pub deeds: Vec<Deed>,
    /// Cabin level -> the rewards for reaching it
    pub level_rewards: Vec<Vec<Reward>>,
    /// event stage -> the Collection Pass it takes (EventStage_C)
    pub pass_stages: BTreeMap<u32, u32>,
}

/// One Cabin deed: daily, or a Progress Deed of one Cabin level.
#[derive(Clone, Copy)]
pub struct Deed {
    pub id: u32,
    pub daily: bool,
    pub level: u32,
    /// what counts (the `DEED_*` kinds)
    pub cond: u32,
    /// furniture type or item the deed asks for, 0 for any
    pub subject: u32,
    pub target: u32,
    pub reward: Reward,
}

/// Deed kinds (`condKind`), named from LittlehouseMissonStr.
pub const DEED_SOLO: u32 = 101;
pub const DEED_AMBIENCE: u32 = 102;
pub const DEED_DUO: u32 = 103;
pub const DEED_MAKE: u32 = 201;
pub const DEED_LEARN: u32 = 204;
pub const DEED_BUY: u32 = 301;
pub const DEED_COINS: u32 = 302;
pub const DEED_DECORATE: u32 = 306;
pub const DEED_PASSES: u32 = 307;
pub const DEED_DAILIES: u32 = 310;

/// Every PoseStudy_C learn cost is 50 Cabin coins.
const LEARN_COINS: u32 = 50;
/// Collection Pass, Territory Collection Pass, Marks of Desire.
const PASSES: std::ops::RangeInclusive<u32> = 29003..=29005;

static NEEDS: OnceLock<Needs> = OnceLock::new();

pub fn needs() -> &'static Needs {
    NEEDS.get_or_init(Needs::default)
}

fn reward(r: &mut Rd) -> Result<Reward, String> {
    Ok(Reward { kind: r.u8()?, rarity: r.u8()?, pra1: r.u32()?, pra2: r.u32()? })
}

fn note(n: &mut Needs, z: &Reward) {
    match z.kind {
        4 => {
            n.items.insert(z.pra1);
        }
        8 if z.pra1 != 0 => {
            n.house_items.insert(z.pra1 * 100_000 + z.pra2);
        }
        _ => {}
    }
}

/// Both tables are a stream of records, each led by an i32 1.
/// MakeCondition_C: u8 type, u16 id, u32, 4 items (unlock), i32 n, n items (make cost).
/// PoseStudy_C: u16 id, 4 items (unlock), i32 n, n x (u8, u16, u16, u16, 4 items (learn cost)).
fn read(dir: &Path) -> Result<Needs, String> {
    let mut n = Needs::default();
    let b = std::fs::read(dir.join("MakeCondition_C.bytes")).map_err(|e| format!("MakeCondition_C: {e}"))?;
    let mut r = Rd { b: &b, p: 0 };
    while r.p < b.len() && r.i32()? == 1 {
        r.take(1)?;
        let id = r.u16()?;
        n.make_coins.insert(id, r.i32()? as u32);
        for _ in 0..4 {
            let z = reward(&mut r)?;
            note(&mut n, &z);
        }
        for _ in 0..r.i32()? {
            let z = reward(&mut r)?;
            note(&mut n, &z);
        }
    }
    let b = std::fs::read(dir.join("PoseStudy_C.bytes")).map_err(|e| format!("PoseStudy_C: {e}"))?;
    let mut r = Rd { b: &b, p: 0 };
    while r.p < b.len() && r.i32()? == 1 {
        r.take(2)?;
        for _ in 0..4 {
            let z = reward(&mut r)?;
            note(&mut n, &z);
        }
        for _ in 0..r.i32()? {
            r.take(7)?;
            for _ in 0..4 {
                let z = reward(&mut r)?;
                note(&mut n, &z);
            }
        }
    }
    // LittlehouseStore_C: three lists of goods. Each record has its id first and the item it gives
    // at `at`; the dated lists end with two 10-byte dates.
    let b = std::fs::read(dir.join("LittlehouseStore_C.bytes")).map_err(|e| format!("LittlehouseStore_C: {e}"))?;
    let mut r = Rd { b: &b, p: 0 };
    for (size, at) in [(30, 4), (47, 2), (51, 5)] {
        for _ in 0..r.i32()? {
            let rec = r.take(size)?;
            let mut x = Rd { b: rec, p: 0 };
            let id = x.u16()?;
            x.take(at - 2)?;
            n.goods.insert(u32::from(id), reward(&mut x)?);
            n.prices.insert(u32::from(id), reward(&mut x)?);
        }
    }
    Ok(n)
}

/// LittlehouseMission_C, LittlehouseFurniture_C and the Collection Pass stages of EventStage_C.
fn read_deeds(dir: &Path, n: &mut Needs) -> Result<(), String> {
    // i32 count, then per level: u8 lv, u16, u8, u8, 3 rewards; i32 count, then 25-byte deeds:
    // u16 id, u8 type (1 daily, 2 progress), u8 level, u8 group, u16 kind, u32 subject, u32
    // target, reward (`GData.LoadHouseLevelMission`)
    let b = std::fs::read(dir.join("LittlehouseMission_C.bytes")).map_err(|e| format!("LittlehouseMission_C: {e}"))?;
    let mut r = Rd { b: &b, p: 0 };
    for _ in 0..r.i32()? {
        let lv = r.u8()? as usize;
        r.take(4)?;
        let mut list = Vec::new();
        for _ in 0..3 {
            let z = reward(&mut r)?;
            if z.kind != 0 {
                list.push(z);
            }
        }
        if n.level_rewards.len() <= lv {
            n.level_rewards.resize(lv + 1, Vec::new());
        }
        n.level_rewards[lv] = list;
    }
    for _ in 0..r.i32()? {
        let id = r.u16()?;
        let daily = r.u8()? == 1;
        let level = r.u8()?;
        r.take(1)?;
        let cond = r.u16()?;
        let subject = r.i32()? as u32;
        let target = r.i32()? as u32;
        n.deeds.push(Deed { id, daily, level, cond, subject, target, reward: reward(&mut r)? });
    }
    // i32 count, then 40-byte records: u16 id, u16 sort, u8 rare, prop, byChar, keyItemRare,
    // u8 type, ... (`GData.LoadHouseFurniture`)
    let b = std::fs::read(dir.join("LittlehouseFurniture_C.bytes")).map_err(|e| format!("LittlehouseFurniture_C: {e}"))?;
    let mut r = Rd { b: &b, p: 0 };
    for _ in 0..r.i32()? {
        let rec = r.take(40)?;
        n.furniture_type.insert(u32::from(u16::from_le_bytes([rec[0], rec[1]])), u32::from(rec[8]));
    }
    // EventStage_C rows start u16 event, u16 stage, u16 icon, u16, i32 ticket item. Only the
    // Collection Pass stages are wanted, so they are found by that pattern.
    if let Ok(b) = std::fs::read(dir.join("EventStage_C.bytes")) {
        let u16_at = |p: usize| u32::from(u16::from_le_bytes([b[p], b[p + 1]]));
        for p in 0..b.len().saturating_sub(12) {
            let item = u32::from_le_bytes([b[p + 8], b[p + 9], b[p + 10], b[p + 11]]);
            if PASSES.contains(&item) && (1000..10000).contains(&u16_at(p)) && u16_at(p + 2) > 10000 {
                n.pass_stages.insert(u16_at(p + 2), item);
            }
        }
    }
    Ok(())
}

pub fn load(dir: &Path) {
    let mut n = read(dir).unwrap_or_else(|e| {
        crate::detail!("cabin: not loaded from {} ({e})", dir.display());
        Needs::default()
    });
    if let Err(e) = read_deeds(dir, &mut n) {
        crate::detail!("cabin: deeds not loaded ({e})");
    }
    crate::detail!(
        "cabin: {} unlock items, {} materials, {} market goods, {} deeds, {} levels, {} pass stages",
        n.house_items.len(),
        n.items.len(),
        n.goods.len(),
        n.deeds.len(),
        n.level_rewards.len().saturating_sub(1),
        n.pass_stages.len()
    );
    let _ = NEEDS.set(n);
}

/// How many of each unlock item the Cabin bag is kept at.
const UNLOCK_STOCK: u32 = 99;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RoomState {
    pub char_id: u32,
    /// (furniture id, x, y, z, flag)
    pub layout: Vec<(u32, i32, i32, i32, u32)>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HouseState {
    /// false until filled from the starting values
    pub seeded: bool,
    pub coins: u64,
    pub mana: u32,
    /// Cabin bag: bag id -> how many
    pub items: BTreeMap<u32, u32>,
    /// furniture id -> how many
    pub furnitures: BTreeMap<u32, u32>,
    /// pose id -> character flags
    pub poses: BTreeMap<u32, Vec<u32>>,
    /// room index -> room
    pub rooms: BTreeMap<u32, RoomState>,
    /// character id -> outfit id
    pub clothes: BTreeMap<u32, u32>,
    pub hcount: u32,
    pub energy: u32,
    pub lv: u32,
    pub lv_rewarded: Vec<u32>,
    pub favorite_room: u32,
    /// deed id -> progress, for today's daily deeds and the current level's Progress Deeds
    pub deeds: BTreeMap<u32, u32>,
    /// claimed deeds; daily ones are cleared each day
    pub claimed: BTreeSet<u32>,
    /// false for saves made before deeds counted, which were put at level 1
    pub deeds_tracked: bool,
}

pub const MANA_MAX: u32 = 100;

/// Fills a new Cabin from the starting values, and keeps coins and mana full.
pub fn top_up(p: &mut Player) {
    let h = &mut p.house;
    if !h.seeded {
        let s = &DATA.start.house;
        h.seeded = true;
        h.furnitures.insert(s.furniture, 1);
        h.poses.insert(s.pose, vec![s.pose_flag]);
        h.rooms.insert(0, RoomState { char_id: 0, layout: vec![(s.layout.0, s.layout.1, s.layout.2, 0, 0)] });
        h.energy = s.energy;
    }
    // A new Cabin starts at level 0, as on the official server; level 0's deeds lead to level 1.
    if !h.deeds_tracked {
        h.deeds_tracked = true;
        if h.claimed.is_empty() && h.lv_rewarded.is_empty() {
            h.lv = 0;
        }
    }
    h.coins = h.coins.max(FULL as u64);
    for &id in &needs().house_items {
        let n = h.items.entry(id).or_default();
        *n = (*n).max(UNLOCK_STOCK);
    }
    // Essence is a percent the client keeps in one byte
    if h.mana > MANA_MAX {
        h.mana = 0;
    }
}

/// The Cabin as sent at login and by `GET house/`.
pub fn to_pb(p: &Player) -> save::House {
    let h = &p.house;
    save::House {
        id: p.id,
        coins: h.coins,
        mana: h.mana,
        items: h.items.iter().map(|(&id, &qty)| house::HouseItem { id, qty, flag: 0 }).collect(),
        furnitures: h.furnitures.iter().map(|(&id, &qty)| house::HouseItem { id, qty, flag: 0 }).collect(),
        poses: h.poses.iter().map(|(&id, flags)| house::SpObject { id, flags: flags.clone() }).collect(),
        rooms: h
            .rooms
            .iter()
            .map(|(&idx, r)| house::Room {
                idx,
                char_id: r.char_id,
                layout: r
                    .layout
                    .iter()
                    .map(|&(id, pos_x, pos_y, pos_z, flag)| house::Furniture { id, pos_x, pos_y, pos_z, flag })
                    .collect(),
            })
            .collect(),
        clothes: h.clothes.iter().map(|(&char_id, &cloth_id)| house::Cloth { char_id, cloth_id }).collect(),
        hcount: h.hcount,
        now_energy: h.energy,
        last_energy_rec: p.created as u64,
        lv: h.lv,
        lv_rewarded: h.lv_rewarded.clone(),
        mission: Some(house::HouseMission {
            lv: Some(record(h, false)),
            daily: Some(record(h, true)),
            daily_next_unix: p.daily_end,
        }),
        favorite_room: h.favorite_room,
        ..Default::default()
    }
}

// ---------------------------------------------------------------------------------------------
// Cabin deeds (specs/house.md section 5).

type Rec = house::house_mission_rec::Rec;

/// Whether a deed counts now: not claimed, and daily or of the current level.
fn active(h: &HouseState, d: &Deed) -> bool {
    !h.claimed.contains(&d.id) && (d.daily || d.level == h.lv)
}

fn dailies_claimed(deeds: &[Deed], h: &HouseState) -> u32 {
    deeds.iter().filter(|d| d.daily && h.claimed.contains(&d.id)).count() as u32
}

fn progress(deeds: &[Deed], h: &HouseState, d: &Deed) -> u32 {
    if d.cond == DEED_DAILIES { dailies_claimed(deeds, h) } else { h.deeds.get(&d.id).copied().unwrap_or(0) }
}

/// The daily or level record as the client reads it (`GData.SetHouseMissionData`). Claimed
/// deeds are bits: deed id - 1, 32 to a group, lowest bit first; ids below 1000 are daily.
fn record(h: &HouseState, daily: bool) -> house::HouseMissionRec {
    let deeds = &needs().deeds;
    let mut flags: BTreeMap<u32, u32> = BTreeMap::new();
    for &id in &h.claimed {
        if id >= 1 && (id < 1000) == daily {
            *flags.entry((id - 1) / 32).or_default() |= 1 << ((id - 1) % 32);
        }
    }
    let shown: Vec<&Deed> = deeds.iter().filter(|d| d.daily == daily && (daily || d.level == h.lv)).collect();
    house::HouseMissionRec {
        flags: flags.into_iter().map(|(grp_idx, flag_val)| house::house_mission_rec::Flag { grp_idx, flag_val }).collect(),
        recs: shown.iter().map(|d| Rec { id: d.id, now_val: progress(deeds, h, d) }).collect(),
        clear_count: if daily { dailies_claimed(deeds, h) } else { shown.iter().filter(|d| h.claimed.contains(&d.id)).count() as u32 },
    }
}

/// Counts `n` toward every open deed of kind `cond` that asks for `subject` (or for anything),
/// and returns the changed records for the reply.
pub fn advance(p: &mut Player, cond: u32, subject: u32, n: u32) -> Vec<Rec> {
    advance_in(&needs().deeds, p, cond, subject, n)
}

fn advance_in(deeds: &[Deed], p: &mut Player, cond: u32, subject: u32, n: u32) -> Vec<Rec> {
    let h = &mut p.house;
    let mut out = Vec::new();
    if n == 0 {
        return out;
    }
    for d in deeds {
        if d.cond == cond && (d.subject == 0 || d.subject == subject) && active(h, d) {
            let v = h.deeds.entry(d.id).or_default();
            *v = v.saturating_add(n).min(d.target);
            out.push(Rec { id: d.id, now_val: *v });
        }
    }
    out
}

/// A new day: the daily deeds start over.
pub fn new_day(p: &mut Player) {
    let h = &mut p.house;
    for d in needs().deeds.iter().filter(|d| d.daily) {
        h.deeds.remove(&d.id);
        h.claimed.remove(&d.id);
    }
}

/// Claims the finished deeds among `ids` and returns their prizes. When every Progress Deed of
/// the current level is claimed, the Cabin goes up a level.
pub fn claim(p: &mut Player, ids: &[u32]) -> (Vec<u32>, Vec<model::Prize>) {
    claim_in(&needs().deeds, p, ids)
}

fn claim_in(deeds: &[Deed], p: &mut Player, ids: &[u32]) -> (Vec<u32>, Vec<model::Prize>) {
    let mut done = Vec::new();
    let mut prizes = Vec::new();
    for &id in ids {
        let Some(d) = deeds.iter().find(|d| d.id == id) else { continue };
        if !active(&p.house, d) || progress(deeds, &p.house, d) < d.target {
            continue;
        }
        p.house.claimed.insert(id);
        done.push(id);
        let pz = crate::shop::prize(&d.reward, 1);
        p.give(&pz);
        prizes.push(pz);
    }
    let h = &mut p.house;
    loop {
        let level: Vec<&Deed> = deeds.iter().filter(|d| !d.daily && d.level == h.lv).collect();
        if level.is_empty() || !level.iter().all(|d| h.claimed.contains(&d.id)) {
            break;
        }
        for d in level {
            h.deeds.remove(&d.id);
        }
        h.lv += 1;
        println!("cabin: up to level {}", h.lv);
    }
    (done, prizes)
}

/// A Cabin Market purchase of `times` of good `good`.
pub fn bought(p: &mut Player, good: u32, times: u32) -> Vec<Rec> {
    if !needs().goods.contains_key(&good) {
        return vec![];
    }
    let mut out = advance(p, DEED_BUY, 0, 1);
    if let Some(c) = needs().prices.get(&good).filter(|c| c.kind == 8 && c.pra1 == 0) {
        out.extend(advance(p, DEED_COINS, 0, c.pra2.saturating_mul(times.max(1))));
    }
    out
}

/// A played event stage that takes a Collection Pass.
pub fn stage_played(p: &mut Player, stage: u32) -> Vec<Rec> {
    match needs().pass_stages.get(&stage) {
        Some(&item) => advance(p, DEED_PASSES, item, 1),
        None => vec![],
    }
}

fn furniture_type(id: u32) -> u32 {
    needs().furniture_type.get(&id).copied().unwrap_or(0)
}

/// `GET gs/house/` (the player's own Cabin) -> `House`.
pub async fn info(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    let res = players.with(id, |p| {
        top_up(p);
        to_pb(p)
    });
    Ok(ok(&res))
}

/// `POST gs/house/room/layout`, `RoomLayoutRequest{idx, layout}`: saves a room's furniture.
pub async fn layout(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: house::RoomLayoutRequest = decode(&headers, &body)?;
    players.with(id, |p| {
        let room = p.house.rooms.entry(req.idx).or_default();
        room.layout = req.layout.iter().map(|f| (f.id, f.pos_x, f.pos_y, f.pos_z, f.flag)).collect();
    });
    Ok(ok(&house::RoomLayoutResponse { idx: req.idx, layout: req.layout, missions: vec![] }))
}

/// `POST gs/house/room/char`, `SetRoomCharRequest{idx, char}`.
pub async fn room_char(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: house::SetRoomCharRequest = decode(&headers, &body)?;
    players.with(id, |p| p.house.rooms.entry(req.idx).or_default().char_id = req.char);
    Ok(ok(&house::SetRoomCharResponse { idx: req.idx, char: req.char }))
}

/// `POST gs/house/room/unlock`, `UnlockRoomRequest{idx}`.
pub async fn room_unlock(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: house::UnlockRoomRequest = decode(&headers, &body)?;
    players.with(id, |p| {
        p.house.rooms.entry(req.idx).or_default();
    });
    Ok(ok(&house::UnlockRoomResponse { idx: req.idx, missions: vec![], items: vec![] }))
}

/// `GET gs/house/room/edit` -> `HouseMissionRecs` (entering the layout editor).
/// Counts "Decorate a Cabin".
pub async fn room_edit(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    let recs = players.with(id, |p| advance(p, DEED_DECORATE, 0, 1));
    Ok(ok(&house::HouseMissionRecs { recs }))
}

/// `POST gs/house/favorite`, `SetFavoriteRoomRequest{idx}`.
pub async fn favorite(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: house::SetFavoriteRoomRequest = decode(&headers, &body)?;
    players.with(id, |p| p.house.favorite_room = req.idx.max(0) as u32);
    Ok(empty())
}

/// `POST gs/house/furniture/make`, `MakeRequest{id, qty}`: adds furniture, free.
pub async fn make(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    furniture(acc, players, headers, body, true)
}

/// `POST gs/house/furniture/unlock`, `MakeRequest{id}`: unlocks a furniture piece with none owned.
pub async fn unlock(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    furniture(acc, players, headers, body, false)
}

fn furniture(acc: Accounts, players: Players, headers: HeaderMap, body: Bytes, make: bool) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: house::MakeRequest = decode(&headers, &body)?;
    let res = players.with(id, |p| {
        let n = p.house.furnitures.entry(req.id).or_default();
        if make {
            *n = n.saturating_add(req.qty.max(1));
        }
        let qty = *n;
        let mut missions = Vec::new();
        if make {
            let times = req.qty.max(1);
            missions = advance(p, DEED_MAKE, furniture_type(req.id), times);
            let coins = needs().make_coins.get(&req.id).copied().unwrap_or(0);
            missions.extend(advance(p, DEED_COINS, 0, coins.saturating_mul(times)));
        }
        house::MakeResponse { id: req.id, qty, last_coin: p.house.coins, items: vec![], missions }
    });
    Ok(ok(&res))
}

/// `POST gs/house/furniture/interact`, `FurnitureInteractRequest{id}` -> `HouseMissionRecs`: an
/// ally dragged onto furniture (a single-person interaction).
pub async fn furniture_interact(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: house::FurnitureInteractRequest = decode(&headers, &body)?;
    let recs = players.with(id, |p| advance(p, DEED_SOLO, furniture_type(req.id.max(0) as u32), 1));
    Ok(ok(&house::HouseMissionRecs { recs }))
}

/// `POST gs/house/pose/learn` and `pose/unlock`, `LearnRequest{pose_id, char_id}`: free.
pub async fn learn(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: house::LearnRequest = decode(&headers, &body)?;
    let res = players.with(id, |p| {
        let flags = p.house.poses.entry(req.pose_id).or_default();
        let learned = req.char_id != 0 && !flags.contains(&req.char_id);
        if learned {
            flags.push(req.char_id);
        }
        let mut missions = Vec::new();
        if learned {
            missions = advance(p, DEED_LEARN, 0, 1);
            missions.extend(advance(p, DEED_COINS, 0, LEARN_COINS));
        }
        house::LearnResponse { pose_id: req.pose_id, char_id: req.char_id, last_coin: p.house.coins, items: vec![], missions }
    });
    Ok(ok(&res))
}

/// `POST gs/house/h`, `HouseHRequest{charid, pose}` -> `HouseHResponse`.
pub async fn h(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    let res = players.with(id, |p| {
        p.house.hcount += 1;
        let missions = advance(p, DEED_DUO, 0, 1);
        house::HouseHResponse { count: p.house.hcount, missions, last_house_coin: p.house.coins }
    });
    Ok(ok(&res))
}

/// `POST gs/house/interact`, `InteractRequest{use_items}` -> `InteractResponse`. Using any ambience
/// item fills Essence.
pub async fn interact(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: house::InteractRequest = decode(&headers, &body)?;
    println!("house/interact: {:?}", req.use_items);
    let used: u32 = req.use_items.iter().map(|i| i.qty.max(1)).sum();
    let res = players.with(id, |p| {
        p.house.mana = MANA_MAX;
        let missions = advance(p, DEED_AMBIENCE, 0, used);
        house::InteractResponse {
            mana: p.house.mana,
            h_count: p.house.hcount,
            last_interact_pt: p.house.energy,
            last_interact_rec: crate::api::now(),
            missions,
            last_items: vec![],
        }
    });
    Ok(ok(&res))
}

/// `POST gs/house/cloth/char`, `StyleRequest{id, style}`: sets an ally's Cabin outfit.
pub async fn cloth(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: crate::pb::character::StyleRequest = decode(&headers, &body)?;
    players.with(id, |p| p.house.clothes.insert(req.id, req.style));
    Ok(empty())
}

/// `POST gs/house/lvreward`, `HouseLvRewardRequest{lv}` -> `HouseLvRewardResponse`: the rewards
/// of each level reached and not claimed yet (LittlehouseMission_C).
pub async fn lv_reward(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: house::HouseLvRewardRequest = decode(&headers, &body)?;
    let res = players.with(id, |p| level_rewards(p, &req.lv));
    Ok(ok(&res))
}

pub fn level_rewards(p: &mut Player, levels: &[u32]) -> house::HouseLvRewardResponse {
    let mut lv = Vec::new();
    let mut prizes = Vec::new();
    for &l in levels {
        if l == 0 || l > p.house.lv || p.house.lv_rewarded.contains(&l) {
            continue;
        }
        p.house.lv_rewarded.push(l);
        lv.push(l);
        for z in needs().level_rewards.get(l as usize).into_iter().flatten() {
            let pz = crate::shop::prize(z, 1);
            p.give(&pz);
            prizes.push(pz);
        }
    }
    house::HouseLvRewardResponse { lv, prizes }
}

/// `POST gs/house/mission`, `HouseMissionClearRequest{ids}` -> `HouseMissionClearResponse`.
pub async fn mission(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: house::HouseMissionClearRequest = decode(&headers, &body)?;
    let res = players.with(id, |p| {
        let (ids, prizes) = claim(p, &req.ids);
        house::HouseMissionClearResponse {
            ids,
            prizes,
            lv: p.house.lv as i32,
            last_interact_pt: p.house.energy,
            last_interact_rec: crate::api::now(),
        }
    });
    println!("house/mission: {:?} -> level {}", req.ids, res.lv);
    Ok(ok(&res))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deed(id: u32, daily: bool, level: u32, cond: u32, subject: u32, target: u32) -> Deed {
        Deed { id, daily, level, cond, subject, target, reward: Reward { kind: 8, rarity: 3, pra1: 0, pra2: 65 } }
    }

    #[test]
    fn deeds_count_claim_and_raise_the_level() {
        let deeds = vec![
            deed(1, true, 0, DEED_AMBIENCE, 0, 1),
            deed(11, true, 0, DEED_DAILIES, 0, 1),
            deed(1001, false, 0, DEED_MAKE, 2, 1),
            deed(1002, false, 0, DEED_COINS, 0, 200),
            deed(1006, false, 1, DEED_MAKE, 0, 1),
        ];
        let mut p = Player::default();
        // a table maker (type 1) does not count toward "make a chair" (type 2)
        assert!(advance_in(&deeds, &mut p, DEED_MAKE, 1, 1).is_empty());
        assert_eq!(advance_in(&deeds, &mut p, DEED_MAKE, 2, 1), vec![Rec { id: 1001, now_val: 1 }]);
        assert_eq!(advance_in(&deeds, &mut p, DEED_COINS, 0, 500), vec![Rec { id: 1002, now_val: 200 }]);
        // a deed not finished is not claimed; the daily-count deed waits for another daily
        assert_eq!(claim_in(&deeds, &mut p, &[1, 11]).0, Vec::<u32>::new());
        advance_in(&deeds, &mut p, DEED_AMBIENCE, 0, 3);
        assert_eq!(claim_in(&deeds, &mut p, &[1, 11]).0, vec![1, 11]);
        assert_eq!(p.house.coins, 130);
        // claiming the last level 0 deed raises the Cabin to 1; level 1 deeds count from then
        assert_eq!(claim_in(&deeds, &mut p, &[1001]).0, vec![1001]);
        assert_eq!(p.house.lv, 0);
        claim_in(&deeds, &mut p, &[1002]);
        assert_eq!(p.house.lv, 1);
        assert_eq!(advance_in(&deeds, &mut p, DEED_MAKE, 5, 1), vec![Rec { id: 1006, now_val: 1 }]);
    }
}
