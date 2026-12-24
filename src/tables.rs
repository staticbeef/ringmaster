//! The game's own data tables, read at start-up from `--tables` (written by tools/extract_tables.py
//! from the CDN mirror). Layouts: specs/contracts.md section 6.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

#[derive(Default)]
pub struct Banner {
    pub id: u32,
    pub sort: u32,
    pub guarantee: u32,
    pub bond_points: u32,
    pub step: u32,
    pub price: u32,
    pub limit_count: u32,
    /// FreeDraw event that gives free contracts on this banner, 0 = none
    pub event: u32,
    /// hours the banner stays open for a player once it is first shown, 0 = no limit
    pub limit_hour: u32,
    /// Unix seconds; 0 = no date.
    pub start: i64,
    pub end: i64,
    pub pu: Vec<u32>,
    /// (reward id, probability out of 1,000,000, count)
    pub pool: Vec<(u32, u32, u32)>,
}

#[derive(Default)]
pub struct Price {
    pub use_kind: u32,
    pub ticket: u32,
    pub one: u32,
    pub ten: u32,
    /// Sorcery Gems (paid) for one "Pay" contract, 0 = no Pay button
    pub pay_day: u32,
}

/// A FreeDraw row: free contracts per game day and in all, between two dates (unix seconds).
#[derive(Clone, Copy, Default)]
pub struct FreeEvent {
    pub count: u32,
    pub total: u32,
    pub start: i64,
    pub end: i64,
}

/// One reward slot: `ECommonItemKind` kind, rarity, pra1, pra2 (the same meaning as `model.Prize`).
#[derive(Clone, Copy)]
pub struct Reward {
    pub kind: u32,
    pub rarity: u32,
    pub pra1: u32,
    pub pra2: u32,
}

pub struct StepTier {
    pub count: u32,
    pub rewards: Vec<Reward>,
}

pub struct Steps {
    pub looped: bool,
    pub tiers: Vec<StepTier>,
}

/// Cost of raising a character from one rank to the next (rank 0 -> 1 is Fusion).
pub struct RankCost {
    pub money: i64,
    pub fragments: u32,
    pub items: Vec<(u32, u32)>,
}

/// A Stage_C row (specs/stages.md).
pub struct StageRow {
    /// the table's energy value (`stage::play_cost` halves it during an energy campaign)
    pub energy: u32,
    /// battle id; 0 for a story-only stage
    pub battle: u32,
    /// DropGroup_C id, 0 for none
    pub drop: u32,
    /// first-clear rewards; for a chapter (x00) row, the star milestone rewards
    pub first_pass: Vec<Reward>,
    /// StarGroup id: the three star conditions
    pub star_group: u32,
}

/// A star condition (`TStarCondition`): kind 0 is "at most `parm` allies die" (0 = no one), kind 1
/// "clear within `parm` turns", kinds 11 to 19 an element (11 Fire to 15 Dark) or class (16 Striker
/// to 19 Support) that the team must not use (`parm` 0) or must include.
#[derive(Clone, Copy, Default)]
pub struct StarCond {
    pub kind: u32,
    pub parm: i32,
    /// event point bonus in percent when the condition is met (shown by point events)
    pub bonus: u32,
}

/// A DropGroup_C entry: `rate` is a display tier (1 = always, up to 4), shown by
/// `GFunction.SetItemDropRate`.
pub struct Drop {
    pub rate: u32,
    pub reward: Reward,
}

#[derive(Default)]
pub struct Tables {
    pub banners: BTreeMap<u32, Banner>,
    /// rate set id -> rows of (pity position, [N, R, SR, SSR] out of 1,000,000)
    pub rates: BTreeMap<u32, Vec<(u32, [u32; 4])>>,
    pub prices: BTreeMap<u32, Price>,
    pub steps: BTreeMap<u32, Steps>,
    /// (character id, from rank) -> cost
    pub rankup: BTreeMap<(u32, u32), RankCost>,
    /// stage id -> row; main story stages have ids below 10000, x00 being the chapter itself
    pub stages: BTreeMap<u32, StageRow>,
    /// drop group id -> drops
    pub drops: BTreeMap<u32, Vec<Drop>>,
    /// star group id -> its three conditions
    pub star_groups: BTreeMap<u32, [StarCond; 3]>,
    /// Character_C id -> (element, class): element `EProp` 1 Fire, 2 Water, 3 Wood, 4 Light,
    /// 5 Dark; class `ECharKind` 1 Striker, 2 Guardian, 3 Healer, 4 Support, 5 Saboteur
    pub char_types: BTreeMap<u32, (u32, u32)>,
    /// FreeDraw event id -> row
    pub free_events: BTreeMap<u32, FreeEvent>,
}

static TABLES: OnceLock<Option<Tables>> = OnceLock::new();

pub fn get() -> Option<&'static Tables> {
    TABLES.get().and_then(Option::as_ref)
}

/// Loads the tables once; prints what happened.
pub fn load(dir: &Path) {
    let t = match read(dir) {
        Ok(t) => {
            crate::detail!(
                "tables: {} banners, {} rate sets, {} prices, {} step sets, {} rank costs, {} stages from {}",
                t.banners.len(),
                t.rates.len(),
                t.prices.len(),
                t.steps.len(),
                t.rankup.len(),
                t.stages.len(),
                dir.display()
            );
            Some(t)
        }
        Err(e) => {
            crate::detail!("tables: not loaded from {} ({e}); contracts and most rank-ups will be unavailable", dir.display());
            None
        }
    };
    let _ = TABLES.set(t);
}

pub(crate) struct Rd<'a> {
    pub b: &'a [u8],
    pub p: usize,
}

impl Rd<'_> {
    pub fn take(&mut self, n: usize) -> Result<&[u8], String> {
        let s = self.b.get(self.p..self.p + n).ok_or_else(|| format!("table ends early at {}", self.p))?;
        self.p += n;
        Ok(s)
    }
    pub fn u8(&mut self) -> Result<u32, String> {
        Ok(u32::from(self.take(1)?[0]))
    }
    pub fn u16(&mut self) -> Result<u32, String> {
        let s = self.take(2)?;
        Ok(u32::from(u16::from_le_bytes([s[0], s[1]])))
    }
    pub fn u32(&mut self) -> Result<u32, String> {
        let s = self.take(4)?;
        Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }
    pub fn i32(&mut self) -> Result<i32, String> {
        Ok(self.u32()? as i32)
    }
    pub fn string(&mut self) -> Result<String, String> {
        let n = self.u16()? as usize;
        Ok(String::from_utf8_lossy(self.take(n)?).into_owned())
    }
    pub fn date(&mut self) -> Result<i64, String> {
        let (y, mo, d, h, mi) = (self.u16()?, self.u16()?, self.u16()?, self.u16()?, self.u16()?);
        Ok(if y == 0 { 0 } else { local_to_unix(y as i64, mo as i64, d as i64, h as i64, mi as i64) })
    }
    pub fn more(&mut self) -> Result<bool, String> {
        Ok(self.p < self.b.len() && self.i32()? > 0)
    }
}

/// Game-local time (UTC+8) to unix seconds.
pub fn local_to_unix(y: i64, m: i64, d: i64, h: i64, mi: i64) -> i64 {
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    days * 86400 + h * 3600 + mi * 60 - 8 * 3600
}

pub(crate) fn read(dir: &Path) -> Result<Tables, String> {
    let file = |name: &str| std::fs::read(dir.join(format!("{name}.bytes"))).map_err(|e| format!("{name}: {e}"));

    // Gacha_C
    let b = file("Gacha_C")?;
    let mut r = Rd { b: &b, p: 0 };
    let mut banners = BTreeMap::new();
    for _ in 0..r.i32()? {
        let id = r.u16()?;
        let sort = r.u8()?;
        let _str = r.u16()?;
        let _banner_pic = r.u16()?;
        let guarantee = r.u8()?;
        let bond_points = r.u8()?;
        let step = r.u16()?;
        let price = r.u8()?;
        let event = r.u16()?;
        let _show_cond = r.u8()?;
        let _show_val = r.u16()?;
        let _is_ticket = r.u8()?;
        let _promise = r.u8()?;
        let limit_count = r.u16()?;
        let limit_hour = r.u16()?;
        let _goto = r.u8()?;
        let _goto_id = r.u16()?;
        let _goto_r15 = r.u16()?;
        let start = r.date()?;
        let end = r.date()?;
        banners.insert(
            id,
            Banner {
                id,
                sort,
                guarantee,
                bond_points,
                step,
                price,
                limit_count,
                event,
                limit_hour,
                start,
                end,
                pu: vec![],
                pool: vec![],
            },
        );
    }
    while r.more()? {
        let id = r.u16()?;
        let pu: Vec<u32> = r.string()?.split(',').filter_map(|s| s.trim().parse().ok()).collect();
        let _info = r.i32()?;
        let mut pool = vec![];
        for _ in 0..r.i32()? {
            let (rid, prob, cnt) = (r.i32()?, r.u32()?, r.u8()?);
            if rid > 0 {
                pool.push((rid as u32, prob, cnt));
            }
        }
        if let Some(bn) = banners.get_mut(&id) {
            bn.pu = pu;
            bn.pool = pool;
        }
    }

    // GachaRate_C
    let b = file("GachaRate_C")?;
    let mut r = Rd { b: &b, p: 0 };
    let mut rates = BTreeMap::new();
    while r.more()? {
        let id = r.u8()?;
        let _show = r.u8()?;
        let mut rows = vec![];
        for _ in 0..r.i32()? {
            rows.push((r.u8()?, [r.u32()?, r.u32()?, r.u32()?, r.u32()?]));
        }
        rows.sort_by_key(|x| x.0);
        rates.insert(id, rows);
    }

    // GachaPrice
    let b = file("GachaPrice")?;
    let mut r = Rd { b: &b, p: 0 };
    let mut prices = BTreeMap::new();
    while r.more()? {
        let id = r.u8()?;
        let use_kind = r.u16()?;
        let ticket = r.u16()?;
        let _btn = r.u8()?;
        let one = r.u16()?;
        let ten = r.u16()?;
        let pay_day = r.u8()?;
        for _ in 0..r.i32()? {
            r.take(6)?;
        }
        prices.insert(id, Price { use_kind, ticket, one, ten, pay_day });
    }

    // FreeDraw (GData.LoadFreeDrawData): free contracts of a banner's eventID
    let b = file("FreeDraw")?;
    let mut r = Rd { b: &b, p: 0 };
    let mut free_events = BTreeMap::new();
    for _ in 0..r.i32()? {
        let id = r.u16()?;
        let (count, total) = (r.u8()?, r.u16()?);
        let (start, end) = (r.date()?, r.date()?);
        free_events.insert(id, FreeEvent { count, total, start, end });
    }

    // GachaStep_C: tiers have three fixed reward slots
    let b = file("GachaStep_C")?;
    let mut r = Rd { b: &b, p: 0 };
    let mut steps = BTreeMap::new();
    while r.more()? {
        let id = r.u16()?;
        let _help = r.u16()?;
        let _str = r.u16()?;
        let looped = r.u8()? != 0;
        let mut tiers = vec![];
        for _ in 0..r.i32()? {
            let count = r.u16()?;
            let mut rewards = vec![];
            for _ in 0..3 {
                let rw = Reward { kind: r.u8()?, rarity: r.u8()?, pra1: r.u32()?, pra2: r.u32()? };
                if rw.kind != 0 {
                    rewards.push(rw);
                }
            }
            let _special = r.u8()?;
            tiers.push(StepTier { count, rewards });
        }
        tiers.sort_by_key(|t| t.count);
        steps.insert(id, Steps { looped, tiers });
    }

    // RankUp: two (item, count) pairs per row, 0 = none
    let b = file("RankUp")?;
    let mut r = Rd { b: &b, p: 0 };
    let mut rankup = BTreeMap::new();
    for _ in 0..r.i32()? {
        let ch = r.u16()?;
        let from = r.u8()?;
        let money = i64::from(r.u32()?);
        let _piece_id = r.u16()?;
        let fragments = r.u16()?;
        let mut items = vec![];
        for _ in 0..2 {
            let (item, n) = (r.u16()?, r.u16()?);
            if item != 0 {
                items.push((item, n));
            }
        }
        rankup.insert((ch, from), RankCost { money, fragments, items });
    }

    // Stage_C (GData.LoadStageData)
    let b = file("Stage_C")?;
    let mut r = Rd { b: &b, p: 0 };
    let mut stages = BTreeMap::new();
    for _ in 0..r.i32()? {
        let id = r.u16()?;
        r.take(2 + 1 + 2 + 2 + 1 + 4)?; // icon, icon diff, background, previous stage, level, power
        let energy = r.u8()?;
        r.u16()?; // story before
        let battle = r.u16()?.into();
        r.take(1 + 1 + 2)?; // battle level and rarity, story after
        let drop = r.u16()?.into();
        let star_group = r.u16()?;
        let mut first_pass = vec![];
        for _ in 0..3 {
            let (kind, rarity, pra1, pra2) = (r.u8()?, r.u8()?, r.i32()? as u32, r.i32()? as u32);
            if kind != 0 {
                first_pass.push(Reward { kind, rarity, pra1, pra2 });
            }
        }
        r.u8()?;
        r.string()?;
        stages.insert(id, StageRow { energy: energy.into(), battle, drop, first_pass, star_group });
    }

    // DropGroup_C (GData.LoadDropGroupData): i32 count, then u16 id and 5 drops of u8 rate, u8 kind,
    // u8 rarity, i32 pra1, i32 pra2 (kind 0 = empty)
    let b = file("DropGroup_C")?;
    let mut r = Rd { b: &b, p: 0 };
    let mut drops = BTreeMap::new();
    for _ in 0..r.i32()? {
        let id = u32::from(r.u16()?);
        let mut list = vec![];
        for _ in 0..5 {
            let (rate, kind, rarity, pra1, pra2) = (r.u8()?, r.u8()?, r.u8()?, r.i32()? as u32, r.i32()? as u32);
            if kind != 0 {
                list.push(Drop { rate, reward: Reward { kind: kind.into(), rarity: rarity.into(), pra1, pra2 } });
            }
        }
        drops.insert(id, list);
    }

    // StarGroup (GData.LoadStructData<TStarCondition>): i32 count, then u16 group id and three of
    // u8 kind, i32 parm, u16 bonus
    let b = file("StarGroup")?;
    let mut r = Rd { b: &b, p: 0 };
    let mut star_groups = BTreeMap::new();
    for _ in 0..r.i32()? {
        let id = r.u16()?;
        let mut conds = [StarCond::default(); 3];
        for c in &mut conds {
            *c = StarCond { kind: r.u8()?, parm: r.i32()?, bonus: r.u16()? };
        }
        star_groups.insert(id, conds);
    }

    // Character_C (GData.LoadCharData): i32 count, then 67-byte rows starting u16 id, u16 npc,
    // u16 res, u8, u8 rarity, u8 element, u8 class (the rest is stats and skills). Optional:
    // without it element and class star conditions count as met.
    let mut char_types = BTreeMap::new();
    if let Ok(b) = file("Character_C") {
        let mut r = Rd { b: &b, p: 0 };
        for _ in 0..r.i32()? {
            let row = r.take(67)?;
            char_types.insert(u32::from(u16::from_le_bytes([row[0], row[1]])), (u32::from(row[8]), u32::from(row[9])));
        }
    }

    Ok(Tables { banners, rates, prices, steps, rankup, stages, drops, star_groups, char_types, free_events })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_dates() {
        // 2026-12-03 15:00 UTC+8 = 07:00 UTC
        assert_eq!(local_to_unix(2026, 12, 3, 15, 0), 1796281200);
    }
}
