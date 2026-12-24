//! Spending rewards (specs/shop.md section 11, client `UI_CumulativeConsumption`): the return
//! event's "Return Rituals" and the limited-time spending events. Purchases are free offline, so
//! each cash product bought in the shop adds its listed price (CashFlowData_C cash price, the
//! figure the shop shows) to every running row, as if it had been paid. A tier's prizes are given
//! once.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};

use crate::accounts::Accounts;
use crate::api::{self, decode, fail, ok};
use crate::pb::{model, moneyflow};
use crate::player::{Player, Players, Reply, player_id};
use crate::tables::Rd;

/// This client's channel (`GDefine.Channel`): the client keeps only the prize rows of this area.
const CHANNEL: u32 = 11;

/// An AccumulateCost_C row (`TAccumulateEventData`).
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: u32,
    /// 0 return event (runs with the comeback `connect`), 1 limited time (runs by its dates)
    pub kind: u32,
    /// BackBonus_C id of the comeback a type 0 row belongs to
    pub connect: u32,
    pub prize_group: u32,
    /// unix seconds, 0 when the table has no date
    pub start: i64,
    /// claims open (`rewardTime`)
    pub claims_from: i64,
    pub end: i64,
}

/// The table: rows, and per prize group the tiers of this channel (target points -> prizes).
#[derive(Default)]
pub struct Data {
    pub rows: Vec<Row>,
    pub tiers: BTreeMap<u32, BTreeMap<u32, Vec<model::Prize>>>,
}

impl Data {
    fn row(&self, id: u32) -> Option<&Row> {
        self.rows.iter().find(|r| r.id == id)
    }
}

/// A row's record in the save: the run it counts for (the comeback run's start, or the row's
/// start), the points so far and the tiers (target points) claimed.
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Debug)]
#[serde(default)]
pub struct Spend {
    pub since: i64,
    pub total: u32,
    pub claimed: Vec<u32>,
}

static DATA: OnceLock<Data> = OnceLock::new();

fn data() -> &'static Data {
    static EMPTY: OnceLock<Data> = OnceLock::new();
    DATA.get().unwrap_or_else(|| EMPTY.get_or_init(Data::default))
}

fn prize(r: &mut Rd) -> Result<model::Prize, String> {
    let (kind, rarity, pra1, pra2) = (r.u8()?, r.u8()?, r.i32()? as u32, r.i32()? as u32);
    Ok(model::Prize { kind, rarity, pra1, pra2 })
}

/// AccumulateCost_C (`GData.LoadAccumulateEventData`): i32 count, per row u16 id, u8 type, u16
/// linked comeback, u16 text, u16 banner, u16 background, u16 prize group, then three dates in
/// the order start, claims open, end. Then i32 count, per prize row u16 group, u8 area, u32 target
/// points and five items (kind 0 = none). Prize rows of another area are skipped, as the client
/// does. The whole file must be read.
pub fn read(b: &[u8]) -> Result<Data, String> {
    let mut r = Rd { b, p: 0 };
    let mut out = Data::default();
    for _ in 0..r.i32()? {
        let id = r.u16()?;
        let kind = r.u8()?;
        let connect = r.u16()?;
        r.take(6)?;
        let prize_group = r.u16()?;
        let (start, claims_from, end) = (r.date()?, r.date()?, r.date()?);
        out.rows.push(Row { id, kind, connect, prize_group, start, claims_from, end });
    }
    for _ in 0..r.i32()? {
        let (group, area, target) = (r.u16()?, r.u8()?, r.u32()?);
        let items: Vec<model::Prize> =
            (0..5).map(|_| prize(&mut r)).collect::<Result<Vec<_>, _>>()?.into_iter().filter(|z| z.kind != 0).collect();
        if area == CHANNEL {
            out.tiers.entry(group).or_default().entry(target).or_default().extend(items);
        }
    }
    if r.p != b.len() {
        return Err(format!("{} bytes left after the prize rows", b.len() - r.p));
    }
    Ok(out)
}

pub fn load(dir: &Path) {
    match std::fs::read(dir.join("AccumulateCost_C.bytes")).map_err(|e| e.to_string()).and_then(|b| read(&b)) {
        Ok(d) => {
            let now = api::now();
            let dated: Vec<u32> = d.rows.iter().filter(|r| r.kind == 1 && r.start <= now && now < r.end).map(|r| r.id).collect();
            let back: Vec<(u32, u32)> = d.rows.iter().filter(|r| r.kind == 0).map(|r| (r.id, r.connect)).collect();
            crate::detail!(
                "spending rewards: {} rows; limited rows open now {dated:?}; return event rows (row, comeback) {back:?}",
                d.rows.len()
            );
            let _ = DATA.set(d);
        }
        Err(e) => crate::detail!("spending rewards: not loaded ({e})"),
    }
}

/// The run a row counts for at `now`, or None when it is not running: a type 0 row while its
/// comeback runs (the run's start), a type 1 row from its start to its end (its start).
fn since(p: &Player, row: &Row, now: i64) -> Option<i64> {
    match row.kind {
        0 => crate::comeback::run_start(p, row.connect, now),
        1 => (row.start <= now && now < row.end).then_some(row.start),
        _ => None,
    }
}

/// The player's record of a running row; a fresh one when the saved record is from another run.
fn current(p: &Player, row: &Row, now: i64) -> Option<Spend> {
    let since = since(p, row, now)?;
    Some(p.spending.get(&row.id).filter(|s| s.since == since).cloned().unwrap_or(Spend { since, ..Default::default() }))
}

fn rec(id: u32, s: &Spend) -> moneyflow::AccumulateCostRec {
    moneyflow::AccumulateCostRec { id, total_pt: s.total, prize_pts: s.claimed.clone() }
}

fn recs_in(d: &Data, p: &Player, now: i64) -> Vec<moneyflow::AccumulateCostRec> {
    d.rows.iter().filter_map(|row| current(p, row, now).map(|s| rec(row.id, &s))).collect()
}

/// The running rows, for the login save (`LoginRes.accumulate_cost`) and the purchase reply
/// (`ExchangePointResponse.accumulate_cost`). The client clears its list and refills it from
/// either one (`GData.SetAccumulateCost`), so every running row is sent each time.
pub fn recs(p: &Player, now: i64) -> Vec<moneyflow::AccumulateCostRec> {
    recs_in(data(), p, now)
}

fn add_in(d: &Data, p: &mut Player, points: u32, now: i64) {
    for row in &d.rows {
        if let Some(mut s) = current(p, row, now) {
            s.total = s.total.saturating_add(points);
            p.spending.insert(row.id, s);
        }
    }
}

/// A purchase of listed price `points`: added to every running row.
pub fn add(p: &mut Player, points: u32, now: i64) {
    add_in(data(), p, points, now);
}

/// Claims tiers `pts` of row `id`: each must be a tier of the row, reached and not yet claimed.
/// Gives the prizes and records the tiers.
fn claim(d: &Data, p: &mut Player, id: u32, pts: &[u32], now: i64) -> Result<moneyflow::GetAccumulateCostResponse, &'static str> {
    let row = d.row(id).ok_or("no such spending reward")?;
    let mut s = current(p, row, now).ok_or("spending reward not running")?;
    if row.claims_from > now {
        return Err("claims not open yet");
    }
    let tiers = d.tiers.get(&row.prize_group).ok_or("no tiers for this row")?;
    let mut pts = pts.to_vec();
    pts.sort_unstable();
    pts.dedup();
    if pts.is_empty() {
        return Err("no tier asked for");
    }
    for pt in &pts {
        if !tiers.contains_key(pt) {
            return Err("no such tier");
        }
        if *pt > s.total {
            return Err("tier not reached");
        }
        if s.claimed.contains(pt) {
            return Err("tier already claimed");
        }
    }
    let mut prizes = Vec::new();
    for pt in pts {
        let items = tiers[&pt].clone();
        for z in &items {
            p.give(z);
        }
        s.claimed.push(pt);
        prizes.push(moneyflow::get_accumulate_cost_response::Prize { pt, prizes: items });
    }
    s.claimed.sort_unstable();
    let out = rec(id, &s);
    p.spending.insert(id, s);
    Ok(moneyflow::GetAccumulateCostResponse { rec: Some(out), prizes })
}

/// `POST gs/moneyflow/accumulate_cost/prize`, `GetAccumulateCostRequest{id, pts}` ->
/// `GetAccumulateCostResponse{rec, prizes}` (`CustomProtocol.GetAccumulateEventReward`). The client
/// stores `rec` (`GData.SetAccumulateBonus`), adds and shows every prize, and redraws the screen.
pub async fn prize_claim(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: moneyflow::GetAccumulateCostRequest = decode(&headers, &body)?;
    let res = players
        .with(id, |p| claim(data(), p, req.id, &req.pts, api::now()))
        .map_err(|e| fail(StatusCode::BAD_REQUEST, e))?;
    println!("spending rewards: player {id} claimed tiers {:?} of row {}", req.pts, req.id);
    Ok(ok(&res))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    fn item(id: u32, n: u32) -> model::Prize {
        model::Prize { kind: 4, rarity: 3, pra1: id, pra2: n }
    }

    fn sample() -> Data {
        let mut tiers = BTreeMap::new();
        tiers.insert(5, BTreeMap::from([(400, vec![item(20001, 5)]), (2500, vec![item(20001, 10), item(22002, 600)])]));
        Data {
            rows: vec![
                Row { id: 1, kind: 1, connect: 0, prize_group: 5, start: NOW - 100, claims_from: NOW - 100, end: NOW + 100 },
                Row { id: 2, kind: 1, connect: 0, prize_group: 5, start: NOW - 200, claims_from: NOW - 200, end: NOW - 100 },
                Row { id: 3, kind: 1, connect: 0, prize_group: 5, start: NOW - 100, claims_from: NOW + 50, end: NOW + 100 },
            ],
            tiers,
        }
    }

    #[test]
    fn reads_the_table_to_its_end() {
        let Ok(b) = std::fs::read("../local/tables/AccumulateCost_C.bytes") else { return };
        let d = read(&b).unwrap();
        assert_eq!(d.rows.len(), 10);
        let r8 = d.row(8).unwrap();
        assert_eq!((r8.kind, r8.connect, r8.prize_group, r8.start, r8.claims_from, r8.end), (0, 102, 8, 0, 0, 0));
        let r3 = d.row(3).unwrap();
        // start 2023-11-23 15:00, claims from 2023-12-07 15:00, end 2024-01-04 12:00 (UTC+8)
        assert_eq!(r3.start, crate::tables::local_to_unix(2023, 11, 23, 15, 0));
        assert_eq!(r3.claims_from, crate::tables::local_to_unix(2023, 12, 7, 15, 0));
        assert_eq!(r3.end, crate::tables::local_to_unix(2024, 1, 4, 12, 0));
        let t8: Vec<u32> = d.tiers[&8].keys().copied().collect();
        assert_eq!(t8, vec![400, 2500, 6000, 7500]);
        assert_eq!(d.tiers[&8][&6000], vec![model::Prize { kind: 4, rarity: 5, pra1: 22002, pra2: 600 }]);
    }

    #[test]
    fn purchases_add_to_running_rows_only() {
        let d = sample();
        let mut p = Player::default();
        assert_eq!(recs_in(&d, &p, NOW).iter().map(|r| (r.id, r.total_pt)).collect::<Vec<_>>(), vec![(1, 0), (3, 0)]);
        add_in(&d, &mut p, 300, NOW);
        add_in(&d, &mut p, 224, NOW);
        assert_eq!(recs_in(&d, &p, NOW).iter().map(|r| (r.id, r.total_pt)).collect::<Vec<_>>(), vec![(1, 524), (3, 524)]);
        assert!(!p.spending.contains_key(&2));
    }

    #[test]
    fn tiers_are_given_once_and_only_when_reached() {
        let d = sample();
        let mut p = Player::default();
        add_in(&d, &mut p, 1000, NOW);
        assert_eq!(claim(&d, &mut p, 1, &[2500], NOW).unwrap_err(), "tier not reached");
        assert_eq!(claim(&d, &mut p, 1, &[999], NOW).unwrap_err(), "no such tier");
        assert_eq!(claim(&d, &mut p, 2, &[400], NOW).unwrap_err(), "spending reward not running");
        assert_eq!(claim(&d, &mut p, 3, &[400], NOW).unwrap_err(), "claims not open yet");
        let r = claim(&d, &mut p, 1, &[400], NOW).unwrap();
        assert_eq!(r.rec, Some(moneyflow::AccumulateCostRec { id: 1, total_pt: 1000, prize_pts: vec![400] }));
        assert_eq!(r.prizes.len(), 1);
        assert_eq!(p.items.get(&20001), Some(&5));
        assert_eq!(claim(&d, &mut p, 1, &[400], NOW).unwrap_err(), "tier already claimed");
        add_in(&d, &mut p, 2000, NOW);
        // the claim-all button sends every reached tier
        let r = claim(&d, &mut p, 1, &[2500, 2500], NOW).unwrap();
        assert_eq!(r.rec.unwrap().prize_pts, vec![400, 2500]);
        assert_eq!(r.prizes[0].prizes, vec![item(20001, 10), item(22002, 600)]);
        assert_eq!(p.items.get(&20001), Some(&15));
        assert_eq!(recs_in(&d, &p, NOW)[0].prize_pts, vec![400, 2500]);
    }

    #[test]
    fn return_event_row_follows_the_comeback_run() {
        let Ok(b) = std::fs::read("../local/tables/AccumulateCost_C.bytes") else { return };
        crate::comeback::load(Path::new("../local/tables"));
        let d = read(&b).unwrap();
        let mut p = Player::default();
        assert!(recs_in(&d, &p, NOW).iter().all(|r| r.id != 8));
        p.backs.insert(102, crate::comeback::Run { start: NOW - 1000, days: 1, last: 0 });
        // the 100 Sorcery Gems pack (7298) and the Grand Sorcerer's Club (224)
        add_in(&d, &mut p, 7298, NOW);
        add_in(&d, &mut p, 224, NOW);
        let r8 = recs_in(&d, &p, NOW).into_iter().find(|r| r.id == 8).unwrap();
        assert_eq!(r8.total_pt, 7522);
        let r = claim(&d, &mut p, 8, &[400, 2500, 6000, 7500], NOW).unwrap();
        assert_eq!(r.prizes.len(), 4);
        // a new comeback run starts the row over
        p.backs.insert(102, crate::comeback::Run { start: NOW, days: 0, last: 0 });
        let r8 = recs_in(&d, &p, NOW).into_iter().find(|r| r.id == 8).unwrap();
        assert_eq!((r8.total_pt, r8.prize_pts.len()), (0, 0));
        // past the run's 30 days the row is not sent
        assert!(recs_in(&d, &p, NOW + 31 * 86400).iter().all(|r| r.id != 8));
    }
}
