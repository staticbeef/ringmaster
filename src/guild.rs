//! The guild on a one-player server. Two kinds of guild exist: the player's own guild, which
//! the player leads (every save starts in one, named after the player), and the Local Guild, an
//! open guild with no Guild Master that the player can join as a plain member. Leaving,
//! disbanding, searching, creating and joining move the player between them (specs/guild.md).
//! The client disables the Guild Shop tab while `Social.guild_id` is 0 (specs/shop.md section 7).
//! The own guild also holds stand-ins: made-up members and applicants that never act on their
//! own, so `guild/permit`, `guild/reject`, `guild/member/remove` and `guild/member/adjust` have
//! someone to act on. A new stand-in applies at each login while none is pending, and one joins
//! as a member while there is none (specs/guild.md section 6).

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::http::HeaderMap;
use serde::{Deserialize, Serialize};

use crate::accounts::Accounts;
use crate::api::{decode, ok};
use crate::pb::guild;
use crate::player::{Player, Players, Reply, empty, player_id};

/// Which guild the player is in.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Membership {
    /// leads their own guild (saves from before membership was kept start here)
    #[default]
    Own,
    /// a plain member of the Local Guild
    Local,
    /// in no guild
    None,
}

/// The guild's settings, saved with the player.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub membership: Membership,
    /// the own guild's name (empty: named after the player)
    pub name: String,
    /// empty until set: the default message is shown
    pub bulletin: String,
    /// mascot (0 until set: 1 is used)
    pub pic_id: u32,
    pub audited: bool,
    /// Elemental Charm: Devotion Points already claimed this week, and the week they count for
    pub charm_claimed: u32,
    pub charm_week: i64,
    /// stand-in members of the own guild (the player is not listed here)
    pub members: Vec<StandIn>,
    /// stand-in applicants waiting for Accept or Reject
    pub applicants: Vec<StandIn>,
    /// stand-ins made so far, for the next one's id and name
    pub stand_ins_made: u32,
}

/// A made-up guild member or applicant. Stand-ins never act on their own: no chat, no
/// donations, nothing that changes with time.
#[derive(Clone, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct StandIn {
    pub id: u64,
    pub name: String,
    /// profile icon (a character id)
    pub char_pic: u32,
    pub lv: u32,
    /// guild position while a member: 0 member, 1 Vice Guild Master
    pub title: u32,
    /// the time shown as last login (when the stand-in was made)
    pub last_login: i64,
    /// Devotion Points shown on the member row (weekly and in all)
    pub week_activity: u32,
    pub activity: u32,
}

/// One Elemental Charm reward: the Devotion Points it needs and what it gives.
#[derive(Clone, Copy)]
pub struct Charm {
    pub need: u32,
    pub reward: crate::tables::Reward,
}

static CHARMS: std::sync::OnceLock<Vec<Charm>> = std::sync::OnceLock::new();

/// Reads the Elemental Charm rewards from Guild.bytes (`GData.LoadGuildData`): i32 count of
/// 4-byte level rows, then i32 count of charm rows (u16 points needed, 10-byte reward).
pub fn load(dir: &std::path::Path) {
    let read = || -> Result<Vec<Charm>, String> {
        let b = std::fs::read(dir.join("Guild.bytes")).map_err(|e| format!("Guild: {e}"))?;
        let mut r = crate::tables::Rd { b: &b, p: 0 };
        let levels = r.i32()?;
        r.take(levels.max(0) as usize * 4)?;
        let mut out = Vec::new();
        for _ in 0..r.i32()? {
            out.push(Charm { need: r.u16()?, reward: crate::alchemy::reward(&mut r)? });
        }
        Ok(out)
    };
    let charms = match read() {
        Ok(c) => {
            crate::detail!("guild: {} charm rewards", c.len());
            c
        }
        Err(e) => {
            crate::detail!("guild: charm rewards not loaded ({e})");
            Vec::new()
        }
    };
    let _ = CHARMS.set(charms);
}

fn charms() -> &'static [Charm] {
    CHARMS.get().map(Vec::as_slice).unwrap_or(&[])
}

/// Devotion Points shown on the charm track: offline nobody else earns them, so the track is
/// kept full.
fn charm_points() -> u32 {
    charms().iter().map(|c| c.need).max().unwrap_or(0)
}

/// Points already claimed this week (a new week starts over).
fn claimed(p: &mut Player) -> u32 {
    if p.guild.charm_week != p.weekly_end {
        p.guild.charm_week = p.weekly_end;
        p.guild.charm_claimed = 0;
    }
    p.guild.charm_claimed
}

/// Claims every charm reward up to `points` that was not claimed yet.
pub fn claim_charms(p: &mut Player, points: u32) -> Vec<crate::pb::model::Prize> {
    let from = claimed(p);
    let mut prizes = Vec::new();
    for c in charms().iter().filter(|c| c.need > from && c.need <= points) {
        let z = crate::shop::prize(&c.reward, 1);
        p.give(&z);
        prizes.push(z);
    }
    p.guild.charm_claimed = from.max(points);
    prizes
}

const DEFAULT_BULLETIN: &str = "A guild of one on the local server.";

/// The Local Guild: an open guild that always exists, with no Guild Master. Player ids start at
/// 100001, so its id never meets a player's own guild.
pub const LOCAL_ID: u64 = 1;
const LOCAL_NAME: &str = "Local Guild";
const LOCAL_BULLETIN: &str = "The local server's open guild. Anyone can join, and nobody leads it.";
const LOCAL_PIC: u32 = 1;
const NOT_FOUND: &str = "No guild matches this search.";

/// Coins a new guild costs (`UI_GuildSearch.CreateClick` checks them before sending).
pub const CREATE_COST: i64 = 100_000;

/// Member titles: 2 shows as Guild Master, 0 as a member (1 would be Vice Guild Master).
const LEADER: u32 = 2;
const MEMBER: u32 = 0;

/// `guild/apply` codes the client reads (`GuildApplicationResponse.code`).
const APPLY_IN_GUILD: u32 = 5;
const APPLY_FAILED: u32 = 6;
const APPLY_JOINED: u32 = 8;
/// `guild/new`: 0 created, 1 "This guild name is already in use."
const NEW_REFUSED: u32 = 1;
/// `guild/member/leave`: 0 left, 1 not a member, 2 a Guild Master can't leave.
const LEAVE_NOT_MEMBER: u32 = 1;
const LEAVE_LEADER: u32 = 2;
/// `guild/breakup`: 0 disbanded; anything else only closes the loading screen.
const BREAKUP_REFUSED: u32 = 1;
const VICE: u32 = 1;
/// `guild/permit`: 1 "This guild has no available spots.", 3 "This applicant has already joined
/// another guild."
const PERMIT_FULL: u32 = 1;
const PERMIT_GONE: u32 = 3;
/// `guild/member/remove` and `guild/member/adjust`: 1 "You are not a member of this guild.",
/// 2 "This member doesn't exist.", 3 "You are not authorized to perform this action."
const NOT_MEMBER: u32 = 1;
const NO_SUCH_MEMBER: u32 = 2;
const NOT_ALLOWED: u32 = 3;
/// `guild/member/adjust`: 4 shows nothing, 5 "This guild already has the maximum permitted
/// number of Vice Guild Masters."
const ADJUST_BAD_TITLE: u32 = 4;
const ADJUST_VICE_FULL: u32 = 5;

/// Members a level 1 guild holds, the player included (`GData.GetGuildMaxMember`: 30 plus a
/// per-level bonus that is 0 for the guild levels this server uses).
const MAX_MEMBERS: usize = 30;
/// Vice Guild Masters a guild may have. The client does not hold the retail number; this is a
/// local rule.
pub const MAX_VICE: usize = 2;

/// Stand-in ids start here. Player ids count up from 100001, so they never get this far.
pub const STAND_IN_BASE: u64 = 9_000_000_000_000;
const STAND_IN_NAMES: [&str; 12] = [
    "Mika", "Rowan", "Juniper", "Sol", "Wren", "Tamsin", "Ezra", "Lark", "Oriel", "Pip", "Sable", "Quill",
];
/// Character ids used as stand-in icons (all are allies the client has pictures for).
const STAND_IN_PICS: [u32; 6] = [10003, 11002, 12002, 10007, 11004, 12003];

/// One of the two guilds a player can see.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Which {
    Own,
    Local,
}

fn current(p: &Player) -> Option<Which> {
    match p.guild.membership {
        Membership::Own => Some(Which::Own),
        Membership::Local => Some(Which::Local),
        Membership::None => None,
    }
}

fn own_name(p: &Player) -> String {
    if !p.guild.name.is_empty() {
        p.guild.name.clone()
    } else if p.name.is_empty() {
        "My Guild".into()
    } else {
        format!("{}'s Guild", p.name)
    }
}

fn which_id(p: &Player, w: Which) -> u64 {
    match w {
        Which::Own => p.id,
        Which::Local => LOCAL_ID,
    }
}

fn which_name(p: &Player, w: Which) -> String {
    match w {
        Which::Own => own_name(p),
        Which::Local => LOCAL_NAME.into(),
    }
}

fn which_pic(p: &Player, w: Which) -> u32 {
    match w {
        Which::Own => p.guild.pic_id.max(1),
        Which::Local => LOCAL_PIC,
    }
}

/// The player's guild id for `Social.guild_id`: 0 while in no guild.
pub fn current_id(p: &Player) -> u64 {
    current(p).map_or(0, |w| which_id(p, w))
}

/// The player's guild name for profiles: empty while in no guild.
pub fn name(p: &Player) -> String {
    current(p).map_or_else(String::new, |w| which_name(p, w))
}

/// A version the client has not seen: `GData.SetGuildData` skips a guild whose version it holds.
fn version() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as i64)
}

/// A guild as the client sees it. The player is listed only in the guild they are in, so a
/// guild looked at from the search screen has no members and the client does not adopt it.
fn view(p: &mut Player, w: Which) -> guild::Guild {
    let member = current(p) == Some(w);
    let mut members = Vec::new();
    let mut tbd = Vec::new();
    if member {
        members.push(guild::guild::Member {
            id: p.id,
            title: if w == Which::Own { LEADER } else { MEMBER },
            activity: charm_points(),
            rcv_activity: claimed(p),
            week_activity: charm_points(),
        });
        if w == Which::Own {
            members.extend(p.guild.members.iter().map(|s| guild::guild::Member {
                id: s.id,
                title: s.title,
                activity: s.activity,
                rcv_activity: 0,
                week_activity: s.week_activity,
            }));
            tbd = p.guild.applicants.iter().map(|s| s.id).collect();
        }
    }
    let (bulletin, flag) = match w {
        Which::Own if p.guild.bulletin.is_empty() => (DEFAULT_BULLETIN.to_string(), p.guild.audited),
        Which::Own => (p.guild.bulletin.clone(), p.guild.audited),
        Which::Local => (LOCAL_BULLETIN.to_string(), false),
    };
    guild::Guild {
        id: which_id(p, w),
        name: which_name(p, w),
        bulletin,
        lv: 1,
        pic_id: which_pic(p, w),
        flag: u32::from(flag),
        member_len: members.len() as u32,
        members,
        tbd,
        activity: charm_points(),
        prize_board_activity: charm_points(),
        version: version(),
        prize_board_end_unix: p.weekly_end,
        ..Default::default()
    }
}

/// Members of a guild as the player sees it: the player while in it, plus the own guild's
/// stand-ins.
fn member_count(p: &Player, w: Which) -> u32 {
    let stand_ins = if w == Which::Own { p.guild.members.len() } else { 0 };
    (usize::from(current(p) == Some(w)) + stand_ins) as u32
}

fn simple(p: &Player, w: Which) -> guild::GuildSimpleInfo {
    guild::GuildSimpleInfo {
        id: which_id(p, w),
        pic_id: which_pic(p, w),
        name: which_name(p, w),
        lv: 1,
        member_num: member_count(p, w),
        activity: charm_points(),
    }
}

/// The guild a `GetGuildRequest` asks for: by id, else by name (case is ignored, part of the
/// name is enough), else the player's own current guild.
fn find(p: &Player, id: u64, name: &str) -> Option<Which> {
    let name = name.trim().to_lowercase();
    let mut known = vec![Which::Local];
    if p.guild.membership == Membership::Own {
        known.push(Which::Own);
    }
    if id != 0 {
        known.into_iter().find(|&w| which_id(p, w) == id)
    } else if !name.is_empty() {
        known.into_iter().find(|&w| which_name(p, w).to_lowercase().contains(&name))
    } else {
        current(p)
    }
}

/// The reply for no guild: id 0, so applying to it fails, and the Join page it opens says why.
fn not_found() -> guild::Guild {
    guild::Guild { bulletin: NOT_FOUND.into(), ..Default::default() }
}

/// `GET gs/guild/info` -> `GuildSimpleInfo`: the player's guild (all zero while in none).
pub async fn info(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    let res = players.with(id, |p| current(p).map(|w| simple(p, w)).unwrap_or_default());
    Ok(ok(&res))
}

/// `POST gs/guild/save`, `GetGuildRequest{id, name}` -> `GetGuildResponse`: the guild asked for.
/// The client reads `guild` without a null check, so a guild that is not found (or no guild at
/// all) comes back as an empty one.
pub async fn save(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: guild::GetGuildRequest = decode(&headers, &body).unwrap_or_default();
    let res = players.with(id, |p| guild::GetGuildResponse {
        guild: Some(find(p, req.id, &req.name).map_or_else(not_found, |w| view(p, w))),
    });
    Ok(ok(&res))
}

/// `GET gs/guild/rand` -> `GetRandGuilds`: the guilds offered on the search screen, which is
/// only the Local Guild.
pub async fn rand(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    let res = players.with(id, |p| guild::GetRandGuilds { infos: vec![simple(p, Which::Local)] });
    Ok(ok(&res))
}

/// `POST gs/guild/info`, `GuildSetInfoRequest{bulletin, pic_id, audited}`: saves the settings of
/// the guild the player leads.
pub async fn set_info(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: guild::GuildSetInfoRequest = decode(&headers, &body)?;
    players.with(id, |p| {
        if p.guild.membership == Membership::Own {
            p.guild.bulletin = req.bulletin;
            p.guild.pic_id = req.pic_id;
            p.guild.audited = req.audited;
        }
    });
    Ok(empty())
}

pub fn apply_to(p: &mut Player, guild_id: u64) -> u32 {
    if p.guild.membership != Membership::None {
        APPLY_IN_GUILD
    } else if guild_id == LOCAL_ID {
        p.guild.membership = Membership::Local;
        APPLY_JOINED
    } else {
        APPLY_FAILED
    }
}

/// `POST gs/guild/apply`, `GuildApplicationRequest{guild_id}` -> `GuildApplicationResponse`:
/// the Local Guild takes the player at once (code 8); nothing else can be joined.
pub async fn apply(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: guild::GuildApplicationRequest = decode(&headers, &body)?;
    let code = players.with(id, |p| apply_to(p, req.guild_id));
    Ok(ok(&guild::GuildApplicationResponse { code }))
}

pub fn create(p: &mut Player, req: guild::NewGuildRequest) -> guild::NewGuildResponse {
    let name = req.name.trim().to_string();
    let refused = p.guild.membership != Membership::None
        || name.is_empty()
        || name.eq_ignore_ascii_case(LOCAL_NAME)
        || p.money < CREATE_COST;
    if refused {
        return guild::NewGuildResponse { guild: None, code: NEW_REFUSED };
    }
    p.money -= CREATE_COST;
    p.guild.membership = Membership::Own;
    p.guild.name = name;
    p.guild.bulletin = req.bulletin.chars().take(150).collect();
    p.guild.pic_id = req.pic_id;
    p.guild.audited = req.audit;
    p.guild.members.clear();
    p.guild.applicants.clear();
    refill_stand_ins(p, crate::api::now());
    guild::NewGuildResponse { guild: Some(view(p, Which::Own)), code: 0 }
}

/// `POST gs/guild/new`, `NewGuildRequest{name, bulletin, pic_id, audit}` -> `NewGuildResponse`:
/// founds the player's own guild for 100000 coins, with the player as Guild Master.
pub async fn new(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: guild::NewGuildRequest = decode(&headers, &body)?;
    Ok(ok(&players.with(id, |p| create(p, req))))
}

pub fn leave_guild(p: &mut Player) -> u32 {
    match p.guild.membership {
        Membership::None => LEAVE_NOT_MEMBER,
        Membership::Own => LEAVE_LEADER,
        Membership::Local => {
            p.guild.membership = Membership::None;
            0
        }
    }
}

/// `GET gs/guild/member/leave` -> `LeaveGuild`: a member leaves the Local Guild. The Guild
/// Master of the own guild cannot leave it (the client already stops them).
pub async fn leave(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    let code = players.with(id, leave_guild);
    Ok(ok(&guild::LeaveGuild { code }))
}

pub fn disband(p: &mut Player) -> u32 {
    if p.guild.membership != Membership::Own {
        return BREAKUP_REFUSED;
    }
    p.guild.membership = Membership::None;
    p.guild.name.clear();
    p.guild.bulletin.clear();
    p.guild.pic_id = 0;
    p.guild.audited = false;
    p.guild.members.clear();
    p.guild.applicants.clear();
    0
}

/// `GET gs/guild/breakup` -> `GuildBreakUp`: the Guild Master disbands their own guild.
pub async fn breakup(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    let code = players.with(id, disband);
    Ok(ok(&guild::GuildBreakUp { code }))
}

/// `GET gs/guild/prizes/{points}` -> `GuildGetActivityPrizesResponse`: claims the charm rewards
/// up to the points asked for (at most the full track).
pub async fn prizes(
    State(acc): State<Accounts>,
    State(players): State<Players>,
    headers: HeaderMap,
    UrlPath(points): UrlPath<u32>,
) -> Reply {
    let id = player_id(&acc, &headers)?;
    let res = players.with(id, |p| {
        // charms are a guild's; a player in no guild gets none
        if p.guild.membership == Membership::None {
            return guild::GuildGetActivityPrizesResponse { prizes: vec![], last_get_activity: p.guild.charm_claimed };
        }
        let prizes = claim_charms(p, points.min(charm_points()));
        guild::GuildGetActivityPrizesResponse { prizes, last_get_activity: p.guild.charm_claimed }
    });
    Ok(ok(&res))
}

// ---------------------------------------------------------------------------------------------
// Stand-ins and the calls on other members and applicants.

/// Makes the next stand-in: an id no player can have, a name, icon and level from short lists.
fn make_stand_in(p: &mut Player, now: i64) -> StandIn {
    let n = p.guild.stand_ins_made;
    p.guild.stand_ins_made += 1;
    let i = n as usize;
    StandIn {
        id: STAND_IN_BASE + u64::from(n) + 1,
        name: STAND_IN_NAMES[i % STAND_IN_NAMES.len()].to_string(),
        char_pic: STAND_IN_PICS[i % STAND_IN_PICS.len()],
        lv: 20 + (n * 7) % 40,
        title: MEMBER,
        last_login: now,
        week_activity: 40 + (n * 13) % 60,
        activity: 200 + (n * 37) % 300,
    }
}

/// The stand-in rule, run at login and when the own guild is founded: while the player leads
/// their own guild, a new stand-in applies when no applicant is pending, and one joins as a
/// member when the guild has no stand-in member. Nothing happens in the Local Guild or in no
/// guild.
pub fn refill_stand_ins(p: &mut Player, now: i64) {
    if p.guild.membership != Membership::Own {
        return;
    }
    if p.guild.members.is_empty() {
        let s = make_stand_in(p, now);
        p.guild.members.push(s);
    }
    if p.guild.applicants.is_empty() {
        let s = make_stand_in(p, now);
        p.guild.applicants.push(s);
    }
}

/// A stand-in the player can see (a member or applicant of the own guild), by id.
fn stand_in(p: &Player, id: u64) -> Option<(&StandIn, bool)> {
    if p.guild.membership != Membership::Own {
        return None;
    }
    p.guild
        .members
        .iter()
        .map(|s| (s, true))
        .chain(p.guild.applicants.iter().map(|s| (s, false)))
        .find(|(s, _)| s.id == id)
}

/// `game/info/basic` for a stand-in: what the member and applicant rows draw (name, icon,
/// level, last login, profile message).
pub fn stand_in_basic(p: &Player, id: u64) -> Option<crate::pb::model::UserBasicInfo> {
    stand_in(p, id).map(|(s, member)| crate::pb::model::UserBasicInfo {
        user_id: s.id,
        name: s.name.clone(),
        char_pic: s.char_pic,
        last_login: s.last_login,
        lv: s.lv,
        intro: if member { "Stand-in guild member.".into() } else { "Stand-in applicant.".into() },
    })
}

/// `game/info/detail` for a stand-in (the name card opened from a member row).
pub fn stand_in_detail(p: &Player, id: u64) -> Option<crate::pb::model::UserDetailInfo> {
    stand_in(p, id).map(|(s, member)| crate::pb::model::UserDetailInfo {
        user_id: s.id,
        name: s.name.clone(),
        intro: if member { "Stand-in guild member.".into() } else { "Stand-in applicant.".into() },
        created: s.last_login,
        char_num: 1,
        guild_name: if member { own_name(p) } else { String::new() },
        chars: vec![crate::pb::model::user_detail_info::Character { id: s.char_pic, lv: s.lv, rank: 1, femdom_lv: 0 }],
        lv: s.lv,
        card_bg: 60006,
        card_frame: 55001,
        ..Default::default()
    })
}

/// Accept: pending stand-in applicants become members (title 0) while there is room. Code 0
/// lists those who joined; 1 when none fit; 3 when none of the ids is a pending applicant (or
/// the player does not lead the guild).
pub fn permit_applicants(p: &mut Player, ids: &[u64]) -> guild::GuildPermissionResponse {
    if p.guild.membership != Membership::Own {
        return guild::GuildPermissionResponse { code: PERMIT_GONE, members: vec![] };
    }
    let mut joined = Vec::new();
    let mut full = false;
    for &id in ids {
        let Some(i) = p.guild.applicants.iter().position(|s| s.id == id) else { continue };
        if 1 + p.guild.members.len() >= MAX_MEMBERS {
            full = true;
            continue;
        }
        let mut s = p.guild.applicants.remove(i);
        s.title = MEMBER;
        p.guild.members.push(s);
        joined.push(id);
    }
    let code = if !joined.is_empty() {
        0
    } else if full {
        PERMIT_FULL
    } else {
        PERMIT_GONE
    };
    guild::GuildPermissionResponse { code, members: joined }
}

/// Reject: the stand-in applicants asked for are dropped. Every id asked for is listed back, as
/// the client drops exactly those from its list.
pub fn reject_applicants(p: &mut Player, ids: Vec<u64>) -> guild::GuildRejectionResponse {
    if p.guild.membership == Membership::Own {
        p.guild.applicants.retain(|s| !ids.contains(&s.id));
    }
    guild::GuildRejectionResponse { rejection_id: ids }
}

/// Remove: the Guild Master drops a stand-in member. 1 while in no guild, 3 in the Local
/// Guild (a plain member) or for the player's own id, 2 for any other id.
pub fn remove_member(p: &mut Player, id: u64) -> u32 {
    match p.guild.membership {
        Membership::None => NOT_MEMBER,
        Membership::Local => NOT_ALLOWED,
        Membership::Own if id == p.id => NOT_ALLOWED,
        Membership::Own => match p.guild.members.iter().position(|s| s.id == id) {
            Some(i) => {
                p.guild.members.remove(i);
                0
            }
            None => NO_SUCH_MEMBER,
        },
    }
}

/// Position: the Guild Master makes a stand-in member a Vice Guild Master (title 1) or a plain
/// member (0). Handing over Guild Master (2) is refused with 3: the own guild stays the
/// player's. 5 when the Vice Guild Masters are full, 4 for a title the client never sends.
pub fn adjust_member(p: &mut Player, id: u64, title: u32) -> u32 {
    match p.guild.membership {
        Membership::None => return NOT_MEMBER,
        Membership::Local => return NOT_ALLOWED,
        Membership::Own => {}
    }
    if id == p.id {
        return NOT_ALLOWED;
    }
    let Some(i) = p.guild.members.iter().position(|s| s.id == id) else { return NO_SUCH_MEMBER };
    match title {
        LEADER => NOT_ALLOWED,
        VICE => {
            let vices = p.guild.members.iter().filter(|s| s.title == VICE && s.id != id).count();
            if vices >= MAX_VICE {
                ADJUST_VICE_FULL
            } else {
                p.guild.members[i].title = VICE;
                0
            }
        }
        MEMBER => {
            p.guild.members[i].title = MEMBER;
            0
        }
        _ => ADJUST_BAD_TITLE,
    }
}

/// `POST gs/guild/permit`, `GuildPermissionRequest{applier}` -> `GuildPermissionResponse`.
pub async fn permit(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: guild::GuildPermissionRequest = decode(&headers, &body)?;
    Ok(ok(&players.with(id, |p| permit_applicants(p, &req.applier))))
}

/// `POST gs/guild/reject`, `GuildRejectionRequest{applier}` -> `GuildRejectionResponse`: the reply
/// has no code; the client drops the ids listed in `rejection_id` and says "Applicant rejected."
pub async fn reject(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: guild::GuildRejectionRequest = decode(&headers, &body)?;
    Ok(ok(&players.with(id, |p| reject_applicants(p, req.applier))))
}

/// `POST gs/guild/member/remove`, `GuildRemoveMemberRequest{member_id}` ->
/// `GuildRemoveMemberResponse`.
pub async fn remove(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: guild::GuildRemoveMemberRequest = decode(&headers, &body)?;
    let code = players.with(id, |p| remove_member(p, req.member_id));
    Ok(ok(&guild::GuildRemoveMemberResponse { code }))
}

/// `POST gs/guild/member/adjust`, `GuildAdjustmentRequest{member_id, title}` ->
/// `GuildAdjustmentResponse`.
pub async fn adjust(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: guild::GuildAdjustmentRequest = decode(&headers, &body)?;
    let code = players.with(id, |p| adjust_member(p, req.member_id, req.title));
    Ok(ok(&guild::GuildAdjustmentResponse { code }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tables::Reward;

    #[test]
    fn charms_claim_once_per_week() {
        let _ = CHARMS.set(vec![
            Charm { need: 50, reward: Reward { kind: 1, rarity: 0, pra1: 0, pra2: 100 } },
            Charm { need: 120, reward: Reward { kind: 1, rarity: 0, pra1: 0, pra2: 200 } },
        ]);
        let mut p = Player::default();
        p.weekly_end = 1000;
        assert_eq!(claim_charms(&mut p, 50).len(), 1);
        assert_eq!(claim_charms(&mut p, 120).len(), 1);
        assert!(claim_charms(&mut p, 120).is_empty());
        p.weekly_end = 2000;
        assert_eq!(claim_charms(&mut p, 120).len(), 2);
    }

    fn player() -> Player {
        let mut p = Player::default();
        p.id = 100_001;
        p.name = "Ann".into();
        p.money = 150_000;
        p
    }

    #[test]
    fn old_saves_lead_their_own_guild() {
        let s: Settings = serde_json::from_str(r#"{"bulletin":"hi","pic_id":3}"#).unwrap();
        assert_eq!(s.membership, Membership::Own);
        let p = player();
        assert_eq!(current_id(&p), 100_001);
        assert_eq!(name(&p), "Ann's Guild");
    }

    #[test]
    fn disband_then_join_then_leave() {
        let mut p = player();
        assert_eq!(leave_guild(&mut p), LEAVE_LEADER);
        assert_eq!(disband(&mut p), 0);
        assert_eq!(current_id(&p), 0);
        assert_eq!(name(&p), "");
        assert_eq!(disband(&mut p), BREAKUP_REFUSED);
        assert_eq!(leave_guild(&mut p), LEAVE_NOT_MEMBER);
        assert_eq!(apply_to(&mut p, 42), APPLY_FAILED);
        assert_eq!(apply_to(&mut p, LOCAL_ID), APPLY_JOINED);
        assert_eq!(current_id(&p), LOCAL_ID);
        assert_eq!(apply_to(&mut p, LOCAL_ID), APPLY_IN_GUILD);
        let g = view(&mut p, Which::Local);
        assert_eq!(g.members.len(), 1);
        assert_eq!(g.members[0].title, MEMBER);
        assert_eq!(disband(&mut p), BREAKUP_REFUSED);
        assert_eq!(leave_guild(&mut p), 0);
        assert_eq!(current_id(&p), 0);
    }

    #[test]
    fn create_costs_coins_and_makes_a_leader() {
        let mut p = player();
        let req = |name: &str| guild::NewGuildRequest {
            name: name.into(),
            bulletin: "x".repeat(200),
            pic_id: 7,
            audit: true,
        };
        assert_eq!(create(&mut p, req("Mine")).code, NEW_REFUSED);
        disband(&mut p);
        assert_eq!(create(&mut p, req("local guild")).code, NEW_REFUSED);
        assert_eq!(create(&mut p, req("  ")).code, NEW_REFUSED);
        let res = create(&mut p, req(" Mine "));
        assert_eq!(res.code, 0);
        assert_eq!(p.money, 50_000);
        let g = res.guild.unwrap();
        assert_eq!((g.id, g.name.as_str(), g.pic_id, g.flag), (100_001, "Mine", 7, 1));
        assert_eq!(g.bulletin.chars().count(), 150);
        assert_eq!(g.members[0].title, LEADER);
        disband(&mut p);
        assert_eq!(create(&mut p, req("Again")).code, NEW_REFUSED);
        assert_eq!(p.money, 50_000);
    }

    #[test]
    fn search_by_id_or_name() {
        let mut p = player();
        assert_eq!(find(&p, 0, ""), Some(Which::Own));
        assert_eq!(find(&p, LOCAL_ID, ""), Some(Which::Local));
        assert_eq!(find(&p, 100_001, ""), Some(Which::Own));
        assert_eq!(find(&p, 5, ""), None);
        assert_eq!(find(&p, 0, " LOCAL "), Some(Which::Local));
        assert_eq!(find(&p, 0, "ann"), Some(Which::Own));
        assert_eq!(find(&p, 0, "nothing"), None);
        disband(&mut p);
        assert_eq!(find(&p, 0, ""), None);
        assert_eq!(find(&p, 100_001, ""), None);
        assert!(view(&mut p, Which::Local).members.is_empty());
    }

    #[test]
    fn stand_ins_refill_at_login_only_in_the_own_guild() {
        let mut p = player();
        refill_stand_ins(&mut p, 500);
        assert_eq!((p.guild.members.len(), p.guild.applicants.len()), (1, 1));
        let (m, a) = (p.guild.members[0].clone(), p.guild.applicants[0].clone());
        assert!(m.id > STAND_IN_BASE && a.id > STAND_IN_BASE && m.id != a.id);
        assert_eq!((m.title, m.last_login), (MEMBER, 500));
        // nothing new while an applicant is pending and a member is there
        refill_stand_ins(&mut p, 600);
        assert_eq!((p.guild.members.len(), p.guild.applicants.len()), (1, 1));
        // the guild data shows them: members after the player, applicants in tbd
        let g = view(&mut p, Which::Own);
        assert_eq!(g.members.iter().map(|x| x.id).collect::<Vec<_>>(), vec![p.id, m.id]);
        assert_eq!(g.tbd, vec![a.id]);
        assert_eq!(g.member_len, 2);
        assert_eq!(simple(&p, Which::Own).member_num, 2);
        // the rows' profiles come from game/info/basic
        let b = stand_in_basic(&p, a.id).unwrap();
        assert_eq!((b.name.as_str(), b.lv), (a.name.as_str(), a.lv));
        assert!(stand_in_detail(&p, m.id).unwrap().guild_name.ends_with("Guild"));
        assert!(stand_in_basic(&p, 12345).is_none());
        // after reject and remove, the next login brings one of each again
        reject_applicants(&mut p, vec![a.id]);
        assert_eq!(remove_member(&mut p, m.id), 0);
        refill_stand_ins(&mut p, 700);
        assert_eq!((p.guild.members.len(), p.guild.applicants.len()), (1, 1));
        assert!(p.guild.applicants[0].id != a.id && p.guild.members[0].id != m.id);
        // disbanding clears them; the Local Guild never has any
        disband(&mut p);
        assert!(p.guild.members.is_empty() && p.guild.applicants.is_empty());
        apply_to(&mut p, LOCAL_ID);
        refill_stand_ins(&mut p, 800);
        assert!(p.guild.members.is_empty() && p.guild.applicants.is_empty());
        assert_eq!(view(&mut p, Which::Local).members.len(), 1);
        assert!(stand_in_basic(&p, a.id).is_none());
        // founding a guild brings them at once
        leave_guild(&mut p);
        assert_eq!(create(&mut p, guild::NewGuildRequest { name: "New".into(), ..Default::default() }).code, 0);
        assert_eq!((p.guild.members.len(), p.guild.applicants.len()), (1, 1));
    }

    #[test]
    fn permit_moves_the_applicant_into_the_members() {
        let mut p = player();
        refill_stand_ins(&mut p, 0);
        let a = p.guild.applicants[0].id;
        let r = permit_applicants(&mut p, &[a, 77]);
        assert_eq!((r.code, r.members), (0, vec![a]));
        assert!(p.guild.applicants.is_empty());
        assert_eq!(p.guild.members.iter().filter(|s| s.id == a && s.title == MEMBER).count(), 1);
        // asking again: not an applicant any more
        let r = permit_applicants(&mut p, &[a]);
        assert_eq!((r.code, r.members.len()), (PERMIT_GONE, 0));
        // a full guild has no spots
        refill_stand_ins(&mut p, 0);
        let b = p.guild.applicants[0].id;
        while p.guild.members.len() + 1 < MAX_MEMBERS {
            let s = make_stand_in(&mut p, 0);
            p.guild.members.push(s);
        }
        let r = permit_applicants(&mut p, &[b]);
        assert_eq!((r.code, r.members.len()), (PERMIT_FULL, 0));
        assert_eq!(p.guild.applicants.len(), 1);
        // the Local Guild has nobody to accept
        let mut q = player();
        disband(&mut q);
        apply_to(&mut q, LOCAL_ID);
        assert_eq!(permit_applicants(&mut q, &[b]).code, PERMIT_GONE);
    }

    #[test]
    fn reject_drops_the_applicant() {
        let mut p = player();
        refill_stand_ins(&mut p, 0);
        let a = p.guild.applicants[0].id;
        let r = reject_applicants(&mut p, vec![a, 8]);
        assert_eq!(r.rejection_id, vec![a, 8]);
        assert!(p.guild.applicants.is_empty());
        assert_eq!(p.guild.members.len(), 1);
        assert!(view(&mut p, Which::Own).tbd.is_empty());
    }

    #[test]
    fn remove_drops_a_member() {
        let mut p = player();
        refill_stand_ins(&mut p, 0);
        let m = p.guild.members[0].id;
        assert_eq!(remove_member(&mut p, 100_001), NOT_ALLOWED);
        assert_eq!(remove_member(&mut p, 5), NO_SUCH_MEMBER);
        assert_eq!(remove_member(&mut p, m), 0);
        assert!(p.guild.members.is_empty());
        assert_eq!(remove_member(&mut p, m), NO_SUCH_MEMBER);
        assert_eq!(view(&mut p, Which::Own).members.len(), 1);
        disband(&mut p);
        assert_eq!(remove_member(&mut p, m), NOT_MEMBER);
        apply_to(&mut p, LOCAL_ID);
        assert_eq!(remove_member(&mut p, m), NOT_ALLOWED);
    }

    #[test]
    fn adjust_changes_position_within_the_vice_limit() {
        let mut p = player();
        for _ in 0..3 {
            let s = make_stand_in(&mut p, 0);
            p.guild.members.push(s);
        }
        let ids: Vec<u64> = p.guild.members.iter().map(|s| s.id).collect();
        assert_eq!(adjust_member(&mut p, ids[0], VICE), 0);
        assert_eq!(adjust_member(&mut p, ids[1], VICE), 0);
        assert_eq!(adjust_member(&mut p, ids[2], VICE), ADJUST_VICE_FULL);
        assert_eq!(p.guild.members[2].title, MEMBER);
        // a Vice Guild Master asked to stay one is not counted against itself
        assert_eq!(adjust_member(&mut p, ids[1], VICE), 0);
        assert_eq!(adjust_member(&mut p, ids[0], MEMBER), 0);
        assert_eq!(adjust_member(&mut p, ids[2], VICE), 0);
        let titles: Vec<u32> = view(&mut p, Which::Own).members.iter().map(|m| m.title).collect();
        assert_eq!(titles, vec![LEADER, MEMBER, VICE, VICE]);
        // handing over Guild Master is refused; the player stays leader
        assert_eq!(adjust_member(&mut p, ids[0], LEADER), NOT_ALLOWED);
        assert_eq!(p.guild.members[0].title, MEMBER);
        assert_eq!(adjust_member(&mut p, ids[0], 9), ADJUST_BAD_TITLE);
        assert_eq!(adjust_member(&mut p, 100_001, MEMBER), NOT_ALLOWED);
        assert_eq!(adjust_member(&mut p, 5, VICE), NO_SUCH_MEMBER);
        disband(&mut p);
        assert_eq!(adjust_member(&mut p, ids[0], VICE), NOT_MEMBER);
    }
}
