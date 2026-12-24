//! Stages and character ascension (specs/new_player_flow.md sections 4 and 5).

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};

use crate::accounts::Accounts;
use crate::api::{self, decode, fail, ok};
use crate::pb::{character, mission, model, stage};
use crate::player::{Char, DATA, Players, Reply, player_id};
use crate::tables;

/// `n` random characters from `set`.
fn random_chars(n: usize, set: &[u8]) -> String {
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).expect("random");
    b.iter().map(|x| set[*x as usize % set.len()] as char).collect()
}

const LETTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const ALNUM: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

/// What `stage/over` needs to check the attempt's `h`: the start request's `ts` and `r`, and the
/// `k` sent back. Kept in memory only; a server restart in the middle of a battle skips the check.
struct Attempt {
    ts: i64,
    r: String,
    k: String,
    /// the 39 letters `x` and `z` decode to, the alphabet of `battle_res.m`
    alphabet: String,
    /// the client's attack value for this `x` (`attack_value`)
    attack: u64,
}

static ATTEMPTS: std::sync::Mutex<std::collections::BTreeMap<u64, Attempt>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// The client's `BattleSys::GetAttackValue`: `x` parsed as a u64 (0 if it does not parse), then
/// `(player id ^ x) - lastLoginTime`, wrapping.
fn attack_value(player: u64, last_login: i64, x: &str) -> u64 {
    (player ^ x.parse::<u64>().unwrap_or(0)).wrapping_sub(last_login as u64)
}

/// `x` and `z` for an alphabet: `x` is 13 random digits, and `z[i]` is the alphabet letter minus
/// digit `i % len` of the attack value, so the client's `BattleSys::GetSkillValue` gives the
/// alphabet back.
fn encode_alphabet(player: u64, last_login: i64, alphabet: &[u8]) -> (String, String) {
    let x = format!("{}{}", random_chars(1, b"123456789"), random_chars(12, b"0123456789"));
    let digits: Vec<u8> = attack_value(player, last_login, &x).to_string().bytes().map(|d| d - b'0').collect();
    let z = alphabet.iter().enumerate().map(|(i, c)| (c - digits[i % digits.len()]) as char).collect();
    (x, z)
}

#[cfg(test)]
/// The client's `BattleSys::GetSkillValue`: `z[i]` plus digit `i % len` of the attack value.
fn decode_alphabet(player: u64, last_login: i64, x: &str, z: &str) -> String {
    let digits: Vec<u32> = attack_value(player, last_login, x).to_string().bytes().map(|d| u32::from(d - b'0')).collect();
    z.chars().enumerate().filter_map(|(i, c)| char::from_u32(c as u32 + digits[i % digits.len()])).collect()
}

/// 39 different letters in random order.
fn random_alphabet() -> Vec<u8> {
    let mut set = LETTERS.to_vec();
    let mut r = vec![0u8; set.len()];
    getrandom::fill(&mut r).expect("random");
    for i in (1..set.len()).rev() {
        set.swap(i, r[i] as usize % (i + 1));
    }
    set.truncate(39);
    set
}

/// `POST gs/stage/`, `DoStageRequest{id, team_idx, ts, r}` -> `DoStageResponse{stage_sn, k, x, z}`.
/// Nothing is taken here; energy goes at `stage/over`.
///
/// The client checks none of `k`, `x`, `z`: it keeps them and uses them only to build `h` and
/// `battle_res.m` of the `stage/over` request (spec, section 5). `k` is 30 random letters and
/// digits (ASCII, so the client's XOR keeps it one byte per character); `x` and `z` carry a random
/// alphabet of 39 letters, so `m` comes out as letters, as seen from the official server.
pub async fn start(
    State(acc): State<Accounts>,
    State(players): State<Players>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: stage::DoStageRequest = decode(&headers, &body)?;
    let cost = DATA.stages.get(&req.id).map_or(0, |s| s.energy);
    let stage_sn = random_chars(5, LETTERS);
    let last_login = players.with(id, |p| {
        // a Lost Relics battle is fought by the team saved for it (`game/multi_team_info`)
        if !p.teams.contains_key(&req.team_idx) && !crate::relics::is_battle(req.id) {
            return Err(fail(StatusCode::BAD_REQUEST, "no such team"));
        }
        // an Assault runs the stage once per Express pass, and stage over pays out per run
        if p.now_energy < cost.saturating_mul(req.pass_ticket_num.max(1)) {
            return Err(fail(StatusCode::BAD_REQUEST, "not enough energy"));
        }
        if p.items.get(&PASS_ITEM).copied().unwrap_or(0) < req.pass_ticket_num {
            return Err(fail(StatusCode::BAD_REQUEST, "not enough passes"));
        }
        p.stage_sn = stage_sn.clone();
        p.stage_id = req.id;
        p.stage_team = req.team_idx;
        Ok(p.last_login)
    })?;
    println!("stage: player {id} starts stage {} with team {} as {stage_sn}", req.id, req.team_idx);
    Ok(ok(&new_attempt(id, last_login, &req, stage_sn)))
}

/// `k`, `x`, `z` for a new attempt, kept for the check at the end.
fn new_attempt(id: u64, last_login: i64, req: &stage::DoStageRequest, stage_sn: String) -> stage::DoStageResponse {
    let alphabet = random_alphabet();
    let (x, z) = encode_alphabet(id, last_login, &alphabet);
    let k = random_chars(30, ALNUM);
    let attack = attack_value(id, last_login, &x);
    let attempt = Attempt { ts: req.ts, r: req.r.clone(), k: k.clone(), alphabet: String::from_utf8(alphabet).unwrap(), attack };
    ATTEMPTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(id, attempt);
    PASSES.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(id, req.pass_ticket_num);
    stage::DoStageResponse { stage_sn, k, x, z }
}

/// Express passes (item 28001) used by each player's attempt in progress (`pass_ticket_num`). More
/// than 0 is an Assault: the client fights no battle and sends an empty `battle_res` (no team, no
/// `m`), once for all the passes, and takes the passes, energy and tickets itself on a win. It
/// offers Assault only on a stage already cleared with three stars.
static PASSES: std::sync::Mutex<std::collections::BTreeMap<u64, u32>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Each byte of `s` XOR `n % 100`, as one character (the client's `GFunction::GetCharFragmentPrice`
/// with `n` = `ts`, and `GFunction::GetSkillEffectId` with `n` = the battle id).
fn xor_mod100(s: &str, n: i64) -> String {
    let m = (n % 100) as u8;
    s.bytes().map(|b| char::from(b ^ m)).collect()
}

/// The client's `GFunction::GetStageHash(body, battle)`, the `h` of `StageOverRequest`. `body` is
/// the serialized `battle_res`; `ts`, `r` are from the start request, `stage_sn`, `k` from its
/// reply. `CSK` is the client's `GConst.STAGE_CSK`, a string literal set in `Main.Start`.
fn stage_hash(body: &[u8], battle: u32, player: u64, stage_sn: &str, a: &Attempt) -> String {
    const CSK: &str = "ryfAy45uIDKrRytxWIcOO9Yp6SXBGWjUWsNBt6SDuCprCn9AwAco1UzLxSIK1YcL";
    let kk = xor_mod100(&a.k, a.ts);
    let rr = xor_mod100(&a.r, i64::from(battle));
    let mut inner = Vec::new();
    inner.extend_from_slice(stage_sn.as_bytes());
    inner.extend_from_slice(kk.as_bytes());
    inner.extend_from_slice(player.to_string().as_bytes());
    inner.extend_from_slice(&hmac::<20>(sha1, CSK.as_bytes(), a.ts.to_string().as_bytes()));
    let key = base64(&hmac::<32>(sha256, kk.as_bytes(), &inner));
    let mut outer = body.to_vec();
    outer.extend_from_slice(rr.as_bytes());
    outer.extend_from_slice(CSK.as_bytes());
    base64(&hmac::<32>(sha256, key.as_bytes(), &outer))
}

/// HMAC over a hash with 64-byte blocks (SHA-1, SHA-256).
fn hmac<const N: usize>(hash: fn(&[u8]) -> [u8; N], key: &[u8], data: &[u8]) -> [u8; N] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..N].copy_from_slice(&hash(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner: Vec<u8> = k.iter().map(|b| b ^ 0x36).collect();
    inner.extend_from_slice(data);
    let mut outer: Vec<u8> = k.iter().map(|b| b ^ 0x5c).collect();
    outer.extend_from_slice(&hash(&inner));
    hash(&outer)
}

/// Message padding shared by SHA-1 and SHA-256: 64-byte blocks, big-endian bit length.
fn md_blocks(data: &[u8]) -> Vec<u8> {
    let mut m = data.to_vec();
    m.push(0x80);
    while m.len() % 64 != 56 {
        m.push(0);
    }
    m.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
    m
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    for block in md_blocks(data).chunks(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(block[i * 4..i * 4 + 4].try_into().unwrap());
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..20 => ((b & c) | (!b & d), 0x5A827999),
                20..40 => (b ^ c ^ d, 0x6ED9EBA1),
                40..60 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*wi);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, t);
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 20];
    for (i, x) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&x.to_be_bytes());
    }
    out
}

fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] =
        [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
    for block in md_blocks(data).chunks(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(block[i * 4..i * 4 + 4].try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            (hh, g, f, e, d, c, b, a) = (g, f, e, d.wrapping_add(t1), c, b, a, t1.wrapping_add(t2));
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 32];
    for (i, x) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&x.to_be_bytes());
    }
    out
}

/// Standard base64 with padding.
fn base64(data: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            s.push(if i <= c.len() { T[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    s
}

/// One EventStage_C row (`GData.LoadEventStageData`): the daily and Collection Pass stages played
/// with `stage/daily`.
struct EventStage {
    event: u32,
    energy: u32,
    /// tickets taken per play, of `ticket_item`
    ticket: u32,
    /// the item named by the group's header row (the row with the stage id rounded down to 10)
    ticket_item: u32,
    battle: u32,
    drop: u32,
    star_group: u32,
    /// paid on the first clear (`starReward`)
    first: Vec<model::Prize>,
    /// open from `start` until `end` (unix seconds; 0 = no limit), on the weekdays of `week`
    start: i64,
    end: i64,
    /// bit 0 Monday ... bit 6 Sunday (game days); 85 and 106 split the week, both open Sunday
    week: u8,
}

/// The EventStage_C stages open now: their event is running, today (the game day, from 05:00
/// UTC+8) is one of their weekdays and the time is inside their dates. Group header rows (ids ending in 0) are left out; the client
/// adds each stage's header itself.
pub fn open_event_stages(now: i64, running: &[u32]) -> Vec<u32> {
    open_in(event_stages(), now, running)
}

fn open_in(table: &std::collections::BTreeMap<u32, EventStage>, now: i64, running: &[u32]) -> Vec<u32> {
    let weekday = crate::player::weekday(now);
    table
        .iter()
        .filter(|(id, r)| {
            *id % 10 != 0
                && running.contains(&r.event)
                && r.week >> weekday & 1 == 1
                && (r.start == 0 || r.start <= now)
                && (r.end == 0 || now < r.end)
        })
        .map(|(&id, _)| id)
        .collect()
}

/// The EventStage_C stages of `event` (cleared by a rerun, `event::reset_reruns`).
pub fn event_stage_ids(event: u32) -> Vec<u32> {
    // EVENT_STAGES.get(), not event_stages(): a test must not fix an empty table in place
    EVENT_STAGES.get().into_iter().flatten().filter(|(_, r)| r.event == event).map(|(&id, _)| id).collect()
}

/// EventStage_C: i32 count, then 76-byte rows: u16 event, u16 stage, u16 icon, u16 background,
/// u16 preStage (in a header row: the group's ticket item), u8 lv, i32 power, u8 energy, u8 ticket,
/// u16 battle, u8 battle lv, u8 battle rare, u16 drop group, u16 star group, two 10-byte dates
/// (u16 year, u16 month, u16 day, u16 hour, u16 minute), u8 weekday mask, three rewards (u8 kind,
/// u8 rarity, i32 pra1, i32 pra2).
static EVENT_STAGES: std::sync::OnceLock<std::collections::BTreeMap<u32, EventStage>> = std::sync::OnceLock::new();

fn event_stages() -> &'static std::collections::BTreeMap<u32, EventStage> {
    EVENT_STAGES.get_or_init(Default::default)
}

pub fn load(dir: &std::path::Path) {
    let _ = EVENT_STAGES.set(read_event_stages(dir));
    let bonuses = read_stage_bonuses(dir);
    crate::detail!("stage: {} StageBonus rows", bonuses.len());
    let _ = BONUSES.set(bonuses);
}

/// One StageBonus row (`TStageBonusData`). The client labels a stage card with common string
/// 3000 + kind formatted with `param` (`UI_StageNormal.TEventObj.SetData`): 1 "Energy consumption
/// halved.", 2 "Drop Rate x{param}", 3 "EXP doubled", 4 "Double Coins".
#[derive(Clone, Copy)]
struct StageBonus {
    kind: u8,
    param: u8,
    /// main stages: the stage id rounded down to a hundred; event stages: rounded down to ten
    /// (`GData.GetBonusIdx` as called at `stage/daily`)
    chapter: u32,
    start: i64,
    end: i64,
    /// bit 0 Monday ... bit 6 Sunday, of the game day (from 05:00 UTC+8)
    week: u8,
}

static BONUSES: std::sync::OnceLock<Vec<StageBonus>> = std::sync::OnceLock::new();

/// StageBonus (`GData.LoadStageBonusData`): i32 count, then 25-byte rows of u8 kind, u8 parameter,
/// u16 chapter, start and end dates, u8 weekday mask. In 5.6.0: kind 1 on main chapters 100 to 2000
/// (2026-10-29 15:00 to 2026-12-17 12:00, every day) and kind 2 x2 on the Collection Pass groups
/// 14050 to 14090 (no dates; two weekdays each).
fn read_stage_bonuses(dir: &std::path::Path) -> Vec<StageBonus> {
    let Ok(b) = std::fs::read(dir.join("StageBonus.bytes")) else { return vec![] };
    let mut r = crate::tables::Rd { b: &b, p: 0 };
    let mut out = vec![];
    let mut read = || -> Result<(), String> {
        for _ in 0..r.i32()? {
            let (kind, param) = (r.u8()? as u8, r.u8()? as u8);
            let chapter = u32::from(r.u16()?);
            let (start, end) = (r.date()?, r.date()?);
            let week = r.u8()? as u8;
            out.push(StageBonus { kind, param, chapter, start, end, week });
        }
        Ok(())
    };
    if let Err(e) = read() {
        println!("stage: StageBonus not read ({e})");
    }
    out
}

/// The parameter of a StageBonus row of `kind` on `chapter` in effect at `now`, as
/// `TStageBonusData.InTime` decides: inside the dates (0 = no limit) and today's bit set in the
/// weekday mask, where the day turns at 21:00 UTC (05:00 UTC+8) and bit 0 is Monday.
fn bonus_in(rows: &[StageBonus], kind: u8, chapter: u32, now: i64) -> Option<u8> {
    let weekday = crate::player::weekday(now); // bit 0 Monday, on the game day (TStageBonusData.InTime)
    rows.iter()
        .find(|b| {
            b.kind == kind
                && b.chapter == chapter
                && (b.start == 0 || b.start <= now)
                && (b.end == 0 || now < b.end)
                && (b.week == 0 || b.week >> weekday & 1 == 1)
        })
        .map(|b| b.param)
}

fn bonus(kind: u8, chapter: u32, now: i64) -> Option<u8> {
    bonus_in(BONUSES.get().map_or(&[], Vec::as_slice), kind, chapter, now)
}

/// What the StageBonus rows on `chapter` do to one clear at `now`: (drop rate multiplier, coin
/// multiplier, exp multiplier). Kinds 3 and 4 have no rows in 5.6.0.
fn reward_bonus(chapter: u32, now: i64) -> (u32, u32, u32) {
    (
        bonus(2, chapter, now).map_or(1, |x| u32::from(x).max(1)),
        if bonus(4, chapter, now).is_some() { 2 } else { 1 },
        if bonus(3, chapter, now).is_some() { 2 } else { 1 },
    )
}

/// Energy a play of `stage` costs at `now`: the Stage_C value, halved (rounded down) while an
/// energy campaign (StageBonus kind 1) covers the stage's chapter (stage id rounded down to a
/// hundred).
pub fn play_cost(stage: u32, energy: u32, now: i64) -> u32 {
    if bonus(1, stage / 100 * 100, now).is_some() { energy / 2 } else { energy }
}

/// Energy cost, money and exp of one won run. `hand` is the hand-written entry (energy, money,
/// exp) of stages 101 to 104, `table` the Stage_C energy value. The hand-written energy was
/// recorded during a half-energy campaign, so the table's value (through `play_cost`) is what
/// the client takes and wins whenever the table is loaded.
fn over_cost(stage: u32, hand: Option<(u32, u32, u32)>, table: Option<u32>, now: i64) -> (u32, u32, u32) {
    match (hand, table) {
        (Some((_, money, exp)), Some(e)) => (play_cost(stage, e, now), money, exp),
        (Some(h), None) => h,
        (None, Some(e)) => (play_cost(stage, e, now), e * 12, e * 12),
        (None, None) => (0, 0, 0),
    }
}

fn read_event_stages(dir: &std::path::Path) -> std::collections::BTreeMap<u32, EventStage> {
    {
        let mut out = std::collections::BTreeMap::new();
        let Ok(b) = std::fs::read(dir.join("EventStage_C.bytes")) else {
            println!("stage: EventStage_C not found; stage/daily refuses every stage");
            return out;
        };
        let u16_at = |r: &[u8], o: usize| u32::from(u16::from_le_bytes([r[o], r[o + 1]]));
        let i32_at = |r: &[u8], o: usize| i32::from_le_bytes([r[o], r[o + 1], r[o + 2], r[o + 3]]);
        let date_at = |r: &[u8], o: usize| {
            let f = |k: usize| i64::from(u16::from_le_bytes([r[o + 2 * k], r[o + 2 * k + 1]]));
            if f(0) == 0 { 0 } else { tables::local_to_unix(f(0), f(1), f(2), f(3), f(4)) }
        };
        let n = if b.len() >= 4 { i32_at(&b, 0).max(0) as usize } else { 0 };
        let rows: Vec<&[u8]> = b.get(4..4 + n * 76).map(|d| d.chunks(76).collect()).unwrap_or_default();
        let header_item: std::collections::BTreeMap<u32, u32> =
            rows.iter().map(|r| (u16_at(r, 2), u16_at(r, 8))).collect();
        for r in rows {
            let id = u16_at(r, 2);
            let first = (0..3)
                .map(|j| 46 + 10 * j)
                .filter(|&o| r[o] != 0)
                .map(|o| model::Prize {
                    kind: u32::from(r[o]),
                    rarity: u32::from(r[o + 1]),
                    pra1: i32_at(r, o + 2) as u32,
                    pra2: i32_at(r, o + 6) as u32,
                })
                .collect();
            out.insert(
                id,
                EventStage {
                    event: u16_at(r, 0),
                    energy: u32::from(r[15]),
                    ticket: u32::from(r[16]),
                    ticket_item: header_item.get(&(id - id % 10)).copied().unwrap_or(0),
                    battle: u16_at(r, 17),
                    drop: u16_at(r, 21),
                    star_group: u16_at(r, 23),
                    first,
                    start: date_at(r, 25),
                    end: date_at(r, 35),
                    week: r[45],
                },
            );
        }
        crate::detail!("stage: {} event stages from EventStage_C", out.len());
        out
    }
}

/// At the daily reset: each daily ticket item (the items EventStage_C groups take) comes back up
/// to its Item_C most (3 for 29001 and 29002), the "N/3" the client shows. Tickets over the most
/// are kept. The official refill was not seen; the client shows the count against Item_C's max
/// and has no refill of its own (no time type on these items).
pub fn new_day(p: &mut crate::player::Player) {
    let items: std::collections::BTreeSet<u32> =
        event_stages().values().filter(|r| r.ticket > 0 && r.ticket_item > 0).map(|r| r.ticket_item).collect();
    for item in items {
        let most = crate::mail::stack(item).min(u64::from(u32::MAX)) as u32;
        if most > 99 {
            continue; // no Item_C most: nothing to fill to
        }
        let held = p.items.entry(item).or_default();
        *held = (*held).max(most);
    }
}

/// Item the client takes, `usePass` of them, when a daily stage is played with passes.
const PASS_ITEM: u32 = 28001;

/// `POST gs/stage/daily`, `DoStageRequest{id, team_idx, pass_ticket_num, ts, r}` ->
/// `DoStageResponse`: start an EventStage_C stage. Same `k`, `x`, `z` and checks as `stage/`.
pub async fn daily_start(
    State(acc): State<Accounts>,
    State(players): State<Players>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: stage::DoStageRequest = decode(&headers, &body)?;
    let row = event_stages().get(&req.id).ok_or_else(|| fail(StatusCode::BAD_REQUEST, "no such event stage"))?;
    let now = api::now();
    if !open_event_stages(now, &crate::event::running(now)).contains(&req.id) {
        return Err(fail(StatusCode::BAD_REQUEST, "this stage is not open now"));
    }
    let plays = req.pass_ticket_num.max(1);
    let stage_sn = random_chars(5, LETTERS);
    let last_login = players.with(id, |p| {
        if !p.teams.contains_key(&req.team_idx) {
            return Err(fail(StatusCode::BAD_REQUEST, "no such team"));
        }
        if p.now_energy < row.energy.saturating_mul(plays) {
            return Err(fail(StatusCode::BAD_REQUEST, "not enough energy"));
        }
        if row.ticket > 0 && p.items.get(&row.ticket_item).copied().unwrap_or(0) < row.ticket.saturating_mul(plays) {
            return Err(fail(StatusCode::BAD_REQUEST, "not enough tickets"));
        }
        if p.items.get(&PASS_ITEM).copied().unwrap_or(0) < req.pass_ticket_num {
            return Err(fail(StatusCode::BAD_REQUEST, "not enough passes"));
        }
        p.stage_sn = stage_sn.clone();
        p.stage_id = req.id;
        Ok(p.last_login)
    })?;
    println!(
        "stage/daily: player {id} starts event stage {} (event {}) with team {}, passes {}, as {stage_sn}",
        req.id, row.event, req.team_idx, req.pass_ticket_num
    );
    Ok(ok(&new_attempt(id, last_login, &req, stage_sn)))
}


/// `POST gs/stage/daily/over`, `StageOverRequest` -> `StageOverResponse`. On a win, what the client
/// takes on its side too: the row's energy and tickets (times the passes, at least once) and the
/// passes (item 28001); then the drops (one roll per play), the first-clear rewards, and the clear
/// recorded in `Stage.event`. Money and exp follow the Stage_C rule (12 each per energy point of
/// the row, a guess: the client shows only the reply's amounts). A StageBonus "Drop Rate x2" day
/// doubles the drop chances (specs/stages.md section 4). The hashes are checked as in `stage/over`.
pub async fn daily_over(
    State(acc): State<Accounts>,
    State(players): State<Players>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: stage::StageOverRequest = decode(&headers, &body)?;
    let res = req.battle_res.clone().unwrap_or_default();
    let passes = PASSES.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&id).unwrap_or(0);
    let dcode = acc.dcode(id);
    let raw = battle_res_bytes(&headers, &body);
    let out = players.with(id, |p| {
        if p.stage_sn.is_empty() || p.stage_sn != req.stage_sn {
            return Err(fail(StatusCode::BAD_REQUEST, "no such stage attempt"));
        }
        let stage_id = p.stage_id;
        let row = event_stages().get(&stage_id);
        check_hashes(id, row.map(|r| r.battle), dcode, passes > 0, &req, &raw);
        let story = row.is_some_and(|r| r.battle == 0);
        let assault = passes > 0 && p.event_stages.contains_key(&stage_id);
        let is_win = assault || (!res.retreat && story) || team_standing(&res);
        p.stage_sn.clear();
        for m in &req.missionrecs {
            p.missions.insert(m.id, m.val);
        }
        let missionrecs: Vec<mission::MissionRec> =
            req.missionrecs.iter().map(|m| mission::MissionRec { id: m.id, val: m.val }).collect();
        let house_missions = crate::house::stage_played(p, stage_id);
        crate::board::stage_ended(p, stage_id, is_win);
        let Some(row) = row.filter(|_| is_win) else {
            return Ok((stage_id, stage::StageOverResponse { missionrecs, house_missions, ..Default::default() }));
        };
        let plays = passes.max(1);
        p.spend_energy(row.energy.saturating_mul(plays), api::now());
        if row.ticket > 0 {
            let held = p.items.entry(row.ticket_item).or_default();
            *held = held.saturating_sub(row.ticket.saturating_mul(plays));
            println!("stage/daily/over: {} ticket(s) of item {} taken, {} left", row.ticket.saturating_mul(plays), row.ticket_item, *held);
        }
        if passes > 0 {
            let held = p.items.entry(PASS_ITEM).or_default();
            *held = held.saturating_sub(passes);
        }
        // the reply carries one run's money and exp; the client multiplies them by the runs.
        // StageBonus rows are looked up by the stage's group (id rounded down to ten), as the
        // client does at `stage/daily`.
        let (drop_x, money_x, exp_x) = reward_bonus(stage_id / 10 * 10, api::now());
        let (money, exp) = (row.energy * 12 * money_x, row.energy * 12 * exp_x);
        p.money += i64::from(money).saturating_mul(i64::from(plays));
        p.add_exp(exp.saturating_mul(plays));
        let prizes = play_drops(p, row.drop, plays, drop_x);
        let first_clear = !p.event_stages.contains_key(&stage_id);
        if first_clear {
            for prize in &row.first {
                p.give(prize);
            }
        }
        let flag = if assault { p.event_stages[&stage_id] } else { stars(row.star_group, &res) };
        *p.event_stages.entry(stage_id).or_default() |= flag;
        Ok((
            stage_id,
            stage::StageOverResponse {
                first_clear,
                money,
                exp,
                prizes,
                is_win: true,
                flag,
                missionrecs,
                house_missions,
                scenario_missions: crate::scenario_deed::recs(p),
                ..Default::default()
            },
        ))
    })?;
    println!("stage/daily/over: player {id} event stage {} win {}", out.0, out.1.is_win);
    Ok(ok(&out.1))
}

/// Cleared event stages as `Stage.event` chapter records, one per event id (the client passes each
/// stage record to `GStageMgr.PassStage`, as for main chapters).
pub fn event_recs(p: &crate::player::Player) -> Vec<crate::pb::save::stage::ChapterRec> {
    let mut by_event: std::collections::BTreeMap<u32, Vec<crate::pb::save::stage::Rec>> = Default::default();
    for (id, flag) in &p.event_stages {
        let event = event_stages().get(id).map_or(0, |r| r.event);
        by_event.entry(event).or_default().push(crate::pb::save::stage::Rec { id: *id, flag: *flag, ..Default::default() });
    }
    by_event
        .into_iter()
        .map(|(id, stage_recs)| crate::pb::save::stage::ChapterRec { id, flag: 0, stage_recs })
        .collect()
}

/// Drops from a DropGroup_C group for each of `plays` clears, given to the player; one entry per
/// play, `idx` counted from 1 (the Assault results show entry N on row "N time"; the clear screen
/// shows every entry).
fn play_drops(p: &mut crate::player::Player, group: u32, plays: u32, rate_x: u32) -> Vec<stage::stage_over_response::Prizes> {
    (1..=plays)
        .map(|idx| {
            let prizes = table_drops(group, rate_x);
            for prize in &prizes {
                p.give(prize);
            }
            stage::stage_over_response::Prizes { idx, prizes }
        })
        .collect()
}

/// Drops for one clear from a DropGroup_C group, with the chances times `rate_x` (a StageBonus
/// "Drop Rate x" day). The amounts are the table's, as the stage screen shows them.
fn table_drops(group: u32, rate_x: u32) -> Vec<model::Prize> {
    crate::tables::get().and_then(|t| t.drops.get(&group)).map_or_else(Vec::new, |list| roll_drops(list, rate_x))
}

fn roll_drops(list: &[tables::Drop], rate_x: u32) -> Vec<model::Prize> {
    list.iter()
        .filter(|d| drop_chance(d.rate).is_none_or(|n| crate::gacha::roll(n) < rate_x))
        .map(|d| model::Prize { kind: d.reward.kind, rarity: d.reward.rarity, pra1: d.reward.pra1, pra2: d.reward.pra2 })
        .collect()
}

/// The chance of a DropGroup_C tier as "one time in n" (None: always). The client shows only a
/// label per tier (common string 40850 + rate: 1 "Guar", 2 "Com", 3 "Rare", 4 "Epic"; in Japanese
/// guaranteed, medium, low and very low chance), no numbers, so 2, 4 and 10 are a guess.
fn drop_chance(rate: u32) -> Option<u32> {
    match rate {
        0 | 1 => None,
        2 => Some(2),
        3 => Some(4),
        _ => Some(10),
    }
}

/// `POST gs/stage/ch_prize`, `ChapterPrizeRequest{chapter_id, level}` -> `ChapterPrizeResponse`: a
/// chapter's star milestone reward `level` (1 to 3), the chapter row's reward slots in Stage_C.
/// Each is given once; the client checks the stars. Claims go out in `ChapterRec.flag`.
pub async fn ch_prize(
    State(acc): State<Accounts>,
    State(players): State<Players>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: stage::ChapterPrizeRequest = decode(&headers, &body)?;
    let reward = crate::tables::get()
        .and_then(|t| t.stages.get(&req.chapter_id))
        .and_then(|r| r.first_pass.get((req.level as usize).wrapping_sub(1)))
        .ok_or_else(|| fail(StatusCode::BAD_REQUEST, "no such chapter reward"))?;
    let prize = model::Prize { kind: reward.kind, rarity: reward.rarity, pra1: reward.pra1, pra2: reward.pra2 };
    players.with(id, |p| {
        let flag = p.chapter_flags.entry(req.chapter_id).or_default();
        let bit = 1 << (req.level - 1);
        if *flag & bit != 0 {
            return Err(fail(StatusCode::BAD_REQUEST, "already claimed"));
        }
        *flag |= bit;
        p.give(&prize);
        Ok(())
    })?;
    println!("stage/ch_prize: chapter {} level {}", req.chapter_id, req.level);
    Ok(ok(&stage::ChapterPrizeResponse { prize: Some(prize) }))
}

/// `POST gs/stage/over`, `StageOverRequest{stage_sn, h, battle_res, missionrecs}` ->
/// `StageOverResponse`. `h`, `battle_res.h` and the letters of `battle_res.m` are checked
/// (`check_hashes`); a mismatch is logged and the result is accepted either way (the official
/// server's answer to a bad hash was not seen, and this is a one-player local server).
pub async fn over(
    State(acc): State<Accounts>,
    State(players): State<Players>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: stage::StageOverRequest = decode(&headers, &body)?;
    let res = req.battle_res.clone().unwrap_or_default();
    let passes = PASSES.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&id).unwrap_or(0);
    println!(
        "stage/over: retreat {} wave {} dead {} team hp {:?} enemy hp {:?}",
        res.retreat,
        res.wave,
        res.dead,
        res.char_infos.iter().map(|c| c.last_hp).collect::<Vec<_>>(),
        res.enemy_infos.iter().map(|c| c.last_hp).collect::<Vec<_>>()
    );
    let out = players.with(id, |p| {
        if p.stage_sn.is_empty() || p.stage_sn != req.stage_sn {
            return Err(fail(StatusCode::BAD_REQUEST, "no such stage attempt"));
        }
        let stage_id = p.stage_id;
        let battle = tables::get().and_then(|t| t.stages.get(&stage_id)).map(|r| r.battle);
        check_hashes(id, battle, acc.dcode(id), passes > 0, &req, &battle_res_bytes(&headers, &body));
        // A win: not a retreat, and someone on the team is still standing. A story-only stage
        // (no battle in Stage_C) sends no team, so finishing it is a win. What a lost battle sends
        // has not been seen yet.
        let story = crate::tables::get().and_then(|t| t.stages.get(&stage_id)).is_some_and(|r| r.battle == 0);
        let assault = passes > 0 && p.stages.contains_key(&stage_id);
        let is_win = assault || (!res.retreat && story) || team_standing(&res);
        let plays = passes.max(1);
        p.stage_sn.clear();
        for m in &req.missionrecs {
            p.missions.insert(m.id, m.val);
        }
        let missionrecs: Vec<mission::MissionRec> =
            req.missionrecs.iter().map(|m| mission::MissionRec { id: m.id, val: m.val }).collect();
        // a Collection Pass stage counts toward the Cabin deeds whether won or not
        let house_missions = crate::house::stage_played(p, stage_id);
        crate::board::stage_ended(p, stage_id, is_win);
        if !is_win {
            return Ok((stage_id, stage::StageOverResponse { missionrecs, house_missions, ..Default::default() }));
        }
        let data = DATA.stages.get(&stage_id);
        // Stages without hand-written data use Stage_C: a play costs the table's energy (halved
        // during an energy campaign, `play_cost`) and gives 12 money and exp per table energy
        // point (matching stages 101 to 104, played during the campaign).
        let row = crate::tables::get().and_then(|t| t.stages.get(&stage_id));
        if data.is_none() && row.is_none() {
            println!("stage/over: no reward data for stage {stage_id}; nothing given");
        }
        let (cost, money, exp) = over_cost(stage_id, data.map(|s| (s.energy, s.money, s.exp)), row.map(|r| r.energy), api::now());
        let (drop_x, money_x, exp_x) = reward_bonus(stage_id / 100 * 100, api::now());
        let (money, exp) = (money * money_x, exp * exp_x);
        let first_clear = !p.stages.contains_key(&stage_id);
        // the reply carries one run's money and exp; the client multiplies them by the runs
        // (`UI_StageInfo.GetStageEnd`)
        p.spend_energy(cost.saturating_mul(plays), api::now());
        p.money += i64::from(money).saturating_mul(i64::from(plays));
        p.add_exp(exp.saturating_mul(plays));
        let mut prizes = Vec::new();
        if assault {
            // the passes themselves; the client takes them on its side too
            let held = p.items.entry(PASS_ITEM).or_default();
            *held = held.saturating_sub(passes);
        }
        if let Some(s) = data {
            for idx in 1..=plays {
                let list: Vec<model::Prize> =
                    s.drops.iter().map(|(item, rarity, qty)| model::Prize { kind: 4, rarity: *rarity, pra1: *item, pra2: *qty }).collect();
                for prize in &list {
                    p.give(prize);
                }
                prizes.push(stage::stage_over_response::Prizes { idx, prizes: list });
            }
        } else {
            prizes = play_drops(p, row.map_or(0, |r| r.drop), plays, drop_x);
            // event points get the ally and star bonuses (specs/events.md section 13)
            let group = row.map_or(0, |r| r.star_group);
            let flag = if assault { p.stages.get(&stage_id).copied().unwrap_or(0) } else { stars(group, &res) };
            let team = p.teams.get(&p.stage_team).cloned().unwrap_or_default();
            for prize in prizes.iter_mut().flat_map(|x| x.prizes.iter_mut()).filter(|z| z.kind == 9) {
                let boost = crate::event::point_boost(prize.pra1, &team, flag, group);
                let extra = crate::event::boosted(prize.pra2, boost) - prize.pra2;
                if extra > 0 {
                    p.give(&model::Prize { pra2: extra, ..prize.clone() });
                    prize.pra2 += extra;
                }
            }
        }
        if first_clear {
            match (data, row) {
                (Some(s), _) => p.gamept_free += s.first_gems,
                (None, Some(r)) => {
                    for z in &r.first_pass {
                        p.give(&model::Prize { kind: z.kind, rarity: z.rarity, pra1: z.pra1, pra2: z.pra2 });
                    }
                }
                (None, None) => {}
            }
        }
        crate::relics::won(p, stage_id, res.wave);
        crate::comeback::stage_won(p, stage_id);
        let flag = if assault { p.stages[&stage_id] } else { stars(row.map_or(0, |r| r.star_group), &res) };
        *p.stages.entry(stage_id).or_default() |= flag;
        Ok((
            stage_id,
            stage::StageOverResponse {
                first_clear,
                money,
                exp,
                prizes,
                is_win,
                flag,
                missionrecs,
                house_missions,
                scenario_missions: crate::scenario_deed::recs(p),
                ..Default::default()
            },
        ))
    })?;
    println!("stage/over: player {id} stage {} win {}", out.0, out.1.is_win);
    Ok(ok(&out.1))
}

/// A fought battle is won when the player did not retreat and someone on the team still stands.
/// Shared with the quiz event's battle nodes (`quiz::end_node`).
pub(crate) fn team_standing(res: &stage::stage_over_request::BattleResult) -> bool {
    !res.retreat && res.char_infos.iter().any(|c| c.last_hp > 0)
}

/// The bytes of `battle_res` (field 3) as the client sent them, gzip undone.
fn battle_res_bytes(headers: &HeaderMap, body: &[u8]) -> Vec<u8> {
    use std::io::Read;
    let gz = headers.get(axum::http::header::CONTENT_ENCODING).is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"gzip"));
    let mut data = Vec::new();
    if gz {
        if flate2::read::GzDecoder::new(body).read_to_end(&mut data).is_err() {
            return vec![];
        }
    } else {
        data = body.to_vec();
    }
    let varint = |d: &[u8], i: &mut usize| -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = *d.get(*i)?;
            *i += 1;
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    };
    let mut i = 0;
    while i < data.len() {
        let Some(key) = varint(&data, &mut i) else { break };
        match key & 7 {
            0 => {
                if varint(&data, &mut i).is_none() {
                    break;
                }
            }
            1 => i += 8,
            5 => i += 4,
            2 => {
                let Some(len) = varint(&data, &mut i) else { break };
                let end = (i + len as usize).min(data.len());
                if key >> 3 == 3 {
                    return data[i..end].to_vec();
                }
                i = end;
            }
            _ => break,
        }
    }
    vec![]
}

/// The client's `GFunction::GetSkillIconId(m, battle)`, the `h` of `battle_res`: MD5 of
/// `m + dcode + stage_sn + XOR100(r, battle)` as uppercase hex.
fn battle_hash(m: &str, dcode: &str, stage_sn: &str, r: &str, battle: u32) -> String {
    let s = format!("{m}{dcode}{stage_sn}{}", xor_mod100(r, i64::from(battle)));
    md5(s.as_bytes()).iter().map(|b| format!("{b:02X}")).collect()
}

/// Log whether `h`, `battle_res.h` and `battle_res.m` are what the client should have made for this
/// attempt. `battle` is the stage's battle id (Stage_C or EventStage_C), `dcode` the device code
/// given at `gs/login`.
fn check_hashes(id: u64, battle: Option<u32>, dcode: Option<String>, assault: bool, req: &stage::StageOverRequest, raw: &[u8]) {
    let Some(a) = ATTEMPTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&id) else {
        println!("stage/over: hashes not checked (no start seen since the server started)");
        return;
    };
    let Some(battle) = battle else {
        println!("stage/over: hashes not checked (the stage is not in the tables)");
        return;
    };
    let res = req.battle_res.clone().unwrap_or_default();
    let h_ok = stage_hash(raw, battle, id, &req.stage_sn, &a) == req.h;
    let inner_ok = dcode.map(|d| battle_hash(&res.m, &d, &req.stage_sn, &a.r, battle) == res.h);
    let record = decode_m(&res.m, &a.alphabet, a.attack);
    // an Assault fights no battle and sends an empty `m`
    let m_ok = record.as_ref().is_some_and(|r| r.player == id) || (assault && res.m.is_empty());
    if h_ok && inner_ok != Some(false) && m_ok {
        let inner = if inner_ok.is_some() { "battle_res.h matches" } else { "battle_res.h not checked (no device code)" };
        let m = if res.m.is_empty() { "m empty (an Assault)" } else { "m reads back" };
        println!("stage/over: h matches, {inner}, {m}");
    } else {
        println!("stage/over: hash mismatch: h {h_ok}, battle_res.h {inner_ok:?}, m reads back {m_ok}");
    }
    if let Some(r) = record {
        // the battle was set up after the start request and before now (client clock, set to the
        // server's; a minute of slack either way)
        let now_ms = api::now() * 1000;
        let in_time = r.start_ms.saturating_add(60_000) >= (a.ts.max(0) as u64).saturating_mul(1000)
            && r.start_ms <= (now_ms as u64).saturating_add(60_000);
        let actions: usize = r.turns.iter().map(Vec::len).sum();
        println!(
            "stage/over: m: battle set up {} s before the end ({}), {} turns, {actions} actions, ms between actions {:?}, new-wave turns {:?}",
            (now_ms as u64).saturating_sub(r.start_ms) / 1000,
            if in_time { "inside the attempt" } else { "OUTSIDE the attempt" },
            r.turns.len(),
            r.turns,
            r.wave_turns
        );
    }
}

/// What `battle_res.m` holds (`BattleSys.GetSkillEffectValue`): the player's action timing.
#[derive(Debug, PartialEq)]
struct BattleRecord {
    /// `BattleSys.mGameMode`: unix milliseconds (server-adjusted client clock) when the battle was
    /// set up (`SetTeamCharData`)
    start_ms: u64,
    /// `BattleSys.mList_TotalHP`, one list per turn (`NextTurn`; the last at `EndBattle`): for each
    /// team action of the turn (`SelectCharToSkill`, `SelectCharToAttack`, `SelectCharToDefend`),
    /// the milliseconds since the previous action (`GetHPValue() - mAIMode`; the first counts from
    /// the battle set-up)
    turns: Vec<Vec<u64>>,
    /// turns (counted from 1) marked with `BattleSys.mList_Damage`, which holds `mRoundCount + 1`
    /// for each wave after the first (`NextWave`)
    wave_turns: Vec<usize>,
    player: u64,
}

/// Read `m` with the attempt's alphabet. The client writes numbers in decimal, one letter per
/// digit: alphabet[0..10] for the head and tail numbers, alphabet[10..20] for the turn numbers.
/// Separators are drawn at random from a range: 20..25 between numbers of one turn, 26..31 before
/// each turn after the first, 32..35 after the head and before the tail, 36..39 after a turn
/// separator when that turn is marked. The head is `mGameMode XOR A` (`A` = `attack_value`), the
/// tail the player id.
fn decode_m(m: &str, alphabet: &str, attack: u64) -> Option<BattleRecord> {
    let idx: Vec<usize> = m.chars().map(|c| alphabet.chars().position(|a| a == c)).collect::<Option<_>>()?;
    let mut parts = idx.split(|&i| (32..35).contains(&i));
    let head = parts.next()?;
    let body = parts.next()?;
    let tail = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let number = |digits: &[usize], base: usize| -> Option<u64> {
        digits.iter().try_fold(0u64, |n, &d| {
            (base..base + 10).contains(&d).then(|| n.wrapping_mul(10).wrapping_add((d - base) as u64))
        })
    };
    let start_ms = number(head, 0)? ^ attack;
    let player = number(tail, 0)?;
    let mut turns: Vec<Vec<u64>> = vec![];
    let mut wave_turns = vec![];
    let mut cur: Vec<usize> = vec![];
    let mut wave: Vec<u64> = vec![]; // the turn being read
    for &i in body {
        match i {
            10..20 => cur.push(i),
            20..=24 | 26..=30 | 36..=38 => {
                if !cur.is_empty() {
                    wave.push(number(&cur, 10)?);
                    cur.clear();
                }
                if (26..31).contains(&i) {
                    turns.push(std::mem::take(&mut wave));
                } else if (36..39).contains(&i) {
                    wave_turns.push(turns.len() + 1);
                }
            }
            _ => return None,
        }
    }
    if !cur.is_empty() {
        wave.push(number(&cur, 10)?);
    }
    if !wave.is_empty() || !turns.is_empty() {
        turns.push(wave);
    }
    Some(BattleRecord { start_ms, turns, wave_turns, player })
}

/// MD5 (RFC 1321).
fn md5(data: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14,
        20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6,
        10, 15, 21,
    ];
    let k: Vec<u32> = (0..64).map(|i| ((i as f64 + 1.0).sin().abs() * 4294967296.0) as u32).collect();
    let mut m = data.to_vec();
    m.push(0x80);
    while m.len() % 64 != 56 {
        m.push(0);
    }
    m.extend_from_slice(&((data.len() as u64) * 8).to_le_bytes());
    let mut h: [u32; 4] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476];
    for block in m.chunks(64) {
        let w: Vec<u32> = block.chunks(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
        let [mut a, mut b, mut c, mut d] = h;
        for i in 0..64 {
            let (f, g) = match i {
                0..16 => ((b & c) | (!b & d), i),
                16..32 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                32..48 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let t = a.wrapping_add(f).wrapping_add(k[i]).wrapping_add(w[g]);
            (a, d, c) = (d, c, b);
            b = b.wrapping_add(t.rotate_left(S[i]));
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 16];
    for (i, x) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&x.to_le_bytes());
    }
    out
}

/// `POST gs/char/rankup`, `RankUpRequest{id, rank}` -> `RankUpResponse{rank, last_crystal,
/// last_money, last_items}`: take the cost and raise the rank by one. Rank 0 -> 1 is Fusion: it
/// makes an ally the player does not own yet from held shards (specs/contracts.md).
///
/// Costs come from the game's RankUp table; without it only the hand-written rank 1 cost is known.
pub async fn rank_up(
    State(acc): State<Accounts>,
    State(players): State<Players>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: character::RankUpRequest = decode(&headers, &body)?;
    let bad = |s: &str| fail(StatusCode::BAD_REQUEST, s);
    players.with(id, |p| {
        let (rank, crystal) = match p.chars.get(&req.id) {
            Some(c) => (c.rank, c.crystal),
            None => (0, p.pieces.get(&req.id).copied().unwrap_or(0)),
        };
        if req.rank != rank + 1 {
            return Err(bad("wrong rank"));
        }
        let (money, fragments, items) = match tables::get().and_then(|t| t.rankup.get(&(req.id, rank))) {
            Some(c) => (c.money, c.fragments, c.items.clone()),
            None => match DATA.rankup.iter().find(|r| r.from == rank && rank > 0) {
                Some(c) => (c.money, c.crystal, vec![]),
                None => return Err(bad("the cost of this rank is not known")),
            },
        };
        if p.money < money || crystal < fragments {
            return Err(bad("not enough materials"));
        }
        if items.iter().any(|(item, n)| p.items.get(item).copied().unwrap_or(0) < *n) {
            return Err(bad("not enough materials"));
        }
        p.money -= money;
        let mut last_items = vec![];
        for (item, n) in &items {
            let left = p.items.entry(*item).or_default();
            *left -= n;
            last_items.push(model::Item { id: *item, qty: *left, ..Default::default() });
        }
        let left = crystal - fragments;
        if rank == 0 {
            p.pieces.remove(&req.id);
            p.chars.insert(req.id, Char { flag: 1, lv: 1, rank: 1, crystal: left, femdom_lv: 0, ..Default::default() });
        } else if let Some(c) = p.chars.get_mut(&req.id) {
            c.rank = req.rank;
            c.crystal = left;
        }
        Ok(ok(&character::RankUpResponse { rank: req.rank, last_crystal: left, last_money: p.money, last_items }))
    })
}

/// The stage flag for a win: bit 0 cleared, then one bit per star condition of the stage's star
/// group that the run met (15 = three stars). Deaths, turns (`wave`) and the team (`char_infos`
/// ids, Character_C) all come from the request: the client sends no stars of its own and shows
/// the flag it gets back (specs/stages.md, "Star conditions (phase 6)"). A stage with no star group
/// gets all three.
fn stars(group: u32, res: &stage::stage_over_request::BattleResult) -> u32 {
    let Some(t) = crate::tables::get() else { return 15 };
    let Some(conds) = t.star_groups.get(&group) else { return 15 };
    let team: Vec<Option<(u32, u32)>> =
        res.char_infos.iter().filter(|c| c.id != 0).map(|c| t.char_types.get(&c.id).copied()).collect();
    let flag = stars_for(conds, res.dead, res.wave, &team);
    let ids: Vec<u32> = res.char_infos.iter().map(|c| c.id).collect();
    println!("stage/over: star group {group}: dead {}, wave {}, team {ids:?} -> flag {flag:#06b}", res.dead, res.wave);
    flag
}

/// `team` holds each member's (element, class), `None` for an ally missing from Character_C.
/// Kinds 11 to 15 are elements 1 to 5 and kinds 16 to 19 classes 1 to 4: `parm` 0 means no team
/// member may have it, any other `parm` that at least one must. Without Character_C (or with an
/// unknown ally in the team) such a condition counts as met; so does an unknown kind.
fn stars_for(conds: &[crate::tables::StarCond; 3], dead: u32, turns: u32, team: &[Option<(u32, u32)>]) -> u32 {
    let known = !team.is_empty() && team.iter().all(Option::is_some);
    let has = |f: &dyn Fn((u32, u32)) -> bool| team.iter().flatten().any(|m| f(*m));
    let mut flag = 1;
    for (i, c) in conds.iter().enumerate() {
        let met = match c.kind {
            0 => i64::from(dead) <= i64::from(c.parm),
            1 => i64::from(turns) <= i64::from(c.parm),
            11..=19 if known => {
                let found = if c.kind <= 15 { has(&|m| m.0 == c.kind - 10) } else { has(&|m| m.1 == c.kind - 15) };
                found == (c.parm != 0)
            }
            _ => true,
        };
        if met {
            flag |= 2 << i;
        }
    }
    flag
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn energy_campaigns_halve_main_chapters_only() {
        let at = |y, mo, d, h| crate::tables::local_to_unix(y, mo, d, h, 0);
        let row = StageBonus { kind: 1, param: 0, chapter: 100, start: at(2026, 10, 29, 15), end: at(2026, 12, 17, 12), week: 127 };
        let _ = BONUSES.set(vec![row]);
        if BONUSES.get().map(Vec::len) != Some(1) {
            return; // loaded from the tables by another test
        }
        assert_eq!(play_cost(101, 20, at(2026, 12, 16, 20)), 10);
        assert_eq!(play_cost(101, 20, at(2026, 12, 17, 12)), 20, "campaign over");
        assert_eq!(play_cost(45951, 20, at(2026, 12, 16, 20)), 20, "event stage");
    }

    #[test]
    fn collection_pass_drop_rate_days() {
        let dir = std::path::Path::new("../local/tables");
        if !dir.join("StageBonus.bytes").exists() {
            return;
        }
        let rows = read_stage_bonuses(dir);
        let at = |d, h| crate::tables::local_to_unix(2026, 12, d, h, 0);
        // 14050 has mask 33: Monday and Saturday. 2026-12-14 is a Monday, 12-19 a Saturday.
        assert_eq!(bonus_in(&rows, 2, 14050, at(14, 12)), Some(2));
        assert_eq!(bonus_in(&rows, 2, 14050, at(19, 12)), Some(2));
        assert_eq!(bonus_in(&rows, 2, 14050, at(15, 12)), None, "Tuesday");
        // the day turns at 05:00 UTC+8: Monday 04:59 is still Sunday, Tuesday 04:59 still Monday
        assert_eq!(bonus_in(&rows, 2, 14050, at(14, 4)), None);
        assert_eq!(bonus_in(&rows, 2, 14050, at(15, 4)), Some(2));
        // 14080 (mask 72) is Thursday and Sunday; 14090 (mask 80) Friday and Sunday
        assert_eq!(bonus_in(&rows, 2, 14080, at(17, 12)), Some(2));
        assert_eq!(bonus_in(&rows, 2, 14090, at(18, 12)), Some(2));
        assert_eq!(bonus_in(&rows, 2, 14090, at(17, 12)), None);
        // no drop bonus on the other groups or on the daily quests
        assert_eq!(bonus_in(&rows, 2, 14010, at(14, 12)), None);
        assert_eq!(bonus_in(&rows, 2, 10020, at(14, 12)), None);
        // the energy campaign: every day until 2026-12-17 12:00 UTC+8
        assert_eq!(bonus_in(&rows, 1, 100, at(16, 4)), Some(0));
        assert_eq!(bonus_in(&rows, 1, 100, at(17, 13)), None);
    }

    #[test]
    fn drop_rate_bonus_doubles_chances() {
        let Ok(t) = crate::tables::read(std::path::Path::new("../local/tables")) else { return };
        let table_drops = |group: u32, x: u32| roll_drops(&t.drops[&group], x);
        // Collection Pass 14052: "Guar" 32101 x2 and "Com" 32106 x2. On a x2 day both always drop.
        assert_eq!(t.drops[&14052].iter().map(|d| d.rate).collect::<Vec<_>>(), vec![1, 2]);
        for _ in 0..50 {
            let got = table_drops(14052, 2);
            assert_eq!(got.iter().map(|z| (z.pra1, z.pra2)).collect::<Vec<_>>(), vec![(32101, 2), (32106, 2)]);
        }
        // without the bonus the "Com" drop is missed sometimes, and the guaranteed one never
        let runs: Vec<_> = (0..200).map(|_| table_drops(14052, 1)).collect();
        assert!(runs.iter().all(|r| r.first().map(|z| z.pra1) == Some(32101)));
        assert!(runs.iter().any(|r| r.len() == 1) && runs.iter().any(|r| r.len() == 2));
        // the coin quests pay their coins through the drop group: Trade Permit stage 10021, 5000
        assert_eq!(table_drops(10021, 1).iter().map(|z| (z.kind, z.pra2)).collect::<Vec<_>>(), vec![(1, 5000)]);
    }

    #[test]
    fn stars_count_deaths_and_turns() {
        use crate::tables::StarCond;
        let conds = [StarCond { kind: 1, parm: 17, bonus: 0 }, StarCond { kind: 1, parm: 13, bonus: 0 }, StarCond { kind: 0, parm: 0, bonus: 0 }];
        assert_eq!(stars_for(&conds, 0, 5, &[]), 15);
        assert_eq!(stars_for(&conds, 1, 15, &[]), 0b0011);
        assert_eq!(stars_for(&conds, 0, 20, &[]), 0b1001);
    }

    #[test]
    fn stars_check_element_and_class_against_the_team() {
        use crate::tables::StarCond;
        let c = |kind, parm| StarCond { kind, parm, bonus: 0 };
        // no Dark ally, at least one Guardian, within 20 turns (star group 124)
        let conds = [c(15, 0), c(17, 1), c(1, 20)];
        let (dark_striker, fire_guardian, wood_healer) = (Some((5, 1)), Some((1, 2)), Some((3, 3)));
        assert_eq!(stars_for(&conds, 0, 5, &[fire_guardian, wood_healer]), 15);
        assert_eq!(stars_for(&conds, 0, 5, &[fire_guardian, dark_striker]), 0b1101, "a Dark ally");
        assert_eq!(stars_for(&conds, 0, 5, &[wood_healer]), 0b1011, "no Guardian");
        assert_eq!(stars_for(&conds, 0, 25, &[dark_striker]), 0b0001);
        // an ally missing from Character_C, or no team at all: counted as met
        assert_eq!(stars_for(&conds, 0, 5, &[dark_striker, None]), 15);
        assert_eq!(stars_for(&conds, 0, 5, &[]), 15);
        // with a Healer (18 parm 1)
        assert_eq!(stars_for(&[c(18, 1), c(17, 1), c(1, 20)], 0, 5, &[fire_guardian]), 0b1101);
    }

    #[test]
    fn trial_stars_use_the_real_team_tables() {
        let Some(t) = crate::tables::get().or_else(|| {
            crate::tables::load(std::path::Path::new("../local/tables"));
            crate::tables::get()
        }) else {
            return;
        };
        if t.char_types.is_empty() {
            return;
        }
        // seen in the save: 12008 Dark Saboteur, 12003 Fire Guardian, 13003 Fire Striker
        assert_eq!(t.char_types.get(&12008), Some(&(5, 5)));
        assert_eq!(t.char_types.get(&12003), Some(&(1, 2)));
        assert_eq!(t.char_types.get(&13003), Some(&(1, 1)));
        let ci = |id| stage::stage_over_request::battle_result::CharInfo { id, last_hp: 1, ..Default::default() };
        let run = |ids: &[u32]| stage::stage_over_request::BattleResult { wave: 5, char_infos: ids.iter().map(|&i| ci(i)).collect(), ..Default::default() };
        let mut trials: Vec<(u32, u32)> =
            t.stages.iter().filter(|(_, r)| t.star_groups.get(&r.star_group).is_some_and(|g| g.iter().any(|c| c.kind >= 11))).map(|(id, r)| (*id, r.star_group)).collect();
        trials.sort_unstable();
        eprintln!("stages with element or class stars: {trials:?}");
        assert_eq!(stars(124, &run(&[12003, 13003])), 15);
        assert_eq!(stars(124, &run(&[12003, 12008])), 0b1101, "a Dark ally loses the first star");
        assert_eq!(stars(124, &run(&[13003])), 0b1011, "no Guardian loses the second");
    }

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    #[test]
    fn hashes_match_known_values() {
        assert_eq!(hex(&sha1(b"abc")), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(hex(&sha256(b"abc")), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(hex(&sha256(&[b'a'; 1000])), "41edece42d63e8d9bf515a9ba6932e1c20cbc9f5a5d134645adb5db1b9737ea3");
        // RFC 2202 and RFC 4231 test case 2
        assert_eq!(hex(&hmac::<20>(sha1, b"Jefe", b"what do ya want for nothing?")), "effcdf6ae5eb2fa2d27416d5f184df9c259a7c79");
        assert_eq!(
            hex(&hmac::<32>(sha256, b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        assert_eq!(hex(&hmac::<20>(sha1, b"", b"")), "fbdb1d1b18aa6c08324b7d64b71fb76370690e1d");
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn x_and_z_give_the_alphabet_back() {
        for (player, last_login) in [(1, 1_765_000_000), (123_456_789, 0), (7, i64::MAX)] {
            let alphabet = random_alphabet();
            let (x, z) = encode_alphabet(player, last_login, &alphabet);
            assert_eq!(x.len(), 13);
            assert_eq!(z.len(), 39);
            assert_eq!(decode_alphabet(player, last_login, &x, &z).as_bytes(), &alphabet[..]);
        }
    }

    #[test]
    fn stage_hash_matches_a_real_clear() {
        // a stage 2051 clear on the MuMu client, 2026-12-15
        let body: String = [
            "10ae830b1a1708e25d103c180520fa6228ba18380c403f48950550fa621a1b08e35d103c1805208bb20128f610300138",
            "0c403f48ca0250a5a8011a19088b6b103c180520ff7928f8253001380c403f48990650876c1a1708cb65103c180520ec",
            "6b289f25380c403f489505509d601a1708ff55103c1805208f3928c111380c403f48950550a523220e0886df03104118",
            "0320cf7828bc0e220e0891df031041180320da2b28c00a220e0887df031041180320dd7d28cf0d220e0892df03104118",
            "0320eb2c289b0a220f0895df031041180320aeb30128d309220e08fbde0310411803209f3028d309220e0880df031041",
            "180320c72c289b0a220e0899df031041180320bf7528e10e220e0896df031041180320ba7b28f40d2805300238b29903",
            "4a050101010101622039394535433145393942454435303631313138384442323443314131333944356a767545414545",
            "456445684277427744534c6f674c6a596f59545967676a577172574643715157556a6f57594e72725654577172566b7a",
            "516f4c51736f516f4e72555973555656666f516f6b726f6f676a57564c5154575956564e57717256666f5759796f5751",
            "514e576756564e72555976754545454578",
        ]
        .concat();
        let body: Vec<u8> = (0..body.len()).step_by(2).map(|i| u8::from_str_radix(&body[i..i + 2], 16).unwrap()).collect();
        let a = Attempt {
            ts: 1797318341,
            r: "00NgC2zA9B".into(),
            k: "KWxZiIasnhFinOszeYr1XCHWrWYu14".into(),
            alphabet: String::new(),
            attack: 0,
        };
        assert_eq!(stage_hash(&body, 2051, 100003, "jhnaO", &a), "j8zTbtiHNbCeC9OqLONGfzUxq8qk3qfSd4iz8DwcvTU=");
    }

    #[test]
    fn battle_hash_matches_a_real_clear() {
        assert_eq!(hex(&md5(b"")), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(hex(&md5(b"The quick brown fox jumps over the lazy dog")), "9e107d9d372bb6826bd81d3542a419d6");
        // the same stage 2051 clear: its battle_res.m and battle_res.h
        let m = "uEAEEEdEhBwBwDSLogLjYoYTYggjWqrWFCqQWUjoWYNrrVTWqrVkzQoLQsoQoNrUYsUVVfoQokroogjWVLQTWYVVNWqrVfoWYyoWQQNWgVVNrUYvuEEEEx";
        assert_eq!(battle_hash(m, "d073b10734da846a", "jhnaO", "00NgC2zA9B", 2051), "99E5C1E99BED50611188DB24C1A139D5");
    }

    #[test]
    fn event_stage_rows_read() {
        let dir = std::path::Path::new("../local/tables");
        if !dir.join("EventStage_C.bytes").exists() {
            return;
        }
        let t = read_event_stages(dir);
        let r = &t[&10016];
        assert_eq!((r.event, r.energy, r.ticket, r.ticket_item, r.battle, r.drop), (1, 20, 1, 29002, 20001, 10016));
        assert_eq!(r.first.len(), 1);
        assert_eq!((r.first[0].kind, r.first[0].pra2), (2, 100));
        assert_eq!(t[&10011].ticket, 0);
        // Monday 2026-12-14 at 04:59 UTC+8 is still the game day before 05:00: Sunday, all open
        let sunday = open_in(&t, tables::local_to_unix(2026, 12, 14, 4, 59), &[1]);
        assert!(sunday.contains(&10101) && sunday.contains(&10111));
        // Tuesday 2026-12-15 12:00 UTC+8: the week-127 and week-106 stages, not the week-85 ones
        let open = open_in(&t, tables::local_to_unix(2026, 12, 15, 12, 0), &[1]);
        assert!(open.contains(&10011) && open.contains(&10111) && !open.contains(&10101) && !open.contains(&10010));
        assert!(open_in(&t, tables::local_to_unix(2026, 12, 15, 12, 0), &[]).is_empty());
    }

    #[test]
    fn tutorial_stage_cost_follows_the_table() {
        // far in the future: no campaign row covers it
        let now = 4_000_000_000;
        assert_eq!(over_cost(101, Some((3, 72, 72)), Some(6), now), (6, 72, 72));
        assert_eq!(over_cost(101, Some((3, 72, 72)), None, now), (3, 72, 72));
        assert_eq!(over_cost(105, None, Some(7), now), (7, 84, 84));
        assert_eq!(over_cost(105, None, None, now), (0, 0, 0));
    }

    #[test]
    fn m_reads_back() {
        let alphabet: String = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLM".into();
        let a: Vec<char> = alphabet.chars().collect();
        let num = |n: u64, base: usize| n.to_string().bytes().map(|d| a[base + (d - b'0') as usize]).collect::<String>();
        // start 3, attack 1000: head 1003; turns [[500, 20], [7]] with turn 2 marked; player 100003
        let m = format!(
            "{}{}{}{}{}{}{}{}{}{}",
            num(1003, 0), a[33], num(500, 10), a[21], num(20, 10), a[27], a[37], num(7, 10), a[32], num(100003, 0)
        );
        let r = decode_m(&m, &alphabet, 1000).unwrap();
        assert_eq!(r, BattleRecord { start_ms: 3, turns: vec![vec![500, 20], vec![7]], wave_turns: vec![2], player: 100003 });
        assert!(decode_m("?", &alphabet, 0).is_none());
    }
}
