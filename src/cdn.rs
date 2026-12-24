//! CDN side: discovery, version file, config pointer file and config parts
//! (specs/startup_and_login.md sections 1 to 3).

use axum::Json;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

/// Host name the client asks first; the device resolves it to us.
pub const DISCOVERY_HOST: &str = "cdn-aussetzen-bb.pinkcore.net";
/// Build number the client compares against (spec: build constants).
const BUILD_NUMBER: &str = "973877";
/// Edition and config tag fixed in the client (spec: build constants).
const EDITION: &str = "1101";
const CONFIG_TAG: &str = "v5.6.0-ca52cdb13855625e";
/// Name used for every config part this server serves.
const PART_NAME: &str = "local";

/// Where the content lives, found at start-up in the mirror folder (see `find_content`).
pub struct Content {
    /// path under the CDN root, like `bundle/<id>/<timestamp>`
    pub asset_url: String,
    /// catalog file name without `.json`
    pub catalog_name: String,
}

pub static CONTENT: std::sync::OnceLock<Option<Content>> = std::sync::OnceLock::new();

/// Looks for `bundle/<id>/<timestamp>/Android/<catalog>.json` under the content root and takes the
/// newest timestamp. The files themselves are served unchanged (spec section 3).
pub fn find_content(root: &std::path::Path) -> Option<Content> {
    let mut best: Option<(String, Content)> = None;
    for a in std::fs::read_dir(root.join("bundle")).ok()?.flatten() {
        for b in std::fs::read_dir(a.path()).ok()?.flatten() {
            let android = b.path().join("Android");
            let Ok(files) = std::fs::read_dir(&android) else { continue };
            for f in files.flatten() {
                let name = f.file_name().to_string_lossy().to_string();
                if !(name.starts_with("catalog") && name.ends_with(".json")) {
                    continue;
                }
                let stamp = b.file_name().to_string_lossy().to_string();
                if best.as_ref().is_some_and(|(s, _)| *s >= stamp) {
                    continue;
                }
                let content = Content {
                    asset_url: format!("bundle/{}/{}", a.file_name().to_string_lossy(), stamp),
                    catalog_name: name.trim_end_matches(".json").to_string(),
                };
                best = Some((stamp, content));
            }
        }
    }
    best.map(|(_, c)| c)
}

/// Marks a request that came in on the plain HTTP port (`--lan-http`, for a patched client on a
/// phone, which cannot trust our CA; specs/client_patch.md). Absolute URLs handed back to such a
/// client say `http://`.
#[derive(Clone, Copy)]
pub struct Plain;

/// `http` for a request from the plain port, else `https`.
pub fn scheme(parts: &Parts) -> &'static str {
    if parts.extensions.get::<Plain>().is_some() { "http" } else { "https" }
}

/// Our CDN base. The same host as discovery, so over HTTPS it also uses our CA certificate.
fn cdn_domain(scheme: &str) -> String {
    format!("{scheme}://{DISCOVERY_HOST}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_port_requests_get_http_urls() {
        let (mut parts, _) = axum::http::Request::new(()).into_parts();
        assert_eq!(cdn_domain(scheme(&parts)), format!("https://{DISCOVERY_HOST}"));
        parts.extensions.insert(Plain);
        assert_eq!(cdn_domain(scheme(&parts)), format!("http://{DISCOVERY_HOST}"));
    }
}

/// Game and login server bases. Must be https (the client refuses anything else) and end with "/":
/// the client appends paths like `login` or `game/loginres` directly. An IP address means the
/// client sends no server name, so it gets the pinned-key certificate (see tls.rs).
pub const GAME_SERVER_URL: &str = "https://127.0.0.1/gs/";
pub const LOGIN_SERVER_URL: &str = "https://127.0.0.1/ls/";

/// `GET /` on the discovery host.
pub async fn discovery(parts: Parts) -> Response {
    let host = parts.headers.get("host").and_then(|h| h.to_str().ok()).unwrap_or("");
    if host.split(':').next() != Some(DISCOVERY_HOST) {
        return StatusCode::NOT_FOUND.into_response();
    }
    Json(json!({ "cdn_domain": cdn_domain(scheme(&parts)) })).into_response()
}

/// `GET /version/bb-version-<edition>.json`
pub async fn version(Path(file): Path<String>) -> Response {
    if file != format!("bb-version-{EDITION}.json") {
        return StatusCode::NOT_FOUND.into_response();
    }
    Json(json!({
        "target_build_number": BUILD_NUMBER,
        "latest_build_number": BUILD_NUMBER,
        "executive_download_url": "",
        "ls_url": "",
    }))
    .into_response()
}

/// `GET /config/<file>`: the log switch and the pointer file.
pub async fn config(Path(file): Path<String>) -> Response {
    if file == "switch.json" {
        return Json(json!({})).into_response();
    }
    if file == format!("bb-config-{EDITION}-{CONFIG_TAG}.json") {
        return Json(json!({
            "server": PART_NAME, "bundle": PART_NAME, "news": PART_NAME, "settings": PART_NAME,
        }))
        .into_response();
    }
    StatusCode::NOT_FOUND.into_response()
}

/// `GET /config_parts/<part>/<name>.json`
pub async fn config_part(Path((part, file)): Path<(String, String)>) -> Response {
    if file != format!("{PART_NAME}.json") {
        return StatusCode::NOT_FOUND.into_response();
    }
    let body: Value = match part.as_str() {
        "server" => json!({
            "game_server_url": GAME_SERVER_URL,
            "login_server_url": LOGIN_SERVER_URL,
            "psdk_host": "",
            "psdk_app_id": "",
            "psdk_public_key": "",
        }),
        // Meaning of these values is not known yet; requests that follow from them are logged.
        // asset_url is a path under cdn_domain, no slashes at either end (spec section 3)
        "bundle" => match CONTENT.get().and_then(Option::as_ref) {
            Some(c) => json!({ "asset_url": c.asset_url, "catalog_name": c.catalog_name }),
            None => json!({ "asset_url": "bundle/none/none", "catalog_name": "catalog" }),
        },
        // relative: the client puts its news domain (the CDN domain and "/") in front (specs/bulletin.md)
        "news" => json!({ "news_url": NEWS_URL }),
        "settings" => json!({ "send_log": "0", "test_flag": "0", "adjust_flag": "0" }),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    Json(body).into_response()
}

/// Path of the news file under the CDN domain, as the official config gives it.
const NEWS_URL: &str = "news/bb-news-11.json";
/// The local news file (`--news`), read on every request so edits show after a game restart.
pub static NEWS_FILE: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// `GET /news/<file>`: the Bulletin Board's News tab (specs/bulletin.md section 2).
pub async fn news(Path(file): Path<String>) -> Response {
    if !file.ends_with(".json") {
        return StatusCode::NOT_FOUND.into_response();
    }
    let path = NEWS_FILE.get();
    let body = match path.map(std::fs::read_to_string) {
        Some(Ok(text)) => match check_news(&text) {
            Ok(v) => v,
            Err(e) => {
                println!("news: {} is not usable ({e}); serving the default", path.unwrap().display());
                default_news()
            }
        },
        _ => default_news(),
    };
    Json(body).into_response()
}

/// The client indexes the language groups and the title styles, so a bad file could break it.
fn check_news(text: &str) -> Result<Value, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let list = v["list"].as_array().filter(|l| !l.is_empty()).ok_or("\"list\" needs at least one group")?;
    if v["number"].as_str().is_none_or(str::is_empty) {
        return Err("\"number\" must be a non-empty string".into());
    }
    for g in list {
        for n in g["news"].as_array().ok_or("every group needs a \"news\" list")? {
            if !n["Type"].is_i64() || !n["Title"].is_string() || !n["Info"].is_string() || !n["Time"].is_string() {
                return Err("every notice needs Time, Type, Title and Info".into());
            }
        }
    }
    Ok(v)
}

fn default_news() -> Value {
    json!({
        "version": "5.6.0",
        "number": "1",
        "list": [{
            "language": 0,
            "officialURL": "",
            "updateURL": "",
            "news": [{
                "Time": "",
                "Type": 0,
                "Title": "Local server",
                "Info": "Edit news.json beside the server to change these notices.",
            }],
        }],
    })
}
