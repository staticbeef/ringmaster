//! Scenario cards (specs/scenario_cards.md): the cards shown by the home Project button, their
//! fragments, fusion and rank-ups, the favourite and second-picture flags, card prizes (kind 16)
//! and the card contract (`gacha/scenario`).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};

use crate::accounts::Accounts;
use crate::api::{self, decode, fail, ok};
use crate::pb::{gacha, item, model};
use crate::player::{Player, Players, Reply, player_id};
use crate::tables::Rd;

/// Fragments a card takes to reach rank 1 (fusion), 2 and 3 (`GConst.SCENARIO_CARD_FRAGMENTS`;
/// fusion's 60 was seen in game, the other two in the Breakthrough screen).
pub const FRAGMENTS: [u32; 3] = [60, 60, 180];
/// The top rank (`SCENARIO_CARD_RANK_MAX`).
pub const RANK_MAX: u32 = 3;
/// Fragments a duplicate card turns into (`SCENARIO_CARD_TO_FRAGMENTS_COUNT`).
const CARD_TO_FRAGMENTS: u32 = 60;
/// Item A: each fragment over the cap becomes 5 of it (`SCENARIO_FRAGMENTS_TO_ITEMA_COUNT`).
pub const ITEM_A: u32 = 22003;
const FRAGMENT_TO_ITEM_A: u32 = 5;
/// Item B: 5 come with every duplicate card below the top rank (`SCENARIO_CARD_BONUS_ITEMB_COUNT`).
pub const ITEM_B: u32 = 22004;
const DUPLICATE_ITEM_B: u32 = 5;
/// The item a rank-up's `candy` count is paid in (`CustomProtocol.RankUpScenarioCard` reply).
pub const CANDY: u32 = 31601;

/// A card in the save. `flag` bit 0 is favourite, bit 1 the second picture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Card {
    pub rank: u32,
    pub shard: u32,
    pub flag: u32,
}

/// A card contract's record (`ScenarioCardGachaRec`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rec {
    /// contracts drawn in all
    pub count: u32,
    /// contracts since the last pick-up card
    pub pity: u32,
    pub step: u32,
}

/// Most fragments a card can hold at a rank (`TScenarioCardSave.FragmentsMax`).
pub fn fragments_max(rank: u32) -> u32 {
    match rank {
        0 => 300,
        1 => 300 - FRAGMENTS[0],
        2 => FRAGMENTS[2],
        _ => 0,
    }
}

/// A rank's row of ScenarioRank_C: the candy a rank-up to it costs and the rewards it gives.
#[derive(Clone, Debug, Default)]
pub struct RankRow {
    pub candy: u32,
    pub rewards: Vec<model::Prize>,
}

/// A card contract (ScenarioGacha_C, `TCardGachaData`).
#[derive(Clone, Debug, Default)]
pub struct Banner {
    pub id: u32,
    pub guarantee: u32,
    pub step: u32,
    pub price: u32,
    pub guarantee_count: u32,
    pub limit_count: u32,
    pub bonus: Option<model::Prize>,
    pub start: i64,
    pub end: i64,
}

/// One odds row (ScenarioProp_C, `TCardGachaProbSubData`). The row's grand-prize and pick-up
/// flags are skipped: the pick-up flag only shows a badge on the Rates page, and neither picks the
/// tier.
#[derive(Clone, Debug)]
pub struct Odd {
    pub reward: model::Prize,
    pub prob: u32,
}

impl Odd {
    /// The row's tier, as the Rates page groups rows (`UI_ScenarioCardGacha.CalculateProbability`)
    /// and as ScenarioPity_C's `rate0` to `rate2` weigh them: 0 general items, 1 card fragments,
    /// 2 the card (the Visual) itself.
    fn tier(&self) -> usize {
        match self.reward.kind {
            16 if self.reward.pra1 > 100_000 => 1,
            16 => 2,
            _ => 0,
        }
    }
}

#[derive(Debug, Default)]
pub struct Table {
    /// card id -> set id
    pub cards: BTreeMap<u32, u32>,
    /// (card id, rank) -> row
    pub ranks: BTreeMap<(u32, u32), RankRow>,
    pub banners: BTreeMap<u32, Banner>,
    /// banner id -> odds
    pub odds: BTreeMap<u32, Vec<Odd>>,
    /// guarantee id -> rows of (from contract, [items, fragments, card] out of 1,000,000)
    pub pity: BTreeMap<u32, Vec<(u32, [u32; 3])>>,
    /// price id -> [(contracts, cost item, cost count)]
    pub prices: BTreeMap<u32, Vec<(u32, u32, u32)>>,
}

static TABLE: OnceLock<Table> = OnceLock::new();

fn table() -> &'static Table {
    TABLE.get_or_init(Table::default)
}

fn prize(r: &mut Rd) -> Result<model::Prize, String> {
    Ok(model::Prize { kind: r.u8()?, rarity: r.u8()?, pra1: r.u32()?, pra2: r.u32()? })
}

fn read_cards(b: &[u8], t: &mut Table) -> Result<(), String> {
    let mut r = Rd { b, p: 0 };
    for _ in 0..r.i32()? {
        r.take(5)?; // card type: id, string, picture
    }
    for _ in 0..r.i32()? {
        r.take(5)?; // card set: id, sort, background
    }
    for _ in 0..r.i32()? {
        let id = r.u16()?;
        let set = r.u16()?;
        r.take(8)?; // type, sort, rare, two backgrounds
        t.cards.insert(id, set);
    }
    Ok(())
}

fn read_ranks(b: &[u8], t: &mut Table) -> Result<(), String> {
    let mut r = Rd { b, p: 0 };
    for _ in 0..r.i32()? {
        let id = r.u16()?;
        let level = r.u8()?;
        let candy = r.u16()?;
        let mut rewards = vec![];
        for _ in 0..3 {
            let p = prize(&mut r)?;
            if p.kind != 0 {
                rewards.push(p);
            }
        }
        t.ranks.insert((id, level), RankRow { candy, rewards });
    }
    Ok(())
}

fn read_banners(b: &[u8], t: &mut Table) -> Result<(), String> {
    let mut r = Rd { b, p: 0 };
    for _ in 0..r.i32()? {
        let id = r.u16()?;
        let _sort = r.u16()?;
        let _banner = r.u16()?;
        let guarantee = r.u8()?;
        let step = r.u16()?;
        let price = r.u16()?;
        let _target = r.u8()?;
        let guarantee_count = r.u16()?;
        let limit_count = r.u16()?;
        let _store = r.u16()?;
        let bonus = Some(prize(&mut r)?).filter(|p| p.kind != 0);
        let (start, end) = (r.date()?, r.date()?);
        t.banners.insert(id, Banner { id, guarantee, step, price, guarantee_count, limit_count, bonus, start, end });
    }
    Ok(())
}

fn read_odds(b: &[u8], t: &mut Table) -> Result<(), String> {
    let mut r = Rd { b, p: 0 };
    while r.p < b.len() {
        for _ in 0..r.i32()? {
            let id = r.u16()?;
            let _show = r.string()?;
            let _target = r.string()?;
            let _info = r.u32()?;
            let mut v = vec![];
            for _ in 0..r.i32()? {
                let _sort = r.u16()?;
                let reward = prize(&mut r)?;
                let prob = r.u32()?;
                let (_grand, _pick_up) = (r.u8()?, r.u8()?);
                v.push(Odd { reward, prob });
            }
            t.odds.insert(id, v);
        }
    }
    Ok(())
}

fn read_pity(b: &[u8], t: &mut Table) -> Result<(), String> {
    let mut r = Rd { b, p: 0 };
    for _ in 0..r.i32()? {
        let id = r.u8()?;
        let _show = r.u8()?;
        let mut rows = vec![];
        for _ in 0..r.i32()? {
            rows.push((r.u8()?, [r.u32()?, r.u32()?, r.u32()?]));
        }
        rows.sort_by_key(|x| x.0);
        t.pity.insert(id, rows);
    }
    Ok(())
}

/// RoulettePrice_C (`GData.LoadItemGachaPriceData`): the card contracts' price rows are machines
/// 30001 and up. Each machine has two buttons: (contracts, price group, use kind, item, store).
fn read_prices(b: &[u8], t: &mut Table) -> Result<(), String> {
    let mut r = Rd { b, p: 0 };
    let mut machines = vec![];
    for _ in 0..r.i32()? {
        let id = r.u16()?;
        let _free = r.u16()?;
        let mut btns = vec![];
        for _ in 0..2 {
            let (count, group, kind, item, _store) = (r.u8()?, r.u16()?, r.u8()?, r.u32()?, r.u16()?);
            btns.push((count, group, kind, item));
        }
        r.take(5)?; // goTo
        machines.push((id, btns));
    }
    let mut groups = BTreeMap::new();
    for _ in 0..r.i32()? {
        let group = r.u16()?;
        let (_step, _discount, _count) = (r.u8()?, r.u16()?, r.u16()?);
        groups.entry(group).or_insert(r.u16()?);
    }
    for (id, btns) in machines {
        let v = btns
            .into_iter()
            .filter(|b| b.2 == 4 && b.0 > 0)
            .map(|(count, group, _, item)| (count, item, groups.get(&group).copied().unwrap_or(count)))
            .collect();
        t.prices.insert(id, v);
    }
    Ok(())
}

pub fn read(dir: &Path) -> Result<Table, String> {
    let file = |n: &str| std::fs::read(dir.join(format!("{n}.bytes"))).map_err(|e| format!("{n}: {e}"));
    let mut t = Table::default();
    read_cards(&file("ScenarioCard_C")?, &mut t)?;
    read_ranks(&file("ScenarioRank_C")?, &mut t)?;
    read_banners(&file("ScenarioGacha_C")?, &mut t)?;
    read_odds(&file("ScenarioProp_C")?, &mut t)?;
    read_pity(&file("ScenarioPity_C")?, &mut t)?;
    read_prices(&file("RoulettePrice_C")?, &mut t)?;
    Ok(t)
}

pub fn load(dir: &Path, reruns: &Path) {
    match read(dir) {
        Ok(mut t) => {
            if let Ok(text) = std::fs::read_to_string(reruns) {
                for line in apply_reruns(&mut t, &text) {
                    crate::detail!("card contract reruns: {line}");
                }
            }
            crate::detail!("scenario cards: {} cards, {} card contracts", t.cards.len(), t.banners.len());
            let _ = TABLE.set(t);
        }
        Err(e) => crate::detail!("scenario cards: not loaded ({e})"),
    }
}

/// The items card contracts are paid with (their RoulettePrice_C buttons), kept full at login.
pub fn ticket_items() -> Vec<u32> {
    let Some(t) = TABLE.get() else { return vec![] };
    t.banners.values().filter_map(|b| t.prices.get(&b.price)).flatten().map(|&(_, item, _)| item).filter(|&i| i > 0).collect()
}

/// `card_contracts` in `local/reruns.json` (specs/events.md section 12): each listed card
/// contract's start moves to `start` (game-local `YYYY-MM-DD HH:MM`) and its end keeps the length.
/// `tools/patch_tables.py` moves the client's ScenarioGacha_C rows the same way.
fn apply_reruns(t: &mut Table, text: &str) -> Vec<String> {
    #[derive(serde::Deserialize)]
    struct Move {
        id: u32,
        start: String,
    }
    #[derive(serde::Deserialize)]
    struct File {
        #[serde(default)]
        card_contracts: Vec<Move>,
    }
    let file: File = match serde_json::from_str(text) {
        Ok(f) => f,
        Err(e) => return vec![format!("not read ({e})")],
    };
    let mut out = vec![];
    let mut seen = std::collections::BTreeSet::new();
    for m in file.card_contracts {
        let Some(b) = t.banners.get_mut(&m.id) else {
            out.push(format!("{}: no such card contract, skipped", m.id));
            continue;
        };
        if !seen.insert(m.id) {
            out.push(format!("{}: listed twice, skipped", m.id));
            continue;
        }
        if b.start == 0 {
            out.push(format!("{}: undated, skipped", m.id));
            continue;
        }
        let Some(start) = crate::event::parse_local(&m.start) else {
            out.push(format!("{}: start {:?} is not YYYY-MM-DD HH:MM, skipped", m.id, m.start));
            continue;
        };
        let len = b.end - b.start;
        b.start = start;
        b.end = start + len;
        out.push(format!("{} moved to start {}, open {:.1} days", m.id, m.start, len as f64 / 86400.0));
    }
    out
}

/// Adds a card prize as `GFunction.AddRewardScenarioCard` does: `pra1` up to 100000 is a card,
/// above it `pra1 % 100000`'s fragments, `count` of them. Returns the Item A it turned into.
pub fn add(p: &mut Player, pra1: u32, count: u32) -> u32 {
    let id = pra1 % 100_000;
    let c = p.cards.entry(id).or_default();
    let mut item_a = 0;
    let mut item_b = 0;
    // keeps up to the rank's cap and returns the Item A the rest becomes
    let keep = |c: &mut Card, total: u32| {
        let max = fragments_max(c.rank);
        c.shard = total.min(max);
        total.saturating_sub(max) * FRAGMENT_TO_ITEM_A
    };
    if pra1 <= 100_000 {
        for _ in 0..count.max(1) {
            match c.rank {
                0 => {
                    c.rank = 1;
                    let s = c.shard;
                    item_a += keep(c, s);
                }
                r if r < RANK_MAX => {
                    let s = c.shard + CARD_TO_FRAGMENTS;
                    item_a += keep(c, s);
                    item_b += DUPLICATE_ITEM_B;
                }
                _ => item_a += 300,
            }
        }
    } else if c.rank < RANK_MAX {
        let s = c.shard.saturating_add(count);
        item_a += keep(c, s);
    } else {
        item_a += count.saturating_mul(FRAGMENT_TO_ITEM_A);
    }
    for (it, n) in [(ITEM_A, item_a), (ITEM_B, item_b)] {
        if n > 0 {
            let e = p.items.entry(it).or_default();
            *e = e.saturating_add(n);
        }
    }
    item_a
}

pub fn to_pb(id: u32, c: &Card) -> model::ScenarioCard {
    model::ScenarioCard { id, rank: c.rank, shard: i64::from(c.shard), flag: c.flag }
}

/// The login bag's cards.
pub fn bag(p: &Player) -> Vec<model::ScenarioCard> {
    p.cards.iter().map(|(id, c)| to_pb(*id, c)).collect()
}

/// Raises a card to `rank` (the next one): fusion at rank 1. Takes the fragments and the rank row's
/// candy, gives its rewards (the client adds them itself), and returns the card.
fn rank_up_in(t: &Table, p: &mut Player, id: u32, rank: u32) -> Result<Card, &'static str> {
    let c = p.cards.get(&id).copied().unwrap_or_default();
    if !t.cards.contains_key(&id) {
        return Err("no such card");
    }
    if rank != c.rank + 1 || rank > RANK_MAX {
        return Err("not the next rank");
    }
    let need = FRAGMENTS[rank as usize - 1];
    if c.shard < need {
        return Err("not enough fragments");
    }
    let row = t.ranks.get(&(id, rank)).cloned().unwrap_or_default();
    let have = p.items.get(&CANDY).copied().unwrap_or(0);
    if have < row.candy {
        return Err("not enough materials");
    }
    if row.candy > 0 {
        p.items.insert(CANDY, have - row.candy);
    }
    let card = Card { rank, shard: c.shard - need, flag: c.flag };
    p.cards.insert(id, card);
    for r in &row.rewards {
        p.give(r);
    }
    Ok(card)
}

/// `POST gs/item/scenario_card/rankup`, `ScenarioCardRankUpRequest{id, rank}`.
pub async fn rank_up(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: item::ScenarioCardRankUpRequest = decode(&headers, &body)?;
    let card = players
        .with(id, |p| rank_up_in(table(), p, req.id, req.rank))
        .map_err(|e| fail(StatusCode::BAD_REQUEST, e))?;
    Ok(ok(&item::ScenarioCardRankUpResponse { scenario_card: Some(to_pb(req.id, &card)) }))
}

/// `POST gs/item/scenario_card/flag`, `ScenarioCardFlagRequest{id, flag_idx, set}`: bit 0
/// favourite, bit 1 second picture. No reply body.
pub async fn flag(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: item::ScenarioCardFlagRequest = decode(&headers, &body)?;
    if req.flag_idx > 1 {
        return Err(fail(StatusCode::BAD_REQUEST, "unknown flag"));
    }
    players.with(id, |p| match p.cards.get_mut(&req.id).filter(|c| c.rank > 0) {
        Some(c) => {
            let bit = 1 << req.flag_idx;
            c.flag = if req.set { c.flag | bit } else { c.flag & !bit };
            Ok(ok(&()))
        }
        None => Err(fail(StatusCode::BAD_REQUEST, "card not owned")),
    })
}

/// `POST gs/item/scenario_card/watch`, `ScenarioCardWatchRequest{id, rank}`: the client plays a
/// rank's story after this succeeds. Nothing is kept.
pub async fn watch(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: item::ScenarioCardWatchRequest = decode(&headers, &body)?;
    let rank = players.with(id, |p| p.cards.get(&req.id).map_or(0, |c| c.rank));
    if req.rank == 0 || req.rank > rank {
        return Err(fail(StatusCode::BAD_REQUEST, "that story is locked"));
    }
    Ok(ok(&()))
}

fn is_open(b: &Banner, now: i64) -> bool {
    (b.start == 0 && b.end == 0) || (b.start <= now && now < b.end)
}

/// The card contract records for `gacha/rec`.
pub fn recs(p: &Player) -> Vec<gacha::ScenarioCardGachaRec> {
    p.card_gacha
        .iter()
        .map(|(id, r)| gacha::ScenarioCardGachaRec { id: *id, count: r.count, pity_cnt: r.pity, step_cnt: r.step, ..Default::default() })
        .collect()
}

/// One card contract (specs/scenario_cards.md "Card contract odds (phase 6)"). The pity row picks
/// a tier by its three weights (general items, fragments, card: 92%, 7.5%, 0.5%, which are exactly
/// the tier sums of every contract's `prob` rows, so each row comes at the chance the Rates page
/// shows), then a row of that tier by `prob`. The card is certain on the guarantee count'th
/// contract since the last card (the pity row from 100 and the banner's `guaranteeCount`), and a
/// card starts the count again.
fn draw_one(t: &Table, b: &Banner, rec: &mut Rec) -> model::Prize {
    let odds = t.odds.get(&b.id).map(Vec::as_slice).unwrap_or_default();
    let pos = rec.pity + 1;
    let weights = t
        .pity
        .get(&b.guarantee)
        .and_then(|rows| rows.iter().rev().find(|r| r.0 <= pos).map(|r| r.1))
        .unwrap_or([1, 0, 0]);
    let weights = if b.guarantee_count > 0 && pos >= b.guarantee_count { [0, 0, 1] } else { weights };
    let mut x = crate::gacha::roll(weights.iter().sum());
    let mut want = 0;
    for (i, w) in weights.iter().enumerate() {
        if x < *w {
            want = i;
            break;
        }
        x -= w;
    }
    let mut pool: Vec<&Odd> = odds.iter().filter(|o| o.tier() == want).collect();
    if pool.is_empty() {
        pool = odds.iter().collect();
    }
    let mut x = crate::gacha::roll(pool.iter().map(|o| o.prob).sum());
    let mut got = pool.last().map(|o| (*o).clone());
    for o in &pool {
        if x < o.prob {
            got = Some((*o).clone());
            break;
        }
        x -= o.prob;
    }
    let got = got.map(|o| (o.reward, o.tier() == 2)).unwrap_or_default();
    rec.count += 1;
    rec.pity = if got.1 { 0 } else { rec.pity + 1 };
    got.0
}

/// Gives one card contract result the way the client counts it (`GFunction.GetCardGachaResult`):
/// like any card prize, except that every card drawn (new, duplicate or at the top rank) brings 5
/// Item B, which the Rates page text also states; a duplicate gets no second 5.
fn give_result(p: &mut Player, got: &model::Prize) {
    if got.kind != 16 || got.pra1 >= 100_000 {
        p.give(got);
        return;
    }
    let rank = p.cards.get(&(got.pra1 % 100_000)).map_or(0, |c| c.rank);
    add(p, got.pra1, 1);
    if rank == 0 || rank >= RANK_MAX {
        let e = p.items.entry(ITEM_B).or_default();
        *e = e.saturating_add(DUPLICATE_ITEM_B);
    }
}

/// Draws `times` card contracts: charges the price item, gives the results, the banner's bonus
/// reward per contract (1 Item A in every contract; the client adds `bonusReward` times the count
/// itself after the results, and the Rates page text promises 1 per contract) and step rewards.
fn draw_in(t: &Table, p: &mut Player, req: &gacha::ScenarioCardGachaRequest, now: i64) -> Result<gacha::ScenarioCardGachaResponse, &'static str> {
    let b = t.banners.get(&req.id).ok_or("no such contract")?;
    if !is_open(b, now) {
        return Err("this contract is closed");
    }
    if req.free {
        return Err("no free contracts");
    }
    let (_, item, cost) = *t
        .prices
        .get(&b.price)
        .and_then(|v| v.iter().find(|x| x.0 == req.times))
        .ok_or("that many contracts can't be drawn")?;
    let mut rec = p.card_gacha.get(&req.id).cloned().unwrap_or_default();
    if b.limit_count > 0 && rec.count + req.times > b.limit_count {
        return Err("contract limit reached");
    }
    let have = p.items.get(&item).copied().unwrap_or(0);
    if have < cost {
        return Err("not enough tickets");
    }
    p.items.insert(item, have - cost);

    let steps = crate::tables::get().and_then(|tb| tb.steps.get(&b.step));
    let mut results = vec![];
    let mut step_prizes = vec![];
    for _ in 0..req.times {
        let got = draw_one(t, b, &mut rec);
        give_result(p, &got);
        results.push(got);
        if let Some(bonus) = &b.bonus {
            p.give(bonus);
        }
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
    p.card_gacha.insert(req.id, rec.clone());
    Ok(gacha::ScenarioCardGachaResponse {
        rec: Some(gacha::ScenarioCardGachaRec { id: req.id, count: rec.count, pity_cnt: rec.pity, step_cnt: rec.step, ..Default::default() }),
        result_prizes: results,
        items: vec![model::Item { id: item, qty: p.items.get(&item).copied().unwrap_or(0), ..Default::default() }],
        step_prizes,
        free_gacha: None,
        gamept_free: p.gamept_free,
        gamept_paid: p.gamept_paid,
    })
}

/// `POST gs/gacha/scenario`, `ScenarioCardGachaRequest{id, times, free}`.
pub async fn draw(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: gacha::ScenarioCardGachaRequest = decode(&headers, &body)?;
    let now = api::now();
    let res = players.with(id, |p| draw_in(table(), p, &req, now)).map_err(|e| fail(StatusCode::BAD_REQUEST, e))?;
    Ok(ok(&res))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> std::path::PathBuf {
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../local/tables")
    }

    #[test]
    fn card_contract_reruns_keep_their_length() {
        let at = |y, mo, d, h| crate::tables::local_to_unix(y, mo, d, h, 0);
        let mut t = Table::default();
        t.banners.insert(12, Banner { id: 12, start: at(2026, 11, 26, 15), end: at(2026, 12, 10, 12), ..Default::default() });
        let lines = apply_reruns(&mut t, r#"{"reruns": [], "card_contracts": [{"id": 12, "start": "2026-12-15 15:00"}, {"id": 99, "start": "2026-12-15 15:00"}]}"#);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!((t.banners[&12].start, t.banners[&12].end), (at(2026, 12, 15, 15), at(2026, 12, 29, 12)));
        assert!(is_open(&t.banners[&12], at(2026, 12, 20, 0)));
        assert!(lines[1].contains("no such"));
    }

    #[test]
    fn cards_and_fragments_follow_the_client() {
        let mut p = Player::default();
        // fragments before the card: capped at 300, the rest becomes Item A
        assert_eq!(add(&mut p, 100_001, 310), 50);
        assert_eq!(p.cards[&1], Card { rank: 0, shard: 300, flag: 0 });
        // the card itself: rank 1, the cap drops to 240
        assert_eq!(add(&mut p, 1, 1), 300);
        assert_eq!(p.cards[&1], Card { rank: 1, shard: 240, flag: 0 });
        // a duplicate: 60 fragments (all over the cap) and 5 Item B
        assert_eq!(add(&mut p, 1, 1), 300);
        assert_eq!(p.items[&ITEM_B], 5);
        assert_eq!(p.items[&ITEM_A], 650);
    }

    #[test]
    fn rank_ups_take_fragments_and_candy() {
        let mut t = Table::default();
        t.cards.insert(1, 1);
        t.ranks.insert((1, 2), RankRow { candy: 300, rewards: vec![] });
        let mut p = Player::default();
        add(&mut p, 100_001, 100);
        assert!(rank_up_in(&t, &mut p, 1, 2).is_err());
        assert_eq!(rank_up_in(&t, &mut p, 1, 1).unwrap(), Card { rank: 1, shard: 40, flag: 0 });
        add(&mut p, 100_001, 100);
        assert_eq!(rank_up_in(&t, &mut p, 1, 2), Err("not enough materials"));
        p.items.insert(CANDY, 1000);
        assert_eq!(rank_up_in(&t, &mut p, 1, 2).unwrap(), Card { rank: 2, shard: 80, flag: 0 });
        assert_eq!(p.items[&CANDY], 700);
    }

    #[test]
    fn reads_the_game_tables() {
        let Ok(t) = read(&dir()) else { return };
        assert_eq!(t.cards.len(), 8);
        assert_eq!(t.ranks[&(1, 3)].candy, 700);
        assert_eq!(t.banners[&1].price, 30001);
        assert_eq!(t.prices[&30001], vec![(1, 20003, 1), (10, 20003, 10)]);
        assert_eq!(t.odds[&1].iter().map(|o| o.prob).sum::<u32>(), 100_000);
        assert_eq!(t.pity[&1], vec![(0, [920_000, 75_000, 5_000]), (100, [0, 0, 1_000_000])]);
    }

    #[test]
    fn a_draw_charges_tickets_and_keeps_the_record() {
        let Ok(mut t) = read(&dir()) else { return };
        t.banners.get_mut(&1).unwrap().start = 0;
        t.banners.get_mut(&1).unwrap().end = 0;
        let mut p = Player::default();
        p.items.insert(20003, 10);
        let req = gacha::ScenarioCardGachaRequest { id: 1, times: 10, free: false };
        let res = draw_in(&t, &mut p, &req, 0).unwrap();
        assert_eq!(res.result_prizes.len(), 10);
        assert_eq!(p.items[&20003], 0);
        assert_eq!(p.card_gacha[&1].count, 10);
        assert!(draw_in(&t, &mut p, &req, 0).is_err());
        // one bonus Item A per contract, besides whatever the results gave
        assert!(p.items.get(&ITEM_A).copied().unwrap_or(0) >= 10);
    }

    /// The Rates page shows each row at `prob` over the sum of all rows. Drawing a tier by the pity
    /// row and then a row of the tier must give every row exactly that chance.
    #[test]
    fn each_row_comes_at_the_chance_the_rates_page_shows() {
        let Ok(t) = read(&dir()) else { return };
        assert_eq!(t.odds.len(), 8);
        for (id, odds) in &t.odds {
            let b = &t.banners[id];
            let weights = t.pity[&b.guarantee][0].1;
            let total: u32 = odds.iter().map(|o| o.prob).sum();
            let mut sums = [0u32; 3];
            for o in odds {
                sums[o.tier()] += o.prob;
            }
            for o in odds {
                let drawn = f64::from(weights[o.tier()]) / 1e6 * f64::from(o.prob) / f64::from(sums[o.tier()]);
                let shown = f64::from(o.prob) / f64::from(total);
                assert!((drawn - shown).abs() < 1e-12, "contract {id} row {o:?}: {drawn} vs {shown}");
            }
            // the card is the only tier-2 row
            assert_eq!(odds.iter().filter(|o| o.tier() == 2).count(), 1);
        }
    }

    #[test]
    fn the_hundredth_contract_since_a_card_is_a_card() {
        let Ok(t) = read(&dir()) else { return };
        let b = &t.banners[&12];
        assert_eq!(b.guarantee_count, 100);
        let mut rec = Rec { count: 150, pity: 99, step: 0 };
        let got = draw_one(&t, b, &mut rec);
        assert_eq!((got.kind, got.pra1), (16, 8));
        assert_eq!((rec.count, rec.pity), (151, 0));
        // a contract that isn't a card adds one to the count
        for _ in 0..200 {
            let before = rec.pity;
            let got = draw_one(&t, b, &mut rec);
            let card = got.kind == 16 && got.pra1 < 100_000;
            assert_eq!(rec.pity, if card { 0 } else { before + 1 });
            assert!(rec.pity < 100);
        }
    }

    #[test]
    fn every_card_drawn_brings_five_item_b() {
        let card = model::Prize { kind: 16, rarity: 1, pra1: 8, pra2: 1 };
        let mut p = Player::default();
        // new: rank 1, 5 Item B
        give_result(&mut p, &card);
        assert_eq!(p.cards[&8].rank, 1);
        assert_eq!(p.items[&ITEM_B], 5);
        // duplicate below the top rank: 60 fragments and still only 5 Item B
        give_result(&mut p, &card);
        assert_eq!(p.cards[&8].shard, 60);
        assert_eq!(p.items[&ITEM_B], 10);
        // at the top rank: 300 Item A and 5 Item B
        p.cards.get_mut(&8).unwrap().rank = RANK_MAX;
        p.cards.get_mut(&8).unwrap().shard = 0;
        give_result(&mut p, &card);
        assert_eq!(p.items[&ITEM_A], 300);
        assert_eq!(p.items[&ITEM_B], 15);
        // fragments bring none
        give_result(&mut p, &model::Prize { kind: 16, rarity: 1, pra1: 100_008, pra2: 5 });
        assert_eq!(p.items[&ITEM_B], 15);
    }
}
