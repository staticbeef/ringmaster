//! Event leaderboards and rank rewards (specs/leaderboard.md).
//!
//! Two screens rank players: `UI_RankList` (opened from the vote, music, Tanabata, time-crack and
//! tower screens) and `UI_RankListAward` (opened from the make-item screen and the exchange of a
//! vote event; it has a rank tab and a reward tab). Both ask `event/common/lb` for one board: an
//! event and a key (a vote group, a music sheet, or 0). The reward tab asks `event/lb/info` for the
//! player's rank in each of the event's two stages and which stage rewards were taken, and sends
//! `event/lb/reward` by itself when a finished stage has an untaken reward.
//!
//! Local rules: the player is the only one ranked. A board holds the player alone, at rank 1, when
//! their score for it is above 0; otherwise it is empty. Rank rewards come from RankList_C (one
//! row per event, two stages with their own reward tiers); the player takes the rank 1 tier of
//! each stage once, after the stage ended.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};

use crate::accounts::Accounts;
use crate::api::{decode, fail, now, ok};
use crate::event::EventRow;
use crate::pb::activity;
use crate::player::{Player, Players, Reply, player_id};
use crate::tables::{Rd, Reward};

/// The stages of a ranking (`UI_RankListAward.MAX_REWARD_STEP`).
pub const STAGES: u32 = 2;

/// One reward tier of a stage (`TRankRewardSubData`). Ranks above 10000 are shares of the field
/// (10010 = 1%), shown as percentages.
pub struct Tier {
    pub stage: u32,
    pub first: u32,
    pub last: u32,
    pub rewards: Vec<Reward>,
}

/// One event's ranking (`TRankRewardData`). Stage 1 runs from `start` to `step`, stage 2 from `step`
/// to `end` (`TRankRewardData.NowStep`). Dates as the table has them (unix seconds).
pub struct Board {
    pub event: u32,
    /// kept for the spec and tests; no rule reads it (a stage is judged by its end alone)
    #[allow(dead_code)]
    pub start: i64,
    pub step: i64,
    pub end: i64,
    pub tiers: Vec<Tier>,
}

impl Board {
    /// When a stage's ranking closes (`TRankRewardData.EndTime`).
    pub fn stage_end(&self, stage: u32) -> i64 {
        if stage == 1 { self.step } else { self.end }
    }

    /// The tier that pays this rank in this stage.
    pub fn tier(&self, stage: u32, rank: u32) -> Option<&Tier> {
        self.tiers.iter().find(|t| t.stage == stage && t.first <= rank && rank <= t.last)
    }
}

static BOARDS: OnceLock<BTreeMap<u32, Board>> = OnceLock::new();

fn boards() -> &'static BTreeMap<u32, Board> {
    BOARDS.get_or_init(|| {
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
            for x in b.values() {
                crate::detail!(
                    "rank rewards: event {}, {} tiers in {} stages",
                    x.event,
                    x.tiers.len(),
                    x.tiers.iter().map(|t| t.stage).max().unwrap_or(0)
                );
            }
            b
        }
        Err(e) => {
            crate::detail!("rank rewards: not loaded ({e})");
            BTreeMap::new()
        }
    };
    let _ = BOARDS.set(b);
}

/// RankList_C (`GData.LoadRankRewardData`): while an i32 marker is above 0, u16 event, start, step
/// and end dates (5 x u16 each), i32 n tiers of u8 stage, u16 first rank, u16 last rank and three
/// 10-byte rewards (kind 0 = none).
fn read(dir: &Path) -> Result<BTreeMap<u32, Board>, String> {
    let b = std::fs::read(dir.join("RankList_C.bytes")).map_err(|e| format!("RankList_C: {e}"))?;
    parse(&b)
}

fn parse(b: &[u8]) -> Result<BTreeMap<u32, Board>, String> {
    let mut r = Rd { b, p: 0 };
    let mut out = BTreeMap::new();
    while r.more()? {
        let event = r.u16()?;
        let (start, step, end) = (r.date()?, r.date()?, r.date()?);
        let mut tiers = vec![];
        for _ in 0..r.i32()? {
            let stage = r.u8()?;
            let (first, last) = (r.u16()?, r.u16()?);
            let mut rewards = vec![];
            for _ in 0..3 {
                let w = crate::alchemy::reward(&mut r)?;
                if w.kind != 0 {
                    rewards.push(w);
                }
            }
            tiers.push(Tier { stage, first, last, rewards });
        }
        out.insert(event, Board { event, start, step, end, tiers });
    }
    Ok(out)
}

/// Whether a stage's ranking is over. The client reads RankList_C itself, and the rerun patch may
/// or may not have moved its dates, so a stage counts as over once either its table end or its
/// moved end has passed. The client only offers a reward when its own copy says the stage ended.
fn stage_over(b: &Board, stage: u32, shift: i64, now: i64) -> bool {
    let end = b.stage_end(stage);
    end != 0 && (now >= end || now >= end + shift)
}

/// The events that share a main event with `event` (itself included).
fn family(event: u32, events: &BTreeMap<u32, EventRow>) -> Vec<u32> {
    let main = events.get(&event).map_or(event, |r| r.main);
    let mut ids: Vec<u32> = events.iter().filter(|(id, r)| **id == main || r.main == main).map(|(id, _)| *id).collect();
    if !ids.contains(&event) {
        ids.push(event);
    }
    ids
}

/// The player's score on one board. `key` is the vote group (vote events), the music sheet (music
/// events) or 0 for the whole event.
/// - vote event (kind 9) with votes cast: the votes for the group, or all votes for key 0;
/// - music event (kind 13): the best score of the sheet, or the total of all plays for key 0;
/// - otherwise (and for the make-item event's vote event 67, which has no vote data): the item
///   making total of the events under the same main event, else the event points of those
///   events added up.
pub fn score_in(p: &Player, event: u32, key: u32, events: &BTreeMap<u32, EventRow>) -> u64 {
    let kind = events.get(&event).map_or(0, |r| r.kind);
    if kind == 9 {
        if let Some(g) = p.votes.get(&event).filter(|g| g.values().any(|v| v.score > 0)) {
            return if key == 0 { g.values().map(|v| v.score).sum() } else { g.get(&key).map_or(0, |v| v.score) };
        }
    }
    if kind == 13 {
        let r = p.music.get(&event);
        return if key == 0 { r.map_or(0, |r| r.total) } else { r.and_then(|r| r.best.get(&key)).map_or(0, |b| u64::from(b.score)) };
    }
    let fam = family(event, events);
    let made: u64 = fam.iter().filter_map(|e| p.make_item.get(e)).map(|r| r.total).sum();
    if made > 0 {
        return made;
    }
    fam.iter().filter_map(|e| p.event_points.get(e)).map(|&n| u64::from(n)).sum()
}

/// Rank 1 with a score, else unranked (0).
fn rank_of(score: u64) -> u64 {
    u64::from(score > 0)
}

fn board_in(p: &Player, event: u32, key: u32, events: &BTreeMap<u32, EventRow>, now: i64) -> activity::GetKeyPraLeaderBoardResponse {
    let score = score_in(p, event, key, events);
    let rank = rank_of(score);
    let ranks = if rank > 0 {
        vec![activity::leader_board::RankInfo { user_id: p.id, score: score as i64, ts: now, basic_info: Some(crate::social::basic(p)) }]
    } else {
        vec![]
    };
    activity::GetKeyPraLeaderBoardResponse {
        // the screens drop a board whose event is not theirs
        lb: Some(activity::LeaderBoard { event_id: event, ranks }),
        self_rank: rank,
        self_score: score as i64,
        self_ts: if rank > 0 { now } else { 0 },
        self_val: 0,
    }
}

/// `POST gs/event/common/lb`, `GetKeyPraLeaderBoardRequest{event_id, key_pra}` ->
/// `GetKeyPraLeaderBoardResponse{lb, self_rank, self_score, self_ts, self_val}`
/// (`UI_RankList.AskCommonRankList`, `CustomProtocol.AskRankList` from `UI_RankListAward`). Never
/// refused: any event gets a board (empty when the player has no score on it).
pub async fn board(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::GetKeyPraLeaderBoardRequest = decode(&headers, &body)?;
    let res = players.with(id, |p| board_in(p, req.event_id, req.key_pra, crate::event::events(), now()));
    println!("event/common/lb: event {} key {}: score {}, rank {}", req.event_id, req.key_pra, res.self_score, res.self_rank);
    Ok(ok(&res))
}

fn info_in(p: &Player, event: u32, events: &BTreeMap<u32, EventRow>, now: i64) -> activity::GetRankRewardRecResponse {
    let score = score_in(p, event, 0, events);
    let rank = rank_of(score);
    // always both stages: the screens index the list by stage and fail on a short one
    let info = (1..=STAGES)
        .map(|section| activity::RankListInfo {
            section,
            recs: vec![],
            self_score: score,
            self_rank: rank,
            self_ts: if rank > 0 { now as u64 } else { 0 },
            rank_count: rank as u32,
        })
        .collect();
    activity::GetRankRewardRecResponse { info, flag: p.rank_rewards.get(&event).copied().unwrap_or(0) }
}

/// `POST gs/event/lb/info`, `GetRankRewardRecRequest{event_id}` -> `GetRankRewardRecResponse{info,
/// flag}` (`CustomProtocol.AskRankReward`). Sent by `UI_MakeMain.OpenUI` (which shows itself only
/// in this reply's callback), the vote exchange (`UI_Exchange.SetUI`, only when RankList_C has a
/// row for the vote event) and the reward tab. Never refused.
pub async fn info(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::GetRankRewardRecRequest = decode(&headers, &body)?;
    let res = players.with(id, |p| info_in(p, req.event_id, crate::event::events(), now()));
    println!("event/lb/info: event {}: rank {}, score {}, taken {:#b}", req.event_id, res.info[0].self_rank, res.info[0].self_score, res.flag);
    Ok(ok(&res))
}

/// Takes the rank reward of the first stage that is over, untaken, and has the player ranked. One
/// stage per call: the reward tab asks again for the next one if its own dates say it is over.
fn claim_in(
    p: &mut Player,
    event: u32,
    events: &BTreeMap<u32, EventRow>,
    boards: &BTreeMap<u32, Board>,
    shift: i64,
    now: i64,
) -> Result<activity::GetRankRewardResponse, &'static str> {
    let b = boards.get(&event).ok_or("the event has no rank rewards")?;
    let score = score_in(p, event, 0, events);
    let rank = rank_of(score);
    if rank == 0 {
        return Err("not ranked");
    }
    let taken = p.rank_rewards.get(&event).copied().unwrap_or(0);
    let stage = (1..=STAGES)
        .find(|&s| taken & (1 << (s - 1)) == 0 && stage_over(b, s, shift, now))
        .ok_or("no finished stage with an untaken reward")?;
    let prizes: Vec<_> = b.tier(stage, rank as u32).map(|t| t.rewards.iter().map(|w| crate::shop::prize(w, 1)).collect()).unwrap_or_default();
    for z in &prizes {
        p.give(z);
    }
    *p.rank_rewards.entry(event).or_default() |= 1 << (stage - 1);
    Ok(activity::GetRankRewardResponse {
        event_id: event,
        rewards: vec![activity::RankRewardInfo { section: stage, self_score: score, self_rank: rank, prizes }],
    })
}

/// `POST gs/event/lb/reward`, `GetRankRewardRequest{event_id}` -> `GetRankRewardResponse{event_id,
/// rewards}` (`CustomProtocol.GetRankReward`, sent by `UI_RankListAward.UpdateRewardUI` when
/// `CheckAskReward` finds a finished stage with a rank and no reward taken). The client adds the
/// prizes to its bag itself, marks each `section` taken and shows the prizes. Refused (400) when
/// nothing is due: an empty reply would make the reward tab ask again at once.
pub async fn reward(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::GetRankRewardRequest = decode(&headers, &body)?;
    let shift = crate::event::rerun_shift(req.event_id);
    let res = players.with(id, |p| claim_in(p, req.event_id, crate::event::events(), boards(), shift, now()));
    match res {
        Ok(r) => {
            println!("event/lb/reward: event {} stage {}: {} prizes", req.event_id, r.rewards[0].section, r.rewards[0].prizes.len());
            Ok(ok(&r))
        }
        Err(why) => {
            println!("event/lb/reward: event {}: refused: {why}", req.event_id);
            Err(fail(StatusCode::BAD_REQUEST, why))
        }
    }
}

/// For a rerun: forgets which rank rewards of the event were taken. Returns how many records went.
pub fn forget(p: &mut Player, event: u32) -> usize {
    usize::from(p.rank_rewards.remove(&event).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use prost::Message;

    fn row(main: u32, kind: u32) -> EventRow {
        EventRow { main, kind, parm1: 0, parm2: 0, start: 0, exchange: 0, allies: 0, end: 0 }
    }

    /// Event 65 (common), 66 (make-item), 67 (its vote event), 126 (vote), 30/31 (music).
    fn events() -> BTreeMap<u32, EventRow> {
        BTreeMap::from([(65, row(65, 12)), (66, row(65, 16)), (67, row(65, 9)), (126, row(126, 9)), (30, row(30, 12)), (31, row(30, 13))])
    }

    fn board_67() -> Board {
        let w = |kind, pra1, pra2| Reward { kind, rarity: 1, pra1, pra2 };
        Board {
            event: 67,
            start: 1000,
            step: 2000,
            end: 3000,
            tiers: vec![
                Tier { stage: 1, first: 1, last: 1, rewards: vec![w(2, 1, 6000), w(4, 27506, 200)] },
                Tier { stage: 1, first: 2, last: 2, rewards: vec![w(2, 1, 5000)] },
                Tier { stage: 2, first: 1, last: 1, rewards: vec![w(2, 1, 6000)] },
            ],
        }
    }

    #[test]
    fn table_of_event_67() {
        let dir = Path::new("../local/tables");
        if !dir.join("RankList_C.bytes").exists() {
            return;
        }
        let b = read(dir).unwrap();
        let x = &b[&67];
        assert_eq!(x.start, crate::tables::local_to_unix(2024, 9, 26, 15, 0));
        assert_eq!(x.step, crate::tables::local_to_unix(2024, 10, 10, 15, 0));
        assert_eq!(x.end, crate::tables::local_to_unix(2024, 10, 25, 12, 0));
        assert_eq!(x.tiers.len(), 24);
        let t = x.tier(1, 1).unwrap();
        let got: Vec<(u32, u32, u32)> = t.rewards.iter().map(|w| (w.kind, w.pra1, w.pra2)).collect();
        assert_eq!(got, vec![(2, 1, 6000), (4, 27506, 200), (4, 27004, 10)]);
        assert_eq!(x.tier(2, 1).unwrap().rewards.len(), 3);
        // the share tiers (10070 to 10080 = the last 7% to 8%) pay gold
        assert_eq!(x.tiers.last().map(|t| (t.stage, t.first, t.last, t.rewards[0].kind)), Some((2, 10070, 10080, 1)));
    }

    #[test]
    fn parse_reads_to_the_end_without_a_closing_marker() {
        let mut b = vec![];
        b.extend(1i32.to_le_bytes());
        b.extend(67u16.to_le_bytes());
        for d in [[2024u16, 9, 26, 15, 0], [2024, 10, 10, 15, 0], [2024, 10, 25, 12, 0]] {
            for v in d {
                b.extend(v.to_le_bytes());
            }
        }
        b.extend(1i32.to_le_bytes());
        b.extend([1u8]);
        b.extend(1u16.to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend([1u8, 0]);
        b.extend(0u32.to_le_bytes());
        b.extend(20000u32.to_le_bytes());
        b.extend([0u8; 20]);
        let x = parse(&b).unwrap();
        assert_eq!(x[&67].tiers[0].rewards.len(), 1);
        assert_eq!(x[&67].tiers[0].rewards[0].pra2, 20000);
    }

    #[test]
    fn scores_come_from_each_event_kinds_own_record() {
        let ev = events();
        let mut p = Player::default();
        assert_eq!(score_in(&p, 67, 0, &ev), 0);
        // vote event 67 has no votes: the item making total under the same main event
        p.make_item.insert(66, crate::makeitem::Rec { flag: 1, best: 40, total: 120 });
        assert_eq!(score_in(&p, 67, 0, &ev), 120);
        assert_eq!(score_in(&p, 67, 11, &ev), 120);
        // a vote event with votes: per group, all groups for key 0
        let g = BTreeMap::from([(11, crate::vote::Vote { score: 7, pic: 0 }), (12, crate::vote::Vote { score: 5, pic: 0 })]);
        p.votes.insert(126, g);
        assert_eq!((score_in(&p, 126, 0, &ev), score_in(&p, 126, 11, &ev), score_in(&p, 126, 13, &ev)), (12, 7, 0));
        // music: the sheet's best play, or the total
        let mut m = crate::music::Rec { total: 900, ..Default::default() };
        m.best.insert(50011, crate::music::Best { score: 400, good: 0, great: 0, bonus: 0, miss: 0 });
        p.music.insert(31, m);
        assert_eq!((score_in(&p, 31, 0, &ev), score_in(&p, 31, 50011, &ev), score_in(&p, 31, 50012, &ev)), (900, 400, 0));
        // anything else: the event points of the events under the same main event
        p.event_points.insert(30, 55);
        assert_eq!(score_in(&p, 30, 0, &ev), 55);
        let mut q = Player::default();
        q.event_points.insert(65, 40);
        q.event_points.insert(66, 2);
        assert_eq!(score_in(&q, 67, 0, &ev), 42);
        assert_eq!(score_in(&p, 999, 0, &ev), 0);
    }

    #[test]
    fn a_board_holds_the_player_alone_and_only_with_a_score() {
        let ev = events();
        let mut p = Player { id: 77, name: "Me".into(), ..Default::default() };
        let r = board_in(&p, 67, 0, &ev, 5000);
        assert_eq!((r.self_rank, r.self_score), (0, 0));
        let lb = r.lb.unwrap();
        assert_eq!(lb.event_id, 67);
        assert!(lb.ranks.is_empty());
        p.make_item.insert(66, crate::makeitem::Rec { flag: 0, best: 30, total: 30 });
        let r = board_in(&p, 67, 0, &ev, 5000);
        assert_eq!((r.self_rank, r.self_score, r.self_ts), (1, 30, 5000));
        let e = &r.lb.as_ref().unwrap().ranks[0];
        assert_eq!((e.user_id, e.score), (77, 30));
        assert_eq!(e.basic_info.as_ref().map(|b| b.name.as_str()), Some("Me"));
    }

    #[test]
    fn info_always_has_both_stages_and_the_taken_flags() {
        let ev = events();
        let mut p = Player::default();
        let r = info_in(&p, 67, &ev, 5000);
        assert_eq!(r.info.iter().map(|i| (i.section, i.self_rank)).collect::<Vec<_>>(), vec![(1, 0), (2, 0)]);
        assert!(!r.encode_to_vec().is_empty());
        p.make_item.insert(66, crate::makeitem::Rec { flag: 0, best: 30, total: 30 });
        p.rank_rewards.insert(67, 0b01);
        let r = info_in(&p, 67, &ev, 5000);
        assert_eq!(r.flag, 1);
        assert_eq!((r.info[1].self_rank, r.info[1].self_score, r.info[1].rank_count), (1, 30, 1));
    }

    #[test]
    fn a_stage_reward_is_taken_once_after_the_stage_ends() {
        let ev = events();
        let boards = BTreeMap::from([(67, board_67())]);
        let mut p = Player::default();
        // no score: nothing
        assert!(claim_in(&mut p, 67, &ev, &boards, 0, 2500).is_err());
        p.make_item.insert(66, crate::makeitem::Rec { flag: 0, best: 30, total: 30 });
        // stage 1 still running
        assert!(claim_in(&mut p, 67, &ev, &boards, 0, 1500).is_err());
        let gems = p.gamept_free;
        let r = claim_in(&mut p, 67, &ev, &boards, 0, 2500).unwrap();
        assert_eq!((r.event_id, r.rewards.len(), r.rewards[0].section, r.rewards[0].self_rank), (67, 1, 1, 1));
        assert_eq!(r.rewards[0].prizes.len(), 2);
        assert_eq!(p.gamept_free, gems + 6000);
        assert_eq!(p.items.get(&27506), Some(&200));
        assert_eq!(p.rank_rewards[&67], 1);
        // stage 1 taken, stage 2 still running
        assert!(claim_in(&mut p, 67, &ev, &boards, 0, 2500).is_err());
        let r = claim_in(&mut p, 67, &ev, &boards, 0, 3000).unwrap();
        assert_eq!(r.rewards[0].section, 2);
        assert_eq!(p.rank_rewards[&67], 3);
        assert!(claim_in(&mut p, 67, &ev, &boards, 0, 9999).is_err());
        // an event without a RankList_C row
        assert!(claim_in(&mut p, 126, &ev, &boards, 0, 9999).is_err());
    }

    #[test]
    fn one_stage_per_claim_and_either_date_counts() {
        let ev = events();
        let boards = BTreeMap::from([(67, board_67())]);
        let mut p = Player::default();
        p.make_item.insert(66, crate::makeitem::Rec { flag: 0, best: 30, total: 30 });
        // a rerun moved the event by 10000 s; the client's unpatched table says both stages ended
        let r = claim_in(&mut p, 67, &ev, &boards, 10_000, 4000).unwrap();
        assert_eq!(r.rewards[0].section, 1);
        let r = claim_in(&mut p, 67, &ev, &boards, 10_000, 4000).unwrap();
        assert_eq!(r.rewards[0].section, 2);
        // a rerun clears it
        assert_eq!(forget(&mut p, 67), 1);
        assert_eq!(forget(&mut p, 67), 0);
        assert!(p.rank_rewards.is_empty());
    }
}
