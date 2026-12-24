//! Marketing campaigns and their hidden codes (specs/social.md section 10): `game/bonus/hdc/{id}`.
//! Client: `UI_Option.ClickMKTEventBtn` -> `GetHiddenCode`, the button on the Options "Other" tab
//! that shows only while `UI_Option.GetMKTEventId` finds a campaign in time. Table: MKTEvent_C,
//! moved by `mkt_events` in `local/reruns.json` the same way `tools/patch_tables.py` moves the
//! client's copy.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::OnceLock;

use axum::extract::{Path as UrlPath, State};
use axum::http::HeaderMap;

use crate::accounts::Accounts;
use crate::api::{self, ok};
use crate::pb::bonus;
use crate::player::{Reply, player_id};
use crate::tables::Rd;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Campaign {
    pub id: u32,
    /// BuildingLvUpStr text id of the title; the details are the next id
    pub text: u32,
    /// the cash pack the campaign sold (point id; 225 is not in the 5.6.0 Paybag_C)
    pub pack: u32,
    pub start: i64,
    pub end: i64,
}

static TABLE: OnceLock<BTreeMap<u32, Campaign>> = OnceLock::new();

pub fn read(dir: &Path) -> Result<BTreeMap<u32, Campaign>, String> {
    let b = std::fs::read(dir.join("MKTEvent_C.bytes")).map_err(|e| format!("MKTEvent_C: {e}"))?;
    let mut r = Rd { b: &b, p: 0 };
    let mut out = BTreeMap::new();
    for _ in 0..r.i32()? {
        let (id, text, pack) = (r.u16()? as u32, r.u16()? as u32, r.u16()? as u32);
        let (start, end) = (r.date()?, r.date()?);
        out.insert(id, Campaign { id, text, pack, start, end });
    }
    Ok(out)
}

pub fn load(dir: &Path, reruns: &Path) {
    match read(dir) {
        Ok(mut t) => {
            if let Ok(text) = std::fs::read_to_string(reruns) {
                for line in apply_reruns(&mut t, &text) {
                    crate::detail!("marketing campaign reruns: {line}");
                }
            }
            for c in t.values() {
                crate::detail!(
                    "marketing campaigns: {} (text {}), {} .. {}",
                    c.id,
                    c.text,
                    crate::event::fmt_local(c.start),
                    crate::event::fmt_local(c.end)
                );
            }
            let _ = TABLE.set(t);
        }
        Err(e) => crate::detail!("marketing campaigns: not loaded ({e})"),
    }
}

/// `mkt_events` in `local/reruns.json`: `[{"id": campaign, "start": "YYYY-MM-DD HH:MM"}]`. The
/// start moves to `start` and the end keeps the length.
fn apply_reruns(t: &mut BTreeMap<u32, Campaign>, text: &str) -> Vec<String> {
    #[derive(serde::Deserialize)]
    struct Move {
        id: u32,
        start: String,
    }
    #[derive(serde::Deserialize)]
    struct File {
        #[serde(default)]
        mkt_events: Vec<Move>,
    }
    let file: File = match serde_json::from_str(text) {
        Ok(f) => f,
        Err(e) => return vec![format!("not read ({e})")],
    };
    let mut out = vec![];
    let mut seen = BTreeSet::new();
    for m in file.mkt_events {
        let Some(c) = t.get_mut(&m.id) else {
            out.push(format!("{}: no such campaign, skipped", m.id));
            continue;
        };
        if !seen.insert(m.id) {
            out.push(format!("{}: listed twice, skipped", m.id));
            continue;
        }
        if c.start == 0 {
            out.push(format!("{}: undated, skipped", m.id));
            continue;
        }
        let Some(start) = crate::event::parse_local(&m.start) else {
            out.push(format!("{}: start {:?} is not YYYY-MM-DD HH:MM, skipped", m.id, m.start));
            continue;
        };
        let len = c.end - c.start;
        c.start = start;
        c.end = start + len;
        out.push(format!("{} moved to {} .. {}", m.id, m.start, crate::event::fmt_local(c.end)));
    }
    out
}

/// The campaign `GetMKTEventId` would pick: the first by id with start <= now <= end.
fn running_in(t: &BTreeMap<u32, Campaign>, now: i64) -> Option<u32> {
    t.values().find(|c| c.start <= now && now <= c.end).map(|c| c.id)
}

/// The code shown for campaign `id`: a fixed local code per player while the campaign runs, else
/// empty (the client then shows its "no code" panel, `mObj_NotHaveCode`). The real codes were
/// entry ids for a partner's prize draw, issued to buyers of a pack 5.6.0 no longer sells; the
/// local code only lets the code panel, its Copy button and the "Copied" note be seen.
fn code_for(t: &BTreeMap<u32, Campaign>, id: u32, player: u64, now: i64) -> String {
    if running_in(t, now) == Some(id) { format!("LOCAL-{id}-{player:06}") } else { String::new() }
}

/// `GET gs/game/bonus/hdc/{id}` -> `GetHiddenCode{hidden_code}`.
pub async fn hidden_code(State(acc): State<Accounts>, headers: HeaderMap, UrlPath(id): UrlPath<u32>) -> Reply {
    let player = player_id(&acc, &headers)?;
    let hidden_code = TABLE.get().map(|t| code_for(t, id, player, api::now())).unwrap_or_default();
    Ok(ok(&bonus::GetHiddenCode { hidden_code }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(y: i64, mo: i64, d: i64, h: i64) -> i64 {
        crate::tables::local_to_unix(y, mo, d, h, 0)
    }

    #[test]
    fn the_campaign_reads_and_moves() {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../local/tables");
        let Ok(mut t) = read(&dir) else { return };
        assert_eq!(t[&1], Campaign { id: 1, text: 3020, pack: 225, start: at(2023, 4, 27, 14), end: at(2023, 6, 10, 0) });
        assert_eq!(running_in(&t, at(2026, 12, 18, 0)), None);
        let lines = apply_reruns(&mut t, r#"{"reruns": [], "mkt_events": [{"id": 1, "start": "2026-12-18 15:00"}, {"id": 1, "start": "2026-12-19 15:00"}]}"#);
        assert!(lines[1].contains("twice"), "{lines:?}");
        assert_eq!((t[&1].start, t[&1].end), (at(2026, 12, 18, 15), at(2026, 12, 18, 15) + (at(2023, 6, 10, 0) - at(2023, 4, 27, 14))));
        assert_eq!(crate::event::fmt_local(t[&1].end), "2027-01-31 01:00");
    }

    #[test]
    fn a_code_only_while_the_campaign_runs() {
        let t = BTreeMap::from([(1, Campaign { id: 1, start: at(2026, 12, 18, 15), end: at(2027, 1, 31, 1), ..Default::default() })]);
        assert_eq!(code_for(&t, 1, 42, at(2026, 12, 20, 0)), "LOCAL-1-000042");
        assert_eq!(code_for(&t, 2, 42, at(2026, 12, 20, 0)), "", "another campaign");
        assert_eq!(code_for(&t, 1, 42, at(2026, 12, 18, 0)), "", "not started");
        assert_eq!(code_for(&t, 1, 42, at(2027, 2, 1, 0)), "", "ended");
    }
}
