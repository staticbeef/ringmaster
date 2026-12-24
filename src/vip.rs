//! VIP levels (specs/vip.md): VIP exp from cash purchases and VIP exp prizes, level-ups, the
//! level rewards by mail, and the perks the server counts (Pay contracts, the Intimacy energy cap,
//! gem refills, Mojo Mart renews).

use std::path::Path;
use std::sync::OnceLock;

use axum::extract::State;
use axum::http::HeaderMap;

use crate::accounts::Accounts;
use crate::api::{self, ok};
use crate::pb::{mall, model};
use crate::player::{Player, Players, Reply, game_day, player_id};
use crate::tables::Rd;

/// One VIP level's row (`TVipData`). Only the fields the server uses are kept.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Level {
    /// exp needed to reach this level from the one below
    pub exp: u32,
    /// energy refills a day
    pub buy_energy: u32,
    /// Pay contracts a day
    pub paid_gacha: u32,
    /// added to the Intimacy energy cap
    pub femdom_point: u32,
    /// Express pass buys a day
    pub mop_up_buy: u32,
    /// Express pass price in percent of the full price (100 at VIP 1, 13 at VIP 15); the client
    /// shows it as a "(100 - n)%" discount and never prices anything with it itself
    pub mop_up_cost: u32,
    /// Mojo Mart renews a day
    pub store_count: u32,
}

#[derive(Debug, Default)]
pub struct Table {
    /// row n-1 is VIP level n
    pub levels: Vec<Level>,
    /// rewards mailed on reaching level n (index n-1)
    pub rewards: Vec<Vec<model::Prize>>,
}

static TABLE: OnceLock<Table> = OnceLock::new();

/// vip (`GData.LoadVipData`): i32 count, then per level u8 level and four items (u8 kind, u8
/// rarity, i32 pra1, i32 pra2; kind 0 is empty); then i32 count and 25-byte `TVipData` rows: u8
/// id, u32 exp, u8 buyEnergy, u8 paidGacha, u8 femdomPoint, u8 orderCount, u16 orderRate, u16
/// tradeRate, u16 materialRate, u8 mopUpBuy, u8 mopUpCost, u8 storeCount, u8 storeItem, u8 alchemy,
/// u8 dispatchTeam, u8 hireNum, u8 friendNum, u8 isStore, u8 battleSpd.
fn read(b: &[u8]) -> Result<Table, String> {
    let mut r = Rd { b, p: 0 };
    let mut t = Table::default();
    for _ in 0..r.i32()? {
        let lv = r.u8()? as usize;
        let mut items = Vec::new();
        for _ in 0..4 {
            let (kind, rarity, pra1, pra2) = (r.u8()?, r.u8()?, r.i32()? as u32, r.i32()? as u32);
            if kind != 0 {
                items.push(model::Prize { kind, rarity, pra1, pra2 });
            }
        }
        if lv == 0 {
            continue;
        }
        if t.rewards.len() < lv {
            t.rewards.resize(lv, Vec::new());
        }
        t.rewards[lv - 1] = items;
    }
    for _ in 0..r.i32()? {
        let id = r.u8()? as usize;
        let exp = r.u32()?;
        let (buy_energy, paid_gacha, femdom_point) = (r.u8()?.into(), r.u8()?.into(), r.u8()?.into());
        r.take(7)?; // orderCount, orderRate, tradeRate, materialRate
        let mop_up_buy = r.u8()?.into();
        let mop_up_cost = r.u8()?.into();
        let store_count = r.u8()?.into();
        r.take(7)?; // storeItem .. battleSpd
        if id == 0 {
            continue;
        }
        if t.levels.len() < id {
            t.levels.resize(id, Level::default());
        }
        t.levels[id - 1] = Level { exp, buy_energy, paid_gacha, femdom_point, mop_up_buy, mop_up_cost, store_count };
    }
    Ok(t)
}

pub fn load(dir: &Path) {
    match std::fs::read(dir.join("vip.bytes")).map_err(|e| e.to_string()).and_then(|b| read(&b)) {
        Ok(t) => {
            crate::detail!("vip: {} levels", t.levels.len());
            let _ = TABLE.set(t);
        }
        Err(e) => crate::detail!("vip: not loaded ({e})"),
    }
}

fn table() -> Option<&'static Table> {
    TABLE.get()
}

/// The perks of the player's VIP level (all 0 at VIP 0, which has no row).
pub fn perks(p: &Player) -> Level {
    level_in(table(), p.vip_lv)
}

fn level_in(t: Option<&Table>, lv: u32) -> Level {
    t.and_then(|t| t.levels.get((lv as usize).wrapping_sub(1))).copied().unwrap_or_default()
}

/// Adds VIP exp as the client's `GFunction.AddVipExp` does: exp counts within the level, the
/// next level's row says how much it takes, and at the top level exp stays 0. Each level reached
/// mails its rewards, which the client fetches when its level-up screen closes. Returns the levels
/// gained.
pub fn add_exp(p: &mut Player, exp: u32) -> u32 {
    let Some(t) = table() else {
        println!("vip: table not loaded; {exp} VIP exp not counted");
        return 0;
    };
    let gained = add_exp_in(t, p, exp);
    for lv in p.vip_lv + 1 - gained..=p.vip_lv {
        if gained == 0 {
            break;
        }
        let prizes = t.rewards.get(lv as usize - 1).cloned().unwrap_or_default();
        if !prizes.is_empty() {
            crate::mail::send(p, &format!("VIP {lv} reward"), &format!("You reached VIP {lv}."), prizes);
        }
    }
    gained
}

fn add_exp_in(t: &Table, p: &mut Player, exp: u32) -> u32 {
    let max = t.levels.len() as u32;
    if p.vip_lv >= max {
        return 0;
    }
    let before = p.vip_lv;
    let mut have = p.vip_exp.saturating_add(exp);
    loop {
        let need = level_in(Some(t), p.vip_lv + 1).exp;
        if have < need {
            break;
        }
        p.vip_lv += 1;
        if p.vip_lv >= max {
            have = 0;
            break;
        }
        have -= need;
    }
    p.vip_exp = have;
    p.vip_lv - before
}

/// Mojo Mart renews used today.
pub fn renews_today(p: &Player, now: i64) -> u32 {
    if p.vip_renew_day == game_day(now) { p.vip_renews } else { 0 }
}

/// `GET gs/mall/store/vip_renew` -> `VIPStoreRenewResponse{last_renew_times, vip_recs}`: the
/// Mojo Mart's renew button, `storeCount` times a day for the player's VIP level (VIP 6 and up).
/// The local Mojo Mart lists every good all the time, so a renew lists them again.
pub async fn renew(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    let now = api::now();
    players.with(id, |p| {
        let used = renews_today(p, now);
        if used >= perks(p).store_count {
            return Err(api::fail(axum::http::StatusCode::BAD_REQUEST, "no renews left today"));
        }
        p.vip_renew_day = game_day(now);
        p.vip_renews = used + 1;
        Ok(ok(&mall::VipStoreRenewResponse { last_renew_times: p.vip_renews, vip_recs: crate::shop::vip_recs() }))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t() -> Table {
        let lv = |exp| Level { exp, ..Default::default() };
        Table { levels: vec![lv(120), lv(600), lv(1200)], rewards: vec![vec![], vec![], vec![]] }
    }

    #[test]
    fn exp_counts_within_the_level_and_stops_at_the_top() {
        let t = t();
        let mut p = Player::default();
        assert_eq!(add_exp_in(&t, &mut p, 60), 0);
        assert_eq!((p.vip_lv, p.vip_exp), (0, 60));
        // 60 + 700: VIP 1 (120), then 640 of VIP 2's 600 -> VIP 2 with 40
        assert_eq!(add_exp_in(&t, &mut p, 700), 2);
        assert_eq!((p.vip_lv, p.vip_exp), (2, 40));
        // past the top level exp stays 0 and more is not counted
        assert_eq!(add_exp_in(&t, &mut p, 5000), 1);
        assert_eq!((p.vip_lv, p.vip_exp), (3, 0));
        assert_eq!(add_exp_in(&t, &mut p, 5000), 0);
        assert_eq!((p.vip_lv, p.vip_exp), (3, 0));
        assert_eq!(level_in(Some(&t), 0), Level::default());
    }

    #[test]
    fn reads_the_game_table_shape() {
        // one reward level and one row, as the file lays them out
        let mut b = vec![1, 0, 0, 0, 1];
        b.extend([4, 0, 0x21, 0x4e, 0, 0, 2, 0, 0, 0]);
        b.extend([0u8; 30]);
        b.extend([1, 0, 0, 0]);
        b.extend([1, 120, 0, 0, 0, 10, 1, 2, 0, 0, 0, 0, 0, 0, 0, 80, 100, 3, 0, 0, 0, 0, 1, 0, 1]);
        let t = read(&b).unwrap();
        assert_eq!(t.rewards[0], vec![model::Prize { kind: 4, rarity: 0, pra1: 20001, pra2: 2 }]);
        assert_eq!(
            t.levels[0],
            Level {
                exp: 120,
                buy_energy: 10,
                paid_gacha: 1,
                femdom_point: 2,
                mop_up_buy: 80,
                mop_up_cost: 100,
                store_count: 3
            }
        );
    }

    #[test]
    fn express_pass_price_percent_of_the_game_table() {
        let Ok(b) = std::fs::read("../local/tables/vip.bytes") else { return };
        let t = read(&b).unwrap();
        let pct: Vec<u32> = t.levels.iter().map(|l| l.mop_up_cost).collect();
        assert_eq!(pct, [100, 85, 80, 65, 60, 55, 50, 45, 40, 35, 30, 25, 20, 16, 13]);
        let buy: Vec<u32> = t.levels.iter().map(|l| l.mop_up_buy).collect();
        assert_eq!(buy, [80, 85, 90, 105, 120, 135, 140, 145, 150, 155, 160, 165, 170, 175, 180]);
    }
}
