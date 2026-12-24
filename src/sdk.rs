//! Stand-in for the EroLabs account SDK service (specs/startup_and_login.md section 4.1).
//!
//! The client's SDK asks the official host names, which the device resolves to us. We give it a
//! config, accept its login host check, show a small login page in its WebView, and answer the
//! profile request. Players are local: a name typed on the page maps to a stable user id.
//! "Play as guest" makes a guest (an empty profile `account`), who can later bind to a named
//! player through the bind page and `ls/acc/binding` (specs/startup_and_login.md section 4.7).
//!
//! A name can carry a password (section 4.9): it is set the first time one is typed for the name
//! and asked for from then on. Because the game account's own password can be worked out from the
//! user id, the login server also asks this module whether the caller's address showed a valid
//! token of that user lately (`seen_recently`) before it lets a protected player in.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{ConnectInfo, Form, Query, State};
use axum::http::HeaderMap;
use axum::response::{Html, IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const LOGIN_HOST: &str = "sadpki-portal.ebuajk.com";
pub const CONFIG_HOSTS: [&str; 2] = ["ocf.ebuajk.com", "ocf.tujauto.com"];
pub const PAYMENT_HOST: &str = "paaypi.ebuajk.com";

#[derive(Default, Serialize, Deserialize)]
struct Store {
    /// player name -> user id
    users: BTreeMap<String, String>,
    /// SHA-256 of an SDK token -> user id
    tokens: BTreeMap<String, String>,
    next_id: u64,
    /// user ids of guests (their profile `account` is empty)
    #[serde(default)]
    guests: BTreeSet<String>,
    /// player name -> Argon2id hash of its password (names without one are open)
    #[serde(default)]
    passwords: BTreeMap<String, String>,
}

/// `--passwords required`: every name needs a password (new names, and old ones at their next
/// sign-in). With `optional` a name without one stays open.
pub static PASSWORDS_REQUIRED: AtomicBool = AtomicBool::new(false);
const MIN_PASSWORD: usize = 6;
const MAX_PASSWORD: usize = 128;
/// Wrong passwords in a row before a name is locked, and for how long.
const MAX_FAILS: u32 = 5;
const LOCK_FOR: Duration = Duration::from_secs(60);
/// How long an address counts as "this user's device" after it showed a valid token.
const HANDOVER_FOR: Duration = Duration::from_secs(60);
const SEEN_FOR: Duration = Duration::from_secs(12 * 3600);

#[derive(Clone)]
pub struct Sdk {
    store: Arc<Mutex<Store>>,
    saved: crate::store::Saved,
    /// name -> (wrong passwords in a row, time of the last one); in memory only
    fails: Arc<Mutex<HashMap<String, (u32, Instant)>>>,
    /// one-use ticket -> (title, text, target) of a hand-back page, and when it was made
    handovers: Arc<Mutex<HashMap<String, (String, String, String, Instant)>>>,
    /// user id -> addresses that showed a valid token of that user, and when; in memory only
    seen: Arc<Mutex<HashMap<String, Vec<(IpAddr, Instant)>>>>,
}

impl Sdk {
    pub fn open(db: &crate::db::Db) -> Result<Sdk, String> {
        let saved = crate::store::Saved::open(db, crate::store::sdk())?;
        let store = saved.load()?;
        Ok(Sdk { store: Arc::new(Mutex::new(store)), saved, fails: Arc::default(), handovers: Arc::default(), seen: Arc::default() })
    }

    /// Writes what changed; if that fails, `s` goes back to what the database holds.
    fn save(&self, s: &mut Store) {
        self.saved.save(s);
    }

    /// Takes over an `sdk.json` of the file-based server; its plain tokens are hashed on the way
    /// in. Returns the number of users.
    pub fn import_json(&self, bytes: &[u8]) -> Result<usize, String> {
        let old: Store = serde_json::from_slice(bytes).map_err(|e| format!("sdk.json: {e}"))?;
        let new = Store { tokens: old.tokens.into_iter().map(|(t, id)| (crate::secret::token_hash(&t), id)).collect(), ..old };
        let n = new.users.len();
        let mut s = self.store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        *s = new;
        self.save(&mut s);
        Ok(n)
    }

    /// (player name, SDK user id, guest) of every user.
    pub fn list(&self) -> Vec<(String, String, bool)> {
        let s = self.store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        s.users.iter().map(|(n, id)| (n.clone(), id.clone(), s.guests.contains(id))).collect()
    }

    /// (player name, SDK user id) for a token the login page handed out.
    pub fn user_for_token(&self, token: &str) -> Option<(String, String)> {
        let s = self.store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let id = s.tokens.get(&crate::secret::token_hash(token))?;
        let name = s.users.iter().find(|(_, v)| *v == id).map(|(k, _)| k.clone())?;
        Some((name, id.clone()))
    }

    /// Whether SDK user `id` exists, and if so whether it is a guest.
    pub fn user_kind(&self, id: &str) -> Option<bool> {
        let s = self.store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        s.users.values().any(|v| v == id).then(|| s.guests.contains(id))
    }

    /// Whether `name` is a guest's name (guests cannot be bound to).
    fn is_guest_name(&self, name: &str) -> bool {
        let s = self.store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        s.users.get(name).is_some_and(|id| s.guests.contains(id))
    }

    /// Answer to a posted form: sends the WebView on to `GET /login/done?t=<ticket>`, which
    /// shows the page that goes to `target`. The WebView reloads its page when the device is
    /// turned, and a reload must not send the form (and the password) again. The ticket works
    /// once and for a minute, so the address is worth nothing afterwards.
    fn hand_over(&self, title: &str, text: &str, target: &str) -> Response {
        let ticket = random_hex(16);
        let mut h = self.handovers.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        h.retain(|_, v| v.3.elapsed() < HANDOVER_FOR);
        h.insert(ticket.clone(), (title.to_string(), text.to_string(), target.to_string(), Instant::now()));
        axum::response::Redirect::to(&format!("/login/done?t={ticket}")).into_response()
    }

    /// Seconds a name is still locked after too many wrong passwords.
    fn locked(&self, name: &str) -> Option<u64> {
        let f = self.fails.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (n, at) = f.get(name)?;
        (*n >= MAX_FAILS && at.elapsed() < LOCK_FOR).then(|| (LOCK_FOR - at.elapsed()).as_secs() + 1)
    }

    fn failed(&self, name: &str) {
        let mut f = self.fails.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let e = f.entry(name.to_string()).or_insert((0, Instant::now()));
        *e = (if e.0 >= MAX_FAILS { 1 } else { e.0 + 1 }, Instant::now());
    }

    /// New token for `name`, creating the player on first use. A name with a password needs it;
    /// a password typed for a name without one becomes its password. The error is a line for the
    /// page.
    fn sign_in(&self, name: &str, password: &str) -> Result<String, String> {
        self.sign_in_with(name, password, PASSWORDS_REQUIRED.load(Ordering::Relaxed))
    }

    fn sign_in_with(&self, name: &str, password: &str, required: bool) -> Result<String, String> {
        if let Some(wait) = self.locked(name) {
            return Err(format!("Too many wrong tries. Wait {wait} seconds."));
        }
        let (known, stored) = {
            let s = self.store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if s.users.get(name).is_some_and(|id| s.guests.contains(id)) {
                return Err("That is a guest name. Guests come back through their own device.".into());
            }
            (s.users.contains_key(name), s.passwords.get(name).cloned())
        };
        // Hashing is slow on purpose, so it is done without holding the store.
        let new_hash = match stored {
            Some(hash) => {
                if !crate::secret::verify_password(password, &hash) {
                    self.failed(name);
                    println!("sdk: wrong password for {name}");
                    return Err("Wrong password for this name.".into());
                }
                None
            }
            None if password.is_empty() => {
                if required {
                    return Err(if known { "This name has no password yet. Enter one to protect it." } else { "Choose a password for this new name." }.into());
                }
                None
            }
            None => {
                let n = password.chars().count();
                if !(MIN_PASSWORD..=MAX_PASSWORD).contains(&n) {
                    return Err(format!("A password needs {MIN_PASSWORD} characters or more."));
                }
                Some(crate::secret::hash_password(password))
            }
        };
        self.fails.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(name);
        let mut s = self.store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(hash) = new_hash {
            // someone else may have set one for this name in the meantime
            if s.passwords.get(name).is_some_and(|h| !crate::secret::verify_password(password, h)) {
                return Err("Wrong password for this name.".into());
            }
            if !s.passwords.contains_key(name) {
                s.passwords.insert(name.to_string(), hash);
                println!("sdk: {name} is now protected by a password");
            }
        }
        let id = match s.users.get(name) {
            Some(id) => id.clone(),
            None => new_user(&mut s, name),
        };
        let token = random_hex(16);
        s.tokens.insert(crate::secret::token_hash(&token), id);
        self.save(&mut s);
        Ok(token)
    }

    /// Whether SDK user `id` is protected by a password.
    pub fn has_password(&self, id: &str) -> bool {
        let s = self.store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        s.users.iter().any(|(name, v)| v == id && s.passwords.contains_key(name))
    }

    /// Notes that `ip` showed a valid token of user `id` just now.
    fn note_seen(&self, id: &str, ip: IpAddr) {
        let mut seen = self.seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let list = seen.entry(id.to_string()).or_default();
        list.retain(|(a, at)| *a != ip && at.elapsed() < SEEN_FOR);
        list.push((ip, Instant::now()));
    }

    /// Whether `ip` showed a valid token of user `id` in the last hours.
    pub fn seen_recently(&self, id: &str, ip: IpAddr) -> bool {
        let seen = self.seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        seen.get(id).is_some_and(|l| l.iter().any(|(a, at)| *a == ip && at.elapsed() < SEEN_FOR))
    }

    /// Admin: takes the password off `name` and signs its devices out, so the next sign-in with
    /// a password sets a new one. False when the name is unknown or had none.
    pub fn clear_password(&self, name: &str) -> bool {
        let mut s = self.store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if s.passwords.remove(name).is_none() {
            return false;
        }
        if let Some(id) = s.users.get(name).cloned() {
            s.tokens.retain(|_, v| *v != id);
            self.seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&id);
        }
        self.fails.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(name);
        self.save(&mut s);
        true
    }

    /// (name, protected) of every named player, for the admin list.
    pub fn protection(&self) -> Vec<(String, bool)> {
        let s = self.store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        s.users.iter().filter(|(_, id)| !s.guests.contains(*id)).map(|(n, _)| (n.clone(), s.passwords.contains_key(n))).collect()
    }

    /// Token for a new guest, named `guest-<user id>`. Returns (name, token).
    fn sign_in_guest(&self) -> (String, String) {
        let mut s = self.store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let next = s.next_id.max(10_000_000) + 1;
        let name = format!("guest-{next}");
        let id = new_user(&mut s, &name);
        s.guests.insert(id.clone());
        let token = random_hex(16);
        s.tokens.insert(crate::secret::token_hash(&token), id);
        self.save(&mut s);
        (name, token)
    }
}

/// Adds SDK user `name` with the next user id.
fn new_user(s: &mut Store, name: &str) -> String {
    s.next_id = s.next_id.max(10_000_000) + 1;
    let id = s.next_id.to_string();
    s.users.insert(name.to_string(), id.clone());
    id
}

/// `<callback>?<query>` (or `&` when the callback has a query already).
fn with_query(callback: &str, query: &str) -> String {
    let sep = if callback.contains('?') { '&' } else { '?' };
    format!("{callback}{sep}{query}")
}

/// A page that sends the WebView on to `target` (a deep link back into the game).
fn redirect_page(title: &str, text: &str, target: &str) -> Html<String> {
    Html(format!(
        r#"<!doctype html><html><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1"><title>{title}</title>
<style>body{{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;background:#252c2b;color:#f4efe6;font:16px 'Noto Sans',Roboto,system-ui,sans-serif}}a{{color:#dcc591}}</style>
</head><body>
<p>{x}. <a id="go" href="{t}">Continue</a></p>
<script>location.href = document.getElementById("go").href;</script>
</body></html>"#,
        x = html_escape(text),
        t = html_escape(target)
    ))
}

fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).expect("random");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

/// Player names: letters, digits, `_` and `-`, at most 24 characters.
fn clean_name(s: &str) -> String {
    let n: String = s.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').take(24).collect();
    if n.is_empty() { "player".to_string() } else { n }
}

/// `GET /conf/config` on the config hosts. Same shape as the config bundled in the client. A real
/// answer is required: without a successful download the SDK never looks for its login host.
pub async fn config(parts: axum::http::request::Parts) -> Json<Value> {
    let s = crate::cdn::scheme(&parts);
    Json(json!({
        "config": [format!("{s}://{}/conf/config", CONFIG_HOSTS[0])],
        "login": [format!("{s}://{LOGIN_HOST}")],
        "payment": format!("{s}://{PAYMENT_HOST}"),
    }))
}

/// `GET /api/checkLoginUrl`: any non-error status will do.
pub async fn check_login_url() -> Json<Value> {
    Json(json!({}))
}

/// The optional picture behind the login and bind pages (`--login-bg`, default
/// `../local/login_bg.jpg`). It is read per request and never part of the repository.
pub static LOGIN_BG: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// `GET /login/bg.jpg`: the background picture, or 404 when there is none (the pages then show
/// their plain dark ground).
pub async fn login_bg() -> axum::response::Response {
    match LOGIN_BG.get().and_then(|p| std::fs::read(p).ok()) {
        Some(bytes) => ([(axum::http::header::CONTENT_TYPE, "image/jpeg"), (axum::http::header::CACHE_CONTROL, "max-age=3600")], bytes).into_response(),
        None => axum::http::StatusCode::NOT_FOUND.into_response(),
    }
}

/// What differs between the login page and the bind page.
struct Dialog<'a> {
    title: &'a str,
    intro: &'a str,
    action: &'a str,
    value: &'a str,
    note: &'a str,
    /// a refusal to show (already escaped), or empty
    error: &'a str,
    /// (label, gold, extra attributes)
    buttons: &'a [(&'a str, bool, &'a str)],
}

/// One page in the look of the game's own dialogs (the "Customize" name dialog): a parchment
/// panel in a dark frame with a gold line, a dark title plate, a taupe input and the game's two
/// button styles. Everything is in the page itself; nothing is fetched from outside.
fn dialog_page(d: &Dialog, callback: &str) -> Html<String> {
    let buttons: String = d
        .buttons
        .iter()
        .map(|(label, gold, attrs)| format!(r#"<button type="submit" class="{}" {attrs}>{label}</button>"#, if *gold { "gold" } else { "light" }))
        .collect();
    Html(format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title}</title>
<style>
html,body{{height:100%}}
body{{margin:0;background:#252c2b url(/login/bg.jpg) center/cover no-repeat fixed;font-family:'Noto Sans',Roboto,system-ui,sans-serif;display:flex;align-items:center;justify-content:center}}
.wrap{{position:relative;width:calc(100% - 48px);max-width:400px;background:#1b1513;border-radius:20px;padding:4px;box-shadow:0 10px 30px #0b0e0e}}
.line{{border:1px solid #b59c66;border-radius:17px;padding:3px;background:#1b1513}}
form{{margin:0;background:#ebe5d9;border-radius:13px;padding:54px 20px 34px;display:flex;flex-direction:column;gap:14px;text-align:center;color:#3a302a}}
p{{margin:0;font-size:15px;line-height:1.45}}
label{{font-size:13px;font-weight:500}}
input.f{{box-sizing:border-box;width:100%;height:52px;padding:5px 14px 0;font:inherit;font-size:19px;font-weight:500;text-align:center;color:#2a221e;background:#c4b8ad;border:0;border-radius:10px;box-shadow:inset 0 5px 0 #a69d93}}
input::placeholder{{color:#6b6058}}
input:focus-visible,button:focus-visible{{outline:3px solid #8a6a2c;outline-offset:2px}}
.note{{font-size:13px;line-height:1.45;color:#74571d}}
.err{{font-size:14px;font-weight:700;line-height:1.4;color:#8c1d1d;background:#f0d2cc;border-radius:8px;padding:8px 10px}}
.row{{display:flex;gap:14px;justify-content:center;margin-top:10px}}
button{{flex:1;max-width:170px;height:50px;font:inherit;font-size:17px;font-weight:700;color:#1b1513;border:2px solid #1b1513;border-radius:9px;box-shadow:0 3px 0 #1b1513,inset 0 0 0 2px #f6f1e7}}
button:active{{transform:translateY(2px);box-shadow:0 1px 0 #1b1513,inset 0 0 0 2px #f6f1e7}}
.light{{background:#f3efe8}}
.gold{{background:linear-gradient(#dcc591,#b3975a)}}
.plate,.plate i,.plate b{{clip-path:polygon(5% 0,95% 0,100% 46%,95% 100%,5% 100%,0 46%)}}
.plate{{position:absolute;left:50%;transform:translateX(-50%);background:#1b1513}}
.plate i{{position:absolute;inset:3px;background:#b59c66}}
.plate b{{position:absolute;inset:4px;background:#1b1513;display:flex;align-items:center;justify-content:center}}
.top{{top:-16px;width:230px;height:50px}}
.foot{{bottom:-9px;width:210px;height:22px}}
h1{{margin:0;font-size:22px;font-weight:700;color:#f4efe6}}
</style>
</head><body>
<div class="wrap">
<div class="line">
<form method="post" action="{action}">
<input type="hidden" name="callback" value="{cb}">
<p>{intro}</p>
{error}
<label for="name">Player name</label>
<input class="f" id="name" name="name" value="{value}" placeholder="name" maxlength="24" autocapitalize="off" autocomplete="username" spellcheck="false">
<label for="password">Password</label>
<input class="f" id="password" name="password" type="password" placeholder="{pw_hint}" maxlength="128" autocomplete="current-password">
<div class="note">&#8251; {note}</div>
<div class="row">{buttons}</div>
</form>
</div>
<div class="plate top"><i></i><b><h1>{title}</h1></b></div>
<div class="plate foot"><i></i><b></b></div>
</div>
</body></html>"#,
        title = d.title,
        intro = d.intro,
        action = d.action,
        value = d.value,
        note = d.note,
        error = if d.error.is_empty() { String::new() } else { format!(r#"<div class="err" role="alert">{}</div>"#, d.error) },
        pw_hint = if PASSWORDS_REQUIRED.load(Ordering::Relaxed) { "password" } else { "optional" },
        cb = html_escape(callback)
    ))
}

fn password_note() -> &'static str {
    if PASSWORDS_REQUIRED.load(Ordering::Relaxed) {
        "Name: letters, digits, _ and -, 24 at most. A new name takes the password you type, 6 characters or more."
    } else {
        "Name: letters, digits, _ and -, 24 at most. A password (6 or more) protects the name from then on."
    }
}

fn login_dialog(callback: &str, name: &str, error: &str) -> Html<String> {
    dialog_page(
        &Dialog {
            title: "Local Server",
            intro: "Enter your name and password to load your save, or a new name to start one.",
            action: "/login/continue",
            value: &html_escape(name),
            note: password_note(),
            error: &html_escape(error),
            buttons: &[("Guest", false, r#"name="guest" value="1" formnovalidate"#), ("Play", true, "")],
        },
        callback,
    )
}

fn bind_dialog(callback: &str, name: &str, error: &str) -> Html<String> {
    dialog_page(
        &Dialog {
            title: "Bind Account",
            intro: "Give this guest save a player name to keep it. The name must not have a game account yet.",
            action: "/bind/continue",
            value: &html_escape(name),
            note: password_note(),
            error: &html_escape(error),
            buttons: &[("Bind", true, "")],
        },
        callback,
    )
}

/// `GET /login/?...&callback=<deep link>`: the page the SDK opens in its WebView. "Play" signs
/// the typed name in; "Guest" sends `guest=1` with the same form.
///
/// After "log out" on the title screen the SDK opens this page with `logout=true` in place of
/// `login=true`. Seen in game: it then only waits for the callback, reads no token from it and
/// asks for the login page again at the next tap. So that visit goes straight back.
pub async fn login_page(Query(q): Query<HashMap<String, String>>) -> Html<String> {
    let callback = q.get("callback").map(String::as_str).unwrap_or("");
    if q.get("logout").is_some_and(|v| v == "true") && !callback.is_empty() {
        return redirect_page("Signed out", "Signed out", callback);
    }
    login_dialog(callback, "player", "")
}

/// `POST /login/continue` (form: callback, name, password, or guest=1): signs the player in and
/// sends the WebView to `<callback>?token=<token>`, which hands the token back to the client. A
/// refusal shows the page again. The form is posted so the password is in no address or log.
pub async fn login_continue(State(sdk): State<Sdk>, Form(q): Form<HashMap<String, String>>) -> Response {
    let callback = q.get("callback").cloned().unwrap_or_default();
    let (name, token) = if q.get("guest").is_some_and(|g| g == "1") {
        sdk.sign_in_guest()
    } else {
        let name = clean_name(q.get("name").map(String::as_str).unwrap_or(""));
        match sdk.sign_in(&name, q.get("password").map(String::as_str).unwrap_or("")) {
            Ok(token) => (name, token),
            Err(why) => return login_dialog(&callback, &name, &why).into_response(),
        }
    };
    println!("sdk: {name} signed in");
    sdk.hand_over("Signing in", &format!("Signed in as {name}"), &with_query(&callback, &format!("token={token}")))
}

/// `GET /login/done?t=<ticket>`: the page a posted form is sent on to (`hand_over`). It goes to
/// the deep link kept under the ticket; a used or old ticket gets a plain line.
pub async fn handover_page(State(sdk): State<Sdk>, Query(q): Query<HashMap<String, String>>) -> Html<String> {
    let kept = q.get("t").and_then(|t| sdk.handovers.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(t));
    match kept {
        Some((title, text, target, at)) if at.elapsed() < HANDOVER_FOR => redirect_page(&title, &text, &target),
        _ => Html("<!doctype html><meta charset=\"utf-8\"><body style=\"background:#252c2b;color:#f4efe6;font:16px sans-serif;padding:24px\">This page is used up. Close it and sign in again.</body>".to_string()),
    }
}

/// `GET /bind/?callback=..&jwt=..&game_account=..`: the page `CoreFacade.BindAccount` opens for a
/// guest. Asks for the player name (and its password) to bind the guest's game account to.
pub async fn bind_page(Query(q): Query<HashMap<String, String>>) -> Html<String> {
    bind_dialog(q.get("callback").map(String::as_str).unwrap_or(""), "", "")
}

/// `POST /bind/continue` (form: callback, name, password): signs `name` in and sends the WebView
/// to `<callback>?token=<token>&bind=success` (`AuthClient.OnBindDeepLinkCallback`). The game
/// then sends `ls/acc/binding`, which decides whether the bind happens.
pub async fn bind_continue(State(sdk): State<Sdk>, Form(q): Form<HashMap<String, String>>) -> Response {
    let callback = q.get("callback").cloned().unwrap_or_default();
    let name = clean_name(q.get("name").map(String::as_str).unwrap_or(""));
    if sdk.is_guest_name(&name) {
        println!("sdk bind: {name} is a guest, refused");
        return sdk.hand_over("Bind refused", "A guest cannot be bound to", &with_query(&callback, "bind=fail"));
    }
    let token = match sdk.sign_in(&name, q.get("password").map(String::as_str).unwrap_or("")) {
        Ok(token) => token,
        Err(why) => return bind_dialog(&callback, &name, &why).into_response(),
    };
    println!("sdk bind: signed in {name} to bind to");
    sdk.hand_over("Binding", &format!("Binding to {name}"), &with_query(&callback, &format!("token={token}&bind=success")))
}

/// `GET /api/getUserInfo` with `Authorization: <token>`. A valid token also marks the caller's
/// address as this user's device for the login server (`seen_recently`).
pub async fn get_user_info(State(sdk): State<Sdk>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Json<Value> {
    let token = headers.get("authorization").and_then(|h| h.to_str().ok()).unwrap_or("");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    match sdk.user_for_token(token) {
        Some((name, id)) => {
            sdk.note_seen(&id, peer.ip());
            // an empty account makes the client treat the player as a guest
            let account = if sdk.user_kind(&id) == Some(true) { String::new() } else { name.clone() };
            Json(json!({
            "result": "0000",
            "server_time": now.to_string(),
            "user_info": {
                "user_id": id,
                "account": account,
                "nickname": name,
                "account_status": "",
                "birthday": "",
                "country": "",
                "gender": "",
                "hobbies": "",
                "coins": "0",
                "free_coins": "0",
            }
        }))
        }
        None => Json(json!({ "result": "9999", "server_time": now.to_string() })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_pages_carry_the_callback_and_their_forms() {
        let q = |cb: &str| Query(HashMap::from([("callback".to_string(), cb.to_string())]));
        let login = login_page(q("game://cb?a=1&b=\"x\"")).await.0;
        assert!(login.contains(r#"action="/login/continue""#) && login.contains(r#"name="guest" value="1""#));
        assert!(login.contains(r#"value="game://cb?a=1&amp;b=&quot;x&quot;""#), "the callback is escaped");
        assert!(login.contains(r#"name="name" value="player""#) && login.contains(">Play</button>"));
        assert!(login.contains(r#"method="post""#) && login.contains(r#"name="password" type="password""#));
        // the sign-out visit shows no form and goes straight back to the game
        let out = HashMap::from([("callback".to_string(), "game://cb".to_string()), ("logout".to_string(), "true".to_string())]);
        let out = login_page(Query(out)).await.0;
        assert!(!out.contains("<form") && out.contains(r#"href="game://cb""#));
        assert!(!login.contains("http://") && !login.contains("https://"), "nothing is fetched from outside");
        let bind = bind_page(q("game://cb")).await.0;
        assert!(bind.contains(r#"action="/bind/continue""#) && bind.contains(">Bind</button>") && !bind.contains("guest\" value"));
    }

    /// An SDK store whose file cannot be written (saving is skipped).
    fn sdk() -> Sdk {
        Sdk::open(&crate::db::Db::memory()).unwrap()
    }

    #[test]
    fn guests_are_marked_and_named_by_id() {
        let sdk = sdk();
        let named = sdk.sign_in("alice", "").unwrap();
        let (gname, gtoken) = sdk.sign_in_guest();
        let (_, alice) = sdk.user_for_token(&named).unwrap();
        let (n, guest) = sdk.user_for_token(&gtoken).unwrap();
        assert_eq!(n, gname);
        assert_eq!(gname, format!("guest-{guest}"));
        assert_eq!((sdk.user_kind(&alice), sdk.user_kind(&guest), sdk.user_kind("1")), (Some(false), Some(true), None));
        assert!(sdk.is_guest_name(&gname) && !sdk.is_guest_name("alice") && !sdk.is_guest_name("bob"));
    }

    #[test]
    fn guest_profile_has_an_empty_account() {
        let sdk = sdk();
        let (_, gtoken) = sdk.sign_in_guest();
        let named = sdk.sign_in("alice", "").unwrap();
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let account = |t: &str| {
            let mut h = HeaderMap::new();
            h.insert("authorization", t.parse().unwrap());
            let Json(v) = rt.block_on(get_user_info(State(sdk.clone()), ConnectInfo(([10, 0, 0, 7], 1).into()), h));
            v["user_info"]["account"].as_str().unwrap().to_string()
        };
        assert_eq!(account(&gtoken), "");
        assert_eq!(account(&named), "alice");
        let (_, alice) = sdk.user_for_token(&named).unwrap();
        assert!(sdk.seen_recently(&alice, [10, 0, 0, 7].into()), "a valid token marks the address");
        assert!(!sdk.seen_recently(&alice, [10, 0, 0, 8].into()));
    }

    #[test]
    fn a_password_protects_a_name() {
        let sdk = sdk();
        // an open name stays open until a password is typed for it
        let open = sdk.sign_in("bob", "").unwrap();
        let (_, bob) = sdk.user_for_token(&open).unwrap();
        assert!(!sdk.has_password(&bob));
        assert!(sdk.sign_in("bob", "short").is_err(), "too short");
        assert!(sdk.sign_in("bob", "hunter22").is_ok());
        assert!(sdk.has_password(&bob));
        // from then on only that password works, and the user id stays the same
        assert!(sdk.sign_in("bob", "").is_err());
        assert!(sdk.sign_in("bob", "hunter23").is_err());
        let again = sdk.sign_in("bob", "hunter22").unwrap();
        assert_eq!(sdk.user_for_token(&again).unwrap().1, bob);
        // a new name takes the password typed with it
        let t = sdk.sign_in("carol", "carolpass").unwrap();
        assert!(sdk.has_password(&sdk.user_for_token(&t).unwrap().1));
        assert_eq!(sdk.protection(), vec![("bob".to_string(), true), ("carol".to_string(), true)]);
        // a guest's name cannot be typed in
        let (guest, _) = sdk.sign_in_guest();
        assert!(sdk.sign_in(&guest, "").is_err() && sdk.sign_in(&guest, "whatever1").is_err());
    }

    #[test]
    fn wrong_passwords_lock_the_name_for_a_while() {
        let sdk = sdk();
        sdk.sign_in("dave", "davepass").unwrap();
        for _ in 0..MAX_FAILS {
            assert_eq!(sdk.sign_in("dave", "nope-nope").unwrap_err(), "Wrong password for this name.");
        }
        assert!(sdk.sign_in("dave", "davepass").unwrap_err().starts_with("Too many"), "locked, even with the right one");
        sdk.fails.lock().unwrap().get_mut("dave").unwrap().1 = Instant::now() - LOCK_FOR;
        assert!(sdk.sign_in("dave", "davepass").is_ok(), "open again after the wait");
    }

    #[test]
    fn clearing_a_password_signs_the_devices_out() {
        let sdk = sdk();
        let t = sdk.sign_in("erin", "erinpass").unwrap();
        assert!(sdk.clear_password("erin"));
        assert!(sdk.user_for_token(&t).is_none(), "old tokens are gone");
        assert!(!sdk.clear_password("erin") && !sdk.clear_password("nobody"));
        assert!(sdk.sign_in("erin", "newerpass").is_ok(), "the next password typed becomes the new one");
        assert!(sdk.sign_in("erin", "erinpass").is_err());
    }

    #[test]
    fn required_passwords_refuse_open_names() {
        let sdk = sdk();
        sdk.sign_in("frank", "").unwrap();
        let (old, new) = (sdk.sign_in_with("frank", "", true).unwrap_err(), sdk.sign_in_with("gina", "", true).unwrap_err());
        let claimed = sdk.sign_in_with("frank", "frankpass", true);
        assert!(old.contains("no password yet") && new.contains("new name"));
        assert!(claimed.is_ok());
    }

    #[test]
    fn callback_query_is_appended() {
        assert_eq!(with_query("app://cb", "token=1"), "app://cb?token=1");
        assert_eq!(with_query("app://cb?x=2", "token=1&bind=success"), "app://cb?x=2&token=1&bind=success");
    }
}
