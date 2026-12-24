//! Redeem codes (specs/social.md section 8, client `UI_Option.GetRewardCode`): the codes in
//! `--codes` (default `codes.json`), read on every request. A code's prizes go to the mailbox,
//! as the client's success text says; each player may use a code once.

use std::path::PathBuf;
use std::sync::OnceLock;

use axum::extract::State;
use axum::http::HeaderMap;
use serde::Deserialize;

use crate::accounts::Accounts;
use crate::api::{self, ok};
use crate::mail::CustomPrize;
use crate::pb::{model, vc};
use crate::player::{Player, Players, Reply, player_id};

/// `res_code` values. The client shows common string 500 + n for n, and 500 for -1.
const DONE: i64 = 0;
const ERROR: i64 = -1;
/// 501 "this virtual treasure code has expired"
const EXPIRED: i64 = 1;
/// 502 "this virtual treasure code is illegal"
const UNKNOWN: i64 = 2;
/// 504 "this virtual treasure code has already been redeemed"
const USED: i64 = 4;
/// 505 "the number of times this virtual treasure code being used has reached the upper limit"
const LIMIT: i64 = 5;

static FILE: OnceLock<PathBuf> = OnceLock::new();

/// Sets the codes file, read on every redeem request.
pub fn set_file(path: PathBuf) {
    let _ = FILE.set(path);
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CodesFile {
    codes: Vec<Code>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Code {
    /// matched without case and surrounding spaces
    code: String,
    prizes: Vec<CustomPrize>,
    /// "2026-12-15 15:00" (game-local time, UTC+8); empty for no start or no end
    start: String,
    end: String,
    /// uses over all players; 0 for no limit
    limit: u32,
    /// the mail's subject and text: strings or objects with one string per language
    subject: serde_json::Value,
    text: serde_json::Value,
}

impl Code {
    /// The form kept in the save: upper case, no surrounding spaces.
    fn key(&self) -> String {
        norm(&self.code)
    }
}

fn norm(s: &str) -> String {
    s.trim().to_ascii_uppercase()
}

/// Reads the codes file. `None` with no file (no codes), `Err` when it cannot be used.
fn read_file() -> Result<Option<CodesFile>, String> {
    let Some(path) = FILE.get() else { return Ok(None) };
    let Ok(s) = std::fs::read_to_string(path) else { return Ok(None) };
    serde_json::from_str(&s).map(Some).map_err(|e| format!("{}: {e}", path.display()))
}

/// Finds the code the player typed and checks it: the code, or the `res_code` to answer.
/// `others` is how many other players have used it.
fn check<'a>(file: &'a CodesFile, p: &Player, typed: &str, now: i64, others: u32) -> Result<&'a Code, i64> {
    let typed = norm(typed);
    let c = file.codes.iter().find(|c| !c.code.trim().is_empty() && c.key() == typed).ok_or(UNKNOWN)?;
    let date = |s: &str| if s.trim().is_empty() { Ok(None) } else { crate::event::parse_local(s).map(Some).ok_or(ERROR) };
    let (start, end) = match (date(&c.start), date(&c.end)) {
        (Ok(a), Ok(b)) => (a, b),
        _ => {
            println!("redeem code {:?}: bad start or end date (want \"2026-12-15 15:00\")", c.code);
            return Err(ERROR);
        }
    };
    if start.is_some_and(|t| now < t) {
        return Err(UNKNOWN);
    }
    if end.is_some_and(|t| now >= t) {
        return Err(EXPIRED);
    }
    let key = c.key();
    if p.codes_used.contains(&key) {
        return Err(USED);
    }
    if c.limit > 0 && others >= c.limit {
        return Err(LIMIT);
    }
    Ok(c)
}

/// Mails the code's prizes and marks it used. Returns the prizes, or `ERROR` for a bad prize.
fn apply(p: &mut Player, c: &Code) -> Result<Vec<model::Prize>, i64> {
    let prizes: Vec<model::Prize> = c.prizes.iter().map(CustomPrize::prize).collect::<Result<_, _>>().map_err(|e| {
        println!("redeem code {:?}: {e}", c.code);
        ERROR
    })?;
    let key = c.key();
    let subject = match crate::mail::text_of(&c.subject) {
        s if s.is_empty() => "Redeem code".to_string(),
        s => s,
    };
    let text = match crate::mail::text_of(&c.text) {
        s if s.is_empty() => format!("Your reward for the code {key}."),
        s => s,
    };
    crate::mail::send_split(p, &subject, &text, prizes.clone());
    p.codes_used.push(key);
    Ok(prizes)
}

/// `POST gs/game/bonus/vcex`, `VCExchangeRequest{code}` -> `VCExchangeResponse{res_code, prizes}`:
/// the redeem code box (Settings, Other tab, Redeem code). The client sends the text as typed. On
/// 0 it says the reward went to the mailbox and asks for the mailbox when Settings closes; it does
/// not read `prizes`.
pub async fn redeem(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: axum::body::Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: vc::VcExchangeRequest = api::decode(&headers, &body)?;
    let file = match read_file() {
        Ok(Some(f)) => f,
        Ok(None) => CodesFile::default(),
        Err(e) => {
            println!("game/bonus/vcex: {e}");
            return Ok(ok(&vc::VcExchangeResponse { res_code: ERROR, prizes: vec![] }));
        }
    };
    // other players' uses of a limited code, counted before the player's own save is taken
    let now = api::now();
    let typed = norm(&req.code);
    let others = file.codes.iter().find(|c| c.limit > 0 && c.key() == typed).map_or(0, |c| {
        let key = c.key();
        players.ids().into_iter().filter(|&o| o != id && players.peek(o, |q| q.codes_used.contains(&key)).unwrap_or(false)).count() as u32
    });
    let res = players.with(id, |p| {
        let c = check(&file, p, &req.code, now, others)?;
        apply(p, c)
    });
    let (res_code, prizes) = match res {
        Ok(prizes) => (DONE, prizes),
        Err(n) => (n, vec![]),
    };
    println!("game/bonus/vcex: code {:?} -> res_code {res_code}", req.code);
    Ok(ok(&vc::VcExchangeResponse { res_code, prizes }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(json: &str) -> CodesFile {
        serde_json::from_str(json).unwrap()
    }

    const FILE_TEXT: &str = r#"{"codes": [
        {"code": "LocalTest", "prizes": [{"kind": "gems", "count": 100}]},
        {"code": "LATER", "start": "2030-01-01 00:00", "prizes": []},
        {"code": "OLD", "end": "2020-01-01 00:00", "prizes": []},
        {"code": "FEW", "limit": 2, "prizes": [{"kind": "coins", "count": 5}, {"kind": "bag", "id": 60294}]},
        {"code": "BADDATE", "end": "soon", "prizes": []},
        {"code": "BADPRIZE", "prizes": [{"kind": "stars"}]}
    ]}"#;

    // 2026-12-18 12:00 UTC
    const NOW: i64 = 1_797_595_200;

    #[test]
    fn codes_are_checked() {
        let f = file(FILE_TEXT);
        let p = Player::default();
        let none = 0;
        assert_eq!(check(&f, &p, " localtest ", NOW, none).map(|c| c.key()), Ok("LOCALTEST".into()));
        assert_eq!(check(&f, &p, "NOPE", NOW, none).err(), Some(UNKNOWN));
        assert_eq!(check(&f, &p, "", NOW, none).err(), Some(UNKNOWN));
        assert_eq!(check(&f, &p, "later", NOW, none).err(), Some(UNKNOWN));
        assert_eq!(check(&f, &p, "old", NOW, none).err(), Some(EXPIRED));
        assert_eq!(check(&f, &p, "baddate", NOW, none).err(), Some(ERROR));
        assert!(check(&f, &p, "few", NOW, 1).is_ok());
        assert_eq!(check(&f, &p, "few", NOW, 2).err(), Some(LIMIT));
    }

    #[test]
    fn a_code_is_used_once_and_mailed() {
        let f = file(FILE_TEXT);
        let mut p = Player::default();
        let c = check(&f, &p, "LOCALTEST", NOW, 0).unwrap();
        let prizes = apply(&mut p, c).unwrap();
        assert_eq!(prizes, vec![model::Prize { kind: 2, rarity: 5, pra1: 1, pra2: 100 }]);
        assert_eq!(p.codes_used, vec!["LOCALTEST".to_string()]);
        assert_eq!(p.mails.len(), 1);
        assert_eq!(p.mails[0].prizes, vec![(2, 5, 1, 100)]);
        assert_eq!(p.mails[0].subject, "Redeem code");
        // nothing given until the mail is collected
        assert_eq!(p.gamept_free, 0);
        assert_eq!(check(&f, &p, "localtest", NOW, 0).err(), Some(USED));

        // a bag gets a mail of its own
        let c = check(&f, &p, "FEW", NOW, 0).unwrap();
        apply(&mut p, c).unwrap();
        assert_eq!(p.mails.len(), 3);
        assert_eq!(p.mails[2].prizes, vec![(5, 4, 60294, 1)]);

        // a bad prize sends nothing and does not use the code
        let c = check(&f, &p, "BADPRIZE", NOW, 0).unwrap();
        assert_eq!(apply(&mut p, c).err(), Some(ERROR));
        assert_eq!((p.mails.len(), p.codes_used.len()), (3, 2));
    }

    #[test]
    fn example_file_parses() {
        let f: CodesFile = serde_json::from_str(include_str!("../codes.example.json")).unwrap();
        assert!(!f.codes.is_empty());
        for c in &f.codes {
            assert!(c.prizes.iter().all(|z| z.prize().is_ok()), "{}", c.code);
            assert!(c.code.chars().any(|ch| !ch.is_ascii_digit()), "all-digit codes are refused by the client");
        }
    }
}
