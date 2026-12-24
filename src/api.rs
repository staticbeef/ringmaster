//! Framing for game and login server calls (specs/startup_and_login.md section 4.5).
//!
//! Bodies are raw protobuf, possibly gzip-compressed (`Content-Encoding: gzip`). Only HTTP 200 counts
//! as success; any other status makes the client show its error box with the body as text.

use std::io::Read;

use axum::body::Bytes;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use prost::Message;

/// A successful reply: status 200 with the encoded message.
pub fn ok<M: Message>(m: &M) -> Response {
    ([(header::CONTENT_TYPE, "application/x-protobuf")], m.encode_to_vec()).into_response()
}

/// A failed call. The client shows the status and the body text; 401, 403, 423, 426, 502 and 503
/// send it back to the title or stop it, so use those only on purpose.
pub fn fail(status: StatusCode, text: &str) -> Response {
    (status, text.to_string()).into_response()
}

/// Decodes the request body as `M`, unpacking gzip first when the client says it is compressed.
pub fn decode<M: Message + Default>(headers: &HeaderMap, body: &Bytes) -> Result<M, Response> {
    let gz = headers
        .get(header::CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("gzip"));
    let raw;
    let data: &[u8] = if gz {
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(&body[..])
            .read_to_end(&mut out)
            .map_err(|_| fail(StatusCode::BAD_REQUEST, "bad gzip body"))?;
        raw = out;
        &raw
    } else {
        body
    };
    M::decode(data).map_err(|_| fail(StatusCode::BAD_REQUEST, "bad request body"))
}

/// The game token from `Authorization: Bearer <token>`.
pub fn bearer(headers: &HeaderMap) -> Option<&str> {
    let v = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")).map(str::trim)
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).expect("random");
    b.iter().map(|x| format!("{x:02x}")).collect()
}
