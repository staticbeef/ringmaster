//! The First Purchase Gift (specs/shop.md section 10): a purchase made while a gift is open starts
//! it, and its days are claimed one per game day with `game/bonus/paylogin`.

use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};

use crate::accounts::Accounts;
use crate::api::{self, decode, fail, ok};
use crate::pb::{bonus, model};
use crate::player::{Player, Players, Reply, player_id};
use crate::tables::Rd;

/// A FirstPayGift_C row: gift `id` (`eventID`), its `sn` (`snID`), open from `start` to `end`, and
/// the rewards of each day.
pub struct Gift {
    pub id: u32,
    pub sn: u32,
    pub start: i64,
    pub end: i64,
    pub days: Vec<Vec<model::Prize>>,
}

/// A started gift in the save (`PayLoginBonus`): `start` is the game day it began at, `day` the
/// days claimed.
#[derive(Clone, Copy, Default, Serialize, Deserialize, PartialEq, Debug)]
#[serde(default)]
pub struct Rec {
    pub id: u32,
    pub sn: u32,
    pub start: i64,
    pub day: u32,
}

static GIFTS: OnceLock<Vec<Gift>> = OnceLock::new();

fn gifts() -> &'static [Gift] {
    GIFTS.get().map(|g| g.as_slice()).unwrap_or(&[])
}

/// FirstPayGift_C (`GData.LoadFirstPayGiftData`), until the data ends: i32 > 0, then u16 id, u8 sn,
/// u8 sort, u16 banner, u8 date format, start and end dates, i32 day count, and per day two items
/// (u8 kind, u8 rarity, i32 pra1, i32 pra2).
fn read(b: &[u8]) -> Result<Vec<Gift>, String> {
    let mut r = Rd { b, p: 0 };
    let mut out = Vec::new();
    while r.more()? {
        let id = r.u16()? as u32;
        let sn = r.u8()? as u32;
        r.take(1 + 2 + 1)?;
        let (start, end) = (r.date()?, r.date()?);
        let mut days = Vec::new();
        for _ in 0..r.i32()? {
            let mut day = Vec::new();
            for _ in 0..2 {
                let (kind, rarity, pra1, pra2) = (r.u8()?, r.u8()?, r.i32()? as u32, r.i32()? as u32);
                if kind > 0 && pra2 > 0 {
                    day.push(model::Prize { kind, rarity, pra1, pra2 });
                }
            }
            days.push(day);
        }
        out.push(Gift { id, sn, start, end, days });
    }
    Ok(out)
}

pub fn load(dir: &Path) {
    match std::fs::read(dir.join("FirstPayGift_C.bytes")).map_err(|e| e.to_string()).and_then(|b| read(&b)) {
        Ok(g) => {
            let now = api::now();
            let open: Vec<u32> = g.iter().filter(|x| x.start <= now && now < x.end).map(|x| x.id).collect();
            crate::detail!("first purchase gifts: {} in the table, open now: {open:?}", g.len());
            let _ = GIFTS.set(g);
        }
        Err(e) => crate::detail!("first purchase gifts: not loaded ({e})"),
    }
}

/// The client's key for a gift (`GData.GetKey`).
fn key(id: u32, sn: u32) -> u32 {
    id * 1000 + sn
}

/// Starts every gift open at `now` that the player has not started yet. Called on each purchase.
pub fn start(p: &mut Player, now: i64) {
    start_in(p, gifts(), now);
}

fn start_in(p: &mut Player, table: &[Gift], now: i64) {
    let day_start = crate::player::today_start(now);
    for g in table.iter().filter(|g| g.start <= now && now < g.end) {
        p.pay_login
            .entry(key(g.id, g.sn))
            .or_insert(Rec { id: g.id, sn: g.sn, start: day_start, day: 0 });
    }
}

fn to_pb(r: &Rec) -> bonus::PayLoginBonus {
    bonus::PayLoginBonus { id: r.id, sn: r.sn, start_unix: r.start, day: r.day }
}

/// Every started gift, for the login save and the purchase reply.
pub fn recs(p: &Player) -> Vec<bonus::PayLoginBonus> {
    p.pay_login.values().map(to_pb).collect()
}

/// Claims the next day of gift `id`, as `GData.CanPlayerFirstPayGiftReward` allows it: a day not
/// claimed yet, and no more days than have passed since the gift's start (day 0 at once, day 1 the
/// next game day, ...). Gives and returns that day's rewards.
fn claim_in(p: &mut Player, table: &[Gift], id: u32, now: i64) -> Result<(Rec, Vec<model::Prize>), &'static str> {
    let (k, rec) = p.pay_login.iter().find(|(_, r)| r.id == id).map(|(&k, &r)| (k, r)).ok_or("gift not started")?;
    let gift = table.iter().find(|g| key(g.id, g.sn) == k).ok_or("gift not in the table")?;
    // `GData.AcrossDay`: whole 24-hour steps since the start, which is a day start, so whole game days
    let passed = (now - rec.start).div_euclid(86400);
    if rec.day as usize >= gift.days.len() {
        return Err("every day already claimed");
    }
    if i64::from(rec.day) > passed {
        return Err("not yet");
    }
    let prizes = gift.days[rec.day as usize].clone();
    for z in &prizes {
        p.give(z);
    }
    let rec = Rec { day: rec.day + 1, ..rec };
    p.pay_login.insert(k, rec);
    Ok((rec, prizes))
}

/// `POST gs/game/bonus/paylogin`, `GetPayloginBonusRequest{id}` -> `GetPayloginBonusResponse`. The
/// client adds the prizes itself and keeps the returned record.
pub async fn claim(
    State(acc): State<Accounts>,
    State(players): State<Players>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: bonus::GetPayloginBonusRequest = decode(&headers, &body)?;
    let res = players.with(id, |p| claim_in(p, gifts(), req.id, api::now()));
    match res {
        Ok((rec, prizes)) => {
            Ok(ok(&bonus::GetPayloginBonusResponse { pay_login_bonus: Some(to_pb(&rec)), prizes }))
        }
        Err(why) => {
            println!("paylogin {}: {why}", req.id);
            Err(fail(StatusCode::BAD_REQUEST, why))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prize(pra1: u32, pra2: u32) -> model::Prize {
        model::Prize { kind: 4, rarity: 3, pra1, pra2 }
    }

    fn table() -> Vec<Gift> {
        vec![
            Gift { id: 1, sn: 1, start: 0, end: i64::MAX, days: vec![vec![prize(25002, 5)], vec![prize(27002, 1)], vec![prize(22002, 50)]] },
            Gift { id: 2, sn: 2, start: 0, end: 1000, days: vec![vec![prize(22004, 1)]] },
        ]
    }

    #[test]
    fn a_purchase_starts_open_gifts_once() {
        let mut p = Player::default();
        let now = 1_800_000_000;
        start_in(&mut p, &table(), now);
        assert_eq!(p.pay_login.keys().copied().collect::<Vec<_>>(), vec![1001]);
        let rec = p.pay_login[&1001];
        assert_eq!(rec.start, crate::player::today_start(now));
        assert!(rec.start <= now && now - rec.start < 86400);
        p.pay_login.get_mut(&1001).unwrap().day = 2;
        start_in(&mut p, &table(), now + 5 * 86400);
        assert_eq!(p.pay_login[&1001].day, 2);
    }

    #[test]
    fn one_day_is_claimed_per_game_day() {
        let mut p = Player::default();
        let now = 1_800_000_000;
        start_in(&mut p, &table(), now);
        let (rec, prizes) = claim_in(&mut p, &table(), 1, now).unwrap();
        assert_eq!((rec.day, prizes[0].pra1), (1, 25002));
        assert_eq!(p.items.get(&25002), Some(&5));
        assert_eq!(claim_in(&mut p, &table(), 1, now), Err("not yet"));
        let next = p.pay_login[&1001].start + 86400;
        assert_eq!(claim_in(&mut p, &table(), 1, next).unwrap().0.day, 2);
        assert_eq!(claim_in(&mut p, &table(), 1, next + 86400).unwrap().0.day, 3);
        assert_eq!(claim_in(&mut p, &table(), 1, next + 9 * 86400), Err("every day already claimed"));
        assert_eq!(claim_in(&mut p, &table(), 2, now), Err("gift not started"));
    }

    #[test]
    fn reads_the_game_table() {
        let Ok(b) = std::fs::read("../local/tables/FirstPayGift_C.bytes") else { return };
        let g = read(&b).unwrap();
        assert_eq!(g.len(), 12);
        assert_eq!((g[0].id, g[0].sn, g[0].days.len()), (1, 1, 3));
        assert_eq!(g[0].days[0], vec![prize(25002, 5), model::Prize { kind: 4, rarity: 4, pra1: 25003, pra2: 3 }]);
        assert!(g[0].end > 4_000_000_000);
    }
}
