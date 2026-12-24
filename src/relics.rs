//! Lost Relics, the multi-team stages (specs/events.md section 5): each relic is a run of two to
//! four battles, each fought by its own team, with a chest for clearing them all.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};

use crate::accounts::Accounts;
use crate::api::{decode, fail, ok};
use crate::pb::{model, save, stage};
use crate::player::{Player, Players, Reply, empty, player_id};
use crate::tables::{Rd, Reward};

/// One relic (MultiteamStage_C row).
pub struct Relic {
    pub event: u32,
    /// its battles, in order
    pub stages: Vec<u32>,
    /// the chest
    pub reward: Reward,
}

static RELICS: OnceLock<BTreeMap<u32, Relic>> = OnceLock::new();

pub fn relics() -> &'static BTreeMap<u32, Relic> {
    RELICS.get_or_init(BTreeMap::new)
}

/// MultiteamStage_C (`TMultiStageData`): i32 count, then 24-byte rows: u16 event, u16 relic id,
/// 5 x u16 battle stage ids (0 = none), the chest reward (10 bytes).
fn read(b: &[u8]) -> Result<BTreeMap<u32, Relic>, String> {
    let mut r = Rd { b, p: 0 };
    let mut out = BTreeMap::new();
    for _ in 0..r.i32()? {
        let event = r.u16()?;
        let id = r.u16()?;
        let mut stages = Vec::new();
        for _ in 0..5 {
            let s = r.u16()?;
            if s != 0 {
                stages.push(s);
            }
        }
        let reward = Reward { kind: r.u8()?, rarity: r.u8()?, pra1: r.u32()?, pra2: r.u32()? };
        out.insert(id, Relic { event, stages, reward });
    }
    Ok(out)
}

pub fn load(dir: &Path) {
    let rel = std::fs::read(dir.join("MultiteamStage_C.bytes"))
        .map_err(|e| e.to_string())
        .and_then(|b| read(&b))
        .unwrap_or_else(|e| {
            crate::detail!("lost relics: not loaded ({e})");
            BTreeMap::new()
        });
    crate::detail!("lost relics: {} relics", rel.len());
    let _ = RELICS.set(rel);
}

/// A relic's run in the save (`MultiTeamRec`).
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Run {
    /// bit per battle cleared, in the relic's order
    pub progress: u32,
    pub prize: bool,
    /// turns each battle took (0 = not cleared)
    pub turns: Vec<u32>,
    /// fewest turns for the whole relic, 0 = never cleared
    pub best: u32,
}

impl Run {
    /// Clears battle `from` and the ones after it.
    fn reset_from(&mut self, from: usize) {
        self.progress &= (1 << from) - 1;
        self.turns.iter_mut().skip(from).for_each(|t| *t = 0);
    }
}

/// The relic a battle stage belongs to, and its place in it.
fn battle(stage_id: u32) -> Option<(u32, usize)> {
    relics().iter().find_map(|(&id, r)| r.stages.iter().position(|&s| s == stage_id).map(|i| (id, i)))
}

pub fn is_battle(stage_id: u32) -> bool {
    battle(stage_id).is_some()
}

/// Every battle of the relic won.
fn all_won(id: u32, run: &Run) -> bool {
    relics().get(&id).is_some_and(|r| run.progress.count_ones() as usize == r.stages.len())
}

/// `prize_flag` (`TPlayerMultiTeamRec.boxReward`): 0 chest not earned, 1 ready to open, 2 taken.
/// The client opens a chest (`multi_team_prize`) only at 1.
fn rec(id: u32, run: &Run) -> save::MultiTeamRec {
    let prize_flag = if run.prize { 2 } else { u32::from(all_won(id, run)) };
    save::MultiTeamRec {
        multiteam_id: id,
        progress_flag: run.progress,
        prize_flag,
        cost_turn: run.turns.clone(),
        best_turn: run.best,
    }
}

/// The runs of one event's relics, or of every relic played.
pub fn recs(p: &Player, event: Option<u32>) -> Vec<save::MultiTeamRec> {
    p.relics
        .iter()
        .filter(|(id, _)| event.is_none_or(|e| relics().get(id).is_some_and(|r| r.event == e)))
        .map(|(&id, run)| rec(id, run))
        .collect()
}

/// How many of an event's relics are cleared (`TPlayerMultiTeamRec.Cleared`: chest taken or every
/// battle won).
pub fn cleared(p: &Player, event: u32) -> u32 {
    p.relics
        .iter()
        .filter(|(id, run)| relics().get(id).is_some_and(|r| r.event == event) && (run.prize || all_won(**id, run)))
        .count() as u32
}

/// The teams saved for each battle, for login.
pub fn teams(p: &Player) -> Vec<save::MultiTeamInfo> {
    p.multi_teams.iter().map(|(&stage_id, chars)| save::MultiTeamInfo { stage_id, chars: chars.clone() }).collect()
}

/// A won battle: marks it cleared with its turns, and when the relic's battles are all cleared
/// keeps the fewest total turns.
pub fn won(p: &mut Player, stage_id: u32, turns: u32) {
    let Some((id, i)) = battle(stage_id) else { return };
    let n = relics()[&id].stages.len();
    let run = p.relics.entry(id).or_default();
    run.turns.resize(n, 0);
    run.progress |= 1 << i;
    run.turns[i] = turns.max(1);
    if run.progress.count_ones() as usize == n {
        let total = run.turns.iter().sum();
        if run.best == 0 || total < run.best {
            run.best = total;
        }
    }
}

/// `POST gs/game/multi_team_info`, `MultiTeamInfo{stage_id, chars}`: the team for one battle.
pub async fn set_team(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: save::MultiTeamInfo = decode(&headers, &body)?;
    players.with(id, |p| p.multi_teams.insert(req.stage_id, req.chars));
    Ok(empty())
}

/// `POST gs/stage/multi_team_prize`, `MultiTeamPrizeRequest{multiteam_id}` ->
/// `MultiTeamPrizeResponse{prize}`: the chest, once every battle is cleared, once.
pub async fn prize(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: stage::MultiTeamPrizeRequest = decode(&headers, &body)?;
    let relic = relics().get(&req.multiteam_id).ok_or_else(|| fail(StatusCode::BAD_REQUEST, "no such relic"))?;
    players.with(id, |p| {
        let run = p.relics.entry(req.multiteam_id).or_default();
        if run.prize || run.progress.count_ones() as usize != relic.stages.len() {
            return Err(fail(StatusCode::BAD_REQUEST, "chest not ready"));
        }
        run.prize = true;
        let z = &relic.reward;
        let prize = model::Prize { kind: z.kind, rarity: z.rarity, pra1: z.pra1, pra2: z.pra2 };
        p.give(&prize);
        Ok(ok(&stage::MultiTeamPrizeResponse { prize: Some(prize) }))
    })
}

/// `POST gs/stage/reset_multi_team_stage`, `ResetMultiTeamStageRec{multiteam_id, stage_id}`:
/// clears the relic's battles from `stage_id` on (from the first battle in the one seen, which is
/// the whole run), keeping its best turns and chest.
pub async fn reset(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: stage::ResetMultiTeamStageRec = decode(&headers, &body)?;
    println!("lost relics: reset {} from stage {}", req.multiteam_id, req.stage_id);
    let from = match battle(req.stage_id) {
        Some((relic, i)) if relic == req.multiteam_id => i,
        _ => 0,
    };
    players.with(id, |p| {
        if let Some(run) = p.relics.get_mut(&req.multiteam_id) {
            run.reset_from(from);
        }
    });
    Ok(empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_relics_and_tracks_a_run() {
        let mut b = vec![1, 0, 0, 0];
        b.extend([0x40, 0x23, 0x61, 0x3b, 0x61, 0x3b, 0x62, 0x3b, 0, 0, 0, 0, 0, 0]);
        b.extend([2, 1, 2, 0, 0, 0, 1, 0, 0, 0]);
        let rel = read(&b).unwrap();
        assert_eq!(rel[&15201].stages, vec![15201, 15202]);
        let _ = RELICS.set(rel);
        let mut p = Player::default();
        won(&mut p, 15202, 3);
        assert_eq!((p.relics[&15201].progress, p.relics[&15201].best), (0b10, 0));
        won(&mut p, 15201, 2);
        assert_eq!((p.relics[&15201].progress, p.relics[&15201].best), (0b11, 5));
        assert_eq!((rec(15201, &p.relics[&15201]).prize_flag, cleared(&p, 9024)), (1, 1));
        won(&mut p, 15201, 4);
        assert_eq!(p.relics[&15201].best, 5);
        let run = p.relics.get_mut(&15201).unwrap();
        run.reset_from(1);
        assert_eq!((run.progress, run.turns.clone(), run.best), (0b01, vec![4, 0], 5));
        run.reset_from(0);
        assert_eq!(run.progress, 0);
    }
}
