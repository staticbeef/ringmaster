//! The vote event (`EEventKind` 9, `UI_Halloween`; specs/vote.md). The player casts vote tickets
//! for one of the event's groups; each group's total opens pictures and after-stories
//! (`event/vote/all_score`), and the player picks one opened picture per group (`set_pic`).
//!
//! Local rule: the player is the only voter, so a group's total is the player's own votes for it.
//! The ticket item is kept full while a vote event runs (`shop::top_up`), so the totals the
//! table asks for (millions of votes) can be reached.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};

use crate::accounts::Accounts;
use crate::api::{decode, fail, ok};
use crate::pb::{activity, model, save, stage};
use crate::player::{Player, Players, Reply, player_id};
use crate::tables::Rd;

/// The player's record for one group: votes cast and the picture picked (0 = the group's own).
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Vote {
    pub score: u64,
    pub pic: u32,
}

/// A picture or after-story of a group (`TVoteSubData`), opened once the group's total reaches
/// `need`. Ids above 10000 are after-stories (Stage_C story stages); the others pictures.
pub struct Sub {
    pub id: u32,
    pub need: u32,
}

/// A vote group (`TVoteGroupData`).
pub struct Group {
    /// the group's default picture
    pub pic: u32,
    /// the total shown as 100%
    pub max: u32,
    /// the ticket item a vote takes
    pub item: u32,
    pub subs: Vec<Sub>,
}

/// The vote table (Halloween_C) holds a single event.
pub struct VoteEvent {
    pub event: u32,
    pub groups: BTreeMap<u32, Group>,
}

struct Data {
    vote: Option<VoteEvent>,
    /// event id -> Stage_C chapters whose chapter row names the event (35100, 35200 and 36100 for
    /// event 126)
    chapters: BTreeMap<u32, Vec<u32>>,
}

static DATA: OnceLock<Data> = OnceLock::new();

/// The tables as loaded at start-up; unit tests read `../local/tables` (nothing if missing).
fn data() -> &'static Data {
    DATA.get_or_init(|| {
        if cfg!(test) {
            Data { vote: read(Path::new("../local/tables")).ok(), chapters: read_chapters(Path::new("../local/tables")).unwrap_or_default() }
        } else {
            Data { vote: None, chapters: BTreeMap::new() }
        }
    })
}

pub fn load(dir: &Path) {
    let vote = match read(dir) {
        Ok(v) => {
            let groups: Vec<(u32, u32, u32)> = v.groups.iter().map(|(&id, g)| (id, g.item, g.max)).collect();
            crate::detail!("vote event: {} with groups (id, ticket, 100% at) {groups:?}", v.event);
            Some(v)
        }
        Err(e) => {
            crate::detail!("vote event: not loaded ({e})");
            None
        }
    };
    let chapters = read_chapters(dir).unwrap_or_else(|e| {
        crate::detail!("vote event chapters: not loaded ({e})");
        BTreeMap::new()
    });
    let _ = DATA.set(Data { vote, chapters });
}

/// Halloween_C (`GData.LoadVoteEventData`): an i32 the loader skips, u16 event, u16 card contract,
/// u8 help pictures, u16 banner, u16 background, i32 vote word (a common string), 3 x u16 counts,
/// then until the data ends (or an i32 of 0 or less): i32 marker, a group of u16 id, u16 picture,
/// i32 most votes, u16 ticket item, i32 n and n entries of u16 id, i32 votes needed, start and end
/// dates.
fn read(dir: &Path) -> Result<VoteEvent, String> {
    let b = std::fs::read(dir.join("Halloween_C.bytes")).map_err(|e| format!("Halloween_C: {e}"))?;
    parse(&b)
}

fn parse(b: &[u8]) -> Result<VoteEvent, String> {
    let mut r = Rd { b, p: 0 };
    r.i32()?;
    let event = r.u16()?;
    r.take(2 + 1 + 2 + 2 + 4 + 3 * 2)?;
    let mut groups = BTreeMap::new();
    while r.more()? {
        let (id, pic, max, item) = (r.u16()?, r.u16()?, r.i32()?.max(0) as u32, r.u16()?);
        let mut subs = vec![];
        for _ in 0..r.i32()? {
            let (sid, need) = (r.u16()?, r.i32()?.max(0) as u32);
            r.date()?;
            r.date()?;
            subs.push(Sub { id: sid, need });
        }
        groups.insert(id, Group { pic, max, item, subs });
    }
    if r.p != b.len() {
        return Err(format!("{} bytes left over", b.len() - r.p));
    }
    Ok(VoteEvent { event, groups })
}

/// Stage_C chapter rows (ids ending in 00): the field after the background holds, for an event
/// chapter, its event. Same row layout as `tables::read`.
fn read_chapters(dir: &Path) -> Result<BTreeMap<u32, Vec<u32>>, String> {
    let b = std::fs::read(dir.join("Stage_C.bytes")).map_err(|e| format!("Stage_C: {e}"))?;
    let mut r = Rd { b: &b, p: 0 };
    let mut out: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for _ in 0..r.i32()? {
        let id = r.u16()?;
        r.take(2 + 1 + 2)?;
        let owner = r.u16()?;
        r.take(1 + 4 + 1 + 2 + 2 + 1 + 1 + 2 + 2 + 2 + 3 * 10 + 1)?;
        r.string()?;
        if id % 100 == 0 && owner > 0 {
            out.entry(owner).or_default().push(id);
        }
    }
    Ok(out)
}

/// The events that want the client's single vote table, as (main event, vote event): make-item
/// common event 65's ranking needs 67, common event 91's screen needs 93, and 126 is the table's own.
const TABLE_USERS: [(u32, u32); 3] = [(65, 67), (91, 93), (126, 126)];

/// The vote event the client's vote table names while the server runs, the same rule as
/// `tools/patch_tables.py`: of the running table users, the one that started last; with none
/// running, the table's own event (126).
pub fn table_event() -> Option<u32> {
    let own = data().vote.as_ref().map(|v| v.event)?;
    let now = crate::api::now();
    let events = crate::event::events();
    let live = TABLE_USERS
        .iter()
        .filter_map(|&(main, vote)| events.get(&main).filter(|r| r.is_running(now)).map(|r| (r.start, vote)))
        .max();
    Some(live.map_or(own, |(_, vote)| vote))
}

/// The groups the table holds for `event`: its groups (11, 12, 13) belong to whichever event the
/// client's table names now (`table_event`); none for other vote events.
fn groups(event: u32) -> Option<&'static BTreeMap<u32, Group>> {
    data().vote.as_ref().filter(|_| table_event() == Some(event)).map(|v| &v.groups)
}

/// An event's stage chapters: its Event_C chapter (`parm1`) and every chapter row naming it.
fn chapters_of(event: u32) -> Vec<u32> {
    let mut out: Vec<u32> = data().chapters.get(&event).cloned().unwrap_or_default();
    if let Some(r) = crate::event::events().get(&event).filter(|r| r.parm1 > 0) {
        out.push(r.parm1);
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// The running vote events, oldest first.
fn running() -> Vec<u32> {
    let running = crate::event::running(crate::api::now());
    let events = crate::event::events();
    running.into_iter().filter(|id| events.get(id).is_some_and(|r| r.kind == 9)).collect()
}

/// The vote event the screen is open for: the running one, the table's first if several run.
fn current() -> Option<u32> {
    let live = running();
    let table = table_event();
    live.iter().copied().find(|&e| Some(e) == table).or_else(|| live.first().copied())
}

/// Ticket items of running vote events, kept full by `shop::top_up`.
pub fn cost_items() -> Vec<u32> {
    running().into_iter().filter_map(groups).flat_map(|g| g.values().map(|x| x.item)).filter(|&i| i > 0).collect()
}

fn chapter_rec(p: &Player, chapter: u32) -> save::stage::ChapterRec {
    save::stage::ChapterRec {
        id: chapter,
        flag: p.chapter_flags.get(&chapter).copied().unwrap_or(0),
        stage_recs: p
            .stages
            .range(chapter + 1..chapter + 100)
            .map(|(&id, &flag)| save::stage::Rec { id, flag, ..Default::default() })
            .collect(),
    }
}

/// The login save's `Stage.vote_event`: the running vote events' chapter records.
pub fn login_recs(p: &Player) -> Vec<save::stage::ChapterRec> {
    running().into_iter().flat_map(chapters_of).map(|c| chapter_rec(p, c)).collect()
}

/// The group ids to report for an event: the table's, then any the save has.
fn group_ids(p: &Player, event: u32) -> Vec<u32> {
    let mut ids: Vec<u32> = groups(event).map(|g| g.keys().copied().collect()).unwrap_or_default();
    ids.extend(p.votes.get(&event).into_iter().flat_map(|m| m.keys().copied()));
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn vote_of(p: &Player, event: u32, group: u32) -> Vote {
    p.votes.get(&event).and_then(|m| m.get(&group)).copied().unwrap_or_default()
}

/// `GetVoteEventRec` for `event`: the player's votes and pictures per group, the event's chapter
/// records and the votes in all.
fn record(p: &Player, event: u32) -> stage::GetVoteEventRec {
    let ids = group_ids(p, event);
    stage::GetVoteEventRec {
        event_id: event,
        group_rec: ids
            .iter()
            .map(|&g| {
                let v = vote_of(p, event, g);
                stage::VoteGroup { grp_id: g, pic: v.pic, score: v.score.min(u64::from(u32::MAX)) as u32 }
            })
            .collect(),
        chapter_recs: chapters_of(event).into_iter().map(|c| chapter_rec(p, c)).collect(),
        score_total: ids.iter().map(|&g| vote_of(p, event, g).score).sum(),
    }
}

/// `GetVoteEventAllScore` for `event`: every group's total, which is the player's own votes here.
fn all_score_of(p: &Player, event: u32) -> activity::GetVoteEventAllScore {
    activity::GetVoteEventAllScore {
        event_id: event,
        vote_score: group_ids(p, event)
            .into_iter()
            .map(|g| activity::VoteGroupScore { grp_id: g, score: vote_of(p, event, g).score })
            .collect(),
    }
}

/// `GET gs/stage/vote_event` -> `GetVoteEventRec` (`CustomProtocol.GetVoteEventData`, sent when
/// `UI_Halloween` opens and after a vote or a picture is set). The request names no event; the
/// client takes the reply only if `event_id` is the event its screen is for.
pub async fn vote_event(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    let out = players.with(id, |p| current().map(|e| record(p, e)).unwrap_or_default());
    Ok(ok(&out))
}

/// `GET gs/event/vote/all_score/{event}` -> `GetVoteEventAllScore` (`CustomProtocol.GetVoteAllScore`).
pub async fn all_score(
    State(acc): State<Accounts>,
    State(players): State<Players>,
    headers: HeaderMap,
    UrlPath(event): UrlPath<u32>,
) -> Reply {
    let id = player_id(&acc, &headers)?;
    Ok(ok(&players.with(id, |p| all_score_of(p, event))))
}

/// `POST gs/event/vote/set_score`, `SetVoteScoreRequest{event_id, grp_id, vote_item}` ->
/// `SetVoteScoreResponse{vote_grp, item}`. The client sets the ticket count to `item.pra2` and
/// the group's votes to `vote_grp.score` (both totals, not changes).
pub async fn set_score(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::SetVoteScoreRequest = decode(&headers, &body)?;
    let item = req.vote_item.unwrap_or_default();
    match players.with(id, |p| set_score_in(p, req.event_id, req.grp_id, &item)) {
        Ok(res) => {
            let g = res.vote_grp.unwrap_or_default();
            println!("event/vote/set_score: event {} group {} +{} -> {} votes", req.event_id, g.grp_id, item.pra2, g.score);
            Ok(ok(&res))
        }
        Err(why) => {
            println!("event/vote/set_score: event {} group {} refused: {why}", req.event_id, req.grp_id);
            Err(fail(StatusCode::BAD_REQUEST, why))
        }
    }
}

fn set_score_in(p: &mut Player, event: u32, group: u32, item: &model::Prize) -> Result<activity::SetVoteScoreResponse, &'static str> {
    let n = item.pra2;
    if n == 0 || item.pra1 == 0 {
        return Err("no votes");
    }
    if let Some(gs) = groups(event) {
        let g = gs.get(&group).ok_or("no such group")?;
        if g.item != item.pra1 {
            return Err("not this group's ticket");
        }
    }
    let held = p.items.entry(item.pra1).or_default();
    if *held < n {
        return Err("too few tickets");
    }
    *held -= n;
    let left = *held;
    let v = p.votes.entry(event).or_default().entry(group).or_default();
    v.score = v.score.saturating_add(u64::from(n));
    Ok(activity::SetVoteScoreResponse {
        vote_grp: Some(activity::VoteGroupScore { grp_id: group, score: v.score }),
        item: Some(model::Prize { pra2: left, ..*item }),
    })
}

/// `POST gs/event/vote/set_pic`, `SetVotePic{grp_id, pic_id}` -> `AccResponse`
/// (`UI_Halloween.ClickEpisodeOk`): the picture shown for a group. The request names no event: it
/// goes to the running vote event.
pub async fn set_pic(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::SetVotePic = decode(&headers, &body)?;
    let event = current().ok_or_else(|| fail(StatusCode::BAD_REQUEST, "no vote event running"))?;
    match players.with(id, |p| set_pic_in(p, event, req.grp_id, req.pic_id)) {
        Ok(()) => {
            println!("event/vote/set_pic: event {event} group {} picture {}", req.grp_id, req.pic_id);
            Ok(ok(&crate::pb::login::AccResponse::default()))
        }
        Err(why) => {
            println!("event/vote/set_pic: event {event} group {} picture {} refused: {why}", req.grp_id, req.pic_id);
            Err(fail(StatusCode::BAD_REQUEST, why))
        }
    }
}

fn set_pic_in(p: &mut Player, event: u32, group: u32, pic: u32) -> Result<(), &'static str> {
    if let Some(gs) = groups(event) {
        let g = gs.get(&group).ok_or("no such group")?;
        let total = vote_of(p, event, group).score;
        let open = pic == g.pic || g.subs.iter().any(|s| s.id == pic && s.id <= 10000 && u64::from(s.need) <= total);
        if !open {
            return Err("picture not open");
        }
    }
    p.votes.entry(event).or_default().entry(group).or_default().pic = pic;
    Ok(())
}

/// For a rerun: forgets the event's votes and, for a vote event (`stages`), the stage clears and
/// star claims of all its chapters (`event::reset_in` clears `parm1` only for the kinds it knows).
/// Returns (stages, groups) removed.
pub fn forget(p: &mut Player, event: u32, stages_too: bool) -> (usize, usize) {
    let groups = p.votes.remove(&event).map(|m| m.len()).unwrap_or(0);
    let mut stages = 0;
    if stages_too {
        for c in chapters_of(event) {
            let ids: Vec<u32> = p.stages.range(c + 1..c + 100).map(|(&s, _)| s).collect();
            stages += ids.len();
            for s in ids {
                p.stages.remove(&s);
            }
            p.chapter_flags.remove(&c);
        }
    }
    (stages, groups)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tables() -> Option<&'static Path> {
        let dir = Path::new("../local/tables");
        dir.join("Halloween_C.bytes").exists().then_some(dir)
    }

    #[test]
    fn vote_table_of_event_126() {
        let Some(dir) = tables() else { return };
        let v = read(dir).unwrap();
        assert_eq!(v.event, 126);
        assert_eq!(v.groups.keys().copied().collect::<Vec<_>>(), vec![11, 12, 13]);
        let g = &v.groups[&11];
        assert_eq!((g.pic, g.max, g.item), (0, 18_000_000, 40111));
        let subs: Vec<(u32, u32)> = g.subs.iter().map(|s| (s.id, s.need)).collect();
        assert_eq!(
            subs,
            vec![(711, 0), (712, 9_000_000), (713, 16_200_000), (714, 18_000_000), (36101, 5_400_000), (36102, 12_600_000)]
        );
        let ch = read_chapters(dir).unwrap();
        assert_eq!(ch[&126], vec![35100, 35200, 36100]);
    }

    #[test]
    fn a_truncated_table_is_refused() {
        let Some(dir) = tables() else { return };
        let b = std::fs::read(dir.join("Halloween_C.bytes")).unwrap();
        assert!(parse(&b[..b.len() - 3]).is_err());
    }

    fn with_tables() -> bool {
        tables().is_some() && data().vote.is_some()
    }

    #[test]
    fn votes_take_tickets_and_add_up() {
        if !with_tables() {
            return;
        }
        let mut p = Player::default();
        p.items.insert(40111, 10);
        let t = |n| model::Prize { kind: 4, rarity: 0, pra1: 40111, pra2: n };
        let res = set_score_in(&mut p, 126, 12, &t(4)).unwrap();
        assert_eq!(res.vote_grp, Some(activity::VoteGroupScore { grp_id: 12, score: 4 }));
        assert_eq!(res.item, Some(t(6)));
        let res = set_score_in(&mut p, 126, 12, &t(6)).unwrap();
        assert_eq!((res.vote_grp.unwrap().score, res.item.unwrap().pra2), (10, 0));
        assert_eq!(p.items[&40111], 0);
        assert!(set_score_in(&mut p, 126, 12, &t(1)).is_err(), "no tickets left");
        p.items.insert(40111, 5);
        assert!(set_score_in(&mut p, 126, 99, &t(1)).is_err(), "no such group");
        assert!(set_score_in(&mut p, 126, 11, &model::Prize { pra1: 40112, ..t(1) }).is_err(), "wrong item");
        assert!(set_score_in(&mut p, 126, 11, &t(0)).is_err(), "zero votes");
        assert_eq!(p.items[&40111], 5);
        // the totals are the player's votes; groups never voted for show 0
        let all = all_score_of(&p, 126);
        let scores: Vec<(u32, u64)> = all.vote_score.iter().map(|s| (s.grp_id, s.score)).collect();
        assert_eq!((all.event_id, scores), (126, vec![(11, 0), (12, 10), (13, 0)]));
        // another vote event: no table groups, any group is taken
        assert!(set_score_in(&mut p, 103, 1, &t(2)).is_ok());
        assert_eq!(p.votes[&103][&1].score, 2);
    }

    #[test]
    fn pictures_open_with_the_total() {
        if !with_tables() {
            return;
        }
        let mut p = Player::default();
        assert!(set_pic_in(&mut p, 126, 11, 711).is_ok(), "needs 0 votes");
        assert!(set_pic_in(&mut p, 126, 11, 712).is_err(), "needs 9,000,000");
        assert!(set_pic_in(&mut p, 126, 11, 36101).is_err(), "an after-story, not a picture");
        assert!(set_pic_in(&mut p, 126, 14, 711).is_err());
        p.votes.entry(126).or_default().entry(11).or_default().score = 9_000_000;
        assert!(set_pic_in(&mut p, 126, 11, 712).is_ok());
        assert_eq!(p.votes[&126][&11], Vote { score: 9_000_000, pic: 712 });
        // the group's default picture is always allowed
        assert!(set_pic_in(&mut p, 126, 11, 0).is_ok());
        p.stages.extend([(35101, 1), (35201, 15), (36101, 1), (23901, 15)]);
        p.chapter_flags.insert(35200, 1);
        let rec = record(&p, 126);
        assert_eq!(rec.event_id, 126);
        let groups: Vec<(u32, u32, u32)> = rec.group_rec.iter().map(|g| (g.grp_id, g.pic, g.score)).collect();
        assert_eq!(groups, vec![(11, 0, 9_000_000), (12, 0, 0), (13, 0, 0)]);
        assert_eq!(rec.score_total, 9_000_000);
        let ch: Vec<(u32, u32, usize)> = rec.chapter_recs.iter().map(|c| (c.id, c.flag, c.stage_recs.len())).collect();
        // chapter 35100 is event 126's parm1 too; listed once
        assert!(ch.contains(&(35100, 0, 1)) && ch.contains(&(35200, 1, 1)) && ch.contains(&(36100, 0, 1)), "{ch:?}");
        assert_eq!(ch.len(), 3);
    }

    #[test]
    fn a_rerun_forgets_votes() {
        if !with_tables() {
            return;
        }
        let mut p = Player::default();
        p.votes.entry(126).or_default().insert(11, Vote { score: 5, pic: 0 });
        p.votes.entry(18).or_default().insert(11, Vote { score: 7, pic: 0 });
        p.stages.extend([(35101, 1), (35201, 15), (36101, 1), (23901, 15)]);
        p.chapter_flags.insert(35200, 1);
        assert_eq!(forget(&mut p, 126, true), (3, 1));
        assert!(!p.votes.contains_key(&126) && p.votes.contains_key(&18));
        assert_eq!(p.stages.keys().copied().collect::<Vec<_>>(), vec![23901]);
        assert!(p.chapter_flags.is_empty());
        assert_eq!(forget(&mut p, 18, false), (0, 1));
    }
}
