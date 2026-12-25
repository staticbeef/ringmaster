//! NUC local server. Written from the plain-language specs only (see README).
//!
//!     cargo run --release -- [--port 8443] [--tls ../local/tls] [--data data]
//!                            [--content ../cdn/bb-download.pinkcore.net] [--tables ../local/tables]
//!                            [--reruns ../local/reruns.json]
//!     cargo run --release -- admin players | export <id> [file] | import <file> | delete <id> --yes | backup <file>
//!
//! Saves are kept in a database (specs/storage.md): SQLite in the data folder, or Postgres when
//! DATABASE_URL is set in the environment or in `.env`.

mod accounts;
mod admin;
mod alchemy;
mod api;
mod catch;
mod cdn;
mod db;
mod board;
mod box_event;
mod buildings;
mod chat;
mod eightbits;
mod event;
mod explore;
mod fund;
mod gacha;
mod dispatch;
mod growth;
mod guild;
mod house;
mod mail;
mod misc;
mod mkt;
mod ninebox;
mod mission;
mod player;
mod bonus;
mod codes;
mod firstpay;
mod pass;
mod payment;
mod phasepack;
mod items;
mod itemcoll;
mod vip;
mod relics;
mod change;
mod roulette;
mod leaderboard;
mod common;
mod makeitem;
mod rowing;
mod scenario;
mod scenario_deed;
mod sdk;
mod secret;
mod music;
mod shooting;
mod shop;
mod collection;
mod comeback;
mod social;
mod spending;
mod sokoban;
mod stage;
mod store;
mod tables;
mod term;
mod tls;
mod quiz;
mod vote;

#[allow(dead_code, clippy::all)]
mod pb {
    include!(concat!(env!("OUT_DIR"), "/_all.rs"));
}

use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{FromRef, Request};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use tower_http::services::ServeDir;

/// Shared state; handlers take the part they need.
#[derive(Clone)]
struct App {
    sdk: sdk::Sdk,
    accounts: accounts::Accounts,
    players: player::Players,
}

impl FromRef<App> for sdk::Sdk {
    fn from_ref(app: &App) -> Self {
        app.sdk.clone()
    }
}

impl FromRef<App> for player::Players {
    fn from_ref(app: &App) -> Self {
        app.players.clone()
    }
}

impl FromRef<App> for accounts::Accounts {
    fn from_ref(app: &App) -> Self {
        app.accounts.clone()
    }
}

struct Args {
    port: u16,
    tls: PathBuf,
    data: PathBuf,
    content: PathBuf,
    tables: PathBuf,
    news: PathBuf,
    mail: PathBuf,
    codes: PathBuf,
    overlay: PathBuf,
    reruns: PathBuf,
    unlocks: bool,
    lan_http: Option<u16>,
    /// picture behind the login page
    login_bg: PathBuf,
    passwords_required: bool,
    verbose: bool,
    color: String,
    /// address to listen on; default 127.0.0.1, or every address with --lan-http
    host: Option<std::net::IpAddr>,
    /// `admin <command> ...` when given in place of running the server
    admin: Option<Vec<String>>,
}

fn args() -> Args {
    let mut a = Args { port: 8443, tls: PathBuf::from("../local/tls"), data: PathBuf::from("data"),
        content: PathBuf::from("../cdn/bb-download.pinkcore.net"), tables: PathBuf::from("../local/tables"),
        news: PathBuf::from("news.json"),
        mail: PathBuf::from("mail.json"),
        codes: PathBuf::from("codes.json"),
        overlay: PathBuf::from("../local/patched"),
        reruns: PathBuf::from("../local/reruns.json"),
        unlocks: false,
        lan_http: None,
        login_bg: PathBuf::from("../local/login_bg.jpg"),
        passwords_required: false,
        verbose: false,
        color: "auto".to_string(),
        host: None,
        admin: None,
    };
    let mut raw: Vec<String> = std::env::args().skip(1).collect();
    // `admin <command> ...` may follow options (the container's entry point gives --host first);
    // the command's own words end at the next server option
    if let Some(at) = raw.iter().step_by(2).position(|w| w == "admin").map(|i| i * 2) {
        let end = raw[at..].iter().position(|w| w.starts_with("--") && w != "--yes").map_or(raw.len(), |n| at + n);
        a.admin = Some(raw.drain(at..end).skip(1).collect());
    }
    let mut it = raw.into_iter();
    while let Some(k) = it.next() {
        let v = it.next().unwrap_or_else(|| panic!("{k} needs a value"));
        match k.as_str() {
            "--port" => a.port = v.parse().expect("--port"),
            "--tls" => a.tls = PathBuf::from(v),
            "--data" => a.data = PathBuf::from(v),
            "--content" => a.content = PathBuf::from(v),
            "--tables" => a.tables = PathBuf::from(v),
            "--news" => a.news = PathBuf::from(v),
            "--mail" => a.mail = PathBuf::from(v),
            "--codes" => a.codes = PathBuf::from(v),
            "--overlay" => a.overlay = PathBuf::from(v),
            "--reruns" => a.reruns = PathBuf::from(v),
            "--unlocks" => a.unlocks = match v.as_str() {
                "on" => true,
                "off" => false,
                _ => panic!("--unlocks takes on or off"),
            },
            "--lan-http" => a.lan_http = Some(v.parse().expect("--lan-http")),
            "--login-bg" => a.login_bg = PathBuf::from(v),
            "--passwords" => a.passwords_required = match v.as_str() {
                "required" => true,
                "optional" => false,
                _ => panic!("--passwords takes optional or required"),
            },
            "--verbose" => a.verbose = match v.as_str() {
                "on" => true,
                "off" => false,
                _ => panic!("--verbose takes on or off"),
            },
            "--color" => match v.as_str() {
                "auto" | "always" | "never" => a.color = v.clone(),
                _ => panic!("--color takes auto, always or never"),
            },
            "--host" => a.host = Some(v.parse().expect("--host takes an address such as 0.0.0.0")),
            _ => panic!("unknown option {k}"),
        }
    }
    a
}

/// HH:MM:SS (UTC) for log lines.
fn clock() -> String {
    let s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{:02}:{:02}:{:02}", s / 3600 % 24, s / 60 % 60, s % 60)
}

static LOG: Mutex<Option<std::fs::File>> = Mutex::new(None);

fn log_line(line: &str) {
    println!("{}", term::request_line(term::look(), line));
    if let Some(f) = LOG.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_mut() {
        let _ = writeln!(f, "{line}");
    }
}

/// One line per request: time, method, host, path (query cut), status.
async fn log_requests(req: Request, next: Next) -> Response {
    let method = req.method().clone();
    let host = req.headers().get("host").and_then(|h| h.to_str().ok()).unwrap_or("-").to_string();
    let path = req.uri().path().to_string();
    let res = next.run(req).await;
    log_line(&format!("{} {method} {host}{path} -> {}", clock(), res.status().as_u16()));
    res
}

/// Anything without a handler: log the request in full (headers, body size) and answer 404.
async fn unhandled(req: Request) -> impl IntoResponse {
    let (parts, body) = req.into_parts();
    let body = to_bytes(Body::new(body), 16 << 20).await.unwrap_or_default();
    let mut lines = vec![format!("    UNHANDLED {} {} (body {} bytes)", parts.method, parts.uri, body.len())];
    for (k, v) in parts.headers.iter() {
        if k.as_str().eq_ignore_ascii_case("authorization") {
            lines.push(format!("    {k}: <{} chars>", v.len()));
        } else {
            lines.push(format!("    {k}: {}", v.to_str().unwrap_or("<binary>")));
        }
    }
    log_line(&lines.join("\n"));
    (StatusCode::NOT_FOUND, "not handled")
}

/// Fails a request whose save did not reach the database: the client gets 503 and goes back to
/// the title screen instead of carrying on with progress that is not stored.
async fn storage_guard(req: Request, next: Next) -> Response {
    db::WRITE_FAILED
        .scope(std::cell::Cell::new(false), async move {
            let res = next.run(req).await;
            if db::WRITE_FAILED.with(|c| c.get()) { (StatusCode::SERVICE_UNAVAILABLE, "storage failure").into_response() } else { res }
        })
        .await
}

/// Settings from `.env` in the working folder: `NAME=value` lines. A variable already set in the
/// environment wins.
fn read_env_file() {
    let Ok(text) = std::fs::read_to_string(".env") else { return };
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        if let Some((k, v)) = line.split_once('=') {
            let (k, v) = (k.trim(), v.trim().trim_matches(|c| c == '"' || c == '\''));
            if !k.is_empty() && std::env::var_os(k).is_none() {
                // set before any other thread exists
                unsafe { std::env::set_var(k, v) };
            }
        }
    }
}

/// The database of this server: `DATABASE_URL` when set (Postgres), else SQLite in the data folder.
static DATABASE_LABEL: std::sync::OnceLock<String> = std::sync::OnceLock::new();

fn open_database(data: &std::path::Path) -> db::Db {
    let url = match std::env::var("DATABASE_URL") {
        Ok(u) if !u.trim().is_empty() => u.trim().to_string(),
        _ => format!("sqlite:{}", data.join("nuc.db").display()),
    };
    detail!("database: {}", db::masked(&url));
    let _ = DATABASE_LABEL.set(db::masked(&url));
    db::Db::open(&url).unwrap_or_else(|e| {
        eprintln!("database: cannot open {}: {e}", db::masked(&url));
        std::process::exit(1)
    })
}

/// Takes over the JSON files of the file-based server on the first start with an empty
/// database, then renames them to `*.json.imported`.
fn import_old_files(data: &std::path::Path, app: &App) -> Result<(), String> {
    if !app.players.ids().is_empty() || !app.accounts.is_empty() {
        return Ok(());
    }
    let file = |n: &str| data.join(n);
    if let Ok(b) = std::fs::read(file("sdk.json")) {
        println!("import: {} login names from sdk.json", app.sdk.import_json(&b)?);
    }
    if let Ok(b) = std::fs::read(file("accounts.json")) {
        println!("import: {} game accounts from accounts.json (passwords and tokens now hashed)", app.accounts.import_json(&b)?);
    }
    if let Ok(b) = std::fs::read(file("players.json")) {
        println!("import: {} saves from players.json", app.players.import_json(&b)?);
    }
    for n in ["sdk.json", "accounts.json", "players.json"] {
        if file(n).exists() {
            std::fs::rename(file(n), file(&format!("{n}.imported"))).map_err(|e| format!("{n}: {e}"))?;
        }
    }
    Ok(())
}

fn main() {
    // read before the runtime starts its threads
    read_env_file();
    let a = args();
    if a.admin.is_none() {
        term::init(&a.color, a.verbose);
        println!();
        for line in term::banner(term::look(), env!("CARGO_PKG_VERSION")) {
            println!("{line}");
        }
        println!();
    }
    if let Err(e) = store::check_player_schema() {
        eprintln!("storage layout does not match the save (this build must not run):\n{e}");
        std::process::exit(1);
    }
    std::fs::create_dir_all(&a.data).expect("data dir");
    // The database is opened, and closed again at the very end, outside the async runtime: the
    // Postgres client must not be made or dropped on a runtime thread.
    let database = open_database(&a.data);
    let open = || -> Result<App, String> {
        let sdk = sdk::Sdk::open(&database)?;
        Ok(App { accounts: accounts::Accounts::open(&database, sdk.clone())?, players: player::Players::open(&database)?, sdk })
    };
    let app_state = open().unwrap_or_else(|e| {
        eprintln!("database: {e}");
        std::process::exit(1)
    });
    if let Some(cmd) = &a.admin {
        if let Err(e) = admin::run(cmd, &database, &app_state.players, &app_state.accounts, &app_state.sdk) {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }
    match database.run(|c| c.lock()) {
        Ok(true) => {}
        Ok(false) => {
            eprintln!("database: another server is using it; one server per database");
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("database: {e}");
            std::process::exit(1);
        }
    }
    tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("runtime").block_on(serve(a, app_state));
    drop(database);
    println!("stopped");
}

async fn serve(a: Args, app_state: App) {
    if let Err(e) = import_old_files(&a.data, &app_state) {
        eprintln!("import: {e}\nNothing was renamed. Fix the file, delete the new database and start again.");
        std::process::exit(1);
    }
    player::set_unlocks(a.unlocks);
    detail!("progress unlocks at login: {}", if a.unlocks { "on (top level, maxed allies, story cleared)" } else { "off (earned by playing)" });
    *LOG.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(a.data.join("requests.log"))
            .expect("log file"),
    );

    let mut names = vec![cdn::DISCOVERY_HOST.to_string(), sdk::LOGIN_HOST.to_string(), sdk::PAYMENT_HOST.to_string()];
    names.extend(sdk::CONFIG_HOSTS.iter().map(|h| h.to_string()));
    let tls_cfg = tls::server_config(&a.tls, names).unwrap_or_else(|e| panic!("TLS setup: {e}"));

    let content = cdn::find_content(&a.content);
    match &content {
        Some(c) => detail!("content: {} ({}.json) in {}", c.asset_url, c.catalog_name, a.content.display()),
        None => println!("content: no catalog found under {}; the content update will fail", a.content.display()),
    }
    let content_row = match &content {
        Some(c) => (c.catalog_name.trim_start_matches("catalog_").to_string(), format!("bundle {}", c.asset_url.rsplit('/').next().unwrap_or(""))),
        None => ("missing".to_string(), a.content.display().to_string()),
    };
    let _ = cdn::CONTENT.set(content);

    tables::load(&a.tables);
    stage::load(&a.tables);
    shop::load(&a.tables);
    mail::set_file(a.mail.clone());
    codes::set_file(a.codes.clone());
    alchemy::load(&a.tables);
    house::load(&a.tables);
    dispatch::load(&a.tables);
    guild::load(&a.tables);
    growth::load(&a.tables);
    mission::load(&a.tables);
    event::load(&a.tables, &a.reruns);
    box_event::load(&a.tables);
    relics::load(&a.tables);
    roulette::load(&a.tables);
    scenario::load(&a.tables, &a.reruns);
    phasepack::load(&a.tables, &a.reruns);
    mkt::load(&a.tables, &a.reruns);
    chat::load(&a.tables);
    board::load(&a.tables);
    catch::load(&a.tables);
    vote::load(&a.tables);
    ninebox::load(&a.tables);
    quiz::load(&a.tables);
    fund::load(&a.tables);
    buildings::load(&a.tables);
    itemcoll::load(&a.tables);
    shooting::load(&a.tables);
    music::load(&a.tables);
    sokoban::load(&a.tables);
    explore::load(&a.tables);
    eightbits::load(&a.tables);
    rowing::load(&a.tables);
    makeitem::load(&a.tables);
    common::load(&a.tables);
    leaderboard::load(&a.tables);
    scenario_deed::load(&a.tables);
    change::load(&a.tables);
    items::load(&a.tables);
    vip::load(&a.tables);
    bonus::load(&a.tables);
    firstpay::load(&a.tables);
    pass::load(&a.tables);
    comeback::load(&a.tables);
    spending::load(&a.tables);
    social::load(&a.tables);
    collection::load(&a.tables);
    let _ = cdn::NEWS_FILE.set(a.news.clone());
    let _ = sdk::LOGIN_BG.set(a.login_bg.clone());
    sdk::PASSWORDS_REQUIRED.store(a.passwords_required, std::sync::atomic::Ordering::Relaxed);
    if a.overlay.join("bundle").is_dir() {
        detail!("overlay: serving patched files from {} ahead of the mirror", a.overlay.display());
    }
    let app = Router::new()
        // CDN (spec sections 1 to 3)
        .route("/", get(cdn::discovery))
        .route("/version/{file}", get(cdn::version))
        .route("/config/{file}", get(cdn::config))
        .route("/config_parts/{part}/{file}", get(cdn::config_part))
        .route("/news/{file}", get(cdn::news))
        // content files, served as they are from the mirror
        // patched files (tools/patch_tables.py) first, then the mirror unchanged (specs/bulletin.md)
        .nest_service(
            "/bundle",
            ServeDir::new(a.overlay.join("bundle"))
                .fallback(ServeDir::new(a.content.join("bundle")).fallback(get(unhandled))),
        )
        // account SDK (spec section 4.1)
        .route("/conf/config", get(sdk::config))
        .route("/api/checkLoginUrl", get(sdk::check_login_url))
        .route("/login", get(sdk::login_page))
        .route("/login/", get(sdk::login_page))
        .route("/login/continue", post(sdk::login_continue))
        .route("/login/done", get(sdk::handover_page))
        .route("/login/bg.jpg", get(sdk::login_bg))
        .route("/bind", get(sdk::bind_page))
        .route("/bind/", get(sdk::bind_page))
        .route("/bind/continue", post(sdk::bind_continue))
        .route("/api/getUserInfo", get(sdk::get_user_info))
        // login server (spec 4.3)
        .route("/ls/acc/new", post(accounts::acc_new))
        .route("/ls/acc/auth", post(accounts::acc_auth))
        .route("/ls/acc/binding", post(accounts::acc_binding))
        // game server (spec 4.4 to 4.6)
        .route("/gs/server_time", get(accounts::server_time))
        .route("/gs/login", post(accounts::game_login))
        .route("/gs/auth/refresh_token", get(accounts::refresh_token))
        // player data (specs/player_data.md)
        .route("/gs/game/loginres", get(player::login_res))
        .route("/gs/game/name", post(player::set_name))
        .route("/gs/game/nh_flag", post(player::set_newhand))
        .route("/gs/game/teaminfo", post(player::set_team))
        .route("/gs/game/pic", post(player::set_pic))
        .route("/gs/game/bonus", get(player::login_bonus))
        .route("/gs/game/bonus/resign", get(bonus::resign))
        .route("/gs/game/bonus/paylogin", post(firstpay::claim))
        .route("/gs/game/bonus/vcex", post(codes::redeem))
        .route("/gs/game/pt_ex", post(bonus::gem_exchange))
        // home screen calls (specs/new_player_flow.md section 3)
        .route("/gs/energy/common", get(player::energy_common))
        .route("/gs/energy/femdom", get(player::energy_femdom))
        .route("/gs/energy/getenergys", get(misc::getenergys))
        .route("/gs/game/item_num", post(misc::item_num))
        .route("/gs/game/expt", get(misc::expt))
        .route("/gs/game/bonus/trigger_item", post(misc::trigger_item))
        .route("/gs/game/bonus/hdc/{id}", get(mkt::hidden_code))
        .route("/gs/game/loginbg/{id}", put(misc::login_bg))
        .route("/gs/mall/store/item", post(shop::buy_item))
        .route("/gs/moneyflow/phasepack/info", post(phasepack::info))
        .route("/gs/moneyflow/phasepack/claim", post(phasepack::claim_one))
        .route("/gs/moneyflow/phasepack/claim_all", post(phasepack::claim_all))
        .route("/gs/moneyflow/phasepack/seen", post(phasepack::seen))
        .route("/gs/moneyflow/pushpaybag/new", post(social::push_packs))
        .route("/gs/mailbox/save/{version}", get(mail::mailbox))
        // shop, all free (specs/shop.md)
        .route("/gs/mall/store", get(shop::store).post(shop::buy))
        .route("/gs/mall/store/vip_renew", get(vip::renew))
        .route("/gs/mall/house", post(shop::buy_house))
        .route("/gs/mall/store/daily", get(shop::daily).post(shop::daily_buy))
        .route("/gs/mall/char_crystal", post(shop::fragments))
        .route("/gs/moneyflow/pt_get", post(shop::points))
        .route("/gs/moneyflow/exchange", post(shop::exchange))
        .route("/gs/moneyflow/payment/retry", post(payment::retry))
        .route("/gs/moneyflow/dmm/payment", post(payment::dmm_check))
        .route("/gs/moneyflow/dmm/payment/reward", post(payment::dmm_reward))
        .route("/gs/moneyflow/accumulate_cost/prize", post(spending::prize_claim))
        .route("/gs/mailbox/prizes", post(mail::claim))
        .route("/gs/mailbox/lucky_bag", post(mail::lucky_bag))
        // the player's own guild or the Local Guild (specs/guild.md)
        .route("/gs/guild/info", get(guild::info).post(guild::set_info))
        .route("/gs/guild/rand", get(guild::rand))
        .route("/gs/guild/apply", post(guild::apply))
        .route("/gs/guild/new", post(guild::new))
        .route("/gs/guild/member/leave", get(guild::leave))
        .route("/gs/guild/breakup", get(guild::breakup))
        .route("/gs/guild/prizes/{points}", get(guild::prizes))
        .route("/gs/guild/save", post(guild::save))
        .route("/gs/guild/permit", post(guild::permit))
        .route("/gs/guild/reject", post(guild::reject))
        .route("/gs/guild/member/remove", post(guild::remove))
        .route("/gs/guild/member/adjust", post(guild::adjust))
        .route("/gs/social/invite", get(social::invite_info).post(social::invite))
        .route("/gs/social/invite/prize/{row}", get(social::invite_prize))
        .route("/gs/social/invite/reset", put(social::invite_reset))
        .route("/gs/social/save/{version}", get(social::save))
        .route("/gs/social/friend/rand", get(social::rand))
        .route("/gs/social/friend/apply", post(social::apply))
        .route("/gs/social/friend/permit", post(social::permit))
        .route("/gs/social/friend/reject", post(social::reject))
        .route("/gs/social/friend/remove", post(social::remove))
        .route("/gs/social/friend/getpt", post(social::get_pt))
        .route("/gs/mall/char_crystal/exchange", post(shop::fragment_exchange))
        .route("/gs/game/info/basic", post(social::basic_info))
        .route("/gs/game/info/detail", post(social::detail_info))
        // the Cabin
        .route("/gs/house/", get(house::info))
        .route("/gs/house/room/layout", post(house::layout))
        .route("/gs/house/room/char", post(house::room_char))
        .route("/gs/house/room/unlock", post(house::room_unlock))
        .route("/gs/house/room/edit", get(house::room_edit))
        .route("/gs/house/favorite", post(house::favorite))
        .route("/gs/house/furniture/make", post(house::make))
        .route("/gs/house/furniture/unlock", post(house::unlock))
        .route("/gs/house/furniture/interact", post(house::furniture_interact))
        .route("/gs/house/pose/learn", post(house::learn))
        .route("/gs/house/pose/unlock", post(house::learn))
        .route("/gs/house/h", post(house::h))
        .route("/gs/house/interact", post(house::interact))
        .route("/gs/house/cloth/char", post(house::cloth))
        .route("/gs/house/lvreward", post(house::lv_reward))
        .route("/gs/house/mission", post(house::mission))
        // Exploration
        .route("/gs/dispatch/", post(dispatch::send))
        .route("/gs/dispatch/cancel/{idx}", get(dispatch::cancel).post(dispatch::cancel))
        .route("/gs/dispatch/reports", post(dispatch::report))
        // the Workshop
        .route("/gs/alchemy/", get(alchemy::info))
        .route("/gs/alchemy/mix", post(alchemy::mix))
        .route("/gs/alchemy/mix_update", post(alchemy::update))
        .route("/gs/alchemy/mix_cancel", post(alchemy::cancel))
        .route("/gs/alchemy/mix_rcv", post(alchemy::receive))
        .route("/gs/alchemy/mix_auto", post(alchemy::auto))
        .route("/gs/alchemy/order", post(alchemy::order))
        .route("/gs/alchemy/order_del", post(alchemy::delete_order))
        .route("/gs/mailbox/remove", post(mail::remove))
        .route("/gs/gacha", get(gacha::list).post(gacha::draw))
        .route("/gs/gacha/", get(gacha::list).post(gacha::draw))
        .route("/gs/gacha/inspiration", post(gacha::inspiration))
        .route("/gs/gacha/roulette", post(roulette::roulette))
        .route("/gs/gacha/scenario", post(scenario::draw))
        .route("/gs/item/scenario_card/rankup", post(scenario::rank_up))
        .route("/gs/item/scenario_card/flag", post(scenario::flag))
        .route("/gs/item/scenario_card/watch", post(scenario::watch))
        .route("/gs/gacha/blindbox", post(roulette::blindbox))
        .route("/gs/events", get(event::now_events))
        .route("/gs/mission/setvalue", post(mission::set_value))
        .route("/gs/mission/clear", post(mission::clear))
        .route("/gs/mission/scenario/clear", post(scenario_deed::clear))
        .route("/gs/mission/{kind}", get(player::missions))
        // stages and ascension (sections 4 and 5)
        .route("/gs/stage/", post(stage::start))
        .route("/gs/stage/ch_prize", post(stage::ch_prize))
        .route("/gs/event/exchange", post(event::exchange))
        .route("/gs/event/hexagon/save/{event}", get(comeback::save))
        .route("/gs/event/hexagon/unlock_point", post(comeback::unlock_point))
        .route("/gs/event/hexagon/update_point", post(comeback::update_point))
        .route("/gs/stage/multi_team_stage", get(event::multi_team_stage))
        .route("/gs/stage/multi_team_prize", post(relics::prize))
        .route("/gs/stage/reset_multi_team_stage", post(relics::reset))
        .route("/gs/game/multi_team_info", post(relics::set_team))
        .route("/gs/game/use_item", post(items::use_handler))
        .route("/gs/stage/tower/recs", get(event::tower_recs))
        .route("/gs/stage/point_event", get(event::point_event))
        .route("/gs/event/common/save", get(event::common_save))
        .route("/gs/event/common/homepage", post(common::homepage))
        .route("/gs/stage/box_event", get(box_event::info))
        .route("/gs/stage/box_event/prize", post(box_event::prize))
        .route("/gs/stage/vote_event", get(vote::vote_event))
        // the Rowing minigame of map event 109 (specs/rowing.md)
        .route("/gs/stage/kyotei_event/{event}", get(rowing::get))
        .route("/gs/stage/kyotei_event/daily", post(rowing::daily))
        .route("/gs/stage/kyotei_event/rowing_start", post(rowing::start))
        .route("/gs/stage/kyotei_event/rowing_end", post(rowing::end))
        // the Item making minigame of common event 65 (specs/makeitem.md)
        .route("/gs/event/makeitem/{event}", get(makeitem::get))
        .route("/gs/event/makeitem/start", post(makeitem::start))
        .route("/gs/event/makeitem/end", post(makeitem::end))
        .route("/gs/event/makeitem/total", post(makeitem::total))
        // event leaderboards and rank rewards (specs/leaderboard.md)
        .route("/gs/event/common/lb", post(leaderboard::board))
        .route("/gs/event/lb/info", post(leaderboard::info))
        .route("/gs/event/lb/reward", post(leaderboard::reward))
        .route("/gs/event/vote/all_score/{event}", get(vote::all_score))
        .route("/gs/event/vote/set_score", post(vote::set_score))
        .route("/gs/event/vote/set_pic", post(vote::set_pic))
        .route("/gs/stage/quiz_event", get(quiz::info))
        .route("/gs/stage/quiz_event/check/page", post(quiz::check_page))
        .route("/gs/stage/quiz_event/node", post(quiz::node))
        .route("/gs/stage/quiz_event/node/over", post(quiz::node_over))
        .route("/gs/stage/quiz_event/re_quiz", post(quiz::requiz))
        .route("/gs/event/itemcoll/save/{event}", get(itemcoll::save))
        .route("/gs/event/itemcoll/new", post(itemcoll::new))
        .route("/gs/event/itemcoll/prize", post(itemcoll::prize))
        .route("/gs/event/itemcoll/remove", post(itemcoll::remove))
        .route("/gs/event/fund/save", get(fund::fund_save))
        .route("/gs/event/fund/locrec", get(fund::locrec))
        .route("/gs/event/fund/sendteam", post(fund::send_team))
        .route("/gs/event/fund/callback", post(fund::callback))
        .route("/gs/event/fund/loclvup", post(fund::level_up))
        .route("/gs/event/fund/getlvmax", post(fund::max_reward))
        .route("/gs/event/fund/egg", post(fund::read_egg))
        .route("/gs/event/buildings/save/{event}", get(buildings::save))
        .route("/gs/event/buildings/lvup", post(buildings::level_up))
        .route("/gs/event/chatlist", post(chat::unlock))
        // special exchanges: nine-box, puzzles, card poke, vote rewards (specs/ninebox.md)
        .route("/gs/event/ninebox/exchange", post(ninebox::exchange))
        .route("/gs/event/ninebox/reward", post(ninebox::reward))
        .route("/gs/event/scenario_board/{event}", get(board::get))
        .route("/gs/event/scenario_board/unlock", post(board::unlock))
        .route("/gs/event/minigame/catch/start", post(catch::start))
        .route("/gs/event/minigame/catch/end", post(catch::end))
        .route("/gs/event/minigame/catch/{event}", get(catch::get))
        // the music (rhythm) event, 31 under common event 30 (specs/music.md)
        .route("/gs/event/music/save/{event}", get(music::save))
        .route("/gs/event/music/start", post(music::start))
        .route("/gs/event/music/end", post(music::end))
        .route("/gs/event/music/getreward", post(music::get_reward))
        .route("/gs/event/music/skillup", post(music::skill_up))
        // the DMMD Shooting minigame (specs/shooting.md)
        .route("/gs/event/minigame/shooting/{event}", get(shooting::get))
        .route("/gs/event/minigame/shooting/start", post(shooting::start))
        .route("/gs/event/minigame/shooting/end", post(shooting::end))
        .route("/gs/event/minigame/shooting/quick", post(shooting::quick))
        .route("/gs/event/minigame/sokoban/unlock", post(sokoban::unlock))
        .route("/gs/event/minigame/sokoban/start", post(sokoban::start))
        .route("/gs/event/minigame/sokoban/end", post(sokoban::end))
        .route("/gs/event/explore/position", post(explore::position))
        .route("/gs/event/explore/talk", post(explore::talk))
        .route("/gs/event/branch/unlock", post(explore::branch_unlock))
        .route("/gs/event/8bits/{event}", get(eightbits::rec))
        .route("/gs/event/8bits/layout", post(eightbits::layout))
        .route("/gs/event/8bits/anim_shown", post(eightbits::anim_shown))
        .route("/gs/stage/over", post(stage::over))
        .route("/gs/stage/daily", post(stage::daily_start))
        .route("/gs/stage/daily/over", post(stage::daily_over))
        .route("/gs/char/enhance", post(growth::enhance))
        .route("/gs/char/potential", post(growth::potential))
        .route("/gs/char/femdom", post(growth::femdom))
        .route("/gs/char/femdom_unlock", post(growth::femdom_unlock))
        .route("/gs/char/femdom_cg", post(growth::femdom_cg))
        .route("/gs/char/style", post(growth::style))
        .route("/gs/char/hotflag", post(growth::hot_flag))
        .route("/gs/game/homeed", post(growth::home_ed))
        .route("/gs/game/bg", post(growth::background))
        .route("/gs/game/bgm", post(growth::bgm))
        .route("/gs/game/intro", post(growth::intro))
        .route("/gs/game/namecard", post(growth::name_card))
        .route("/gs/char/rankup", post(stage::rank_up))
        .fallback(unhandled)
        .with_state(app_state)
        .layer(middleware::from_fn(storage_guard))
        .layer(middleware::from_fn(log_requests));

    // Default: this PC only. With --lan-http the server also answers other devices on the network
    // (a phone with the patched client), over HTTPS on --port and plain HTTP on the given port.
    // --host sets the address outright (0.0.0.0 inside a container).
    let ip = a.host.unwrap_or_else(|| if a.lan_http.is_some() { [0, 0, 0, 0].into() } else { [127, 0, 0, 1].into() });
    let addr = SocketAddr::from((ip, a.port));
    let l = term::look();
    let label = DATABASE_LABEL.get().cloned().unwrap_or_default();
    let (kind, place) = label.split_once(':').unwrap_or((label.as_str(), ""));
    println!("{}", term::row(l, "storage", kind, &[place.trim_start_matches("//")]));
    println!("{}", term::row(l, "content", &content_row.0, &[&content_row.1]));
    let reruns = event::rerun_count();
    let moved = format!("{reruns} on moved dates");
    let notes: Vec<&str> = if reruns > 0 { vec![moved.as_str()] } else { Vec::new() };
    println!("{}", term::row(l, "events", &format!("{} running", event::running(api::now()).len()), &notes));
    println!("{}", term::row(l, "unlocks", if a.unlocks { "on" } else { "off" }, &[if a.unlocks { "top level, maxed allies, story cleared" } else { "earned by playing" }]));
    println!("{}", term::row(l, "passwords", if a.passwords_required { "required" } else { "optional" }, &[if a.passwords_required { "every name needs one" } else { "a name is protected once one is set" }]));
    // Ctrl+C (or a container stop): take no new connections, let running requests finish.
    let handle = axum_server::Handle::new();
    tokio::spawn({
        let handle = handle.clone();
        async move {
            stop_signal().await;
            println!("stopping: finishing the requests in progress");
            handle.graceful_shutdown(Some(std::time::Duration::from_secs(10)));
        }
    });
    if let Some(p) = a.lan_http {
        let plain = SocketAddr::from((ip, p));
        println!("{}", term::row(l, "plain HTTP", &format!("http://{plain}"), &[]));
        let app = app.clone().layer(axum::Extension(cdn::Plain));
        let handle = handle.clone();
        tokio::spawn(async move {
            axum_server::bind(plain).handle(handle).serve(app.into_make_service_with_connect_info::<SocketAddr>()).await.expect("plain server");
        });
    }
    if !ip.is_loopback() {
        println!("{}", term::row(l, "network", "open", &["other devices can reach this server"]));
    }
    detail!("game server {}  login server {}", cdn::GAME_SERVER_URL, cdn::LOGIN_SERVER_URL);
    println!();
    println!("{}", term::ready(l, &format!("https://{addr}")));
    println!();
    axum_server::bind_rustls(addr, axum_server::tls_rustls::RustlsConfig::from_config(Arc::new(tls_cfg)))
        .handle(handle)
        .serve(app.into_make_service_with_connect_info::<SocketAddr>())
        .await
        .expect("server");
    // every change was written as it happened; nothing is left to flush
}

/// Resolves on Ctrl+C, or on a terminate signal where there is one.
async fn stop_signal() {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("signal");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
