//! Stand-in for the EroLabs account SDK service (specs/startup_and_login.md section 4.1).
//!
//! The client's SDK asks the official host names, which the device resolves to us. We give it a
//! config, accept its login host check, show a small login page in its WebView, and answer the
//! profile request. Players are local: a name typed on the page maps to a stable user id.
//! "Play as guest" makes a guest (an empty profile `account`), who can later bind to a named
//! player through the bind page and `ls/acc/binding` (specs/startup_and_login.md section 4.7).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::Html;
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
}

#[derive(Clone)]
pub struct Sdk {
    store: Arc<Mutex<Store>>,
    saved: crate::store::Saved,
}

impl Sdk {
    pub fn open(db: &crate::db::Db) -> Result<Sdk, String> {
        let saved = crate::store::Saved::open(db, crate::store::sdk())?;
        let store = saved.load()?;
        Ok(Sdk { store: Arc::new(Mutex::new(store)), saved })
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

    /// New token for `name`, creating the player on first use.
    fn sign_in(&self, name: &str) -> String {
        let mut s = self.store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let id = match s.users.get(name) {
            Some(id) => id.clone(),
            None => new_user(&mut s, name),
        };
        let token = random_hex(16);
        s.tokens.insert(crate::secret::token_hash(&token), id);
        self.save(&mut s);
        token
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
    use axum::response::IntoResponse;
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
input[name=name]{{box-sizing:border-box;width:100%;height:52px;padding:5px 14px 0;font:inherit;font-size:19px;font-weight:500;text-align:center;color:#2a221e;background:#c4b8ad;border:0;border-radius:10px;box-shadow:inset 0 5px 0 #a69d93}}
input::placeholder{{color:#6b6058}}
input:focus-visible,button:focus-visible{{outline:3px solid #8a6a2c;outline-offset:2px}}
.note{{font-size:13px;line-height:1.45;color:#74571d}}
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
<form method="get" action="{action}">
<input type="hidden" name="callback" value="{cb}">
<p>{intro}</p>
<label for="name">Player name</label>
<input id="name" name="name" value="{value}" placeholder="name" maxlength="24" autocapitalize="off" autocomplete="off" spellcheck="false">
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
        cb = html_escape(callback)
    ))
}

/// `GET /login/?...&callback=<deep link>`: the page the SDK opens in its WebView. "Play" signs
/// the typed name in; "Guest" sends `guest=1` with the same form.
pub async fn login_page(Query(q): Query<HashMap<String, String>>) -> Html<String> {
    let callback = q.get("callback").cloned().unwrap_or_default();
    dialog_page(
        &Dialog {
            title: "Local Server",
            intro: "Enter a name to load its save, or to start a new one.",
            action: "/login/continue",
            value: "player",
            note: "Letters, digits, _ and - only, 24 at most.",
            buttons: &[("Guest", false, r#"name="guest" value="1""#), ("Play", true, "")],
        },
        &callback,
    )
}

/// `GET /login/continue?callback=..&name=..` (or `&guest=1`): signs the player in and sends the
/// WebView to `<callback>?token=<token>`, which hands the token back to the client.
pub async fn login_continue(State(sdk): State<Sdk>, Query(q): Query<HashMap<String, String>>) -> Html<String> {
    let callback = q.get("callback").cloned().unwrap_or_default();
    let (name, token) = if q.get("guest").is_some_and(|g| g == "1") {
        sdk.sign_in_guest()
    } else {
        let name = clean_name(q.get("name").map(String::as_str).unwrap_or(""));
        let token = sdk.sign_in(&name);
        (name, token)
    };
    println!("sdk: {name} signed in");
    redirect_page("Signing in", &format!("Signed in as {name}"), &with_query(&callback, &format!("token={token}")))
}

/// `GET /bind/?callback=..&jwt=..&game_account=..`: the page `CoreFacade.BindAccount` opens for a
/// guest. Asks for the player name to bind the guest's game account to.
pub async fn bind_page(Query(q): Query<HashMap<String, String>>) -> Html<String> {
    let callback = q.get("callback").cloned().unwrap_or_default();
    dialog_page(
        &Dialog {
            title: "Bind Account",
            intro: "Give this guest save a player name to keep it. The name must not have a game account yet.",
            action: "/bind/continue",
            value: "",
            note: "Letters, digits, _ and - only, 24 at most. A guest name cannot be used.",
            buttons: &[("Bind", true, "")],
        },
        &callback,
    )
}

/// `GET /bind/continue?callback=..&name=..`: signs `name` in and sends the WebView to
/// `<callback>?token=<token>&bind=success` (`AuthClient.OnBindDeepLinkCallback`). The game then
/// sends `ls/acc/binding`, which decides whether the bind happens.
pub async fn bind_continue(State(sdk): State<Sdk>, Query(q): Query<HashMap<String, String>>) -> Html<String> {
    let callback = q.get("callback").cloned().unwrap_or_default();
    let name = clean_name(q.get("name").map(String::as_str).unwrap_or(""));
    if sdk.is_guest_name(&name) {
        println!("sdk bind: {name} is a guest, refused");
        return redirect_page("Bind refused", "A guest cannot be bound to", &with_query(&callback, "bind=fail"));
    }
    let token = sdk.sign_in(&name);
    println!("sdk bind: signed in {name} to bind to");
    redirect_page("Binding", &format!("Binding to {name}"), &with_query(&callback, &format!("token={token}&bind=success")))
}

/// `GET /api/getUserInfo` with `Authorization: <token>`.
pub async fn get_user_info(State(sdk): State<Sdk>, headers: HeaderMap) -> Json<Value> {
    let token = headers.get("authorization").and_then(|h| h.to_str().ok()).unwrap_or("");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    match sdk.user_for_token(token) {
        Some((name, id)) => {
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
        let named = sdk.sign_in("alice");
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
        let named = sdk.sign_in("alice");
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let account = |t: &str| {
            let mut h = HeaderMap::new();
            h.insert("authorization", t.parse().unwrap());
            let Json(v) = rt.block_on(get_user_info(State(sdk.clone()), h));
            v["user_info"]["account"].as_str().unwrap().to_string()
        };
        assert_eq!(account(&gtoken), "");
        assert_eq!(account(&named), "alice");
    }

    #[test]
    fn callback_query_is_appended() {
        assert_eq!(with_query("app://cb", "token=1"), "app://cb?token=1");
        assert_eq!(with_query("app://cb?x=2", "token=1&bind=success"), "app://cb?x=2&token=1&bind=success");
    }
}
