//! The Shooting minigame of the DMMD event (specs/shooting.md): event 137 (`EEventKind` 24,
//! "DmmdShoot", a sub-event of DMMD main event 136), opened from the shooting entry of the DMMD
//! map (`UI_EventMapSP.EnterShooting` -> `UI_ShootStage`). One stage per event: the client sends
//! the event id as the level id (`ShootGameSessionAdapter.LevelIdOf`). A play costs tickets and
//! pays by the star tier its score reaches; a tier's first reward is paid once. Sweeps (`quick`)
//! need the table's star requirement and pay that tier's reward per run.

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
use crate::tables::{Rd, Reward};

/// Sanity cap on a reported score. The target pattern lives in a client asset (`ShootGameStage`),
/// not in a table, so the true maximum is not known; stars only need 40.
pub const SCORE_CAP: u32 = 9999;
/// Most runs in one sweep, as the client caps it (`PerformShootSweepUseCase`).
pub const MAX_SWEEPS: u32 = 99;

/// A star tier (`TShootGameStarTier`): reached at `min` points.
pub struct Tier {
    pub star: u32,
    pub min: u32,
    /// paid the first time the tier is reached
    pub first: Reward,
    /// paid by every play that ends on this tier, and by each sweep run of the sweep tier
    pub reward: Reward,
}

/// One event's game (`TShootGameData`).
pub struct Game {
    pub event: u32,
    pub ticket: u32,
    pub cost: u32,
    /// best stars needed to sweep, and the tier a sweep run pays (`fastClearStars`)
    pub sweep_stars: u32,
    pub tiers: Vec<Tier>,
}

/// A player's best result in one event's game (`ShootingStageRec`).
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rec {
    pub star: u32,
    pub score: u32,
}

static GAMES: OnceLock<BTreeMap<u32, Game>> = OnceLock::new();

pub fn games() -> &'static BTreeMap<u32, Game> {
    GAMES.get_or_init(BTreeMap::new)
}

pub fn load(dir: &Path) {
    let g = match read(dir) {
        Ok(g) => {
            crate::detail!("shooting games: {:?}", g.keys().collect::<Vec<_>>());
            g
        }
        Err(e) => {
            crate::detail!("shooting games: not loaded ({e})");
            BTreeMap::new()
        }
    };
    let _ = GAMES.set(g);
}

/// ShootGame_C (`GData.ParseShootGameData`): blocks while an i32 is above 0, each one event: u16
/// event, title, description, bgm, background, speed-up second and rate, u8 help picture, u16
/// ticket item, ticket cost, sweep stars and currency item; i32 n tiers of u8 star, u16 minimum
/// score, u32 voice, first reward and reward (10 bytes each); i32 m targets of u16 id, u8 score
/// type (1 = penalty), u8 score, two strings (u16 length) and u32 hit sound.
fn read(dir: &Path) -> Result<BTreeMap<u32, Game>, String> {
    let b = std::fs::read(dir.join("ShootGame_C.bytes")).map_err(|e| format!("ShootGame_C: {e}"))?;
    let mut r = Rd { b: &b, p: 0 };
    let mut out = BTreeMap::new();
    while r.more()? {
        let event = r.u16()?;
        r.take(6 * 2 + 1)?;
        // the last u16 is the reward currency the stage screen shows
        let (ticket, cost, sweep_stars) = (r.u16()?, r.u16()?, r.u16()?);
        r.u16()?;
        let mut tiers = vec![];
        for _ in 0..r.i32()? {
            let (star, min) = (r.u8()?, r.u16()?);
            r.u32()?;
            let first = crate::alchemy::reward(&mut r)?;
            let reward = crate::alchemy::reward(&mut r)?;
            tiers.push(Tier { star, min, first, reward });
        }
        for _ in 0..r.i32()? {
            r.take(4)?;
            r.string()?;
            r.string()?;
            r.u32()?;
        }
        tiers.sort_by_key(|t| t.star);
        out.insert(event, Game { event, ticket, cost, sweep_stars, tiers });
    }
    if r.p != b.len() {
        return Err(format!("ShootGame_C: {} bytes left over", b.len() - r.p));
    }
    Ok(out)
}

impl Game {
    /// Stars for a score: the highest tier whose minimum it reaches (`ShootGameStarRating`).
    pub fn stars(&self, score: u32) -> u32 {
        self.tiers.iter().filter(|t| t.min <= score).map(|t| t.star).max().unwrap_or(0)
    }

    fn tier(&self, star: u32) -> Option<&Tier> {
        self.tiers.iter().find(|t| t.star == star)
    }
}

fn prize(w: &Reward, times: u32) -> model::Prize {
    crate::shop::prize(w, times)
}

/// The ticket items of running games, kept full by `shop::top_up`.
pub fn cost_items() -> Vec<u32> {
    let running = crate::event::running(crate::api::now());
    games().values().filter(|g| running.contains(&g.event)).map(|g| g.ticket).collect()
}

fn stage_rec(event: u32, r: Rec) -> activity::ShootingStageRec {
    activity::ShootingStageRec { level_id: event, best_star: r.star, best_score: r.score }
}

/// One event's `ShootingRec`; the event id is always set, so the reply is never empty (the client
/// treats an empty body as a failure).
fn record(p: &Player, event: u32) -> activity::ShootingRec {
    activity::ShootingRec { event_id: event, stage_recs: p.shooting.get(&event).map(|&r| stage_rec(event, r)).into_iter().collect() }
}

/// `EventSave.shooting_recs` of the login save (`GData.SetShootingData` per record).
pub fn recs(p: &Player) -> Vec<activity::ShootingRec> {
    p.shooting.keys().map(|&e| record(p, e)).collect()
}

/// For a rerun: forgets the event's record. Returns how many records went.
pub fn forget(p: &mut Player, event: u32) -> usize {
    usize::from(p.shooting.remove(&event).is_some())
}

/// The game of a running event, or why not.
fn running_game(event: u32) -> Result<&'static Game, &'static str> {
    let g = games().get(&event).ok_or("no such shooting game")?;
    if !crate::event::running(crate::api::now()).contains(&event) {
        return Err("the event is not running");
    }
    Ok(g)
}

fn refuse(call: &str, why: &str) -> axum::response::Response {
    println!("event/minigame/shooting/{call}: refused: {why}");
    fail(StatusCode::BAD_REQUEST, why)
}

/// `GET gs/event/minigame/shooting/{event}` -> `ShootingRec{event_id, stage_recs}`
/// (`CustomProtocol.AskShootingRec`, sent when the stage screen opens and after a play).
pub async fn get(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, UrlPath(event): UrlPath<u32>) -> Reply {
    let id = player_id(&acc, &headers)?;
    Ok(ok(&players.with(id, |p| record(p, event))))
}

/// `POST gs/event/minigame/shooting/start`, `ShootingStartRequest{event_id, level_id}` ->
/// `ShootingStartResponse{event_id, level_id, sn}` (`CustomProtocol.SendShootingStart`). The
/// tickets are taken at the end, which reports the count left.
pub async fn start(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::ShootingStartRequest = decode(&headers, &body)?;
    let g = running_game(req.event_id).map_err(|w| refuse("start", w))?;
    let res = players.with(id, |p| start_in(p, g, req.level_id)).map_err(|w| refuse("start", w))?;
    println!("event/minigame/shooting/start: player {id} plays event {} as {}", req.event_id, res.sn);
    Ok(ok(&res))
}

fn start_in(p: &mut Player, g: &Game, level: u32) -> Result<activity::ShootingStartResponse, &'static str> {
    if level != g.event {
        return Err("the level id is not the event id");
    }
    if p.items.get(&g.ticket).copied().unwrap_or(0) < g.cost {
        return Err("too few tickets");
    }
    let sn = crate::api::random_hex(8);
    p.shooting_try = (g.event, sn.clone());
    Ok(activity::ShootingStartResponse { event_id: g.event, level_id: level, sn })
}

/// `POST gs/event/minigame/shooting/end`, `ShootingEndRequest{event_id, level_id, sn, score}` ->
/// `ShootingEndResponse` (`CustomProtocol.SendShootingEnd`). The client stores `stage_rec`
/// (`GData.SetShootingStageData`), passes `scenario_missions` to `GMissionMgr.AddScenarioMission`,
/// sets the ticket count to `ticket_num` and adds each prize itself (`ApplyTicketThenPrizes`:
/// `GFunction.SetBagCount`, then `GFunction.AddReward`); the server does the same.
pub async fn end(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::ShootingEndRequest = decode(&headers, &body)?;
    let g = running_game(req.event_id).map_err(|w| refuse("end", w))?;
    let res = players
        .with(id, |p| {
            if p.shooting_try.0 != g.event || p.shooting_try.1.is_empty() || p.shooting_try.1 != req.sn {
                return Err("no such play");
            }
            p.shooting_try = Default::default();
            let mut r = end_in(p, g, req.level_id, req.score)?;
            r.scenario_missions = crate::scenario_deed::recs(p);
            Ok(r)
        })
        .map_err(|w| refuse("end", w))?;
    println!(
        "event/minigame/shooting/end: player {id} event {} score {} -> {} stars (first {:?}), {} prizes, {} tickets left",
        req.event_id,
        req.score,
        res.star,
        res.first_reach_stars,
        res.prizes.len(),
        res.ticket_num
    );
    Ok(ok(&res))
}

fn end_in(p: &mut Player, g: &Game, level: u32, score: u32) -> Result<activity::ShootingEndResponse, &'static str> {
    if level != g.event {
        return Err("the level id is not the event id");
    }
    let score = score.min(SCORE_CAP);
    let held = p.items.entry(g.ticket).or_default();
    *held = held.saturating_sub(g.cost);
    let ticket_num = *held;
    let old = p.shooting.get(&g.event).copied().unwrap_or_default();
    let star = g.stars(score);
    // `OfflineShootGameSessionAdapter.NewlyReachedStars` and `ShootSettleRewards.Build`: the
    // first rewards of the tiers above the old best, then the reward of the tier reached
    let first_reach_stars: Vec<u32> = (old.star + 1..=star).collect();
    let mut prizes = vec![];
    for s in &first_reach_stars {
        if let Some(t) = g.tier(*s).filter(|t| t.first.kind != 0) {
            prizes.push(prize(&t.first, 1));
        }
    }
    if let Some(t) = g.tier(star).filter(|t| t.reward.kind != 0) {
        prizes.push(prize(&t.reward, 1));
    }
    for z in &prizes {
        p.give(z);
    }
    let best = Rec { star: old.star.max(star), score: old.score.max(score) };
    p.shooting.insert(g.event, best);
    Ok(activity::ShootingEndResponse {
        event_id: g.event,
        stage_rec: Some(stage_rec(g.event, best)),
        star,
        first_reach_stars,
        ticket_num,
        scenario_missions: vec![],
        best_score_updated: score > old.score,
        prizes,
    })
}

/// `POST gs/event/minigame/shooting/quick`, `ShootingQuickRequest{event_id, level_id, times}` ->
/// `ShootingQuickResponse{event_id, level_id, ticket_num, star, prizes}`
/// (`CustomProtocol.SendShootingQuick`). Open once the best stars reach the sweep stars; each run
/// costs the ticket cost and pays the sweep tier's reward. The prizes are listed once per run, as
/// the sweep result splits them (`ShootSweepPrizes.PerRun`); the client applies them as at the end.
pub async fn quick(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::ShootingQuickRequest = decode(&headers, &body)?;
    let g = running_game(req.event_id).map_err(|w| refuse("quick", w))?;
    let res = players.with(id, |p| quick_in(p, g, req.level_id, req.times)).map_err(|w| refuse("quick", w))?;
    println!(
        "event/minigame/shooting/quick: player {id} sweeps event {} x{}, {} tickets left",
        req.event_id, req.times, res.ticket_num
    );
    Ok(ok(&res))
}

fn quick_in(p: &mut Player, g: &Game, level: u32, times: u32) -> Result<activity::ShootingQuickResponse, &'static str> {
    if level != g.event {
        return Err("the level id is not the event id");
    }
    if times == 0 || times > MAX_SWEEPS {
        return Err("bad sweep count");
    }
    if p.shooting.get(&g.event).map_or(0, |r| r.star) < g.sweep_stars {
        return Err("sweep not open: too few best stars");
    }
    let held = p.items.entry(g.ticket).or_default();
    let cost = g.cost * times;
    if *held < cost {
        return Err("too few tickets");
    }
    *held -= cost;
    let ticket_num = *held;
    let mut prizes = vec![];
    if let Some(t) = g.tier(g.sweep_stars).filter(|t| t.reward.kind != 0) {
        for _ in 0..times {
            prizes.push(prize(&t.reward, 1));
        }
    }
    for z in &prizes {
        p.give(z);
    }
    Ok(activity::ShootingQuickResponse { event_id: g.event, level_id: level, ticket_num, star: g.sweep_stars, prizes })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game_137() -> Option<Game> {
        let dir = Path::new("../local/tables");
        if !dir.join("ShootGame_C.bytes").exists() {
            return None;
        }
        let mut g = read(dir).unwrap();
        assert_eq!(g.len(), 1);
        g.remove(&137)
    }

    #[test]
    fn table_of_event_137() {
        let Some(g) = game_137() else { return };
        assert_eq!((g.ticket, g.cost, g.sweep_stars), (50072, 5, 3));
        let mins: Vec<(u32, u32)> = g.tiers.iter().map(|t| (t.star, t.min)).collect();
        assert_eq!(mins, vec![(0, 0), (1, 1), (2, 20), (3, 40)]);
        assert_eq!((g.stars(0), g.stars(1), g.stars(19), g.stars(20), g.stars(39), g.stars(40), g.stars(500)), (0, 1, 1, 2, 2, 3, 3));
        // 1 star first pays item 54216, 2 and 3 stars 100 gems each; plays pay 2/10/15/20 of 50073
        let t1 = g.tier(1).unwrap();
        assert_eq!((t1.first.kind, t1.first.pra1, t1.first.pra2), (4, 54216, 1));
        assert_eq!((g.tier(2).unwrap().first.kind, g.tier(3).unwrap().first.pra2), (2, 100));
        let plays: Vec<u32> = g.tiers.iter().map(|t| t.reward.pra2).collect();
        assert_eq!(plays, vec![2, 10, 15, 20]);
    }

    #[test]
    fn plays_pay_first_rewards_once_and_sweeps_need_three_stars() {
        let Some(g) = game_137() else { return };
        let mut p = Player::default();
        p.items.insert(50072, 12);
        let gems = p.gamept_free;
        assert!(start_in(&mut p, &g, 136).is_err(), "level id must be the event id");
        let s = start_in(&mut p, &g, 137).unwrap();
        assert_eq!((s.event_id, s.level_id, s.sn.len()), (137, 137, 16));
        assert_eq!(p.shooting_try, (137, s.sn.clone()));
        assert!(quick_in(&mut p, &g, 137, 1).is_err(), "no record yet");

        // 25 points: two stars at once, both first rewards and the 2-star play reward
        let r = end_in(&mut p, &g, 137, 25).unwrap();
        assert_eq!((r.star, r.first_reach_stars.clone(), r.ticket_num, r.best_score_updated), (2, vec![1, 2], 7, true));
        let got: Vec<(u32, u32, u32)> = r.prizes.iter().map(|z| (z.kind, z.pra1, z.pra2)).collect();
        assert_eq!(got, vec![(4, 54216, 1), (2, 1, 100), (4, 50073, 15)]);
        assert_eq!(r.stage_rec, Some(activity::ShootingStageRec { level_id: 137, best_star: 2, best_score: 25 }));
        assert_eq!(p.gamept_free, gems + 100);
        assert_eq!((p.items[&54216], p.items[&50073]), (1, 15));
        assert!(quick_in(&mut p, &g, 137, 1).is_err(), "two stars do not sweep");

        // a worse play keeps the best and pays only its own tier
        let r = end_in(&mut p, &g, 137, 5).unwrap();
        assert_eq!((r.star, r.first_reach_stars.len(), r.best_score_updated, r.ticket_num), (1, 0, false, 2));
        assert_eq!(r.prizes.len(), 1);
        assert_eq!(r.stage_rec.unwrap().best_score, 25);

        // a huge score is capped; three stars open the sweep
        p.items.insert(50072, 100);
        let r = end_in(&mut p, &g, 137, 1_000_000).unwrap();
        assert_eq!((r.star, r.first_reach_stars.clone()), (3, vec![3]));
        assert_eq!(p.shooting[&137], Rec { star: 3, score: SCORE_CAP });
        assert_eq!(recs(&p)[0].stage_recs[0].best_star, 3);

        let before = p.items[&50073];
        let q = quick_in(&mut p, &g, 137, 4).unwrap();
        assert_eq!((q.star, q.ticket_num, q.prizes.len()), (3, 95 - 20, 4));
        assert!(q.prizes.iter().all(|z| (z.kind, z.pra1, z.pra2) == (4, 50073, 20)));
        assert_eq!(p.items[&50073], before + 80);
        assert!(quick_in(&mut p, &g, 137, 0).is_err() && quick_in(&mut p, &g, 137, 100).is_err());
        p.items.insert(50072, 9);
        assert!(quick_in(&mut p, &g, 137, 2).is_err(), "10 tickets needed");
        assert_eq!(p.items[&50072], 9);
        assert!(start_in(&mut p, &g, 137).is_ok());
        p.items.insert(50072, 4);
        assert!(start_in(&mut p, &g, 137).is_err(), "5 tickets needed");

        assert_eq!(forget(&mut p, 137), 1);
        assert!(recs(&p).is_empty() && record(&p, 137).stage_recs.is_empty());
        assert_eq!(record(&p, 137).event_id, 137);
    }
}
