//! The Workshop (specs/workshop.md): timed crafting slots, instant conversions and delivery
//! orders, all from Alchemy_C. Recipe materials are not taken; delivering an order takes the item
//! it asks for (house rule, 2026-12-17). Both are kept full at login (as the shop's currencies
//! are) so the client's own count checks pass.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::HeaderMap;
use serde::{Deserialize, Serialize};

use crate::accounts::Accounts;
use crate::api::{self, decode, ok};
use crate::pb::{alchemy, model};
use crate::player::{Player, Players, Reply, player_id};
use crate::tables::{Rd, Reward};

/// How many delivery orders are offered at once, and how often they are refilled.
const ORDERS: usize = 4;
const ORDER_REFRESH_SECS: i64 = 6 * 3600;

pub struct Recipe {
    pub product: u32,
    /// seconds per unit; 0 for the instant conversions
    pub time: u32,
    pub materials: Vec<Reward>,
}

#[derive(Clone, Copy)]
pub struct Order {
    pub need: Reward,
    pub reward: Reward,
}

pub struct Workshop {
    pub recipes: BTreeMap<u32, Recipe>,
    pub orders: BTreeMap<u32, Order>,
}

static WORKSHOP: OnceLock<Option<Workshop>> = OnceLock::new();

pub fn get() -> Option<&'static Workshop> {
    WORKSHOP.get().and_then(Option::as_ref)
}

pub fn load(dir: &Path) {
    let w = match read(dir) {
        Ok(w) => {
            crate::detail!("workshop: {} recipes, {} orders", w.recipes.len(), w.orders.len());
            Some(w)
        }
        Err(e) => {
            crate::detail!("workshop: not loaded from {} ({e})", dir.display());
            None
        }
    };
    let _ = WORKSHOP.set(w);
}

pub fn reward(r: &mut Rd) -> Result<Reward, String> {
    Ok(Reward { kind: r.u8()?, rarity: r.u8()?, pra1: r.u32()?, pra2: r.u32()? })
}

/// Alchemy_C (`GData.LoadAlchemyData`): recipes of 40 bytes (alchemy id, item id, time, type,
/// group, sort, level, 3 materials), then orders of 22 bytes (id, need, reward).
fn read(dir: &Path) -> Result<Workshop, String> {
    let b = std::fs::read(dir.join("Alchemy_C.bytes")).map_err(|e| format!("Alchemy_C: {e}"))?;
    let mut r = Rd { b: &b, p: 0 };
    let mut recipes = BTreeMap::new();
    for _ in 0..r.i32()? {
        let id = r.u16()?;
        let product = r.u16()?;
        let time = r.u16()?;
        r.take(4)?;
        let mut materials = vec![];
        for _ in 0..3 {
            let m = reward(&mut r)?;
            if m.kind != 0 {
                materials.push(m);
            }
        }
        recipes.insert(id, Recipe { product, time, materials });
    }
    let mut orders = BTreeMap::new();
    for _ in 0..r.i32()? {
        let id = r.u16()?;
        orders.insert(id, Order { need: reward(&mut r)?, reward: reward(&mut r)? });
    }
    Ok(Workshop { recipes, orders })
}

/// Every item a recipe or an order asks for, for `shop::top_up`.
pub fn materials() -> BTreeSet<u32> {
    let Some(w) = get() else { return BTreeSet::new() };
    let recipes = w.recipes.values().flat_map(|r| r.materials.iter());
    let orders = w.orders.values().map(|o| &o.need);
    recipes.chain(orders).filter(|m| m.kind == 4).map(|m| m.pra1).collect()
}

// ---------------------------------------------------------------------------------------------
// Saved state

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Mix {
    pub id: u32,
    pub idx: u32,
    pub target: u32,
    pub received: u32,
    pub start: i64,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    pub mixes: Vec<Mix>,
    /// (order id, serial)
    pub orders: Vec<(u32, i64)>,
    pub order_sn: i64,
    /// when the offered orders are next refilled
    pub order_refresh: i64,
}

fn unit_secs(id: u32) -> i64 {
    get().and_then(|w| w.recipes.get(&id)).map_or(0, |r| i64::from(r.time))
}

fn completed(m: &Mix, now: i64) -> u32 {
    match unit_secs(m.id) {
        0 => m.target,
        t => (((now - m.start) / t).max(0) as u32).min(m.target),
    }
}

fn to_pb(m: &Mix, now: i64) -> alchemy::AlchemyMix {
    alchemy::AlchemyMix {
        id: m.id,
        idx: m.idx,
        target_num: m.target,
        completed: completed(m, now),
        received: m.received,
        complete_unix: m.start + unit_secs(m.id) * i64::from(m.target),
    }
}

fn product(id: u32) -> Option<u32> {
    get().and_then(|w| w.recipes.get(&id)).map(|r| r.product)
}

fn counts(p: &Player, ids: impl IntoIterator<Item = u32>) -> Vec<model::Item> {
    let ids: BTreeSet<u32> = ids.into_iter().collect();
    ids.into_iter()
        .map(|id| model::Item { id, qty: p.items.get(&id).copied().unwrap_or(0), exp_unix: 0 })
        .collect()
}

fn add_item(p: &mut Player, id: u32, n: u32) {
    let v = p.items.entry(id).or_default();
    *v = v.saturating_add(n).min(crate::shop::FULL as u32);
}

/// Refills the offered orders up to `ORDERS` when they are due, picking order ids at random.
pub fn refill(s: &mut Saved, now: i64) {
    s.orders.truncate(ORDERS);
    let Some(w) = get() else { return };
    if now < s.order_refresh && !s.orders.is_empty() {
        return;
    }
    let ids: Vec<u32> = w.orders.keys().copied().collect();
    while s.orders.len() < ORDERS && !ids.is_empty() {
        s.order_sn += 1;
        let id = ids[crate::gacha::roll(ids.len() as u32) as usize];
        s.orders.push((id, s.order_sn));
    }
    s.order_refresh = now + ORDER_REFRESH_SECS;
}

/// Collects the finished units of slot `idx`; frees the slot once everything is collected.
/// Returns the product id given, if any.
fn collect(p: &mut Player, idx: u32, now: i64) -> Option<u32> {
    let i = p.workshop.mixes.iter().position(|m| m.idx == idx)?;
    let m = p.workshop.mixes[i].clone();
    let done = completed(&m, now);
    let item = product(m.id)?;
    add_item(p, item, done - m.received);
    if done >= m.target {
        p.workshop.mixes.remove(i);
    } else {
        p.workshop.mixes[i].received = done;
    }
    Some(item)
}

// ---------------------------------------------------------------------------------------------
// Handlers

/// `GET gs/alchemy/` -> `GetAlchemy`.
pub async fn info(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    let now = api::now();
    let res = players.with(id, |p| {
        refill(&mut p.workshop, now);
        state(p, now)
    });
    Ok(ok(&res))
}

/// The Workshop as `GetAlchemy`, also sent at login.
pub fn state(p: &Player, now: i64) -> alchemy::GetAlchemy {
    alchemy::GetAlchemy {
        mixs: p.workshop.mixes.iter().map(|m| to_pb(m, now)).collect(),
        orders: p.workshop.orders.iter().map(|&(id, sn)| alchemy::AlchemyOrder { id, sn }).collect(),
        order_complete_unix: p.workshop.order_refresh,
    }
}

/// `POST gs/alchemy/mix`, `NewAlchemyMixRequest{id, idx, target_num}` -> `NewAlchemyMixResponse`.
pub async fn mix(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: alchemy::NewAlchemyMixRequest = decode(&headers, &body)?;
    let now = api::now();
    let res = players.with(id, |p| {
        p.workshop.mixes.retain(|m| m.idx != req.idx);
        let m = Mix { id: req.id, idx: req.idx, target: req.target_num.max(1), received: 0, start: now };
        let out = to_pb(&m, now);
        p.workshop.mixes.push(m);
        alchemy::NewAlchemyMixResponse { mix: Some(out), items: vec![] }
    });
    Ok(ok(&res))
}

/// `POST gs/alchemy/mix_update`, `UpdateAlchemyMixNumRequest{id, idx, num}`: changes how many
/// units a running slot makes.
pub async fn update(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: alchemy::UpdateAlchemyMixNumRequest = decode(&headers, &body)?;
    let now = api::now();
    let res = players.with(id, |p| {
        let m = p.workshop.mixes.iter_mut().find(|m| m.idx == req.idx);
        let mix = m.map(|m| {
            m.target = req.num.max(m.received).max(1);
            to_pb(m, now)
        });
        alchemy::UpdateAlchemyMixNumResponse { mix, items: vec![] }
    });
    Ok(ok(&res))
}

/// `POST gs/alchemy/mix_cancel`, `CancelAlchemyMixRequest{id, idx}`: gives what is finished and
/// frees the slot.
pub async fn cancel(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: alchemy::CancelAlchemyMixRequest = decode(&headers, &body)?;
    let now = api::now();
    let res = players.with(id, |p| {
        let mut changed = vec![];
        if let Some(m) = p.workshop.mixes.iter().find(|m| m.idx == req.idx).cloned() {
            let done = completed(&m, now);
            if let Some(item) = product(m.id) {
                add_item(p, item, done - m.received);
                changed.push(item);
            }
            p.workshop.mixes.retain(|x| x.idx != req.idx);
        }
        alchemy::CancelAlchemyMixResponse { items: counts(p, changed) }
    });
    Ok(ok(&res))
}

/// `POST gs/alchemy/mix_rcv`, `ReceiveAlchemyMixRequest{infos}` -> `ReceiveAlchemyMixResponse`.
pub async fn receive(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: alchemy::ReceiveAlchemyMixRequest = decode(&headers, &body)?;
    let now = api::now();
    let res = players.with(id, |p| {
        let changed: Vec<u32> = req.infos.iter().filter_map(|i| collect(p, i.idx, now)).collect();
        let asked: BTreeSet<u32> = req.infos.iter().map(|i| i.idx).collect();
        alchemy::ReceiveAlchemyMixResponse {
            mixs: p.workshop.mixes.iter().filter(|m| asked.contains(&m.idx)).map(|m| to_pb(m, now)).collect(),
            items: counts(p, changed),
        }
    });
    Ok(ok(&res))
}

/// `POST gs/alchemy/mix_auto`, `AutoAlchemyMixRequest{mixs}`: instant conversions.
pub async fn auto(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: alchemy::AutoAlchemyMixRequest = decode(&headers, &body)?;
    let res = players.with(id, |p| {
        let mut changed = vec![];
        for m in &req.mixs {
            if let Some(item) = product(m.id) {
                add_item(p, item, m.num);
                changed.push(item);
            }
        }
        alchemy::AutoAlchemyMixResponse { items: counts(p, changed) }
    });
    Ok(ok(&res))
}

/// `POST gs/alchemy/order`, `AlchemyOrderRequest{orders}`: delivers orders for their rewards.
pub async fn order(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: alchemy::AlchemyOrderRequest = decode(&headers, &body)?;
    let res = players.with(id, |p| {
        let picked: Vec<(u32, i64)> = req.orders.iter().map(|o| (o.id, o.sn)).collect();
        let w = get();
        let (prizes, done, needs) = deliver(p, &picked, |id| w.and_then(|w| w.orders.get(&id)).copied());
        alchemy::AlchemyOrderResponse { prizes, completed_sn: done, items: counts(p, needs) }
    });
    Ok(ok(&res))
}

/// Delivers the offered orders among `picked` (order id, serial): each takes the item it asks for
/// (an order whose item is short is skipped) and pays its reward. Returns the prizes, the
/// delivered serials and the item ids whose counts changed.
fn deliver(p: &mut Player, picked: &[(u32, i64)], order_of: impl Fn(u32) -> Option<Order>) -> (Vec<model::Prize>, Vec<i64>, Vec<u32>) {
    let (mut prizes, mut done, mut needs) = (vec![], vec![], vec![]);
    for &(id, sn) in picked {
        if !p.workshop.orders.contains(&(id, sn)) {
            continue;
        }
        let Some(o) = order_of(id) else { continue };
        if o.need.kind == 4 {
            let have = p.items.entry(o.need.pra1).or_default();
            if *have < o.need.pra2 {
                println!("alchemy/order: order {id} needs {} of item {}, has {}", o.need.pra2, o.need.pra1, *have);
                continue;
            }
            *have -= o.need.pra2;
            needs.push(o.need.pra1);
        }
        let z = crate::shop::prize(&o.reward, 1);
        p.give(&z);
        prizes.push(z);
        done.push(sn);
    }
    p.workshop.orders.retain(|(_, sn)| !done.contains(sn));
    (prizes, done, needs)
}

/// `POST gs/alchemy/order_del`, `AlchemyDeleteOrderRequest{orders}`.
pub async fn delete_order(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: alchemy::AlchemyDeleteOrderRequest = decode(&headers, &body)?;
    let res = players.with(id, |p| {
        let sns: Vec<i64> = req.orders.iter().map(|o| o.sn).collect();
        p.workshop.orders.retain(|(_, sn)| !sns.contains(sn));
        alchemy::AlchemyDeleteOrderResponse { deleted_sn: sns }
    });
    Ok(ok(&res))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instant_recipes_finish_at_once_and_free_the_slot() {
        // without tables a recipe has no unit time, so it is complete at once, but has no product
        let mut p = Player::default();
        p.workshop.mixes.push(Mix { id: 1, idx: 0, target: 3, received: 0, start: 100 });
        assert_eq!(completed(&p.workshop.mixes[0], 100), 3);
        assert_eq!(to_pb(&p.workshop.mixes[0], 100).complete_unix, 100);
        assert!(collect(&mut p, 0, 100).is_none());
    }

    #[test]
    fn delivering_an_order_takes_its_item() {
        use crate::tables::Reward;
        let order = Order { need: Reward { kind: 4, rarity: 0, pra1: 31001, pra2: 3 }, reward: Reward { kind: 1, rarity: 0, pra1: 0, pra2: 500 } };
        let mut p = Player::default();
        p.workshop.orders = vec![(9, 1), (9, 2)];
        p.items.insert(31001, 4);
        let money = p.money;
        let (prizes, done, needs) = deliver(&mut p, &[(9, 1), (9, 2), (9, 7)], |_| Some(order));
        // the first takes 3 of the 4; the second is short and stays offered; serial 7 is not offered
        assert_eq!((done, needs, prizes.len()), (vec![1], vec![31001], 1));
        assert_eq!(p.items[&31001], 1);
        assert_eq!(p.money, money + 500);
        assert_eq!(p.workshop.orders, vec![(9, 2)]);
    }

    #[test]
    fn counts_report_totals() {
        let mut p = Player::default();
        add_item(&mut p, 7, 5);
        add_item(&mut p, 7, 5);
        let c = counts(&p, [7, 8]);
        assert_eq!(c.iter().map(|i| (i.id, i.qty)).collect::<Vec<_>>(), vec![(7, 10), (8, 0)]);
    }
}
