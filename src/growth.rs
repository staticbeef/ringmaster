//! Ally growth (specs/growth.md): level up with exp potions, potential, Intimacy rooms, outfits
//! and the hot flag, plus the small profile settings (home scene, background, music, intro,
//! name card).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};

use crate::accounts::Accounts;
use crate::api::{decode, fail, ok};
use crate::pb::{character, model, save};
use crate::player::{Player, Players, Reply, empty, player_id};
use crate::tables::Rd;

/// Item_C type of exp potions (parm1 = exp) and of Intimacy gifts (parm1 = points).
pub const EXP_POTION: u32 = 11;
pub const GIFT: u32 = 12;
/// Intimacy points that fill a room, by rarity (R, SR, SSR) and rooms already finished
/// (`GConst.FEMDOM_EXP_MAX`, read as `[rarity - 1, femdom_lv]` by `TPlayerChar.GetFemdomExpMax`).
const ROOM_POINTS: [[u32; 5]; 3] = [
    [8000, 15000, 30500, 30500, 46000],
    [16000, 32000, 64000, 64000, 96000],
    [18000, 36000, 71000, 106000, 177000],
];

/// The gift the client gives without spending Intimacy energy (`GConst.FEMDOM_ITEM_SPECIAL`).
const FREE_GIFT: u32 = 35403;

/// Points that fill the next room of an ally with `finished` rooms done.
pub fn room_points(char_id: u32, finished: u32) -> u32 {
    let rarity = crate::gacha::rarity(char_id);
    ROOM_POINTS.get(rarity.wrapping_sub(1)).map_or(0, |row| row[(finished as usize).min(4)])
}

pub struct Growth {
    /// item id -> (type, parm1)
    pub items: BTreeMap<u32, (u32, u32)>,
    /// ally level -> (exp to the next level, coin rate: coins = exp x rate / 10)
    pub levels: BTreeMap<u32, (u32, u32)>,
    /// player level -> (exp to the next level, energy cap, Intimacy energy cap), from LvUp
    pub player_levels: BTreeMap<u32, (u32, u32, u32)>,
}

static GROWTH: OnceLock<Option<Growth>> = OnceLock::new();

pub fn get() -> Option<&'static Growth> {
    GROWTH.get().and_then(Option::as_ref)
}

pub fn load(dir: &Path) {
    let g = match read(dir) {
        Ok(g) => {
            crate::detail!(
                "growth: {} items, {} ally levels, {} player levels",
                g.items.len(),
                g.levels.len(),
                g.player_levels.len()
            );
            Some(g)
        }
        Err(e) => {
            crate::detail!("growth: not loaded from {} ({e})", dir.display());
            None
        }
    };
    let _ = GROWTH.set(g);
}

/// Item_C: i32 count, 40-byte records (u16 id, u16 picture, u8 rarity, u8 type, u16 parm1, ...).
/// NPCLvUp: i32 count, 6-byte records (u8 level, u32 exp to next, u8 coin rate).
fn read(dir: &Path) -> Result<Growth, String> {
    let b = std::fs::read(dir.join("Item_C.bytes")).map_err(|e| format!("Item_C: {e}"))?;
    let mut r = Rd { b: &b, p: 0 };
    let mut items = BTreeMap::new();
    for _ in 0..r.i32()? {
        let id = r.u16()?;
        r.u16()?;
        r.u8()?;
        let kind = r.u8()?;
        let parm1 = r.u16()?;
        r.take(40 - 8)?;
        items.insert(id, (kind, parm1));
    }
    let b = std::fs::read(dir.join("NPCLvUp.bytes")).map_err(|e| format!("NPCLvUp: {e}"))?;
    let mut r = Rd { b: &b, p: 0 };
    let mut levels = BTreeMap::new();
    for _ in 0..r.i32()? {
        let lv = r.u8()?;
        let need = r.u32()?;
        let rate = r.u8()?;
        levels.insert(lv, (need, rate));
    }
    // LvUp (GData.LoadLvUpData): i32 count, 17-byte records: u16 level, u32 exp to next, u16 energy
    // cap, u16 Intimacy energy cap, u16 and u16 subscription bonuses, u8 Workshop, u8 Exploration,
    // u8 hire slots.
    let b = std::fs::read(dir.join("LvUp.bytes")).map_err(|e| format!("LvUp: {e}"))?;
    let mut r = Rd { b: &b, p: 0 };
    let mut player_levels = BTreeMap::new();
    for _ in 0..r.i32()? {
        let lv = r.u16()?;
        let need = r.u32()?;
        let energy = r.u16()?;
        let femdom = r.u16()?;
        r.take(2 + 2 + 1 + 1 + 1)?;
        player_levels.insert(lv, (need, energy, femdom));
    }
    Ok(Growth { items, levels, player_levels })
}

/// Highest star rank of an ally: one past the last rank-up step in RankUp.
fn max_rank(id: u32) -> Option<u32> {
    crate::tables::get()?.rankup.range((id, 0)..=(id, u32::MAX)).map(|(&(_, from), _)| from + 1).max()
}

/// The highest potential level and its flags (12 tiers on the screen, 6 nodes each).
pub const POTENTIAL_MAX: u32 = 12;
pub const POTENTIAL_FLAGS: u32 = 0x3f;

/// Raises the player to the top level and every owned ally to the top level, star rank and
/// potential, at login. Only ever raises.
pub fn max_team(p: &mut Player) {
    let Some(g) = get() else { return };
    if let Some(&top) = g.player_levels.keys().next_back() {
        if p.lv < top {
            p.lv = top;
            p.exp = 0;
        }
    }
    let ally_top = g.levels.keys().next_back().copied().unwrap_or(1).min(p.lv);
    for (&id, c) in p.chars.iter_mut() {
        if c.lv < ally_top {
            c.lv = ally_top;
            c.exp = 0;
        }
        if let Some(r) = max_rank(id) {
            c.rank = c.rank.max(r);
        }
        if c.potential_lv < POTENTIAL_MAX {
            c.potential_lv = POTENTIAL_MAX;
            c.potential_flag = POTENTIAL_FLAGS;
        }
    }
}

/// Items of one Item_C type (for keeping them stocked).
pub fn items_of(kind: u32) -> Vec<u32> {
    get().map_or_else(Vec::new, |g| g.items.iter().filter(|(_, v)| v.0 == kind).map(|(&id, _)| id).collect())
}

fn parm(id: u32, kind: u32) -> u32 {
    get().and_then(|g| g.items.get(&id)).filter(|v| v.0 == kind).map_or(0, |v| v.1)
}

/// Adds exp to an ally: levels up while the exp covers the next level, up to `cap` (the player's
/// level, as the client shows). Returns the coins it costs.
pub fn add_exp(c: &mut crate::player::Char, mut exp: u32, cap: u32) -> u32 {
    let Some(g) = get() else { return 0 };
    let mut coins = 0u64;
    while exp > 0 && c.lv < cap {
        let Some(&(need, rate)) = g.levels.get(&c.lv) else { break };
        let step = exp.min(need.saturating_sub(c.exp));
        coins += u64::from(step) * u64::from(rate) / 10;
        c.exp += step;
        exp -= step;
        if c.exp >= need {
            c.lv += 1;
            c.exp = 0;
        }
    }
    if c.lv >= cap {
        c.exp = 0;
    }
    coins.min(u64::from(u32::MAX)) as u32
}

fn last_items(p: &Player, used: &[model::Item]) -> Vec<model::Item> {
    used.iter().map(|i| model::Item { id: i.id, qty: p.items.get(&i.id).copied().unwrap_or(0), ..Default::default() }).collect()
}

fn not_owned() -> axum::response::Response {
    fail(StatusCode::BAD_REQUEST, "character not owned")
}

/// `POST gs/char/enhance`, `EnhanceRequest{id, use_items}` -> `EnhanceResponse`. Potions are not
/// taken (they are kept full); the coins are.
pub async fn enhance(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: character::EnhanceRequest = decode(&headers, &body)?;
    players.with(id, |p| {
        let cap = p.lv;
        let exp: u32 = req.use_items.iter().map(|i| parm(i.id, EXP_POTION).saturating_mul(i.qty)).sum();
        let c = p.chars.get_mut(&req.id).ok_or_else(not_owned)?;
        let coins = add_exp(c, exp, cap);
        let (lv, cexp) = (c.lv, c.exp);
        p.money = (p.money - i64::from(coins)).max(0);
        Ok(ok(&character::EnhanceResponse { lv, exp: cexp, last_money: p.money, last_items: last_items(p, &req.use_items) }))
    })
}

/// `POST gs/char/potential`, `PotentialRequest{id, level, idx}` -> `PotentialResponse`. Each tier
/// has nodes 0..6; `idx` are the nodes unlocked now. A higher `level` starts that tier.
pub async fn potential(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: character::PotentialRequest = decode(&headers, &body)?;
    println!("char/potential: {} level {} idx {:?}", req.id, req.level, req.idx);
    players.with(id, |p| {
        let c = p.chars.get_mut(&req.id).ok_or_else(not_owned)?;
        if req.level != c.potential_lv {
            c.potential_lv = req.level;
            c.potential_flag = 0;
        }
        for &i in req.idx.iter().filter(|&&i| i < 32) {
            c.potential_flag |= 1 << i;
        }
        let res = character::PotentialResponse {
            potential_lv: c.potential_lv,
            potential_flag: c.potential_flag,
            last_money: p.money,
            last_items: vec![],
        };
        Ok(ok(&res))
    })
}

/// `POST gs/char/femdom`, `FemdomRequest{id, room_idx, use_items}` -> `FemdomResponse`: gifts add
/// their points to room `room_idx` (counted from 1). `femdom_lv` is the number of rooms finished
/// (the starting ally has 1), so a full room raises it to that room and the points start over.
pub async fn femdom(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: character::FemdomRequest = decode(&headers, &body)?;
    println!("char/femdom: {} room {} items {:?}", req.id, req.room_idx, req.use_items.iter().map(|i| (i.id, i.qty)).collect::<Vec<_>>());
    players.with(id, |p| {
        let points: u32 = req.use_items.iter().map(|i| parm(i.id, GIFT).saturating_mul(i.qty)).sum();
        // each gift but the free one takes one Intimacy energy
        let spent: u32 = req.use_items.iter().filter(|i| i.id != FREE_GIFT).map(|i| i.qty).sum();
        let c = p.chars.get_mut(&req.id).ok_or_else(not_owned)?;
        if req.room_idx > c.femdom_lv {
            let full = room_points(req.id, c.femdom_lv);
            c.femdom_exp = (c.femdom_exp + points).min(full);
            if c.femdom_exp >= full {
                c.femdom_lv = req.room_idx;
                c.femdom_exp = 0;
            }
        }
        let (femdom_lv, femdom_exp) = (c.femdom_lv, c.femdom_exp);
        p.spend_femdom(spent, crate::api::now());
        let res = character::FemdomResponse {
            code: 0,
            femdom_lv,
            femdom_exp,
            last_femdom_pt: p.now_femdom,
            last_femdom_rec: p.last_femdom_rec,
            last_items: last_items(p, &req.use_items),
        };
        Ok(ok(&res))
    })
}

/// `POST gs/char/femdom_unlock`, `FemdomUnlockRequest{id, room_idx, force_unlock}` ->
/// `FemdomUnlockResponse`: opens a room early with its key. Nothing is taken. The client reads an
/// open room as bit (room - 1) of the ally's flag byte (`TPlayerChar.IsFemdomUnlock`; bit 5 is
/// the hot flag), so that bit is set and goes out at login.
pub async fn femdom_unlock(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: character::FemdomUnlockRequest = decode(&headers, &body)?;
    println!("char/femdom_unlock: {} room {} force {}", req.id, req.room_idx, req.force_unlock);
    players.with(id, |p| {
        let c = p.chars.get_mut(&req.id).ok_or_else(not_owned)?;
        c.flag |= 1 << req.room_idx.saturating_sub(1).min(4);
        Ok(ok(&character::FemdomUnlockResponse { last_items: vec![] }))
    })
}

/// `POST gs/char/femdom_cg`, `FemdomCGRequest{id, room_idx}` -> `FemdomCGResponse`.
pub async fn femdom_cg(State(acc): State<Accounts>, headers: HeaderMap, body: Bytes) -> Reply {
    player_id(&acc, &headers)?;
    let req: character::FemdomCgRequest = decode(&headers, &body)?;
    println!("char/femdom_cg: {} room {}", req.id, req.room_idx);
    Ok(ok(&character::FemdomCgResponse { id: req.id, room_idx: req.room_idx, code: 0 }))
}

/// `POST gs/char/style`, `StyleRequest{id, style}`: the ally's outfit.
pub async fn style(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: character::StyleRequest = decode(&headers, &body)?;
    players.with(id, |p| {
        if let Some(c) = p.chars.get_mut(&req.id) {
            c.style = req.style;
        }
    });
    Ok(empty())
}

/// `POST gs/char/hotflag`, `HotFlagRequest{infos: {id, flag}}`: the allies' flags as the client
/// now has them.
pub async fn hot_flag(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: character::HotFlagRequest = decode(&headers, &body)?;
    println!("char/hotflag: {:?}", req.infos.iter().map(|i| (i.id, i.flag)).collect::<Vec<_>>());
    players.with(id, |p| {
        for i in &req.infos {
            if let Some(c) = p.chars.get_mut(&i.id) {
                c.flag = i.flag;
            }
        }
    });
    Ok(empty())
}

macro_rules! setting {
    ($name:ident, $msg:ty, |$p:ident, $req:ident| $body:expr) => {
        pub async fn $name(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
            let id = player_id(&acc, &headers)?;
            let $req: $msg = decode(&headers, &body)?;
            players.with(id, |$p| $body);
            Ok(empty())
        }
    };
}

// `POST gs/game/homeed`, `game/bg`, `game/bgm`, `game/intro`, `game/namecard`.
setting!(home_ed, save::SetHomeEd, |p, req| p.home_ed_id = req.home_ed_id);
setting!(background, save::SetBackground, |p, req| p.background = req.bg_id);
setting!(bgm, save::SetBgm, |p, req| p.bgm = req.bgm_id);
setting!(intro, save::SetIntro, |p, req| p.intro = req.intro);
setting!(name_card, save::SetNameCard, |p, req| {
    p.card_bg = req.card_bg;
    p.card_frame = req.card_frame;
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exp_levels_up_to_the_cap() {
        let mut levels = BTreeMap::new();
        levels.insert(1, (100, 10));
        levels.insert(2, (120, 10));
        levels.insert(3, (150, 11));
        let _ = GROWTH.set(Some(Growth { items: BTreeMap::new(), levels, player_levels: BTreeMap::new() }));
        let mut c = crate::player::Char { lv: 1, ..Default::default() };
        assert_eq!(add_exp(&mut c, 150, 5), 150);
        assert_eq!((c.lv, c.exp), (2, 50));
        // capped at level 3: the rest is dropped
        add_exp(&mut c, 1000, 3);
        assert_eq!((c.lv, c.exp), (3, 0));
    }

    #[test]
    fn rooms_fill_by_rarity_and_room() {
        // Kuya (12008, SR) shows a 100-point gift as 0.63% of his first room
        assert_eq!(room_points(12008, 0), 16000);
        assert_eq!(room_points(11001, 1), 15000);
        assert_eq!(room_points(13001, 9), 177000);
        assert_eq!(room_points(10001, 0), 0);
    }

    #[test]
    fn gifts_take_intimacy_energy_back_in_ten_minutes() {
        let mut p = Player { now_femdom: 30, ..Default::default() };
        let cap = p.femdom_cap();
        p.now_femdom = cap;
        p.spend_femdom(2, 1000);
        assert_eq!((p.now_femdom, p.last_femdom_rec), (cap - 2, 1000));
        p.refresh(1000 + 650);
        assert_eq!((p.now_femdom, p.last_femdom_rec), (cap - 1, 1600));
        p.refresh(1000 + 1200);
        assert_eq!((p.now_femdom, p.last_femdom_rec), (cap, 0));
    }
}
