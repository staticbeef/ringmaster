//! Contracts (specs/contracts.md).
//!
//! Banners, rates, prices and step rewards come from the game's own tables (`crate::tables`).
//! Without them the Contracts screen is empty.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};

use crate::accounts::Accounts;
use crate::api::{self, decode, fail, ok};
use crate::pb::{gacha, model};
use crate::player::{Char, GachaCount, Player, Players, Reply, game_day, player_id};
use crate::tables::{self, Banner, Price, Tables};

/// Memory Crystal item.
pub const MEMORY_CRYSTAL: u32 = 22002;
/// Memory Crystals given for every contract.
const CRYSTALS_PER_CONTRACT: u32 = 5;
/// Banners with no dates that the live server shows (spec section 2).
const ALWAYS_OPEN: [u32; 4] = [1, 2, 121, 122];

/// Fragments a character can still hold, by rank (`TPlayerChar.CharPieceMax`): the fragments
/// needed for every remaining rank-up. Duplicates beyond it become Memory Crystals.
pub fn fragment_cap(rank: u32) -> u32 {
    match rank {
        0 => 290,
        1 => 270,
        2 => 240,
        3 => 180,
        4 => 90,
        _ => 0,
    }
}

// ---------------------------------------------------------------------------------------------
// Rules (spec sections 7 and 8).

/// 0 N, 1 R, 2 SR, 3 SSR, from a character or shard id.
pub fn rarity(reward: u32) -> usize {
    match reward % 100_000 / 1000 {
        10 => 0,
        11 => 1,
        12 => 2,
        _ => 3,
    }
}

/// Memory Crystals one surplus fragment turns into (`GFunction.GetCharFragmentTransNum`): 1 for
/// N and R, 2 for SR and SSR. Worked out from the client's Fragment Conversion preview.
pub fn crystals_per_fragment(char_id: u32) -> u32 {
    if rarity(char_id) >= 2 { 2 } else { 1 }
}

fn duplicate_fragments(char_id: u32) -> u32 {
    match rarity(char_id) {
        3 => 30,
        2 => 20,
        _ => 10,
    }
}

fn is_open(b: &Banner, now: i64) -> bool {
    if ALWAYS_OPEN.contains(&b.id) {
        return true;
    }
    b.start != 0 && b.start <= now && (b.end == 0 || now < b.end)
}

/// Banners to show now, by the table's sort order.
pub fn open_banners(t: &Tables, now: i64) -> Vec<&Banner> {
    let mut v: Vec<&Banner> = t.banners.values().filter(|b| is_open(b, now) && !b.pool.is_empty()).collect();
    v.sort_by_key(|b| (b.sort, b.id));
    v
}

/// A banner with `limitHour` stays open for a player that many hours from the first time it is
/// listed or drawn on (local choice: the client only shows it while the record's `end_unix` is
/// ahead, spec section 8). Starts the clock if needed; false once it has run out.
fn window_open(b: &Banner, r: &mut GachaCount, now: i64) -> bool {
    if b.limit_hour == 0 {
        return true;
    }
    if r.end == 0 {
        r.end = now + i64::from(b.limit_hour) * 3600;
    }
    now < r.end
}

/// Free contracts used today on a banner's FreeDraw event.
fn free_today(r: &GachaCount, now: i64) -> u32 {
    if r.free_day == game_day(now) { r.free_day_cnt } else { 0 }
}

/// Free contracts left now on a banner (`GFunction.ClickedGachaFreeBtn`): the event's per-day
/// count less today's, capped by its total less all used. None when no FreeDraw event is running.
fn free_left(t: &Tables, b: &Banner, r: &GachaCount, now: i64) -> Option<u32> {
    let e = t.free_events.get(&b.event).filter(|_| b.event != 0)?;
    if (e.start != 0 && now < e.start) || (e.end != 0 && now >= e.end) {
        return None;
    }
    Some(e.count.saturating_sub(free_today(r, now)).min(e.total.saturating_sub(r.free_total)))
}

fn free_rec(b: &Banner, r: &GachaCount, now: i64) -> gacha::FreeGachaRec {
    gacha::FreeGachaRec { id: b.event, day_cnt: free_today(r, now), total_cnt: r.free_total }
}

/// "Pay" contracts used today (the record's `bonus_cnt`).
fn pay_today(r: &GachaCount, now: i64) -> u32 {
    if r.pay_day == game_day(now) { r.pay } else { 0 }
}

/// "Pay" contracts a player may use per game day (`TPlayerData.PayCount`): the VIP table's
/// `paidGacha` for the player's VIP level, 1 at VIP 1 up to 5 at VIP 9. The table has no VIP 0
/// row, so VIP 0 gets none and the client shows no Pay button.
fn pay_allowance(p: &Player) -> u32 {
    crate::vip::perks(p).paid_gacha
}

/// Checks `times` and takes the cost of a draw (spec section 8, step 1). `free_left` is what
/// [`free_left`] gives for the banner. Returns the ticket counts left for `remain_items`.
fn charge(
    p: &mut Player,
    r: &mut GachaCount,
    free_left: Option<u32>,
    price: &Price,
    req: &gacha::GachaRequest,
    now: i64,
    pay_allowance: u32,
) -> Result<Vec<gacha::gacha_response::Item>, &'static str> {
    let mut remain = vec![];
    if req.free {
        // the client asks for min(left today, left in all, 10)
        let left = free_left.ok_or("there is no free contract right now")?;
        if req.times == 0 || req.times > left.min(10) {
            return Err("no free contracts left");
        }
        r.free_day_cnt = free_today(r, now) + req.times;
        r.free_day = game_day(now);
        r.free_total += req.times;
        return Ok(remain);
    }
    if req.use_bonus {
        // the Pay button: one contract for payDayCost paid Sorcery Gems, a few times a game day
        if price.pay_day == 0 || req.times != 1 {
            return Err("this contract has no Pay option");
        }
        if pay_today(r, now) >= pay_allowance {
            return Err("no Pay contracts left today");
        }
        if p.gamept_paid < i64::from(price.pay_day) {
            return Err("not enough paid Sorcery Gems");
        }
        p.gamept_paid -= i64::from(price.pay_day);
        r.pay = pay_today(r, now) + 1;
        r.pay_day = game_day(now);
        return Ok(remain);
    }
    if req.times != 1 && req.times != 10 {
        return Err("contracts come in 1 or 10");
    }
    if !req.use_tickets.is_empty() {
        // the same ticket listed twice counts as one, summed
        let mut wanted: std::collections::BTreeMap<u32, u32> = std::collections::BTreeMap::new();
        for c in &req.use_tickets {
            let w = wanted.entry(c.id).or_default();
            *w = w.saturating_add(c.count);
        }
        for (id, n) in &wanted {
            if p.items.get(id).copied().unwrap_or(0) < *n {
                return Err("not enough tickets");
            }
        }
        for c in &req.use_tickets {
            let left = p.items.entry(c.id).or_default();
            *left -= c.count;
            remain.push(gacha::gacha_response::Item { id: c.id, count: *left });
        }
        return Ok(remain);
    }
    let cost = if req.times == 10 { price.ten } else { price.one };
    match price.use_kind {
        1 => {
            if p.gamept_free < i64::from(cost) {
                return Err("not enough Spirit Gems");
            }
            p.gamept_free -= i64::from(cost);
        }
        2 => {
            let have = p.items.entry(price.ticket).or_default();
            if *have < cost {
                return Err("not enough tickets");
            }
            *have -= cost;
            remain.push(gacha::gacha_response::Item { id: price.ticket, count: *have });
        }
        3 => {
            if p.friend_pt < i64::from(cost) {
                return Err("not enough Friend Points");
            }
            p.friend_pt -= i64::from(cost);
        }
        _ => return Err("this kind of contract is not available"),
    }
    Ok(remain)
}

pub(crate) fn roll(n: u32) -> u32 {
    let mut b = [0u8; 4];
    getrandom::fill(&mut b).expect("random");
    if n == 0 { 0 } else { u32::from_le_bytes(b) % n }
}

/// One contract: returns (reward id, count) and moves the pity counter.
fn draw_one(t: &Tables, b: &Banner, pity: &mut u32) -> (u32, u32) {
    let pos = *pity + 1;
    let rates = t
        .rates
        .get(&b.guarantee)
        .and_then(|rows| rows.iter().rev().find(|r| r.0 <= pos))
        .map(|r| r.1);
    let pick_from = |cands: Vec<&(u32, u32, u32)>| -> Option<(u32, u32)> {
        let total: u32 = cands.iter().map(|c| c.1).sum();
        let mut x = roll(total);
        for c in &cands {
            if x < c.1 {
                return Some((c.0, c.2));
            }
            x -= c.1;
        }
        cands.last().map(|c| (c.0, c.2))
    };
    let got = rates.and_then(|rates| {
        let total: u32 = rates.iter().sum();
        let mut x = roll(total);
        let mut rar = 3;
        for (i, w) in rates.iter().enumerate() {
            if x < *w {
                rar = i;
                break;
            }
            x -= w;
        }
        let pity_row = rates[3] == total;
        let mut cands: Vec<_> = b.pool.iter().filter(|p| rarity(p.0) == rar).collect();
        if pity_row {
            let pu: Vec<_> = cands.iter().copied().filter(|p| p.0 < 100_000 && b.pu.contains(&p.0)).collect();
            if !pu.is_empty() {
                cands = pu;
            }
        }
        pick_from(cands)
    });
    let got = got.or_else(|| pick_from(b.pool.iter().collect())).unwrap_or((0, 0));
    if got.0 < 100_000 && rarity(got.0) == 3 {
        *pity = 0;
    } else {
        *pity += 1;
    }
    got
}

// ---------------------------------------------------------------------------------------------
// Handlers.

fn rec_of(id: u32, r: &GachaCount, now: i64) -> gacha::GachaRec {
    let need = tables::get().and_then(|t| t.banners.get(&id)).map_or(0, |b| b.bond_points);
    gacha::GachaRec {
        id,
        count: r.count,
        bonus_cnt: pay_today(r, now),
        total_cnt: r.total,
        end_unix: r.end,
        step_cnt: r.step,
        inspiration_val: r.bond,
        inspiration_target: r.target,
        inspiration_need: need,
        ..Default::default()
    }
}

/// `POST gs/gacha/inspiration`, `InspirationRequest{machine_id, char_id}` -> the stored target.
/// Choosing a new target keeps the bond points (not known how the official server treats them).
pub async fn inspiration(
    State(acc): State<Accounts>,
    State(players): State<Players>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: gacha::InspirationRequest = decode(&headers, &body)?;
    let t = tables::get().ok_or_else(|| fail(StatusCode::BAD_REQUEST, "contracts are not set up"))?;
    let b = t.banners.get(&req.machine_id).ok_or_else(|| fail(StatusCode::BAD_REQUEST, "no such contract"))?;
    if !b.pool.iter().any(|p| p.0 == req.char_id) {
        return Err(fail(StatusCode::BAD_REQUEST, "that ally is not on this contract"));
    }
    let rec = players.with(id, |p| {
        let r = p.gacha.entry(req.machine_id).or_default();
        r.target = req.char_id;
        r.clone()
    });
    Ok(ok(&gacha::InspirationResponse { inspiration_val: rec.bond, inspiration_target: rec.target }))
}

/// `GET gs/gacha` -> `GachaRecResponse{macihines, recs}`.
pub async fn list(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    let Some(t) = tables::get() else {
        return Ok(ok(&gacha::GachaRecResponse::default()));
    };
    let now = api::now();
    let (macihines, recs, free_gacha, roulette_recs, scenario_card_recs) = players.with(id, |p| {
        let mut shown = vec![];
        let mut free = vec![];
        for b in open_banners(t, now) {
            if b.limit_hour > 0 && !window_open(b, p.gacha.entry(b.id).or_default(), now) {
                continue;
            }
            // a banner drawn up to its limitCount leaves the screen (spec section 8)
            if b.limit_count > 0 && p.gacha.get(&b.id).is_some_and(|r| r.total >= b.limit_count) {
                continue;
            }
            if let Some(r) = p.gacha.get(&b.id).filter(|r| free_left(t, b, r, now).is_some()) {
                free.push(free_rec(b, r, now));
            }
            shown.push(gacha::GachaMachine { id: b.id });
        }
        let recs = p.gacha.iter().map(|(k, v)| rec_of(*k, v, now)).collect();
        (shown, recs, free, crate::roulette::recs(p), crate::scenario::recs(p))
    });
    Ok(ok(&gacha::GachaRecResponse { macihines, recs, free_gacha, roulette_recs, scenario_card_recs, ..Default::default() }))
}

/// `POST gs/gacha`, `GachaRequest{id, times, use_tickets, use_bonus, free}` -> `GachaResponse`.
pub async fn draw(
    State(acc): State<Accounts>,
    State(players): State<Players>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: gacha::GachaRequest = decode(&headers, &body)?;
    let bad = |s: &str| fail(StatusCode::BAD_REQUEST, s);
    let t = tables::get().ok_or_else(|| bad("contracts are not set up"))?;
    let b = t.banners.get(&req.id).ok_or_else(|| bad("no such contract"))?;
    let now = api::now();
    if !is_open(b, now) || b.pool.is_empty() {
        return Err(bad("this contract is closed"));
    }
    let price = t.prices.get(&b.price).ok_or_else(|| bad("contract price not known"))?;

    players.with(id, |p| {
        let mut rec = p.gacha.get(&req.id).cloned().unwrap_or_default();
        if !window_open(b, &mut rec, now) {
            return Err(bad("this contract is closed"));
        }
        if b.limit_count > 0 && rec.total.saturating_add(req.times) > b.limit_count {
            return Err(bad("contract limit reached"));
        }
        let allowance = pay_allowance(p);
        let free = free_left(t, b, &rec, now);
        let remain = charge(p, &mut rec, free, price, &req, now, allowance).map_err(bad)?;

        // draws
        let mut chars = vec![];
        let mut overflow = 0u32;
        let mut step_prizes = vec![];
        let steps = t.steps.get(&b.step);
        for _ in 0..req.times {
            let (mut rid, cnt) = draw_one(t, b, &mut rec.count);
            rec.total += 1;
            // Directed wish: an SSR other than the target adds a bond point; once the points reach
            // the banner's bondPoints the next SSR is the target.
            if rec.target != 0 && b.bond_points > 0 && rid < 100_000 && rarity(rid) == 3 {
                if rec.bond >= b.bond_points {
                    rid = rec.target;
                }
                if rid == rec.target {
                    rec.bond = 0;
                } else {
                    rec.bond += 1;
                }
            }
            chars.push(grant(p, rid, cnt, &mut overflow));

            // step rewards: a tier is reached when the step count equals its count
            if let Some(st) = steps.filter(|st| !st.tiers.is_empty()) {
                rec.step += 1;
                if let Some(tier) = st.tiers.iter().find(|tr| tr.count == rec.step) {
                    let prizes: Vec<model::Prize> = tier
                        .rewards
                        .iter()
                        .map(|r| model::Prize { kind: r.kind, rarity: r.rarity, pra1: r.pra1, pra2: r.pra2 })
                        .collect();
                    for pr in &prizes {
                        p.give(pr);
                    }
                    step_prizes.push(gacha::StepPrize { count: tier.count, prize: prizes });
                }
                let last = st.tiers.last().map_or(0, |tr| tr.count);
                if st.looped && rec.step >= last {
                    rec.step = 0;
                }
            }
        }
        let extra = CRYSTALS_PER_CONTRACT * req.times;
        let crystals = p.items.entry(MEMORY_CRYSTAL).or_default();
        *crystals += extra + overflow;
        let final_crystals = *crystals;
        p.gacha.insert(req.id, rec.clone());
        crate::mission::record(p, &req.missionrecs);

        Ok(ok(&gacha::GachaResponse {
            missionrecs: req.missionrecs.clone(),
            gacha_chars: chars,
            final_crystal_b: final_crystals,
            times: rec.count,
            use_bonus_num: pay_today(&rec, now),
            free_gacha: (b.event != 0).then(|| free_rec(b, &rec, now)),
            gamept_free: p.gamept_free,
            gamept_paid: p.gamept_paid,
            remain_items: remain,
            step_prizes,
            total_cnt: rec.total,
            friend_pt: p.friend_pt,
            extra_crystal: extra,
            inspiration_val: rec.bond,
        }))
    })
}

/// Gives one result (spec section 8) and returns what the client is told about it.
pub(crate) fn grant(p: &mut Player, rid: u32, cnt: u32, overflow: &mut u32) -> gacha::GachaCharacter {
    let cid = rid % 100_000;
    let shard = rid >= 100_000;
    let mut gc = gacha::GachaCharacter { id: rid, num: if shard { cnt } else { 1 }, ..Default::default() };
    if let Some(c) = p.chars.get_mut(&cid) {
        let amount = if shard { cnt } else { duplicate_fragments(cid) };
        let room = fragment_cap(c.rank).saturating_sub(c.crystal);
        let kept = amount.min(room);
        c.crystal += kept;
        gc.crystal_a = kept;
        gc.crystal_b = amount - kept;
        *overflow += (amount - kept) * crystals_per_fragment(cid);
        gc.last_crystal_a = c.crystal;
    } else if shard {
        let held = p.pieces.entry(cid).or_default();
        let kept = cnt.min(fragment_cap(0).saturating_sub(*held));
        *held += kept;
        gc.crystal_a = kept;
        // a client that already lists this ally (shards held) sets its count to last_crystal_a
        gc.last_crystal_a = *held;
        *overflow += (cnt - kept) * crystals_per_fragment(cid);
    } else {
        // Shards held before the ally was drawn carry over (local choice, spec section 8).
        let crystal = p.pieces.remove(&cid).unwrap_or(0).min(fragment_cap(1));
        p.chars.insert(cid, Char { flag: 1, lv: 1, rank: 1, crystal, femdom_lv: 0, ..Default::default() });
        gc.last_crystal_a = crystal;
    }
    gc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rarities() {
        assert_eq!(rarity(10001), 0);
        assert_eq!(rarity(112003), 2);
        assert_eq!(rarity(13510), 3);
        assert_eq!(rarity(14004), 3);
        assert_eq!(duplicate_fragments(12003), 20);
    }

    #[test]
    fn duplicates_fill_to_the_cap_then_overflow() {
        let mut p = Player::default();
        p.chars.insert(12003, Char { flag: 1, lv: 1, rank: 1, crystal: 260, femdom_lv: 0, ..Default::default() });
        let mut over = 0;
        let gc = grant(&mut p, 12003, 1, &mut over);
        assert_eq!((gc.crystal_a, gc.crystal_b, gc.last_crystal_a, over), (10, 10, 270, 20));
        let gc = grant(&mut p, 112007, 5, &mut over);
        assert_eq!((gc.crystal_a, gc.last_crystal_a, p.pieces[&12007]), (5, 5, 5));
        let gc = grant(&mut p, 12007, 1, &mut over);
        assert_eq!((gc.last_crystal_a, p.chars[&12007].rank, p.pieces.contains_key(&12007)), (5, 1, false));
    }

    #[test]
    fn pity_row_gives_ssr() {
        let mut t = Tables::default();
        t.rates.insert(2, vec![(0, [500_000, 300_000, 200_000, 0]), (100, [0, 0, 0, 1_000_000])]);
        let b = Banner {
            id: 9,
            guarantee: 2,
            price: 1,
            pu: vec![13002],
            pool: vec![(10001, 500_000, 1), (11001, 300_000, 1), (12001, 200_000, 1), (13001, 5, 1), (13002, 5, 1)],
            ..Default::default()
        };
        let mut pity = 99;
        assert_eq!(draw_one(&t, &b, &mut pity), (13002, 1));
        assert_eq!(pity, 0);
        let mut pity = 5;
        let (rid, _) = draw_one(&t, &b, &mut pity);
        assert!(rid < 13000 && pity == 6);
    }

    #[allow(clippy::too_many_arguments)]
    fn run(
        p: &mut Player,
        r: &mut GachaCount,
        t: &Tables,
        b: &Banner,
        price: &Price,
        req: &gacha::GachaRequest,
        now: i64,
        allowance: u32,
    ) -> Result<Vec<gacha::gacha_response::Item>, &'static str> {
        let free = free_left(t, b, r, now);
        charge(p, r, free, price, req, now, allowance)
    }

    fn req(times: u32) -> gacha::GachaRequest {
        gacha::GachaRequest { id: 1, times, ..Default::default() }
    }

    // 2026-12-15 12:00 UTC+8
    const NOW: i64 = 1_765_771_200 + 365 * 86400;

    #[test]
    fn free_contracts_count_per_day_and_in_all() {
        let mut t = Tables::default();
        t.free_events.insert(4, tables::FreeEvent { count: 10, total: 25, start: NOW - 86400, end: NOW + 30 * 86400 });
        let b = Banner { id: 1, event: 4, ..Default::default() };
        let price = Price { use_kind: 1, one: 600, ten: 6000, ..Default::default() };
        let (mut p, mut r) = (Player::default(), GachaCount::default());
        let free = |n| gacha::GachaRequest { free: true, ..req(n) };
        assert_eq!(free_left(&t, &b, &r, NOW), Some(10));
        assert!(run(&mut p, &mut r, &t, &b, &price, &free(11), NOW, 0).is_err());
        run(&mut p, &mut r, &t, &b, &price, &free(10), NOW, 0).unwrap();
        assert_eq!(free_left(&t, &b, &r, NOW), Some(0));
        assert!(run(&mut p, &mut r, &t, &b, &price, &free(1), NOW, 0).is_err());
        // next game day: 10 more, then only 5 left in all
        let day2 = NOW + 86400;
        run(&mut p, &mut r, &t, &b, &price, &free(10), day2, 0).unwrap();
        assert_eq!(free_left(&t, &b, &r, NOW + 2 * 86400), Some(5));
        let fr = free_rec(&b, &r, day2);
        assert_eq!((fr.id, fr.day_cnt, fr.total_cnt, p.gamept_free), (4, 10, 20, 0));
        // after the event: none
        assert_eq!(free_left(&t, &b, &r, NOW + 31 * 86400), None);
        let other = Banner { id: 2, ..Default::default() };
        assert!(run(&mut p, &mut r, &t, &other, &price, &free(1), NOW, 0).is_err());
    }

    #[test]
    fn a_ticket_listed_twice_must_be_held_twice() {
        let t = Tables::default();
        let b = Banner { id: 1, ..Default::default() };
        let price = Price { use_kind: 1, one: 600, ten: 6000, ..Default::default() };
        let mut p = Player::default();
        p.items.insert(21001, 1);
        let mut r = GachaCount::default();
        let ticket = gacha::gacha_request::CostItem { id: 21001, count: 1 };
        let twice = gacha::GachaRequest { use_tickets: vec![ticket.clone(), ticket], ..req(1) };
        assert!(run(&mut p, &mut r, &t, &b, &price, &twice, NOW, 0).is_err());
        assert_eq!(p.items[&21001], 1);
    }

    #[test]
    fn pay_contract_takes_paid_gems_a_few_times_a_day() {
        let t = Tables::default();
        let b = Banner { id: 1, ..Default::default() };
        let price = Price { use_kind: 1, one: 600, ten: 6000, pay_day: 1, ..Default::default() };
        let mut p = Player { gamept_free: 5000, gamept_paid: 3, ..Default::default() };
        let mut r = GachaCount::default();
        let pay = |n| gacha::GachaRequest { use_bonus: true, ..req(n) };
        // VIP 0: no allowance
        assert!(run(&mut p, &mut r, &t, &b, &price, &pay(1), NOW, 0).is_err());
        assert!(run(&mut p, &mut r, &t, &b, &price, &pay(10), NOW, 2).is_err());
        run(&mut p, &mut r, &t, &b, &price, &pay(1), NOW, 2).unwrap();
        run(&mut p, &mut r, &t, &b, &price, &pay(1), NOW, 2).unwrap();
        assert!(run(&mut p, &mut r, &t, &b, &price, &pay(1), NOW, 2).is_err());
        assert_eq!((p.gamept_paid, p.gamept_free, pay_today(&r, NOW)), (1, 5000, 2));
        // a new game day resets the count; then the paid gems run out
        assert_eq!(pay_today(&r, NOW + 86400), 0);
        run(&mut p, &mut r, &t, &b, &price, &pay(1), NOW + 86400, 2).unwrap();
        assert!(run(&mut p, &mut r, &t, &b, &price, &pay(1), NOW + 86400, 2).is_err());
        assert_eq!((p.gamept_paid, pay_today(&r, NOW + 86400)), (0, 1));
        // a price without payDayCost has no Pay option
        let plain = Price { pay_day: 0, ..price };
        assert!(run(&mut p, &mut r, &t, &b, &plain, &pay(1), NOW + 2 * 86400, 2).is_err());
    }

    #[test]
    fn gem_contracts_take_free_gems_and_check_times() {
        let t = Tables::default();
        let b = Banner { id: 1, ..Default::default() };
        let price = Price { use_kind: 1, one: 600, ten: 6000, ..Default::default() };
        let mut p = Player { gamept_free: 6600, gamept_paid: 100, ..Default::default() };
        let mut r = GachaCount::default();
        assert!(run(&mut p, &mut r, &t, &b, &price, &req(5), NOW, 0).is_err());
        run(&mut p, &mut r, &t, &b, &price, &req(10), NOW, 0).unwrap();
        run(&mut p, &mut r, &t, &b, &price, &req(1), NOW, 0).unwrap();
        assert!(run(&mut p, &mut r, &t, &b, &price, &req(1), NOW, 0).is_err());
        assert_eq!((p.gamept_free, p.gamept_paid), (0, 100));
    }

    #[test]
    fn limit_hour_window_starts_once_and_closes() {
        let b = Banner { id: 61, limit_hour: 336, ..Default::default() };
        let mut r = GachaCount::default();
        assert!(window_open(&b, &mut r, NOW));
        assert_eq!(r.end, NOW + 336 * 3600);
        assert!(window_open(&b, &mut r, NOW + 335 * 3600));
        assert!(!window_open(&b, &mut r, NOW + 336 * 3600));
        let plain = Banner { id: 1, ..Default::default() };
        let mut r = GachaCount::default();
        assert!(window_open(&plain, &mut r, NOW + 1_000_000) && r.end == 0);
    }
}
