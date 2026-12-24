//! The push-block puzzle of the DMMD event (event type 25 "DmmdSokoban", specs/sokoban.md). Its
//! doors ("entrances") stand on the DMMD explore map (`UI_EventMapSP`); each opens once for the
//! event's key item, then lists its levels (`UI_SokobanQuest`). A level is played on the client
//! (`UI_SokobanGame`) between `start` and `end`; its first clear pays the level's reward.
//! Records come only from the login save (`EventSave.sokoban_recs`); there is no GET.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};

use crate::accounts::Accounts;
use crate::api::{decode, fail, ok};
use crate::pb::{activity, model};
use crate::player::{Player, Players, Reply, player_id};
use crate::tables::{Rd, Reward};

pub struct Entrance {
    /// key items it takes to open
    pub cost: u32,
}

pub struct Level {
    /// the level that must be cleared first, 0 for none
    pub prev: u32,
    pub entrance: u32,
    /// opens at this time (game-local date in the table; the client locks it until then)
    pub open: i64,
    /// a story stage the first clear unlocks (the "egg"; the client plays it with the stage calls)
    pub story: u32,
    /// the first clear's reward (kind 0 = none)
    pub reward: Reward,
}

pub struct Puzzle {
    pub event: u32,
    /// the key item doors are opened with
    pub key: u32,
    pub entrances: BTreeMap<u32, Entrance>,
    pub levels: BTreeMap<u32, Level>,
}

/// Saved progress of one event's puzzle.
#[derive(Clone, Default, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Rec {
    #[serde(default)]
    pub entrances: BTreeSet<u32>,
    #[serde(default)]
    pub cleared: BTreeSet<u32>,
}

static PUZZLES: OnceLock<BTreeMap<u32, Puzzle>> = OnceLock::new();

pub fn puzzles() -> &'static BTreeMap<u32, Puzzle> {
    PUZZLES.get_or_init(BTreeMap::new)
}

pub fn load(dir: &Path) {
    let s = match read(dir) {
        Ok(s) => {
            crate::detail!(
                "sokoban: {:?}",
                s.values().map(|p| (p.event, p.entrances.len(), p.levels.len())).collect::<Vec<_>>()
            );
            s
        }
        Err(e) => {
            crate::detail!("sokoban: not loaded ({e})");
            BTreeMap::new()
        }
    };
    let _ = PUZZLES.set(s);
}

/// Sokoban_C (`GData.LoadSokobanData`): blocks of i32 n, then n puzzles: u16 event, u16 music,
/// u16 menu background, u16 key item, u8 help id; i32 count and entrances of u16 id, u16 title
/// text, u16 keys to open, string picture (u16 length, bytes); i32 count and 31-byte levels of
/// u16 id, u16 title text, u16 previous level, u16 entrance, u8 boss flag, open date (5 x u16),
/// u16 story stage, 10-byte reward.
fn read(dir: &Path) -> Result<BTreeMap<u32, Puzzle>, String> {
    let b = std::fs::read(dir.join("Sokoban_C.bytes")).map_err(|e| format!("Sokoban_C: {e}"))?;
    let mut r = Rd { b: &b, p: 0 };
    let mut out = BTreeMap::new();
    while r.p < b.len() {
        for _ in 0..r.i32()? {
            let event = r.u16()?;
            r.take(2 + 2)?;
            let key = r.u16()?;
            r.u8()?;
            let mut entrances = BTreeMap::new();
            for _ in 0..r.i32()? {
                let id = r.u16()?;
                r.u16()?;
                let cost = r.u16()?;
                r.string()?;
                entrances.insert(id, Entrance { cost });
            }
            let mut levels = BTreeMap::new();
            for _ in 0..r.i32()? {
                let id = r.u16()?;
                r.u16()?;
                let prev = r.u16()?;
                let entrance = r.u16()?;
                r.u8()?;
                let open = r.date()?;
                let story = r.u16()?;
                let reward = crate::alchemy::reward(&mut r)?;
                levels.insert(id, Level { prev, entrance, open, story, reward });
            }
            out.insert(event, Puzzle { event, key, entrances, levels });
        }
    }
    Ok(out)
}

/// The key items of running puzzles, kept full by `shop::top_up`.
pub fn cost_items() -> Vec<u32> {
    let running = crate::event::running(crate::api::now());
    puzzles().values().filter(|s| running.contains(&s.event) && s.key != 0).map(|s| s.key).collect()
}

fn record(event: u32, rec: &Rec) -> activity::SokobanRec {
    activity::SokobanRec {
        event_id: event,
        entrance_recs: rec.entrances.iter().map(|&entrance_id| activity::SokobanEntranceRec { entrance_id, unlocked: true }).collect(),
        level_recs: rec.cleared.iter().map(|&level_id| activity::SokobanLevelRec { level_id, cleared: true }).collect(),
    }
}

/// `EventSave.sokoban_recs` of the login save (`GData.SetSokobanData`): the puzzles of running
/// events, and any other puzzle with progress.
pub fn recs(p: &Player) -> Vec<activity::SokobanRec> {
    let running = crate::event::running(crate::api::now());
    let mut ids: BTreeSet<u32> = puzzles().keys().filter(|e| running.contains(e)).copied().collect();
    ids.extend(p.sokoban.keys().copied());
    ids.into_iter().map(|e| record(e, p.sokoban.get(&e).unwrap_or(&Rec::default()))).collect()
}

/// For a rerun: forgets the event's puzzle. Returns how many doors and levels it had.
pub fn forget(p: &mut Player, event: u32) -> usize {
    p.sokoban.remove(&event).map(|r| r.entrances.len() + r.cleared.len()).unwrap_or(0)
}

fn running(event: u32) -> Result<&'static Puzzle, &'static str> {
    let s = puzzles().get(&event).ok_or("no such puzzle")?;
    if !crate::event::running(crate::api::now()).contains(&event) {
        return Err("the event is not running");
    }
    Ok(s)
}

/// `POST gs/event/minigame/sokoban/unlock`, `SokobanUnlockRequest{event_id, entrance_id}` ->
/// `SokobanUnlockResponse{event_id, entrance_rec, key_num}` (`CustomProtocol.SendSokobanUnlock`,
/// from `UI_EventMapSP.AskUnlockSokobanEntrance` after the client's own key check). The client
/// marks the door as `entrance_rec` says and sets its key count to `key_num`.
pub async fn unlock(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::SokobanUnlockRequest = decode(&headers, &body)?;
    let res = players.with(id, |p| running(req.event_id).and_then(|s| unlock_in(p, s, req.entrance_id)));
    match res {
        Ok(r) => {
            println!("sokoban/unlock: event {} door {} open, {} keys left", req.event_id, req.entrance_id, r.key_num);
            Ok(ok(&r))
        }
        Err(why) => {
            println!("sokoban/unlock: event {} door {} refused: {why}", req.event_id, req.entrance_id);
            Err(fail(StatusCode::BAD_REQUEST, why))
        }
    }
}

fn unlock_in(p: &mut Player, s: &Puzzle, entrance: u32) -> Result<activity::SokobanUnlockResponse, &'static str> {
    let e = s.entrances.get(&entrance).ok_or("no such door")?;
    let open = p.sokoban.get(&s.event).is_some_and(|r| r.entrances.contains(&entrance));
    if !open {
        let held = p.items.entry(s.key).or_default();
        if *held < e.cost {
            return Err("too few keys");
        }
        *held -= e.cost;
        p.sokoban.entry(s.event).or_default().entrances.insert(entrance);
    }
    Ok(activity::SokobanUnlockResponse {
        event_id: s.event,
        entrance_rec: Some(activity::SokobanEntranceRec { entrance_id: entrance, unlocked: true }),
        key_num: p.items.get(&s.key).copied().unwrap_or(0),
    })
}

/// A level may be played: it exists, its door is open and its previous level is cleared. Its open
/// date is left to the client (`DmmdSokobanStageItemView.ApplyDateLocking`), which reads it from
/// its own Sokoban_C.
fn playable<'a>(p: &Player, s: &'a Puzzle, level: u32) -> Result<&'a Level, &'static str> {
    let l = s.levels.get(&level).ok_or("no such level")?;
    let rec = p.sokoban.get(&s.event);
    let door = s.entrances.get(&l.entrance).map_or(0, |e| e.cost);
    if door > 0 && !rec.is_some_and(|r| r.entrances.contains(&l.entrance)) {
        return Err("its door is closed");
    }
    if l.prev != 0 && !rec.is_some_and(|r| r.cleared.contains(&l.prev)) {
        return Err("the previous level is not cleared");
    }
    Ok(l)
}

/// `POST gs/event/minigame/sokoban/start`, `SokobanStartRequest{event_id, level_id}` ->
/// `SokobanStartResponse{event_id, level_id, sn}` (`CustomProtocol.SendSokobanStart`, from the
/// level list and from "Next"). The client keeps `sn` and sends it back with `end`.
pub async fn start(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::SokobanStartRequest = decode(&headers, &body)?;
    let res = players.with(id, |p| running(req.event_id).and_then(|s| playable(p, s, req.level_id).map(|l| l.open)));
    if let Ok(open) = res {
        let open = open + crate::event::rerun_shift(req.event_id);
        if open > crate::api::now() {
            println!("sokoban/start: level {} opens at {open} by the table (moved with a rerun); allowed", req.level_id);
        }
    }
    if let Err(why) = res {
        println!("sokoban/start: event {} level {} refused: {why}", req.event_id, req.level_id);
        return Err(fail(StatusCode::BAD_REQUEST, why));
    }
    let sn = format!("SK{}{}", req.level_id, crate::api::now());
    println!("sokoban/start: player {id} plays level {} of event {} as {sn}", req.level_id, req.event_id);
    Ok(ok(&activity::SokobanStartResponse { event_id: req.event_id, level_id: req.level_id, sn }))
}

/// `POST gs/event/minigame/sokoban/end`, `SokobanEndRequest{event_id, level_id, sn, cleared}` ->
/// `SokobanEndResponse{event_id, level_rec, first_clear, scenario_missions, prizes}`
/// (`CustomProtocol.SendSokobanEnd`, sent on a win with `cleared` and on leaving a level without
/// it). The client sets the level's cleared flag to `level_rec.cleared` (so a lost replay must
/// keep a cleared level cleared), adds each prize itself and, on a first clear, shows the level's
/// reward and its story stage from its own table. The result is trusted; `sn` is not checked.
pub async fn end(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::SokobanEndRequest = decode(&headers, &body)?;
    let res = players.with(id, |p| {
        let r = running(req.event_id).and_then(|s| end_in(p, s, req.level_id, req.cleared))?;
        Ok::<_, &'static str>(activity::SokobanEndResponse { scenario_missions: crate::scenario_deed::recs(p), ..r })
    });
    match res {
        Ok(r) => {
            println!(
                "sokoban/end: player {id} event {} level {} cleared {} (first clear {}, {} prizes, sn {})",
                req.event_id,
                req.level_id,
                req.cleared,
                r.first_clear,
                r.prizes.len(),
                req.sn
            );
            Ok(ok(&r))
        }
        Err(why) => {
            println!("sokoban/end: event {} level {} refused: {why}", req.event_id, req.level_id);
            Err(fail(StatusCode::BAD_REQUEST, why))
        }
    }
}

fn end_in(p: &mut Player, s: &Puzzle, level: u32, cleared: bool) -> Result<activity::SokobanEndResponse, &'static str> {
    let l = playable(p, s, level)?;
    let was = p.sokoban.get(&s.event).is_some_and(|r| r.cleared.contains(&level));
    let first_clear = cleared && !was;
    let mut prizes = vec![];
    if first_clear {
        p.sokoban.entry(s.event).or_default().cleared.insert(level);
        if l.story != 0 {
            println!("sokoban: level {level} unlocks story stage {} (the client plays it with the stage calls)", l.story);
        }
        if l.reward.kind != 0 {
            let z = model::Prize { kind: l.reward.kind, rarity: l.reward.rarity, pra1: l.reward.pra1, pra2: l.reward.pra2 };
            p.give(&z);
            prizes.push(z);
        }
    }
    Ok(activity::SokobanEndResponse {
        event_id: s.event,
        level_rec: Some(activity::SokobanLevelRec { level_id: level, cleared: was || cleared }),
        first_clear,
        scenario_missions: vec![],
        prizes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sokoban_c_reads_to_the_end() {
        let dir = Path::new("../local/tables");
        if !dir.join("Sokoban_C.bytes").exists() {
            return;
        }
        let all = read(dir).unwrap();
        assert_eq!(all.keys().copied().collect::<Vec<_>>(), vec![138]);
        let s = &all[&138];
        assert_eq!((s.key, s.entrances.len(), s.levels.len()), (50071, 4, 16));
        assert!(s.entrances.values().all(|e| e.cost == 1));
        let l1 = &s.levels[&1];
        assert_eq!((l1.prev, l1.entrance, l1.story), (0, 1, 0));
        assert_eq!((l1.reward.kind, l1.reward.rarity, l1.reward.pra1, l1.reward.pra2), (4, 4, 54229, 1));
        assert_eq!(l1.open, crate::tables::local_to_unix(2026, 10, 1, 15, 0));
        let l2 = &s.levels[&2];
        assert_eq!((l2.prev, l2.reward.kind, l2.reward.pra1, l2.reward.pra2), (1, 2, 1, 100));
        let l3 = &s.levels[&3];
        assert_eq!((l3.prev, l3.story, l3.reward.kind), (2, 55204, 0));
        let l16 = &s.levels[&16];
        assert_eq!((l16.prev, l16.entrance, l16.reward.pra1), (15, 4, 63091));
    }

    fn puzzle() -> Puzzle {
        let rw = |kind, pra1, pra2| Reward { kind, rarity: 0, pra1, pra2 };
        let lv = |prev, entrance, reward| Level { prev, entrance, open: 0, story: 0, reward };
        Puzzle {
            event: 138,
            key: 50071,
            entrances: BTreeMap::from([(1, Entrance { cost: 1 }), (2, Entrance { cost: 1 })]),
            levels: BTreeMap::from([(1, lv(0, 1, rw(2, 1, 100))), (2, lv(1, 1, rw(0, 0, 0))), (5, lv(0, 2, rw(1, 0, 500)))]),
        }
    }

    #[test]
    fn doors_levels_and_first_clears() {
        let s = puzzle();
        let mut p = Player::default();
        assert_eq!(playable(&p, &s, 1).err(), Some("its door is closed"));
        assert_eq!(unlock_in(&mut p, &s, 1).err(), Some("too few keys"));
        p.items.insert(50071, 3);
        let r = unlock_in(&mut p, &s, 1).unwrap();
        assert_eq!((r.key_num, r.entrance_rec.unwrap().unlocked), (2, true));
        // opening an open door again costs nothing
        assert_eq!(unlock_in(&mut p, &s, 1).unwrap().key_num, 2);
        assert!(unlock_in(&mut p, &s, 9).is_err(), "no such door");
        assert_eq!(playable(&p, &s, 2).err(), Some("the previous level is not cleared"));
        // leaving level 1 without a clear changes nothing
        let r = end_in(&mut p, &s, 1, false).unwrap();
        assert!(!r.first_clear && r.prizes.is_empty() && !r.level_rec.unwrap().cleared);
        let gems = p.gamept_free;
        let r = end_in(&mut p, &s, 1, true).unwrap();
        assert!(r.first_clear && r.level_rec.unwrap().cleared);
        assert_eq!(r.prizes, vec![model::Prize { kind: 2, rarity: 0, pra1: 1, pra2: 100 }]);
        assert_eq!(p.gamept_free, gems + 100);
        // level 2 has no reward: a first clear with no prizes
        let r = end_in(&mut p, &s, 2, true).unwrap();
        assert!(r.first_clear && r.prizes.is_empty());
        // a second clear pays nothing; a lost replay keeps the level cleared
        let r = end_in(&mut p, &s, 1, true).unwrap();
        assert!(!r.first_clear && r.prizes.is_empty());
        let r = end_in(&mut p, &s, 1, false).unwrap();
        assert!(r.level_rec.unwrap().cleared);
        assert!(playable(&p, &s, 2).is_ok());
        assert_eq!(
            record(138, &p.sokoban[&138]),
            activity::SokobanRec {
                event_id: 138,
                entrance_recs: vec![activity::SokobanEntranceRec { entrance_id: 1, unlocked: true }],
                level_recs: vec![
                    activity::SokobanLevelRec { level_id: 1, cleared: true },
                    activity::SokobanLevelRec { level_id: 2, cleared: true }
                ],
            }
        );
        assert_eq!(playable(&p, &s, 5).err(), Some("its door is closed"));
        assert_eq!(forget(&mut p, 138), 3);
        assert!(!p.sokoban.contains_key(&138));
    }
}
