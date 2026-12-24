//! The catch minigame (specs/catch.md; event kind 22 "CatchEvent", `UI_CatchGame`), opened from a
//! Chessboard board's catch points (event 144 for board 143). Items fall; the player catches the
//! stage's target item (an event item, e.g. 50086 to 50088 for event 144, the items scenario chats
//! cost) and dodges clocks and stunners. Each stage collects at most its limit of target items
//! over all its plays; reaching the limit clears the board point.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};

use crate::accounts::Accounts;
use crate::api::{decode, fail, ok};
use crate::pb::activity;
use crate::player::{Player, Players, Reply, player_id};
use crate::tables::Rd;

/// Drop kinds (`TCatchGameItemBuffData.type`, `UI_CatchGame.Hit`).
pub const ITEM: u32 = 1;

/// One kind of falling thing of a stage; its client id is `kind + 100 * pram`.
pub struct Drop {
    /// 1 target item (pram = items), 2 time plus (pram = seconds), 3 time minus, 4 stun
    pub kind: u32,
    pub pram: u32,
    /// weight out of the stage's total (10000 in 5.6.0)
    pub rate: u32,
}

pub struct Stage {
    pub id: u32,
    /// the target item caught
    pub item: u32,
    /// target items the stage collects at most, over all its plays
    pub limit: u32,
    /// how many things fall in one play, at least and at most
    pub count_min: u32,
    pub count_max: u32,
    pub drops: Vec<Drop>,
}

pub struct Game {
    pub event: u32,
    pub stages: BTreeMap<u32, Stage>,
}

/// A play in progress: the `sn` sent by `start` and the most target items it can catch.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Run {
    pub sn: String,
    pub event: u32,
    pub stage: u32,
    pub cap: u32,
}

static GAMES: OnceLock<BTreeMap<u32, Game>> = OnceLock::new();

pub fn games() -> &'static BTreeMap<u32, Game> {
    GAMES.get_or_init(BTreeMap::new)
}

pub fn load(dir: &Path) {
    let g = match read(dir) {
        Ok(g) => {
            crate::detail!("catch games: {:?}", g.keys().collect::<Vec<_>>());
            g
        }
        Err(e) => {
            crate::detail!("catch games: not loaded ({e})");
            BTreeMap::new()
        }
    };
    let _ = GAMES.set(g);
}

/// CatchGame_C (`GData.LoadCatchGameData`): blocks of i32 n games (n is 1 before each game in
/// 5.6.0); a game is u16 event, u16 spine, u16 time-plus icon, u16 item icon, u16 stun icon; i32
/// count, 23-byte stages: u16 stage, u8 difficulty, u16 target item, u16 limit, u16 base time,
/// u16 fewest drops, u16 most drops, u16 background, u16 bgm, u16 lanes, u16 negative buffer
/// lanes, u16 longest same-lane run; i32 count, 6-byte speed steps: u16 stage, u16 second, u16
/// speed; i32 count, 14-byte drops: u16 stage, u8 kind, i32 parameter, u8 tag icon, u16 speed
/// added, i32 rate.
fn read(dir: &Path) -> Result<BTreeMap<u32, Game>, String> {
    let b = std::fs::read(dir.join("CatchGame_C.bytes")).map_err(|e| format!("CatchGame_C: {e}"))?;
    let mut r = Rd { b: &b, p: 0 };
    let mut out = BTreeMap::new();
    while r.p < b.len() {
        for _ in 0..r.i32()? {
            let event = r.u16()?;
            r.take(8)?;
            let mut stages = BTreeMap::new();
            for _ in 0..r.i32()? {
                let id = r.u16()?;
                r.u8()?;
                let (item, limit) = (r.u16()?, r.u16()?);
                r.u16()?;
                let (count_min, count_max) = (r.u16()?, r.u16()?);
                r.take(10)?;
                stages.insert(id, Stage { id, item, limit, count_min, count_max, drops: vec![] });
            }
            for _ in 0..r.i32()? {
                r.take(6)?;
            }
            for _ in 0..r.i32()? {
                let stage = r.u16()?;
                let kind = r.u8()?;
                let pram = r.i32()?.max(0) as u32;
                r.take(3)?;
                let rate = r.i32()?.max(0) as u32;
                if let Some(s) = stages.get_mut(&stage) {
                    s.drops.push(Drop { kind, pram, rate });
                }
            }
            out.insert(event, Game { event, stages });
        }
    }
    Ok(out)
}

/// The catch game an event id names: the game's own event (144), or the board event it belongs
/// to (143; Event_C row 144 has main event 143).
pub fn game_of(event: u32) -> Option<&'static Game> {
    games().get(&event).or_else(|| {
        let events = crate::event::events();
        games().values().find(|g| events.get(&g.event).is_some_and(|row| row.main == event && row.main != 0))
    })
}

/// The most target items one play of the stage could catch with these drops.
fn cap_of(drops: &[(u32, u32)]) -> u32 {
    drops.iter().filter(|(k, _)| *k == ITEM).map(|(_, n)| n).sum()
}

/// What falls in one play, in order, as (kind, pram): between the stage's fewest and most drops,
/// each picked by its rate.
fn roll_drops(stage: &Stage) -> Vec<(u32, u32)> {
    let total: u32 = stage.drops.iter().map(|d| d.rate).sum();
    if total == 0 {
        return vec![];
    }
    let span = stage.count_max.saturating_sub(stage.count_min) + 1;
    let n = stage.count_min + crate::gacha::roll(span);
    (0..n)
        .map(|_| {
            let mut x = crate::gacha::roll(total);
            let d = stage.drops.iter().find(|d| {
                if x < d.rate {
                    true
                } else {
                    x -= d.rate;
                    false
                }
            });
            d.map(|d| (d.kind, d.pram)).unwrap_or((ITEM, 1))
        })
        .collect()
}

fn stage_recs(p: &Player, event: u32) -> Vec<activity::CatchMiniGameStageRec> {
    p.catch_scores
        .get(&event)
        .map(|m| m.iter().map(|(&stage_id, &score)| activity::CatchMiniGameStageRec { stage_id, score }).collect())
        .unwrap_or_default()
}

/// `EventSave.catch_recs` of the login save (`GData.SetCatchGameData`): the running catch games.
pub fn recs(p: &Player) -> Vec<activity::CatchMiniGameRec> {
    let running = crate::event::running(crate::api::now());
    games()
        .keys()
        .filter(|e| running.contains(e))
        .map(|&event_id| activity::CatchMiniGameRec { event_id, stage_recs: stage_recs(p, event_id) })
        .collect()
}

/// `GET gs/event/minigame/catch/{event}` -> `CatchMiniGameRec{event_id, stage_recs}`
/// (`CustomProtocol.GetCatchGameEvent`), sent with the catch game's event (144). Its reply
/// handler in 5.6.0 parses the body as a `ScenarioBoard` and stores it with
/// `GData.SetChessboardData` (the same wire shape), so the scores land in a board record of event
/// 144 that no board reads; the client takes catch scores only from the login save and from
/// `catch/end`. For a board event id the board's own record is sent instead, so that a client
/// asking with 143 does not lose its board.
pub async fn get(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, UrlPath(event): UrlPath<u32>) -> Reply {
    let id = player_id(&acc, &headers)?;
    if games().get(&event).is_none() && crate::board::boards().contains_key(&event) {
        return crate::board::get(State(acc), State(players), headers, UrlPath(event)).await;
    }
    let stage_recs = players.with(id, |p| stage_recs(p, event));
    Ok(ok(&activity::CatchMiniGameRec { event_id: event, stage_recs }))
}

/// `POST gs/event/minigame/catch/start`, `CatchMiniGameStartRequest{event_id, stage_id}` ->
/// `CatchMiniGameStartResponse{event_id, stage_id, sn, drop_items}` (`UI_Chessboard.ClickedGameGo`).
/// The client checks `event_id` against its catch game, keeps `sn` for `end`, and drops
/// `drop_items` in order (`kind + 100 * pra` names a drop of the stage).
pub async fn start(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::CatchMiniGameStartRequest = decode(&headers, &body)?;
    match players.with(id, |p| start_in(p, req.event_id, req.stage_id)) {
        Ok(res) => {
            println!("event/minigame/catch/start: event {} stage {} -> {} drops, {}", res.event_id, res.stage_id, res.drop_items.len(), res.sn);
            Ok(ok(&res))
        }
        Err(why) => {
            println!("event/minigame/catch/start: event {} stage {} refused: {why}", req.event_id, req.stage_id);
            Err(fail(StatusCode::BAD_REQUEST, why))
        }
    }
}

fn start_in(p: &mut Player, event: u32, stage: u32) -> Result<activity::CatchMiniGameStartResponse, &'static str> {
    let game = game_of(event).ok_or("no such catch game")?;
    let st = game.stages.get(&stage).ok_or("no such catch stage")?;
    let drops = roll_drops(st);
    let sn = crate::api::random_hex(8);
    p.catch_run = Some(Run { sn: sn.clone(), event: game.event, stage, cap: cap_of(&drops) });
    Ok(activity::CatchMiniGameStartResponse {
        event_id: game.event,
        stage_id: stage,
        sn,
        drop_items: drops.into_iter().map(|(kind, pra)| activity::catch_mini_game_start_response::DropItem { kind, pra }).collect(),
    })
}

/// `POST gs/event/minigame/catch/end`, `CatchMiniGameEndRequest{event_id, stage_id, sn, score}` ->
/// `CatchMiniGameEndResponse{event_id, stage_rec, item_num, scenario_missions}`
/// (`UI_CatchGame.OpenFinish`; `score` is the target items caught). The reply handler stores
/// `stage_rec` as the stage's record (the total collected, shown as "have" against the limit and
/// with "+score"), sets the target item's bag count to `item_num` when it is not 0, sets the
/// selected board point's bit 1, and bit 2 when `item_num` is not 0 and reaches the stage limit,
/// then passes `scenario_missions` on.
pub async fn end(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::CatchMiniGameEndRequest = decode(&headers, &body)?;
    match players.with(id, |p| end_in(p, &req)) {
        Ok(res) => {
            let rec = res.stage_rec.clone().unwrap_or_default();
            println!(
                "event/minigame/catch/end: event {} stage {} score {} -> collected {}, item_num {}",
                res.event_id, rec.stage_id, req.score, rec.score, res.item_num
            );
            Ok(ok(&res))
        }
        Err(why) => {
            println!("event/minigame/catch/end: event {} stage {} refused: {why}", req.event_id, req.stage_id);
            Err(fail(StatusCode::BAD_REQUEST, why))
        }
    }
}

fn end_in(p: &mut Player, req: &activity::CatchMiniGameEndRequest) -> Result<activity::CatchMiniGameEndResponse, &'static str> {
    let game = game_of(req.event_id).ok_or("no such catch game")?;
    let st = game.stages.get(&req.stage_id).ok_or("no such catch stage")?;
    // trust the score, as for battles, but no more than the play's drops held; without the play
    // (a restart, another sn) no more than the most drops all worth the best item
    let cap = match p.catch_run.take() {
        Some(run) if run.sn == req.sn && run.stage == req.stage_id && run.event == game.event => run.cap,
        _ => st.count_max * st.drops.iter().filter(|d| d.kind == ITEM).map(|d| d.pram).max().unwrap_or(0),
    };
    let score = req.score.min(cap);
    let had = p.catch_scores.get(&game.event).and_then(|m| m.get(&st.id)).copied().unwrap_or(0);
    let total = had.saturating_add(score).min(st.limit).max(had);
    let gained = total - had;
    p.catch_scores.entry(game.event).or_default().insert(st.id, total);
    let bag = {
        let n = p.items.entry(st.item).or_default();
        *n = n.saturating_add(gained);
        *n
    };
    // the bag count goes back only once the stage's limit is reached, so that the client's rule
    // (bit 2 when item_num reaches the limit) clears the point exactly then; until then the client
    // keeps its own count (the item is kept full while the event's chats run)
    let item_num = if total >= st.limit { bag } else { 0 };
    let cleared = item_num != 0 && item_num >= st.limit;
    crate::scenario_deed::count(p, crate::scenario_deed::MINIGAME_PLAYS, game.event, 1);
    crate::board::catch_ended(p, game.event, st.id, cleared);
    Ok(activity::CatchMiniGameEndResponse {
        event_id: game.event,
        stage_rec: Some(activity::CatchMiniGameStageRec { stage_id: st.id, score: total }),
        item_num,
        scenario_missions: crate::scenario_deed::recs(p),
    })
}

/// For a rerun: forgets the event's catch records. Returns how many stages had one.
pub fn forget(p: &mut Player, event: u32) -> usize {
    if p.catch_run.as_ref().is_some_and(|r| r.event == event) {
        p.catch_run = None;
    }
    p.catch_scores.remove(&event).map(|m| m.len()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catch_game_of_event_144() {
        let dir = Path::new("../local/tables");
        if !dir.join("CatchGame_C.bytes").exists() {
            return;
        }
        let g = read(dir).unwrap();
        assert_eq!(g.keys().copied().collect::<Vec<_>>(), vec![112, 116, 120, 124, 129, 134, 140, 144]);
        let game = &g[&144];
        assert_eq!(game.stages.keys().copied().collect::<Vec<_>>(), vec![122, 123, 124, 222, 223, 224, 322, 323, 324]);
        let s = &game.stages[&122];
        assert_eq!((s.item, s.limit, s.count_min, s.count_max), (50086, 60, 90, 110));
        assert_eq!((game.stages[&224].item, game.stages[&224].limit), (50087, 120));
        assert_eq!(game.stages[&323].item, 50088);
        assert_eq!(s.drops.iter().map(|d| (d.kind, d.pram, d.rate)).collect::<Vec<_>>(), vec![(1, 1, 5500), (1, 2, 1000), (2, 3, 1000), (3, 3, 1500), (4, 2, 1000)]);
        for _ in 0..20 {
            let d = roll_drops(s);
            assert!((90..=110).contains(&d.len()));
            assert!(d.iter().all(|x| s.drops.iter().any(|y| (y.kind, y.pram) == *x)));
        }
        let _ = GAMES.set(g);

        let mut p = Player::default();
        let res = start_in(&mut p, 144, 122).unwrap();
        assert_eq!((res.event_id, res.stage_id, res.sn.len()), (144, 122, 16));
        let cap = p.catch_run.as_ref().unwrap().cap;
        assert_eq!(cap, res.drop_items.iter().filter(|d| d.kind == ITEM).map(|d| d.pra).sum::<u32>());
        assert!(start_in(&mut p, 144, 999).is_err());

        // 40 caught: collected 40 of 60, item_num 0 (limit not reached)
        let res = start_in(&mut p, 144, 122).unwrap();
        let cap = p.catch_run.as_ref().unwrap().cap;
        let end = |p: &mut Player, sn: &str, score: u32| {
            end_in(p, &activity::CatchMiniGameEndRequest { event_id: 144, stage_id: 122, sn: sn.into(), score }).unwrap()
        };
        let r = end(&mut p, &res.sn, 40.min(cap));
        assert_eq!(r.stage_rec.unwrap().score, 40.min(cap));
        assert_eq!(r.item_num, 0);
        assert_eq!(p.items[&50086], 40.min(cap));
        // a huge score with a stale sn is capped by the table, then by the limit: 60, item_num set
        let r = end(&mut p, "old", 100_000);
        assert_eq!(r.stage_rec.unwrap().score, 60);
        assert_eq!((r.item_num, p.items[&50086]), (60, 60));
        // the limit is reached: nothing more is collected
        let r = end(&mut p, "old", 30);
        assert_eq!((r.stage_rec.unwrap().score, p.items[&50086]), (60, 60));
        assert_eq!(stage_recs(&p, 144), vec![activity::CatchMiniGameStageRec { stage_id: 122, score: 60 }]);
        assert_eq!(forget(&mut p, 144), 1);
        assert!(stage_recs(&p, 144).is_empty());
    }
}
