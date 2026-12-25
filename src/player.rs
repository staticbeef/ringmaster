//! Player saves, the login reply and the calls around the home screen
//! (specs/player_data.md, specs/new_player_flow.md sections 1 to 4 and 6).

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock, Mutex};

use crate::db::Db;
use crate::db::doc::{Rows, Schema};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde::{Deserialize, Serialize};

use crate::accounts::Accounts;
use crate::api::{self, decode, fail, ok};
use crate::pb::{bonus, energy, mission, model, save};

/// What a handler returns: the reply, or the error reply.
pub type Reply = Result<Response, Response>;

// ---------------------------------------------------------------------------------------------
// Game data: starting values and the table values known so far (src/game_data.json).

#[derive(Deserialize)]
pub struct GameData {
    pub start: Start,
    pub energy_period_secs: i64,
    pub levels: Vec<Level>,
    pub rankup: Vec<RankCost>,
    pub stages: BTreeMap<u32, StageData>,
    pub tutorial: Tutorial,
    pub login_bonus: LoginBonus,
}

#[derive(Deserialize)]
pub struct Start {
    money: i64,
    energy: u32,
    femdom: u32,
    background: u32,
    bgm: u32,
    card_bg: u32,
    card_frame: u32,
    items: Vec<(u32, u32)>,
    chars: Vec<StartChar>,
    pub dispatch: Vec<StartArea>,
    pub house: StartHouse,
}

#[derive(Deserialize)]
struct StartChar {
    id: u32,
    crystal: u32,
}

#[derive(Deserialize)]
pub struct StartArea {
    pub mission: u32,
    pub val: u32,
    pub item: u32,
    pub qty: u32,
}

#[derive(Deserialize)]
pub struct StartHouse {
    pub furniture: u32,
    pub pose: u32,
    pub pose_flag: u32,
    pub layout: (u32, i32, i32),
    pub energy: u32,
}

#[derive(Deserialize)]
pub struct Level {
    pub lv: u32,
    pub exp_to_next: u32,
    pub energy_cap: u32,
}

#[derive(Deserialize)]
pub struct RankCost {
    pub from: u32,
    pub money: i64,
    pub crystal: u32,
}

#[derive(Deserialize)]
pub struct StageData {
    pub energy: u32,
    pub money: u32,
    pub exp: u32,
    pub first_gems: i64,
    /// item id, rarity, quantity
    pub drops: Vec<(u32, u32, u32)>,
}

#[derive(Deserialize)]
pub struct Tutorial {
    gift_step: u32,
    gift_item: u32,
    gift_qty: u32,
    gift_char: u32,
}

/// Prizes are `[kind, rarity, pra1, pra2]`.
#[derive(Deserialize)]
pub struct LoginBonus {
    common: [u32; 4],
    sp: Vec<SpBonus>,
}

#[derive(Deserialize)]
struct SpBonus {
    id: u32,
    prize: [u32; 4],
}

pub static DATA: LazyLock<GameData> =
    LazyLock::new(|| serde_json::from_str(include_str!("game_data.json")).expect("src/game_data.json"));

fn prize(p: &[u32; 4]) -> model::Prize {
    model::Prize { kind: p[0], rarity: p[1], pra1: p[2], pra2: p[3] }
}

/// The calendar reward used when the LoginBonus table is missing.
pub fn common_bonus() -> model::Prize {
    prize(&DATA.login_bonus.common)
}

// ---------------------------------------------------------------------------------------------
// Time. One day boundary for everything: the game day starts at 05:00 UTC+8, which is 21:00 UTC
// (specs/startup_and_login.md, "Day boundary (phase 6)"). The client works the same way
// (`GData.InitData` keeps `GFunction.GetNextDayUnix(21)` as its shop refresh time,
// `TStageBonusData.InTime` counts a UTC hour of 21 or more as the next day) and kicks to the login
// page once its clock passes `server_time.next_crossday_unix`. Every module takes days, day starts
// and weekdays from the helpers here, never from its own arithmetic.

const DAY: i64 = 86400;
/// Seconds for one Intimacy energy point to come back (`GConst.FEMDOM_RECOVERY_TIME`).
const FEMDOM_PERIOD: i64 = 600;
/// The UTC hour the game day starts at (05:00 UTC+8).
pub const DAY_START_UTC_HOUR: i64 = 21;
/// Seconds from the game day's start to the next UTC midnight.
const SHIFT: i64 = (24 - DAY_START_UTC_HOUR) * 3600;

/// The game day as a day count.
pub fn game_day(now: i64) -> i64 {
    (now + SHIFT).div_euclid(DAY)
}

/// The game day's weekday with Monday as 0 and Sunday as 6: the bit order of the tables' weekday
/// masks (EventStage_C, StageBonus; `TStageBonusData.InTime`).
pub fn weekday(now: i64) -> u32 {
    (game_day(now) + 3).rem_euclid(7) as u32 // day 0, 1970-01-01, was a Thursday
}

/// Year, month, day of a day count (the usual civil-from-days rule).
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// The game day as a number like 20261214.
pub fn day_number(now: i64) -> u64 {
    let (y, m, d) = civil(game_day(now));
    (y * 10000 + m * 100 + d) as u64
}

/// The unix time a game day (a `game_day` count) starts at.
pub fn day_start(day: i64) -> i64 {
    day * DAY - SHIFT
}

/// The start of the game day `now` is in.
pub fn today_start(now: i64) -> i64 {
    day_start(game_day(now))
}

/// The next day start: `server_time.next_crossday_unix`, daily shop and ticket resets.

pub fn next_daily(now: i64) -> i64 {
    day_start(game_day(now) + 1)
}

/// Next Monday's day start.
fn next_weekly(now: i64) -> i64 {
    day_start(game_day(now) + 7 - i64::from(weekday(now)))
}

/// The day start of the next month's first day.
pub fn next_monthly(now: i64) -> i64 {
    let mut day = game_day(now) + 1;
    while civil(day).2 != 1 {
        day += 1;
    }
    day_start(day)
}

// ---------------------------------------------------------------------------------------------
// The save.

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Char {
    pub flag: u32,
    pub lv: u32,
    pub exp: u32,
    pub rank: u32,
    pub crystal: u32,
    pub femdom_lv: u32,
    pub femdom_exp: u32,
    pub potential_lv: u32,
    pub potential_flag: u32,
    pub style: u32,
}

/// Draw counts on one banner.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct GachaCount {
    /// draws since the last SSR (pity counter)
    pub count: u32,
    pub total: u32,
    /// draws counted toward step rewards (restarts on looped step sets)
    pub step: u32,
    /// targeted ally (directed wish) and bond points toward it
    pub target: u32,
    pub bond: u32,
    /// "Pay" contracts used on game day `pay_day`
    pub pay: u32,
    pub pay_day: i64,
    /// unix time the banner closes for this player (banners with limitHour), 0 = not started
    pub end: i64,
    /// free contracts used on game day `free_day`, and in all
    pub free_day_cnt: u32,
    pub free_day: i64,
    pub free_total: u32,
}

/// One player's saved state. Grows as more calls are built.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Player {
    pub id: u64,
    pub name: String,
    pub char_pic: u32,
    pub lv: u32,
    pub exp: u32,
    pub money: i64,
    pub gamept_free: i64,
    /// paid gems (the red counter)
    pub gamept_paid: i64,
    pub newhand_step: u32,
    pub newhand_flag: u32,
    pub now_energy: u32,
    pub last_energy_rec: i64,
    /// when the next Intimacy energy point started (0 while full)
    pub last_femdom_rec: i64,
    pub now_femdom: u32,
    pub background: u32,
    pub home_ed_id: u32,
    pub intro: String,
    pub bgm: u32,
    pub card_bg: u32,
    pub card_frame: u32,
    pub logindays: u32,
    /// day number of the last login and of the last login bonus
    pub login_day: u64,
    pub bonus_day: u64,
    /// VIP level, exp within it, and Mojo Mart renews used on game day `vip_renew_day`
    pub vip_lv: u32,
    pub vip_exp: u32,
    pub vip_renew_day: i64,
    pub vip_renews: u32,
    /// gem packs (point ids) bought at least once: their first-time bonus is used
    pub first_cash: std::collections::BTreeSet<u32>,
    /// First Purchase Gifts started, by the client's key (`id * 1000 + sn`)
    pub pay_login: BTreeMap<u32, crate::firstpay::Rec>,
    /// special login bonus id -> days claimed
    pub sp_days: BTreeMap<u32, u32>,
    /// monthly pass id -> pass
    pub passes: BTreeMap<u32, crate::pass::Pass>,
    /// comeback (BackBonus_C id) -> its current or last run
    pub backs: BTreeMap<u32, crate::comeback::Run>,
    /// spending rewards: AccumulateCost_C row -> points and tiers claimed in its current run
    pub spending: BTreeMap<u32, crate::spending::Spend>,
    /// hexagon map event -> the player's map
    pub hexagons: BTreeMap<u32, crate::comeback::Hexagon>,
    /// login calendar: month (yyyymm), login days claimed and make-ups used in it
    pub bonus_month: u32,
    pub bonus_days: u32,
    pub bonus_resign: u32,
    pub created: i64,
    pub last_login: i64,
    /// team index -> character ids
    pub teams: BTreeMap<u32, Vec<u32>>,
    pub items: BTreeMap<u32, u32>,
    pub chars: BTreeMap<u32, Char>,
    /// stage id -> star flag
    pub stages: BTreeMap<u32, u32>,
    /// common event -> the story icon chosen as its home picture (src/common.rs)
    pub home_pics: BTreeMap<u32, u32>,
    /// event stage id (EventStage_C, played with `stage/daily`) -> clear flag
    pub event_stages: BTreeMap<u32, u32>,
    /// mission id -> value, and when each period's values run out
    pub missions: BTreeMap<u32, u32>,
    /// deeds whose reward was taken
    pub mission_claimed: std::collections::BTreeSet<u32>,
    /// event id -> event points earned (prize kind 9); never spent
    #[serde(default)]
    pub event_points: BTreeMap<u32, u32>,
    /// event id -> exchange id -> times taken (EventChange_C)
    #[serde(default)]
    pub event_exchanges: BTreeMap<u32, BTreeMap<u32, u32>>,
    /// event id -> scenario chats unlocked (ScenarioChatList_C ids)
    #[serde(default)]
    pub chat_unlocks: BTreeMap<u32, Vec<u32>>,
    /// Chessboard event -> point id -> flag (bit 0 unlocked, 1 finished, 2 reward taken)
    #[serde(default)]
    pub board_points: BTreeMap<u32, BTreeMap<u32, u32>>,
    /// catch game event -> stage -> target items collected so far (CatchGame_C, at most the limit)
    #[serde(default)]
    pub catch_scores: BTreeMap<u32, BTreeMap<u32, u32>>,
    /// the catch play started last and not yet ended
    #[serde(default)]
    pub catch_run: Option<crate::catch::Run>,
    /// Shooting minigame: event id (= its level id) -> best stars and score (specs/shooting.md)
    #[serde(default)]
    pub shooting: BTreeMap<u32, crate::shooting::Rec>,
    /// the Shooting play in progress: its event and serial (`event/minigame/shooting/start`)
    #[serde(default)]
    pub shooting_try: (u32, String),
    /// music event -> total score, best play per sheet, skill levels, star rewards taken
    /// (specs/music.md)
    #[serde(default)]
    pub music: BTreeMap<u32, crate::music::Rec>,
    /// the music play started last (`event/music/start`)
    #[serde(default)]
    pub music_run: Option<crate::music::Run>,
    /// DMMD push-block puzzle: event -> doors opened and levels cleared (Sokoban_C)
    #[serde(default)]
    pub sokoban: BTreeMap<u32, crate::sokoban::Rec>,
    /// DMMD explore map and story branches: event -> map position, seen talks, unlocked branches
    #[serde(default)]
    pub explore: BTreeMap<u32, crate::explore::Rec>,
    /// DMMD pixel decor: event -> figures owned, board and walk-in played (specs/eightbits.md)
    #[serde(default)]
    pub eight_bits: BTreeMap<u32, crate::eightbits::Rec>,
    /// scenario deed id -> progress the server keeps (ScenarioMission_C; specs/deeds.md section 6)
    #[serde(default)]
    pub scenario_vals: BTreeMap<u32, u32>,
    /// scenario deeds claimed
    #[serde(default)]
    pub scenario_claimed: std::collections::BTreeSet<u32>,
    /// chapter id -> star milestone rewards claimed, bit (level - 1)
    #[serde(default)]
    pub chapter_flags: BTreeMap<u32, u32>,
    /// rerun event id -> the rerun start its old progress was cleared for (`event::reset_reruns`)
    #[serde(default)]
    pub rerun_seen: BTreeMap<u32, i64>,
    /// box event part chapter -> its part prize count and claim (specs/box_event.md)
    #[serde(default)]
    pub box_parts: BTreeMap<u32, crate::box_event::PartRec>,
    /// vote event -> group -> votes cast and picture picked (specs/vote.md)
    #[serde(default)]
    pub votes: BTreeMap<u32, BTreeMap<u32, crate::vote::Vote>>,
    /// special exchanges (nine-box, puzzles, card poke): event -> group -> record (specs/ninebox.md)
    #[serde(default)]
    pub ninebox: BTreeMap<u32, BTreeMap<u32, crate::ninebox::BoxRec>>,
    /// quiz event -> opened pages, cleared nodes, scores and results (specs/quiz.md)
    #[serde(default)]
    pub quiz: BTreeMap<u32, crate::quiz::Rec>,
    /// Rowing minigame: rowing event (Kyotei_C) -> best times, first-race and first-finish flags,
    /// days played and chest opened (specs/rowing.md)
    #[serde(default)]
    pub rowing: BTreeMap<u32, crate::rowing::Rec>,
    /// the rowing race in progress (`stage/kyotei_event/rowing_start`)
    #[serde(default)]
    pub rowing_try: Option<crate::rowing::Try>,
    /// Item making minigame: make-item event (MakeItem_C) -> highest level, best and total score
    /// (specs/makeitem.md)
    #[serde(default)]
    pub make_item: BTreeMap<u32, crate::makeitem::Rec>,
    /// the item making play in progress (`event/makeitem/start`)
    #[serde(default)]
    pub make_item_try: Option<crate::makeitem::Try>,
    /// event leaderboards: event id -> rank rewards taken, bit (stage - 1) (specs/leaderboard.md)
    #[serde(default)]
    pub rank_rewards: BTreeMap<u32, u32>,
    /// fund events: event id -> the player's record (specs/fund.md)
    #[serde(default)]
    pub fund: BTreeMap<u32, crate::fund::Saved>,
    /// build events: event id -> building id -> level (missing = 1; specs/buildings.md)
    #[serde(default)]
    pub buildings: BTreeMap<u32, BTreeMap<u32, u32>>,
    /// item collection: event id (the build event's type 19 sub-event) -> the gathering queue
    /// (specs/itemcoll.md)
    #[serde(default)]
    pub item_coll: BTreeMap<u32, crate::itemcoll::Rec>,
    /// Lost Relics: battle stage -> its team
    pub multi_teams: BTreeMap<u32, Vec<u32>>,
    /// Lost Relics: relic id -> its run
    pub relics: BTreeMap<u32, crate::relics::Run>,
    pub daily_end: i64,
    pub weekly_end: i64,
    pub monthly_end: i64,
    /// the stage attempt in progress: its serial and stage id
    pub stage_sn: String,
    pub stage_id: u32,
    /// the team index of the stage in progress (`DoStageRequest.team_idx`), for event point bonuses
    #[serde(default)]
    pub stage_team: u32,
    /// banner id -> draw counts (specs/contracts.md section 5)
    pub gacha: BTreeMap<u32, GachaCount>,
    /// Mystery Box and wheel: item draw group id -> its record (specs/contracts.md section 11)
    pub roulette: BTreeMap<u32, crate::roulette::Rec>,
    /// scenario cards: card id -> rank, fragments, flags (specs/scenario_cards.md)
    pub cards: BTreeMap<u32, crate::scenario::Card>,
    /// card contract id -> its record
    pub card_gacha: BTreeMap<u32, crate::scenario::Rec>,
    /// daily buys (gems for energy and items) made today (specs/shop.md section 8)
    pub daily_buys: crate::shop::DailyBuys,
    /// shards held for allies not owned yet
    pub pieces: BTreeMap<u32, u32>,
    pub friend_pt: i64,
    pub guild_pt: i64,
    /// friends and the Friend Code screen (specs/social.md)
    pub social: crate::social::Saved,
    /// mailbox (specs/shop.md section 5)
    pub mails: Vec<crate::mail::StoredMail>,
    /// the guild of one's settings
    pub guild: crate::guild::Settings,
    /// the Cabin (specs/house.md)
    pub house: crate::house::HouseState,
    /// Exploration (specs/exploration.md)
    pub exploration: crate::dispatch::Saved,
    /// the Workshop (specs/workshop.md)
    pub workshop: crate::alchemy::Saved,
    /// step-up packs (specs/shop.md section 10)
    pub phase_packs: crate::phasepack::Saved,
    /// custom mail ids already sent (mail.json)
    pub mail_got: Vec<String>,
    /// redeem codes already used, upper case (codes.json)
    pub codes_used: Vec<String>,
    pub mail_sn: u64,
    pub mail_version: i64,
}

impl Player {
    fn new(id: u64) -> Player {
        let now = api::now();
        let mut p = Player { id, created: now, last_login: now, ..Default::default() };
        p.give_start();
        p
    }

    /// The starting values of a new player (spec section 1).
    fn give_start(&mut self) {
        let s = &DATA.start;
        self.lv = self.lv.max(1);
        self.money = s.money;
        self.now_energy = s.energy;
        self.last_energy_rec = 0;
        self.now_femdom = s.femdom;
        self.background = s.background;
        self.bgm = s.bgm;
        self.card_bg = s.card_bg;
        self.card_frame = s.card_frame;
        self.logindays = 1;
        self.items = s.items.iter().copied().collect();
        self.chars = s
            .chars
            .iter()
            .map(|c| (c.id, Char { flag: 1, lv: 1, rank: 1, crystal: c.crystal, femdom_lv: 0, ..Default::default() }))
            .collect();
    }

    /// Marks every main story stage cleared with three stars (specs/stages.md), once the opening
    /// tutorial (stages 101 to 104) is done. No rewards are given for these clears.
    pub fn unlock_story(&mut self) {
        if !self.stages.contains_key(&104) {
            return;
        }
        let Some(t) = crate::tables::get() else { return };
        for &id in t.stages.keys().filter(|&&id| id < 10000 && id % 100 != 0) {
            *self.stages.entry(id).or_default() |= 15;
        }
    }

    pub fn energy_cap(&self) -> u32 {
        if let Some(&(_, energy, _)) = crate::growth::get().and_then(|g| g.player_levels.range(..=self.lv).next_back().map(|(_, v)| v)) {
            return energy;
        }
        DATA.levels.iter().rev().find(|l| l.lv <= self.lv).map_or(DATA.start.energy, |l| l.energy_cap)
    }

    /// Intimacy energy cap for the player's level (LvUp), or the starting amount without the table,
    /// plus the VIP level's `femdomPoint` ("Max Intimacy Points +n").
    pub fn femdom_cap(&self) -> u32 {
        crate::growth::get()
            .and_then(|g| g.player_levels.range(..=self.lv).next_back().map(|(_, v)| v.2))
            .unwrap_or(DATA.start.femdom)
            + crate::vip::perks(self).femdom_point
    }

    /// Takes Intimacy energy; it comes back one point per `FEMDOM_PERIOD` seconds.
    pub fn spend_femdom(&mut self, n: u32, now: i64) {
        let cap = self.femdom_cap();
        let was_full = self.now_femdom >= cap;
        self.now_femdom = self.now_femdom.saturating_sub(n);
        if self.now_femdom < cap && (was_full || self.last_femdom_rec == 0) {
            self.last_femdom_rec = now;
        }
    }

    /// Brings energy and the mission periods up to `now` (spec sections 1 and 6).
    pub fn refresh(&mut self, now: i64) {
        let cap = self.femdom_cap();
        while self.now_femdom < cap && self.last_femdom_rec > 0 && now - self.last_femdom_rec >= FEMDOM_PERIOD {
            self.now_femdom += 1;
            self.last_femdom_rec += FEMDOM_PERIOD;
        }
        if self.now_femdom >= cap {
            self.last_femdom_rec = 0;
        }
        let cap = self.energy_cap();
        let period = DATA.energy_period_secs;
        while self.now_energy < cap && self.last_energy_rec > 0 && now - self.last_energy_rec >= period {
            self.now_energy += 1;
            self.last_energy_rec += period;
        }
        use crate::mission::{Tab, reset};
        if now >= self.daily_end {
            reset(self, Tab::Daily);
            reset(self, Tab::Guild);
            crate::social::new_day(self);
            crate::house::new_day(self);
            crate::stage::new_day(self);
            crate::scenario_deed::new_day(self);
            self.daily_end = next_daily(now);
        }
        if now >= self.weekly_end {
            reset(self, Tab::Weekly);
            self.weekly_end = next_weekly(now);
        }
        if now >= self.monthly_end {
            reset(self, Tab::Monthly);
            crate::social::new_month(self);
            self.monthly_end = next_monthly(now);
        }
    }

    /// Takes energy; the refill period starts when this drops it below the cap.
    pub fn spend_energy(&mut self, n: u32, now: i64) {
        let cap = self.energy_cap();
        let was_full = self.now_energy >= cap;
        self.now_energy = self.now_energy.saturating_sub(n);
        crate::scenario_deed::count(self, crate::scenario_deed::ENERGY_USED, 0, n);
        if self.now_energy < cap && (was_full || self.last_energy_rec == 0) {
            self.last_energy_rec = now;
        }
    }

    /// Adds experience; each level gained adds the new cap on top of the current energy.
    pub fn add_exp(&mut self, exp: u32) {
        self.exp = self.exp.saturating_add(exp);
        if let Some(g) = crate::growth::get().filter(|g| !g.player_levels.is_empty()) {
            while let Some(&(need, _, _)) = g.player_levels.get(&self.lv) {
                if self.exp < need || !g.player_levels.contains_key(&(self.lv + 1)) {
                    break;
                }
                self.exp -= need;
                self.lv += 1;
                self.now_energy += self.energy_cap();
            }
            return;
        }
        while let Some(l) = DATA.levels.iter().find(|l| l.lv == self.lv) {
            if self.exp < l.exp_to_next || !DATA.levels.iter().any(|n| n.lv == self.lv + 1) {
                break;
            }
            self.exp -= l.exp_to_next;
            self.lv += 1;
            self.now_energy += self.energy_cap();
        }
    }

    /// Gives a prize as the client adds it: one already held at its most turns into its
    /// CommonRewardChange reward (`crate::change`, specs/contracts.md section 11).
    pub fn give(&mut self, p: &model::Prize) {
        crate::change::give(self, p);
    }

    /// Adds a prize with no conversion; `give` is the one to call.
    pub fn give_as_is(&mut self, p: &model::Prize) {
        match p.kind {
            1 => self.money = self.money.saturating_add(i64::from(p.pra2)),
            2 if p.pra1 == 2 => self.gamept_paid = self.gamept_paid.saturating_add(i64::from(p.pra2)),
            2 => self.gamept_free = self.gamept_free.saturating_add(i64::from(p.pra2)),
            3 => {
                let mut over = 0;
                crate::gacha::grant(self, p.pra1, p.pra2, &mut over);
            }
            // kind 5 is added exactly like an item (`GFunction.AddReward`)
            4 | 5 => {
                let n = self.items.entry(p.pra1).or_default();
                *n = n.saturating_add(p.pra2);
            }
            // resources: 1 coins, 2 gems, 3 energy, 4 Intimacy energy (EResources)
            6 => match p.pra1 {
                1 => self.money = self.money.saturating_add(i64::from(p.pra2)),
                2 => self.gamept_free = self.gamept_free.saturating_add(i64::from(p.pra2)),
                3 => self.now_energy = self.now_energy.saturating_add(p.pra2),
                4 => self.now_femdom = self.now_femdom.saturating_add(p.pra2),
                r => println!("resource {r} is not known; not given"),
            },
            8 if p.pra1 == 0 => self.house.coins = self.house.coins.saturating_add(u64::from(p.pra2)),
            // a Cabin bag item: bag id = type * 100000 + id, one at a time
            8 => {
                let n = self.house.items.entry(p.pra1 * 100_000 + p.pra2).or_default();
                *n = n.saturating_add(1);
            }
            // event points: pra1 = event id
            9 => {
                let n = self.event_points.entry(p.pra1).or_default();
                *n = n.saturating_add(p.pra2);
            }
            // player exp, with level-ups
            10 => self.add_exp(p.pra2),
            // story items: every one is owned from login (`collection::story_items`)
            14 => {}
            7 => {
                crate::vip::add_exp(self, p.pra2);
            }
            16 => {
                crate::scenario::add(self, p.pra1, p.pra2);
            }
            // a DMMD pixel decor figure, pra1 = figure id (specs/eightbits.md)
            crate::eightbits::FIGURE_KIND => crate::eightbits::give(self, p.pra1),
            k => println!("prize kind {k} is not known; not given"),
        }
    }

    fn energy_check(&self) -> energy::EnergyCheck {
        energy::EnergyCheck { now_energy: self.now_energy, last_energy_rec: self.last_energy_rec }
    }

    pub fn mission_response(&self) -> mission::MissionResponse {
        crate::mission::response(self)
    }

    /// The login reply: every part present, even when empty (spec section 1).
    fn login_res(&self) -> save::LoginRes {
        let basic = save::Basic {
            id: self.id,
            char_pic: self.char_pic,
            name: self.name.clone(),
            money: self.money,
            gamept_free: self.gamept_free,
            gamept_paid: self.gamept_paid,
            friend_pt: self.friend_pt,
            guild_pt: self.guild_pt,
            lv: self.lv,
            exp: self.exp,
            now_energy: self.now_energy,
            last_energy_rec: self.last_energy_rec,
            now_femdom: self.now_femdom,
            last_femdom_rec: self.last_femdom_rec,
            multi_teams: crate::relics::teams(self),
            teams: self
                .teams
                .iter()
                .map(|(idx, chars)| save::TeamInfo { idx: *idx, chars: chars.clone(), ..Default::default() })
                .collect(),
            achievement: Some(save::AchievementRec { logindays: self.logindays, ..Default::default() }),
            newhand_step: self.newhand_step,
            newhand_flag: self.newhand_flag,
            background: self.background,
            home_ed_id: self.home_ed_id,
            event_exchange_recs: crate::event::exchange_recs(self),
            ninebox_exchange_recs: crate::ninebox::login_recs(self),
            intro: self.intro.clone(),
            bgm: self.bgm,
            card_bg: self.card_bg,
            card_frame: self.card_frame,
            vip_lv: self.vip_lv,
            vip_exp: self.vip_exp,
            created: self.created,
            last_login: self.last_login,
            pay_login_bonus: crate::firstpay::recs(self),
            ..Default::default()
        };
        let bag = save::Bag {
            id: self.id,
            items: self
                .items
                .iter()
                .filter(|(_, qty)| **qty > 0)
                .filter_map(|(id, qty)| {
                    let exp_unix = crate::comeback::bag_exp(self, *id)?;
                    Some(save::bag::Item { id: *id, qty: *qty, exp_unix, ..Default::default() })
                })
                .collect(),
            chars: self
                .chars
                .iter()
                .map(|(id, c)| save::bag::Character {
                    id: *id,
                    flag: c.flag,
                    femdom_lv: c.femdom_lv,
                    femdom_exp: c.femdom_exp,
                    lv: c.lv,
                    exp: c.exp,
                    rank: c.rank,
                    potential_lv: c.potential_lv,
                    potential_flag: c.potential_flag,
                    style: c.style,
                    crystal: c.crystal,
                    ..Default::default()
                })
                // allies not owned yet whose shards are held: rank 0, flag 0 (specs/contracts.md)
                .chain(self.pieces.iter().filter(|(id, _)| !self.chars.contains_key(id)).map(|(id, n)| {
                    save::bag::Character { id: *id, crystal: *n, ..Default::default() }
                }))
                .collect(),
            story_items: crate::collection::story_items(),
            trigger_items: crate::collection::trigger_items(),
            scenario_cards: crate::scenario::bag(self),
            ..Default::default()
        };
        // Stages grouped by chapter: stage 101 belongs to chapter 100 (spec section 2).
        let mut chapters: BTreeMap<u32, Vec<save::stage::Rec>> = BTreeMap::new();
        for (id, flag) in &self.stages {
            chapters.entry(id - id % 100).or_default().push(save::stage::Rec { id: *id, flag: *flag, ..Default::default() });
        }
        let stage = save::Stage {
            id: self.id,
            main: chapters
                .into_iter()
                .map(|(id, stage_recs)| save::stage::ChapterRec {
                    id,
                    flag: self.chapter_flags.get(&id).copied().unwrap_or(0),
                    stage_recs,
                })
                .collect(),
            tower: Some(Default::default()),
            fund_event: Some(crate::fund::login_rec(self)),
            common_event: Some(crate::event::login_common_event_rec(self, crate::api::now())),
            kyotei_event_recs: Some(crate::rowing::login_rec(self)),
            map_event: Some(crate::event::map_event_rec(self, crate::api::now())),
            event: crate::stage::event_recs(self),
            point_event: crate::event::point_event_recs(self),
            box_event: crate::box_event::login_recs(self),
            vote_event: crate::vote::login_recs(self),
            // hexagon maps, then the DMMD events' and build events' chapters (`GData.SetEventChapterRes` clears and
            // refills the per-event records from this list alone)
            event_chapter_recs: crate::comeback::event_chapter_recs(self)
                .into_iter()
                .chain(crate::explore::chapter_recs(self))
                .chain(crate::buildings::chapter_recs(self))
                .collect(),
            multiteam_recs: crate::relics::recs(self, None),
            rank_event: Some(Default::default()),
            memories: crate::collection::memories(),
            ..Default::default()
        };
        let house = crate::house::to_pb(self);
        save::LoginRes {
            basic: Some(basic),
            bag: Some(bag),
            stage: Some(stage),
            social: Some(crate::social::to_pb(self)),
            dispatch: Some(crate::dispatch::to_pb(self)),
            alchemy: Some(crate::alchemy::state(self, api::now())),
            mission: Some(self.mission_response()),
            // overrides the energy values in basic, so it carries the same ones
            common_energy: Some(self.energy_check()),
            // the same list as `gs/events`; the client checks it before opening a daily stage
            now_events: Some(crate::event::now_events_pb(api::now())),
            house: Some(house),
            accumulate_cost: crate::spending::recs(self, api::now()),
            event_save: Some(save::EventSave {
                hexagon_map_recs: crate::comeback::hexagon_recs(self),
                buildings_recs: crate::buildings::login_recs(self),
                item_coll_recs: crate::itemcoll::recs(self),
                chat_list_recs: crate::chat::recs(self),
                scenario_board_recs: crate::board::recs(self),
                catch_recs: crate::catch::recs(self),
                music_recs: crate::music::recs(self),
                shooting_recs: crate::shooting::recs(self),
                sokoban_recs: crate::sokoban::recs(self),
                explore_recs: crate::explore::recs(self),
                eight_bits_recs: crate::eightbits::recs(self),
            }),
            ..Default::default()
        }
    }
}

/// A save in memory with the database rows it was last stored as.
struct Held {
    player: Player,
    rows: Option<Rows>,
}

/// The saves (specs/storage.md): table `players` and the `player_*` tables. A save is read from
/// the database on first use and kept in memory; every change is written through, only the rows
/// that differ, in one transaction.
#[derive(Clone)]
pub struct Players {
    saves: Arc<Mutex<BTreeMap<u64, Held>>>,
    db: Db,
    schema: Arc<Schema>,
}

impl Players {
    pub fn open(db: &Db) -> Result<Players, String> {
        let schema = crate::store::player();
        db.run(|c| schema.ensure(c))?;
        Ok(Players { saves: Arc::default(), db: db.clone(), schema: Arc::new(schema) })
    }

    /// Saves in a database that lives in memory only.
    #[cfg(test)]
    pub fn memory() -> Players {
        Players::open(&Db::memory()).expect("in-memory saves")
    }

    /// Puts the save of `id` into `saves` if the database has one. Err when it cannot be read.
    fn fetch(&self, saves: &mut BTreeMap<u64, Held>, id: u64) -> Result<bool, String> {
        if saves.contains_key(&id) {
            return Ok(true);
        }
        let key = i64::try_from(id).map_err(|_| format!("player id {id} is out of range"))?;
        let Some(rows) = self.db.run(|c| self.schema.load(c, key))? else { return Ok(false) };
        let value = self.schema.value(key, &rows).ok_or("save without its main row")?;
        let player = serde_json::from_value(value).map_err(|e| format!("save {id}: {e}"))?;
        saves.insert(id, Held { player, rows: Some(rows) });
        Ok(true)
    }

    /// Writes what changed in the held save of `id`.
    fn store(&self, held: &mut Held) -> Result<(), String> {
        let key = i64::try_from(held.player.id).map_err(|_| "player id out of range".to_string())?;
        let value = serde_json::to_value(&held.player).map_err(|e| e.to_string())?;
        let new = self.schema.rows(key, &value)?;
        self.db.tx(|c| self.schema.write(c, held.rows.as_ref(), &new))?;
        held.rows = Some(new);
        Ok(())
    }

    /// A storage failure: logged, the request is failed (503), and the save is dropped from
    /// memory so the next call starts again from what the database holds.
    fn failed(saves: &mut BTreeMap<u64, Held>, id: u64, e: &str) {
        println!("database: save {id} not stored: {e}");
        crate::db::mark_failed();
        saves.remove(&id);
    }

    /// Runs `f` on the player's save (made on first use, brought up to now) and stores what it
    /// changed. A panic in `f` fails only that request: the lock is taken back from the poisoned
    /// state on the next call (release builds check overflow), and the next write keeps what `f`
    /// changed.
    pub fn with<T>(&self, id: u64, f: impl FnOnce(&mut Player) -> T) -> T {
        let mut saves = self.saves.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Err(e) = self.fetch(&mut saves, id) {
            // never make a fresh save over one that could not be read
            println!("database: save {id} not read: {e}");
            crate::db::mark_failed();
            let mut scratch = Player::new(id);
            scratch.give_start();
            return f(&mut scratch);
        }
        let held = saves.entry(id).or_insert_with(|| Held { player: Player::new(id), rows: None });
        let p = &mut held.player;
        if p.chars.is_empty() {
            // a save from before the starting values were known
            p.give_start();
        }
        p.refresh(api::now());
        let out = f(p);
        if let Err(e) = self.store(held) {
            Players::failed(&mut saves, id, &e);
        }
        out
    }

    /// The ids of every save on this server.
    pub fn ids(&self) -> Vec<u64> {
        let saves = self.saves.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut ids: std::collections::BTreeSet<u64> = saves.keys().copied().collect();
        match self.db.run(|c| self.schema.ids(c)) {
            Ok(v) => ids.extend(v.into_iter().filter_map(|i| u64::try_from(i).ok())),
            Err(e) => println!("database: saves not listed: {e}"),
        }
        ids.into_iter().collect()
    }

    pub fn exists(&self, id: u64) -> bool {
        let mut saves = self.saves.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.fetch(&mut saves, id).unwrap_or(false)
    }

    /// Reads another save without making one; None when there is no such save.
    pub fn peek<T>(&self, id: u64, f: impl FnOnce(&Player) -> T) -> Option<T> {
        let mut saves = self.saves.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !self.fetch(&mut saves, id).unwrap_or(false) {
            return None;
        }
        saves.get(&id).map(|h| f(&h.player))
    }

    /// Changes another save if it exists, and stores the change.
    pub fn update(&self, id: u64, f: impl FnOnce(&mut Player)) {
        let mut saves = self.saves.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !self.fetch(&mut saves, id).unwrap_or(false) {
            return;
        }
        if let Some(held) = saves.get_mut(&id) {
            f(&mut held.player);
            if let Err(e) = self.store(held) {
                Players::failed(&mut saves, id, &e);
            }
        }
    }

    /// Stores `player` as it is, replacing any save with its id (imports).
    pub fn put(&self, player: Player) -> Result<(), String> {
        let mut saves = self.saves.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let id = player.id;
        self.fetch(&mut saves, id)?;
        let mut held = Held { player, rows: saves.remove(&id).and_then(|h| h.rows) };
        self.store(&mut held)?;
        saves.insert(id, held);
        Ok(())
    }

    /// Removes the save of `id`; false when there was none.
    pub fn delete(&self, id: u64) -> Result<bool, String> {
        let mut saves = self.saves.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        saves.remove(&id);
        let key = i64::try_from(id).map_err(|_| "player id out of range".to_string())?;
        Ok(self.db.tx(|c| self.schema.delete(c, key))? > 0)
    }

    /// Takes over a `players.json` of the file-based server. Returns the number of saves.
    pub fn import_json(&self, bytes: &[u8]) -> Result<usize, String> {
        let old: BTreeMap<u64, Player> = serde_json::from_slice(bytes).map_err(|e| format!("players.json: {e}"))?;
        let n = old.len();
        for (id, mut p) in old {
            p.id = id;
            self.put(p)?;
        }
        Ok(n)
    }
}

/// The player id for a game server call, or the 401 the client expects for a bad token.
pub fn player_id(acc: &Accounts, headers: &HeaderMap) -> Result<u64, Response> {
    acc.player(headers).ok_or_else(|| fail(StatusCode::UNAUTHORIZED, "please sign in again"))
}

/// An empty 200, for calls whose reply the client does not read.
pub fn empty() -> Response {
    ok(&save::SetName::default())
}

// ---------------------------------------------------------------------------------------------
// Handlers.

/// Whether login gives the progress unlocks: top player level, owned allies maxed and the main
/// story marked cleared. The server starts with them off (`--unlocks on` turns them on; the
/// value here is only what tests see) and leaves those to be earned; the free shop and the full
/// currencies stay either way.
static UNLOCKS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn set_unlocks(on: bool) {
    UNLOCKS.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// The progress unlocks of a login (see `UNLOCKS`).
fn progress_unlocks(p: &mut Player, on: bool) {
    if on {
        crate::growth::max_team(p);
        p.unlock_story();
    }
}

/// `GET gs/game/loginres` -> `LoginRes`.
pub async fn login_res(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    let res = players.with(id, |p| {
        let now = api::now();
        let today = day_number(now);
        if p.login_day != today {
            if p.login_day != 0 {
                p.logindays += 1;
            }
            p.login_day = today;
        }
        p.last_login = now;
        crate::shop::top_up(p);
        progress_unlocks(p, UNLOCKS.load(std::sync::atomic::Ordering::Relaxed));
        crate::collection::unlock(p);
        crate::alchemy::refill(&mut p.workshop, now);
        crate::house::top_up(p);
        crate::comeback::start_runs(p, now);
        crate::scenario_deed::login(p);
        crate::guild::refill_stand_ins(p, now);
        for (id, cleared) in crate::event::reset_reruns(p, now) {
            println!("rerun {id}: old progress cleared ({cleared})");
        }
        let opened = crate::buildings::open_story(p);
        if opened > 0 {
            println!("build events: {opened} story stage(s) with no map in this build counted as cleared");
        }
        p.login_res()
    });
    Ok(ok(&res))
}

/// `POST gs/game/name`, `SetName{name}`. The client does not read the reply.
pub async fn set_name(
    State(acc): State<Accounts>,
    State(players): State<Players>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: save::SetName = decode(&headers, &body)?;
    let name: String = req.name.trim().chars().take(32).collect();
    if name.is_empty() {
        return Err(fail(StatusCode::BAD_REQUEST, "empty name"));
    }
    println!("game/name: player {id} is now {name:?}");
    players.with(id, |p| p.name = name);
    Ok(empty())
}

/// `POST gs/game/nh_flag`, `SetNewHandFlag{step, flag_idx}`: keep the larger step, set the flag bit
/// (player_data.md section 4). Reaching the gift step takes the tutorial gifts and sets the
/// intimacy level, which the client does by itself without reporting (new_player_flow.md section 4).
pub async fn set_newhand(
    State(acc): State<Accounts>,
    State(players): State<Players>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: save::SetNewHandFlag = decode(&headers, &body)?;
    let (step, flag) = players.with(id, |p| {
        let t = &DATA.tutorial;
        if p.newhand_step < t.gift_step && req.step >= t.gift_step {
            if let Some(qty) = p.items.get_mut(&t.gift_item) {
                *qty = qty.saturating_sub(t.gift_qty);
            }
            if let Some(c) = p.chars.get_mut(&t.gift_char) {
                c.femdom_lv = c.femdom_lv.max(1);
            }
        }
        p.newhand_step = p.newhand_step.max(req.step);
        if req.flag_idx < 32 {
            p.newhand_flag |= 1 << req.flag_idx;
        }
        (p.newhand_step, p.newhand_flag)
    });
    println!("game/nh_flag: player {id} sent step {} flag {} -> step {step}, flags {flag:#x}", req.step, req.flag_idx);
    Ok(empty())
}

/// `POST gs/game/teaminfo`, `TeamInfo{idx, chars}`: store the team. Characters the player does not
/// own are refused.
pub async fn set_team(
    State(acc): State<Accounts>,
    State(players): State<Players>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: save::TeamInfo = decode(&headers, &body)?;
    players.with(id, |p| {
        if req.chars.iter().any(|c| *c != 0 && !p.chars.contains_key(c)) {
            return Err(fail(StatusCode::BAD_REQUEST, "character not owned"));
        }
        p.teams.insert(req.idx, req.chars.clone());
        Ok(empty())
    })
}

/// `POST gs/game/pic`, `SetPic{pic_id}`: the helper character shown at home.
pub async fn set_pic(
    State(acc): State<Accounts>,
    State(players): State<Players>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: save::SetPic = decode(&headers, &body)?;
    players.with(id, |p| {
        if !p.chars.contains_key(&req.pic_id) {
            return Err(fail(StatusCode::BAD_REQUEST, "character not owned"));
        }
        p.char_pic = req.pic_id;
        Ok(empty())
    })
}

/// `GET gs/energy/common` -> `EnergyCheck`.
pub async fn energy_common(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    Ok(ok(&players.with(id, |p| p.energy_check())))
}

/// `GET gs/energy/femdom` -> `EnergyCheck` with the intimacy energy.
pub async fn energy_femdom(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    let (now_energy, last_energy_rec) = players.with(id, |p| (p.now_femdom, p.last_femdom_rec));
    Ok(ok(&energy::EnergyCheck { now_energy, last_energy_rec }))
}

/// `GET gs/game/bonus` -> `GetLoginBonus`. The first call of a game day grants the prizes and
/// lists them; later calls that day list the entries without prizes (spec section 6). `common` is
/// the monthly calendar (`crate::bonus`), `re_sign` the make-ups used this month.
pub async fn login_bonus(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    let res = players.with(id, |p| {
        let sn = day_number(api::now());
        let grant = p.bonus_day != sn;
        p.bonus_day = sn;
        let b = &DATA.login_bonus;
        let common = crate::bonus::today(p, sn, grant, &prize(&b.common));
        let re_sign = p.bonus_resign;
        // the special bonuses from LoginBonusSp_C; without it, the fixed list in game_data.json
        let sp = match crate::bonus::special(p, sn, grant, api::now()) {
            Some(sp) => sp,
            None => {
                let mut rec = |id: u32, pr: &[u32; 4]| {
                    let pr = prize(pr);
                    if grant {
                        p.give(&pr);
                    }
                    bonus::BonusRec { id, sn, day: 1, prize: if grant { vec![pr] } else { vec![] }, ..Default::default() }
                };
                b.sp.iter().map(|s| rec(s.id, &s.prize)).collect()
            }
        };
        let (subscri, subscri_resign) = crate::pass::login(p, sn, grant, api::now());
        let salmon = crate::comeback::login(p, api::now());
        bonus::GetLoginBonus { re_sign, common: Some(common), sp, subscri, subscri_resign, salmon, ..Default::default() }
    });
    Ok(ok(&res))
}

/// `GET gs/mission/{kind}` -> `MissionResponse` (the same content as in the login reply).
pub async fn missions(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    Ok(ok(&players.with(id, |p| p.mission_response())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_fails_only_its_own_request() {
        let players = Players::memory();
        let other = players.clone();
        let hit = std::thread::spawn(move || other.with(7, |p| { p.exp = u32::MAX; p.exp += 1; }));
        assert!(hit.join().is_err());
        assert_eq!(players.with(7, |p| p.exp.saturating_add(0)), u32::MAX);
    }

    #[test]
    fn saves_come_back_from_the_database() {
        let db = Db::memory();
        let first = Players::open(&db).unwrap();
        first.with(7, |p| {
            p.name = "Ann".into();
            p.items.insert(10001, 5);
        });
        first.with(7, |p| p.items.insert(10002, 1));
        // a second store on the same database stands for a restarted server
        let second = Players::open(&db).unwrap();
        assert_eq!(second.ids(), vec![7]);
        assert!(second.exists(7) && !second.exists(8));
        let (name, a, b, chars) = second.peek(7, |p| (p.name.clone(), p.items[&10001], p.items[&10002], p.chars.len())).unwrap();
        assert_eq!((name.as_str(), a, b), ("Ann", 5, 1));
        assert!(chars > 0, "the starting allies were stored");
        second.update(7, |p| p.lv = 9);
        assert_eq!(Players::open(&db).unwrap().peek(7, |p| p.lv), Some(9));
        assert!(second.delete(7).unwrap());
        assert!(Players::open(&db).unwrap().ids().is_empty());
    }

    #[test]
    fn a_failed_write_drops_the_save_from_memory() {
        let db = Db::memory();
        let players = Players::open(&db).unwrap();
        players.with(7, |p| p.lv = 3);
        db.run(|c| c.batch("ALTER TABLE \"player_items\" RENAME TO \"gone\"")).unwrap();
        // the change cannot be written: the request is failed and memory forgets the save
        players.with(7, |p| {
            p.lv = 50;
            p.items.insert(424_242, 1);
        });
        db.run(|c| c.batch("ALTER TABLE \"gone\" RENAME TO \"player_items\"")).unwrap();
        assert_eq!(players.peek(7, |p| (p.lv, p.items.contains_key(&424_242))), Some((3, false)), "back to what was stored");
    }

    /// Every save of the file-based server on this PC, if it is still here, goes through the
    /// tables and comes back the same.
    #[test]
    fn old_save_files_survive_the_move() {
        for file in ["data/players.json", "data/players.json.imported", "../local/merge/data-before-db/players.json"] {
            let Ok(bytes) = std::fs::read(file) else { continue };
            let old: BTreeMap<u64, serde_json::Value> = serde_json::from_slice(&bytes).unwrap();
            let db = Db::memory();
            let players = Players::open(&db).unwrap();
            assert_eq!(players.import_json(&bytes).unwrap(), old.len());
            let fresh = Players::open(&db).unwrap();
            for (id, _) in &old {
                let typed: Player = serde_json::from_value(old[id].clone()).unwrap();
                let back = fresh.peek(*id, |p| serde_json::to_value(p).unwrap()).expect("save");
                let mut want = serde_json::to_value(&typed).unwrap();
                want["id"] = (*id).into();
                assert_eq!(back, want, "save {id} of {file}");
            }
        }
    }

    #[test]
    fn game_days() {
        // 2026-12-14 19:57:53 UTC is still game day 14 (03:57 on the 15th in UTC+8).
        let now = 1797278273;
        assert_eq!(day_number(now), 20261214);
        assert_eq!(next_daily(now), 1797282000);
        assert_eq!(next_weekly(now), 1797800400);
        assert_eq!(next_monthly(now), 1798750800);
    }

    #[test]
    fn the_day_turns_at_21_utc() {
        // 2026-12-15 20:59:59 UTC (04:59:59 on the 16th in UTC+8) is still the 15th, a Tuesday.
        let before = 1797368399;
        let at = before + 1;
        assert_eq!((day_number(before), weekday(before)), (20261215, 1));
        assert_eq!((day_number(at), weekday(at)), (20261216, 2));
        assert_eq!(today_start(before), 1797282000);
        assert_eq!(today_start(at), at);
        assert_eq!(next_daily(before), at);
        assert_eq!(next_daily(at), at + DAY);
        assert_eq!(day_start(game_day(at)), at);
        // Sunday 2026-12-20 is weekday 6; the weekly reset is Monday 2026-12-21 05:00 UTC+8.
        let sunday = at + 4 * DAY + 3600;
        assert_eq!((day_number(sunday), weekday(sunday)), (20261220, 6));
        assert_eq!(next_weekly(sunday), at + 5 * DAY);
        assert_eq!(next_weekly(at + 5 * DAY), at + 12 * DAY, "on Monday the next reset is a week away");
    }

    #[test]
    fn unlocks_off_leaves_level_and_story_alone() {
        let mut p = Player::default();
        p.lv = 3;
        p.stages.insert(104, 15);
        progress_unlocks(&mut p, false);
        assert_eq!((p.lv, p.stages.len()), (3, 1));
        progress_unlocks(&mut p, true);
        if crate::tables::get().is_some() {
            assert!(p.stages.len() > 1, "story marked cleared with unlocks on");
        }
    }

    #[test]
    fn level_up_adds_the_new_cap() {
        let mut p = Player::new(1);
        p.spend_energy(10, 1000);
        assert_eq!((p.now_energy, p.last_energy_rec), (50, 1000));
        p.add_exp(300);
        assert_eq!((p.lv, p.exp, p.now_energy), (2, 0, 112));
    }

    #[test]
    fn energy_refills_one_per_period() {
        let mut p = Player::new(1);
        p.spend_energy(3, 1000);
        p.refresh(1000 + 650);
        assert_eq!((p.now_energy, p.last_energy_rec), (59, 1600));
    }
}
