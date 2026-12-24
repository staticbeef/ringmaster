//! Prizes over their maximum (specs/contracts.md section 11). Every client adder ends in
//! `GFunction.ChangeReward`: when CommonRewardChange lists a prize and held + added goes over its
//! most, each copy over turns into the listed reward. `Player::give` gives through here, so every
//! reward path converts the way the client shows it ("MAX").

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use crate::pb::model;
use crate::player::Player;
use crate::tables::{Rd, Reward};

static TABLE: OnceLock<BTreeMap<String, Reward>> = OnceLock::new();

/// The loaded table, or an empty one before `load` (reading does not fix it, so tests can set it).
fn table() -> &'static BTreeMap<String, Reward> {
    static EMPTY: OnceLock<BTreeMap<String, Reward>> = OnceLock::new();
    TABLE.get().unwrap_or_else(|| EMPTY.get_or_init(BTreeMap::new))
}

/// CommonRewardChange (`GData.LoadCommonRewardChangeData`): i32 count, then pairs of rewards
/// (u8 kind, u8 rarity, u32 pra1, u32 pra2): the prize and what one copy over its maximum turns
/// into. The first row of a key wins, as in the client.
fn read(b: &[u8]) -> Result<BTreeMap<String, Reward>, String> {
    let mut r = Rd { b, p: 0 };
    let mut m = BTreeMap::new();
    for _ in 0..r.i32()? {
        let mut rw = || -> Result<Reward, String> {
            Ok(Reward { kind: r.u8()?, rarity: r.u8()?, pra1: r.u32()?, pra2: r.u32()? })
        };
        let (from, to) = (rw()?, rw()?);
        m.entry(key(from.kind, from.pra1, from.pra2)).or_insert(to);
    }
    Ok(m)
}

pub fn load(dir: &Path) {
    let m = match std::fs::read(dir.join("CommonRewardChange.bytes")).map_err(|e| e.to_string()).and_then(|b| read(&b)) {
        Ok(m) => {
            crate::detail!("prize changes: {}", m.len());
            m
        }
        Err(e) => {
            crate::detail!("prize changes: not loaded ({e})");
            BTreeMap::new()
        }
    };
    let _ = TABLE.set(m);
}

/// `TCommItemData.Key`: "8_pra1_pra2" for Cabin items, "kind_pra1" for everything else.
fn key(kind: u32, pra1: u32, pra2: u32) -> String {
    if kind == 8 { format!("8_{pra1}_{pra2}") } else { format!("{kind}_{pra1}") }
}

/// Whether CommonRewardChange lists this prize (`GData.HasRewardChange`): the client then lets it
/// be collected even when it is held at its most, and converts it.
pub fn has(kind: u32, pra1: u32, pra2: u32) -> bool {
    let kind = if kind == 5 { 4 } else { kind };
    table().contains_key(&key(kind, pra1, pra2))
}

/// What the client counts as held of a prize, and its most (`GFunction.GetCommItemCount`,
/// `GetCommItemMaxCount`). `None` for kinds the server does not convert.
fn held(p: &Player, z: &model::Prize) -> Option<(u64, u64)> {
    match z.kind {
        4 => Some((u64::from(p.items.get(&z.pra1).copied().unwrap_or(0)), crate::mail::stack(z.pra1))),
        8 if z.pra1 != 0 => {
            Some((u64::from(p.house.items.get(&(z.pra1 * 100_000 + z.pra2)).copied().unwrap_or(0)), 1))
        }
        // every story item is owned from login (collection::story_items)
        14 => Some((u64::from(crate::collection::story_items().iter().any(|s| s.id == z.pra1)), 1)),
        _ => None,
    }
}

/// Gives a prize the way the client adds it: an item keeps what fits, a Cabin or story item stays
/// as it was, and each copy over the most becomes the listed reward (its count x copies over),
/// which stops at its own stack when it is an item (`GFunction.AddBag`). Returns the reward given
/// in its place, if any.
pub fn give(p: &mut Player, z: &model::Prize) -> Option<model::Prize> {
    // kind 5 goes through `AddBag` as an item, so it converts under the item's key
    if z.kind == 5 {
        return give(p, &model::Prize { kind: 4, ..z.clone() });
    }
    let to = table().get(&key(z.kind, z.pra1, z.pra2)).copied();
    let (Some(to), Some((have, max))) = (to, held(p, z)) else {
        p.give_as_is(z);
        return None;
    };
    let add = if z.kind == 8 { 1 } else { u64::from(z.pra2) };
    if have + add <= max {
        p.give_as_is(z);
        return None;
    }
    if z.kind == 4 && have < max {
        p.give_as_is(&model::Prize { pra2: u32::try_from(max - have).unwrap_or(u32::MAX), ..z.clone() });
    }
    let n = (have + add - max).saturating_mul(u64::from(to.pra2));
    let got = model::Prize { kind: to.kind, rarity: to.rarity, pra1: to.pra1, pra2: u32::try_from(n).unwrap_or(u32::MAX) };
    p.give_as_is(&got);
    if to.kind == 4 {
        let cap = u32::try_from(crate::mail::stack(to.pra1)).unwrap_or(u32::MAX);
        p.items.entry(to.pra1).and_modify(|n| *n = (*n).min(cap));
    }
    Some(got)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prizes_over_the_most_turn_into_crystals() {
        let mut b = 2i32.to_le_bytes().to_vec();
        for (k, r, p1, p2, n) in [(8u8, 2u8, 1u32, 2149u32, 135u32), (4, 5, 20001, 1, 108)] {
            for (kind, rar, a, c) in [(k, r, p1, p2), (4, 5, 22002, n)] {
                b.extend([kind, rar]);
                b.extend(a.to_le_bytes());
                b.extend(c.to_le_bytes());
            }
        }
        let _ = TABLE.set(read(&b).unwrap());
        // mail lets these through whole (`GData.HasRewardChange`), kind 5 as an item
        assert!(has(4, 20001, 1) && has(5, 20001, 1) && has(8, 1, 2149));
        assert!(!has(4, 35403, 1) && !has(8, 1, 2150));
        let cabin = model::Prize { kind: 8, rarity: 2, pra1: 1, pra2: 2149 };
        let mut p = Player::default();
        // a Cabin item not held is given
        assert!(give(&mut p, &cabin).is_none());
        assert_eq!(p.house.items[&102149], 1);
        // held: one copy over becomes 135 Memory Crystals, the item stays at 1; Player::give
        // goes through here
        p.give(&cabin);
        assert_eq!((p.items[&22002], p.house.items[&102149]), (135, 1));
        // the client counts every copy held over the most (stocked at 100 here)
        p.house.items.insert(102149, 100);
        assert_eq!(give(&mut p, &cabin).unwrap().pra2, 13_500);
        // an item at its stack keeps what fits and converts the rest
        p.items.insert(20001, 99_999_998);
        let got = give(&mut p, &model::Prize { kind: 4, rarity: 5, pra1: 20001, pra2: 3 }).unwrap();
        assert_eq!((got.pra2, p.items[&20001]), (216, 99_999_999));
        // a prize with no change row is given as is
        assert!(give(&mut p, &model::Prize { kind: 4, rarity: 5, pra1: 35403, pra2: 2 }).is_none());
        assert_eq!(p.items[&35403], 2);
    }

    #[test]
    fn other_prize_kinds() {
        let mut p = Player::default();
        // kind 5 is an item
        p.give(&model::Prize { kind: 5, rarity: 3, pra1: 35403, pra2: 4 });
        assert_eq!(p.items[&35403], 4);
        // kind 10 is player exp
        let exp = p.exp;
        p.give(&model::Prize { kind: 10, rarity: 0, pra1: 0, pra2: 30 });
        assert_eq!(p.exp, exp + 30);
        // kind 14 (a story item) adds nothing and does not panic
        p.give(&model::Prize { kind: 14, rarity: 5, pra1: 99, pra2: 1 });
    }
}
