//! Using items from Storage (specs/social.md section 5): energy potions, Intimacy vials and bags.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};

use crate::accounts::Accounts;
use crate::api::{decode, fail, ok};
use crate::pb::{model, save};
use crate::player::{Player, Players, Reply, player_id};
use crate::tables::Rd;

/// An Item_C row, the parts the server needs.
pub struct ItemRow {
    /// `itemtype`: 1 energy potion, 21 Intimacy vial, 91 bag, ...
    pub kind: u32,
    /// energy or Intimacy points, or the Luckybag_C id
    pub parm1: u32,
}

/// A Luckybag_C bag.
pub struct Bag {
    /// 4 = pick one; anything else gives every entry
    pub kind: u32,
    pub rewards: Vec<model::Prize>,
}

static ITEMS: OnceLock<BTreeMap<u32, ItemRow>> = OnceLock::new();
static BAGS: OnceLock<BTreeMap<u32, Bag>> = OnceLock::new();

fn items() -> &'static BTreeMap<u32, ItemRow> {
    ITEMS.get_or_init(BTreeMap::new)
}

fn bags() -> &'static BTreeMap<u32, Bag> {
    BAGS.get_or_init(BTreeMap::new)
}

/// Item_C (`GData.LoadItemData`): i32 count, then 40-byte rows: u16 id, u16 picture, u8 rarity,
/// u8 item type, u16 parm1, u16 parm2, u16 type id, u8 time type, u32 time, u16 max, u8 show
/// owned, 5 x (u16, u16) "go to" links.
fn read_items(b: &[u8]) -> Result<BTreeMap<u32, ItemRow>, String> {
    let mut r = Rd { b, p: 0 };
    let mut out = BTreeMap::new();
    for _ in 0..r.i32()? {
        let id = r.u16()?;
        r.take(3)?;
        let kind = r.u8()?;
        let parm1 = r.u16()?;
        r.take(40 - 8)?;
        out.insert(id, ItemRow { kind, parm1 });
    }
    Ok(out)
}

/// Luckybag_C (`GData.LoadLuckybagData`), until the data ends: i32, u16 bag id, u8 bag kind, u16
/// text id, string banner, u16 icon, i32 count, then per entry an item (u8 kind, u8 rarity, i32
/// pra1, i32 pra2) and a u8.
fn read_bags(b: &[u8]) -> Result<BTreeMap<u32, Bag>, String> {
    let mut r = Rd { b, p: 0 };
    let mut out = BTreeMap::new();
    while r.p < b.len() {
        r.i32()?;
        let id = r.u16()?;
        let kind = r.u8()?;
        r.u16()?;
        r.string()?;
        r.u16()?;
        let mut rewards = Vec::new();
        for _ in 0..r.i32()? {
            let (kind, rarity, pra1, pra2) = (r.u8()?, r.u8()?, r.i32()? as u32, r.i32()? as u32);
            r.u8()?;
            rewards.push(model::Prize { kind, rarity, pra1, pra2 });
        }
        out.insert(id, Bag { kind, rewards });
    }
    Ok(out)
}

pub fn load(dir: &Path) {
    let load = |name: &str| std::fs::read(dir.join(format!("{name}.bytes"))).map_err(|e| e.to_string());
    let items = load("Item_C").and_then(|b| read_items(&b)).unwrap_or_else(|e| {
        crate::detail!("items: not loaded ({e})");
        BTreeMap::new()
    });
    let bags = load("Luckybag_C").and_then(|b| read_bags(&b)).unwrap_or_else(|e| {
        crate::detail!("lucky bags: not loaded ({e})");
        BTreeMap::new()
    });
    crate::detail!("items: {} items, {} bags", items.len(), bags.len());
    let _ = ITEMS.set(items);
    let _ = BAGS.set(bags);
}

/// Uses `count` of an item: takes them from Storage and gives what they hold. A pick-one bag needs
/// `choice`, one of its entries. Returns the prizes given.
fn use_item(p: &mut Player, id: u32, count: u32, choice: Option<&model::Prize>) -> Result<Vec<model::Prize>, &'static str> {
    let row = items().get(&id).ok_or("no such item")?;
    if count == 0 || p.items.get(&id).copied().unwrap_or(0) < count {
        return Err("not enough items");
    }
    let mut prizes = Vec::new();
    match row.kind {
        1 => p.now_energy = p.now_energy.saturating_add(row.parm1.saturating_mul(count)),
        21 => p.now_femdom = p.now_femdom.saturating_add(row.parm1.saturating_mul(count)),
        91 => {
            let bag = bags().get(&row.parm1).ok_or("no such bag")?;
            let picked: Vec<&model::Prize> = if bag.kind == 4 {
                let c = choice.ok_or("pick one")?;
                vec![bag.rewards.iter().find(|z| z.kind == c.kind && z.pra1 == c.pra1).ok_or("not in this bag")?]
            } else {
                bag.rewards.iter().collect()
            };
            for z in picked {
                let prize = model::Prize { pra2: z.pra2.saturating_mul(count), ..*z };
                prizes.push(prize);
            }
        }
        k => {
            println!("game/use_item: item {id} has type {k}, which is not handled");
            return Err("this item can't be used here");
        }
    }
    *p.items.entry(id).or_default() -= count;
    for z in &prizes {
        p.give(z);
    }
    Ok(prizes)
}

/// `POST gs/game/use_item`, `UseItemRequest{item{id, qty, exp_unix}, lucky_bag_prize}` ->
/// `UseItemResponse{item, lucky_bag_prizes}`: `qty` is how many to use; the reply's `item` is the
/// stack left.
pub async fn use_handler(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: save::UseItemRequest = decode(&headers, &body)?;
    let item = req.item.unwrap_or_default();
    println!("game/use_item: item {} x{} choice {:?}", item.id, item.qty, req.lucky_bag_prize.as_ref().map(|z| (z.kind, z.pra1)));
    players.with(id, |p| {
        let prizes = use_item(p, item.id, item.qty, req.lucky_bag_prize.as_ref())
            .map_err(|e| fail(StatusCode::BAD_REQUEST, e))?;
        let left = model::Item { id: item.id, qty: p.items.get(&item.id).copied().unwrap_or(0), exp_unix: item.exp_unix };
        Ok(ok(&save::UseItemResponse { item: Some(left), lucky_bag_prizes: prizes }))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn potions_and_bags() {
        let _ = ITEMS.set(BTreeMap::from([
            (25001, ItemRow { kind: 1, parm1: 10 }),
            (27003, ItemRow { kind: 91, parm1: 60015 }),
            (26001, ItemRow { kind: 91, parm1: 105 }),
        ]));
        let z = |kind, pra1, pra2| model::Prize { kind, rarity: 4, pra1, pra2 };
        let _ = BAGS.set(BTreeMap::from([
            (60015, Bag { kind: 4, rewards: vec![z(4, 30003, 5), z(4, 30006, 5)] }),
            (105, Bag { kind: 1, rewards: vec![z(1, 0, 100), z(4, 21002, 20)] }),
        ]));
        let mut p = Player::default();
        p.items.extend([(25001, 3), (27003, 1), (26001, 2)]);
        use_item(&mut p, 25001, 2, None).unwrap();
        assert_eq!((p.now_energy, p.items[&25001]), (20, 1));
        assert!(use_item(&mut p, 27003, 1, None).is_err());
        let got = use_item(&mut p, 27003, 1, Some(&z(4, 30006, 5))).unwrap();
        assert_eq!((got[0].pra1, p.items[&30006], p.items[&27003]), (30006, 5, 0));
        let got = use_item(&mut p, 26001, 2, None).unwrap();
        assert_eq!((got.len(), p.items[&21002]), (2, 40));
        assert!(use_item(&mut p, 26001, 1, None).is_err());
    }
}
