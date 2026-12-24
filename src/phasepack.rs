//! Step-up packs (specs/shop.md section 10): `moneyflow/phasepack/{info, claim, claim_all, seen}`.
//! Client: `UI_PayBag` pre-order tab, `PhasePackBootstrap`, `ServerPhasePackPlayerStateAdapter`
//! (info), `ServerClaimPhasePackRepository` (claim, claim_all) and `ServerPhasePackSeenAdapter`
//! (seen). Tables: PhasePackGroup_C and PhasePackSetting_C, moved by `phase_packs` in
//! `local/reruns.json` the same way `tools/patch_tables.py` moves the client's copy.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};

use crate::accounts::Accounts;
use crate::api::{self, decode, fail, ok};
use crate::pb::{model, moneyflow};
use crate::player::{Player, Players, Reply, player_id};
use crate::tables::Rd;

/// Stage condition 1: the stage unlocks at a date (its five params, y m d h mi, game-local).
const COND_DATE: u32 = 1;

#[derive(Clone, Debug, Default)]
pub struct Stage {
    pub stage: u32,
    pub cond: u32,
    /// condition 1: unix time the stage unlocks; 0 for a condition this server does not know
    pub unlock: i64,
    pub prizes: Vec<model::Prize>,
}

#[derive(Clone, Debug, Default)]
pub struct Group {
    pub id: u32,
    /// the pack (Paybag_C id, the cash product's point id) whose purchase opens the stages
    pub pack: u32,
    pub claim_mail: u32,
    /// unix times; 0 = none
    pub listing: i64,
    pub buy_off: i64,
    pub claim_off: i64,
    pub stages: Vec<Stage>,
}

impl Group {
    fn listed(&self, now: i64) -> bool {
        self.listing == 0 || now >= self.listing
    }
    fn buy_open(&self, now: i64) -> bool {
        self.listed(now) && (self.buy_off == 0 || now < self.buy_off)
    }
    fn claim_open(&self, now: i64) -> bool {
        self.claim_off == 0 || now < self.claim_off
    }
}

#[derive(Default)]
pub struct Table {
    pub groups: BTreeMap<u32, Group>,
}

static TABLE: OnceLock<Table> = OnceLock::new();

/// One group's state in the save. It belongs to the listing it was made in: a rerun with a new
/// listing date starts the group afresh.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GroupState {
    pub listing: i64,
    /// unix time the pack was bought, 0 = not bought
    pub bought: i64,
    pub claimed: BTreeSet<u32>,
    pub seen: bool,
    /// leftover stage prizes were mailed after the claim deadline
    pub mailed: bool,
}

/// The save's part: group id -> state.
pub type Saved = BTreeMap<u32, GroupState>;

pub fn read(dir: &Path) -> Result<Table, String> {
    let file = |n: &str| std::fs::read(dir.join(format!("{n}.bytes"))).map_err(|e| format!("{n}: {e}"));
    let b = file("PhasePackGroup_C")?;
    let mut r = Rd { b: &b, p: 0 };
    let mut groups = BTreeMap::new();
    for _ in 0..r.i32()? {
        let (id, _sort, pack, claim_mail) = (r.u16()? as u32, r.u16()?, r.u16()? as u32, r.u16()? as u32);
        let (listing, buy_off, claim_off) = (r.date()?, r.date()?, r.date()?);
        groups.insert(id, Group { id, pack, claim_mail, listing, buy_off, claim_off, stages: vec![] });
    }
    let b = file("PhasePackSetting_C")?;
    let mut r = Rd { b: &b, p: 0 };
    for _ in 0..r.i32()? {
        let (gid, stage, cond) = (r.u16()? as u32, r.u16()? as u32, r.u16()? as u32);
        let mut params = [0i64; 5];
        for v in &mut params {
            *v = r.i32()? as i64;
        }
        let mut prizes = vec![];
        for _ in 0..5 {
            let (kind, rarity) = (r.u8()? as u32, r.u8()? as u32);
            let (pra1, pra2) = (r.i32()? as u32, r.i32()? as u32);
            if kind != 0 {
                prizes.push(model::Prize { kind, rarity, pra1, pra2 });
            }
        }
        let unlock = if cond == COND_DATE && params[0] != 0 {
            crate::tables::local_to_unix(params[0], params[1], params[2], params[3], params[4])
        } else {
            0
        };
        if let Some(g) = groups.get_mut(&gid) {
            g.stages.push(Stage { stage, cond, unlock, prizes });
        }
    }
    for g in groups.values_mut() {
        g.stages.sort_by_key(|s| s.stage);
    }
    Ok(Table { groups })
}

pub fn load(dir: &Path, reruns: &Path) {
    match read(dir) {
        Ok(mut t) => {
            if let Ok(text) = std::fs::read_to_string(reruns) {
                for line in apply_reruns(&mut t, &text) {
                    crate::detail!("step-up pack reruns: {line}");
                }
            }
            for g in t.groups.values() {
                crate::detail!(
                    "step-up packs: group {} (pack {}, claim mail {}), {} stages, listed {} .. claims until {}",
                    g.id,
                    g.pack,
                    g.claim_mail,
                    g.stages.len(),
                    crate::event::fmt_local(g.listing),
                    crate::event::fmt_local(g.claim_off)
                );
            }
            let _ = TABLE.set(t);
        }
        Err(e) => crate::detail!("step-up packs: not loaded ({e})"),
    }
}

/// `phase_packs` in `local/reruns.json`: `[{"id": group, "start": "YYYY-MM-DD HH:MM"}]`. The
/// listing moves to `start`; both deadlines and the stage unlock dates move by the same amount.
fn apply_reruns(t: &mut Table, text: &str) -> Vec<String> {
    #[derive(Deserialize)]
    struct Move {
        id: u32,
        start: String,
    }
    #[derive(Deserialize)]
    struct File {
        #[serde(default)]
        phase_packs: Vec<Move>,
    }
    let file: File = match serde_json::from_str(text) {
        Ok(f) => f,
        Err(e) => return vec![format!("not read ({e})")],
    };
    let mut out = vec![];
    let mut seen = BTreeSet::new();
    for m in file.phase_packs {
        let Some(g) = t.groups.get_mut(&m.id) else {
            out.push(format!("{}: no such group, skipped", m.id));
            continue;
        };
        if !seen.insert(m.id) {
            out.push(format!("{}: listed twice, skipped", m.id));
            continue;
        }
        if g.listing == 0 {
            out.push(format!("{}: no listing date, skipped", m.id));
            continue;
        }
        let Some(start) = crate::event::parse_local(&m.start) else {
            out.push(format!("{}: start {:?} is not YYYY-MM-DD HH:MM, skipped", m.id, m.start));
            continue;
        };
        let d = start - g.listing;
        let mv = |t: &mut i64| {
            if *t != 0 {
                *t += d
            }
        };
        mv(&mut g.listing);
        mv(&mut g.buy_off);
        mv(&mut g.claim_off);
        for s in &mut g.stages {
            mv(&mut s.unlock);
        }
        out.push(format!(
            "{} moved to listing {}, buy until {}, claim until {}",
            m.id,
            m.start,
            crate::event::fmt_local(g.buy_off),
            crate::event::fmt_local(g.claim_off)
        ));
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Rules

fn unlocked(s: &Stage, now: i64) -> bool {
    s.cond == COND_DATE && s.unlock != 0 && now >= s.unlock
}

/// The group's state in the save, started afresh when the group was relisted since.
fn state<'a>(p: &'a mut Player, g: &Group) -> &'a mut GroupState {
    let st = p.phase_packs.entry(g.id).or_default();
    if st.listing != g.listing {
        *st = GroupState { listing: g.listing, ..Default::default() };
    }
    st
}

fn group_info(p: &mut Player, g: &Group, now: i64) -> moneyflow::PhasePackGroupInfo {
    let st = state(p, g).clone();
    moneyflow::PhasePackGroupInfo {
        group_id: g.id,
        bought: st.bought != 0,
        buy_off_unix: g.buy_off,
        reward_off_unix: g.claim_off,
        stages: g
            .stages
            .iter()
            .map(|s| {
                let open = unlocked(s, now);
                moneyflow::PhasePackStageInfo {
                    stage: s.stage,
                    cond: s.cond,
                    unlocked: open,
                    claimed: st.claimed.contains(&s.stage),
                    progress: open as u32,
                    target: 1,
                }
            })
            .collect(),
        is_new: !st.seen,
    }
}

/// The groups `phasepack/info` lists: listed, and either still in the claim window or bought.
/// The client works out what to show from its own copy of the table (specs/shop.md section 10).
fn listed_groups(p: &mut Player, t: &Table, now: i64) -> Vec<moneyflow::PhasePackGroupInfo> {
    let mut out = vec![];
    for g in t.groups.values() {
        if !g.listed(now) {
            continue;
        }
        let bought = state(p, g).bought != 0;
        if g.claim_open(now) || bought {
            out.push(group_info(p, g, now));
        }
    }
    out
}

/// After the claim deadline a buyer's unclaimed stages that had unlocked by then come by mail,
/// once (the client says so with common string 0x3094 when a late claim is tapped).
fn settle(p: &mut Player, t: &Table, now: i64) {
    for g in t.groups.values() {
        if g.claim_open(now) {
            continue;
        }
        let st = state(p, g);
        if st.bought == 0 || st.mailed {
            continue;
        }
        st.mailed = true;
        let mut prizes = vec![];
        for s in &g.stages {
            if unlocked(s, g.claim_off) && st.claimed.insert(s.stage) {
                prizes.extend(s.prizes.iter().cloned());
            }
        }
        if !prizes.is_empty() {
            crate::mail::send(
                p,
                "Step-up pack rewards",
                "The claim period of your step-up pack has ended. Here are the rewards you had not collected yet.",
                prizes,
            );
        }
    }
}

/// Records a pack purchase (`moneyflow/exchange`, called with the cash product's point id). Opens
/// the stages of every group sold by that pack whose purchase window is open. True if any.
pub fn bought(p: &mut Player, pack: u32, now: i64) -> bool {
    let Some(t) = TABLE.get() else { return false };
    bought_in(p, t, pack, now)
}

fn bought_in(p: &mut Player, t: &Table, pack: u32, now: i64) -> bool {
    let mut any = false;
    for g in t.groups.values().filter(|g| g.pack == pack && g.buy_open(now)) {
        let st = state(p, g);
        if st.bought == 0 {
            st.bought = now;
        }
        any = true;
    }
    any
}

#[derive(Debug, PartialEq)]
enum ClaimError {
    NoGroup,
    NotBought,
    NoStage,
    Locked,
    Expired,
}

/// Claims `stages` of group `gid` (all claimable ones when `stages` is None). A stage already
/// claimed gives nothing again. Returns the prizes given and the group as it is now.
fn claim(
    p: &mut Player,
    t: &Table,
    gid: u32,
    stages: Option<&[u32]>,
    now: i64,
) -> Result<(Vec<model::Prize>, moneyflow::PhasePackGroupInfo), ClaimError> {
    let g = t.groups.get(&gid).filter(|g| g.listed(now)).ok_or(ClaimError::NoGroup)?;
    if state(p, g).bought == 0 {
        return Err(ClaimError::NotBought);
    }
    if !g.claim_open(now) {
        return Err(ClaimError::Expired);
    }
    let picked: Vec<&Stage> = match stages {
        Some(list) => {
            let mut v = vec![];
            for n in list {
                let s = g.stages.iter().find(|s| s.stage == *n).ok_or(ClaimError::NoStage)?;
                if !unlocked(s, now) {
                    return Err(ClaimError::Locked);
                }
                v.push(s);
            }
            v
        }
        None => g.stages.iter().filter(|s| unlocked(s, now)).collect(),
    };
    let mut prizes = vec![];
    for s in picked {
        if state(p, g).claimed.insert(s.stage) {
            for z in &s.prizes {
                p.give(z);
                prizes.push(z.clone());
            }
        }
    }
    Ok((prizes, group_info(p, g, now)))
}

fn claim_fail(e: ClaimError) -> axum::response::Response {
    fail(StatusCode::BAD_REQUEST, &format!("step-up pack claim refused: {e:?}"))
}

// ---------------------------------------------------------------------------------------------
// Calls

/// `POST gs/moneyflow/phasepack/info`, empty request -> `PhasePackInfoResponse{groups}`.
pub async fn info(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    let now = api::now();
    let res = players.with(id, |p| match TABLE.get() {
        Some(t) => {
            settle(p, t, now);
            moneyflow::PhasePackInfoResponse { groups: listed_groups(p, t, now) }
        }
        None => moneyflow::PhasePackInfoResponse::default(),
    });
    Ok(ok(&res))
}

/// `POST gs/moneyflow/phasepack/claim`, `ClaimPhaseStageRequest{group_id, stage}` ->
/// `ClaimPhaseStageResponse{prizes, group}`. Sent when one stage is claimed.
pub async fn claim_one(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: moneyflow::ClaimPhaseStageRequest = decode(&headers, &body)?;
    let t = TABLE.get().ok_or_else(|| claim_fail(ClaimError::NoGroup))?;
    let now = api::now();
    let (prizes, group) = players.with(id, |p| claim(p, t, req.group_id, Some(&[req.stage]), now)).map_err(claim_fail)?;
    Ok(ok(&moneyflow::ClaimPhaseStageResponse { prizes, group: Some(group) }))
}

/// `POST gs/moneyflow/phasepack/claim_all`, `ClaimAllPhaseStageRequest{group_id}` ->
/// `ClaimAllPhaseStageResponse{prizes, group}`. Sent by Get All when two or more stages are
/// claimable (one alone goes through `claim`).
pub async fn claim_all(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: moneyflow::ClaimAllPhaseStageRequest = decode(&headers, &body)?;
    let t = TABLE.get().ok_or_else(|| claim_fail(ClaimError::NoGroup))?;
    let now = api::now();
    let (prizes, group) = players.with(id, |p| claim(p, t, req.group_id, None, now)).map_err(claim_fail)?;
    Ok(ok(&moneyflow::ClaimAllPhaseStageResponse { prizes, group: Some(group) }))
}

/// `POST gs/moneyflow/phasepack/seen`, `MarkPhasePackSeenRequest{group_ids}` -> empty
/// `MarkPhasePackSeenResponse`. Sent after the pre-order tab shows a new group; `is_new` stays
/// false from then on.
pub async fn seen(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: moneyflow::MarkPhasePackSeenRequest = decode(&headers, &body)?;
    if let Some(t) = TABLE.get() {
        players.with(id, |p| mark_seen(p, t, &req.group_ids));
    }
    Ok(ok(&moneyflow::MarkPhasePackSeenResponse::default()))
}

fn mark_seen(p: &mut Player, t: &Table, ids: &[u32]) {
    for gid in ids {
        if let Some(g) = t.groups.get(gid) {
            state(p, g).seen = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> std::path::PathBuf {
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../local/tables")
    }

    fn at(y: i64, mo: i64, d: i64, h: i64) -> i64 {
        crate::tables::local_to_unix(y, mo, d, h, 0)
    }

    fn prize(pra1: u32) -> model::Prize {
        model::Prize { kind: 4, rarity: 3, pra1, pra2: 10 }
    }

    /// A group like the table's: listed 12-01, buy until 12-27, claims until 2027-02-02; stages
    /// unlocking 12-15, 12-22 and 12-29.
    fn table() -> Table {
        let stage = |n: u32, unlock: i64| Stage { stage: n, cond: COND_DATE, unlock, prizes: vec![prize(20029), prize(25000 + n)] };
        let g = Group {
            id: 1,
            pack: 10121,
            listing: at(2026, 12, 1, 15),
            buy_off: at(2026, 12, 27, 0),
            claim_off: at(2027, 2, 2, 12),
            stages: vec![stage(1, at(2026, 12, 15, 5)), stage(2, at(2026, 12, 22, 5)), stage(3, at(2026, 12, 29, 5))],
            ..Default::default()
        };
        Table { groups: BTreeMap::from([(1, g)]) }
    }

    #[test]
    fn tables_read_and_reruns_move_every_date() {
        let Ok(mut t) = read(&dir()) else { return };
        let g = &t.groups[&1];
        assert_eq!((g.pack, g.claim_mail), (10121, 11));
        assert_eq!((g.listing, g.buy_off, g.claim_off), (at(2026, 9, 3, 15), at(2026, 9, 29, 0), at(2026, 11, 5, 12)));
        assert_eq!(g.stages.iter().map(|s| (s.stage, s.cond, s.unlock)).collect::<Vec<_>>(), vec![
            (1, 1, at(2026, 9, 17, 5)),
            (2, 1, at(2026, 9, 24, 5)),
            (3, 1, at(2026, 10, 1, 5)),
        ]);
        assert_eq!(g.stages[0].prizes[0], model::Prize { kind: 2, rarity: 0, pra1: 1, pra2: 500 });
        let lines = apply_reruns(&mut t, r#"{"reruns": [], "phase_packs": [{"id": 1, "start": "2026-11-25 15:00"}, {"id": 7, "start": "2026-11-25 15:00"}]}"#);
        assert!(lines[1].contains("no such"), "{lines:?}");
        let g = &t.groups[&1];
        assert_eq!((g.listing, g.buy_off, g.claim_off), (at(2026, 11, 25, 15), at(2026, 12, 21, 0), at(2027, 1, 27, 12)));
        assert_eq!(g.stages.iter().map(|s| s.unlock).collect::<Vec<_>>(), vec![at(2026, 12, 9, 5), at(2026, 12, 16, 5), at(2026, 12, 23, 5)]);
    }

    #[test]
    fn info_lists_the_group_and_follows_the_save() {
        let t = table();
        let mut p = Player::default();
        assert!(listed_groups(&mut p, &t, at(2026, 11, 30, 0)).is_empty(), "not listed yet");
        let now = at(2026, 12, 18, 0);
        let g = &listed_groups(&mut p, &t, now)[0];
        assert!(!g.bought && g.is_new);
        assert_eq!(g.stages.iter().map(|s| s.unlocked).collect::<Vec<_>>(), vec![true, false, false]);
        assert_eq!((g.buy_off_unix, g.reward_off_unix), (at(2026, 12, 27, 0), at(2027, 2, 2, 12)));
        mark_seen(&mut p, &t, &[1, 9]);
        assert!(bought_in(&mut p, &t, 10121, now));
        let g = &listed_groups(&mut p, &t, now)[0];
        assert!(g.bought && !g.is_new);
        assert_eq!(p.phase_packs[&1].listing, at(2026, 12, 1, 15));
        // after the claim deadline only a buyer still sees it
        let late = at(2027, 3, 1, 0);
        assert_eq!(listed_groups(&mut p, &t, late).len(), 1);
        assert!(listed_groups(&mut Player::default(), &t, late).is_empty());
    }

    #[test]
    fn buying_needs_the_pack_and_an_open_window() {
        let t = table();
        let mut p = Player::default();
        assert!(!bought_in(&mut p, &t, 10187, at(2026, 12, 18, 0)), "another pack");
        assert!(!bought_in(&mut p, &t, 10121, at(2026, 12, 28, 0)), "purchase window closed");
        assert!(p.phase_packs.values().all(|s| s.bought == 0));
    }

    #[test]
    fn stages_give_their_prizes_once() {
        let t = table();
        let mut p = Player::default();
        let now = at(2026, 12, 23, 0);
        assert_eq!(claim(&mut p, &t, 1, Some(&[1]), now).unwrap_err(), ClaimError::NotBought);
        bought_in(&mut p, &t, 10121, at(2026, 12, 18, 0));
        assert_eq!(claim(&mut p, &t, 1, Some(&[3]), now).unwrap_err(), ClaimError::Locked);
        assert_eq!(claim(&mut p, &t, 1, Some(&[9]), now).unwrap_err(), ClaimError::NoStage);
        assert_eq!(claim(&mut p, &t, 2, Some(&[1]), now).unwrap_err(), ClaimError::NoGroup);
        let (prizes, g) = claim(&mut p, &t, 1, Some(&[1]), now).unwrap();
        assert_eq!(prizes, vec![prize(20029), prize(25001)]);
        assert_eq!(p.items.get(&20029), Some(&10));
        assert_eq!(g.stages.iter().map(|s| s.claimed).collect::<Vec<_>>(), vec![true, false, false]);
        // again: nothing more, still shown claimed
        let (prizes, _) = claim(&mut p, &t, 1, Some(&[1]), now).unwrap();
        assert!(prizes.is_empty());
        assert_eq!(p.items.get(&20029), Some(&10));
        // claim_all takes what is unlocked and unclaimed: stage 2 only
        let (prizes, g) = claim(&mut p, &t, 1, None, now).unwrap();
        assert_eq!(prizes, vec![prize(20029), prize(25002)]);
        assert_eq!(g.stages.iter().map(|s| s.claimed).collect::<Vec<_>>(), vec![true, true, false]);
        assert_eq!(p.items.get(&20029), Some(&20));
        assert_eq!(p.phase_packs[&1].claimed, BTreeSet::from([1, 2]));
        assert_eq!(claim(&mut p, &t, 1, None, at(2027, 2, 3, 0)).unwrap_err(), ClaimError::Expired);
    }

    #[test]
    fn claim_all_takes_every_unlocked_stage() {
        let t = table();
        let mut p = Player::default();
        bought_in(&mut p, &t, 10121, at(2026, 12, 18, 0));
        let (prizes, _) = claim(&mut p, &t, 1, None, at(2026, 12, 30, 0)).unwrap();
        assert_eq!(prizes.len(), 6);
        let (prizes, _) = claim(&mut p, &t, 1, None, at(2026, 12, 30, 0)).unwrap();
        assert!(prizes.is_empty());
    }

    #[test]
    fn leftovers_come_by_mail_once_after_the_deadline() {
        let t = table();
        let mut p = Player::default();
        bought_in(&mut p, &t, 10121, at(2026, 12, 18, 0));
        claim(&mut p, &t, 1, Some(&[1]), at(2026, 12, 18, 0)).unwrap();
        settle(&mut p, &t, at(2027, 1, 1, 0));
        assert!(p.mails.is_empty(), "claims still open");
        settle(&mut p, &t, at(2027, 2, 3, 0));
        assert_eq!(p.mails.len(), 1);
        assert_eq!(p.mails[0].prizes.len(), 4, "stages 2 and 3");
        assert!(p.phase_packs[&1].mailed);
        settle(&mut p, &t, at(2027, 2, 4, 0));
        assert_eq!(p.mails.len(), 1);
        // a player who never bought gets nothing
        let mut q = Player::default();
        settle(&mut q, &t, at(2027, 2, 3, 0));
        assert!(q.mails.is_empty());
    }

    #[test]
    fn a_new_listing_starts_the_group_afresh() {
        let mut t = table();
        let mut p = Player::default();
        bought_in(&mut p, &t, 10121, at(2026, 12, 18, 0));
        mark_seen(&mut p, &t, &[1]);
        apply_reruns(&mut t, r#"{"phase_packs": [{"id": 1, "start": "2027-03-01 15:00"}]}"#);
        let g = &listed_groups(&mut p, &t, at(2027, 3, 2, 0))[0];
        assert!(!g.bought && g.is_new);
    }
}
