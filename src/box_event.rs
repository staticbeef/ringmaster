//! Box events (specs/box_event.md): Event_C kind 6, a story event in parts. Each part is a Stage_C
//! chapter with its own BoxEvent row (start time, and a part prize that 5.6.0 leaves empty); the
//! chapter row's "previous stage" field names the event. Stages are ordinary `stage/` and
//! `stage/over` plays; event points (prize kind 9) drop from the battles as in any event, and the
//! star milestones of each part go through `stage/ch_prize`.
//!
//! The client keeps a box event's stage clears apart from the other stages: login rebuilds them
//! from `Stage.box_event` only, and the event screen first asks `GET stage/box_event` and rebuilds
//! them, with the parts' star claims, from that reply.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};

use crate::accounts::Accounts;
use crate::api::{self, decode, fail, ok};
use crate::pb::{model, save, stage};
use crate::player::{Player, Players, Reply, player_id};
use crate::tables::{Rd, Reward};

/// One BoxEvent row (`TBoxEventData`): a part of a box event.
pub struct Part {
    /// the part's Stage_C chapter (its stages are `chapter + 1` to `chapter + 99`)
    pub chapter: u32,
    /// `gachaGroup`: 0 in every 5.6.0 row; no client code reads it
    pub gacha: u32,
    /// `partMaxPoint`: the count that earns the part prize; 0 (no prize) in every 5.6.0 row
    pub max: u32,
    /// `pointReward`: the part prize
    pub reward: Reward,
    /// when the part opens (the client locks the next part until then; table time, not moved)
    pub start: i64,
}

/// What the server keeps per part: the count toward the part prize and whether it was taken.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PartRec {
    pub count: u32,
    pub claimed: bool,
}

struct Data {
    /// BoxEvent rows in table order
    parts: Vec<Part>,
    /// part chapter -> its event (the Stage_C chapter row's "previous stage")
    events: BTreeMap<u32, u32>,
}

static DATA: OnceLock<Data> = OnceLock::new();

fn data() -> &'static Data {
    DATA.get_or_init(|| {
        // tests run in any order: whichever touches the data first loads the real tables
        #[cfg(test)]
        if let Ok(d) = read(Path::new("../local/tables")) {
            return d;
        }
        Data { parts: vec![], events: BTreeMap::new() }
    })
}

pub fn load(dir: &Path) {
    let d = match read(dir) {
        Ok(d) => {
            let mut by_event: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
            for p in &d.parts {
                by_event.entry(d.events.get(&p.chapter).copied().unwrap_or(0)).or_default().push(p.chapter);
            }
            crate::detail!("box events: {} parts, event -> chapters {by_event:?}", d.parts.len());
            for p in d.parts.iter().filter(|p| p.gacha != 0 || p.max != 0) {
                crate::detail!("box events: part {} has draw group {} and prize count {} (not seen in 5.6.0)", p.chapter, p.gacha, p.max);
            }
            d
        }
        Err(e) => {
            crate::detail!("box events: not loaded ({e})");
            Data { parts: vec![], events: BTreeMap::new() }
        }
    };
    let _ = DATA.set(d);
}

/// BoxEvent (`GData.LoadBoxEventData`): i32 count, then 26-byte rows of u16 chapter, u16 gacha
/// group, u16 part max point, the part prize (10 bytes) and the start date. Stage_C
/// (`GData.LoadStageData`) gives each part chapter's event: the u16 at +7 of the chapter's row.
fn read(dir: &Path) -> Result<Data, String> {
    let b = std::fs::read(dir.join("BoxEvent.bytes")).map_err(|e| format!("BoxEvent: {e}"))?;
    let mut r = Rd { b: &b, p: 0 };
    let mut parts = vec![];
    for _ in 0..r.i32()? {
        let chapter = r.u16()?.into();
        let gacha = r.u16()?.into();
        let max = r.u16()?.into();
        let reward = crate::alchemy::reward(&mut r)?;
        let start = r.date()?;
        parts.push(Part { chapter, gacha, max, reward, start });
    }
    if r.p != b.len() {
        return Err(format!("BoxEvent: {} bytes left over", b.len() - r.p));
    }
    let b = std::fs::read(dir.join("Stage_C.bytes")).map_err(|e| format!("Stage_C: {e}"))?;
    let mut r = Rd { b: &b, p: 0 };
    let mut events = BTreeMap::new();
    for _ in 0..r.i32()? {
        let id: u32 = r.u16()?.into();
        r.take(2 + 1 + 2)?; // icon, icon variant, background
        let pre: u32 = r.u16()?.into(); // previous stage; for a chapter row, its event
        r.take(1 + 4 + 1 + 2 + 2 + 1 + 1 + 2 + 2 + 2 + 3 * 10 + 1)?;
        r.string()?;
        if parts.iter().any(|p| p.chapter == id) {
            events.insert(id, pre);
        }
    }
    Ok(Data { parts, events })
}

/// The parts of box event `event`, in table order (`GData.GetBoxEventDataListByEvent`).
pub fn parts_of(event: u32) -> impl Iterator<Item = &'static Part> {
    let d = data();
    d.parts.iter().filter(move |p| d.events.get(&p.chapter) == Some(&event))
}

/// The box events (Event_C kind 6) running at `now`, the latest start first.
fn running(now: i64) -> Vec<u32> {
    let events = crate::event::events();
    let mut ids: Vec<u32> =
        crate::event::running(now).into_iter().filter(|id| events.get(id).is_some_and(|e| e.kind == 6)).collect();
    ids.sort_by_key(|id| std::cmp::Reverse(events.get(id).map_or(0, |e| e.start)));
    ids
}

/// The parts of the running box events, each with its record (`GetBoxEventInfo.EventRec`).
fn recs(p: &Player, events: &[u32]) -> Vec<stage::get_box_event_info::EventRec> {
    events
        .iter()
        .flat_map(|&e| parts_of(e))
        .map(|part| {
            let rec = p.box_parts.get(&part.chapter).copied().unwrap_or_default();
            stage::get_box_event_info::EventRec {
                prize_count: rec.count,
                prize_flag: u32::from(rec.claimed),
                chapter_recs: Some(crate::event::chapter_rec(p, part.chapter)),
            }
        })
        .collect()
}

/// The login save's `Stage.box_event`: the chapter records of the running box events' parts.
/// The client rebuilds its box event clears from this list alone (`GData.SetStageData`).
pub fn login_recs(p: &Player) -> Vec<save::stage::ChapterRec> {
    recs(p, &running(api::now())).into_iter().filter_map(|r| r.chapter_recs).collect()
}

/// `GetBoxEventInfo` for `now`: the latest running box event as `event_id` and the parts of every
/// running box event.
fn info_at(p: &Player, now: i64) -> stage::GetBoxEventInfo {
    let events = running(now);
    stage::GetBoxEventInfo { event_id: events.first().copied().unwrap_or(0), event_recs: recs(p, &events) }
}

/// `GET gs/stage/box_event` -> `GetBoxEventInfo{event_id, event_recs: {prize_count, prize_flag,
/// chapter_recs}}`. Sent by `GFunction.GotoEvent` before the event screen opens and by
/// `GFunction.CheckEventStatusAndBackUI`; `GData.SetBoxEventInfo` replaces the client's box event
/// record with it: per part the count, the prize flag, the star claims (`chapter_recs.flag`) and
/// the stage clears.
pub async fn info(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    let now = api::now();
    let out = players.with(id, |p| info_at(p, now));
    let open = running(now)
        .first()
        .map(|&e| {
            let shift = crate::event::rerun_shift(e);
            let parts: Vec<_> = parts_of(e).collect();
            let open = parts.iter().filter(|x| x.start == 0 || x.start + shift <= now).count();
            format!(", {open} of {} parts open by the client's clock if BoxEvent moves with the rerun", parts.len())
        })
        .unwrap_or_default();
    println!("stage/box_event: event {} with {} parts{open}", out.event_id, out.event_recs.len());
    Ok(ok(&out))
}

/// Takes the part prize of part `chapter` once its count reaches the part's max.
fn claim(p: &mut Player, chapter: u32, now: i64) -> Result<model::Prize, &'static str> {
    let d = data();
    let part = d.parts.iter().find(|x| x.chapter == chapter).ok_or("no such box event part")?;
    let event = d.events.get(&chapter).copied().unwrap_or(0);
    if !running(now).contains(&event) {
        return Err("that box event is not running");
    }
    take(p, part)
}

/// The part prize rules: the part has a prize, it was not taken, and the count reached the max.
fn take(p: &mut Player, part: &Part) -> Result<model::Prize, &'static str> {
    if part.max == 0 || part.reward.kind == 0 {
        return Err("this part has no prize");
    }
    let rec = p.box_parts.entry(part.chapter).or_default();
    if rec.claimed {
        return Err("part prize already taken");
    }
    if rec.count < part.max {
        return Err("part prize not reached");
    }
    rec.claimed = true;
    let r = &part.reward;
    let prize = model::Prize { kind: r.kind, rarity: r.rarity, pra1: r.pra1, pra2: r.pra2 };
    p.give(&prize);
    Ok(prize)
}

/// `POST gs/stage/box_event/prize`, `BoxEventPartPrizeRequest{chapter_id}` ->
/// `BoxEventPartPrizeResponse{prize}`. The client (`CustomProtocol.AskBoxPointReward`) adds the
/// prize to its bag itself and marks the part taken. Nothing in the 5.6.0 client sends it and no
/// BoxEvent row has a prize, so every request is refused; the rule is kept for a table that has one.
pub async fn prize(
    State(acc): State<Accounts>,
    State(players): State<Players>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: stage::BoxEventPartPrizeRequest = decode(&headers, &body)?;
    let now = api::now();
    let prize = players.with(id, |p| claim(p, req.chapter_id, now)).map_err(|e| {
        println!("stage/box_event/prize: chapter {} refused ({e})", req.chapter_id);
        fail(StatusCode::BAD_REQUEST, e)
    })?;
    println!("stage/box_event/prize: chapter {} paid {prize:?}", req.chapter_id);
    Ok(ok(&stage::BoxEventPartPrizeResponse { prize: Some(prize) }))
}

/// A rerun of box event `event` starts fresh (`event::reset_reruns`): its parts' stage clears, star
/// claims and part records go. Returns the stage clears removed.
pub fn forget(p: &mut Player, event: u32) -> usize {
    let mut stages = 0;
    for part in parts_of(event) {
        let ids: Vec<u32> = p.stages.range(part.chapter + 1..part.chapter + 100).map(|(&s, _)| s).collect();
        stages += ids.len();
        for s in ids {
            p.stages.remove(&s);
        }
        p.chapter_flags.remove(&part.chapter);
        p.box_parts.remove(&part.chapter);
    }
    stages
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tables() -> Option<&'static Data> {
        let dir = Path::new("../local/tables");
        if !dir.join("BoxEvent.bytes").exists() {
            return None;
        }
        let _ = DATA.set(read(dir).expect("BoxEvent and Stage_C read"));
        Some(data())
    }

    #[test]
    fn parts_of_event_142() {
        let Some(d) = tables() else { return };
        assert_eq!(d.parts.len(), 10);
        let parts: Vec<u32> = parts_of(142).map(|p| p.chapter).collect();
        assert_eq!(parts, vec![43100, 43200, 43300]);
        let starts: Vec<i64> = parts_of(142).map(|p| p.start).collect();
        let at = |d| crate::tables::local_to_unix(2026, 11, d, 15, 0);
        assert_eq!(starts, vec![at(5), at(12), at(12)]);
        // the other events with BoxEvent rows in 5.6.0
        assert_eq!(parts_of(122).map(|p| p.chapter).collect::<Vec<_>>(), vec![42400, 42500, 42600]);
        assert_eq!(parts_of(131).map(|p| p.chapter).collect::<Vec<_>>(), vec![42700]);
        assert_eq!(parts_of(132).map(|p| p.chapter).collect::<Vec<_>>(), vec![42800, 42900, 43000]);
        // no part in 5.6.0 has a prize or a draw group
        assert!(d.parts.iter().all(|p| p.max == 0 && p.gacha == 0 && p.reward.kind == 0));
    }

    #[test]
    fn records_carry_clears_claims_and_counts() {
        if tables().is_none() {
            return;
        }
        let mut p = Player::default();
        p.stages.extend([(43101, 1), (43108, 15), (43201, 1), (101, 15)]);
        p.chapter_flags.insert(43100, 0b011);
        p.box_parts.insert(43200, PartRec { count: 4, claimed: true });
        let recs = recs(&p, &[142]);
        assert_eq!(recs.len(), 3);
        let ch = |i: usize| recs[i].chapter_recs.clone().unwrap();
        assert_eq!((ch(0).id, ch(0).flag), (43100, 0b011));
        assert_eq!(ch(0).stage_recs.iter().map(|s| (s.id, s.flag)).collect::<Vec<_>>(), vec![(43101, 1), (43108, 15)]);
        assert_eq!((recs[1].prize_count, recs[1].prize_flag), (4, 1));
        assert_eq!(ch(1).stage_recs.len(), 1);
        assert!(ch(2).stage_recs.is_empty() && recs[2].prize_flag == 0);
        // nothing runs: no event, no parts
        let none = info_at(&p, 0);
        assert_eq!((none.event_id, none.event_recs.len()), (0, 0));
    }

    #[test]
    fn part_prizes_pay_once_and_only_when_reached() {
        let mut p = Player::default();
        let part = Part { chapter: 43100, gacha: 0, max: 5, reward: Reward { kind: 2, rarity: 0, pra1: 1, pra2: 30 }, start: 0 };
        assert_eq!(take(&mut p, &part), Err("part prize not reached"));
        p.box_parts.get_mut(&43100).unwrap().count = 5;
        let gems = p.gamept_free;
        assert_eq!(take(&mut p, &part).map(|x| x.pra2), Ok(30));
        assert_eq!(p.gamept_free, gems + 30);
        assert_eq!(take(&mut p, &part), Err("part prize already taken"));
        let empty = Part { max: 0, reward: Reward { kind: 0, rarity: 0, pra1: 0, pra2: 0 }, ..part };
        assert_eq!(take(&mut p, &empty), Err("this part has no prize"));
        // the real tables: every part refuses (no prize), and unknown or idle parts too
        if tables().is_some() {
            assert_eq!(claim(&mut p, 1, 0), Err("no such box event part"));
            assert_eq!(claim(&mut p, 43100, 0), Err("that box event is not running"));
        }
    }

    #[test]
    fn a_rerun_forgets_every_part() {
        if tables().is_none() {
            return;
        }
        let mut p = Player::default();
        p.stages.extend([(43101, 1), (43112, 15), (43205, 1), (43303, 15), (42401, 1)]);
        p.chapter_flags.extend([(43100, 7), (43300, 1), (42400, 1)]);
        p.box_parts.insert(43200, PartRec { count: 1, claimed: false });
        assert_eq!(forget(&mut p, 142), 4);
        assert_eq!(p.stages.keys().copied().collect::<Vec<_>>(), vec![42401]);
        assert_eq!(p.chapter_flags.keys().copied().collect::<Vec<_>>(), vec![42400]);
        assert!(p.box_parts.is_empty());
        assert_eq!(forget(&mut p, 142), 0);
    }
}
