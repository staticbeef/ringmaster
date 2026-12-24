//! Item draws: the home Mystery Box and the prize wheel (specs/contracts.md section 11).
//!
//! Both are item gacha groups from Roulette_C, priced by RoulettePrice_C and answered by
//! `gacha/roulette`. Type 2 groups are the Mystery Box's normal boxes, type 3 its special box, and
//! type 1 the wheel. A group draws from its disks (reward pools, ids `start_pool..=end_pool`); in the
//! Mystery Box a group has one disk with the group's own id.
//!
//! The Mystery Box shows up to ten closed boxes whose look is the rarity kind of the next draws.
//! The server rolls those draws ahead and sends their kinds as `blind_box_prize_kind`; the client
//! asks for them (`gacha/blindbox`) only when it opens the screen with none known.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde::{Deserialize, Serialize};

use crate::accounts::Accounts;
use crate::api::{self, decode, fail, ok};
use crate::gacha::roll;
use crate::pb::{gacha, model};
use crate::player::{Player, Players, Reply, player_id};
use crate::tables::{Rd, Reward};

/// Boxes the Mystery Box shows at once (`UI_BlindBoxMain.MAX_SHOW_BOX_NUM`).
pub const SHOWN_BOXES: usize = 10;
/// Most draws one call may ask for.
const MAX_TIMES: u32 = 10;
/// Item price (`TItemGachaPriceData.useKind` 4: `usePra` is the item id).
const PAY_ITEM: u32 = 4;

/// A Roulette_C group (`TItemGachaData`).
pub struct Group {
    /// 1 wheel, 2 Mystery Box normal, 3 Mystery Box special
    pub kind: u32,
    /// GachaStep_C id, 0 for none
    pub step: u32,
    /// unix seconds, 0 = no date
    pub start: i64,
    pub end: i64,
    pub start_pool: u32,
    pub end_pool: u32,
}

/// One slot of a disk (`TItemGachaGroupSubData`).
#[derive(Clone, Copy)]
pub struct Slot {
    /// the slot id the client and server use (`exchangeId`)
    pub id: u32,
    /// box look: 1 normal, 2 upscale, 3 special
    pub kind: u32,
    pub reward: Reward,
    /// copies in the disk (unlimited when the disk repeats)
    pub count: u32,
    /// weight; slots of one disk add up to 100,000 or 1,000,000
    pub weight: u32,
}

/// A reward pool (`TItemGachaRewardData`).
pub struct Disk {
    /// every slot is unlimited (`repeat` 1); otherwise slots run out
    pub repeat: bool,
    pub slots: Vec<Slot>,
}

/// One RoulettePrice_C button entry: draws per press, price group, payment.
#[derive(Clone, Copy, Default)]
pub struct Button {
    pub count: u32,
    pub price_group: u32,
    pub use_kind: u32,
    pub use_pra: u32,
}

/// A price step (`TItemGachaPriceStepData`): `count` presses at `price`, 0 = for every press after.
#[derive(Clone, Copy)]
pub struct PriceStep {
    /// the step's place in its price group (RoulettePrice_C reads them in this order)
    pub step: u32,
    pub count: u32,
    pub price: u32,
}

#[derive(Default)]
pub struct Data {
    pub groups: BTreeMap<u32, Group>,
    pub disks: BTreeMap<u32, Disk>,
    /// group id -> [single, multi] buttons
    pub buttons: BTreeMap<u32, [Button; 2]>,
    pub price_steps: BTreeMap<u32, Vec<PriceStep>>,
}

static DATA: OnceLock<Data> = OnceLock::new();

/// The loaded tables, or empty ones before `load` (reading does not fix them, so tests can set them).
pub fn data() -> &'static Data {
    static EMPTY: OnceLock<Data> = OnceLock::new();
    DATA.get().unwrap_or_else(|| EMPTY.get_or_init(Data::default))
}

/// Roulette_C (`GData.LoadItemGachaData`): i32 count, then groups of u16 id, u8 type, u16 arg,
/// u16 step, eight u16 art and text ids, u16 bgm, start and end dates, u16 first and last pool.
/// Then, while an i32 marker is above 0, pools: u16 id, u8 sort, u8 repeat, u16 picture, i32 slot
/// count, and slots of u16 id, u8 type, the reward (10 bytes), u8 count, i32 weight.
fn read_groups(b: &[u8], d: &mut Data) -> Result<(), String> {
    let mut r = Rd { b, p: 0 };
    for _ in 0..r.i32()? {
        let id = r.u16()?;
        let kind = r.u8()?;
        let _arg = r.u16()?;
        let step = r.u16()?;
        for _ in 0..8 {
            r.u16()?; // title, info, banner, background, spine, frame, store, bgm
        }
        let start = r.date()?;
        let end = r.date()?;
        let start_pool = r.u16()?;
        let end_pool = r.u16()?;
        d.groups.insert(id, Group { kind, step, start, end, start_pool, end_pool });
    }
    while r.more()? {
        let id = r.u16()?;
        let _sort = r.u8()?;
        let repeat = r.u8()? == 1;
        let _pic = r.u16()?;
        let mut slots = vec![];
        for _ in 0..r.i32()? {
            let sid = r.u16()?;
            let kind = r.u8()?;
            let reward = Reward { kind: r.u8()?, rarity: r.u8()?, pra1: r.u32()?, pra2: r.u32()? };
            let count = r.u8()?;
            let weight = r.u32()?;
            slots.push(Slot { id: sid, kind, reward, count, weight });
        }
        d.disks.insert(id, Disk { repeat, slots });
    }
    Ok(())
}

/// RoulettePrice_C (`GData.LoadItemGachaPriceData`): i32 count, then u16 group, u16 free draw id,
/// two buttons of u8 count, u16 price group, u8 use kind, i32 use parameter, u16 store id, then u8
/// goTo, u16 goToID, u16 goToIDR15. Then i32 count of steps: u16 price group, u8 step, u16 discount,
/// u16 count, u16 price.
fn read_prices(b: &[u8], d: &mut Data) -> Result<(), String> {
    let mut r = Rd { b, p: 0 };
    for _ in 0..r.i32()? {
        let id = r.u16()?;
        let _free = r.u16()?;
        let mut bt = [Button::default(); 2];
        for x in &mut bt {
            *x = Button { count: r.u8()?, price_group: r.u16()?, use_kind: r.u8()?, use_pra: r.u32()? };
            let _store = r.u16()?;
        }
        r.take(5)?;
        d.buttons.insert(id, bt);
    }
    for _ in 0..r.i32()? {
        let pg = r.u16()?;
        let step = r.u8()?;
        let _discount = r.u16()?;
        let count = r.u16()?;
        let price = r.u16()?;
        d.price_steps.entry(pg).or_default().push(PriceStep { step, count, price });
    }
    for steps in d.price_steps.values_mut() {
        steps.sort_by_key(|s| s.step);
    }
    Ok(())
}

pub fn load(dir: &Path) {
    let mut d = Data::default();
    let res = std::fs::read(dir.join("Roulette_C.bytes"))
        .map_err(|e| e.to_string())
        .and_then(|b| read_groups(&b, &mut d))
        .and_then(|_| std::fs::read(dir.join("RoulettePrice_C.bytes")).map_err(|e| e.to_string()))
        .and_then(|b| read_prices(&b, &mut d));
    match res {
        Ok(()) => crate::detail!("item draws: {} groups, {} disks, {} prices", d.groups.len(), d.disks.len(), d.buttons.len()),
        Err(e) => {
            crate::detail!("item draws: not loaded ({e})");
            d = Data::default();
        }
    }
    let _ = DATA.set(d);
}

// ---------------------------------------------------------------------------------------------
// Save.

/// One group's draws in the save (`RouletteRec`).
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Rec {
    pub count: u32,
    /// presses of the single and the multi button (`discount_cnt1`, `discount_cnt2`), for price steps
    pub discount: [u32; 2],
    pub step: u32,
    pub disks: BTreeMap<u32, DiskRec>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DiskRec {
    /// slot id -> times drawn
    pub drawn: BTreeMap<u32, u32>,
    /// slot ids of the next draws, rolled ahead (Mystery Box)
    pub next: Vec<u32>,
}

/// Copies of a slot left, counting the ones already rolled ahead.
fn left(disk: &Disk, dr: &DiskRec, s: &Slot) -> u32 {
    if disk.repeat {
        return u32::MAX;
    }
    let queued = dr.next.iter().filter(|&&x| x == s.id).count() as u32;
    s.count.saturating_sub(dr.drawn.get(&s.id).copied().unwrap_or(0) + queued)
}

/// Picks one slot not yet spoken for. A slot that runs out keeps its weight per copy.
fn pick(disk: &Disk, dr: &DiskRec) -> Option<u32> {
    let w = |s: &Slot| -> u64 {
        let l = left(disk, dr, s);
        if disk.repeat {
            u64::from(s.weight)
        } else if s.count == 0 {
            0
        } else {
            u64::from(s.weight) * u64::from(l) / u64::from(s.count)
        }
    };
    let total: u64 = disk.slots.iter().map(w).sum();
    if total == 0 {
        return None;
    }
    let mut x = u64::from(roll(u32::try_from(total).unwrap_or(u32::MAX)));
    for s in &disk.slots {
        let ws = w(s);
        if x < ws {
            return Some(s.id);
        }
        x -= ws;
    }
    None
}

/// Rolls ahead until the box shows `SHOWN_BOXES` draws or the disk is spoken for.
fn fill(disk: &Disk, dr: &mut DiskRec) {
    while dr.next.len() < SHOWN_BOXES {
        match pick(disk, dr) {
            Some(id) => dr.next.push(id),
            None => break,
        }
    }
}

/// Draws left in a disk (rolled-ahead ones included); `u32::MAX` when it repeats.
fn remaining(disk: &Disk, dr: &DiskRec) -> u32 {
    if disk.repeat {
        return u32::MAX;
    }
    disk.slots.iter().map(|s| s.count.saturating_sub(dr.drawn.get(&s.id).copied().unwrap_or(0))).sum()
}

fn is_box(g: &Group) -> bool {
    g.kind == 2 || g.kind == 3
}

fn disk_pb(d: &Data, id: u32, dr: &DiskRec) -> gacha::roulette_rec::Disk {
    let kind_of = |sid: u32| {
        d.disks.get(&id).and_then(|k| k.slots.iter().find(|s| s.id == sid)).map_or(1, |s| s.kind)
    };
    gacha::roulette_rec::Disk {
        id,
        items: dr.drawn.iter().map(|(&id, &count)| gacha::roulette_rec::disk::Item { id, count }).collect(),
        blind_box_prize_kind: dr.next.iter().map(|&s| kind_of(s)).collect(),
    }
}

fn rec_pb(d: &Data, id: u32, r: &Rec) -> gacha::RouletteRec {
    gacha::RouletteRec {
        id,
        count: r.count,
        discount_cnt1: r.discount[0],
        discount_cnt2: r.discount[1],
        step_cnt: r.step,
        disks: r.disks.iter().map(|(&k, dr)| disk_pb(d, k, dr)).collect(),
    }
}

/// The records for `gacha/rec` (`GachaRecResponse.roulette_recs`).
pub fn recs(p: &Player) -> Vec<gacha::RouletteRec> {
    let d = data();
    p.roulette.iter().filter(|(id, _)| d.groups.contains_key(id)).map(|(&id, r)| rec_pb(d, id, r)).collect()
}

fn in_time(g: &Group, now: i64) -> bool {
    (g.start == 0 || g.start <= now) && (g.end == 0 || now < g.end)
}

fn bad(s: &str) -> Response {
    fail(StatusCode::BAD_REQUEST, s)
}

/// The price of `times` draws, and which button's press count moves (`GFunction.GetGachaPrice`):
/// a full multi press uses the multi button's price group, anything else the single price per draw.
fn price(d: &Data, group: u32, r: &Rec, times: u32) -> Result<(Button, u32, usize), Response> {
    let bt = d.buttons.get(&group).ok_or_else(|| bad("this draw has no price"))?;
    // the price of press `n` in price group `pg`; a group with no step for it has no price, and
    // the draw is refused rather than given free
    let at = |pg: u32, n: u32| -> Result<u32, Response> {
        let mut n = n;
        for s in d.price_steps.get(&pg).map(Vec::as_slice).unwrap_or(&[]) {
            if s.count == 0 || n < s.count {
                return Ok(s.price);
            }
            n -= s.count;
        }
        Err(bad("this draw has no price"))
    };
    if bt[1].count > 1 && times == bt[1].count && bt[1].price_group != 0 {
        return Ok((bt[1], at(bt[1].price_group, r.discount[1])?, 1));
    }
    let mut total = 0u32;
    for i in 0..times {
        total = total.saturating_add(at(bt[0].price_group, r.discount[0] + i)?);
    }
    Ok((bt[0], total, 0))
}

/// Step rewards for one draw (GachaStep_C, as for contracts).
fn step_prize(p: &mut Player, step_id: u32, step: &mut u32) -> Option<gacha::StepPrize> {
    let Some(st) = crate::tables::get().and_then(|t| t.steps.get(&step_id)).filter(|s| !s.tiers.is_empty()) else {
        println!("item draw step {step_id} is not in the tables; step bar not moved");
        return None;
    };
    *step += 1;
    let out = st.tiers.iter().find(|t| t.count == *step).map(|tier| {
        let prize: Vec<model::Prize> = tier
            .rewards
            .iter()
            .map(|r| model::Prize { kind: r.kind, rarity: r.rarity, pra1: r.pra1, pra2: r.pra2 })
            .collect();
        for pr in &prize {
            p.give(pr);
        }
        gacha::StepPrize { count: tier.count, prize }
    });
    if st.looped && *step >= st.tiers.last().map_or(0, |t| t.count) {
        *step = 0;
    }
    out
}

/// Draws `req.times` from one disk and pays for them. Used by the handler and the tests.
pub fn spin(p: &mut Player, req: &gacha::RouletteRequest, now: i64) -> Result<gacha::RouletteResponse, Response> {
    spin_in(data(), p, req, now)
}

fn spin_in(d: &Data, p: &mut Player, req: &gacha::RouletteRequest, now: i64) -> Result<gacha::RouletteResponse, Response> {
    let g = d.groups.get(&req.id).ok_or_else(|| bad("no such draw"))?;
    if !in_time(g, now) {
        return Err(bad("this draw has ended"));
    }
    let disk_id = if req.disk_id == 0 { g.start_pool } else { req.disk_id };
    if disk_id < g.start_pool || disk_id > g.end_pool {
        return Err(bad("that box is not part of this draw"));
    }
    let disk = d.disks.get(&disk_id).ok_or_else(|| bad("no such box"))?;
    if req.times == 0 || req.times > MAX_TIMES {
        return Err(bad("draw 1 to 10 at a time"));
    }
    if req.free {
        return Err(bad("there is no free draw right now"));
    }
    let mut rec = p.roulette.get(&req.id).cloned().unwrap_or_default();
    let dr = rec.disks.entry(disk_id).or_default();
    if req.times > remaining(disk, dr) {
        return Err(bad("the box does not hold that many prizes"));
    }

    // cost: checked before anything is drawn; only keys (an item) are taken
    let (button, cost, pressed) = price(d, req.id, &rec, req.times)?;
    if button.use_kind != PAY_ITEM {
        return Err(bad("this draw's payment is not available"));
    }
    if p.items.get(&button.use_pra).copied().unwrap_or(0) < cost {
        return Err(bad("not enough keys"));
    }

    // draws: every box is rolled (the rolled-ahead ones first) on the copy of the record before
    // anything is taken, so a draw that cannot be made is refused with nothing taken
    let mut slots = vec![];
    for _ in 0..req.times {
        let dr = rec.disks.entry(disk_id).or_default();
        let sid = if dr.next.is_empty() { pick(disk, dr) } else { Some(dr.next.remove(0)) };
        let s = sid.and_then(|sid| disk.slots.iter().find(|s| s.id == sid).copied());
        let Some(s) = s else { return Err(bad("the box cannot give that many prizes")) };
        *dr.drawn.entry(s.id).or_default() += 1;
        slots.push(s);
    }

    // pay, then give
    if cost > 0 {
        let have = p.items.entry(button.use_pra).or_default();
        *have -= cost;
    }
    if pressed == 1 {
        rec.discount[1] += 1;
    } else {
        rec.discount[0] += req.times;
    }
    let mut result_id = vec![];
    let mut step_prizes = vec![];
    for s in &slots {
        let r = s.reward;
        // a prize already held at its most converts inside Player::give
        p.give(&model::Prize { kind: r.kind, rarity: r.rarity, pra1: r.pra1, pra2: r.pra2 });
        result_id.push(s.id);
        rec.count += 1;
        if g.step != 0 {
            step_prizes.extend(step_prize(p, g.step, &mut rec.step));
        }
    }
    // the key count after prizes and step prizes, which may be keys themselves
    let items = if cost > 0 {
        vec![gacha::roulette_response::Item { id: button.use_pra, count: p.items.get(&button.use_pra).copied().unwrap_or(0) }]
    } else {
        vec![]
    };
    // the client does not ask for new boxes after a draw, so the reply carries them
    if is_box(g) {
        fill(disk, rec.disks.entry(disk_id).or_default());
    }
    let out = rec_pb(d, req.id, &rec);
    p.roulette.insert(req.id, rec);
    Ok(gacha::RouletteResponse {
        rec: Some(out),
        result_id,
        items,
        step_prizes,
        free_gacha: None,
        gamept_free: p.gamept_free,
        gamept_paid: p.gamept_paid,
    })
}

/// The next boxes of a Mystery Box group, rolled ahead when none are.
pub fn blind_box(p: &mut Player, id: u32, now: i64) -> Result<gacha::roulette_rec::Disk, Response> {
    let d = data();
    let g = d.groups.get(&id).ok_or_else(|| bad("no such box"))?;
    if !is_box(g) || !in_time(g, now) {
        return Err(bad("this box is closed"));
    }
    let disk_id = g.start_pool;
    let disk = d.disks.get(&disk_id).ok_or_else(|| bad("no such box"))?;
    let dr = p.roulette.entry(id).or_default().disks.entry(disk_id).or_default();
    fill(disk, dr);
    Ok(disk_pb(d, disk_id, dr))
}

/// `POST gs/gacha/roulette`, `RouletteRequest{id, disk_id, times, free}` -> `RouletteResponse`.
pub async fn roulette(
    State(acc): State<Accounts>,
    State(players): State<Players>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: gacha::RouletteRequest = decode(&headers, &body)?;
    players.with(id, |p| spin(p, &req, api::now())).map(|r| ok(&r))
}

/// `POST gs/gacha/blindbox`, `GetBlindBoxRequest{id}` -> `GetBlindBoxResponse{disk}`.
pub async fn blindbox(
    State(acc): State<Accounts>,
    State(players): State<Players>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: gacha::GetBlindBoxRequest = decode(&headers, &body)?;
    let disk = players.with(id, |p| blind_box(p, req.id, api::now()))?;
    Ok(ok(&gacha::GetBlindBoxResponse { disk: Some(disk) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(v: &mut Vec<u8>, n: u32, bytes: usize) {
        v.extend_from_slice(&n.to_le_bytes()[..bytes]);
    }

    /// A normal box (group 10, repeating disk 10) and a special box (group 20, two single copies).
    fn tables() -> Data {
        let mut b = vec![];
        put(&mut b, 2, 4);
        for (id, kind, step) in [(10, 2, 0), (20, 3, 0)] {
            put(&mut b, id, 2);
            put(&mut b, kind, 1);
            put(&mut b, 0, 2);
            put(&mut b, step, 2);
            b.extend([0u8; 16]);
            b.extend([0u8; 20]); // no dates
            put(&mut b, id, 2);
            put(&mut b, id, 2);
        }
        for (id, repeat, slots) in [
            (10u32, 1u32, vec![(1u32, 2u32, 35403u32, 1u32, 1u32, 5000u32), (2, 1, 20001, 1, 1, 95000)]),
            (20, 0, vec![(1, 3, 2149, 1, 1, 20000), (2, 3, 2150, 1, 1, 20000)]),
        ] {
            put(&mut b, 1, 4);
            put(&mut b, id, 2);
            put(&mut b, 0, 1);
            put(&mut b, repeat, 1);
            put(&mut b, 0, 2);
            put(&mut b, slots.len() as u32, 4);
            for (sid, kind, item, n, count, weight) in slots {
                put(&mut b, sid, 2);
                put(&mut b, kind, 1);
                put(&mut b, 4, 1);
                put(&mut b, 5, 1);
                put(&mut b, item, 4);
                put(&mut b, n, 4);
                put(&mut b, count, 1);
                put(&mut b, weight, 4);
            }
        }
        let mut pr = vec![];
        put(&mut pr, 2, 4);
        for (id, key, multi) in [(10u32, 52049u32, 10u32), (20, 52050, 0)] {
            put(&mut pr, id, 2);
            put(&mut pr, 0, 2);
            for (count, pg) in [(1, 1003), (multi, if multi > 0 { 1004 } else { 0 })] {
                put(&mut pr, count, 1);
                put(&mut pr, pg, 2);
                put(&mut pr, if count > 0 { 4 } else { 0 }, 1);
                put(&mut pr, if count > 0 { key } else { 0 }, 4);
                put(&mut pr, 0, 2);
            }
            pr.extend([0u8; 5]);
        }
        put(&mut pr, 2, 4);
        for (pg, price) in [(1003, 1), (1004, 10)] {
            put(&mut pr, pg, 2);
            put(&mut pr, 1, 1);
            put(&mut pr, 0, 2);
            put(&mut pr, 0, 2);
            put(&mut pr, price, 2);
        }
        let mut d = Data::default();
        read_groups(&b, &mut d).unwrap();
        read_prices(&pr, &mut d).unwrap();
        d
    }

    /// Draws that cannot be made, or have no price, take nothing.
    #[test]
    fn refused_draws_take_nothing() {
        let mut d = tables();
        let req = gacha::RouletteRequest { id: 20, disk_id: 20, times: 1, free: false };
        let mut p = Player::default();
        p.items.insert(52050, 5);
        // every slot left weighs nothing: refused, keys and record untouched
        for s in &mut d.disks.get_mut(&20).unwrap().slots {
            s.weight = 0;
        }
        assert!(spin_in(&d, &mut p, &req, 0).is_err());
        assert_eq!(p.items[&52050], 5);
        assert!(p.roulette.is_empty());
        // a price group with no steps: refused, not free
        let mut d = tables();
        d.price_steps.remove(&1003);
        assert!(spin_in(&d, &mut p, &req, 0).is_err());
        assert_eq!(p.items[&52050], 5);
        assert!(p.items.get(&2149).is_none());
        // with the tables whole it draws and pays
        let d = tables();
        assert!(spin_in(&d, &mut p, &req, 0).is_ok());
        assert_eq!(p.items[&52050], 4);
    }

    #[test]
    fn price_steps_are_read_in_step_order() {
        let mut pr = vec![];
        put(&mut pr, 0, 4);
        put(&mut pr, 2, 4);
        for (step, count, price) in [(2u32, 0u32, 7u32), (1, 3, 1)] {
            put(&mut pr, 1003, 2);
            put(&mut pr, step, 1);
            put(&mut pr, 0, 2);
            put(&mut pr, count, 2);
            put(&mut pr, price, 2);
        }
        let mut d = Data::default();
        read_prices(&pr, &mut d).unwrap();
        let v: Vec<(u32, u32)> = d.price_steps[&1003].iter().map(|s| (s.step, s.price)).collect();
        assert_eq!(v, vec![(1, 1), (2, 7)]);
    }

    #[test]
    fn reads_and_spins() {
        let _ = DATA.set(tables());
        let d = data();
        assert_eq!(d.groups[&10].kind, 2);
        assert_eq!(d.disks[&20].slots.len(), 2);
        assert_eq!(d.buttons[&10][1].count, 10);

        let mut p = Player::default();
        // a closed box rolls ten kinds ahead
        let disk = blind_box(&mut p, 10, 0).unwrap();
        assert_eq!(disk.blind_box_prize_kind.len(), SHOWN_BOXES);
        let first = p.roulette[&10].disks[&10].next[0];

        // no keys
        let req = gacha::RouletteRequest { id: 10, disk_id: 10, times: 1, free: false };
        assert!(spin(&mut p, &req, 0).is_err());

        // one draw pays one key and gives the first shown box
        p.items.insert(52049, 11);
        let res = spin(&mut p, &req, 0).unwrap();
        assert_eq!(res.result_id, vec![first]);
        assert_eq!(res.items[0].count, 10);
        let rec = res.rec.unwrap();
        assert_eq!((rec.count, rec.discount_cnt1), (1, 1));
        assert_eq!(rec.disks[0].blind_box_prize_kind.len(), SHOWN_BOXES);
        let item = if first == 1 { 35403 } else { 20001 };
        assert_eq!(p.items[&item], 1);

        // ten at once uses the multi price
        let ten = gacha::RouletteRequest { times: 10, ..req };
        let res = spin(&mut p, &ten, 0).unwrap();
        assert_eq!((res.result_id.len(), res.items[0].count), (10, 0));
        assert_eq!(res.rec.unwrap().discount_cnt2, 1);

        // the special box runs out
        p.items.insert(52050, 5);
        let sp = gacha::RouletteRequest { id: 20, disk_id: 20, times: 1, free: false };
        let a = spin(&mut p, &sp, 0).unwrap();
        assert_eq!(a.rec.as_ref().unwrap().disks[0].blind_box_prize_kind, vec![3]);
        let b = spin(&mut p, &sp, 0).unwrap();
        assert_ne!(a.result_id, b.result_id);
        assert!(b.rec.unwrap().disks[0].blind_box_prize_kind.is_empty());
        assert!(spin(&mut p, &sp, 0).is_err());
        assert_eq!(p.items[&52050], 3);
        assert_eq!(recs(&p).len(), 2);
    }
}
