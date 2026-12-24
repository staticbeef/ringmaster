//! Game accounts and tokens: `acc/new`, `acc/auth`, `acc/binding` on the login server, `login` and
//! `auth/refresh_token` on the game server, plus `server_time` (specs/startup_and_login.md 4.2 to 4.6).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde::{Deserialize, Serialize};

use crate::api::{self, decode, fail, ok};
use crate::pb::{login, model};
use crate::db::Db;
use crate::sdk::Sdk;
use crate::secret;

/// Game tokens last this long, so the client never needs a refresh (spec 4.6).
const TOKEN_LIFETIME: i64 = 10 * 365 * 24 * 3600;
/// First player id handed out.
const FIRST_ID: u64 = 100_001;

#[derive(Clone, Serialize, Deserialize)]
struct Account {
    /// Argon2id hash of the password
    password: String,
    id: u64,
    /// SDK user id the account was made for
    sdk_user: String,
}

#[derive(Default, Serialize, Deserialize)]
struct Store {
    /// account name -> account
    accounts: BTreeMap<String, Account>,
    /// SHA-256 of a login server token (from acc/auth) -> player id
    auth_tokens: BTreeMap<String, u64>,
    /// SHA-256 of a game token -> (player id, expiry)
    game_tokens: BTreeMap<String, (u64, i64)>,
    /// player id -> device code from the last game login
    dcodes: BTreeMap<u64, String>,
    next_id: u64,
}

#[derive(Clone)]
pub struct Accounts {
    store: Arc<Mutex<Store>>,
    saved: crate::store::Saved,
    sdk: Sdk,
}

impl Accounts {
    pub fn open(db: &Db, sdk: Sdk) -> Result<Accounts, String> {
        let saved = crate::store::Saved::open(db, crate::store::accounts())?;
        let store = saved.load()?;
        Ok(Accounts { store: Arc::new(Mutex::new(store)), saved, sdk })
    }

    /// Writes what changed; if that fails, `s` goes back to what the database holds.
    fn save(&self, s: &mut Store) {
        self.saved.save(s);
    }

    /// Whether no account was ever made here.
    pub fn is_empty(&self) -> bool {
        let s = self.store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        s.accounts.is_empty() && s.next_id == 0
    }

    /// Takes over an `accounts.json` of the file-based server: passwords and tokens were plain
    /// there and are hashed on the way in. Returns the number of accounts.
    pub fn import_json(&self, bytes: &[u8]) -> Result<usize, String> {
        let old: Store = serde_json::from_slice(bytes).map_err(|e| format!("accounts.json: {e}"))?;
        let new = Store {
            accounts: old.accounts.into_iter().map(|(k, a)| (k, Account { password: secret::hash_password(&a.password), ..a })).collect(),
            auth_tokens: old.auth_tokens.into_iter().map(|(t, id)| (secret::token_hash(&t), id)).collect(),
            game_tokens: old.game_tokens.into_iter().map(|(t, v)| (secret::token_hash(&t), v)).collect(),
            dcodes: old.dcodes,
            next_id: old.next_id,
        };
        let n = new.accounts.len();
        let mut s = self.store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        *s = new;
        self.save(&mut s);
        Ok(n)
    }

    /// (account name, player id) of every account.
    pub fn list(&self) -> Vec<(String, u64)> {
        let s = self.store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        s.accounts.iter().map(|(k, a)| (k.clone(), a.id)).collect()
    }

    /// Forgets the accounts, tokens and device code of player `id`.
    pub fn forget(&self, id: u64) {
        let mut s = self.store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        s.accounts.retain(|_, a| a.id != id);
        s.auth_tokens.retain(|_, v| *v != id);
        s.game_tokens.retain(|_, (p, _)| *p != id);
        s.dcodes.remove(&id);
        self.save(&mut s);
    }

    /// Player id for a game token that has not expired. For game server calls that need the token.
    pub fn player(&self, headers: &HeaderMap) -> Option<u64> {
        let token = api::bearer(headers)?;
        let s = self.store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (id, expire) = s.game_tokens.get(&secret::token_hash(token))?;
        (*expire > api::now()).then_some(*id)
    }

    /// The device code given to the player at their last game login (`GameLoginResponse.dcode`).
    pub fn dcode(&self, id: u64) -> Option<String> {
        self.store.lock().unwrap_or_else(std::sync::PoisonError::into_inner).dcodes.get(&id).cloned()
    }
}

/// `POST ls/acc/new`, `AccInfo{accname, password, platform, token = SDK token}` -> `AccResponse{code}`.
/// 1 = created, -1 = already there (the client goes on to acc/auth either way), -2 = refused.
pub async fn acc_new(State(acc): State<Accounts>, headers: HeaderMap, body: Bytes) -> Response {
    let req: login::AccInfo = match decode(&headers, &body) {
        Ok(r) => r,
        Err(e) => return e,
    };
    let Some((_, sdk_user)) = acc.sdk.user_for_token(&req.token) else {
        println!("acc/new: unknown SDK token for {}", req.accname);
        return ok(&login::AccResponse { code: -2 });
    };
    // The client names the account after the SDK user id (spec 4.2).
    if req.accname != format!("{sdk_user}@Ero") || req.password.is_empty() {
        println!("acc/new: {} does not belong to SDK user {sdk_user}", req.accname);
        return ok(&login::AccResponse { code: -2 });
    }
    let mut s = acc.store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if s.accounts.contains_key(&req.accname) {
        return ok(&login::AccResponse { code: -1 });
    }
    s.next_id = s.next_id.max(FIRST_ID - 1) + 1;
    let id = s.next_id;
    s.accounts.insert(req.accname.clone(), Account { password: secret::hash_password(&req.password), id, sdk_user });
    acc.save(&mut s);
    println!("acc/new: {} is player {id}", req.accname);
    ok(&login::AccResponse { code: 1 })
}

/// Local rule: the device keeps an account's name and password and skips `acc/new` when the
/// signed-in SDK user matches them. After the server's data is wiped that account is gone here, so
/// `acc/auth` would be refused for good. A name no account has, belonging to an SDK user that
/// exists, is therefore created with the password sent. Returns the new player id.
fn adopt(s: &mut Store, req: &login::AccInfo, sdk_kind: impl Fn(&str) -> Option<bool>) -> Option<u64> {
    if s.accounts.contains_key(&req.accname) || req.password.is_empty() {
        return None;
    }
    let user = req.accname.strip_suffix("@Ero")?;
    sdk_kind(user)?;
    s.next_id = s.next_id.max(FIRST_ID - 1) + 1;
    let id = s.next_id;
    s.accounts.insert(req.accname.clone(), Account { password: secret::hash_password(&req.password), id, sdk_user: user.to_string() });
    Some(id)
}

/// Local rule (specs/startup_and_login.md section 4.9): the game account's password can be worked
/// out from the user id, so it proves nothing by itself. For a player whose name has a password,
/// the caller's address must have shown a valid SDK token of that user lately, which only
/// someone who signed in on the login page has. Players without a password are let through.
fn device_known(sdk: &Sdk, accname: &str, account_user: Option<&str>, ip: std::net::IpAddr) -> bool {
    let Some(user) = account_user.or_else(|| accname.strip_suffix("@Ero")) else { return true };
    !sdk.has_password(user) || sdk.seen_recently(user, ip)
}

/// `POST ls/acc/auth`, `AccInfo{accname, password}` -> `AuthResponse{token, id}`.
pub async fn acc_auth(
    State(acc): State<Accounts>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let req: login::AccInfo = match decode(&headers, &body) {
        Ok(r) => r,
        Err(e) => return e,
    };
    let mut s = acc.store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let owner = s.accounts.get(&req.accname).map(|a| a.sdk_user.clone());
    if !device_known(&acc.sdk, &req.accname, owner.as_deref(), peer.ip()) {
        println!("acc/auth: {} is password protected and this address has not signed in, refused", req.accname);
        return fail(StatusCode::BAD_REQUEST, "sign in again");
    }
    if let Some(id) = adopt(&mut s, &req, |u| acc.sdk.user_kind(u)) {
        println!("acc/auth: {} was not known here, now player {id}", req.accname);
    }
    let id = match s.accounts.get(&req.accname) {
        Some(a) if secret::verify_password(&req.password, &a.password) => a.id,
        _ => {
            println!("acc/auth: wrong name or password for {}", req.accname);
            return fail(StatusCode::BAD_REQUEST, "wrong account name or password");
        }
    };
    let token = api::random_hex(16);
    s.auth_tokens.retain(|_, v| *v != id);
    s.auth_tokens.insert(secret::token_hash(&token), id);
    acc.save(&mut s);
    ok(&login::AuthResponse { token, id })
}

/// Moves the guest account `old` to the name and password `new` (specs/startup_and_login.md
/// section 4.7). `sdk_kind` says whether an SDK user id exists and is a guest. Returns the player id.
fn bind(
    s: &mut Store,
    old: &login::AccInfo,
    new: &login::AccInfo,
    sdk_kind: impl Fn(&str) -> Option<bool>,
) -> Result<u64, &'static str> {
    let account = match s.accounts.get(&old.accname) {
        Some(a) if secret::verify_password(&old.password, &a.password) => a.clone(),
        _ => return Err("old account name or password wrong"),
    };
    if new.password.is_empty() {
        return Err("no new password");
    }
    if s.accounts.contains_key(&new.accname) {
        return Err("the new name already has a game account");
    }
    let Some(user) = new.accname.strip_suffix("@Ero") else { return Err("not an SDK account name") };
    match sdk_kind(user) {
        Some(false) => {}
        Some(true) => return Err("cannot bind to a guest"),
        None => return Err("unknown SDK user"),
    }
    s.accounts.remove(&old.accname);
    let id = account.id;
    s.accounts.insert(new.accname.clone(), Account { password: secret::hash_password(&new.password), id, sdk_user: user.to_string() });
    Ok(id)
}

/// `POST ls/acc/binding`, `AccBinding{old, new}` -> `AccResponse{code = 1}` (the client reads only
/// the HTTP status; on 200 it saves the new name and password). Refused with 400.
pub async fn acc_binding(
    State(acc): State<Accounts>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let req: login::AccBinding = match decode(&headers, &body) {
        Ok(r) => r,
        Err(e) => return e,
    };
    let (old, new) = (req.old.unwrap_or_default(), req.new.unwrap_or_default());
    let mut s = acc.store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if !device_known(&acc.sdk, &new.accname, None, peer.ip()) {
        println!("acc/binding: {} is password protected and this address has not signed in, refused", new.accname);
        return fail(StatusCode::BAD_REQUEST, "sign in again");
    }
    match bind(&mut s, &old, &new, |u| acc.sdk.user_kind(u)) {
        Ok(id) => {
            acc.save(&mut s);
            println!("acc/binding: player {id} moved from {} to {}", old.accname, new.accname);
            ok(&login::AccResponse { code: 1 })
        }
        Err(why) => {
            println!("acc/binding: {} -> {} refused: {why}", old.accname, new.accname);
            fail(StatusCode::BAD_REQUEST, why)
        }
    }
}

/// `POST gs/login`, `GameLogin` -> `GameLoginResponse{dcode, expire, token}`.
pub async fn game_login(State(acc): State<Accounts>, headers: HeaderMap, body: Bytes) -> Response {
    let req: login::GameLogin = match decode(&headers, &body) {
        Ok(r) => r,
        Err(e) => return e,
    };
    let auth = req.auth.unwrap_or_default();
    let mut s = acc.store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if s.auth_tokens.get(&secret::token_hash(&auth.token)) != Some(&auth.id) {
        println!("login: auth token does not match player {}", auth.id);
        return fail(StatusCode::BAD_REQUEST, "login expired, please sign in again");
    }
    let id = auth.id;
    let dcode = s.dcodes.entry(id).or_insert_with(|| api::random_hex(8)).clone();
    let token = api::random_hex(24);
    let expire = api::now() + TOKEN_LIFETIME;
    s.game_tokens.retain(|_, (p, _)| *p != id);
    s.game_tokens.insert(secret::token_hash(&token), (id, expire));
    acc.save(&mut s);
    println!(
        "login: player {id} (device {:?}, area {}, channel {}, data version {})",
        req.c_device, req.area, req.channel, req.c_data_ver
    );
    ok(&login::GameLoginResponse { dcode, expire, token })
}

/// `GET gs/auth/refresh_token` with the current Bearer token -> `RefreshResponse{expire, token}`.
pub async fn refresh_token(State(acc): State<Accounts>, headers: HeaderMap) -> Response {
    let Some(old) = api::bearer(&headers).map(str::to_string) else {
        return fail(StatusCode::UNAUTHORIZED, "no token");
    };
    let mut s = acc.store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let old = secret::token_hash(&old);
    let Some((id, expire)) = s.game_tokens.get(&old).copied() else {
        return fail(StatusCode::UNAUTHORIZED, "unknown token");
    };
    if expire <= api::now() {
        return fail(StatusCode::UNAUTHORIZED, "token expired");
    }
    s.game_tokens.remove(&old);
    let token = api::random_hex(24);
    let expire = api::now() + TOKEN_LIFETIME;
    s.game_tokens.insert(secret::token_hash(&token), (id, expire));
    acc.save(&mut s);
    ok(&login::RefreshResponse { expire, token })
}

/// `GET gs/server_time` -> `ServerTime{unix_time, next_crossday_unix}`.
/// `next_crossday_unix` is the next game day start (05:00 UTC+8, `player::next_daily`); once the
/// client's clock passes it, its next game call shows "The date has changed" and goes back to login
/// (specs/startup_and_login.md, "Day boundary (phase 6)").
pub async fn server_time() -> Response {
    let now = api::now();
    let next_day = crate::player::next_daily(now);
    ok(&model::ServerTime { unix_time: now, next_crossday_unix: next_day })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(name: &str, pw: &str) -> login::AccInfo {
        login::AccInfo { accname: name.into(), password: pw.into(), ..Default::default() }
    }

    #[test]
    fn auth_adopts_a_lost_account_of_a_known_sdk_user() {
        let mut s = Store::default();
        assert_eq!(adopt(&mut s, &info("10000009@Ero", "pw"), kind), None, "no such SDK user");
        assert_eq!(adopt(&mut s, &info("10000001@Ero", ""), kind), None, "no password");
        let id = adopt(&mut s, &info("10000001@Ero", "pw"), kind).expect("created");
        assert_eq!(s.accounts["10000001@Ero"].id, id);
        assert_eq!(adopt(&mut s, &info("10000001@Ero", "other"), kind), None, "an existing account is left alone");
        assert!(secret::verify_password("pw", &s.accounts["10000001@Ero"].password));
    }

    /// SDK users: 10000001 named, 10000002 guest, 10000003 named.
    fn kind(u: &str) -> Option<bool> {
        match u {
            "10000001" | "10000003" => Some(false),
            "10000002" => Some(true),
            _ => None,
        }
    }

    fn store() -> Store {
        let mut s = Store::default();
        s.accounts.insert("10000002@Ero".into(), Account { password: secret::hash_password("GUESTPW"), id: 100_007, sdk_user: "10000002".into() });
        s.accounts.insert("10000003@Ero".into(), Account { password: secret::hash_password("TAKEN"), id: 100_008, sdk_user: "10000003".into() });
        s
    }

    #[test]
    fn guest_account_moves_to_the_new_name() {
        let mut s = store();
        let id = bind(&mut s, &info("10000002@Ero", "GUESTPW"), &info("10000001@Ero", "NEWPW"), kind).unwrap();
        assert_eq!(id, 100_007);
        assert!(!s.accounts.contains_key("10000002@Ero"));
        let a = &s.accounts["10000001@Ero"];
        assert_eq!((a.id, a.sdk_user.as_str()), (100_007, "10000001"));
        assert!(secret::verify_password("NEWPW", &a.password));
    }

    #[test]
    fn bind_refusals_change_nothing() {
        let cases = [
            (info("10000002@Ero", "WRONG"), info("10000001@Ero", "NEWPW")),
            (info("nobody@Ero", "GUESTPW"), info("10000001@Ero", "NEWPW")),
            (info("10000002@Ero", "GUESTPW"), info("10000003@Ero", "NEWPW")), // name taken
            (info("10000002@Ero", "GUESTPW"), info("10000002@Ero", "NEWPW")), // own name, taken
            (info("10000002@Ero", "GUESTPW"), info("10000009@Ero", "NEWPW")), // unknown SDK user
            (info("10000002@Ero", "GUESTPW"), info("10000001", "NEWPW")),     // no @Ero
            (info("10000002@Ero", "GUESTPW"), info("10000001@Ero", "")),      // no password
        ];
        for (old, new) in cases {
            let mut s = store();
            assert!(bind(&mut s, &old, &new, kind).is_err(), "{} -> {}", old.accname, new.accname);
            assert_eq!(s.accounts.len(), 2);
            assert_eq!(s.accounts["10000002@Ero"].id, 100_007);
        }
    }

    #[test]
    fn cannot_bind_to_a_guest() {
        let mut s = store();
        s.accounts.remove("10000002@Ero");
        s.accounts.insert("10000001@Ero".into(), Account { password: secret::hash_password("PW"), id: 100_009, sdk_user: "10000001".into() });
        assert_eq!(bind(&mut s, &info("10000001@Ero", "PW"), &info("10000002@Ero", "NEWPW"), kind), Err("cannot bind to a guest"));
    }
}
