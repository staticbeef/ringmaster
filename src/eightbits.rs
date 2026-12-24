//! Pixel decor of the DMMD event ("8bits", specs/eightbits.md): the "Change" button of the DMMD
//! main screen (`UI_EventMainSp`) opens a board of 7 slots (`Dmmd8BitsDecorSetup`) where the
//! player sets the pixel figures they own; the main screen then shows them walking about.
//!
//! A figure is owned once its deed is claimed: event deeds 631 to 651 of event 136 (Mission
//! table, condition kind 3 "hold 1 of sticker item 54216 to 54236") pay prize kind 17
//! (`ECommonItemKind.EightBitsItem`, pra1 = figure id). The client refreshes the record after a
//! claim (`GET event/8bits/{event}`), plays the unlock walk-in once (`event/8bits/anim_shown`)
//! and fills an empty board itself (`event/8bits/layout`).
//!
//! Table: EightBitsItem_C (figure id, icon, effect), 21 figures in 5.6.0.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::http::{HeaderMap, StatusCode};

use crate::accounts::Accounts;
use crate::api::{decode, fail, ok};
use crate::pb::activity;
use crate::player::{Player, Players, Reply, player_id};
use crate::tables::Rd;

/// Slots of the board (`Dmmd8BitsDecorLayout.SlotCount`), numbered 1 to 7.
pub const SLOTS: u32 = 7;
/// The prize kind of a figure (`Dmmd8BitsDecorRewardRefreshService.FigurePrizeKind`).
pub const FIGURE_KIND: u32 = 17;
/// `EEventKind` of a DMMD main event (`EEventType.DmmdMain`).
const DMMD_MAIN: u32 = 23;

/// One row of EightBitsItem_C (`TEightBitsItemData`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Figure {
    pub icon: String,
    pub effect: String,
}

/// Saved decor of one event.
#[derive(Clone, Default, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Rec {
    /// figures owned (granted by deeds)
    #[serde(default)]
    pub owned: BTreeSet<u32>,
    /// slot (1 to 7) -> figure; empty slots are left out
    #[serde(default)]
    pub slots: BTreeMap<u32, u32>,
    /// the unlock walk-in was played (`event/8bits/anim_shown`)
    #[serde(default)]
    pub anim_shown: bool,
}

static FIGURES: OnceLock<BTreeMap<u32, Figure>> = OnceLock::new();

/// The table as loaded at start-up; unit tests read `../local/tables` (nothing if missing).
fn figures() -> &'static BTreeMap<u32, Figure> {
    FIGURES.get_or_init(|| if cfg!(test) { read(Path::new("../local/tables")).unwrap_or_default() } else { BTreeMap::new() })
}

pub fn load(dir: &Path) {
    let f = match read(dir) {
        Ok(f) => {
            crate::detail!("pixel decor figures: {} ({:?})", f.len(), f.keys().collect::<Vec<_>>());
            f
        }
        Err(e) => {
            crate::detail!("pixel decor figures: not loaded ({e})");
            BTreeMap::new()
        }
    };
    let _ = FIGURES.set(f);
}

fn read(dir: &Path) -> Result<BTreeMap<u32, Figure>, String> {
    let b = std::fs::read(dir.join("EightBitsItem_C.bytes")).map_err(|e| format!("EightBitsItem_C: {e}"))?;
    parse(&b)
}

/// EightBitsItem_C (`GData.LoadEightBitsItemData`): i32 count, then rows of u8 figure id, string
/// icon name, string effect name. The first row of an id wins, as in the client.
fn parse(b: &[u8]) -> Result<BTreeMap<u32, Figure>, String> {
    let mut r = Rd { b, p: 0 };
    let mut out = BTreeMap::new();
    for _ in 0..r.i32()? {
        let id = r.u8()?;
        let (icon, effect) = (r.string()?, r.string()?);
        out.entry(id).or_insert(Figure { icon, effect });
    }
    if r.p != b.len() {
        return Err(format!("EightBitsItem_C: {} bytes left", b.len() - r.p));
    }
    Ok(out)
}

/// Whether a figure id is one the client knows (any id while the table is not loaded).
fn known(figure: u32) -> bool {
    figure != 0 && (figures().is_empty() || figures().contains_key(&figure))
}

fn is_dmmd(event: u32) -> bool {
    crate::event::events().get(&event).is_some_and(|r| r.kind == DMMD_MAIN)
}

// ---------------------------------------------------------------------------------------------
// Owning figures

/// The event a figure belongs to: the event (`serial`) of the deed that pays it, preferring one
/// that runs now; with no such deed, the running DMMD event.
fn event_of(figure: u32, now: i64) -> Option<u32> {
    let running = crate::event::running(now);
    let mut from_deeds: Vec<u32> = crate::mission::loaded_deeds()
        .into_iter()
        .flatten()
        .filter(|(_, d)| d.reward.kind == FIGURE_KIND && d.reward.pra1 == figure && d.serial != 0)
        .map(|(_, d)| d.serial)
        .collect();
    from_deeds.sort_unstable();
    from_deeds.dedup();
    from_deeds
        .iter()
        .find(|e| running.contains(e))
        .or(from_deeds.first())
        .copied()
        .or_else(|| running.into_iter().find(|&e| is_dmmd(e)))
}

/// Adds a figure to an event's record. Returns false when it was owned already.
pub fn grant(p: &mut Player, event: u32, figure: u32) -> bool {
    p.eight_bits.entry(event).or_default().owned.insert(figure)
}

/// A figure prize (kind 17, pra1 = figure id) from `Player::give`: owned in the event of the deed
/// that pays it.
pub fn give(p: &mut Player, figure: u32) {
    if !known(figure) {
        println!("pixel decor: figure {figure} is not in EightBitsItem_C; not given");
        return;
    }
    match event_of(figure, crate::api::now()) {
        Some(event) => {
            let new = grant(p, event, figure);
            println!("pixel decor: figure {figure} {} for event {event}", if new { "owned" } else { "was owned already" });
        }
        None => println!("pixel decor: no event for figure {figure}; not given"),
    }
}

/// For a rerun: forgets the event's figures, board and walk-in (its deeds are claimable again).
/// Returns 1 if there was a record.
pub fn forget(p: &mut Player, event: u32) -> usize {
    usize::from(p.eight_bits.remove(&event).is_some())
}

// ---------------------------------------------------------------------------------------------
// Records

fn slots_pb(rec: &Rec) -> Vec<activity::EightBitsSlot> {
    rec.slots.iter().map(|(&slot, &id)| activity::EightBitsSlot { slot, id }).collect()
}

/// `EightBitsRec{event_id, owned, slots, unlock_anim_shown}` (`GData.SetEightBitsRec`).
fn record(event: u32, rec: &Rec) -> activity::EightBitsRec {
    activity::EightBitsRec {
        event_id: event,
        owned: rec.owned.iter().copied().collect(),
        slots: slots_pb(rec),
        unlock_anim_shown: rec.anim_shown,
    }
}

/// `EventSave.eight_bits_recs` of the login save (`GData.SetEightBitsRecs`, which first clears
/// the client's records): every event with a record, and the running DMMD events.
pub fn recs(p: &Player) -> Vec<activity::EightBitsRec> {
    let mut ids: BTreeSet<u32> = crate::event::running(crate::api::now()).into_iter().filter(|&e| is_dmmd(e)).collect();
    ids.extend(p.eight_bits.keys().copied());
    let empty = Rec::default();
    ids.into_iter().map(|e| record(e, p.eight_bits.get(&e).unwrap_or(&empty))).collect()
}

/// Checks and stores a board (`Dmmd8BitsDecorLayout`): slots 1 to 7, each at most once, each
/// figure owned and set at most once. The client sends only the filled slots; a figure 0 is an
/// empty slot. The board replaces the old one whole. Returns the stored slots.
fn set_layout_in(p: &mut Player, event: u32, slots: &[activity::EightBitsSlot]) -> Result<Vec<activity::EightBitsSlot>, &'static str> {
    let rec = p.eight_bits.entry(event).or_default();
    let mut board = BTreeMap::new();
    let mut used = BTreeSet::new();
    for s in slots.iter().filter(|s| s.id != 0) {
        if !(1..=SLOTS).contains(&s.slot) {
            return Err("slot out of range");
        }
        if !rec.owned.contains(&s.id) {
            return Err("figure not owned");
        }
        if board.insert(s.slot, s.id).is_some() {
            return Err("slot given twice");
        }
        if !used.insert(s.id) {
            return Err("figure set twice");
        }
    }
    rec.slots = board;
    Ok(slots_pb(rec))
}

/// Marks the walk-in played. Returns whether this was the first time.
fn anim_shown_in(p: &mut Player, event: u32) -> bool {
    let rec = p.eight_bits.entry(event).or_default();
    !std::mem::replace(&mut rec.anim_shown, true)
}

// ---------------------------------------------------------------------------------------------
// Calls

/// `GET gs/event/8bits/{event}` -> `EightBitsRec` (`CustomProtocol.GetEightBitsRec`, only from
/// `RefreshEightBitsRecQuietly` after a deed or scenario deed claim whose prizes hold a figure,
/// or after a goldfinger grant). The client stores the reply (`GData.SetEightBitsRec`); a failure
/// is dropped without a message.
pub async fn rec(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, UrlPath(event): UrlPath<u32>) -> Reply {
    let id = player_id(&acc, &headers)?;
    let out = players.with(id, |p| record(event, p.eight_bits.get(&event).unwrap_or(&Rec::default())));
    println!("event/8bits: event {event} owned {:?} slots {:?} anim shown {}", out.owned, out.slots.iter().map(|s| (s.slot, s.id)).collect::<Vec<_>>(), out.unlock_anim_shown);
    Ok(ok(&out))
}

/// `POST gs/event/8bits/layout`, `EightBitsSetLayoutRequest{event_id, slots}` ->
/// `EightBitsSetLayoutResponse{event_id, slots}` (`CustomProtocol.SendEightBitsSetLayout`, from
/// the board's Save button and from the automatic first board after the unlock walk-in). The
/// client takes the reply's slots as the saved board.
pub async fn layout(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::EightBitsSetLayoutRequest = decode(&headers, &body)?;
    if !is_dmmd(req.event_id) {
        println!("event/8bits/layout: event {} is not a DMMD event", req.event_id);
        return Err(fail(StatusCode::BAD_REQUEST, "not a DMMD event"));
    }
    match players.with(id, |p| set_layout_in(p, req.event_id, &req.slots)) {
        Ok(slots) => {
            println!("event/8bits/layout: event {} board {:?}", req.event_id, slots.iter().map(|s| (s.slot, s.id)).collect::<Vec<_>>());
            Ok(ok(&activity::EightBitsSetLayoutResponse { event_id: req.event_id, slots }))
        }
        Err(why) => {
            println!("event/8bits/layout: event {} refused: {why}", req.event_id);
            Err(fail(StatusCode::BAD_REQUEST, why))
        }
    }
}

/// `POST gs/event/8bits/anim_shown`, `EightBitsAnimShownRequest{event_id}` ->
/// `EightBitsAnimShownResponse{event_id, first_time}` (`CustomProtocol.SendEightBitsAnimShown`,
/// from `ServerDmmd8BitsDecorUnlockAnimRepository.MarkShown` after the unlock walk-in). The client
/// marks the walk-in played on any reply; a failure goes to `DmmdBackgroundSyncFailCallback`.
pub async fn anim_shown(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::EightBitsAnimShownRequest = decode(&headers, &body)?;
    if !is_dmmd(req.event_id) {
        println!("event/8bits/anim_shown: event {} is not a DMMD event", req.event_id);
        return Err(fail(StatusCode::BAD_REQUEST, "not a DMMD event"));
    }
    let first_time = players.with(id, |p| anim_shown_in(p, req.event_id));
    println!("event/8bits/anim_shown: event {} first time {first_time}", req.event_id);
    Ok(ok(&activity::EightBitsAnimShownResponse { event_id: req.event_id, first_time }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(slot: u32, id: u32) -> activity::EightBitsSlot {
        activity::EightBitsSlot { slot, id }
    }

    fn row(id: u8, icon: &str, effect: &str) -> Vec<u8> {
        let mut b = vec![id];
        for s in [icon, effect] {
            b.extend((s.len() as u16).to_le_bytes());
            b.extend(s.as_bytes());
        }
        b
    }

    #[test]
    fn the_table_reads_to_the_end() {
        let mut b = 2i32.to_le_bytes().to_vec();
        b.extend(row(1, "DT001", "efu0079"));
        b.extend(row(2, "DT002", "efu0081"));
        let f = parse(&b).unwrap();
        assert_eq!(f[&2], Figure { icon: "DT002".into(), effect: "efu0081".into() });
        b.push(0);
        assert!(parse(&b).is_err());
        // the real table: 21 figures, 1 to 21
        if Path::new("../local/tables/EightBitsItem_C.bytes").exists() {
            let f = read(Path::new("../local/tables")).unwrap();
            assert_eq!(f.keys().copied().collect::<Vec<_>>(), (1..=21).collect::<Vec<_>>());
            assert_eq!(f[&1].icon, "DT001");
        }
    }

    #[test]
    fn a_board_takes_owned_figures_once_each() {
        let mut p = Player::default();
        assert!(grant(&mut p, 136, 3));
        assert!(!grant(&mut p, 136, 3));
        grant(&mut p, 136, 5);
        // empty slots (figure 0) are skipped
        let out = set_layout_in(&mut p, 136, &[slot(2, 5), slot(1, 3), slot(4, 0)]).unwrap();
        assert_eq!(out, vec![slot(1, 3), slot(2, 5)]);
        assert_eq!(set_layout_in(&mut p, 136, &[slot(8, 3)]), Err("slot out of range"));
        assert_eq!(set_layout_in(&mut p, 136, &[slot(0, 3)]), Err("slot out of range"));
        assert_eq!(set_layout_in(&mut p, 136, &[slot(1, 9)]), Err("figure not owned"));
        assert_eq!(set_layout_in(&mut p, 136, &[slot(1, 3), slot(1, 5)]), Err("slot given twice"));
        assert_eq!(set_layout_in(&mut p, 136, &[slot(1, 3), slot(2, 3)]), Err("figure set twice"));
        // a refused board leaves the old one
        assert_eq!(p.eight_bits[&136].slots, BTreeMap::from([(1, 3), (2, 5)]));
        // a board replaces the old one whole; an empty one clears it
        assert_eq!(set_layout_in(&mut p, 136, &[slot(7, 5)]).unwrap(), vec![slot(7, 5)]);
        assert!(set_layout_in(&mut p, 136, &[]).unwrap().is_empty());
        assert!(p.eight_bits[&136].slots.is_empty());
    }

    #[test]
    fn the_walk_in_is_first_once() {
        let mut p = Player::default();
        assert!(anim_shown_in(&mut p, 136));
        assert!(!anim_shown_in(&mut p, 136));
        assert!(p.eight_bits[&136].anim_shown);
    }

    #[test]
    fn records_carry_figures_board_and_walk_in() {
        let mut p = Player::default();
        grant(&mut p, 136, 4);
        grant(&mut p, 136, 2);
        set_layout_in(&mut p, 136, &[slot(3, 4)]).unwrap();
        anim_shown_in(&mut p, 136);
        let r = record(136, &p.eight_bits[&136]);
        assert_eq!(r.event_id, 136);
        assert_eq!(r.owned, vec![2, 4]);
        assert_eq!(r.slots, vec![slot(3, 4)]);
        assert!(r.unlock_anim_shown);
        assert!(recs(&p).iter().any(|r| r.event_id == 136 && r.owned == vec![2, 4]));
        // a rerun forgets it all
        assert_eq!(forget(&mut p, 136), 1);
        assert_eq!(forget(&mut p, 136), 0);
        assert!(p.eight_bits.is_empty());
    }

    #[test]
    fn a_figure_prize_goes_to_its_deeds_event() {
        let mut p = Player::default();
        // in unit tests no Mission table or event list is loaded: no event, nothing owned
        if crate::mission::loaded_deeds().is_none() && crate::event::events().is_empty() {
            give(&mut p, 1);
            assert!(p.eight_bits.is_empty());
        }
        // through the prize path, a figure prize never becomes an item
        p.give(&crate::pb::model::Prize { kind: FIGURE_KIND, rarity: 0, pra1: 1, pra2: 1 });
        assert!(p.items.is_empty());
        // the save keeps the record
        grant(&mut p, 136, 7);
        let back: Player = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        assert_eq!(back.eight_bits[&136].owned, BTreeSet::from([7]));
    }
}
