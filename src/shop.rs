//! The shop, all free (specs/shop.md): store goods, character fragments and packs, which arrive
//! in the mailbox (`mail.rs`). Prices are never taken; the currencies the shop asks for are kept full so
//! the client's own "not enough" check always passes.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};

use crate::accounts::Accounts;
use crate::api::{self, decode, fail, ok};
use crate::pb::{mall, model, moneyflow};
use crate::player::{Player, Players, Reply, next_daily, next_monthly, player_id};
use crate::tables::{Rd, Reward};

/// What a full currency is set to.
pub const FULL: i64 = 99_999_999;
/// What kept-full items are stocked to: room is left for rewards.
pub const STOCK: u32 = 99_000_000;
/// Item 22001 (Buyer's Permit, `0x55f1`): the currency of the store goods with ids below 20000 (section 2).
const SOUL_ITEM: u32 = 22001;

pub struct Good {
    pub item: Reward,
    /// kind 0 when the good has no cost item (ids below 40000)
    pub cost: Reward,
}

pub struct Shop {
    pub goods: BTreeMap<u32, Good>,
    /// store lists 4, 5 and 6 (soul, guild and gem stores) and 7 and 8 (period stores)
    pub soul: Vec<u32>,
    pub guild: Vec<u32>,
    pub vip: Vec<u32>,
    pub period: Vec<u32>,
    /// cash id -> (point id, cash kind, extra point, VIP exp)
    pub cash: BTreeMap<u32, (u32, u32, u32, u32)>,
    /// cash id -> listed price (the cash price, which the shop shows for this client's area)
    pub cash_price: BTreeMap<u32, u32>,
    /// pack (point id) -> lucky bag id
    pub packs: BTreeMap<u32, u32>,
    /// lucky bag id -> (type, contents); type 1 gives everything, 2 to 4 let the player pick one
    pub bags: BTreeMap<u32, (u32, Vec<Reward>)>,
    /// item id -> most one player can hold, from Item_C where it is not 0 (`GData.GetItemMaxStack`)
    pub item_max: BTreeMap<u32, u32>,
    /// item id -> rarity, from Item_C
    pub item_rare: BTreeMap<u32, u32>,
    /// store list 9, the purchase items (music and stickers): item id -> (price, count per buy)
    pub purchase: BTreeMap<u32, (Reward, u32)>,
}

static SHOP: OnceLock<Option<Shop>> = OnceLock::new();

pub fn get() -> Option<&'static Shop> {
    SHOP.get().and_then(Option::as_ref)
}

/// Loads the shop tables once; prints what happened.
pub fn load(dir: &Path) {
    let s = match read(dir) {
        Ok(s) => {
            crate::detail!(
                "shop: {} goods, {} cash products, {} packs, {} lucky bags",
                s.goods.len(),
                s.cash.len(),
                s.packs.len(),
                s.bags.len()
            );
            Some(s)
        }
        Err(e) => {
            crate::detail!("shop: not loaded from {} ({e}); the store will be empty", dir.display());
            None
        }
    };
    let _ = SHOP.set(s);
}

fn item(r: &mut Rd) -> Result<Reward, String> {
    Ok(Reward { kind: r.u8()?, rarity: r.u8()?, pra1: r.u32()?, pra2: r.u32()? })
}

const NONE: Reward = Reward { kind: 0, rarity: 0, pra1: 0, pra2: 0 };

fn read(dir: &Path) -> Result<Shop, String> {
    let file = |name: &str| std::fs::read(dir.join(format!("{name}.bytes"))).map_err(|e| format!("{name}: {e}"));
    let mut goods = BTreeMap::new();

    // Store_C: eleven lists (section 2).
    let b = file("Store_C")?;
    let mut r = Rd { b: &b, p: 0 };
    for list in 0..3 {
        for _ in 0..r.i32()? {
            r.take(if list < 2 { 12 } else { 8 })?;
            r.take(20)?;
        }
    }
    let simple = |r: &mut Rd, goods: &mut BTreeMap<u32, Good>| -> Result<Vec<u32>, String> {
        let mut ids = vec![];
        for _ in 0..r.i32()? {
            let id = r.u16()?;
            let it = item(r)?;
            let (_price, _limit) = (r.u16()?, r.u16()?);
            goods.insert(id, Good { item: it, cost: NONE });
            ids.push(id);
        }
        Ok(ids)
    };
    let soul = simple(&mut r, &mut goods)?;
    let guild = simple(&mut r, &mut goods)?;
    let vip = simple(&mut r, &mut goods)?;
    let mut period = vec![];
    for _ in 0..2 {
        for _ in 0..r.i32()? {
            let id = r.u16()?;
            let _sort = r.u16()?;
            let it = item(&mut r)?;
            let cost = item(&mut r)?;
            let (_price, _limit) = (r.u16()?, r.u16()?);
            goods.insert(id, Good { item: it, cost });
            period.push(id);
        }
    }
    // list 9 (`GData.mPurchaseItemDic`): u16 item id, the price item, u16 count per buy
    let mut purchase = BTreeMap::new();
    for _ in 0..r.i32()? {
        let id = r.u16()? as u32;
        let price = item(&mut r)?;
        purchase.insert(id, (price, r.u16()? as u32));
    }

    // CashFlowData_C
    let b = file("CashFlowData_C")?;
    let mut r = Rd { b: &b, p: 0 };
    let (mut cash, mut cash_price) = (BTreeMap::new(), BTreeMap::new());
    for _ in 0..r.i32()? {
        let (id, point, extra, vip_exp) = (r.u16()?, r.u16()?, r.u32()?, r.u32()?);
        cash_price.insert(id, r.u16()?);
        r.take(6)?; // TWD and USD prices
        let kind = r.u8()?;
        r.take(3)?;
        r.string()?;
        cash.insert(id, (point, kind, extra, vip_exp));
    }

    // Paybag_C: the packs, then the push packs (not sold here).
    let b = file("Paybag_C")?;
    let mut r = Rd { b: &b, p: 0 };
    let mut packs = BTreeMap::new();
    for _ in 0..r.i32()? {
        let id = r.u16()?;
        r.u8()?;
        r.string()?;
        r.take(4)?;
        let bag = r.i32()?;
        r.take(5)?;
        for _ in 0..r.i32()? {
            r.u16()?;
        }
        r.take(4 + 20)?;
        packs.insert(id, bag as u32);
    }

    // Luckybag_C
    let b = file("Luckybag_C")?;
    let mut r = Rd { b: &b, p: 0 };
    let mut bags = BTreeMap::new();
    while r.more()? {
        let id = r.u16()?;
        let kind = r.u8()?;
        r.u16()?;
        r.string()?;
        r.u16()?;
        let mut v = vec![];
        for _ in 0..r.i32()? {
            let it = item(&mut r)?;
            r.u8()?;
            if it.kind != 0 {
                v.push(it);
            }
        }
        bags.insert(id, (kind, v));
    }

    // Item_C: fixed 40-byte records; rarity at byte 4, max stack (u16) at byte 17.
    let b = file("Item_C")?;
    let mut r = Rd { b: &b, p: 0 };
    let (mut item_max, mut item_rare) = (BTreeMap::new(), BTreeMap::new());
    for _ in 0..r.i32()? {
        let id = r.u16()?;
        r.u16()?;
        item_rare.insert(id, r.u8()?);
        r.take(12)?;
        let max = r.u16()?;
        r.take(21)?;
        if max != 0 {
            item_max.insert(id, max);
        }
    }
    Ok(Shop { goods, soul, guild, vip, period, cash, cash_price, packs, bags, item_max, item_rare, purchase })
}

pub fn prize(r: &Reward, times: u32) -> model::Prize {
    // a Cabin bag item (kind 8 with a type) names its id in pra2 and is always one
    let pra2 = if r.kind == 8 && r.pra1 != 0 { r.pra2 } else { r.pra2.saturating_mul(times.max(1)) };
    model::Prize { kind: r.kind, rarity: r.rarity, pra1: r.pra1, pra2 }
}

/// Keeps every currency the shop asks for full (section 3). Run at login, so the client's
/// counts match.
pub fn top_up(p: &mut Player) {
    p.gamept_free = p.gamept_free.max(FULL);
    p.gamept_paid = p.gamept_paid.max(FULL);
    p.guild_pt = p.guild_pt.max(FULL);
    let mut ids = BTreeSet::from([SOUL_ITEM, 22002]);
    ids.extend(crate::alchemy::materials());
    ids.extend(crate::house::needs().items.iter().copied());
    ids.extend(45001..=45004); // Cabin ambience items
    ids.extend(crate::scenario::ticket_items()); // card contract tickets
    ids.extend(crate::chat::cost_items());
    ids.extend(crate::board::cost_items()); // scenario chats of running events
    ids.extend(crate::vote::cost_items()); // vote tickets of running vote events
    ids.extend(crate::ninebox::cost_items()); // puzzle pieces and nine-box items of running events
    ids.extend(crate::quiz::cost_items()); // the running quiz event's step item
    ids.extend(crate::fund::cost_items()); // location level-up items of the running fund event
    ids.extend(crate::buildings::cost_items()); // building level-up items of running build events
    ids.extend(crate::shooting::cost_items()); // Shooting minigame tickets of running events
    ids.extend(crate::music::cost_items()); // music plays and skill level-ups of running music events
    ids.extend(crate::sokoban::cost_items()); // DMMD puzzle door keys
    ids.extend(crate::explore::cost_items()); // DMMD story branch keys
    ids.extend(crate::makeitem::cost_items()); // Item making play items of running events
    ids.extend(crate::growth::items_of(crate::growth::EXP_POTION));
    ids.extend(crate::growth::items_of(crate::growth::GIFT));
    if let Some(s) = get() {
        ids.extend(s.goods.values().filter(|g| g.cost.kind == 4).map(|g| g.cost.pra1));
    }
    for id in ids {
        // a little below the stack limit, so rewards of the same item still fit (the client
        // refuses a claim that would overflow, `GFunction.CheckCommItemCount`)
        let max = crate::mail::stack(id).min(u64::from(u32::MAX)) as u32;
        let target = STOCK.min(max.saturating_sub(max / 100).max(1));
        let n = p.items.entry(id).or_default();
        if *n < target || *n > max.saturating_sub(max / 100) {
            *n = target;
        }
    }
}

/// The balance the client sets after buying store good `id` (`GData.SetStoreResource`, section 2).
/// What a Cabin Market good is paid with: Cabin coins (kind 8), paid or free gems (kind 2), or an item.
fn house_balance(p: &Player, id: u32) -> i64 {
    match crate::house::needs().prices.get(&id) {
        Some(c) if c.kind == 8 => p.house.coins as i64,
        Some(c) if c.kind == 4 => i64::from(p.items.get(&c.pra1).copied().unwrap_or(0)),
        Some(c) if c.kind == 2 && c.pra1 == 2 => p.gamept_paid,
        _ => p.gamept_free,
    }
}

fn store_balance(p: &Player, id: u32) -> i64 {
    if id < 20000 {
        i64::from(p.items.get(&SOUL_ITEM).copied().unwrap_or(0))
    } else if id < 30000 {
        p.guild_pt
    } else if id < 40000 {
        p.gamept_free
    } else {
        match get().and_then(|s| s.goods.get(&id)).map(|g| g.cost) {
            Some(c) if c.kind == 4 => i64::from(p.items.get(&c.pra1).copied().unwrap_or(0)),
            Some(c) if c.kind == 2 && c.pra1 == 2 => p.gamept_paid,
            _ => p.gamept_free,
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Store goods (section 2).

/// The Mojo Mart goods as listed (`vip_recs`).
pub fn vip_recs() -> Vec<mall::ProductRec> {
    get().map_or_else(Vec::new, |s| {
        s.vip.iter().enumerate().map(|(i, &id)| mall::ProductRec { id, count: 0, idx: i as u32 }).collect()
    })
}

/// `GET gs/mall/store` -> `StoreRecResponse`: every good of the soul, guild and gem stores, and
/// every period good until the month ends. Counts stay 0, so no limit is ever reached.
pub async fn store(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    let now = api::now();
    let recs = |ids: &[u32]| -> Vec<mall::ProductRec> {
        ids.iter().enumerate().map(|(i, &id)| mall::ProductRec { id, count: 0, idx: i as u32 }).collect()
    };
    let mut res = mall::StoreRecResponse { expire_unix: next_daily(now), ..Default::default() };
    if let Some(s) = get() {
        res.soul_recs = recs(&s.soul);
        res.guild_recs = recs(&s.guild);
        res.vip_recs = recs(&s.vip);
        (res.last_renew_times, res.first_refill_recs) =
            players.with(id, |p| (crate::vip::renews_today(p, now), p.first_cash.iter().copied().collect()));
        let end = next_monthly(now);
        res.period_products =
            s.period.iter().map(|&product_id| mall::PeriodProduct { expire: end, product_id }).collect();
    }
    Ok(ok(&res))
}

/// `POST gs/mall/store`, `StoreRequest{id, times, idx}` -> `StoreResponse`. Gives the good;
/// takes nothing.
pub async fn buy(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    sell(acc, players, headers, body, false)
}

/// `POST gs/mall/house`: the same for the Cabin Market, whose good ids overlap the store's
/// (LittlehouseStore_C 20001 is Forest Timber, Store_C 20001 a Guild Shop good). The balance sent
/// back is whatever the good is paid with.
pub async fn buy_house(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    sell(acc, players, headers, body, true)
}

fn sell(acc: Accounts, players: Players, headers: HeaderMap, body: Bytes, house: bool) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: mall::StoreRequest = decode(&headers, &body)?;
    let good = if house {
        crate::house::needs().goods.get(&req.id).copied()
    } else {
        get().and_then(|s| s.goods.get(&req.id)).map(|g| g.item)
    };
    let cost = if house { None } else { get().and_then(|s| s.goods.get(&req.id)).map(|g| g.cost) };
    let res = players.with(id, |p| {
        let prizes: Vec<model::Prize> = good.iter().map(|g| prize(g, req.times)).collect();
        for pz in &prizes {
            p.give(pz);
        }
        let missions = if house { crate::house::bought(p, req.id, req.times) } else { vec![] };
        if let Some(c) = &cost {
            crate::scenario_deed::bought(p, c, req.times);
        }
        mall::StoreResponse {
            prizes,
            last_res1: if house { house_balance(p, req.id) } else { store_balance(p, req.id) },
            last_res2: p.gamept_paid,
            count: 0,
            missions,
            scenario_missions: crate::scenario_deed::recs(p),
        }
    });
    if good.is_none() {
        println!("store good {} is not in the tables; nothing given", req.id);
    }
    Ok(ok(&res))
}

// ---------------------------------------------------------------------------------------------
// Daily buys (section 8): gems for energy, Intimacy energy, Cabin energy and a few items, a
// set number of times per game day. No table holds them; the server sends cost, amount and limit.

/// One daily good: `GConst.BUY_KIND_*` id, what one purchase gives, its gem cost and the most
/// purchases per day. Retail values are unknown (no capture); these are the local server's.
struct DailyGood {
    id: u32,
    gives: DailyGives,
    cost: u32,
    limit: u32,
}

#[derive(Clone, Copy)]
enum DailyGives {
    /// a full energy bar (the player's level cap)
    Energy,
    /// a full Intimacy energy bar
    Femdom,
    /// Cabin energy
    HouseEnergy(u32),
    /// an item and how many
    Item(u32, u32),
}

const DAILY_GOODS: [DailyGood; 8] = [
    DailyGood { id: 1, gives: DailyGives::Energy, cost: 50, limit: 10 },
    DailyGood { id: 2, gives: DailyGives::Femdom, cost: 50, limit: 10 },
    // Skip Ticket (`GConst.SKIP_TICKET`)
    DailyGood { id: 3, gives: DailyGives::Item(28001, 1), cost: 10, limit: 50 },
    DailyGood { id: 4, gives: DailyGives::Item(35403, 1), cost: 10, limit: 50 },
    DailyGood { id: 5, gives: DailyGives::HouseEnergy(20), cost: 50, limit: 10 },
    // `GConst.ITEM_HOUSE_TICKET`, then the two Cabin materials
    DailyGood { id: 6, gives: DailyGives::Item(29005, 1), cost: 10, limit: 50 },
    DailyGood { id: 7, gives: DailyGives::Item(29003, 1), cost: 10, limit: 50 },
    DailyGood { id: 8, gives: DailyGives::Item(29004, 1), cost: 10, limit: 50 },
];

/// Daily buy counts, saved with the player; they count for the game day ending at `end`.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct DailyBuys {
    pub end: i64,
    pub counts: BTreeMap<u32, u32>,
}

impl DailyBuys {
    fn count(&self, id: u32, now: i64) -> u32 {
        if now < self.end { self.counts.get(&id).copied().unwrap_or(0) } else { 0 }
    }
}

/// What one purchase of `g` gives this player now (the amount shown and added).
fn daily_amount(p: &Player, g: &DailyGood) -> u32 {
    match g.gives {
        DailyGives::Energy => p.energy_cap(),
        DailyGives::Femdom => p.femdom_cap(),
        DailyGives::HouseEnergy(n) | DailyGives::Item(_, n) => n,
    }
}

/// A daily good's limit: the VIP table's `buyEnergy` and `mopUpBuy` ("Daily energy purchase upper
/// limit", "Daily Express Pass purchase limit") raise the energy and Express pass limits; never
/// below the local ones.
fn daily_limit(p: &Player, g: &DailyGood) -> u32 {
    let v = crate::vip::perks(p);
    let vip = match g.gives {
        DailyGives::Energy => v.buy_energy,
        DailyGives::Item(28001, _) => v.mop_up_buy,
        _ => 0,
    };
    g.limit.max(vip)
}

/// The price of one Express pass (item 28001) at `percent` of the full price, the VIP table's
/// `mopUpCost`: rounded up and never below 1 gem. 0 (VIP 0, which has no row) is the full price.
fn pass_cost(full: u32, percent: u32) -> u32 {
    if percent == 0 || percent >= 100 {
        return full;
    }
    full.saturating_mul(percent).div_ceil(100).max(1)
}

/// A daily good's price in gems for this player now. The Express pass gets the VIP discount
/// (`mopUpCost`); the client shows this price and multiplies it by the count itself, so the VIP
/// discount has to come from the server.
fn daily_cost(p: &Player, g: &DailyGood) -> u32 {
    match g.gives {
        DailyGives::Item(28001, _) => pass_cost(g.cost, crate::vip::perks(p).mop_up_cost),
        _ => g.cost,
    }
}

fn daily_list(p: &Player, now: i64) -> mall::DailyStoreRecResponse {
    use mall::daily_store_rec_response::DailyProduct;
    mall::DailyStoreRecResponse {
        products: DAILY_GOODS
            .iter()
            .map(|g| DailyProduct { id: g.id, cost: daily_cost(p, g), inc_val: daily_amount(p, g), num_limit: daily_limit(p, g) })
            .collect(),
        recs: DAILY_GOODS
            .iter()
            .enumerate()
            .map(|(i, g)| mall::ProductRec { id: g.id, count: p.daily_buys.count(g.id, now), idx: i as u32 })
            .collect(),
        expire_unix: next_daily(now),
    }
}

/// Buys daily good `id` `times` times, as far as today's limit allows; gems are not taken.
/// Returns None for an unknown good or when the limit is reached (nothing given).
fn daily_buy_in(p: &mut Player, id: u32, times: u32, now: i64) -> Option<mall::DailyStoreResponse> {
    let g = DAILY_GOODS.iter().find(|g| g.id == id)?;
    let done = p.daily_buys.count(id, now);
    let times = times.max(1);
    if done.saturating_add(times) > daily_limit(p, g) {
        return None;
    }
    let inc = daily_amount(p, g).saturating_mul(times);
    match g.gives {
        DailyGives::Energy => p.now_energy = p.now_energy.saturating_add(inc),
        DailyGives::Femdom => p.now_femdom = p.now_femdom.saturating_add(inc),
        DailyGives::HouseEnergy(_) => p.house.energy = p.house.energy.saturating_add(inc),
        DailyGives::Item(item, _) => p.give(&model::Prize { kind: 4, rarity: 0, pra1: item, pra2: inc }),
    }
    if now >= p.daily_buys.end {
        p.daily_buys = DailyBuys { end: next_daily(now), counts: BTreeMap::new() };
    }
    let count = done + times;
    p.daily_buys.counts.insert(id, count);
    Some(mall::DailyStoreResponse {
        inc_val: inc,
        last_res1: p.gamept_free,
        last_res2: p.gamept_paid,
        count,
        next_cost: daily_cost(p, g),
    })
}

/// `GET gs/mall/store/daily` -> `DailyStoreRecResponse`: every daily good with today's count;
/// the client picks the one it asked about by id.
pub async fn daily(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    let now = api::now();
    Ok(ok(&players.with(id, |p| daily_list(p, now))))
}

/// `POST gs/mall/store/daily`, `DailyStoreRequest{id, times}` -> `DailyStoreResponse`.
pub async fn daily_buy(
    State(acc): State<Accounts>,
    State(players): State<Players>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: mall::DailyStoreRequest = decode(&headers, &body)?;
    let now = api::now();
    let res = players.with(id, |p| daily_buy_in(p, req.id, req.times, now));
    match res {
        Some(r) => {
            println!("mall/store/daily: good {} x{} -> +{} (count {})", req.id, req.times, r.inc_val, r.count);
            Ok(ok(&r))
        }
        None => {
            println!("mall/store/daily: good {} x{} refused (unknown or over the daily limit)", req.id, req.times);
            Err(api::fail(axum::http::StatusCode::BAD_REQUEST, "daily limit reached"))
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Character fragments (section 4).

/// Fragments one purchase gives, by rarity (`GConst.FRAGMENT_SET_NUM`, section 4).
const FRAGMENT_SET: [u32; 4] = [1, 1, 1, 1];

/// `POST gs/mall/char_crystal`, `CharacterCrystalRequest{id, times}` -> `CharacterCrystalResponse`.
pub async fn fragments(
    State(acc): State<Accounts>,
    State(players): State<Players>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: mall::CharacterCrystalRequest = decode(&headers, &body)?;
    let rarity = ((req.id / 1000) % 10).min(3) as usize;
    let n = FRAGMENT_SET[rarity].saturating_mul(req.times.max(1));
    let res = players.with(id, |p| {
        let mut over = 0;
        let gc = crate::gacha::grant(p, 100_000 + req.id, n, &mut over);
        mall::CharacterCrystalResponse {
            last_crys: gc.last_crystal_a,
            last_res: p.items.get(&22002).copied().unwrap_or(0),
            count: 0,
        }
    });
    Ok(ok(&res))
}

/// `POST gs/mall/char_crystal/exchange`, `CharacterCrystalExchangeRequest{infos{id, num}}`
/// (Galleria, Fragment Conversion): the fragments of maxed allies become Memory Crystals.
pub async fn fragment_exchange(
    State(acc): State<Accounts>,
    State(players): State<Players>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: mall::CharacterCrystalExchangeRequest = decode(&headers, &body)?;
    let res = players.with(id, |p| exchange_fragments(p, &req.infos));
    Ok(ok(&res))
}

fn exchange_fragments(
    p: &mut Player,
    infos: &[mall::character_crystal_exchange_request::ExchangeInfo],
) -> mall::CharacterCrystalExchangeResponse {
    let mut gain = 0u32;
    for info in infos {
        let cid = info.id % 100_000;
        if let Some(c) = p.chars.get_mut(&cid) {
            let n = info.num.min(c.crystal);
            c.crystal -= n;
            gain += n * crate::gacha::crystals_per_fragment(cid);
        }
    }
    let total = p.items.entry(crate::gacha::MEMORY_CRYSTAL).or_default();
    *total = total.saturating_add(gain);
    println!("mall/char_crystal/exchange: {} allies -> {gain} crystals", infos.len());
    mall::CharacterCrystalExchangeResponse { gain_res: gain, last_res: *total }
}

// ---------------------------------------------------------------------------------------------
// Packs (section 5).

/// `POST gs/moneyflow/pt_get`, `GetChannelPointRequest` -> `GetChannelPointResponse`: a full
/// platform balance, so every pack can be bought.
pub async fn points(State(acc): State<Accounts>, headers: HeaderMap) -> Reply {
    player_id(&acc, &headers)?;
    Ok(ok(&moneyflow::GetChannelPointResponse { result: "0000".into(), reason: String::new(), point: FULL }))
}

/// What cash product `cash_id` gives. A gem pack (kind 0) gives its point id in Sorcery Gems (the
/// 100 Sorcery Gems pack has point id 100), and its extra point in Spirit Gems only the first time
/// it is bought ("One-Time-Only", "First Time Bonus"); the purchase is recorded by point id for
/// `first_refill_recs`, the key `UI_Shop.ReceiveCashBuy` uses. Other products give their lucky bag.
fn cash_contents(p: &mut Player, product: Option<(u32, u32, u32, u32)>) -> Vec<model::Prize> {
    match product {
        Some((point, 0, extra, _)) => {
            let first = p.first_cash.insert(point);
            vec![
                model::Prize { kind: 2, rarity: 5, pra1: 2, pra2: point },
                model::Prize { kind: 2, rarity: 5, pra1: 1, pra2: if first { extra } else { 0 } },
            ]
            .into_iter()
            .filter(|p| p.pra2 > 0)
            .collect()
        }
        Some((point, _, _, _)) => get()
            .and_then(|s| s.bags.get(s.packs.get(&point).unwrap_or(&point)))
            .map(|(_, v)| v.iter().map(|r| prize(r, 1)).collect())
            .unwrap_or_default(),
        None => vec![],
    }
}

/// `POST gs/moneyflow/exchange`, `ExchangePoint{product_id}` -> `ExchangePointResponse`. The pack's
/// contents go to the mailbox, as on the live game.
pub async fn exchange(
    State(acc): State<Accounts>,
    State(players): State<Players>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: moneyflow::ExchangePoint = decode(&headers, &body)?;
    let product = get().and_then(|s| s.cash.get(&req.product_id)).copied();
    let res = players.with(id, |p| {
        // a monthly pass (kind 2, its point id): kept by the server, rewards given directly
        let pass = matches!(product, Some((point, 2, _, _)) if crate::pass::buy(p, point, crate::api::now()));
        let contents = if pass { vec![] } else { cash_contents(p, product) };
        crate::firstpay::start(p, crate::api::now());
        // a step-up pack's start pack opens its stages (specs/shop.md section 10)
        if let Some((point, ..)) = product {
            crate::phasepack::bought(p, point, crate::api::now());
        }
        if contents.is_empty() && !pass {
            println!("cash product {} has no known contents; nothing sent", req.product_id);
        }
        if !contents.is_empty() {
            crate::mail::send(p, "Shop purchase", "Your pack from the shop. Free on the local server.", contents);
        }
        // the client adds the product's VIP exp itself (`GFunction.AddVipExp`); keep the save level
        if let Some((_, _, _, vip_exp)) = product.filter(|c| c.3 > 0) {
            crate::vip::add_exp(p, vip_exp);
        }
        // spending rewards count the listed price as if it had been paid (specs/shop.md section 11)
        let price = get().and_then(|s| s.cash_price.get(&req.product_id)).copied().unwrap_or(0);
        crate::spending::add(p, price, crate::api::now());
        p.mail_sn += 1;
        moneyflow::ExchangePointResponse {
            result: "0000".into(),
            paid_point: p.gamept_paid,
            free_point: p.gamept_free,
            point: FULL as u32,
            paybag_kind: product.map(|c| c.1).unwrap_or(0),
            paybag_buytimes: 0,
            transaction_sn: format!("local-{}", p.mail_sn),
            pay_login_bonus: crate::firstpay::recs(p),
            accumulate_cost: crate::spending::recs(p, crate::api::now()),
            ..Default::default()
        }
    });
    Ok(ok(&res))
}

// ---------------------------------------------------------------------------------------------
// Purchase items: BGM discs (section 12).

/// Buys purchase item `id` `times` times: takes the price, gives the item. Returns the new count of
/// the item and what is left of the price item.
fn buy_item_in(p: &mut Player, purchase: &BTreeMap<u32, (Reward, u32)>, id: u32, times: u32) -> Result<(u32, i64), &'static str> {
    let &(price, per) = purchase.get(&id).ok_or("not a purchase item")?;
    let times = times.max(1);
    let cost = u64::from(price.pra2) * u64::from(times);
    let left = match price.kind {
        4 => {
            let have = p.items.entry(price.pra1).or_default();
            if u64::from(*have) < cost {
                return Err("not enough of the price item");
            }
            *have -= cost as u32;
            i64::from(*have)
        }
        2 => {
            // Spirit Gems (pra1 1) or Sorcery Gems (pra1 2)
            let have = if price.pra1 == 2 { &mut p.gamept_paid } else { &mut p.gamept_free };
            if (*have as u64) < cost {
                return Err("not enough gems");
            }
            *have -= cost as i64;
            *have
        }
        _ => return Err("price kind not known"),
    };
    p.give(&model::Prize { kind: 4, rarity: 0, pra1: id, pra2: per * times });
    Ok((p.items.get(&id).copied().unwrap_or(0), left))
}

/// `POST gs/mall/store/item`, `BuyItemRequest{id, times}` -> `BuyItemResponse{last_num, last_res1,
/// last_res2}`: the item's new count, the price item's balance (`GData.SetPurchaseItemResource`) and
/// the Sorcery Gems (`TPlayerData.RealMoneyPaid`). Sent by the music and sticker popup
/// (`UI_PurchaseItem`).
pub async fn buy_item(
    State(acc): State<Accounts>,
    State(players): State<Players>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: mall::BuyItemRequest = decode(&headers, &body)?;
    let Some(s) = get() else { return Err(fail(StatusCode::SERVICE_UNAVAILABLE, "no store table")) };
    let res = players.with(id, |p| {
        buy_item_in(p, &s.purchase, req.id, req.times).map(|(last_num, last_res1)| mall::BuyItemResponse {
            last_num,
            last_res1,
            last_res2: p.gamept_paid,
        })
    });
    match res {
        Ok(r) => Ok(ok(&r)),
        Err(why) => {
            println!("store item {}: {why}", req.id);
            Err(fail(StatusCode::BAD_REQUEST, why))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn purchase_items_take_their_price() {
        let mut p = Player::default();
        let purchase = BTreeMap::from([(62003, (Reward { kind: 4, rarity: 0, pra1: SOUL_ITEM, pra2: 500 }, 1))]);
        p.items.insert(SOUL_ITEM, 1200);
        assert_eq!(buy_item_in(&mut p, &purchase, 62003, 2), Ok((2, 200)));
        assert_eq!(buy_item_in(&mut p, &purchase, 62003, 1), Err("not enough of the price item"));
        assert_eq!(buy_item_in(&mut p, &purchase, 1, 1), Err("not a purchase item"));
        assert_eq!(p.items[&62003], 2);
    }

    #[test]
    fn reads_the_purchase_items() {
        let Ok(s) = read(Path::new("../local/tables")) else { return };
        assert_eq!(s.purchase.len(), 24);
        let (price, per) = s.purchase[&62003];
        assert_eq!((price.kind, price.pra1, price.pra2, per), (4, SOUL_ITEM, 500, 1));
    }

    #[test]
    fn reads_the_listed_cash_prices() {
        let Ok(s) = read(Path::new("../local/tables")) else { return };
        // 100 Sorcery Gems, 1 Sorcery Gem, Grand Sorcerer's Club (area 11), and the area 12 100 pack
        assert_eq!([s.cash_price[&1001], s.cash_price[&1006], s.cash_price[&1011], s.cash_price[&2001]], [7298, 74, 224, 14580]);
    }

    #[test]
    fn gem_packs_give_their_gems_and_the_bonus_once() {
        let mut p = Player::default();
        // the 100 Sorcery Gems pack: point id 100, extra 20000
        let pack = Some((100, 0, 20000, 5838));
        let first = cash_contents(&mut p, pack);
        assert_eq!(first.iter().map(|z| (z.pra1, z.pra2)).collect::<Vec<_>>(), vec![(2, 100), (1, 20000)]);
        let again = cash_contents(&mut p, pack);
        assert_eq!(again.iter().map(|z| (z.pra1, z.pra2)).collect::<Vec<_>>(), vec![(2, 100)]);
        assert!(p.first_cash.contains(&100));
    }

    #[test]
    fn fragments_become_crystals_by_rarity() {
        use mall::character_crystal_exchange_request::ExchangeInfo;
        let mut p = Player::default();
        p.chars.insert(10003, crate::player::Char { crystal: 20, ..Default::default() });
        p.chars.insert(12008, crate::player::Char { crystal: 20, ..Default::default() });
        p.items.insert(crate::gacha::MEMORY_CRYSTAL, 100);
        let r = exchange_fragments(&mut p, &[ExchangeInfo { id: 10003, num: 20 }, ExchangeInfo { id: 12008, num: 30 }]);
        assert_eq!((r.gain_res, r.last_res), (60, 160));
        assert_eq!((p.chars[&10003].crystal, p.chars[&12008].crystal), (0, 0));
    }

    #[test]
    fn daily_buys_count_per_day_and_stop_at_the_limit() {
        let mut p = Player::default();
        let now = 1_800_000_000;
        // skip tickets (kind 3): limit 50
        let r = daily_buy_in(&mut p, 3, 48, now).unwrap();
        assert_eq!((r.inc_val, r.count, p.items[&28001]), (48, 48, 48));
        assert!(daily_buy_in(&mut p, 3, 3, now).is_none());
        let r = daily_buy_in(&mut p, 3, 2, now).unwrap();
        assert_eq!((r.count, p.items[&28001]), (50, 50));
        assert!(daily_buy_in(&mut p, 3, 1, now).is_none());
        assert!(daily_buy_in(&mut p, 99, 1, now).is_none());
        let list = daily_list(&p, now);
        assert_eq!(list.products.len(), 8);
        assert_eq!(list.recs.iter().find(|r| r.id == 3).map(|r| r.count), Some(50));
        assert_eq!(list.expire_unix, next_daily(now));
        // the next game day starts from 0
        let tomorrow = next_daily(now);
        assert_eq!(daily_list(&p, tomorrow).recs.iter().find(|r| r.id == 3).map(|r| r.count), Some(0));
        let r = daily_buy_in(&mut p, 3, 1, tomorrow).unwrap();
        assert_eq!(r.count, 1);
        // energy: one purchase is a full bar
        let before = p.now_energy;
        let r = daily_buy_in(&mut p, 1, 1, tomorrow).unwrap();
        assert_eq!(p.now_energy, before + r.inc_val);
        assert_eq!(r.inc_val, p.energy_cap());
    }

    #[test]
    fn express_pass_price_follows_the_vip_percent() {
        // VIP 0 has no row: full price
        assert_eq!(pass_cost(10, 0), 10);
        // VIP 1 to 15 (`mopUpCost` 100, 85, ..., 13), local full price 10 gems
        let pct = [100, 85, 80, 65, 60, 55, 50, 45, 40, 35, 30, 25, 20, 16, 13];
        let got: Vec<u32> = pct.iter().map(|&n| pass_cost(10, n)).collect();
        assert_eq!(got, [10, 9, 8, 7, 6, 6, 5, 5, 4, 4, 3, 3, 2, 2, 2]);
        assert_eq!(pass_cost(100, 13), 13);
        assert_eq!(pass_cost(1, 13), 1);
        // only the Express pass is discounted; at VIP 0 it is the full price
        let p = Player::default();
        let pass = DAILY_GOODS.iter().find(|g| g.id == 3).unwrap();
        let energy = DAILY_GOODS.iter().find(|g| g.id == 1).unwrap();
        assert_eq!((daily_cost(&p, pass), daily_cost(&p, energy)), (pass.cost, energy.cost));
    }

    #[test]
    fn balances_follow_the_id_ranges() {
        let mut p = Player::default();
        p.items.insert(SOUL_ITEM, 7);
        p.guild_pt = 8;
        p.gamept_free = 9;
        assert_eq!((store_balance(&p, 10001), store_balance(&p, 20001), store_balance(&p, 30001)), (7, 8, 9));
    }
}
