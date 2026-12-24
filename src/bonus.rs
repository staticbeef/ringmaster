//! The monthly login calendar (Daily Gift) and its make-ups and the gem exchange (specs/social.md
//! sections 6 and 7). Redeem codes are in codes.rs.

use std::path::Path;
use std::sync::OnceLock;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};

use crate::accounts::Accounts;
use crate::api::{self, fail, ok};
use crate::pb::{bonus, model};
use crate::player::{Player, Players, Reply, player_id};
use crate::tables::Rd;

/// LoginBonus: one reward per login day of the month, and the make-up price.
pub struct Calendar {
    days: Vec<model::Prize>,
    /// a make-up costs `base + step x make-ups already used this month` Spirit Gems
    base: u32,
    step: u32,
}

static CALENDAR: OnceLock<Calendar> = OnceLock::new();

/// A LoginBonusSp_C row: a special login bonus (`UI_LoginSpecial`) with one reward per day, shown
/// until `end`.
pub struct Special {
    pub id: u32,
    pub end: i64,
    pub days: Vec<model::Prize>,
}

static SPECIAL: OnceLock<Vec<Special>> = OnceLock::new();

/// A special bonus with an end this far off (2099) has no end: the permanent newcomer bonus.
const NO_END: i64 = 4_000_000_000;

/// LoginBonusSp_C (`GData.LoadLoginSpRewardData`), until the data ends: i32 > 0, then u16 id, u16
/// ally, u8, u8 emotion, u16 banner, u16 background, the end date, i32 count and per day u8 day
/// and an item. BackBonus_C has the same rows with one more u16 (a countdown) before the date.
fn read_special(b: &[u8]) -> Result<Vec<Special>, String> {
    let mut r = Rd { b, p: 0 };
    let mut out = Vec::new();
    while r.more()? {
        let id = r.u16()? as u32;
        r.take(2 + 1 + 1 + 2 + 2)?;
        let end = r.date()?;
        let mut days = Vec::new();
        for _ in 0..r.i32()? {
            r.u8()?;
            let (kind, rarity, pra1, pra2) = (r.u8()?, r.u8()?, r.i32()? as u32, r.i32()? as u32);
            days.push(model::Prize { kind, rarity, pra1, pra2 });
        }
        out.push(Special { id, end, days });
    }
    Ok(out)
}

/// Whether a special bonus is shown at `now`. The table has only end dates; a bonus is taken to
/// open a week before it would need to start for all its days to fit (inferred: on 2026-12-14
/// the live server listed 19900 and 19997, which this rule gives, and not 19995 or 19996).
fn special_open(s: &Special, now: i64) -> bool {
    now < s.end && (s.end >= NO_END || now >= s.end - (s.days.len() as i64 + 7) * 86400)
}

/// The special bonuses for `gs/game/bonus`. On the day's first call (`grant`) each open bonus with
/// days left gives its next day's reward. A bonus is listed while open and not finished, with
/// `day` the days claimed (`UI_LoginSpecial.EventDay`). `None` without the table.
pub fn special(p: &mut Player, sn: u64, grant: bool, now: i64) -> Option<Vec<bonus::BonusRec>> {
    Some(special_in(p, SPECIAL.get()?, sn, grant, now))
}

fn special_in(p: &mut Player, table: &[Special], sn: u64, grant: bool, now: i64) -> Vec<bonus::BonusRec> {
    let mut out = Vec::new();
    for s in table.iter().filter(|s| special_open(s, now)) {
        let done = p.sp_days.get(&s.id).copied().unwrap_or(0);
        let mut prize = Vec::new();
        if grant && (done as usize) < s.days.len() {
            let z = s.days[done as usize];
            p.give(&z);
            prize.push(z);
            p.sp_days.insert(s.id, done + 1);
        } else if done as usize >= s.days.len() {
            continue;
        }
        let day = p.sp_days.get(&s.id).copied().unwrap_or(0);
        out.push(bonus::BonusRec { id: s.id, sn, day, prize, ..Default::default() });
    }
    out
}

/// LoginBonus (`GData.LoadLoginRewardData`): i32 count, then per day u8 day and an item (u8 kind,
/// u8 rarity, i32 pra1, i32 pra2), then i32, u16 make-up base, u16 make-up step. The client reads
/// no further; the rest of the file is not this table.
fn read(b: &[u8]) -> Result<Calendar, String> {
    let mut r = Rd { b, p: 0 };
    let mut days = Vec::new();
    for _ in 0..r.i32()? {
        r.u8()?;
        let (kind, rarity, pra1, pra2) = (r.u8()?, r.u8()?, r.i32()? as u32, r.i32()? as u32);
        days.push(model::Prize { kind, rarity, pra1, pra2 });
    }
    r.i32()?;
    Ok(Calendar { days, base: r.u16()?, step: r.u16()? })
}

pub fn load(dir: &Path) {
    match std::fs::read(dir.join("LoginBonus.bytes")).map_err(|e| e.to_string()).and_then(|b| read(&b)) {
        Ok(c) => {
            crate::detail!("login calendar: {} days, make-up {} + {} each", c.days.len(), c.base, c.step);
            let _ = CALENDAR.set(c);
        }
        Err(e) => crate::detail!("login calendar: not loaded ({e})"),
    }
    match std::fs::read(dir.join("LoginBonusSp_C.bytes")).map_err(|e| e.to_string()).and_then(|b| read_special(&b)) {
        Ok(s) => {
            let now = api::now();
            let open: Vec<u32> = s.iter().filter(|x| special_open(x, now)).map(|x| x.id).collect();
            crate::detail!("special login bonuses: {} in the table, open now: {open:?}", s.len());
            let _ = SPECIAL.set(s);
        }
        Err(e) => crate::detail!("special login bonuses: not loaded ({e})"),
    }
}

/// The reward for the n-th login day of the month (1-based). Past the table's last day the last
/// reward repeats. Without the table, `fallback`.
fn reward(n: u32, fallback: &model::Prize) -> model::Prize {
    match CALENDAR.get().filter(|c| !c.days.is_empty()) {
        Some(c) => c.days[(n.max(1) as usize).min(c.days.len()) - 1],
        None => *fallback,
    }
}

/// Starts a new month's calendar when `sn` (yyyymmdd) is in another month.
fn roll_month(p: &mut Player, sn: u64) {
    let month = (sn / 100) as u32;
    if p.bonus_month != month {
        p.bonus_month = month;
        p.bonus_days = 0;
        p.bonus_resign = 0;
    }
}

/// `common`: `day` is the login days claimed this month, `sn` today (the client shows
/// `sn % 100 - day` days to make up).
fn rec(p: &Player, sn: u64, prize: Vec<model::Prize>) -> bonus::BonusRec {
    bonus::BonusRec { id: 0, sn, day: p.bonus_days, prize, re_sign_cnt: p.bonus_resign, ..Default::default() }
}

/// Today's calendar entry for `gs/game/bonus`. On the first call of a game day (`grant`) the next
/// day's reward is given and listed.
pub fn today(p: &mut Player, sn: u64, grant: bool, fallback: &model::Prize) -> bonus::BonusRec {
    roll_month(p, sn);
    let mut prize = Vec::new();
    if grant {
        p.bonus_days += 1;
        let z = reward(p.bonus_days, fallback);
        p.give(&z);
        prize.push(z);
    }
    rec(p, sn, prize)
}

/// One make-up: pays its Spirit Gems and gives the next day's reward.
fn make_up(p: &mut Player, sn: u64, fallback: &model::Prize) -> Result<bonus::BonusRec, &'static str> {
    roll_month(p, sn);
    // today is claimed by the day's first login bonus call, not by a make-up
    let missable = sn % 100 - u64::from(p.bonus_day != sn);
    if u64::from(p.bonus_days) >= missable {
        return Err("no missed login to make up");
    }
    let (base, step) = CALENDAR.get().map_or((50, 5), |c| (c.base, c.step));
    let cost = i64::from(base + step * p.bonus_resign);
    if p.gamept_free < cost {
        return Err("not enough Spirit Gems");
    }
    p.gamept_free -= cost;
    p.bonus_days += 1;
    p.bonus_resign += 1;
    let z = reward(p.bonus_days, fallback);
    p.give(&z);
    Ok(rec(p, sn, vec![z]))
}

/// `GET gs/game/bonus/resign` -> `LoginBonusReSign{common, re_sign, gamept_free, gamept_paid}`:
/// makes up one missed login.
pub async fn resign(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    players.with(id, |p| {
        let sn = crate::player::day_number(api::now());
        let common = make_up(p, sn, &crate::player::common_bonus()).map_err(|e| fail(StatusCode::BAD_REQUEST, e))?;
        Ok(ok(&bonus::LoginBonusReSign {
            common: Some(common),
            re_sign: p.bonus_resign,
            gamept_free: p.gamept_free,
            gamept_paid: p.gamept_paid,
        }))
    })
}

/// Spirit Gems (`gamept_free`) per Sorcery Gem (`gamept_paid`), as the Exchange screen shows.
const SPIRIT_PER_SORCERY: i64 = 200;

/// `POST gs/game/pt_ex`, `GamePtExchangeRequest{gamept_paid}` ->
/// `GamePtExchangeResponse{gamept_free, gamept_paid}`: the blue gem "+" button, Sorcery Gems into
/// Spirit Gems. The reply carries the new balances.
pub async fn gem_exchange(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: axum::body::Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: crate::pb::save::GamePtExchangeRequest = api::decode(&headers, &body)?;
    players.with(id, |p| {
        let n = i64::from(req.gamept_paid);
        if n == 0 || p.gamept_paid < n {
            return Err(fail(StatusCode::BAD_REQUEST, "not enough Sorcery Gems"));
        }
        p.gamept_paid -= n;
        p.gamept_free = p.gamept_free.saturating_add(n * SPIRIT_PER_SORCERY);
        Ok(ok(&crate::pb::save::GamePtExchangeResponse { gamept_free: p.gamept_free, gamept_paid: p.gamept_paid }))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_days_and_make_ups() {
        let z = |pra2| model::Prize { kind: 1, rarity: 1, pra1: 0, pra2 };
        let _ = CALENDAR.set(Calendar { days: vec![z(10), z(20), z(30)], base: 50, step: 5 });
        let mut p = Player::default();
        p.gamept_free = 150;
        // before the 3rd's login bonus only the 1st and 2nd can be made up
        p.bonus_day = 20261202;
        make_up(&mut p, 20261203, &z(0)).unwrap();
        make_up(&mut p, 20261203, &z(0)).unwrap();
        assert!(make_up(&mut p, 20261203, &z(0)).is_err());
        p = Player { gamept_free: 150, ..Player::default() };
        p.bonus_day = 20261203;
        let r = today(&mut p, 20261203, true, &z(0));
        assert_eq!((r.day, p.money), (1, 10));
        assert_eq!(today(&mut p, 20261203, false, &z(0)).day, 1);
        make_up(&mut p, 20261203, &z(0)).unwrap();
        make_up(&mut p, 20261203, &z(0)).unwrap();
        assert_eq!((p.bonus_days, p.bonus_resign, p.gamept_free, p.money), (3, 2, 45, 60));
        // made up to the 3rd: nothing left
        assert!(make_up(&mut p, 20261203, &z(0)).is_err());
        // short of gems
        p.bonus_day = 20261204;
        assert!(make_up(&mut p, 20261204, &z(0)).is_err());
        // a new month starts over
        p.bonus_day = 20270101;
        assert_eq!(today(&mut p, 20270101, true, &z(0)).day, 1);
        assert_eq!(p.bonus_resign, 0);
        // made up to today: nothing left
        assert!(make_up(&mut p, 20270101, &z(0)).is_err());
    }
}

#[cfg(test)]
mod special_tests {
    use super::*;

    fn z(pra1: u32) -> model::Prize {
        model::Prize { kind: 4, rarity: 2, pra1, pra2: 1 }
    }

    #[test]
    fn special_bonuses_pay_one_day_each_game_day_until_done() {
        let now = 1_800_000_000;
        let table = vec![
            Special { id: 19900, end: NO_END + 1, days: vec![z(1), z(2)] },
            Special { id: 19997, end: now + 2 * 86400, days: vec![z(3)] },
            Special { id: 19995, end: now - 1, days: vec![z(4)] },
            Special { id: 19998, end: now + 30 * 86400, days: vec![z(5)] },
        ];
        let mut p = Player::default();
        let first = special_in(&mut p, &table, 1, true, now);
        assert_eq!(first.iter().map(|r| (r.id, r.day, r.prize[0].pra1)).collect::<Vec<_>>(), vec![(19900, 1, 1), (19997, 1, 3)]);
        let again = special_in(&mut p, &table, 1, false, now);
        assert_eq!(again.iter().map(|r| (r.id, r.day, r.prize.len())).collect::<Vec<_>>(), vec![(19900, 1, 0)]);
        let next = special_in(&mut p, &table, 2, true, now + 86400);
        assert_eq!(next.iter().map(|r| (r.id, r.day, r.prize[0].pra1)).collect::<Vec<_>>(), vec![(19900, 2, 2)]);
        assert!(special_in(&mut p, &table, 3, true, now + 2 * 86400).is_empty());
        assert_eq!(p.items.get(&1), Some(&1));
    }

    #[test]
    fn reads_the_special_table() {
        let Ok(b) = std::fs::read("../local/tables/LoginBonusSp_C.bytes") else { return };
        let s = read_special(&b).unwrap();
        let newcomer = s.iter().find(|x| x.id == 19900).unwrap();
        assert_eq!((newcomer.days.len(), newcomer.days[0].pra1, newcomer.days[0].pra2), (7, 35101, 30));
        assert!(newcomer.end >= NO_END);
    }
}
