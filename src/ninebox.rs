//! Special exchanges (specs/ninebox.md): the nine-box board, the puzzles ("Memory Fragment"), the
//! card poke and the vote-count rewards. Every one is a NineBoxChange_C group of an event and is
//! served by the same two calls, `event/ninebox/exchange` (take one or more cells of a group) and
//! `event/ninebox/reward` (the group's chest once every cell is taken).
//!
//! Event_C's special exchange byte picks the screen (`ESpecialExchangeType`): 1 nine-box
//! (`UI_EventExchange`), 2 puzzle (`UI_Jigsaw`), 3 card poke (`UI_PokingLottery`), 4 vote
//! exchange (`UI_SPExchange` / `UI_OiranExchange`), 5 scenario chats (not a NineBoxChange_C user).
//! The client keeps the records from the login save only (`Basic.ninebox_exchange_recs`) and
//! updates them from the replies.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};

use crate::accounts::Accounts;
use crate::api::{self, decode, fail, ok};
use crate::pb::{activity, model, save};
use crate::player::{Player, Players, Reply, player_id};
use crate::tables::{Rd, Reward};

/// One cell of a group (`TNineBoxChangeSubData`).
pub struct Cell {
    /// what the cell gives
    pub give: Reward,
    /// what it costs: items (kind 4) or a vote count (kind 13, not paid)
    pub need: Vec<Reward>,
}

/// A NineBoxChange_C group (`TNineBoxChangeGroupData`).
pub struct Group {
    /// the chest once every cell is taken (`finalChangeItem`)
    pub chest: Reward,
    /// the items the screen shows the counts of (`itemIDAy`)
    pub items: Vec<u32>,
    /// open from `start` until `end` by the client's clock (table time; 0 for the nine-box groups)
    // the client locks a group outside these dates itself; the server reads them in tests only
    #[cfg_attr(not(test), allow(dead_code))]
    pub start: i64,
    #[cfg_attr(not(test), allow(dead_code))]
    pub end: i64,
    /// exchange id -> cell
    pub cells: BTreeMap<u32, Cell>,
}

struct Data {
    /// event -> its groups (`TNineBoxChangeData.bgData`, the non-zero ones)
    events: BTreeMap<u32, Vec<u32>>,
    groups: BTreeMap<u32, Group>,
    /// event -> Event_C special exchange kind (only the non-zero ones)
    kinds: BTreeMap<u32, u32>,
}

impl Data {
    fn empty() -> Data {
        Data { events: BTreeMap::new(), groups: BTreeMap::new(), kinds: BTreeMap::new() }
    }
}

/// The card poke screen (`ESpecialExchangeType.PokingLottery`): the request names a card slot and
/// the server picks which cell it reveals.
const POKE: u32 = 3;

static DATA: OnceLock<Data> = OnceLock::new();

fn data() -> &'static Data {
    DATA.get_or_init(|| {
        // tests run in any order: whichever touches the data first loads the real tables
        #[cfg(test)]
        if let Ok(d) = read(Path::new("../local/tables")) {
            return d;
        }
        Data::empty()
    })
}

pub fn load(dir: &Path) {
    let d = match read(dir) {
        Ok(d) => {
            let cells: usize = d.groups.values().map(|g| g.cells.len()).sum();
            crate::detail!("special exchanges: {} events, {} groups, {cells} cells", d.events.len(), d.groups.len());
            d
        }
        Err(e) => {
            crate::detail!("special exchanges: not loaded ({e})");
            Data::empty()
        }
    };
    let _ = DATA.set(d);
}

/// NineBoxChange_C (`GData.LoadNineBoxChangeData`): i32 count, then per event u16 event, a string
/// (list background) and 6 x {u16 group, string background}; then until the end of the file, i32
/// flag (1), u16 group, the chest (10-byte reward), 8 x u16 items, u16 story stage, start and end
/// dates, i32 count and cells of u16 exchange id, the reward, 4 x the 10-byte cost and u16 picture.
/// Event_C gives each event's special exchange kind (the u8 at +21 of its 54-byte row).
fn read(dir: &Path) -> Result<Data, String> {
    let b = std::fs::read(dir.join("NineBoxChange_C.bytes")).map_err(|e| format!("NineBoxChange_C: {e}"))?;
    let mut d = parse(&b)?;
    let b = std::fs::read(dir.join("Event_C.bytes")).map_err(|e| format!("Event_C: {e}"))?;
    let mut r = Rd { b: &b, p: 0 };
    for _ in 0..r.i32()? {
        let id = r.u16()?;
        r.take(19)?;
        let kind = r.u8()?;
        r.take(2 + 30)?;
        if kind != 0 {
            d.kinds.insert(id, kind);
        }
    }
    Ok(d)
}

fn parse(b: &[u8]) -> Result<Data, String> {
    let mut r = Rd { b, p: 0 };
    let mut d = Data::empty();
    for _ in 0..r.i32()? {
        let event = r.u16()?;
        r.string()?;
        let mut ids = vec![];
        for _ in 0..6 {
            let g = r.u16()?;
            r.string()?;
            if g != 0 {
                ids.push(g);
            }
        }
        d.events.insert(event, ids);
    }
    while r.more()? {
        let id = r.u16()?;
        let chest = crate::alchemy::reward(&mut r)?;
        let mut items = vec![];
        for _ in 0..8 {
            let i = r.u16()?;
            if i != 0 {
                items.push(i);
            }
        }
        let _story = r.u16()?;
        let (start, end) = (r.date()?, r.date()?);
        let mut cells = BTreeMap::new();
        for _ in 0..r.i32()? {
            let x = r.u16()?;
            let give = crate::alchemy::reward(&mut r)?;
            let mut need = vec![];
            for _ in 0..4 {
                let n = crate::alchemy::reward(&mut r)?;
                if n.kind != 0 {
                    need.push(n);
                }
            }
            let _pic = r.u16()?;
            cells.insert(x, Cell { give, need });
        }
        d.groups.insert(id, Group { chest, items, start, end, cells });
    }
    if r.p != b.len() {
        return Err(format!("NineBoxChange_C: {} bytes left over", b.len() - r.p));
    }
    Ok(d)
}

/// What the server keeps per group of an event.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BoxRec {
    /// 1 once the chest was taken (`TNineBoxExchangeInfo.boxFlag`)
    pub flag: u32,
    /// exchange id -> times taken (always 1)
    pub taken: BTreeMap<u32, u32>,
    /// card poke: card slot -> the exchange id it revealed (`HHHDataInfo{idx, id}`)
    pub slots: BTreeMap<u32, u32>,
}

/// The groups of `event` (none if the table has no row for it).
fn groups_of(event: u32) -> &'static [u32] {
    data().events.get(&event).map(Vec::as_slice).unwrap_or(&[])
}

/// Items paid for the cells of running events' groups (and those the screens count), kept full by
/// `shop::top_up`.
pub fn cost_items() -> Vec<u32> {
    let d = data();
    let mut out = vec![];
    for e in crate::event::running(api::now()) {
        for g in groups_of(e).iter().filter_map(|g| d.groups.get(g)) {
            out.extend(g.items.iter().copied());
            out.extend(g.cells.values().flat_map(|c| c.need.iter()).filter(|n| n.kind == 4).map(|n| n.pra1));
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

fn info_of(group: u32, rec: &BoxRec) -> activity::NineBoxExchangeInfo {
    activity::NineBoxExchangeInfo {
        box_id: group,
        box_flag: rec.flag,
        infos: rec.taken.iter().map(|(&id, &times)| activity::EventExchangeInfo { id, times }).collect(),
        hhhinfos: rec.slots.iter().map(|(&idx, &id)| activity::HhhDataInfo { idx, id }).collect(),
    }
}

/// The login save's `Basic.ninebox_exchange_recs`: per event, every group with a record.
pub fn login_recs(p: &Player) -> Vec<save::basic::NineBoxExchangeRec> {
    p.ninebox
        .iter()
        .filter(|(_, m)| !m.is_empty())
        .map(|(&id, m)| save::basic::NineBoxExchangeRec { id, infos: m.iter().map(|(&g, rec)| info_of(g, rec)).collect() })
        .collect()
}

/// Takes the cells `infos` of group `group` of event `event`. For the card poke the info ids are
/// card slots and `pick(n)` (0 to n - 1) chooses which of the n cells left each slot reveals; for
/// the other screens they are the exchange ids. Each cell is taken once; its item costs are paid.
fn exchange_in(
    p: &mut Player,
    event: u32,
    group: u32,
    infos: &[activity::EventExchangeInfo],
    pick: &mut dyn FnMut(usize) -> usize,
) -> Result<activity::NineBoxExchangeResponse, &'static str> {
    let d = data();
    if !groups_of(event).contains(&group) {
        return Err("not a group of this event");
    }
    let g = d.groups.get(&group).ok_or("no such group")?;
    if infos.is_empty() {
        return Err("nothing asked");
    }
    let poke = d.kinds.get(&event) == Some(&POKE);
    let mut rec = p.ninebox.get(&event).and_then(|m| m.get(&group)).cloned().unwrap_or_default();
    // first the cells, so a refused request changes nothing
    let mut cells = vec![];
    for info in infos {
        let x = if poke {
            if info.id == 0 || info.id as usize > g.cells.len() {
                return Err("no such card");
            }
            if rec.slots.contains_key(&info.id) {
                return Err("card already turned");
            }
            let left: Vec<u32> = g.cells.keys().copied().filter(|x| !rec.taken.contains_key(x)).collect();
            if left.is_empty() {
                return Err("every cell taken");
            }
            let x = left[pick(left.len()).min(left.len() - 1)];
            rec.slots.insert(info.id, x);
            x
        } else {
            if !g.cells.contains_key(&info.id) {
                return Err("no such cell");
            }
            if rec.taken.contains_key(&info.id) {
                return Err("cell already taken");
            }
            info.id
        };
        rec.taken.insert(x, 1);
        cells.push(&g.cells[&x]);
    }
    let mut cost: BTreeMap<u32, u32> = BTreeMap::new();
    for n in cells.iter().flat_map(|c| c.need.iter()) {
        match n.kind {
            4 => *cost.entry(n.pra1).or_default() += n.pra2,
            // a vote count reached (`GFunction.GetPlayerVoteNum`); checked by the client, not paid
            13 => {}
            _ => return Err("unknown cost"),
        }
    }
    if cost.iter().any(|(id, &n)| p.items.get(id).copied().unwrap_or(0) < n) {
        return Err("not enough items");
    }
    let mut out = activity::NineBoxExchangeResponse::default();
    for (&id, &n) in &cost {
        let have = p.items.entry(id).or_default();
        *have -= n;
        out.items.push(model::Item { id, qty: *have, ..Default::default() });
    }
    for c in cells {
        let prize = crate::shop::prize(&c.give, 1);
        p.give(&prize);
        out.prizes.push(prize);
    }
    out.nine_box_info = Some(info_of(group, &rec));
    p.ninebox.entry(event).or_default().insert(group, rec);
    Ok(out)
}

/// Takes the chest of group `group` once every cell of it is taken.
fn reward_in(p: &mut Player, event: u32, group: u32) -> Result<activity::GetNineBoxRewardResponse, &'static str> {
    if !groups_of(event).contains(&group) {
        return Err("not a group of this event");
    }
    let g = data().groups.get(&group).ok_or("no such group")?;
    let rec = p.ninebox.get_mut(&event).and_then(|m| m.get_mut(&group)).ok_or("no cell taken")?;
    if rec.flag != 0 {
        return Err("chest already taken");
    }
    if g.cells.keys().any(|x| !rec.taken.contains_key(x)) {
        return Err("cells left");
    }
    if g.chest.kind == 0 {
        return Err("this group has no chest");
    }
    rec.flag = 1;
    let prize = crate::shop::prize(&g.chest, 1);
    p.give(&prize);
    Ok(activity::GetNineBoxRewardResponse { prizes: Some(prize), box_id: group, box_flag: 1 })
}

fn random_below(n: usize) -> usize {
    let mut b = [0u8; 4];
    getrandom::fill(&mut b).expect("random");
    u32::from_le_bytes(b) as usize % n.max(1)
}

fn refuse(call: &str, event: u32, group: u32, e: &str) -> axum::response::Response {
    println!("event/ninebox/{call}: event {event} group {group} refused ({e})");
    fail(StatusCode::BAD_REQUEST, e)
}

/// `POST gs/event/ninebox/exchange`, `NineBoxExchangeRequest{event_id, box_id, infos: {id, times}}`
/// -> `NineBoxExchangeResponse{prizes, items, nine_box_info}`. The client sets the counts of
/// `items` as they are, adds `prizes` and shows them, and stores `nine_box_info` as the group's
/// record (`box_id` must be the asked group).
pub async fn exchange(
    State(acc): State<Accounts>,
    State(players): State<Players>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::NineBoxExchangeRequest = decode(&headers, &body)?;
    let asked: Vec<u32> = req.infos.iter().map(|i| i.id).collect();
    if !crate::event::running(api::now()).contains(&req.event_id) {
        return Err(refuse("exchange", req.event_id, req.box_id, "event not running"));
    }
    let out = players
        .with(id, |p| exchange_in(p, req.event_id, req.box_id, &req.infos, &mut random_below))
        .map_err(|e| refuse("exchange", req.event_id, req.box_id, e))?;
    let info = out.nine_box_info.as_ref().map(|i| (i.infos.len(), i.box_flag)).unwrap_or_default();
    println!(
        "event/ninebox/exchange: event {} group {} asked {asked:?}, paid {:?}, gave {:?}; {} cells taken, chest flag {}",
        req.event_id,
        req.box_id,
        out.items.iter().map(|i| (i.id, i.qty)).collect::<Vec<_>>(),
        out.prizes.iter().map(|x| (x.kind, x.pra1, x.pra2)).collect::<Vec<_>>(),
        info.0,
        info.1
    );
    Ok(ok(&out))
}

/// `POST gs/event/ninebox/reward`, `GetNineBoxRewardRequest{event_id, box_id}` ->
/// `GetNineBoxRewardResponse{prizes, box_id, box_flag}`. The client asks for it by itself once all
/// cells of a group are taken (9 on the nine-box board, 15 for a puzzle or the card poke), adds the
/// prize and stores `box_flag` in the group's record (1 = taken).
pub async fn reward(
    State(acc): State<Accounts>,
    State(players): State<Players>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::GetNineBoxRewardRequest = decode(&headers, &body)?;
    if !crate::event::running(api::now()).contains(&req.event_id) {
        return Err(refuse("reward", req.event_id, req.box_id, "event not running"));
    }
    let out = players
        .with(id, |p| reward_in(p, req.event_id, req.box_id))
        .map_err(|e| refuse("reward", req.event_id, req.box_id, e))?;
    println!("event/ninebox/reward: event {} group {} chest {:?}", req.event_id, req.box_id, out.prizes);
    Ok(ok(&out))
}

/// A rerun starts fresh (`event::reset_reruns`): the event's special exchange records go. Returns
/// the groups removed.
pub fn forget(p: &mut Player, event: u32) -> usize {
    p.ninebox.remove(&event).map(|m| m.len()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_tables() -> bool {
        Path::new("../local/tables/NineBoxChange_C.bytes").exists() && !data().groups.is_empty()
    }

    fn ask(ids: &[u32]) -> Vec<activity::EventExchangeInfo> {
        ids.iter().map(|&id| activity::EventExchangeInfo { id, times: 1 }).collect()
    }

    #[test]
    fn table_reads_to_the_end() {
        if !with_tables() {
            return;
        }
        let d = data();
        assert_eq!(d.events.len(), 24);
        assert_eq!(d.groups.len(), 68);
        assert_eq!(groups_of(126), &[10024, 10025, 10026]);
        assert_eq!(groups_of(17), &[1, 2, 3]);
        assert_eq!(groups_of(132), &[30019, 30020, 30021]);
        // event 65 and 91 share their vote reward groups
        assert_eq!(groups_of(65), groups_of(91));
        let g = &d.groups[&10024];
        assert_eq!(g.items, vec![50067, 50068, 50069]);
        assert_eq!(g.cells.len(), 15);
        assert_eq!((g.chest.kind, g.chest.pra1, g.chest.pra2), (4, 35403, 10));
        let at = |m, d, h| crate::tables::local_to_unix(2026, m, d, h, 0);
        assert_eq!((g.start, g.end), (at(7, 16, 15), at(8, 6, 12)));
        let c = &g.cells[&1];
        assert_eq!((c.give.kind, c.give.pra2), (1, 10000));
        let need: Vec<(u32, u32, u32)> = c.need.iter().map(|n| (n.kind, n.pra1, n.pra2)).collect();
        assert_eq!(need, vec![(4, 50067, 50), (4, 50068, 50), (4, 50069, 50)]);
        // the nine-box board: 9 cells, undated
        assert_eq!(d.groups[&1].cells.len(), 9);
        assert_eq!((d.groups[&1].start, d.groups[&1].end), (0, 0));
        // special exchange kinds from Event_C
        assert_eq!((d.kinds[&126], d.kinds[&17], d.kinds[&132], d.kinds[&91], d.kinds[&143]), (2, 1, 3, 4, 5));
    }

    #[test]
    fn a_truncated_table_is_refused() {
        if !with_tables() {
            return;
        }
        let b = std::fs::read("../local/tables/NineBoxChange_C.bytes").unwrap();
        assert!(parse(&b[..b.len() - 3]).is_err());
    }

    #[test]
    fn puzzle_pieces_and_chest() {
        if !with_tables() {
            return;
        }
        let mut p = Player::default();
        for i in 50067..=50069 {
            p.items.insert(i, 1000);
        }
        let mut no_pick = |_: usize| -> usize { panic!("not a card poke") };
        let res = exchange_in(&mut p, 126, 10024, &ask(&[3]), &mut no_pick).unwrap();
        let items: Vec<(u32, u32)> = res.items.iter().map(|i| (i.id, i.qty)).collect();
        assert_eq!(items, vec![(50067, 960), (50068, 960), (50069, 960)]);
        assert_eq!(res.prizes, vec![model::Prize { kind: 4, rarity: 4, pra1: 21003, pra2: 10 }]);
        let info = res.nine_box_info.unwrap();
        assert_eq!((info.box_id, info.box_flag, info.infos.len()), (10024, 0, 1));
        assert_eq!(info.infos[0], activity::EventExchangeInfo { id: 3, times: 1 });
        assert!(exchange_in(&mut p, 126, 10024, &ask(&[3]), &mut no_pick).is_err(), "taken");
        assert!(exchange_in(&mut p, 126, 10024, &ask(&[16]), &mut no_pick).is_err(), "no such piece");
        assert!(exchange_in(&mut p, 126, 10001, &ask(&[1]), &mut no_pick).is_err(), "another event's group");
        assert!(reward_in(&mut p, 126, 10024).is_err(), "pieces left");
        // not enough items: nothing changes
        p.items.insert(50068, 10);
        assert_eq!(exchange_in(&mut p, 126, 10024, &ask(&[1]), &mut no_pick), Err("not enough items"));
        assert_eq!(p.ninebox[&126][&10024].taken.len(), 1);
        assert_eq!(p.items[&50067], 960);
        p.items.insert(50068, 1000);
        let rest: Vec<u32> = (1..=15).filter(|&x| x != 3).collect();
        let res = exchange_in(&mut p, 126, 10024, &ask(&rest), &mut no_pick).unwrap();
        assert_eq!(res.prizes.len(), 14);
        let res = reward_in(&mut p, 126, 10024).unwrap();
        assert_eq!((res.box_id, res.box_flag), (10024, 1));
        assert_eq!(res.prizes, Some(model::Prize { kind: 4, rarity: 5, pra1: 35403, pra2: 10 }));
        assert!(reward_in(&mut p, 126, 10024).is_err(), "chest taken once");
        let recs = login_recs(&p);
        assert_eq!(recs.len(), 1);
        assert_eq!((recs[0].id, recs[0].infos[0].box_id, recs[0].infos[0].box_flag, recs[0].infos[0].infos.len()), (126, 10024, 1, 15));
        assert_eq!(forget(&mut p, 126), 1);
        assert!(login_recs(&p).is_empty());
    }

    #[test]
    fn card_poke_reveals_cells_left() {
        if !with_tables() {
            return;
        }
        let mut p = Player::default();
        p.items.insert(40114, 100);
        let mut first = |_: usize| 0;
        let res = exchange_in(&mut p, 132, 30019, &ask(&[7]), &mut first).unwrap();
        let info = res.nine_box_info.unwrap();
        assert_eq!(info.hhhinfos, vec![activity::HhhDataInfo { idx: 7, id: 1 }]);
        assert_eq!(info.infos, vec![activity::EventExchangeInfo { id: 1, times: 1 }]);
        assert_eq!(res.items, vec![model::Item { id: 40114, qty: 99, ..Default::default() }]);
        assert!(exchange_in(&mut p, 132, 30019, &ask(&[7]), &mut first).is_err(), "card turned");
        assert!(exchange_in(&mut p, 132, 30019, &ask(&[16]), &mut first).is_err(), "no such card");
        // the next card reveals the first cell not taken yet
        let res = exchange_in(&mut p, 132, 30019, &ask(&[1]), &mut first).unwrap();
        assert_eq!(res.nine_box_info.unwrap().hhhinfos[0], activity::HhhDataInfo { idx: 1, id: 2 });
        let mut last = |n: usize| n - 1;
        for slot in 2..=15 {
            if slot != 7 {
                exchange_in(&mut p, 132, 30019, &ask(&[slot]), &mut last).unwrap();
            }
        }
        let rec = &p.ninebox[&132][&30019];
        assert_eq!((rec.taken.len(), rec.slots.len()), (15, 15));
        assert_eq!(p.items[&40114], 85);
        assert!(reward_in(&mut p, 132, 30019).is_ok());
    }

    #[test]
    fn vote_rewards_and_nine_box() {
        if !with_tables() {
            return;
        }
        let mut p = Player::default();
        let mut no_pick = |_: usize| -> usize { panic!("not a card poke") };
        // vote counts are not paid; several cells at once
        let res = exchange_in(&mut p, 91, 11, &ask(&[1, 2]), &mut no_pick).unwrap();
        assert!(res.items.is_empty());
        assert_eq!(res.prizes.len(), 2);
        let rest = ask(&[3, 4, 5]);
        exchange_in(&mut p, 91, 11, &rest, &mut no_pick).unwrap();
        assert_eq!(reward_in(&mut p, 91, 11), Err("this group has no chest"));
        // the same group of event 65 has its own record
        assert!(exchange_in(&mut p, 65, 11, &ask(&[1]), &mut no_pick).is_ok());
        // nine-box board of event 17: 100 of item 40009 a cell
        p.items.insert(40009, 900);
        exchange_in(&mut p, 17, 1, &ask(&[1, 2, 3, 4, 5, 6, 7, 8, 9]), &mut no_pick).unwrap();
        assert_eq!(p.items[&40009], 0);
        let res = reward_in(&mut p, 17, 1).unwrap();
        assert_eq!(res.prizes, Some(model::Prize { kind: 1, rarity: 0, pra1: 0, pra2: 500000 }));
    }
}
