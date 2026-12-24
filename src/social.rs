//! Social calls (specs/social.md): friends, the Friend Code screen and other players' info.
//! Offline the other players are the other saves on this server. A friend request is accepted at
//! once on both sides, and each friend gives 10 friend points a day.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::http::HeaderMap;
use serde::{Deserialize, Serialize};

use crate::accounts::Accounts;
use crate::api::{decode, now, ok};
use crate::pb::{friend, invitation, model, social};
use crate::player::{Player, Players, Reply, player_id};
use crate::tables::{Rd, Reward};

/// Friend points a friend gives each day (the client adds `pt * 10` itself).
pub const POINTS_PER_FRIEND: i64 = 10;

/// The player's friends and Friend Code state.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    /// friend id -> flag: 1 once today's friend points are collected
    pub friends: BTreeMap<u64, u32>,
    /// players asking to be friends
    pub requests: Vec<u64>,
    /// friends whose points were collected today
    pub pt_today: u32,
    /// the code (player id) this player entered on the Friend Code screen, 0 for none
    pub invited: u64,
    /// players who entered this player's code
    pub invitees: Vec<u64>,
    /// of those, how many entered it this month
    pub invitees_month: u32,
    /// Friend Code rewards claimed, by row index
    pub claimed: [u32; 4],
}

/// Called at the start of a new game day.
pub fn new_day(p: &mut Player) {
    for f in p.social.friends.values_mut() {
        *f = 0;
    }
    p.social.pt_today = 0;
}

/// Called at the start of a new month: friends entering this player's code pay again.
pub fn new_month(p: &mut Player) {
    p.social.invitees_month = 0;
    p.social.claimed[2] = 0;
}

/// The login and `social/save` record.
pub fn to_pb(p: &Player) -> social::Social {
    social::Social {
        id: p.id,
        version: now().saturating_mul(1_000_000_000),
        guild_id: crate::guild::current_id(p),
        join_count: 1,
        friends_rec: Some(social::FriendsRec {
            friends: p.social.friends.iter().map(|(&id, &flag)| social::Friend { id, flag }).collect(),
            tbd: p.social.requests.clone(),
            todat_get_pt: p.social.pt_today,
        }),
    }
}

/// `GET gs/social/save/{version}` -> `Social`.
pub async fn save(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    Ok(ok(&players.with(id, |p| to_pb(p))))
}

pub(crate) fn basic(p: &Player) -> model::UserBasicInfo {
    model::UserBasicInfo {
        user_id: p.id,
        name: p.name.clone(),
        char_pic: p.char_pic,
        last_login: p.last_login,
        lv: p.lv,
        intro: p.intro.clone(),
    }
}

/// `GET gs/social/friend/rand` -> `FriendGetRandList`: the other saves that are not friends yet.
pub async fn rand(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    let mine = players.with(id, |p| p.social.clone());
    let infos = players
        .ids()
        .into_iter()
        .filter(|o| *o != id && !mine.friends.contains_key(o))
        .filter_map(|o| players.peek(o, basic))
        .collect();
    Ok(ok(&friend::FriendGetRandList { infos }))
}

/// Result codes of `social/friend/apply` and `permit`: 0 is success.
const CODE_OK: u32 = 0;
const CODE_NO_PLAYER: u32 = 1;
const CODE_ALREADY: u32 = 2;

/// Makes two players friends on both sides and drops any request between them.
fn befriend(players: &Players, me: u64, other: u64) -> u32 {
    if other == me || !players.exists(other) {
        return CODE_NO_PLAYER;
    }
    let already = players.with(me, |p| {
        p.social.requests.retain(|r| *r != other);
        p.social.friends.insert(other, 0).is_some()
    });
    players.update(other, |o| {
        o.social.requests.retain(|r| *r != me);
        o.social.friends.entry(me).or_insert(0);
    });
    if already { CODE_ALREADY } else { CODE_OK }
}

/// `POST gs/social/friend/apply`, `FriendApplicationRequest{user_id}`: accepted at once (local
/// rule, there is no one to answer).
pub async fn apply(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: friend::FriendApplicationRequest = decode(&headers, &body)?;
    let code = befriend(&players, id, req.user_id);
    println!("social/friend/apply: {id} -> {} code {code}", req.user_id);
    Ok(ok(&friend::FriendApplicationResponse { code }))
}

/// `POST gs/social/friend/permit`, `FriendPermissionRequest{applier}`.
pub async fn permit(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: friend::FriendPermissionRequest = decode(&headers, &body)?;
    let code = befriend(&players, id, req.applier);
    Ok(ok(&friend::FriendPermissionResponse { code }))
}

/// `POST gs/social/friend/reject`, `FriendRejectionRequest{applier[]}`.
pub async fn reject(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: friend::FriendRejectionRequest = decode(&headers, &body)?;
    players.with(id, |p| p.social.requests.retain(|r| !req.applier.contains(r)));
    Ok(ok(&friend::FriendRejectionResponse { rejection_id: req.applier }))
}

/// `POST gs/social/friend/remove`, `FriendRemoveRequest{friend_id[]}`: removed on both sides.
pub async fn remove(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: friend::FriendRemoveRequest = decode(&headers, &body)?;
    players.with(id, |p| {
        for f in &req.friend_id {
            p.social.friends.remove(f);
        }
    });
    for f in &req.friend_id {
        players.update(*f, |o| {
            o.social.friends.remove(&id);
        });
    }
    Ok(crate::player::empty())
}

/// `POST gs/social/friend/getpt`, `FriendGetPtRequest{friend_id[]}` -> `FriendGetPtResponse`:
/// `pt` is how many friends gave points now.
pub async fn get_pt(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: friend::FriendGetPtRequest = decode(&headers, &body)?;
    let res = players.with(id, |p| collect_points(p, &req.friend_id));
    Ok(ok(&res))
}

fn collect_points(p: &mut Player, ids: &[u64]) -> friend::FriendGetPtResponse {
    let mut n = 0;
    for f in ids {
        if let Some(flag) = p.social.friends.get_mut(f).filter(|fl| **fl == 0) {
            *flag = 1;
            n += 1;
        }
    }
    p.social.pt_today += n;
    p.friend_pt += i64::from(n) * POINTS_PER_FRIEND;
    friend::FriendGetPtResponse { pt: n, today_get_pt: p.social.pt_today }
}

/// `POST gs/game/info/basic`, `GetUserBasicInfoRequest{user_id}` -> `GetUserBasicInfoResponse`.
/// The asking player's guild stand-ins are answered too (specs/guild.md section 6); other ids
/// that are not saves on this server are left out.
pub async fn basic_info(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let me = player_id(&acc, &headers)?;
    let req: model::GetUserBasicInfoRequest = decode(&headers, &body)?;
    let infos = req
        .user_id
        .iter()
        .filter_map(|&u| {
            players.peek(u, basic).or_else(|| players.peek(me, |p| crate::guild::stand_in_basic(p, u)).flatten())
        })
        .collect();
    Ok(ok(&model::GetUserBasicInfoResponse { infos }))
}

/// `POST gs/game/info/detail`, `GetUserDetailInfoRequest{user_id}` -> `GetUserDetailInfoResponse`.
/// The asking player's guild stand-ins are answered too.
pub async fn detail_info(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let me = player_id(&acc, &headers)?;
    let req: model::GetUserDetailInfoRequest = decode(&headers, &body)?;
    let infos = req
        .user_id
        .iter()
        .filter_map(|&u| {
            players.peek(u, |p| model::UserDetailInfo {
                user_id: p.id,
                name: p.name.clone(),
                vip_lv: p.vip_lv,
                max_stage_id: p.stages.keys().filter(|&&s| s < 10000).max().copied().unwrap_or(0),
                created: p.created,
                char_num: p.chars.len() as u32,
                guild_name: crate::guild::name(p),
                chars: p
                    .chars
                    .iter()
                    .map(|(&id, c)| model::user_detail_info::Character { id, lv: c.lv, rank: c.rank, femdom_lv: c.femdom_lv })
                    .collect(),
                lv: p.lv,
                card_bg: p.card_bg,
                card_frame: p.card_frame,
                ..Default::default()
            })
            .or_else(|| players.peek(me, |p| crate::guild::stand_in_detail(p, u)).flatten())
        })
        .collect();
    Ok(ok(&model::GetUserDetailInfoResponse { infos }))
}

// ---------------------------------------------------------------------------------------------
// Friend Code (the Invite table).

/// One Friend Code row: how many times it can pay and what it pays.
#[derive(Clone)]
pub struct InviteRow {
    pub count: u32,
    pub reward: Reward,
}

static INVITE: OnceLock<Vec<InviteRow>> = OnceLock::new();

/// Reads `Invite.bytes`: i32 count, then u8 id, u8 count, 10-byte reward.
pub fn load(dir: &Path) {
    let read = || -> Result<Vec<InviteRow>, String> {
        let b = std::fs::read(dir.join("Invite.bytes")).map_err(|e| format!("Invite: {e}"))?;
        let mut r = Rd { b: &b, p: 0 };
        let mut out = Vec::new();
        for _ in 0..r.i32()? {
            r.u8()?;
            let count = r.u8()?;
            out.push(InviteRow { count, reward: crate::alchemy::reward(&mut r)? });
        }
        Ok(out)
    };
    let rows = read().unwrap_or_else(|e| {
        crate::detail!("friend code: not loaded ({e})");
        Vec::new()
    });
    let _ = INVITE.set(rows);
}

fn invite_rows() -> &'static [InviteRow] {
    INVITE.get().map_or(&[], |v| v.as_slice())
}

/// Times each Friend Code row has been earned: 0 entered a code, 1 entered a code and paid
/// (never offline), 2 a friend entered this player's code (this month), 3 that friend paid
/// (never offline).
fn earned(p: &Player) -> [u32; 4] {
    let mut e = [u32::from(p.social.invited != 0), 0, p.social.invitees_month, 0];
    for (i, row) in invite_rows().iter().enumerate().take(4) {
        e[i] = e[i].min(row.count);
    }
    e
}

fn invitation_info(p: &Player) -> social::InvitationInfo {
    social::InvitationInfo {
        code: p.id.to_string(),
        invitee: p.social.invited,
        prize_num: earned(p).to_vec(),
        received_num: p.social.claimed.to_vec(),
        reset_end_unix: crate::player::next_monthly(now()),
    }
}

/// `GET gs/social/invite` -> `GetInvitationInfoResponse`.
pub async fn invite_info(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    let info = players.with(id, |p| invitation_info(p));
    Ok(ok(&invitation::GetInvitationInfoResponse { info: Some(info) }))
}

/// Result codes of `POST social/invite`: 0 is success.
const INVITE_BAD_CODE: u32 = 1;
const INVITE_USED: u32 = 2;

/// `POST gs/social/invite`, `InviteUserRequest{code}` -> `InviteUserResponse`. A code is another
/// save's player id; it can be entered once.
pub async fn invite(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: invitation::InviteUserRequest = decode(&headers, &body)?;
    let code = req.code.trim().parse::<u64>().unwrap_or(0);
    let used = players.with(id, |p| p.social.invited != 0);
    let res_code = if used {
        INVITE_USED
    } else if code == 0 || code == id || !players.exists(code) {
        INVITE_BAD_CODE
    } else {
        players.with(id, |p| p.social.invited = code);
        players.update(code, |o| {
            if !o.social.invitees.contains(&id) {
                o.social.invitees.push(id);
                o.social.invitees_month += 1;
            }
        });
        0
    };
    println!("social/invite: {id} entered {:?} -> {res_code}", req.code);
    let info = players.with(id, |p| invitation_info(p));
    Ok(ok(&invitation::InviteUserResponse { res_code, invitee: info.invitee, info: Some(info) }))
}

/// `GET gs/social/invite/prize/{row}` (row id 1 to 4) -> `GetInvitationPrizeResponse`: pays every
/// time the row was earned and not yet claimed; `times` is the new claimed count.
pub async fn invite_prize(
    State(acc): State<Accounts>,
    State(players): State<Players>,
    headers: HeaderMap,
    UrlPath(row): UrlPath<u32>,
) -> Reply {
    let id = player_id(&acc, &headers)?;
    let res = players.with(id, |p| claim_invite(p, row));
    Ok(ok(&res))
}

fn claim_invite(p: &mut Player, row: u32) -> invitation::GetInvitationPrizeResponse {
    let i = row.saturating_sub(1) as usize;
    let (Some(r), true) = (invite_rows().get(i), i < 4) else {
        return Default::default();
    };
    let due = earned(p)[i].saturating_sub(p.social.claimed[i]);
    let mut prize = Vec::new();
    if due > 0 {
        let pr = crate::shop::prize(&r.reward, due);
        p.give(&pr);
        prize.push(pr);
        p.social.claimed[i] += due;
    }
    invitation::GetInvitationPrizeResponse { prize, times: p.social.claimed[i] }
}

/// `PUT gs/social/invite/reset` -> `ResetInvitationResponse`: the code stays the player id
/// offline, so this only reports when the month ends.
pub async fn invite_reset(State(acc): State<Accounts>, headers: HeaderMap) -> Reply {
    player_id(&acc, &headers)?;
    Ok(ok(&invitation::ResetInvitationResponse { reset_end_unix: crate::player::next_monthly(now()) }))
}

/// `POST gs/moneyflow/pushpaybag/new`, `NewPushPayBagRequest{point}`: the popup pack offers the
/// game asks for at a new day. None are offered.
pub async fn push_packs(State(acc): State<Accounts>, headers: HeaderMap) -> Reply {
    player_id(&acc, &headers)?;
    Ok(ok(&crate::pb::moneyflow::NewPushPayBagResponse::default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn friend_points_once_a_day() {
        let mut p = Player::default();
        p.social.friends.insert(7, 0);
        p.social.friends.insert(8, 0);
        let r = collect_points(&mut p, &[7, 8, 9]);
        assert_eq!((r.pt, r.today_get_pt, p.friend_pt), (2, 2, 20));
        let r = collect_points(&mut p, &[7, 8]);
        assert_eq!((r.pt, r.today_get_pt, p.friend_pt), (0, 2, 20));
        new_day(&mut p);
        assert_eq!(collect_points(&mut p, &[7]).pt, 1);
    }

    #[test]
    fn invite_rows_pay_once() {
        let _ = INVITE.set(vec![
            InviteRow { count: 1, reward: Reward { kind: 4, rarity: 0, pra1: 20002, pra2: 1 } },
            InviteRow { count: 1, reward: Reward { kind: 4, rarity: 0, pra1: 20002, pra2: 1 } },
            InviteRow { count: 5, reward: Reward { kind: 2, rarity: 0, pra1: 1, pra2: 150 } },
            InviteRow { count: 1, reward: Reward { kind: 2, rarity: 0, pra1: 2, pra2: 5 } },
        ]);
        let mut p = Player::default();
        assert!(claim_invite(&mut p, 1).prize.is_empty());
        p.social.invited = 5;
        p.social.invitees_month = 7;
        let r = claim_invite(&mut p, 1);
        assert_eq!((r.prize.len(), r.times), (1, 1));
        assert!(claim_invite(&mut p, 1).prize.is_empty());
        let r = claim_invite(&mut p, 3);
        assert_eq!((r.prize[0].pra2, r.times), (750, 5));
        assert!(claim_invite(&mut p, 2).prize.is_empty());
    }
}
