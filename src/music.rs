//! The music (rhythm) event (specs/music.md; Event_C kind 13 "MusicEvent", event 31 under common
//! event 30 "Sand Summer"; kind 20 event 92 under 91 uses the same calls). The client plays the
//! rhythm game itself (`UI_MugBattle`, `UI_Mug2Battle`) and sends the note counts; the server works
//! out the score from MusicBattle_C and the score skill, keeps each sheet's best, pays the score as
//! event points, levels skills with the skill item and pays the star rewards of MusicEvent_C.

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

/// The skill whose value is the percent added to great and good notes
/// (`UI_MugBattle.CountSkillBasicData`, `GData.GetEventSkillValue(event, 2)`).
pub const SCORE_SKILL: u32 = 2;

/// A song of a music event (MusicEvent_C, `TSandSummerMusicData`). The client checks its dates,
/// story stage and lower difficulties itself; the server keeps them for the tests and the spec.
#[cfg_attr(not(test), allow(dead_code))]
pub struct Song {
    pub id: u32,
    pub boss: u32,
    /// a stage that must be cleared before the song opens (0 = none)
    pub pre_stage: u32,
    /// the song is open between these dates (unix seconds; the client checks them)
    pub start: i64,
    pub end: i64,
}

/// A star reward: `reward` once `num` stars are reached (`TSandSummerGiftData`).
pub struct Gift {
    pub num: u32,
    pub reward: Reward,
}

/// One playable sheet: a song at one difficulty (MusicBattle_C, `TMusicBattleLvData`).
#[cfg_attr(not(test), allow(dead_code))]
pub struct Sheet {
    pub id: u32,
    pub song: u32,
    pub diff: u32,
    /// the sheet that opens this one (the song's lower difficulty), 0 = open
    pub pass_sheet: u32,
    /// points per good, great and bonus note
    pub good: u32,
    pub great: u32,
    pub bonus: u32,
    /// the item one play takes, and how many
    pub spend_item: u32,
    pub spend: u32,
    /// GameRank_C group of the sheet's score ranks (0 = none)
    pub rank_group: u32,
}

/// A skill (EventSkill_C, `TMugEventSkillData`); its value at level n is `values[n]`.
pub struct Skill {
    pub values: Vec<u32>,
    /// the item and count one level-up takes
    pub item: u32,
    pub need: u32,
}

/// A score rank of a GameRank_C group (`TGameRankRewardData`).
pub struct Rank {
    /// the least score of the rank
    pub score: u32,
    pub first: Reward,
    pub drop: Reward,
}

/// Everything of one music event.
#[derive(Default)]
pub struct Event {
    pub id: u32,
    pub songs: Vec<Song>,
    pub gifts: Vec<Gift>,
    /// MusicBattle_C `getGift`: a sheet counts as a star once its rank index + 1 reaches it
    pub get_gift: u32,
    pub sheets: BTreeMap<u32, Sheet>,
    pub skills: BTreeMap<u32, Skill>,
}

#[derive(Default)]
pub struct Data {
    pub events: BTreeMap<u32, Event>,
    pub ranks: BTreeMap<u32, Vec<Rank>>,
}

/// A sheet's best play (`MusicStageRec`).
#[derive(Clone, Copy, Default, Debug, PartialEq, Serialize, Deserialize)]
pub struct Best {
    pub score: u32,
    pub good: u32,
    pub great: u32,
    pub bonus: u32,
    pub miss: u32,
}

/// A player's record of one music event.
#[derive(Clone, Default, Debug, Serialize, Deserialize)]
pub struct Rec {
    /// the score of every play added up (`music_total_score`)
    #[serde(default)]
    pub total: u64,
    /// sheet id -> best play
    #[serde(default)]
    pub best: BTreeMap<u32, Best>,
    /// skill id -> level (0 when missing)
    #[serde(default)]
    pub skills: BTreeMap<u32, u32>,
    /// the stars the star rewards were taken up to (`star_flag`, `rewarded_score`)
    #[serde(default)]
    pub star: u32,
}

/// The play started last: its event, sheet and serial.
#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub event: u32,
    pub sheet: u32,
    pub sn: u64,
}

static DATA: OnceLock<Data> = OnceLock::new();

pub fn data() -> &'static Data {
    DATA.get_or_init(|| {
        // tests run in any order: whichever touches the data first loads the real tables
        #[cfg(test)]
        if let Ok(d) = read(Path::new("../local/tables")) {
            return d;
        }
        Data::default()
    })
}

pub fn load(dir: &Path) {
    let d = match read(dir) {
        Ok(d) => {
            crate::detail!(
                "music events: {:?}",
                d.events.iter().map(|(id, e)| format!("{id} ({} songs, {} sheets, {} skills)", e.songs.len(), e.sheets.len(), e.skills.len())).collect::<Vec<_>>()
            );
            d
        }
        Err(e) => {
            crate::detail!("music events: not loaded ({e})");
            Data::default()
        }
    };
    let _ = DATA.set(d);
}

fn read(dir: &Path) -> Result<Data, String> {
    let file = |name: &str| std::fs::read(dir.join(format!("{name}.bytes"))).map_err(|e| format!("{name}: {e}"));
    let mut events: BTreeMap<u32, Event> = BTreeMap::new();

    // MusicEvent_C (`GData.LoadMusicEventData`), until the end: i32, u16 event, u16 background,
    // i32 n and n 33-byte songs (u16 id, bgm, short bgm, name; u8 boss; u16 picture, story stage
    // needed; start and end dates), i32 m and m 12-byte star rewards (u16 stars, reward).
    let b = file("MusicEvent_C")?;
    let mut r = Rd { b: &b, p: 0 };
    while r.p < b.len() {
        r.i32()?;
        let id = r.u16()?;
        r.u16()?;
        let e = events.entry(id).or_insert_with(|| Event { id, ..Default::default() });
        for _ in 0..r.i32()? {
            let song = r.u16()?;
            r.take(6)?;
            let boss = r.u8()?;
            r.u16()?;
            let pre_stage = r.u16()?;
            let (start, end) = (r.date()?, r.date()?);
            e.songs.push(Song { id: song, boss, pre_stage, start, end });
        }
        for _ in 0..r.i32()? {
            let num = r.u16()?;
            e.gifts.push(Gift { num, reward: crate::alchemy::reward(&mut r)? });
        }
    }

    // EventSkill_C (`GData.LoadMusicEventSkillData`), until the end: i32, u16 event, i32 n and n
    // 20-byte skills (u16 id, text, icon; 5 x u16 values by level; u16 item, u16 count).
    let b = file("EventSkill_C")?;
    let mut r = Rd { b: &b, p: 0 };
    while r.p < b.len() {
        r.i32()?;
        let id = r.u16()?;
        let e = events.entry(id).or_insert_with(|| Event { id, ..Default::default() });
        for _ in 0..r.i32()? {
            let skill = r.u16()?;
            r.take(4)?;
            let values = (0..5).map(|_| r.u16()).collect::<Result<Vec<_>, _>>()?;
            let (item, need) = (r.u16()?, r.u16()?);
            e.skills.insert(skill, Skill { values, item, need });
        }
    }

    // MusicBattle_C (`GData.LoadMusicBattleData`), until the end: i32, u16 event, 3 x u16
    // character pictures, u16 stand, attack, miss and win pictures, auto, getGift, pass rank; i32 n
    // and n 30-byte sheets (u16 song, difficulty, sheet, 3 backgrounds, sheet needed, good, great
    // and bonus points; i32 item, i32 count; u16 rank group).
    let b = file("MusicBattle_C")?;
    let mut r = Rd { b: &b, p: 0 };
    while r.p < b.len() {
        r.i32()?;
        let id = r.u16()?;
        r.take(2 * 8)?;
        let get_gift = r.u16()?;
        r.u16()?;
        let e = events.entry(id).or_insert_with(|| Event { id, ..Default::default() });
        e.get_gift = get_gift;
        for _ in 0..r.i32()? {
            let (song, diff, sheet) = (r.u16()?, r.u16()?, r.u16()?);
            r.take(6)?;
            let pass_sheet = r.u16()?;
            let (good, great, bonus) = (r.u16()?, r.u16()?, r.u16()?);
            let spend_item = r.i32()?.max(0) as u32;
            let spend = r.i32()?.max(0) as u32;
            let rank_group = r.u16()?;
            e.sheets.insert(sheet, Sheet { id: sheet, song, diff, pass_sheet, good, great, bonus, spend_item, spend, rank_group });
        }
    }

    // GameRank_C (`GData.LoadGameRankRewardData`): i32 n, then 25-byte rows (u16 group, u8 rank,
    // u16 score, first-time reward, reward).
    let mut ranks: BTreeMap<u32, Vec<Rank>> = BTreeMap::new();
    if let Ok(b) = file("GameRank_C") {
        let mut r = Rd { b: &b, p: 0 };
        for _ in 0..r.i32()? {
            let group = r.u16()?;
            r.u8()?; // rank number, the row's place in its group
            let score = r.u16()?;
            let (first, drop) = (crate::alchemy::reward(&mut r)?, crate::alchemy::reward(&mut r)?);
            ranks.entry(group).or_default().push(Rank { score, first, drop });
        }
    }
    // Local rule, matching tools/patch_tables.py: event 31's sheets use rank group 0, which has no
    // rows in 5.6.0, and the client's MugGiftOpen then reads past the end and stops UI_MugMain's
    // setup (specs/music.md section 9.9). The patcher adds five group-0 rows with group 1's least
    // scores and no rewards; the server counts stars and difficulty locks with the same rows.
    if !ranks.is_empty() && !ranks.contains_key(&0) {
        let none = Reward { kind: 0, rarity: 0, pra1: 0, pra2: 0 };
        let rows = GROUP0_SCORES.iter().map(|&score| Rank { score, first: none.clone(), drop: none.clone() }).collect();
        ranks.insert(0, rows);
    }
    Ok(Data { events, ranks })
}

/// Least scores of the rank group 0 rows added for 5.6.0 (group 1's).
pub const GROUP0_SCORES: [u32; 5] = [1, 8, 550, 870, 1750];

/// The music event an id names: its own (31), or the one under a main event (30).
pub fn event_of(id: u32) -> Option<&'static Event> {
    let d = data();
    d.events.get(&id).filter(|e| !e.sheets.is_empty()).or_else(|| {
        let rows = crate::event::events();
        d.events.values().find(|e| !e.sheets.is_empty() && rows.get(&e.id).is_some_and(|row| row.main == id && row.main != e.id))
    })
}

/// `GFunction.MugNowScoreLv`: -2 for no score, else the index of the highest rank whose least
/// score the score reaches, -1 when none (and always -1 for a sheet without ranks).
pub fn rank_index(score: u32, group: u32) -> i32 {
    if score == 0 {
        return -2;
    }
    let ranks = data().ranks.get(&group).map(Vec::as_slice).unwrap_or(&[]);
    ranks.iter().take_while(|r| r.score <= score).count() as i32 - 1
}

/// Stars as the client counts them (`GFunction.MugGetGiftGetCount`): sheets whose best score's
/// rank index + 1 reaches the event's `getGift`. A sheet without ranks never counts, so 5.6.0's
/// event 31 (rank group 0 everywhere) shows 0 stars and never offers its star rewards.
pub fn stars(e: &Event, rec: Option<&Rec>) -> u32 {
    let Some(rec) = rec else { return 0 };
    e.sheets
        .values()
        .filter(|s| rec.best.get(&s.id).is_some_and(|b| rank_index(b.score, s.rank_group) + 1 >= e.get_gift as i32))
        .count() as u32
}

fn skill_value(e: &Event, rec: Option<&Rec>, skill: u32) -> u32 {
    let lv = rec.and_then(|r| r.skills.get(&skill)).copied().unwrap_or(0) as usize;
    e.skills.get(&skill).and_then(|s| s.values.get(lv)).copied().unwrap_or(0)
}

/// The score of a play: great and good notes at their points raised by the score skill's percent
/// (the raise rounded down, `UI_MugBattle.CountSkillBasicData`), bonus notes at their points.
pub fn score_of(sheet: &Sheet, percent: u32, good: u32, great: u32, bonus: u32) -> u32 {
    let raised = |pts: u32| u64::from(pts + pts * percent / 100);
    let s = u64::from(great) * raised(sheet.great) + u64::from(good) * raised(sheet.good) + u64::from(bonus) * u64::from(sheet.bonus);
    s.min(u64::from(u32::MAX)) as u32
}

/// One event's `MusicEventRec`; `event_id` is the id asked for (the client keeps the record only
/// when it matches), so the reply is never empty.
fn rec_pb(p: &Player, asked: u32, e: &Event) -> activity::MusicEventRec {
    let rec = p.music.get(&e.id);
    activity::MusicEventRec {
        event_id: asked,
        music_total_score: rec.map_or(0, |r| r.total),
        music_recs: rec
            .into_iter()
            .flat_map(|r| r.best.iter())
            .map(|(&music_id, b)| activity::MusicStageRec { music_id, best_score: b.score, good: b.good, great: b.great, bonus: b.bonus, miss: b.miss })
            .collect(),
        sk_recs: rec.into_iter().flat_map(|r| r.skills.iter()).map(|(&skill_id, &lv)| activity::MusicSkillRec { skill_id, lv }).collect(),
        star_flag: rec.map_or(0, |r| r.star),
    }
}

/// `EventSave.music_recs` of the login save (`GData.SetEventSubEvent` -> `SetMugEventData` each):
/// the running music events.
pub fn recs(p: &Player) -> Vec<activity::MusicEventRec> {
    let running = crate::event::running(crate::api::now());
    data().events.values().filter(|e| !e.sheets.is_empty() && running.contains(&e.id)).map(|e| rec_pb(p, e.id, e)).collect()
}

/// The items plays and skill level-ups of running music events take, for `shop::top_up`.
pub fn cost_items() -> Vec<u32> {
    let running = crate::event::running(crate::api::now());
    data()
        .events
        .values()
        .filter(|e| running.contains(&e.id))
        .flat_map(|e| e.sheets.values().map(|s| s.spend_item).chain(e.skills.values().map(|s| s.item)))
        .filter(|&i| i != 0)
        .collect()
}

/// For a rerun: forgets the event's music record. Returns 1 if there was one.
pub fn forget(p: &mut Player, event: u32) -> usize {
    if p.music_run.as_ref().is_some_and(|r| r.event == event) {
        p.music_run = None;
    }
    usize::from(p.music.remove(&event).is_some())
}

fn item(p: &Player, id: u32) -> model::Prize {
    model::Prize { kind: 4, rarity: 0, pra1: id, pra2: p.items.get(&id).copied().unwrap_or(0) }
}

fn take(p: &mut Player, id: u32, n: u32) {
    if id != 0 {
        let have = p.items.entry(id).or_default();
        *have = have.saturating_sub(n);
    }
}

fn refuse(call: &str, why: &str) -> axum::response::Response {
    println!("event/music/{call}: refused: {why}");
    fail(StatusCode::BAD_REQUEST, why)
}

/// `GET gs/event/music/save/{event}` -> `MusicEventRec` (`CustomProtocol.GetMugEventData`, sent by
/// `UI_SandSummer.OpenUI` with the music event 31, and after each play by `UI_MugResult`). The
/// reply handler stores the record only when `event_id` is the id asked for.
pub async fn save(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, UrlPath(event): UrlPath<u32>) -> Reply {
    let id = player_id(&acc, &headers)?;
    let rec = players.with(id, |p| match event_of(event) {
        Some(e) => rec_pb(p, event, e),
        None => activity::MusicEventRec { event_id: event, ..Default::default() },
    });
    println!("event/music/save/{event}: {} sheets, total {}, star {}", rec.music_recs.len(), rec.music_total_score, rec.star_flag);
    Ok(ok(&rec))
}

/// `POST gs/event/music/start`, `MusicStageStartRequest{event_id, music_stage_id}` ->
/// `MusicStageStartResponse{event_id, music_stage_id, sn}` (`CustomProtocol.MugStartPlay` from
/// `UI_MugStageInfo.ClickChallegeBtn`; `music_stage_id` is a MusicBattle_C sheet). The client keeps
/// `sn` only when both ids match its request, and sends it back with `end`.
pub async fn start(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::MusicStageStartRequest = decode(&headers, &body)?;
    match players.with(id, |p| start_in(p, &req)) {
        Ok(res) => {
            println!("event/music/start: event {} sheet {} -> sn {}", res.event_id, res.music_stage_id, res.sn);
            Ok(ok(&res))
        }
        Err(why) => Err(refuse("start", why)),
    }
}

fn start_in(p: &mut Player, req: &activity::MusicStageStartRequest) -> Result<activity::MusicStageStartResponse, &'static str> {
    let e = event_of(req.event_id).ok_or("no such music event")?;
    let sheet = e.sheets.get(&req.music_stage_id).ok_or("no such sheet")?;
    // the play's item is kept full while the event runs (shop::top_up); never refused
    take(p, sheet.spend_item, sheet.spend);
    let sn = u64::from_str_radix(&crate::api::random_hex(8), 16).unwrap_or(1) | 1;
    p.music_run = Some(Run { event: e.id, sheet: sheet.id, sn });
    Ok(activity::MusicStageStartResponse { event_id: req.event_id, music_stage_id: req.music_stage_id, sn })
}

/// `POST gs/event/music/end`, `MusicStageEndRequest{event_id, music_stage_id, sn, good, great,
/// bonus, miss}` -> `MusicStageEndResponse{event_id, music_stage_id, score, total_score, prizes,
/// item}` (sent by `UI_MugResult.OpenMugResult` and `UI_Mug2Battle.ClickEndGameBtn`). The reply
/// handler drops a reply whose ids differ from the request, adds each prize, then needs `item`
/// (it sets that item's bag count; a missing `item` throws). `UI_MugResult` shows `score` (new
/// best when above the stored best), `total_score` and the item prizes, then asks `save` again.
pub async fn end(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::MusicStageEndRequest = decode(&headers, &body)?;
    match players.with(id, |p| end_in(p, &req)) {
        Ok(res) => {
            println!(
                "event/music/end: event {} sheet {} ({} great, {} good, {} bonus, {} miss) -> score {}, total {}, {} prizes",
                res.event_id, res.music_stage_id, req.great, req.good, req.bonus, req.miss, res.score, res.total_score, res.prizes.len()
            );
            Ok(ok(&res))
        }
        Err(why) => Err(refuse("end", why)),
    }
}

fn end_in(p: &mut Player, req: &activity::MusicStageEndRequest) -> Result<activity::MusicStageEndResponse, &'static str> {
    let e = event_of(req.event_id).ok_or("no such music event")?;
    let sheet = e.sheets.get(&req.music_stage_id).ok_or("no such sheet")?;
    // the counts are trusted, as battle results are; a play without its start still counts
    if p.music_run.as_ref().is_some_and(|r| r.sn == req.sn && r.sheet == sheet.id) {
        p.music_run = None;
    }
    let percent = skill_value(e, p.music.get(&e.id), SCORE_SKILL);
    let score = score_of(sheet, percent, req.good, req.great, req.bonus);
    let rec = p.music.entry(e.id).or_default();
    let old = rec.best.get(&sheet.id).map_or(0, |b| b.score);
    if score > old || !rec.best.contains_key(&sheet.id) {
        rec.best.insert(sheet.id, Best { score, good: req.good, great: req.great, bonus: req.bonus, miss: req.miss });
    }
    rec.total = rec.total.saturating_add(u64::from(score));
    let total = rec.total;
    let mut prizes = vec![];
    // the score is the event's points (EventChange_C milestones and the common event's stories
    // count them as `kind 9, pra1 = event`)
    if score > 0 {
        prizes.push(model::Prize { kind: 9, rarity: 0, pra1: e.id, pra2: score });
    }
    // sheets with score ranks (event 92): each rank reached for the first time pays its first
    // reward, and the rank reached pays its reward
    if let Some(ranks) = data().ranks.get(&sheet.rank_group).filter(|_| sheet.rank_group != 0) {
        let (was, now) = (rank_index(old, sheet.rank_group), rank_index(score, sheet.rank_group));
        for k in (was.max(-1) + 1).max(0)..=now {
            let r = &ranks[k as usize];
            if r.first.kind != 0 {
                prizes.push(crate::shop::prize(&r.first, 1));
            }
        }
        if now >= 0 && ranks[now as usize].drop.kind != 0 {
            prizes.push(crate::shop::prize(&ranks[now as usize].drop, 1));
        }
    }
    for prize in &prizes {
        p.give(prize);
    }
    Ok(activity::MusicStageEndResponse {
        event_id: req.event_id,
        music_stage_id: req.music_stage_id,
        score,
        total_score: total,
        prizes,
        item: Some(item(p, sheet.spend_item)),
    })
}

/// `POST gs/event/music/getreward`, `MusicGetStarRewardRequest{event_id}` ->
/// `MusicGetStarRewardResponse{prizes, rewarded_score}` (`CustomProtocol.GetMugGiftData` from
/// `UI_MugMain.ClickGiftBtn`, only for a reward whose stars are reached and not yet taken). The
/// client adds the prizes, shows them and stores `rewarded_score` as the stars taken up to.
pub async fn get_reward(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::MusicGetStarRewardRequest = decode(&headers, &body)?;
    match players.with(id, |p| reward_in(p, req.event_id)) {
        Ok(res) => {
            println!("event/music/getreward: event {} -> {} prizes, stars taken up to {}", req.event_id, res.prizes.len(), res.rewarded_score);
            Ok(ok(&res))
        }
        Err(why) => Err(refuse("getreward", why)),
    }
}

fn reward_in(p: &mut Player, event: u32) -> Result<activity::MusicGetStarRewardResponse, &'static str> {
    let e = event_of(event).ok_or("no such music event")?;
    let count = stars(e, p.music.get(&e.id));
    let had = p.music.get(&e.id).map_or(0, |r| r.star);
    let prizes: Vec<model::Prize> = e.gifts.iter().filter(|g| had < g.num && g.num <= count).map(|g| crate::shop::prize(&g.reward, 1)).collect();
    for prize in &prizes {
        p.give(prize);
    }
    let rec = p.music.entry(e.id).or_default();
    rec.star = rec.star.max(count);
    Ok(activity::MusicGetStarRewardResponse { prizes, rewarded_score: rec.star })
}

/// `POST gs/event/music/skillup`, `MusicSkillUpRequest{event_id, skill_id}` ->
/// `MusicSkillUpResponse{skill_id, skill_lv, item}` (`CustomProtocol.SetMugSkillUp` from
/// `UI_MugMain.ClickBuySkillBtn`). The client sets the skill's level and the item's bag count
/// (`item` is needed: a missing one throws).
pub async fn skill_up(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::MusicSkillUpRequest = decode(&headers, &body)?;
    match players.with(id, |p| skill_in(p, req.event_id, req.skill_id)) {
        Ok(res) => {
            println!("event/music/skillup: event {} skill {} -> level {}", req.event_id, res.skill_id, res.skill_lv);
            Ok(ok(&res))
        }
        Err(why) => Err(refuse("skillup", why)),
    }
}

fn skill_in(p: &mut Player, event: u32, skill: u32) -> Result<activity::MusicSkillUpResponse, &'static str> {
    let e = event_of(event).ok_or("no such music event")?;
    let s = e.skills.get(&skill).ok_or("no such skill")?;
    let lv = p.music.get(&e.id).and_then(|r| r.skills.get(&skill)).copied().unwrap_or(0);
    // the top level is the last value (`GData.GetMugEventSkillCount` = values - 1)
    if lv as usize + 1 >= s.values.len() {
        return Err("skill at its top level");
    }
    // the skill item is kept full while the event runs (shop::top_up); never refused
    take(p, s.item, s.need);
    p.music.entry(e.id).or_default().skills.insert(skill, lv + 1);
    Ok(activity::MusicSkillUpResponse { skill_id: skill, skill_lv: lv + 1, item: Some(item(p, s.item)) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tables() -> bool {
        Path::new("../local/tables/MusicBattle_C.bytes").exists() && !data().events.is_empty()
    }

    #[test]
    fn music_tables() {
        if !tables() {
            return;
        }
        let d = data();
        let e = &d.events[&31];
        assert_eq!(e.songs.iter().map(|s| (s.id, s.boss, s.pre_stage)).collect::<Vec<_>>(), vec![(4001, 0, 0), (4002, 0, 0), (4003, 0, 0), (4004, 1, 49111)]);
        assert_eq!(e.songs[0].start, crate::tables::local_to_unix(2023, 7, 6, 14, 0));
        assert_eq!(e.songs[3].start, crate::tables::local_to_unix(2023, 7, 20, 14, 0));
        assert_eq!(e.songs[3].end, crate::tables::local_to_unix(2023, 8, 3, 12, 0));
        assert_eq!(e.gifts.iter().map(|g| (g.num, g.reward.pra1, g.reward.pra2)).collect::<Vec<_>>(), vec![(1, 40021, 100), (3, 40022, 50), (6, 20001, 1), (9, 20001, 2), (12, 20001, 3)]);
        assert_eq!(e.get_gift, 3);
        assert_eq!(e.sheets.len(), 12);
        let s = &e.sheets[&40012];
        assert_eq!((s.song, s.diff, s.pass_sheet, s.good, s.great, s.bonus, s.spend_item, s.spend, s.rank_group), (4001, 2, 40011, 11, 16, 33, 40021, 60, 0));
        assert_eq!((e.sheets[&40043].spend, e.sheets[&40031].good), (100, 10));
        assert_eq!(e.skills.keys().copied().collect::<Vec<_>>(), vec![1, 2, 3, 4]);
        assert_eq!(e.skills[&2].values, vec![0, 10, 20, 40, 60]);
        assert_eq!((e.skills[&1].item, e.skills[&1].need), (40022, 50));
        let t = &d.events[&92];
        assert_eq!((t.sheets.len(), t.skills.len(), t.gifts.len(), t.sheets[&50012].rank_group), (6, 0, 0, 2));
        assert_eq!(d.ranks.keys().copied().collect::<Vec<_>>(), vec![0, 1, 2, 3, 4, 5, 6], "group 0 added for 5.6.0");
        assert_eq!(d.ranks[&1].iter().map(|r| r.score).collect::<Vec<_>>(), vec![1, 8, 550, 870, 1750]);
        assert_eq!((rank_index(0, 1), rank_index(7, 1), rank_index(550, 1), rank_index(5000, 1), rank_index(900, 0)), (-2, 0, 2, 4, 3));
    }

    #[test]
    fn music_play_skill_and_stars() {
        if !tables() {
            return;
        }
        let mut p = Player::default();
        p.items.insert(40021, 1000);
        p.items.insert(40022, 120);
        let start = |p: &mut Player, sheet| start_in(p, &activity::MusicStageStartRequest { event_id: 31, music_stage_id: sheet });
        let end = |p: &mut Player, sheet, sn, good, great, bonus, miss| {
            end_in(p, &activity::MusicStageEndRequest { event_id: 31, music_stage_id: sheet, sn, good, great, bonus, miss }).unwrap()
        };
        assert!(start(&mut p, 99999).is_err());
        let s = start(&mut p, 40011).unwrap();
        assert_eq!((s.event_id, s.music_stage_id), (31, 40011));
        assert!(s.sn != 0);
        assert_eq!(p.items[&40021], 960);
        // 100 great x 16 + 50 good x 11 + 2 bonus x 33 = 2216, no skill
        let r = end(&mut p, 40011, s.sn, 50, 100, 2, 3);
        assert_eq!((r.event_id, r.music_stage_id, r.score, r.total_score), (31, 40011, 2216, 2216));
        assert_eq!(r.prizes, vec![model::Prize { kind: 9, rarity: 0, pra1: 31, pra2: 2216 }]);
        assert_eq!(r.item, Some(model::Prize { kind: 4, rarity: 0, pra1: 40021, pra2: 960 }));
        assert_eq!(p.event_points[&31], 2216);
        assert!(p.music_run.is_none());

        // score skill to level 2 (20%): 50 of 40022 each; great 16 -> 19, good 11 -> 13
        let k = skill_in(&mut p, 31, SCORE_SKILL).unwrap();
        assert_eq!((k.skill_id, k.skill_lv, k.item), (2, 1, Some(model::Prize { kind: 4, rarity: 0, pra1: 40022, pra2: 70 })));
        assert_eq!(skill_in(&mut p, 31, SCORE_SKILL).unwrap().skill_lv, 2);
        assert!(skill_in(&mut p, 31, 9).is_err());
        // a lower play: total grows, the best stays
        let r = end(&mut p, 40011, 0, 10, 10, 0, 0);
        assert_eq!((r.score, r.total_score), (10 * 19 + 10 * 13, 2216 + 320));
        assert_eq!(p.music[&31].best[&40011], Best { score: 2216, good: 50, great: 100, bonus: 2, miss: 3 });
        // a higher play replaces the best with its counts
        let r = end(&mut p, 40011, 0, 0, 200, 0, 0);
        assert_eq!(r.score, 3800);
        assert_eq!(p.music[&31].best[&40011], Best { score: 3800, good: 0, great: 200, bonus: 0, miss: 0 });

        let rec = rec_pb(&p, 31, event_of(31).unwrap());
        assert_eq!((rec.event_id, rec.music_total_score, rec.star_flag), (31, 2216 + 320 + 3800, 0));
        assert_eq!(rec.music_recs, vec![activity::MusicStageRec { music_id: 40011, best_score: 3800, good: 0, great: 200, bonus: 0, miss: 0 }]);
        assert_eq!(rec.sk_recs, vec![activity::MusicSkillRec { skill_id: 2, lv: 2 }]);

        // event 31's sheets use the added group 0 rows: 3800 is row 4, so the sheet counts stars
        let st = stars(event_of(31).unwrap(), p.music.get(&31));
        assert!(st > 0, "stars {st}");
        let g = reward_in(&mut p, 31).unwrap();
        assert!(!g.prizes.is_empty());

        // skill top level is 4
        for _ in 0..2 {
            skill_in(&mut p, 31, SCORE_SKILL).unwrap();
        }
        assert!(skill_in(&mut p, 31, SCORE_SKILL).is_err());

        assert_eq!(forget(&mut p, 31), 1);
        assert!(p.music.is_empty());
    }

    #[test]
    fn music_ranked_sheets() {
        if !tables() {
            return;
        }
        // event 92's sheets have ranks: group 1 for 50011 (1, 8, 550, 870, 1750)
        let mut p = Player::default();
        let end = |p: &mut Player, great| {
            end_in(p, &activity::MusicStageEndRequest { event_id: 92, music_stage_id: 50011, sn: 0, good: 0, great, bonus: 0, miss: 0 }).unwrap()
        };
        // 40 great x 13 = 520: rank 1, first rewards of ranks 0 and 1 (rank 0 has none) and rank 1's drop
        let r = end(&mut p, 40);
        assert_eq!(r.score, 520);
        assert_eq!(r.prizes.iter().map(|x| (x.kind, x.pra1, x.pra2)).collect::<Vec<_>>(), vec![(9, 92, 520), (2, 1, 50), (4, 40083, 22)]);
        assert_eq!(stars(event_of(92).unwrap(), p.music.get(&92)), 0);
        // 70 great = 910: rank 3, first rewards of ranks 2 and 3, rank 3's drop; a star (rank index 3 + 1 >= 3)
        let r = end(&mut p, 70);
        assert_eq!(r.prizes.iter().map(|x| (x.kind, x.pra1, x.pra2)).collect::<Vec<_>>(), vec![(9, 92, 910), (2, 1, 100), (2, 1, 150), (4, 40083, 28)]);
        assert_eq!(stars(event_of(92).unwrap(), p.music.get(&92)), 1);
        // the same rank again: only the drop
        let r = end(&mut p, 70);
        assert_eq!(r.prizes.iter().map(|x| (x.kind, x.pra1, x.pra2)).collect::<Vec<_>>(), vec![(9, 92, 910), (4, 40083, 28)]);
    }
}
