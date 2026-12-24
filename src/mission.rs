//! Deeds (specs/deeds.md): the Mission table, progress the client reports, claimed flags and
//! claims.
//!
//! The client works deed progress out itself and reports each new value (`mission/setvalue`, and
//! `missionrecs` in stage and contract calls); the server keeps the values and hands out rewards.

use std::collections::BTreeMap;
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

pub struct Deed {
    pub reward: Reward,
    /// an event deed's event (Event_C id); 0 for the others
    pub serial: u32,
    /// open from `start` to `end` (0, 0 = always)
    pub start: i64,
    pub end: i64,
}

static DEEDS: OnceLock<BTreeMap<u32, Deed>> = OnceLock::new();

pub fn deeds() -> &'static BTreeMap<u32, Deed> {
    DEEDS.get_or_init(BTreeMap::new)
}

/// The deeds if Mission was loaded, without fixing an empty table in place (for tests).
pub fn loaded_deeds() -> Option<&'static BTreeMap<u32, Deed>> {
    DEEDS.get()
}

/// Mission.bytes (`GData.LoadMissionData`): i32 count, then per deed u16 id, u8 sort, u16 recall
/// day, u16 serial, u16 player level, u16 previous deed, u16 condition kind, u32 and u32
/// condition values, u8 guild points, a 10-byte reward, start and end dates.
pub fn load(dir: &Path) {
    let read = || -> Result<BTreeMap<u32, Deed>, String> {
        let b = std::fs::read(dir.join("Mission.bytes")).map_err(|e| format!("Mission: {e}"))?;
        let mut r = Rd { b: &b, p: 0 };
        let mut out = BTreeMap::new();
        for _ in 0..r.i32()? {
            let id = r.u16()?;
            r.take(1 + 2)?;
            let serial = r.u16()? as u32;
            r.take(2 + 2 + 2 + 4 + 4 + 1)?;
            let reward = crate::alchemy::reward(&mut r)?;
            let (start, end) = (r.date()?, r.date()?);
            out.insert(id, Deed { reward, serial, start, end });
        }
        Ok(out)
    };
    let d = match read() {
        Ok(d) => {
            crate::detail!("deeds: {}", d.len());
            d
        }
        Err(e) => {
            crate::detail!("deeds: not loaded ({e})");
            BTreeMap::new()
        }
    };
    let _ = DEEDS.set(d);
}

/// Which tab a deed id belongs to (`GMissionMgr.GetMissionKind`). Ids above 60000 are stand-ins
/// for the deed 60000 lower.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Event,
    Daily,
    Weekly,
    Monthly,
    Guild,
    Static,
    Recall,
}

pub fn tab(id: u32) -> Tab {
    let base = if id > 60000 { id - 60000 } else { id };
    match base {
        1..=1000 => Tab::Event,
        1001..=2000 => Tab::Daily,
        2001..=3000 => Tab::Weekly,
        3001..=4000 => Tab::Monthly,
        4001..=5000 => Tab::Guild,
        20001..=25000 => Tab::Recall,
        _ => Tab::Static,
    }
}

/// The claimed flags the client reads (`GMissionMgr.SetMark`): one u32 per group of 24 deeds,
/// the low byte being the group (id / 24) and bit id % 24 + 8 set for each claimed deed. Static
/// ids above 30000 and stand-ins above 60000 are counted from 0 again.
pub fn pack(ids: impl Iterator<Item = u32>) -> Vec<u32> {
    let mut groups: BTreeMap<u32, u32> = BTreeMap::new();
    for id in ids {
        let id = if id > 60000 {
            id - 60000
        } else if id > 30000 {
            id - 30000
        } else {
            id
        };
        *groups.entry(id / 24).or_insert(id / 24 & 0xff) |= 1 << (id % 24 + 8);
    }
    groups.into_values().collect()
}

/// Forgets the values and claims of one tab (a new day, week or month).
pub fn reset(p: &mut Player, t: Tab) {
    p.missions.retain(|&id, _| tab(id) != t);
    p.mission_claimed.retain(|&id| tab(id) != t);
}

fn period(p: &Player, t: Tab, end: i64) -> mission::PeriodRecs {
    let rec = deeds()
        .keys()
        .filter(|&&id| tab(id) == t)
        .map(|&id| mission::MissionRec { id, val: p.missions.get(&id).copied().unwrap_or(0) })
        .collect();
    let claimed = p.mission_claimed.iter().copied().filter(|&id| tab(id) == t);
    mission::PeriodRecs { rec, flag: pack(claimed.clone()), count: claimed.count() as u32, endunix: end }
}

pub fn response(p: &Player) -> mission::MissionResponse {
    let stored = |t: Tab| -> Vec<mission::MissionRec> {
        p.missions.iter().filter(|(id, _)| tab(**id) == t).map(|(&id, &val)| mission::MissionRec { id, val }).collect()
    };
    let flags = |t: Tab| pack(p.mission_claimed.iter().copied().filter(|&id| tab(id) == t));
    mission::MissionResponse {
        r#static: Some(mission::StaticRecs { rec: stored(Tab::Static), flag: flags(Tab::Static) }),
        event: Some(event_recs(p, crate::api::now())),
        dailly: Some(period(p, Tab::Daily, p.daily_end)),
        weekly: Some(period(p, Tab::Weekly, p.weekly_end)),
        monthly: Some(period(p, Tab::Monthly, p.monthly_end)),
        guild: Some(period(p, Tab::Guild, p.daily_end)),
        recall: Some(crate::comeback::recall(p)),
        scenario: Some(crate::scenario_deed::save(p)),
    }
}

/// The open window of an event deed: its own dates, moved with its event when that event is a
/// rerun (`local/reruns.json`, which also moves the client's Mission rows).
fn window(d: &Deed) -> (i64, i64) {
    let shift = crate::event::rerun_shift(d.serial);
    let mv = |t: i64| if t == 0 { 0 } else { t + shift };
    (mv(d.start), mv(d.end))
}

/// `MissionResponse.event`: the event deeds (ids 1 to 1000) open at `now`, with their values and
/// end (`EventMissionRec{id, val, endunix, sn}`, read by `GMissionMgr.AddMission`), and the
/// claimed flags. The client lists only the deeds sent here.
pub fn event_recs(p: &Player, now: i64) -> mission::EventRecs {
    let rec = deeds()
        .iter()
        .filter(|(id, _)| tab(**id) == Tab::Event && **id <= 1000)
        .filter_map(|(&id, d)| {
            let (start, end) = window(d);
            (start != 0 && start <= now && now < end).then(|| mission::EventMissionRec {
                id,
                val: p.missions.get(&id).copied().unwrap_or(0),
                endunix: end,
                sn: 0,
            })
        })
        .collect();
    let flag = pack(p.mission_claimed.iter().copied().filter(|&id| tab(id) == Tab::Event));
    mission::EventRecs { rec, flag }
}

/// Keeps the values the client reports.
pub fn record(p: &mut Player, recs: &[mission::MissionRec]) {
    for m in recs {
        p.missions.insert(m.id, m.val);
    }
}

/// Claims deeds: gives each reward once. The client checks progress before it asks.
pub fn claim(p: &mut Player, ids: &[u32]) -> (Vec<u32>, Vec<model::Prize>) {
    let mut done = vec![];
    let mut prizes = vec![];
    for &id in ids {
        let Some(d) = deeds().get(&id) else { continue };
        if !p.mission_claimed.insert(id) {
            continue;
        }
        let z = crate::shop::prize(&d.reward, 1);
        p.give(&z);
        prizes.push(z);
        done.push(id);
    }
    (done, prizes)
}

/// `POST gs/mission/setvalue`, `SetMissionRequest{datas}` -> `SetMissionResponse`.
pub async fn set_value(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: mission::SetMissionRequest = decode(&headers, &body)?;
    players.with(id, |p| record(p, &req.datas));
    Ok(ok(&mission::SetMissionResponse { datas: req.datas, code: 0 }))
}

/// `POST gs/mission/clear`, `MissionClearRequest{ids}` -> `MissionClearResponse`.
pub async fn clear(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: mission::MissionClearRequest = decode(&headers, &body)?;
    println!("mission/clear: {:?}", req.ids);
    let (ids, prizes) = players.with(id, |p| claim(p, &req.ids));
    Ok(ok(&mission::MissionClearResponse { ids, prizes, newmissions: vec![], code: 0 }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_deeds_follow_their_dates() {
        let dir = std::path::Path::new("../local/tables");
        if !dir.join("Mission.bytes").exists() {
            return;
        }
        load(dir);
        let at = |y, mo, d, h| crate::tables::local_to_unix(y, mo, d, h, 0);
        let mut p = Player::default();
        p.missions.insert(695, 3);
        p.mission_claimed.insert(696);
        // event 146 ran 2026-12-10 15:00 to 2026-12-24 12:00 with deeds 695 to 708
        let r = event_recs(&p, at(2026, 12, 12, 0));
        let ids: Vec<u32> = r.rec.iter().map(|m| m.id).collect();
        assert_eq!(ids, (695..=708).collect::<Vec<_>>());
        assert_eq!((r.rec[0].val, r.rec[0].endunix), (3, at(2026, 12, 24, 12)));
        assert_eq!(r.flag, pack([696].into_iter()));
        assert!(event_recs(&p, at(2026, 12, 24, 13)).rec.is_empty());
    }

    #[test]
    fn tabs_and_flags() {
        assert_eq!(tab(1004), Tab::Daily);
        assert_eq!(tab(61014), Tab::Daily);
        assert_eq!(tab(4003), Tab::Guild);
        assert_eq!(tab(5001), Tab::Static);
        assert_eq!(tab(30011), Tab::Static);
        // 1001 = 41 * 24 + 17: group 41, bit 25
        assert_eq!(pack([1001].into_iter()), vec![41 | 1 << 25]);
        assert_eq!(pack([1001, 1002].into_iter()), vec![41 | 1 << 25 | 1 << 26]);
        // 30011 counts as 11: group 0, bit 19
        assert_eq!(pack([30011].into_iter()), vec![1 << 19]);
    }
}
