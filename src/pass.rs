//! Monthly passes (specs/shop.md section 13): Grand Sorcerer's Club and VIP Club. Buying one gives
//! its immediate reward and day 1; each later game day's first `game/bonus` call gives the next day.
//! Buying again while it runs renews it for another term with a renewal bonus.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::pb::{bonus, model};
use crate::player::{Player, game_day};
use crate::tables::Rd;

const DAY: i64 = 86400;

/// A Subscription row (`TSubscriData`): the reward on purchase, the renewal bonuses (Spirit Gems,
/// by renewal count) and the rewards of each day of one term.
pub struct Sub {
    pub immediate: model::Prize,
    pub renew_bonus: [model::Prize; 6],
    pub days: Vec<Vec<model::Prize>>,
}

/// A pass in the save: bought at `start`, renewed `renew` times, `day` daily rewards claimed, the
/// last on game day `last`.
#[derive(Clone, Copy, Default, Serialize, Deserialize, PartialEq, Debug)]
#[serde(default)]
pub struct Pass {
    pub start: i64,
    pub renew: u32,
    pub day: u32,
    pub last: i64,
}

static SUBS: OnceLock<BTreeMap<u32, Sub>> = OnceLock::new();

fn prize(r: &mut Rd) -> Result<model::Prize, String> {
    let (kind, rarity, pra1, pra2) = (r.u8()?, r.u8()?, r.i32()? as u32, r.i32()? as u32);
    Ok(model::Prize { kind, rarity, pra1, pra2 })
}

/// Subscription (`GData.LoadSubscriData`), until the data ends: i32 > 0, then u8 id (the cash
/// product's point id), the immediate item, u8 gem kind and six u16 renewal bonuses, i32 day count,
/// and per day u8 day and two items (an empty one has kind 0).
fn read(b: &[u8]) -> Result<BTreeMap<u32, Sub>, String> {
    let mut r = Rd { b, p: 0 };
    let mut out = BTreeMap::new();
    while r.more()? {
        let id = r.u8()? as u32;
        let immediate = prize(&mut r)?;
        let gem = r.u8()? as u32;
        let mut renew_bonus = [model::Prize::default(); 6];
        for b in renew_bonus.iter_mut() {
            *b = model::Prize { kind: 2, rarity: 0, pra1: gem, pra2: r.u16()? as u32 };
        }
        let mut days = Vec::new();
        for _ in 0..r.i32()? {
            r.u8()?;
            let (a, b) = (prize(&mut r)?, prize(&mut r)?);
            days.push([a, b].into_iter().filter(|z| z.kind != 0).collect());
        }
        out.insert(id, Sub { immediate, renew_bonus, days });
    }
    Ok(out)
}

pub fn load(dir: &Path) {
    match std::fs::read(dir.join("Subscription.bytes")).map_err(|e| e.to_string()).and_then(|b| read(&b)) {
        Ok(s) => {
            crate::detail!("monthly passes: {:?}", s.keys().collect::<Vec<_>>());
            let _ = SUBS.set(s);
        }
        Err(e) => crate::detail!("monthly passes: not loaded ({e})"),
    }
}

fn subs() -> Option<&'static BTreeMap<u32, Sub>> {
    SUBS.get()
}

/// When a pass runs out: one term per purchase (`TLoginReward.endTime`, as the client works it out
/// from `start_unix` and `re_sign_cnt`).
fn end(s: &Sub, p: &Pass) -> i64 {
    p.start + s.days.len() as i64 * DAY * (p.renew as i64 + 1)
}

/// Drops passes that have run out.
fn prune(pl: &mut Player, subs: &BTreeMap<u32, Sub>, now: i64) {
    pl.passes.retain(|id, p| subs.get(id).is_some_and(|s| now < end(s, p)));
}

fn give_day(pl: &mut Player, s: &Sub, id: u32, now: i64) -> Vec<model::Prize> {
    let Some(p) = pl.passes.get_mut(&id) else { return vec![] };
    let n = s.days.len().max(1);
    let z = s.days.get(p.day as usize % n).cloned().unwrap_or_default();
    p.day += 1;
    p.last = game_day(now);
    for x in &z {
        pl.give(x);
    }
    z
}

/// A purchase of pass `id` (cash product kind 2, its point id). A new pass gives its immediate
/// reward and day 1 (the client shows both, `GData.AddSubscribeCard`); a renewal gives the immediate
/// reward and the renewal bonus for its count. Returns false for an unknown pass.
pub fn buy(pl: &mut Player, id: u32, now: i64) -> bool {
    let Some(subs) = subs() else { return false };
    buy_in(pl, subs, id, now)
}

fn buy_in(pl: &mut Player, subs: &BTreeMap<u32, Sub>, id: u32, now: i64) -> bool {
    let Some(s) = subs.get(&id) else { return false };
    prune(pl, subs, now);
    pl.give(&s.immediate);
    if let Some(p) = pl.passes.get_mut(&id) {
        let bonus = s.renew_bonus[(p.renew as usize).min(5)];
        p.renew += 1;
        pl.give(&bonus);
    } else {
        pl.passes.insert(id, Pass { start: now, ..Default::default() });
        give_day(pl, s, id, now);
    }
    true
}

/// The passes for `gs/game/bonus`: on the day's first call (`grant`) each running pass not yet paid
/// today gives its next day. Records are `BonusRec{id, day = days claimed, start_unix, re_sign_cnt}`
/// (`GData.mLoginCard`); the renewal records `SubscriptionResignBonus{id, expired, cnt}` say which
/// renewal bonus the pass screen shows ("Renew to receive", `TSubscriData.ResignBonus`).
pub fn login(pl: &mut Player, sn: u64, grant: bool, now: i64) -> (Vec<bonus::BonusRec>, Vec<bonus::SubscriptionResignBonus>) {
    match subs() {
        Some(subs) => login_in(pl, subs, sn, grant, now),
        None => (vec![], vec![]),
    }
}

fn login_in(
    pl: &mut Player,
    subs: &BTreeMap<u32, Sub>,
    sn: u64,
    grant: bool,
    now: i64,
) -> (Vec<bonus::BonusRec>, Vec<bonus::SubscriptionResignBonus>) {
    prune(pl, subs, now);
    let (mut recs, mut resign) = (vec![], vec![]);
    for id in pl.passes.keys().copied().collect::<Vec<_>>() {
        let s = &subs[&id];
        let p = pl.passes[&id];
        let prize = if grant && p.last < game_day(now) { give_day(pl, s, id, now) } else { vec![] };
        let p = pl.passes[&id];
        recs.push(bonus::BonusRec {
            id,
            sn,
            day: p.day,
            prize,
            start_unix: p.start,
            re_sign_cnt: p.renew,
        });
        resign.push(bonus::SubscriptionResignBonus { id, expired: end(s, &p), cnt: p.renew.min(5) });
    }
    (recs, resign)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn z(kind: u32, pra1: u32, pra2: u32) -> model::Prize {
        model::Prize { kind, rarity: 0, pra1, pra2 }
    }

    fn table() -> BTreeMap<u32, Sub> {
        let mut renew_bonus = [z(2, 1, 0); 6];
        for (i, b) in renew_bonus.iter_mut().enumerate() {
            b.pra2 = 60 + 40 * i as u32;
        }
        let days = vec![vec![z(4, 25002, 2)]; 3];
        BTreeMap::from([(101, Sub { immediate: z(2, 2, 3), renew_bonus, days })])
    }

    #[test]
    fn a_pass_pays_one_day_per_game_day_until_it_ends() {
        let (t, now) = (table(), 1_800_000_000);
        let mut p = Player::default();
        let paid = p.gamept_paid;
        assert!(buy_in(&mut p, &t, 101, now));
        assert_eq!((p.gamept_paid - paid, p.items.get(&25002), p.passes[&101].day), (3, Some(&2), 1));
        // same day: listed, nothing more
        let (r, _) = login_in(&mut p, &t, 1, true, now + 60);
        assert_eq!((r[0].day, r[0].prize.len(), r[0].start_unix), (1, 0, now));
        // next day: day 2
        let (r, s) = login_in(&mut p, &t, 2, true, now + DAY);
        assert_eq!((r[0].day, r[0].prize.len()), (2, 1));
        assert_eq!((s[0].expired, s[0].cnt), (now + 3 * DAY, 0));
        // after three days it is gone
        let (r, _) = login_in(&mut p, &t, 3, true, now + 3 * DAY);
        assert!(r.is_empty() && p.passes.is_empty());
    }

    #[test]
    fn renewing_adds_a_term_and_the_renewal_bonus() {
        let (t, now) = (table(), 1_800_000_000);
        let mut p = Player::default();
        buy_in(&mut p, &t, 101, now);
        let free = p.gamept_free;
        buy_in(&mut p, &t, 101, now + DAY);
        assert_eq!((p.gamept_free - free, p.passes[&101].renew), (60, 1));
        let (r, s) = login_in(&mut p, &t, 1, false, now + 4 * DAY);
        assert_eq!((r[0].re_sign_cnt, s[0].expired, s[0].cnt), (1, now + 6 * DAY, 1));
    }

    #[test]
    fn reads_the_pass_table() {
        let Ok(b) = std::fs::read("../local/tables/Subscription.bytes") else { return };
        let t = read(&b).unwrap();
        let club = &t[&101];
        assert_eq!((club.immediate.pra2, club.renew_bonus[0].pra2, club.days.len()), (3, 60, 30));
        assert_eq!(club.days[0], vec![z(4, 25002, 2)]);
        assert_eq!(t[&102].days[0].len(), 2);
    }
}
