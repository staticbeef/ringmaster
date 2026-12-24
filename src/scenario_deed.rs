//! Scenario deeds (specs/deeds.md section 6): the "Limited Quests" of a card event's screen
//! (`UI_ScenarioMission`), daily and event deeds from ScenarioMission_C. They are sent in
//! `MissionResponse.scenario` and in the replies that change them (`scenario_missions` of
//! `stage/over` and `mall/store`), and claimed with `mission/scenario/clear`.
//!
//! The client works out most values itself (`GMissionMgr.GetSpecialMissionNowVal`: board points,
//! chats unlocked, card ranks, card draws, stages cleared). The server keeps the rest: login days
//! (201), energy used (204), the event currency spent (223), minigame plays (510, the catch game,
//! subject its own event 144) and board points finished (512).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::HeaderMap;

use crate::accounts::Accounts;
use crate::api::{decode, ok};
use crate::pb::{mission, model};
use crate::player::{Player, Players, Reply, player_id};
use crate::tables::{Rd, Reward};

pub const LOGIN_DAYS: u32 = 201;
pub const ENERGY_USED: u32 = 204;
pub const ITEM_SPENT: u32 = 223;
/// catch games played (`LittleGameCount`), subject the catch game's event (144 for board 143)
pub const MINIGAME_PLAYS: u32 = 510;
/// Heart Shadows done on the event's board (`DoChessBoardCount`): points finished
pub const BOARD_PLAYS: u32 = 512;

pub struct Deed {
    pub id: u32,
    pub event: u32,
    /// mission kind 1; kind 2 deeds last the whole event
    pub daily: bool,
    /// a deed that must be claimed first, 0 for none
    pub pre: u32,
    pub cond: u32,
    pub subject: u32,
    pub target: u32,
    pub rewards: Vec<Reward>,
}

static DEEDS: OnceLock<BTreeMap<u32, Deed>> = OnceLock::new();

fn deeds() -> &'static BTreeMap<u32, Deed> {
    DEEDS.get_or_init(BTreeMap::new)
}

pub fn load(dir: &Path) {
    let d = match read(dir) {
        Ok(d) => {
            let events: BTreeSet<u32> = d.values().map(|x| x.event).collect();
            crate::detail!("scenario deeds: {} for events {events:?}", d.len());
            d
        }
        Err(e) => {
            crate::detail!("scenario deeds: not loaded ({e})");
            BTreeMap::new()
        }
    };
    let _ = DEEDS.set(d);
}

/// ScenarioMission_C (`GData.LoadScenarioMissionData`): i32 count, then 48-byte deeds: u16 id,
/// u8 sort, u16 event, u8 kind (1 daily, 2 event), u16 previous deed, u16 condition kind, u32
/// subject, u32 target, three 10-byte rewards (u8 kind, u8 rarity, u32 pra1, u32 pra2).
fn read(dir: &Path) -> Result<BTreeMap<u32, Deed>, String> {
    let b = std::fs::read(dir.join("ScenarioMission_C.bytes")).map_err(|e| format!("ScenarioMission_C: {e}"))?;
    let mut r = Rd { b: &b, p: 0 };
    let mut out = BTreeMap::new();
    for _ in 0..r.i32()? {
        let id = r.u16()?.into();
        r.u8()?;
        let event = r.u16()?.into();
        let daily = r.u8()? == 1;
        let pre = r.u16()?.into();
        let cond = r.u16()?.into();
        let (subject, target) = (r.u32()?, r.u32()?);
        let mut rewards = vec![];
        for _ in 0..3 {
            let w = crate::alchemy::reward(&mut r)?;
            if w.kind != 0 {
                rewards.push(w);
            }
        }
        out.insert(id, Deed { id, event, daily, pre, cond, subject, target, rewards });
    }
    Ok(out)
}

/// The deeds open now: those of running events, with the time they close (the next daily reset
/// for daily deeds, the event's end otherwise).
fn open(p: &Player, now: i64) -> Vec<(&'static Deed, i64)> {
    let events = crate::event::events();
    deeds()
        .values()
        .filter_map(|d| {
            let e = events.get(&d.event).filter(|e| e.start <= now && now < e.end)?;
            Some((d, if d.daily { p.daily_end } else { e.end }))
        })
        .collect()
}

fn rec(p: &Player, d: &Deed, end: i64) -> mission::EventMissionRec {
    mission::EventMissionRec { id: d.id, val: p.scenario_vals.get(&d.id).copied().unwrap_or(0), endunix: end, sn: 0 }
}

/// The open deeds' records, for replies that may have changed them.
pub fn recs(p: &Player) -> Vec<mission::EventMissionRec> {
    open(p, crate::api::now()).into_iter().map(|(d, end)| rec(p, d, end)).collect()
}

/// `MissionResponse.scenario`. Claimed deeds are bits: deed id - 1, 32 to a group, lowest bit
/// first (`GMissionMgr.SetScenarioMissionClearMark` shares the Cabin deeds' code);
/// `clear_count` counts the claimed deeds of the group.
pub fn save(p: &Player) -> mission::ScanarioMissionSave {
    save_at(p, crate::api::now())
}

fn save_at(p: &Player, now: i64) -> mission::ScanarioMissionSave {
    let open = open(p, now);
    let part = |daily: bool| {
        let mut flags: BTreeMap<u32, u32> = BTreeMap::new();
        let mut count = 0;
        for &id in &p.scenario_claimed {
            if deeds().get(&id).is_some_and(|d| d.daily == daily) && id > 0 {
                *flags.entry((id - 1) / 32).or_default() |= 1 << ((id - 1) % 32);
                count += 1;
            }
        }
        mission::ScenarioMissionRec {
            recs: open.iter().filter(|(d, _)| d.daily == daily).map(|&(d, end)| rec(p, d, end)).collect(),
            flags: flags.into_iter().map(|(grp_idx, flag_val)| mission::scenario_mission_rec::Flag { grp_idx, flag_val }).collect(),
            clear_count: count,
        }
    };
    mission::ScanarioMissionSave { daily: Some(part(true)), event: Some(part(false)) }
}

/// Adds `n` (up to the deed's target) to every open, unclaimed deed of condition `cond` about `subject` (or about anything).
pub fn count(p: &mut Player, cond: u32, subject: u32, n: u32) {
    for (d, _) in open(p, crate::api::now()) {
        if d.cond == cond && (d.subject == 0 || d.subject == subject) && !p.scenario_claimed.contains(&d.id) {
            // no more than the deed asks for
            let v = p.scenario_vals.entry(d.id).or_default();
            *v = v.saturating_add(n).min(d.target.max(1));
        }
    }
}

/// At login: the daily login deeds count today.
pub fn login(p: &mut Player) {
    for (d, _) in open(p, crate::api::now()) {
        if d.cond == LOGIN_DAYS && d.daily {
            p.scenario_vals.entry(d.id).or_insert(1);
        }
    }
}

/// At the daily reset: the daily deeds start over.
pub fn new_day(p: &mut Player) {
    let daily = |id: &u32| deeds().get(id).is_some_and(|d| d.daily);
    p.scenario_vals.retain(|id, _| !daily(id));
    p.scenario_claimed.retain(|id| !daily(id));
}

/// For a rerun: forgets the event's deeds. Returns how many had progress or a claim.
pub fn forget(p: &mut Player, event: u32) -> usize {
    let ids: Vec<u32> = deeds().values().filter(|d| d.event == event).map(|d| d.id).collect();
    ids.iter().filter(|id| p.scenario_vals.remove(id).is_some() | p.scenario_claimed.remove(id)).count()
}

/// The event currency a store good cost (the shop takes nothing, but the deed counts the price).
pub fn bought(p: &mut Player, cost: &Reward, times: u32) {
    if cost.kind == 4 && cost.pra2 > 0 {
        count(p, ITEM_SPENT, cost.pra1, cost.pra2.saturating_mul(times.max(1)));
    }
}

/// `POST gs/mission/scenario/clear`, `MissionClearRequest{ids}` ->
/// `MissionClearResponse{ids, prizes, newmissions}` (`CustomProtocol.SendClearScenarioMission`,
/// one deed or "Claim all"). Each open deed pays once, after its previous deed; the client checks
/// progress before asking, as for the other deeds.
pub async fn clear(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: mission::MissionClearRequest = decode(&headers, &body)?;
    let res = players.with(id, |p| claim(p, &req.ids, crate::api::now()));
    println!("mission/scenario/clear: {:?} -> {:?}", req.ids, res.ids);
    Ok(ok(&res))
}

fn claim(p: &mut Player, ids: &[u32], now: i64) -> mission::MissionClearResponse {
    let open: BTreeSet<u32> = open(p, now).iter().map(|(d, _)| d.id).collect();
    let mut done = vec![];
    let mut prizes = vec![];
    for &id in ids {
        let Some(d) = deeds().get(&id) else { continue };
        if !open.contains(&id) || p.scenario_claimed.contains(&id) || (d.pre > 0 && !p.scenario_claimed.contains(&d.pre)) {
            continue;
        }
        p.scenario_claimed.insert(id);
        for w in &d.rewards {
            let z = model::Prize { kind: w.kind, rarity: w.rarity, pra1: w.pra1, pra2: w.pra2 };
            p.give(&z);
            prizes.push(z);
        }
        done.push(id);
    }
    mission::MissionClearResponse { ids: done, prizes, newmissions: recs(p), code: 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scenario_deeds_of_event_143() {
        let dir = Path::new("../local/tables");
        if !dir.join("ScenarioMission_C.bytes").exists() || !dir.join("Event_C.bytes").exists() {
            return;
        }
        load(dir);
        crate::event::load(dir, Path::new("no-reruns.json"));
        // the event table is loaded once per test run; another test may have filled it first
        let Some(e) = crate::event::events().get(&143) else { return };
        let now = e.start + 3600;
        let mine: Vec<&Deed> = deeds().values().filter(|d| d.event == 143).collect();
        assert_eq!(mine.len(), 36);
        assert_eq!(mine.iter().filter(|d| d.daily).count(), 4);
        let d288 = &deeds()[&288];
        assert_eq!((d288.pre, d288.cond, d288.subject, d288.target), (287, 221, 8, 3));
        let mut p = Player::default();
        p.daily_end = now + 100;
        assert_eq!(open(&p, now).len(), 36);
        assert!(open(&p, e.end).is_empty(), "closed at the event's end");
        // 288 needs 287 first; 253 pays 5 event points and 100 of item 50084
        let r = claim(&mut p, &[288, 253], now);
        assert_eq!(r.ids, vec![253]);
        assert_eq!(p.event_points.get(&143), Some(&5));
        assert!(claim(&mut p, &[253], now).ids.is_empty(), "once");
        // deed 253 is bit 252: group 7, bit 28
        let s = save_at(&p, now);
        let daily = s.daily.unwrap();
        assert_eq!((daily.flags[0].grp_idx, daily.flags[0].flag_val, daily.clear_count), (7, 1 << 28, 1));
        assert_eq!(daily.recs.len(), 4);
        new_day(&mut p);
        assert!(p.scenario_claimed.is_empty());
    }
}
