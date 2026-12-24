//! What the user types in: the server's address, ports and key, and the one-line "server code"
//! that carries all of them (printed by `tools/serve.py --network`).
//!
//! Code layout: `RM1-` then URL-safe base64 without padding of
//! plain port (2 bytes, big endian), TLS port (2), the key (270 bytes), the address or name
//! (UTF-8), and the first 4 bytes of the SHA-256 of everything before them.

use std::net::{IpAddr, ToSocketAddrs};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use sha2::{Digest, Sha256};

const PREFIX: &str = "RM1-";
const PIN_BYTES: usize = 270;

/// The four things a server code holds, as typed text.
#[derive(Clone, Debug, PartialEq)]
pub struct Fields {
    pub host: String,
    pub http: String,
    pub https: String,
    pub pin: String,
}

/// The key as 540 upper-case hex characters, whatever spaces and line breaks came with it.
pub fn pin(text: &str) -> Result<String, String> {
    let p: String = text.split_whitespace().collect::<String>().to_uppercase();
    if p.is_empty() {
        return Err("the server key is missing".into());
    }
    if p.len() != PIN_BYTES * 2 || !p.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("the server key must be 540 letters and digits (0-9, A-F); this has {}", p.len()));
    }
    Ok(p)
}

/// How many characters of a key have been typed (for the counter on the form).
pub fn pin_len(text: &str) -> usize {
    text.split_whitespace().map(str::len).sum()
}

pub fn port(text: &str, what: &str) -> Result<u16, String> {
    match text.trim().parse::<u16>() {
        Ok(p) if p > 0 => Ok(p),
        _ => Err(format!("the {what} must be a number from 1 to 65535")),
    }
}

/// The IPv4 address of a server given by address or by name. A name is looked up now; the game
/// itself never looks names up.
pub fn address(host: &str) -> Result<String, String> {
    let host = host.trim();
    if host.is_empty() {
        return Err("the server address is missing".into());
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => Ok(v4.to_string()),
            IpAddr::V6(_) => Err("the game needs an IPv4 address (like 192.168.1.50)".into()),
        };
    }
    if host.contains(['/', ':', ' ']) {
        return Err("give only the address or name, without http:// or a port".into());
    }
    (host, 0)
        .to_socket_addrs()
        .ok()
        .and_then(|mut found| found.find(|a| a.is_ipv4()))
        .map(|a| a.ip().to_string())
        .ok_or_else(|| format!("cannot find an address for \"{host}\""))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

pub fn encode(host: &str, http: u16, https: u16, pin_hex: &str) -> Result<String, String> {
    let p = pin(pin_hex)?;
    let mut body = [http.to_be_bytes(), https.to_be_bytes()].concat();
    body.extend((0..PIN_BYTES).map(|i| u8::from_str_radix(&p[i * 2..i * 2 + 2], 16).expect("checked hex")));
    body.extend_from_slice(host.trim().as_bytes());
    let sum = Sha256::digest(&body);
    body.extend_from_slice(&sum[..4]);
    Ok(format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(body)))
}

pub fn decode(code: &str) -> Result<Fields, String> {
    let bad = || "this is not a complete server code: copy the whole line that starts with RM1-".to_string();
    let text: String = code.split_whitespace().collect();
    let body = URL_SAFE_NO_PAD.decode(text.strip_prefix(PREFIX).ok_or_else(bad)?).map_err(|_| bad())?;
    if body.len() < 4 + PIN_BYTES + 1 + 4 {
        return Err(bad());
    }
    let (data, sum) = body.split_at(body.len() - 4);
    if Sha256::digest(data)[..4] != *sum {
        return Err(bad());
    }
    let host = std::str::from_utf8(&data[4 + PIN_BYTES..]).map_err(|_| bad())?.to_string();
    Ok(Fields {
        host,
        http: u16::from_be_bytes([data[0], data[1]]).to_string(),
        https: u16::from_be_bytes([data[2], data[3]]).to_string(),
        pin: hex(&data[4..4 + PIN_BYTES]),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_round_trips() {
        let key = "3082010A".repeat(67) + "0203";
        let code = encode(" 192.168.1.50 ", 8080, 8443, &key.to_lowercase()).unwrap();
        assert!(code.starts_with("RM1-"));
        let f = decode(&format!("  {}\n{} ", &code[..40], &code[40..])).unwrap();
        assert_eq!(f, Fields { host: "192.168.1.50".into(), http: "8080".into(), https: "8443".into(), pin: key });
    }

    #[test]
    fn a_cut_or_changed_code_is_refused() {
        let code = encode("example.test", 1, 65535, &"AB".repeat(270)).unwrap();
        assert!(decode(&code[..code.len() - 3]).is_err());
        let mut changed = code.clone().into_bytes();
        changed[20] = if changed[20] == b'A' { b'B' } else { b'A' };
        assert!(decode(std::str::from_utf8(&changed).unwrap()).is_err());
        assert!(decode("hello").is_err());
        assert!(decode("").is_err());
    }

    #[test]
    fn typed_values_are_checked() {
        assert_eq!(pin(&format!("ab cd\n{}", "0".repeat(536))).unwrap().len(), 540);
        assert!(pin("ABCD").is_err());
        assert!(pin(&"G".repeat(540)).is_err());
        assert_eq!(pin_len("ab cd\nef"), 6);
        assert_eq!(port(" 8080 ", "plain port"), Ok(8080));
        assert!(port("0", "plain port").is_err());
        assert!(port("70000", "plain port").is_err());
        assert_eq!(address("10.1.2.3"), Ok("10.1.2.3".into()));
        assert_eq!(address("localhost"), Ok("127.0.0.1".into()));
        assert!(address("::1").is_err());
        assert!(address("http://10.1.2.3").is_err());
        assert!(address("").is_err());
    }
}
