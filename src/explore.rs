//! The DMMD main event's explore map and story branches (event type 23 "DmmdMain",
//! specs/explore.md). The map (`UI_EventMapSP`) opens once the event's gate stage is passed; the
//! client walks it on its own and only reports the walker's position (`event/explore/position`)
//! and the map talks it has shown (`event/explore/talk`). Story branches on the event's quest
//! screen open for the event's key item (`event/branch/unlock`).
//!
//! DMMD stage clears must reach the client through `Stage.event_chapter_recs`: for a type 23 event
//! `GStageMgr.IsPassStage` looks only in the per-event chapter records, and the login's
//! `GData.SetEventChapterRes` clears those records before filling them, so stages sent only in
//! `Stage.main` are lost at every login.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};

use crate::accounts::Accounts;
use crate::api::{decode, fail, ok};
use crate::pb::{activity, save};
use crate::player::{Player, Players, Reply, player_id};
use crate::tables::{Rd, Reward};

/// StageControl_C kind of a branch stage (an unlock entry, `DmmdEventStageSet.IsUnlockEntry`).
pub const BRANCH: u32 = 4;
/// The suffix the client adds to a talk group shown while it had no lines
/// (`LocalDmmdMapTalkSeenAdapter.MarkSeenWhileEmpty`).
const EMPTY_SUFFIX: &str = "@EMPTY";
/// Sanity limits for what a player can store.
const TALK_ID_MAX: usize = 64;
const TALKS_MAX: usize = 512;

/// One StageControl_C stage row of a DMMD event.
pub struct StageCtl {
    /// 1 story, 2 battle ("Virtual Battle"), 4 branch
    pub kind: u32,
    /// for a branch: what unlocking takes (kind 4 = item `pra1` x `pra2`)
    pub cost: Reward,
    /// open from (game-local date in the table, unix seconds; 0 = no limit)
    pub start: i64,
    pub end: i64,
}

/// A DmmdEvent_C row and the event's StageControl_C stages.
pub struct Dmmd {
    pub event: u32,
    /// the stage that opens the explore map
    pub gate: u32,
    /// the chapter of the story stages the push-block puzzle unlocks
    pub egg_chapter: u32,
    /// the key item the quest screen shows for branches
    pub branch_key: u32,
    pub ticket: u32,
    pub currency: u32,
    pub sokoban_key: u32,
    pub stages: BTreeMap<u32, StageCtl>,
}

impl Dmmd {
    /// The event's chapters: those of its StageControl_C stages and the easter-egg chapter.
    pub fn chapters(&self) -> BTreeSet<u32> {
        let mut c: BTreeSet<u32> = self.stages.keys().map(|s| s - s % 100).collect();
        if self.egg_chapter != 0 {
            c.insert(self.egg_chapter);
        }
        c
    }
}

pub struct Data {
    pub events: BTreeMap<u32, Dmmd>,
    /// DmmdMapTalk_C talk group ids (segments), e.g. "DOG_01"
    pub talks: BTreeSet<String>,
}

/// Saved per DMMD event.
#[derive(Clone, Default, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Rec {
    /// the walker's last saved map position
    #[serde(default)]
    pub pos: Option<(f32, f32)>,
    /// talk ids the client reported as seen
    #[serde(default)]
    pub talks: BTreeSet<String>,
    /// branch stages unlocked with the key item
    #[serde(default)]
    pub branches: BTreeSet<u32>,
}

static DATA: OnceLock<Data> = OnceLock::new();

pub fn data() -> &'static Data {
    DATA.get_or_init(|| {
        // tests run in any order: whichever touches the data first loads the real tables
        #[cfg(test)]
        if let Ok(d) = read(Path::new("../local/tables")) {
            return d;
        }
        Data { events: BTreeMap::new(), talks: BTreeSet::new() }
    })
}

pub fn load(dir: &Path) {
    let d = match read(dir) {
        Ok(d) => {
            for e in d.events.values() {
                let branches = e.stages.values().filter(|s| s.kind == BRANCH).count();
                crate::detail!(
                    "explore: event {} gate stage {}, {} stages ({branches} branches), {} talks; items: branch key {}, \
                     minigame ticket {}, currency {}, puzzle key {}",
                    e.event,
                    e.gate,
                    e.stages.len(),
                    d.talks.len(),
                    e.branch_key,
                    e.ticket,
                    e.currency,
                    e.sokoban_key
                );
            }
            d
        }
        Err(e) => {
            crate::detail!("explore: not loaded ({e})");
            Data { events: BTreeMap::new(), talks: BTreeSet::new() }
        }
    };
    let _ = DATA.set(d);
}

/// DmmdEvent_C (`GData.LoadDmmdEventData`): i32 count, then 33-byte rows: u16 event, u16 main page
/// background, u16 map music, u16 easter-egg chapter, u16 explore gate stage, u32 branch key item,
/// u32 minigame ticket, u32 minigame currency, u32 puzzle key item, u8 x3 help images, u16 egg
/// background, u16 shop background.
///
/// DmmdMapTalk_C (`GData.LoadDmmdMapTalkData`): i32 count of segments (string talk group id,
/// string group, u16 segment, open date as 5 x u16), then i32 count of lines (string talk group
/// id, u16 order, string speaker, string text id).
///
/// StageControl_C: blocks until the end of i32 (1), u16 event, i32 count, then 34-byte rows of
/// u16 kind, u16 stage, 10-byte item (u8 kind, u8 rarity, u32 id, u32 count), start and end dates.
fn read(dir: &Path) -> Result<Data, String> {
    let file = |n: &str| std::fs::read(dir.join(format!("{n}.bytes"))).map_err(|e| format!("{n}: {e}"));
    let b = file("DmmdEvent_C")?;
    let mut r = Rd { b: &b, p: 0 };
    let mut events = BTreeMap::new();
    for _ in 0..r.i32()? {
        let event = r.u16()?;
        r.take(2 + 2)?;
        let egg_chapter = r.u16()?;
        let gate = r.u16()?;
        let (branch_key, ticket, currency, sokoban_key) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?);
        r.take(3 + 2 + 2)?;
        events.insert(
            event,
            Dmmd { event, gate, egg_chapter, branch_key, ticket, currency, sokoban_key, stages: BTreeMap::new() },
        );
    }
    if r.p != b.len() {
        return Err(format!("DmmdEvent_C: {} bytes left", b.len() - r.p));
    }

    let b = file("StageControl_C")?;
    let mut r = Rd { b: &b, p: 0 };
    while r.p < b.len() {
        r.i32()?;
        let event = r.u16()?;
        for _ in 0..r.i32()? {
            let kind = r.u16()?;
            let stage = r.u16()?;
            let cost = crate::alchemy::reward(&mut r)?;
            let (start, end) = (r.date()?, r.date()?);
            if let Some(e) = events.get_mut(&event) {
                e.stages.insert(stage, StageCtl { kind, cost, start, end });
            }
        }
    }

    let b = file("DmmdMapTalk_C")?;
    let mut r = Rd { b: &b, p: 0 };
    let mut talks = BTreeSet::new();
    for _ in 0..r.i32()? {
        talks.insert(r.string()?);
        r.string()?;
        r.take(2 + 10)?;
    }
    for _ in 0..r.i32()? {
        r.string()?;
        r.u16()?;
        r.string()?;
        r.string()?;
    }
    if r.p != b.len() {
        return Err(format!("DmmdMapTalk_C: {} bytes left", b.len() - r.p));
    }
    Ok(Data { events, talks })
}

/// The DMMD event of `event`, if any.
fn dmmd(event: u32) -> Option<&'static Dmmd> {
    data().events.get(&event)
}

fn running(event: u32) -> Result<&'static Dmmd, &'static str> {
    let d = dmmd(event).ok_or("not a DMMD event")?;
    if !crate::event::running(crate::api::now()).contains(&event) {
        return Err("the event is not running");
    }
    Ok(d)
}

/// Items kept full by `shop::top_up` while a DMMD event runs: its branch key and every item a
/// branch costs.
pub fn cost_items() -> Vec<u32> {
    let running = crate::event::running(crate::api::now());
    let mut out = BTreeSet::new();
    for d in data().events.values().filter(|d| running.contains(&d.event)) {
        if d.branch_key != 0 {
            out.insert(d.branch_key);
        }
        out.extend(d.stages.values().filter(|s| s.kind == BRANCH && s.cost.kind == 4 && s.cost.pra1 != 0).map(|s| s.cost.pra1));
    }
    out.into_iter().collect()
}

/// `EventSave.explore_recs` of the login save (`DmmdMapPosition.SetFromServer` restores a
/// position whose `pos_set` is true; `GData.MergeDmmdMapTalkSeenFromServer` adds the seen talks to
/// the client's own list): running DMMD events and any other with a record.
pub fn recs(p: &Player) -> Vec<activity::ExploreRec> {
    let running = crate::event::running(crate::api::now());
    let mut ids: BTreeSet<u32> = data().events.keys().filter(|e| running.contains(e)).copied().collect();
    ids.extend(p.explore.keys().copied());
    ids.into_iter().map(|e| record(e, p.explore.get(&e).unwrap_or(&Rec::default()))).collect()
}

fn record(event: u32, rec: &Rec) -> activity::ExploreRec {
    let (pos_x, pos_y) = rec.pos.unwrap_or((0.0, 0.0));
    activity::ExploreRec { event_id: event, pos_x, pos_y, pos_set: rec.pos.is_some(), seen_talks: rec.talks.iter().cloned().collect() }
}

/// The DMMD events' stage records for `Stage.event_chapter_recs` (`GData.SetEventChapterRes`):
/// per chapter of the event, the cleared stages with their flags, the unlocked branches
/// (`item_unlock_flag` 1; a branch not yet cleared is sent with flag 0) and, in the easter-egg
/// chapter, the story stages the push-block puzzle unlocked (flag 0 until played; the client keeps
/// a flag-0 record only in that chapter, as "unlocked"). Running events always get an entry.
pub fn chapter_recs(p: &Player) -> Vec<save::EventChapterRec> {
    let running = crate::event::running(crate::api::now());
    let puzzles = crate::sokoban::puzzles();
    data().events.values().filter_map(|d| chapter_rec(p, d, running.contains(&d.event), puzzles)).collect()
}

type Puzzles = BTreeMap<u32, crate::sokoban::Puzzle>;

fn chapter_rec(p: &Player, d: &Dmmd, running: bool, puzzles: &Puzzles) -> Option<save::EventChapterRec> {
    let rec = p.explore.get(&d.event);
    let branches = rec.map(|r| &r.branches);
    let eggs = egg_stages(p, d, puzzles);
    let mut chapters = vec![];
    for c in d.chapters() {
        let mut stages: BTreeMap<u32, save::stage::Rec> = BTreeMap::new();
        for (&id, &flag) in p.stages.range(c + 1..c + 100) {
            stages.insert(id, save::stage::Rec { id, flag, item_unlock_flag: 0 });
        }
        for &id in branches.into_iter().flatten().filter(|&&s| s - s % 100 == c) {
            stages.entry(id).or_insert(save::stage::Rec { id, flag: 0, item_unlock_flag: 0 }).item_unlock_flag = 1;
        }
        if c == d.egg_chapter {
            for &id in &eggs {
                stages.entry(id).or_insert(save::stage::Rec { id, flag: 0, item_unlock_flag: 0 });
            }
        }
        let flag = p.chapter_flags.get(&c).copied().unwrap_or(0);
        if !stages.is_empty() || flag != 0 {
            chapters.push(save::stage::ChapterRec { id: c, flag, stage_recs: stages.into_values().collect() });
        }
    }
    (running || !chapters.is_empty()).then_some(save::EventChapterRec { event_id: d.event, chapters })
}

/// Easter-egg story stages unlocked by cleared push-block levels (Sokoban_C `story`).
fn egg_stages(p: &Player, d: &Dmmd, puzzles: &Puzzles) -> BTreeSet<u32> {
    if d.egg_chapter == 0 {
        return BTreeSet::new();
    }
    let mut out = BTreeSet::new();
    for (event, s) in puzzles {
        let Some(rec) = p.sokoban.get(event) else { continue };
        for level in &rec.cleared {
            if let Some(l) = s.levels.get(level).filter(|l| l.story != 0 && l.story - l.story % 100 == d.egg_chapter) {
                out.insert(l.story);
            }
        }
    }
    out
}

/// For a rerun of a DMMD event: forgets its chapters' stage clears and star claims, its branches,
/// map position and seen talks. Returns how many stages it had. Other events return 0.
pub fn forget(p: &mut Player, event: u32) -> usize {
    dmmd(event).map_or(0, |d| forget_in(p, d))
}

fn forget_in(p: &mut Player, d: &Dmmd) -> usize {
    let mut n = 0;
    for c in d.chapters() {
        let ids: Vec<u32> = p.stages.range(c + 1..c + 100).map(|(&s, _)| s).collect();
        n += ids.len();
        for s in ids {
            p.stages.remove(&s);
        }
        p.chapter_flags.remove(&c);
    }
    p.explore.remove(&d.event);
    n
}

/// `POST gs/event/explore/position`, `ExploreSavePositionRequest{event_id, pos_x, pos_y}`
/// (`CustomProtocol.SendDmmdMapPosition`, from `UI_EventMapSP.SavePosition` when the map is left
/// or the app paused, only if the walker moved). The client does not read the reply; a failure is
/// only checked for a 403 "event ended" (`DmmdBackgroundSyncFailCallback`).
pub async fn position(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::ExploreSavePositionRequest = decode(&headers, &body)?;
    let res = players.with(id, |p| position_in(p, req.event_id, req.pos_x, req.pos_y));
    match res {
        Ok(()) => {
            println!("explore/position: player {id} event {} at ({:.1}, {:.1})", req.event_id, req.pos_x, req.pos_y);
            Ok(ok(&activity::ExploreSavePositionResponse { event_id: req.event_id }))
        }
        Err(why) => {
            println!("explore/position: event {} refused: {why}", req.event_id);
            Err(fail(StatusCode::BAD_REQUEST, why))
        }
    }
}

fn position_in(p: &mut Player, event: u32, x: f32, y: f32) -> Result<(), &'static str> {
    dmmd(event).ok_or("not a DMMD event")?;
    if !x.is_finite() || !y.is_finite() {
        return Err("bad position");
    }
    p.explore.entry(event).or_default().pos = Some((x, y));
    Ok(())
}

/// `POST gs/event/explore/talk`, `ExploreSeenTalkRequest{event_id, talk_id}` ->
/// `ExploreSeenTalkResponse{event_id, talk_id, first_time}` (`CustomProtocol.SendDmmdMapTalkSeen`,
/// from the map talk's seen writer after a talk closes). `event_id` is the first running type 23
/// event (`DmmdEventGate.SelectDmmdMainEventId`); `talk_id` a DmmdMapTalk_C talk group id, with
/// "@EMPTY" added when the talk had no lines. The client parses the reply and ignores it, and
/// ignores failures; it keeps its own seen list and merges the saved one at login.
pub async fn talk(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::ExploreSeenTalkRequest = decode(&headers, &body)?;
    let res = players.with(id, |p| talk_in(p, req.event_id, &req.talk_id));
    match res {
        Ok(first_time) => {
            println!("explore/talk: player {id} event {} saw {} (first time {first_time})", req.event_id, req.talk_id);
            Ok(ok(&activity::ExploreSeenTalkResponse { event_id: req.event_id, talk_id: req.talk_id, first_time }))
        }
        Err(why) => {
            println!("explore/talk: event {} talk {:?} refused: {why}", req.event_id, req.talk_id);
            Err(fail(StatusCode::BAD_REQUEST, why))
        }
    }
}

fn talk_in(p: &mut Player, event: u32, talk: &str) -> Result<bool, &'static str> {
    dmmd(event).ok_or("not a DMMD event")?;
    if talk.is_empty() || talk.len() > TALK_ID_MAX {
        return Err("bad talk id");
    }
    let group = talk.strip_suffix(EMPTY_SUFFIX).unwrap_or(talk);
    let known = &data().talks;
    if !known.is_empty() && !known.contains(group) {
        return Err("no such talk");
    }
    let rec = p.explore.entry(event).or_default();
    if rec.talks.contains(talk) {
        return Ok(false);
    }
    if rec.talks.len() >= TALKS_MAX {
        return Err("too many talks");
    }
    rec.talks.insert(talk.to_string());
    Ok(true)
}

/// `POST gs/event/branch/unlock`, `BranchUnlockRequest{event_id, stage_id}` ->
/// `BranchUnlockResponse{event_id, stage_id, flag, item_unlock_flag, item_num}`
/// (`CustomProtocol.SendBranchUnlock`, from `UI_EvevtQuestSp.RequestBranchUnlock` after the
/// client's own confirm and item check; a free branch is sent without asking). The client marks
/// the branch with `item_unlock_flag` (`GData.SetDmmdBranchUnlocked`), sets the cost item's count
/// to `item_num` and opens the stage. An empty reply counts as a failure.
pub async fn branch_unlock(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::BranchUnlockRequest = decode(&headers, &body)?;
    let res = players.with(id, |p| running(req.event_id).and_then(|d| unlock_in(p, d, req.stage_id)));
    match res {
        Ok(r) => {
            println!("branch/unlock: player {id} event {} stage {} unlocked, {} keys left", req.event_id, req.stage_id, r.item_num);
            Ok(ok(&r))
        }
        Err(why) => {
            println!("branch/unlock: event {} stage {} refused: {why}", req.event_id, req.stage_id);
            Err(fail(StatusCode::BAD_REQUEST, why))
        }
    }
}

fn unlock_in(p: &mut Player, d: &Dmmd, stage: u32) -> Result<activity::BranchUnlockResponse, &'static str> {
    let s = d.stages.get(&stage).filter(|s| s.kind == BRANCH).ok_or("not a branch stage")?;
    // the client checks the stage's StageControl_C time itself (`UI_EvevtQuestSp.InTime`, on its
    // patched table); here it is only logged
    let shift = crate::event::rerun_shift(d.event);
    let now = crate::api::now();
    if (s.start != 0 && s.start + shift > now) || (s.end != 0 && s.end + shift <= now) {
        println!("branch/unlock: stage {stage} is outside its table time (moved with a rerun); allowed");
    }
    let done = p.explore.get(&d.event).is_some_and(|r| r.branches.contains(&stage));
    let item = (s.cost.kind == 4 && s.cost.pra1 != 0).then_some(s.cost.pra1);
    if !done {
        if let Some(item) = item {
            let held = p.items.entry(item).or_default();
            if *held < s.cost.pra2 {
                return Err("too few keys");
            }
            *held -= s.cost.pra2;
        }
        p.explore.entry(d.event).or_default().branches.insert(stage);
    }
    Ok(activity::BranchUnlockResponse {
        event_id: d.event,
        stage_id: stage,
        flag: p.stages.get(&stage).copied().unwrap_or(0),
        item_unlock_flag: 1,
        item_num: item.map_or(0, |i| p.items.get(&i).copied().unwrap_or(0)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tables() -> Option<&'static Path> {
        let dir = Path::new("../local/tables");
        dir.join("DmmdEvent_C.bytes").exists().then_some(dir)
    }

    #[test]
    fn dmmd_tables_read_to_the_end() {
        let Some(dir) = tables() else { return };
        let d = read(dir).unwrap();
        assert_eq!(d.events.keys().copied().collect::<Vec<_>>(), vec![136]);
        let e = &d.events[&136];
        assert_eq!((e.gate, e.egg_chapter, e.branch_key, e.ticket, e.currency, e.sokoban_key), (55010, 55200, 50070, 50072, 50073, 50071));
        assert_eq!(e.stages.len(), 32);
        let branches: Vec<(u32, u32, u32)> =
            e.stages.iter().filter(|(_, s)| s.kind == BRANCH).map(|(&id, s)| (id, s.cost.pra1, s.cost.pra2)).collect();
        assert_eq!(branches, vec![(55011, 50070, 2), (55012, 50070, 0), (55024, 50070, 1)]);
        assert_eq!(e.stages.values().filter(|s| s.kind == 2).count(), 8, "Virtual Battle stages 55101 to 55108");
        let gate = &e.stages[&55010];
        assert_eq!((gate.kind, gate.start), (1, crate::tables::local_to_unix(2026, 10, 1, 15, 0)));
        assert_eq!(e.chapters().into_iter().collect::<Vec<_>>(), vec![55000, 55100, 55200]);
        assert_eq!(d.talks.len(), 33);
        assert!(d.talks.contains("DOG_01") && d.talks.contains("BALL_03"));
    }

    fn event() -> Dmmd {
        let ctl = |kind, pra2| StageCtl { kind, cost: Reward { kind: 4, rarity: 5, pra1: 50070, pra2 }, start: 0, end: 0 };
        let story = StageCtl { kind: 1, cost: Reward { kind: 0, rarity: 0, pra1: 0, pra2: 0 }, start: 0, end: 0 };
        Dmmd {
            event: 136,
            gate: 55010,
            egg_chapter: 55200,
            branch_key: 50070,
            ticket: 50072,
            currency: 50073,
            sokoban_key: 50071,
            stages: BTreeMap::from([(55010, story), (55011, ctl(BRANCH, 2)), (55012, ctl(BRANCH, 0)), (55102, ctl(2, 0))]),
        }
    }

    #[test]
    fn branches_cost_their_item_once() {
        let d = event();
        let mut p = Player::default();
        assert_eq!(unlock_in(&mut p, &d, 55010).err(), Some("not a branch stage"));
        assert_eq!(unlock_in(&mut p, &d, 55011).err(), Some("too few keys"));
        // a free branch opens with no keys, and still reports the key count
        let r = unlock_in(&mut p, &d, 55012).unwrap();
        assert_eq!((r.event_id, r.stage_id, r.item_unlock_flag, r.item_num, r.flag), (136, 55012, 1, 0, 0));
        p.items.insert(50070, 3);
        let r = unlock_in(&mut p, &d, 55011).unwrap();
        assert_eq!(r.item_num, 1);
        // asking again costs nothing
        assert_eq!(unlock_in(&mut p, &d, 55011).unwrap().item_num, 1);
        assert_eq!(p.explore[&136].branches, BTreeSet::from([55011, 55012]));
    }

    #[test]
    fn position_and_talks_are_kept() {
        let mut p = Player::default();
        // 136 is a DMMD event only with the tables; the test is about the record otherwise
        if dmmd(136).is_none() {
            return;
        }
        assert!(position_in(&mut p, 1, 1.0, 2.0).is_err(), "not a DMMD event");
        assert!(position_in(&mut p, 136, f32::NAN, 2.0).is_err());
        position_in(&mut p, 136, 120.5, -40.0).unwrap();
        assert_eq!(talk_in(&mut p, 136, "DOG_01"), Ok(true));
        assert_eq!(talk_in(&mut p, 136, "DOG_01"), Ok(false));
        assert_eq!(talk_in(&mut p, 136, "DOG_02@EMPTY"), Ok(true));
        assert_eq!(talk_in(&mut p, 136, "CAT_01").err(), Some("no such talk"));
        assert_eq!(talk_in(&mut p, 136, "").err(), Some("bad talk id"));
        let r = record(136, &p.explore[&136]);
        assert_eq!((r.event_id, r.pos_x, r.pos_y, r.pos_set), (136, 120.5, -40.0, true));
        assert_eq!(r.seen_talks, vec!["DOG_01".to_string(), "DOG_02@EMPTY".to_string()]);
        let r = record(136, &Rec::default());
        assert!(!r.pos_set && r.seen_talks.is_empty());
    }

    #[test]
    fn chapter_records_carry_clears_branches_and_eggs() {
        let d = event();
        let mut p = Player::default();
        assert!(chapter_rec(&p, &d, false, &Puzzles::new()).is_none(), "nothing to send for an idle event");
        let r = chapter_rec(&p, &d, true, &Puzzles::new()).unwrap();
        assert_eq!((r.event_id, r.chapters.len()), (136, 0));
        p.stages.insert(55001, 1);
        p.stages.insert(55010, 15);
        p.stages.insert(1001, 15); // a main stage stays out
        p.chapter_flags.insert(55000, 1);
        p.explore.entry(136).or_default().branches.extend([55011, 55010]);
        p.stages.insert(55102, 7);
        let r = chapter_rec(&p, &d, false, &Puzzles::new()).unwrap();
        let ids: Vec<u32> = r.chapters.iter().map(|c| c.id).collect();
        assert_eq!(ids, vec![55000, 55100]);
        let c = &r.chapters[0];
        assert_eq!(c.flag, 1);
        let recs: Vec<(u32, u32, u32)> = c.stage_recs.iter().map(|s| (s.id, s.flag, s.item_unlock_flag)).collect();
        assert_eq!(recs, vec![(55001, 1, 0), (55010, 15, 1), (55011, 0, 1)]);
        // a rerun forgets the chapters, branches and the record, not other stages
        assert_eq!(forget_in(&mut p, &d), 3);
        assert!(p.stages.contains_key(&1001) && !p.stages.contains_key(&55010) && !p.stages.contains_key(&55102));
        assert!(!p.explore.contains_key(&136) && !p.chapter_flags.contains_key(&55000));
    }

    #[test]
    fn egg_stages_come_from_cleared_puzzle_levels() {
        use crate::sokoban::{Level, Puzzle};
        let d = event();
        let mut p = Player::default();
        let rw = Reward { kind: 0, rarity: 0, pra1: 0, pra2: 0 };
        let lv = |prev, story| Level { prev, entrance: 1, open: 0, story, reward: rw };
        let puzzles = Puzzles::from([(
            138,
            Puzzle { event: 138, key: 50071, entrances: BTreeMap::new(), levels: BTreeMap::from([(1, lv(0, 0)), (3, lv(1, 55204)), (4, lv(3, 55205))]) },
        )]);
        p.sokoban.entry(138).or_default().cleared.extend([1, 3]);
        assert_eq!(egg_stages(&p, &d, &puzzles), BTreeSet::from([55204]));
        p.stages.insert(55204, 15);
        p.sokoban.get_mut(&138).unwrap().cleared.insert(4);
        let r = chapter_rec(&p, &d, false, &puzzles).unwrap();
        assert_eq!(r.chapters.len(), 1);
        let recs: Vec<(u32, u32)> = r.chapters[0].stage_recs.iter().map(|s| (s.id, s.flag)).collect();
        assert_eq!((r.chapters[0].id, recs), (55200, vec![(55204, 15), (55205, 0)]));
    }
}
