//! Exploration (specs/exploration.md): teams sent to an area's room for a few hours, then a
//! report with prizes and area exp. Rooms come from Dispatch_C; the prizes are this server's
//! choice, since no table lists them.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::http::HeaderMap;
use serde::{Deserialize, Serialize};

use crate::accounts::Accounts;
use crate::api::{self, decode, ok};
use crate::pb::{dispatch, model};
use crate::player::{DATA, Player, Players, Reply, empty, player_id};
use crate::tables::Rd;

/// Coins one report gives per room level.
const COINS_PER_LEVEL: u32 = 2000;

/// A Dispatch_C room: `id` is area * 10 + level.
#[derive(Clone, Copy)]
pub struct Room {
    pub level: u32,
    /// area exp needed to reach the next level (0 at the top level)
    pub next_exp: u32,
    /// area exp one report gives
    pub gain_exp: u32,
    /// hours away
    pub hours: u32,
}

static ROOMS: OnceLock<BTreeMap<u32, Room>> = OnceLock::new();

fn rooms() -> &'static BTreeMap<u32, Room> {
    ROOMS.get_or_init(BTreeMap::new)
}

/// Dispatch_C (`GData.LoadDispatchRoomData`): i32 count, then 7-byte rooms (u8 id, u8 level,
/// u16 next level exp, u16 exp gained, u8 hours).
fn read(dir: &Path) -> Result<BTreeMap<u32, Room>, String> {
    let b = std::fs::read(dir.join("Dispatch_C.bytes")).map_err(|e| format!("Dispatch_C: {e}"))?;
    let mut r = Rd { b: &b, p: 0 };
    let mut out = BTreeMap::new();
    for _ in 0..r.i32()? {
        let id = u32::from(r.u8()?);
        let level = u32::from(r.u8()?);
        let next_exp = u32::from(r.u16()?);
        let gain_exp = u32::from(r.u16()?);
        let hours = u32::from(r.u8()?);
        out.insert(id, Room { level, next_exp, gain_exp, hours });
    }
    Ok(out)
}

pub fn load(dir: &Path) {
    let rooms = read(dir).unwrap_or_else(|e| {
        crate::detail!("exploration: not loaded from {} ({e})", dir.display());
        BTreeMap::new()
    });
    crate::detail!("exploration: {} rooms", rooms.len());
    let _ = ROOMS.set(rooms);
}

// ---------------------------------------------------------------------------------------------
// Saved state

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Team {
    pub idx: u32,
    pub room: u32,
    pub start: i64,
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Area {
    pub lv: u32,
    pub exp: u32,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    pub teams: Vec<Team>,
    /// area number (1 to 5) -> level and exp
    pub areas: BTreeMap<u32, Area>,
}

fn secs(room: u32) -> i64 {
    rooms().get(&room).map_or(0, |r| i64::from(r.hours) * 3600)
}

/// An area's level and exp, level 1 when never visited.
fn area(p: &Player, n: u32) -> Area {
    p.exploration.areas.get(&n).copied().unwrap_or(Area { lv: 1, exp: 0 })
}

fn area_pb(p: &Player, n: u32) -> dispatch::DispatchArea {
    let a = area(p, n);
    let bonus = DATA.start.dispatch.get(n as usize - 1);
    dispatch::DispatchArea {
        lv: a.lv,
        exp: a.exp,
        bonus_missions: bonus
            .map(|b| dispatch::dispatch_area::BonusMission {
                missions: vec![dispatch::dispatch_area::Mission { id: b.mission, val: b.val }],
                prize: Some(model::Prize { kind: 4, rarity: 0, pra1: b.item, pra2: b.qty }),
            })
            .into_iter()
            .collect(),
    }
}

/// Exploration as sent at login.
pub fn to_pb(p: &Player) -> dispatch::GetDispatch {
    dispatch::GetDispatch {
        dispatch: p
            .exploration
            .teams
            .iter()
            .map(|t| dispatch::Dispatch { idx: t.idx, room_id: t.room, start_unix: t.start })
            .collect(),
        area: (1..=DATA.start.dispatch.len() as u32).map(|n| area_pb(p, n)).collect(),
    }
}

/// Adds exp to an area, levelling it up by the Dispatch_C rooms.
fn add_exp(p: &mut Player, n: u32, gain: u32) {
    let mut a = area(p, n);
    a.exp += gain;
    while let Some(r) = rooms().get(&(n * 10 + a.lv)) {
        if r.next_exp == 0 || a.exp < r.next_exp || !rooms().contains_key(&(n * 10 + a.lv + 1)) {
            break;
        }
        a.exp -= r.next_exp;
        a.lv += 1;
    }
    p.exploration.areas.insert(n, a);
}

// ---------------------------------------------------------------------------------------------
// Handlers

/// `POST gs/dispatch/`, `NewDispatchRequest{idx, room_id}` -> `NewDispatchResponse`.
pub async fn send(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: dispatch::NewDispatchRequest = decode(&headers, &body)?;
    let now = api::now();
    players.with(id, |p| {
        p.exploration.teams.retain(|t| t.idx != req.idx);
        p.exploration.teams.push(Team { idx: req.idx, room: req.room_id, start: now });
    });
    Ok(ok(&dispatch::NewDispatchResponse {
        dispatch: Some(dispatch::Dispatch { idx: req.idx, room_id: req.room_id, start_unix: now }),
    }))
}

/// `GET gs/dispatch/cancel/{idx}`: calls a team back with nothing.
pub async fn cancel(
    State(acc): State<Accounts>,
    State(players): State<Players>,
    headers: HeaderMap,
    UrlPath(idx): UrlPath<u32>,
) -> Reply {
    let id = player_id(&acc, &headers)?;
    players.with(id, |p| p.exploration.teams.retain(|t| t.idx != idx));
    Ok(empty())
}

/// `POST gs/dispatch/reports`, `DispatchReportRequest{idx, force}` -> `DispatchReportResponse`:
/// the team in slot `idx` comes back (early only with `force`) with coins, the area's bonus prize
/// and area exp.
pub async fn report(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: dispatch::DispatchReportRequest = decode(&headers, &body)?;
    let now = api::now();
    let res = players.with(id, |p| {
        let Some(i) = p.exploration.teams.iter().position(|t| t.idx == req.idx) else {
            return dispatch::DispatchReportResponse::default();
        };
        let team = p.exploration.teams[i].clone();
        if !req.force && now < team.start + secs(team.room) {
            return dispatch::DispatchReportResponse::default();
        }
        p.exploration.teams.remove(i);
        let n = team.room / 10;
        let room = rooms().get(&team.room).copied().unwrap_or(Room { level: 1, next_exp: 0, gain_exp: 0, hours: 0 });
        let coins = model::Prize { kind: 1, rarity: 0, pra1: 0, pra2: COINS_PER_LEVEL * room.level };
        p.give(&coins);
        let bonus = area_pb(p, n).bonus_missions.into_iter().next().and_then(|b| b.prize);
        if let Some(b) = &bonus {
            p.give(b);
        }
        add_exp(p, n, room.gain_exp);
        dispatch::DispatchReportResponse {
            reports: vec![dispatch::dispatch_report_response::Report { event: 1, prize: Some(coins), bonus: false }],
            bonus_prize: bonus,
            gamept_free: p.gamept_free,
            gamept_paid: p.gamept_paid,
            prizes: vec![coins],
            area: Some(area_pb(p, n)),
            gain_exp: room.gain_exp,
            mission_times: 1,
        }
    });
    Ok(ok(&res))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unvisited_areas_start_at_level_one() {
        let p = Player::default();
        assert_eq!(area(&p, 3).lv, 1);
        assert_eq!(area(&p, 3).exp, 0);
    }
}
