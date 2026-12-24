//! The Item making minigame (specs/makeitem.md): Event_C kind 16 "MakeItem", a sub-event of a
//! common event (kind 12). In 5.6.0 the only data is event 66 under common event 65 (2024-09-26 to
//! 2024-10-24, exchange to 10-31). The quest screen's Feature button of the common event opens
//! `UI_MakeStage` for the sub-event once its unlock stage (Event_C parm2, 49701) is cleared.
//!
//! A play costs the event's spend item (40056 x 5). The game (`UI_MakeGame`) is played on the
//! client, which reports the score. Each play pays the event's score reward once per point (event
//! points of 66) and the "finish" reward of the score level reached (MakeItem_C level rows); the
//! first time a level is reached pays its pass reward (`clear_prizes`). Once the best score
//! reaches the event's auto level, plays can be skipped (sweep, up to 99 at once): each skipped
//! play counts as a play at the best score. The record keeps the highest level reached (`flag`),
//! the best score and the total of all scores; the common event's screen shows the total
//! (`event/makeitem/total`).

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
use crate::tables::{Rd, Reward};

/// Most plays one skip may count (`UI_MakeStage.SKIP_MAX_COUNT`).
pub const SKIP_MAX: u32 = 99;

/// One score level (`TMakeItemLvData`).
pub struct Level {
    pub lv: u32,
    /// score needed
    pub score: u32,
    /// paid the first time the level is reached
    pub pass: Option<Reward>,
    /// paid by every play that ends at this level
    pub finish: Option<Reward>,
}

/// One event's data (`TMakeItemEventData`).
pub struct Game {
    pub event: u32,
    /// level from which plays can be skipped (`autoLv`)
    pub auto_lv: u32,
    /// paid once per play
    pub spend: Reward,
    /// paid once per point scored (pra2 per point)
    pub reward: Reward,
    /// in level order
    pub levels: Vec<Level>,
}

/// A player's record for one event (`MakeItemStageRec`).
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rec {
    /// highest level index reached
    #[serde(default)]
    pub flag: u32,
    #[serde(default)]
    pub best: u32,
    #[serde(default)]
    pub total: u64,
}

/// The play in progress (`event/makeitem/start`).
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Try {
    pub event: u32,
    /// plays skipped (0 = a real play)
    pub auto: u32,
    pub sn: u64,
}

static GAMES: OnceLock<BTreeMap<u32, Game>> = OnceLock::new();

fn games() -> &'static BTreeMap<u32, Game> {
    GAMES.get_or_init(|| {
        // tests run in any order: whichever touches the data first loads the real tables
        #[cfg(test)]
        if let Ok(g) = read(Path::new("../local/tables")) {
            return g;
        }
        BTreeMap::new()
    })
}

pub fn load(dir: &Path) {
    let g = match read(dir) {
        Ok(g) => {
            for x in g.values() {
                let lv: Vec<(u32, u32)> = x.levels.iter().map(|l| (l.lv, l.score)).collect();
                crate::detail!(
                    "item making: event {}, play costs item {} x {}, levels (lv, score) {lv:?}, skip from level {}",
                    x.event, x.spend.pra1, x.spend.pra2, x.auto_lv
                );
            }
            g
        }
        Err(e) => {
            crate::detail!("item making: not loaded ({e})");
            BTreeMap::new()
        }
    };
    let _ = GAMES.set(g);
}

/// MakeItem_C (`GData.LoadMakeItemData`): i32 n events of u16 event, 4 x u16 mini spine, u8 spine
/// position random, u8 music speed-up, u8 auto level, u16 stage music, stage background, game
/// music, game background, u16 start speed, u8 start hp, spend item (10-byte reward), score reward;
/// i32 n level rows of u16 event, u8 level, u16 score, pass reward, finish reward; i32 n speed rows
/// of u16 event, u16 score, u16 added speed (/100), u16 probability, u8 guaranteed.
fn read(dir: &Path) -> Result<BTreeMap<u32, Game>, String> {
    let b = std::fs::read(dir.join("MakeItem_C.bytes")).map_err(|e| format!("MakeItem_C: {e}"))?;
    let mut r = Rd { b: &b, p: 0 };
    let mut out = BTreeMap::new();
    for _ in 0..r.i32()? {
        let event = r.u16()?;
        r.take(4 * 2 + 1 + 1)?;
        let auto_lv = r.u8()?;
        r.take(4 * 2 + 2 + 1)?;
        let spend = crate::alchemy::reward(&mut r)?;
        let reward = crate::alchemy::reward(&mut r)?;
        out.insert(event, Game { event, auto_lv, spend, reward, levels: vec![] });
    }
    let some = |w: Reward| (w.kind != 0).then_some(w);
    for _ in 0..r.i32()? {
        let event = r.u16()?;
        let lv = r.u8()?;
        let score = r.u16()?;
        let pass = some(crate::alchemy::reward(&mut r)?);
        let finish = some(crate::alchemy::reward(&mut r)?);
        if let Some(g) = out.get_mut(&event) {
            g.levels.push(Level { lv, score, pass, finish });
        }
    }
    for _ in 0..r.i32()? {
        r.take(9)?;
    }
    if r.p != b.len() {
        return Err(format!("MakeItem_C: {} bytes left over", b.len() - r.p));
    }
    for g in out.values_mut() {
        g.levels.sort_by_key(|l| l.lv);
    }
    Ok(out)
}

impl Game {
    /// Index of the level a score reaches (`UI_MakeGame.CheckSocreToStar`: the next level is
    /// reached while its score is at most the score).
    pub fn level_of(&self, score: u32) -> u32 {
        let mut i = 0;
        while i + 1 < self.levels.len() && self.levels[i + 1].score <= score {
            i += 1;
        }
        i as u32
    }
}

/// The game of `event` (the make-item event, or its common event for the total) while it runs.
fn running_game(event: u32) -> Result<&'static Game, &'static str> {
    let g = games()
        .get(&event)
        .or_else(|| games().values().find(|g| crate::event::events().get(&g.event).is_some_and(|r| r.main == event && r.main != g.event)))
        .ok_or("no such item making event")?;
    if !crate::event::running(crate::api::now()).contains(&g.event) {
        return Err("the event is not running");
    }
    Ok(g)
}

/// The spend items of running events, kept full (shop::top_up).
pub fn cost_items() -> Vec<u32> {
    let running = crate::event::running(crate::api::now());
    games().values().filter(|g| running.contains(&g.event) && g.spend.kind == 4).map(|g| g.spend.pra1).collect()
}

/// The record message; `event_id` is always set, so the reply is never empty.
fn record(p: &Player, event: u32) -> activity::MakeItemEventRec {
    let r = p.make_item.get(&event).copied().unwrap_or_default();
    activity::MakeItemEventRec { event_id: event, rec: Some(activity::MakeItemStageRec { flag: r.flag, best: r.best, total: r.total }) }
}

/// For a rerun: forgets the event's record. Returns how many records went.
pub fn forget(p: &mut Player, event: u32) -> usize {
    if p.make_item_try.is_some_and(|t| t.event == event) {
        p.make_item_try = None;
    }
    usize::from(p.make_item.remove(&event).is_some())
}

fn refuse(call: &str, why: &str) -> axum::response::Response {
    println!("event/makeitem/{call}: refused: {why}");
    fail(StatusCode::BAD_REQUEST, why)
}

/// `GET gs/event/makeitem/{event}` -> `MakeItemEventRec{event_id, rec{flag, best, total}}`
/// (`CustomProtocol.GetMakeItemData`, sent by `UI_MakeStage.OpenMakeStage` when the screen opens
/// and again after each play).
pub async fn get(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, UrlPath(event): UrlPath<u32>) -> Reply {
    let id = player_id(&acc, &headers)?;
    let g = running_game(event).map_err(|w| refuse("", w))?;
    Ok(ok(&players.with(id, |p| record(p, g.event))))
}

/// `POST gs/event/makeitem/total`, `GetMakeItemTotalScoreRequest{event_id}` ->
/// `GetMakeItemTotalScoreResponse{total_score}` (`CustomProtocol.GetMakeGameTotalScore`, sent by
/// the common event's screen `UI_MakeMain.OpenUI` with its sub-event id; shown on its score bar).
pub async fn total(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::GetMakeItemTotalScoreRequest = decode(&headers, &body)?;
    let g = running_game(req.event_id).map_err(|w| refuse("total", w))?;
    let total_score = players.with(id, |p| p.make_item.get(&g.event).map_or(0, |r| r.total));
    Ok(ok(&activity::GetMakeItemTotalScoreResponse { total_score }))
}

/// `POST gs/event/makeitem/start`, `MakeItemGameStartRequest{event_id, auto_count}` ->
/// `MakeItemGameStartResponse{event_id, stage_id, sn}` (`UI_MakeStage.ClickChallegeBtn` with
/// auto_count 0, or the skip window's OK with the count chosen). The client uses only `sn`.
pub async fn start(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::MakeItemGameStartRequest = decode(&headers, &body)?;
    let g = running_game(req.event_id).map_err(|w| refuse("start", w))?;
    let res = players.with(id, |p| start_in(p, g, req.auto_count)).map_err(|w| refuse("start", w))?;
    println!("event/makeitem/start: player {id} event {} skip {} as {}", g.event, req.auto_count, res.sn);
    Ok(ok(&res))
}

fn start_in(p: &mut Player, g: &Game, auto: u32) -> Result<activity::MakeItemGameStartResponse, &'static str> {
    let r = p.make_item.get(&g.event).copied().unwrap_or_default();
    if auto > SKIP_MAX {
        return Err("too many plays to skip");
    }
    if auto > 0 && r.flag < g.auto_lv {
        return Err("skipping needs a higher level");
    }
    if g.spend.kind == 4 && p.items.get(&g.spend.pra1).copied().unwrap_or(0) < g.spend.pra2.saturating_mul(auto.max(1)) {
        return Err("not enough items");
    }
    let sn = u64::from_str_radix(&crate::api::random_hex(8), 16).unwrap_or(1) | 1;
    p.make_item_try = Some(Try { event: g.event, auto, sn });
    Ok(activity::MakeItemGameStartResponse { event_id: g.event, stage_id: 1, sn })
}

/// `POST gs/event/makeitem/end`, `MakeItemGameEndRequest{event_id, score, auto_count, a, b, c, d}`
/// -> `MakeItemGameEndResponse{event_id, score, prizes, clear_prizes}` (`UI_MakeGame.FixedUpdate`
/// at game over, or the skip window after its start). `a` is an MD5 check value, `b` the play time,
/// `c` a random number and `d` the click count (not checked). The client adds every prize and
/// clear prize itself (`GFunction.AddReward`) and takes the spend item x max(auto_count, 1) from
/// its bag; the server does the same. A skip counts each play at the best score.
pub async fn end(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::MakeItemGameEndRequest = decode(&headers, &body)?;
    let g = running_game(req.event_id).map_err(|w| refuse("end", w))?;
    let res = players
        .with(id, |p| {
            match p.make_item_try {
                Some(t) if t.event == g.event && t.auto == req.auto_count => {}
                _ => return Err("no such play"),
            }
            p.make_item_try = None;
            end_in(p, g, req.auto_count, req.score)
        })
        .map_err(|w| refuse("end", w))?;
    println!(
        "event/makeitem/end: player {id} event {} skip {} score {} -> {} prizes, {} clear prizes",
        g.event,
        req.auto_count,
        res.score,
        res.prizes.len(),
        res.clear_prizes.len()
    );
    Ok(ok(&res))
}

fn end_in(p: &mut Player, g: &Game, auto: u32, score: u32) -> Result<activity::MakeItemGameEndResponse, &'static str> {
    let plays = auto.max(1);
    let cost = g.spend.pra2.saturating_mul(plays);
    if g.spend.kind == 4 {
        let have = p.items.entry(g.spend.pra1).or_default();
        if *have < cost {
            return Err("not enough items");
        }
        *have -= cost;
    }
    let r = p.make_item.entry(g.event).or_default();
    let score = if auto > 0 { r.best } else { score };
    let level = g.level_of(score);
    let mut clear_prizes = vec![];
    for l in g.levels.iter().take(level as usize + 1).skip(r.flag as usize + 1) {
        clear_prizes.extend(l.pass.as_ref().map(|w| crate::shop::prize(w, 1)));
    }
    let mut prizes = vec![];
    if score > 0 && g.reward.kind != 0 {
        prizes.push(crate::shop::prize(&g.reward, score.saturating_mul(plays)));
    }
    if let Some(w) = g.levels.get(level as usize).and_then(|l| l.finish.as_ref()) {
        prizes.push(crate::shop::prize(w, plays));
    }
    r.flag = r.flag.max(level);
    r.best = r.best.max(score);
    r.total = r.total.saturating_add(u64::from(score) * u64::from(plays));
    let res = activity::MakeItemGameEndResponse { event_id: g.event, score, prizes, clear_prizes };
    for z in res.prizes.iter().chain(&res.clear_prizes) {
        p.give(z);
    }
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pb::model;

    fn game_66() -> Option<Game> {
        let dir = Path::new("../local/tables");
        if !dir.join("MakeItem_C.bytes").exists() {
            return None;
        }
        read(dir).unwrap().remove(&66)
    }

    fn list(v: &[model::Prize]) -> Vec<(u32, u32, u32)> {
        v.iter().map(|z| (z.kind, z.pra1, z.pra2)).collect()
    }

    #[test]
    fn table_of_event_66() {
        let Some(g) = game_66() else { return };
        assert_eq!((g.event, g.auto_lv), (66, 1));
        assert_eq!((g.spend.kind, g.spend.pra1, g.spend.pra2), (4, 40056, 5));
        assert_eq!((g.reward.kind, g.reward.pra1, g.reward.pra2), (9, 66, 1));
        let got: Vec<(u32, u32)> = g.levels.iter().map(|l| (l.lv, l.score)).collect();
        assert_eq!(got, vec![(0, 0), (1, 1), (2, 30), (3, 60), (4, 100)]);
        let pass: Vec<Option<(u32, u32)>> = g.levels.iter().map(|l| l.pass.as_ref().map(|w| (w.kind, w.pra2))).collect();
        assert_eq!(pass, vec![None, Some((2, 50)), Some((2, 100)), Some((2, 150)), Some((2, 200))]);
        let finish: Vec<(u32, u32, u32)> = g.levels.iter().map(|l| l.finish.as_ref().map_or((0, 0, 0), |w| (w.kind, w.pra1, w.pra2))).collect();
        assert_eq!(finish, vec![(4, 40057, 2), (4, 40057, 5), (4, 40057, 10), (4, 40057, 20), (4, 40057, 25)]);
        assert_eq!([0, 1, 29, 30, 59, 60, 99, 100, 5000].map(|s| g.level_of(s)), [0, 1, 1, 2, 2, 3, 3, 4, 4]);
        assert!(games().get(&66).is_some());
    }

    #[test]
    fn plays_pay_points_finish_and_first_level_rewards_and_skips_count_the_best() {
        let Some(g) = game_66() else { return };
        let mut p = Player::default();
        let gems = p.gamept_free;
        assert!(start_in(&mut p, &g, 0).is_err(), "no 40056 yet");
        p.items.insert(40056, 100);
        assert!(start_in(&mut p, &g, 1).is_err(), "skipping needs level 1");
        let s = start_in(&mut p, &g, 0).unwrap();
        assert_eq!(p.make_item_try, Some(Try { event: 66, auto: 0, sn: s.sn }));
        assert_eq!(s.event_id, 66);

        // score 0: the level 0 finish reward only, 5 items spent
        let r = end_in(&mut p, &g, 0, 0).unwrap();
        assert_eq!((r.score, list(&r.prizes), list(&r.clear_prizes)), (0, vec![(4, 40057, 2)], vec![]));
        assert_eq!(p.items[&40056], 95);
        assert_eq!(p.make_item[&66], Rec { flag: 0, best: 0, total: 0 });

        // score 65: points, level 3 finish, pass rewards of levels 1 to 3
        let r = end_in(&mut p, &g, 0, 65).unwrap();
        assert_eq!(list(&r.prizes), vec![(9, 66, 65), (4, 40057, 20)]);
        assert_eq!(list(&r.clear_prizes), vec![(2, 1, 50), (2, 1, 100), (2, 1, 150)]);
        assert_eq!(p.make_item[&66], Rec { flag: 3, best: 65, total: 65 });
        assert_eq!(p.gamept_free, gems + 300);
        assert_eq!(p.event_points[&66], 65);
        assert_eq!(p.items[&40057], 22);

        // a lower score keeps flag and best, pays no pass reward again
        let r = end_in(&mut p, &g, 0, 40).unwrap();
        assert_eq!((list(&r.prizes), r.clear_prizes.len()), (vec![(9, 66, 40), (4, 40057, 10)], 0));
        assert_eq!(p.make_item[&66], Rec { flag: 3, best: 65, total: 105 });

        // skip 3: each at the best score 65, whatever the client sends; 15 items
        assert!(start_in(&mut p, &g, SKIP_MAX + 1).is_err());
        start_in(&mut p, &g, 3).unwrap();
        let r = end_in(&mut p, &g, 3, 999).unwrap();
        assert_eq!((r.score, list(&r.prizes), r.clear_prizes.len()), (65, vec![(9, 66, 195), (4, 40057, 60)], 0));
        assert_eq!(p.make_item[&66], Rec { flag: 3, best: 65, total: 300 });
        assert_eq!(p.items[&40056], 95 - 10 - 15);

        // reaching level 4 pays only its pass reward
        let r = end_in(&mut p, &g, 0, 120).unwrap();
        assert_eq!(list(&r.clear_prizes), vec![(2, 1, 200)]);
        let rec = record(&p, 66);
        assert_eq!((rec.event_id, rec.rec), (66, Some(activity::MakeItemStageRec { flag: 4, best: 120, total: 420 })));

        // not enough items for a big skip
        p.items.insert(40056, 14);
        assert!(start_in(&mut p, &g, 3).is_err());
        assert!(end_in(&mut p, &g, 3, 0).is_err());
        assert_eq!(p.items[&40056], 14);

        assert_eq!(forget(&mut p, 66), 1);
        assert_eq!(record(&p, 66).rec, Some(activity::MakeItemStageRec::default()));
        assert_eq!(forget(&mut p, 66), 0);
    }
}
