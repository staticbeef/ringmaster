//! The Chessboard event's board ("Heart Tile", `UI_Chessboard`; specs/events.md section 15).
//! Points open one by one from the start point, each after all its previous points are finished,
//! and cost the board's action item.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::http::HeaderMap;

use crate::accounts::Accounts;
use axum::http::StatusCode;

use crate::api::{decode, fail, ok};
use crate::pb::{activity, model};
use crate::player::{Player, Players, Reply, player_id};
use crate::tables::{Rd, Reward};

/// Point flag bits (`TPlayerChessboardRec`): unlocked, finished (opens the next points), and
/// cleared (`IsPointGetReward`: a prize taken, a battle won, a catch game's target reached; the
/// board stamps a cleared battle "CLEAR").
pub const UNLOCKED: u32 = 1;
pub const FINISHED: u32 = 2;
pub const REWARDED: u32 = 4;

/// Point kinds (`TChessboardPointData.pointType`).
pub const START: u32 = 1;
pub const PRIZE: u32 = 2;
/// a catch minigame (`event/minigame/catch/*`, src/catch.rs); opened like a battle
pub const CATCH: u32 = 3;
pub const BATTLE: u32 = 4;
pub const STAGE: u32 = 5;
pub const BIG_PRIZE: u32 = 99;

pub struct Point {
    pub id: u32,
    pub kind: u32,
    /// stage id (kinds 4 and 5), catch game (3), 0 otherwise
    pub param: u32,
    /// action items it takes to unlock
    pub cost: u32,
    pub pre: Vec<u32>,
    pub rewards: Vec<Reward>,
}

pub struct Board {
    pub event: u32,
    /// the action item the points cost
    pub item: u32,
    pub points: BTreeMap<u32, Point>,
}

static BOARDS: OnceLock<BTreeMap<u32, Board>> = OnceLock::new();

pub fn boards() -> &'static BTreeMap<u32, Board> {
    BOARDS.get_or_init(|| {
        // tests run in any order: whichever touches the boards first loads the real tables
        #[cfg(test)]
        if let Ok(b) = read(Path::new("../local/tables")) {
            return b;
        }
        BTreeMap::new()
    })
}

pub fn load(dir: &Path) {
    let b = match read(dir) {
        Ok(b) => {
            crate::detail!("boards: {:?}", b.keys().collect::<Vec<_>>());
            b
        }
        Err(e) => {
            crate::detail!("boards: not loaded ({e})");
            BTreeMap::new()
        }
    };
    let _ = BOARDS.set(b);
}

/// ScenarioBoard_C (`GData.LoadChessboardData`): blocks of i32 n boards; a board is u16 event,
/// u16 action item, u16 background, i32 m, then m 54-byte points: u16 id, u8 kind, u32 parameter,
/// u8 cost, u8 row, u8 column, i32 tag, five u16 previous points (0 for none), three 10-byte
/// rewards.
fn read(dir: &Path) -> Result<BTreeMap<u32, Board>, String> {
    let b = std::fs::read(dir.join("ScenarioBoard_C.bytes")).map_err(|e| format!("ScenarioBoard_C: {e}"))?;
    let mut r = Rd { b: &b, p: 0 };
    let mut out = BTreeMap::new();
    while r.p < b.len() {
        for _ in 0..r.i32()? {
            let (event, item) = (u32::from(r.u16()?), u32::from(r.u16()?));
            r.u16()?;
            let mut points = BTreeMap::new();
            for _ in 0..r.i32()? {
                let id = u32::from(r.u16()?);
                let kind = u32::from(r.u8()?);
                let param = r.u32()?;
                let cost = u32::from(r.u8()?);
                r.take(2)?;
                r.i32()?;
                let mut pre = vec![];
                for _ in 0..5 {
                    let x = u32::from(r.u16()?);
                    if x != 0 {
                        pre.push(x);
                    }
                }
                let mut rewards = vec![];
                for _ in 0..3 {
                    let w = crate::alchemy::reward(&mut r)?;
                    if w.kind != 0 {
                        rewards.push(w);
                    }
                }
                points.insert(id, Point { id, kind, param, cost, pre, rewards });
            }
            out.insert(event, Board { event, item, points });
        }
    }
    Ok(out)
}

/// The action items of running boards, kept full by `shop::top_up`.
pub fn cost_items() -> Vec<u32> {
    let running = crate::event::running(crate::api::now());
    boards().values().filter(|b| running.contains(&b.event)).map(|b| b.item).collect()
}

/// A board's point flags; the start point is always open and finished.
fn flags(p: &Player, board: &Board) -> BTreeMap<u32, u32> {
    let mut f = p.board_points.get(&board.event).cloned().unwrap_or_default();
    for pt in board.points.values().filter(|pt| pt.kind == START) {
        *f.entry(pt.id).or_default() |= UNLOCKED | FINISHED;
    }
    f
}

fn record(p: &Player, board: &Board) -> activity::ScenarioBoard {
    activity::ScenarioBoard {
        event_id: board.event,
        points: flags(p, board).into_iter().map(|(id, flag)| activity::ScenarioBoardPoint { id, flag }).collect(),
    }
}

/// `EventSave.scenario_board_recs` of the login save: the boards of running events.
pub fn recs(p: &Player) -> Vec<activity::ScenarioBoard> {
    let running = crate::event::running(crate::api::now());
    boards().values().filter(|b| running.contains(&b.event)).map(|b| record(p, b)).collect()
}

/// `GET gs/event/scenario_board/{event}` -> `ScenarioBoard{event_id, points}`
/// (`CustomProtocol.GetChessboardEvent`, sent by `UI_ScenarioMain.OpenUI`).
pub async fn get(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, UrlPath(event): UrlPath<u32>) -> Reply {
    let id = player_id(&acc, &headers)?;
    let res = players.with(id, |p| match boards().get(&event) {
        Some(b) => record(p, b),
        None => activity::ScenarioBoard { event_id: event, points: vec![] },
    });
    Ok(ok(&res))
}

/// `POST gs/event/scenario_board/unlock`, `ScenarioBoardUnlockRequest{event_id, point_id}` ->
/// `ScenarioBoardUnlockResponse{point, scenario_missions}` (`CustomProtocol.AskScenarioBoardUnlock`).
/// The client takes the point's cost in action items and, for a prize point, shows and adds its
/// rewards itself (`UI_Chessboard.AfterUnlockAnime`); the server does the same.
pub async fn unlock(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::ScenarioBoardUnlockRequest = decode(&headers, &body)?;
    let res = players.with(id, |p| unlock_in(p, req.event_id, req.point_id));
    match res {
        Ok(flag) => {
            println!("event/scenario_board/unlock: event {} point {} -> flag {flag}", req.event_id, req.point_id);
            let scenario_missions = players.with(id, |p| crate::scenario_deed::recs(p));
            Ok(ok(&activity::ScenarioBoardUnlockResponse {
                point: Some(activity::ScenarioBoardPoint { id: req.point_id, flag }),
                scenario_missions,
            }))
        }
        Err(why) => {
            println!("event/scenario_board/unlock: event {} point {} refused: {why}", req.event_id, req.point_id);
            Err(fail(StatusCode::BAD_REQUEST, why))
        }
    }
}

fn unlock_in(p: &mut Player, event: u32, point: u32) -> Result<u32, &'static str> {
    let board = boards().get(&event).ok_or("no such board")?;
    let pt = board.points.get(&point).ok_or("no such point")?;
    let f = flags(p, board);
    if f.get(&point).is_some_and(|x| x & UNLOCKED != 0) {
        return Err("already unlocked");
    }
    // every previous point must be finished (`UI_Chessboard.ClickedPointObj` names the first that
    // is not)
    if !pt.pre.iter().all(|x| f.get(x).is_some_and(|y| y & FINISHED != 0)) {
        return Err("a previous point is not finished");
    }
    let held = p.items.entry(board.item).or_default();
    if *held < pt.cost {
        return Err("too few action items");
    }
    *held -= pt.cost;
    let flag = if matches!(pt.kind, PRIZE | BIG_PRIZE) {
        for w in &pt.rewards {
            p.give(&model::Prize { kind: w.kind, rarity: w.rarity, pra1: w.pra1, pra2: w.pra2 });
        }
        UNLOCKED | FINISHED | REWARDED
    } else {
        UNLOCKED
    };
    p.board_points.entry(event).or_default().insert(point, flag);
    if flag & FINISHED != 0 {
        crate::scenario_deed::count(p, crate::scenario_deed::BOARD_PLAYS, event, 1);
    }
    Ok(flag)
}

/// A board battle or stage played: as `CustomProtocol.AskStageEnd`'s reply handler does, the
/// unlocked points that play `stage` are finished (bit 1) whether the battle was won or lost, and
/// cleared (bit 2, "CLEAR") only when won. A loss still opens the next points.
pub fn stage_ended(p: &mut Player, stage: u32, won: bool) {
    let running = crate::event::running(crate::api::now());
    for b in boards().values().filter(|b| running.contains(&b.event)) {
        for pt in b.points.values().filter(|pt| matches!(pt.kind, BATTLE | STAGE) && pt.param == stage) {
            let Some(f) = p.board_points.get_mut(&b.event).and_then(|m| m.get_mut(&pt.id)) else { continue };
            if *f & UNLOCKED == 0 {
                continue;
            }
            let newly = *f & FINISHED == 0;
            *f |= FINISHED;
            if won {
                *f |= REWARDED;
            }
            println!("board {}: point {} played by stage {stage} (won {won}), flag {}", b.event, pt.id, *f);
            if newly {
                crate::scenario_deed::count(p, crate::scenario_deed::BOARD_PLAYS, b.event, 1);
            }
        }
    }
}

/// A catch game played: finishes the unlocked catch points of the stage on the running board the
/// catch game belongs to (Event_C main event, 143 for catch game 144), and clears them when
/// `cleared`, as `CustomProtocol.SendCatchGameEnd`'s reply handler does for the selected point
/// (bit 1 always, bit 2 when `item_num` reaches the stage's limit).
pub fn catch_ended(p: &mut Player, catch_event: u32, stage: u32, cleared: bool) {
    let running = crate::event::running(crate::api::now());
    let main = crate::event::events().get(&catch_event).map(|e| e.main).unwrap_or(0);
    for b in boards().values().filter(|b| running.contains(&b.event) && (main == 0 || b.event == main)) {
        for pt in b.points.values().filter(|pt| pt.kind == CATCH && pt.param == stage) {
            let Some(f) = p.board_points.get_mut(&b.event).and_then(|m| m.get_mut(&pt.id)) else { continue };
            if *f & UNLOCKED == 0 {
                continue;
            }
            let newly = *f & FINISHED == 0;
            *f |= FINISHED;
            if cleared {
                *f |= REWARDED;
            }
            println!("board {}: point {} played by catch stage {stage} -> flag {}", b.event, pt.id, *f);
            if newly {
                crate::scenario_deed::count(p, crate::scenario_deed::BOARD_PLAYS, b.event, 1);
            }
        }
    }
}

/// For a rerun: forgets the event's board. Returns how many points were open.
pub fn forget(p: &mut Player, event: u32) -> usize {
    p.board_points.remove(&event).map(|m| m.len()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn board_of_event_143() {
        let dir = Path::new("../local/tables");
        if !dir.join("ScenarioBoard_C.bytes").exists() {
            return;
        }
        let b = read(dir).unwrap();
        assert_eq!(b.len(), 8);
        let board = &b[&143];
        assert_eq!((board.item, board.points.len()), (50085, 51));
        let _ = BOARDS.set(b);
        let board = &boards()[&143];
        let mut p = Player::default();
        p.items.insert(50085, 10);
        // 459 needs the start point 457 (always finished) and pays 30 gems
        let gems = p.gamept_free;
        assert_eq!(unlock_in(&mut p, 143, 459), Ok(7));
        assert_eq!(p.gamept_free, gems + 30);
        assert_eq!(p.items[&50085], 9);
        assert!(unlock_in(&mut p, 143, 459).is_err(), "once");
        // 461 is a battle (stage 50801) after 459: open, then finished by the stage
        assert_eq!(unlock_in(&mut p, 143, 461), Ok(UNLOCKED));
        assert!(unlock_in(&mut p, 143, 463).is_err(), "463 needs 461 finished");
        let run = crate::event::events().get(&143).map(|e| e.start).unwrap_or(0);
        if run > 0 && crate::event::running(crate::api::now()).contains(&143) {
            // a loss finishes the point (the next points open), a later win clears it
            stage_ended(&mut p, 50801, false);
            assert_eq!(p.board_points[&143][&461], UNLOCKED | FINISHED);
            stage_ended(&mut p, 50801, true);
            assert_eq!(p.board_points[&143][&461], UNLOCKED | FINISHED | REWARDED);
        }
        p.items.insert(50085, 0);
        assert!(unlock_in(&mut p, 143, 458).is_err(), "no items");
        // a catch point of stage 122, once unlocked, is finished by a play and cleared by a cleared one
        let catch_pt = board.points.values().find(|pt| pt.kind == CATCH && pt.param == 122).map(|pt| pt.id).unwrap();
        p.board_points.entry(143).or_default().insert(catch_pt, UNLOCKED);
        if crate::event::running(crate::api::now()).contains(&143) {
            catch_ended(&mut p, 144, 122, false);
            assert_eq!(p.board_points[&143][&catch_pt], UNLOCKED | FINISHED);
            catch_ended(&mut p, 144, 122, true);
            assert_eq!(p.board_points[&143][&catch_pt], UNLOCKED | FINISHED | REWARDED);
        }
        let _ = board;
    }
}
