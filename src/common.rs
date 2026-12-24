//! Common events (Event_C kind 12, CommonEvent_C): the chosen home picture.
//!
//! A common event screen shows one of its row's story icons as the main picture. The player picks
//! it in the theme picker (`UI_Episode`, opened from the picture), which sends
//! `POST event/common/homepage` `{pageid, event_id}` with the icon id; the reply's `pageid` is
//! stored as the screen's `homePic` (specs/music.md section 9, specs/explore.md section 10).
//! `homePic` comes back in `event/common/save` and the login save's `Stage.common_event`
//! (`CommonEventRec.home_pic`).
//!
//! Local rules (inferred, chosen to keep every screen working): only a running common event and
//! one of its row's icon ids are accepted; an icon whose reward line is event points (item kind
//! 9) is unlocked once the player's score in that event reaches its `pra2` (the music total for a
//! music event, else event points), as the picker shows; a locked or unknown pick is answered
//! with the current choice, never refused (the client has no failure path). 5.6.0's screens read
//! `homePic` two ways: `UI_SandSummer` (CommonEvent_C kind 1) as the icon's index, the others as
//! the icon id, so the value sent back follows the row's kind. A rerun clears the choice.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::HeaderMap;

use crate::accounts::Accounts;
use crate::api::{self, decode, ok};
use crate::pb::activity;
use crate::player::{Player, Players, Reply, player_id};
use crate::tables::Rd;

/// One story icon of a common event row.
pub struct Icon {
    pub id: u32,
    /// the reward line's kind and its `pra1` and `pra2` (kind 9: event `pra1`'s points needed)
    pub kind: u32,
    pub pra1: u32,
    pub pra2: u32,
}

/// A CommonEvent_C row.
pub struct Row {
    pub event: u32,
    /// the screen: 1 `UI_SandSummer`, 2 `UI_MakeMain`, 3 `UI_FundMain`, 4 `UI_OiranMain`
    pub kind: u32,
    pub icons: Vec<Icon>,
}

static ROWS: OnceLock<BTreeMap<u32, Row>> = OnceLock::new();

fn rows() -> &'static BTreeMap<u32, Row> {
    ROWS.get_or_init(|| if cfg!(test) { read(Path::new("../local/tables")).unwrap_or_default() } else { BTreeMap::new() })
}

pub fn load(dir: &Path) {
    let r = match read(dir) {
        Ok(r) => {
            let list: Vec<(u32, u32, Vec<u32>)> = r.values().map(|x| (x.event, x.kind, x.icons.iter().map(|i| i.id).collect())).collect();
            crate::detail!("common events: (event, screen kind, icons) {list:?}");
            r
        }
        Err(e) => {
            crate::detail!("common events: not loaded ({e})");
            BTreeMap::new()
        }
    };
    let _ = ROWS.set(r);
}

/// CommonEvent_C (`GData.LoadCommonEventData`), rows until the end: i32 (unused), u16 event,
/// kind, gacha, background, change-picture id, gacha entry, change entry, u8 change picture, u8
/// lock type, i32 n, then n x {u16 icon, u16 spine, u16 stage, 10-byte reward (u8 kind, u8 rarity,
/// i32 pra1, i32 pra2)}. Icon id 0 marks a stage-only line.
fn read(dir: &Path) -> Result<BTreeMap<u32, Row>, String> {
    let b = std::fs::read(dir.join("CommonEvent_C.bytes")).map_err(|e| format!("CommonEvent_C: {e}"))?;
    parse(&b)
}

fn parse(b: &[u8]) -> Result<BTreeMap<u32, Row>, String> {
    let mut r = Rd { b, p: 0 };
    let mut out = BTreeMap::new();
    while r.p < b.len() {
        r.i32()?;
        let event = r.u16()?.into();
        let kind = r.u16()?.into();
        r.take(2 * 5 + 1 + 1)?;
        let n = r.i32()?;
        let mut icons = vec![];
        for _ in 0..n.max(0) {
            let id: u32 = r.u16()?.into();
            r.take(2 + 2)?;
            let (k, _rarity) = (r.u8()?, r.u8()?);
            let (pra1, pra2) = (r.i32()? as u32, r.i32()? as u32);
            if id != 0 {
                icons.push(Icon { id, kind: k.into(), pra1, pra2 });
            }
        }
        out.insert(event, Row { event, kind, icons });
    }
    Ok(out)
}

/// The player's score toward an icon's reward line (kind 9): the music total for a music event,
/// else the event's points.
fn score(p: &Player, event: u32) -> u64 {
    match p.music.get(&event) {
        Some(m) => m.total,
        None => u64::from(p.event_points.get(&event).copied().unwrap_or(0)),
    }
}

fn unlocked(p: &Player, icon: &Icon) -> bool {
    icon.kind != 9 || icon.pra2 == 0 || score(p, icon.pra1) >= u64::from(icon.pra2)
}

/// The `homePic` to send for `event`: for a kind 1 screen the chosen icon's index in its row,
/// for the others the icon id; 0 when nothing was chosen.
pub fn home_pic(p: &Player, event: u32) -> u32 {
    let Some(&chosen) = p.home_pics.get(&event) else { return 0 };
    match rows().get(&event) {
        Some(row) if row.kind == 1 => row.icons.iter().position(|i| i.id == chosen).map_or(0, |i| i as u32),
        _ => chosen,
    }
}

fn choose(p: &mut Player, event: u32, pageid: u32, running: bool) -> Result<(), &'static str> {
    if !running {
        return Err("not a running common event");
    }
    let row = rows().get(&event).ok_or("no CommonEvent_C row")?;
    let icon = row.icons.iter().find(|i| i.id == pageid).ok_or("not one of the event's icons")?;
    if !unlocked(p, icon) {
        return Err("icon still locked");
    }
    p.home_pics.insert(event, pageid);
    Ok(())
}

/// `POST gs/event/common/homepage`, `CommonSetHomePageRequest{pageid, event_id}` ->
/// `CommonSetHomePageResponse{pageid}` (`CustomProtocol.SetCommonEventPic`). Never refused: a pick
/// that is not accepted is answered with the current `homePic`.
pub async fn homepage(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::CommonSetHomePageRequest = decode(&headers, &body)?;
    let running = crate::event::events().get(&req.event_id).is_some_and(|r| r.kind == 12 && r.is_running(api::now()));
    let (res, pageid) = players.with(id, |p| (choose(p, req.event_id, req.pageid, running), home_pic(p, req.event_id)));
    match res {
        Ok(()) => println!("event/common/homepage: event {} icon {} -> home_pic {pageid}", req.event_id, req.pageid),
        Err(why) => println!("event/common/homepage: event {} icon {} kept {pageid} ({why})", req.event_id, req.pageid),
    }
    Ok(ok(&activity::CommonSetHomePageResponse { pageid }))
}

/// For a rerun: forgets the chosen picture. Returns 1 if there was one.
pub fn forget(p: &mut Player, event: u32) -> usize {
    usize::from(p.home_pics.remove(&event).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(event: u32, kind: u32, icons: &[(u16, u8, i32, i32)]) -> Vec<u8> {
        let mut b = vec![];
        b.extend(0i32.to_le_bytes());
        b.extend((event as u16).to_le_bytes());
        b.extend((kind as u16).to_le_bytes());
        b.extend([0u8; 12]);
        b.extend((icons.len() as i32).to_le_bytes());
        for &(id, k, pra1, pra2) in icons {
            b.extend(id.to_le_bytes());
            b.extend([0u8; 4]);
            b.extend([k, 0]);
            b.extend(pra1.to_le_bytes());
            b.extend(pra2.to_le_bytes());
        }
        b
    }

    #[test]
    fn rows_parse_and_stage_lines_are_skipped() {
        let mut b = row(30, 1, &[(701, 9, 31, 0), (702, 9, 31, 6000)]);
        b.extend(row(65, 2, &[(1101, 0, 0, 0), (0, 0, 0, 0), (1102, 0, 0, 0)]));
        let r = parse(&b).unwrap();
        assert_eq!(r[&30].kind, 1);
        assert_eq!(r[&30].icons.iter().map(|i| (i.id, i.pra2)).collect::<Vec<_>>(), vec![(701, 0), (702, 6000)]);
        assert_eq!(r[&65].icons.iter().map(|i| i.id).collect::<Vec<_>>(), vec![1101, 1102]);
    }

    #[test]
    fn a_locked_icon_is_kept_out_until_the_score_reaches_it() {
        let icon = Icon { id: 702, kind: 9, pra1: 31, pra2: 6000 };
        let mut p = Player::default();
        assert!(!unlocked(&p, &icon));
        p.music.insert(31, crate::music::Rec { total: 6000, ..Default::default() });
        assert!(unlocked(&p, &icon));
        let points = Icon { id: 1, kind: 9, pra1: 93, pra2: 10 };
        p.event_points.insert(93, 10);
        assert!(unlocked(&p, &points));
    }

    #[test]
    fn the_table_rows_of_5_6_0() {
        let Some(r30) = rows().get(&30) else { return };
        assert_eq!(r30.kind, 1);
        assert_eq!(r30.icons.iter().map(|i| i.id).collect::<Vec<_>>(), vec![701, 702, 703, 704]);
        let mut p = Player::default();
        assert_eq!(home_pic(&p, 30), 0);
        assert!(choose(&mut p, 30, 701, true).is_ok());
        assert_eq!(home_pic(&p, 30), 0, "kind 1 sends the index");
        assert!(choose(&mut p, 30, 702, true).is_err(), "6000 music points needed");
        assert!(choose(&mut p, 30, 999, true).is_err());
        assert!(choose(&mut p, 30, 701, false).is_err());
        if rows().get(&91).is_some_and(|r| r.kind != 1 && !r.icons.is_empty()) {
            let first = rows()[&91].icons[0].id;
            if choose(&mut p, 91, first, true).is_ok() {
                assert_eq!(home_pic(&p, 91), first, "other kinds send the icon id");
            }
        }
        assert_eq!(forget(&mut p, 30), 1);
        assert_eq!(home_pic(&p, 30), 0);
    }
}
