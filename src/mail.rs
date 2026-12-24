//! The mailbox (specs/mail.md): shop packs and the custom mail in `--mail` (default `mail.json`)
//! arrive here. Prizes that would overflow an item's stack are trimmed before the client sees
//! them, collected mail stays for the Old tab, and lucky bag prizes open a picker.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::HeaderMap;
use serde::{Deserialize, Serialize};

use crate::accounts::Accounts;
use crate::api::{self, decode, ok};
use crate::pb::{mailbox, model, save};
use crate::player::{Player, Players, Reply, player_id};

/// How long a mail stays, collected or not.
const MAIL_DAYS: i64 = 30;
/// The stack limit of an item whose Item_C max is 0 (`GData.GetItemMaxStack`).
const STACK: u64 = 99_999_999;
/// Prize kinds.
const ITEM: u32 = 4;
const BAG: u32 = 5;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StoredMail {
    pub sn: u64,
    pub subject: String,
    pub text: String,
    /// (kind, rarity, pra1, pra2); once collected, what was given
    pub prizes: Vec<(u32, u32, u32, u32)>,
    pub received: i64,
    /// when it was collected or read; 0 while it waits
    pub claimed: i64,
}

static FILE: OnceLock<PathBuf> = OnceLock::new();

/// Sets the custom mail file, read on every mailbox request.
pub fn set_file(path: PathBuf) {
    let _ = FILE.set(path);
}

pub fn send(p: &mut Player, subject: &str, text: &str, prizes: Vec<model::Prize>) {
    p.mail_sn += 1;
    p.mail_version += 1;
    p.mails.push(StoredMail {
        sn: p.mail_sn,
        subject: subject.into(),
        text: text.into(),
        prizes: prizes.iter().map(|z| (z.kind, z.rarity, z.pra1, z.pra2)).collect(),
        received: api::now(),
        claimed: 0,
    });
}

fn to_prize(t: &(u32, u32, u32, u32)) -> model::Prize {
    model::Prize { kind: t.0, rarity: t.1, pra1: t.2, pra2: t.3 }
}

fn from_prize(z: &model::Prize) -> (u32, u32, u32, u32) {
    (z.kind, z.rarity, z.pra1, z.pra2)
}

/// Mail subjects and texts are JSON with one string per language (`TTranslateStr`). Text that is
/// already such an object is sent as it is.
fn translated(s: &str) -> String {
    if s.starts_with('{') && serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(s).is_ok() {
        return s.into();
    }
    let v = serde_json::json!(s);
    format!(r#"{{"en":{v},"ja":{v},"ko":{v},"zhHans":{v},"zhHant":{v}}}"#)
}

pub fn stack(id: u32) -> u64 {
    crate::shop::get().and_then(|s| s.item_max.get(&id)).map_or(STACK, |&m| u64::from(m))
}

/// Cuts item prizes down to what still fits in the player's storage and drops the ones that do
/// not fit at all, since the client refuses to collect a mail holding a full item
/// (`GFunction.CheckCommItemCount`). An item CommonRewardChange lists passes whole, as the client
/// does not check it (`GData.HasRewardChange`): `Player::give` converts what does not fit. Other
/// prize kinds pass unchanged.
fn fit<'a>(p: &Player, prizes: impl IntoIterator<Item = &'a model::Prize>) -> Vec<model::Prize> {
    let mut added: BTreeMap<u32, u64> = BTreeMap::new();
    prizes
        .into_iter()
        .filter_map(|z| {
            if z.kind != ITEM || crate::change::has(z.kind, z.pra1, z.pra2) {
                return Some(z.clone());
            }
            let have = u64::from(p.items.get(&z.pra1).copied().unwrap_or(0)) + added.get(&z.pra1).copied().unwrap_or(0);
            let n = u64::from(z.pra2).min(stack(z.pra1).saturating_sub(have));
            if n == 0 {
                return None;
            }
            *added.entry(z.pra1).or_default() += n;
            Some(model::Prize { pra2: n as u32, ..z.clone() })
        })
        .collect()
}

/// What a lucky bag prize gives: everything for a type 1 bag; for the others one prize, the one
/// picked in the client when it is in the bag, else a random one (type 2 bags are random).
/// `None` for an unknown bag with no pick.
fn open_bag(bag: &model::Prize, pick: Option<&model::Prize>) -> Option<Vec<model::Prize>> {
    let times = bag.pra2.max(1);
    let table = crate::shop::get().and_then(|s| s.bags.get(&bag.pra1));
    match (table, pick) {
        (Some((1, v)), _) => Some(v.iter().map(|r| crate::shop::prize(r, times)).collect()),
        (Some((_, v)), pick) if !v.is_empty() => {
            let picked = pick.and_then(|z| v.iter().find(|r| r.kind == z.kind && r.pra1 == z.pra1));
            let r = picked.unwrap_or_else(|| &v[crate::gacha::roll(v.len() as u32) as usize]);
            Some(vec![crate::shop::prize(r, times)])
        }
        (_, Some(pick)) if pick.kind != 0 && pick.kind != BAG => Some(vec![pick.clone()]),
        _ => None,
    }
}

/// Collects mail `sn`: gives what fits and keeps the mail, marked collected, for the Old tab.
/// Returns what was given, or `None` if there is no such waiting mail or it holds a bag that
/// needs a pick.
fn collect(p: &mut Player, sn: u64, pick: Option<&model::Prize>) -> Option<Vec<model::Prize>> {
    let i = p.mails.iter().position(|m| m.sn == sn && m.claimed == 0)?;
    let mut prizes = vec![];
    for z in p.mails[i].prizes.iter().map(to_prize) {
        if z.kind == BAG {
            prizes.extend(open_bag(&z, pick)?);
        } else {
            prizes.push(z);
        }
    }
    let given = fit(p, &prizes);
    for z in &given {
        p.give(z);
    }
    let m = &mut p.mails[i];
    m.claimed = api::now().max(1);
    m.prizes = given.iter().map(from_prize).collect();
    p.mail_version += 1;
    Some(given)
}

// ---------------------------------------------------------------------------------------------
// Custom mail

#[derive(Deserialize, Default)]
#[serde(default)]
struct MailFile {
    mails: Vec<CustomMail>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CustomMail {
    /// sent once to each player; change it to send the mail again
    id: String,
    /// a string, or an object with one string per language
    subject: serde_json::Value,
    text: serde_json::Value,
    prizes: Vec<CustomPrize>,
}

/// A prize as written in mail.json and codes.json.
#[derive(Deserialize)]
pub struct CustomPrize {
    /// 1 or "coins", 2 or "gems", 3 or "character", 4 or "item", 5 or "bag"
    kind: serde_json::Value,
    #[serde(default)]
    id: u32,
    #[serde(default = "one")]
    count: u32,
    rarity: Option<u32>,
}

fn one() -> u32 {
    1
}

pub fn text_of(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => String::new(),
        v => v.to_string(),
    }
}

impl CustomPrize {
    pub fn prize(&self) -> Result<model::Prize, String> {
        let kind = match &self.kind {
            serde_json::Value::Number(n) => n.as_u64().unwrap_or(0) as u32,
            serde_json::Value::String(s) => match s.as_str() {
                "coins" => 1,
                "gems" => 2,
                "character" => 3,
                "item" => ITEM,
                "bag" => BAG,
                s => return Err(format!("unknown prize kind {s:?}")),
            },
            v => return Err(format!("unknown prize kind {v}")),
        };
        let item_rare = || crate::shop::get().and_then(|s| s.item_rare.get(&self.id)).copied();
        let (rarity, pra1) = match kind {
            1 => (5, 0),
            // free gems
            2 => (5, 1),
            3 => (3, self.id),
            ITEM => (item_rare().unwrap_or(3), self.id),
            BAG => (4, self.id),
            k => return Err(format!("unknown prize kind {k}")),
        };
        Ok(model::Prize { kind, rarity: self.rarity.unwrap_or(rarity), pra1, pra2: self.count })
    }
}

/// Sends the player every custom mail they have not had yet (bags in mails of their own).
fn deliver(p: &mut Player, file: &MailFile) {
    for m in &file.mails {
        if m.id.is_empty() || p.mail_got.contains(&m.id) {
            continue;
        }
        let prizes: Result<Vec<_>, _> = m.prizes.iter().map(CustomPrize::prize).collect();
        let prizes = match prizes {
            Ok(v) => v,
            Err(e) => {
                println!("mail {:?}: {e}; not sent", m.id);
                continue;
            }
        };
        send_split(p, &text_of(&m.subject), &text_of(&m.text), prizes);
        p.mail_got.push(m.id.clone());
    }
}

/// Sends `prizes` in one mail, except that each bag goes in a mail of its own (same subject and
/// text), since the client only looks at a mail's first prize to decide on the picker.
pub fn send_split(p: &mut Player, subject: &str, text: &str, prizes: Vec<model::Prize>) {
    let (bags, rest): (Vec<_>, Vec<_>) = prizes.into_iter().partition(|z| z.kind == BAG);
    if !rest.is_empty() || bags.is_empty() {
        send(p, subject, text, rest);
    }
    for b in bags {
        send(p, subject, text, vec![b]);
    }
}

fn read_file() -> Option<MailFile> {
    let path = FILE.get()?;
    let s = std::fs::read_to_string(path).ok()?;
    match serde_json::from_str(&s) {
        Ok(f) => Some(f),
        Err(e) => {
            println!("{}: {e}; no custom mail sent", path.display());
            None
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Handlers

/// `GET gs/mailbox/save/{version}` -> `MailBox`: delivers new custom mail, drops expired mail and
/// lists the rest, waiting ones with their prizes trimmed to what fits.
pub async fn mailbox(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    let file = read_file();
    let now = api::now();
    let res = players.with(id, |p| {
        if let Some(f) = &file {
            deliver(p, f);
        }
        let before = p.mails.len();
        p.mails.retain(|m| m.received + MAIL_DAYS * 86400 > now);
        if p.mails.len() != before {
            p.mail_version += 1;
        }
        let mails = p
            .mails
            .iter()
            .map(|m| {
                let stored: Vec<model::Prize> = m.prizes.iter().map(to_prize).collect();
                mailbox::Mail {
                    sn: m.sn,
                    subject: translated(&m.subject),
                    text: translated(&m.text),
                    prizes: if m.claimed == 0 { fit(p, &stored) } else { stored },
                    // seconds left, not a date
                    exp_secs: (m.received + MAIL_DAYS * 86400 - now).max(0) as u64,
                    rcv_unix: m.claimed,
                    ts: m.received,
                    ..Default::default()
                }
            })
            .collect();
        save::MailBox { id, version: p.mail_version + 1, mails }
    });
    Ok(ok(&res))
}

/// `POST gs/mailbox/prizes`, `GetMailPrizesRequest{sn}` -> `GetMailPrizesResponse`: collects
/// the named mails (Collect, Get All, and reading a mail without prizes).
pub async fn claim(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: mailbox::GetMailPrizesRequest = decode(&headers, &body)?;
    let res = players.with(id, |p| {
        let (mut sn, mut prizes) = (vec![], vec![]);
        for &s in &req.sn {
            if let Some(given) = collect(p, s, None) {
                sn.push(s);
                prizes.extend(given);
            }
        }
        mailbox::GetMailPrizesResponse { version: p.mail_version + 1, sn, prizes }
    });
    Ok(ok(&res))
}

/// `POST gs/mailbox/lucky_bag`, `GetMailLuckyBagRequest{sn, prize}` -> `GetMailLuckyBagResponse`:
/// collects a mail holding a lucky bag, giving the prize picked in the client's picker.
pub async fn lucky_bag(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: mailbox::GetMailLuckyBagRequest = decode(&headers, &body)?;
    let res = players.with(id, |p| {
        let prizes = collect(p, req.sn, req.prize.as_ref()).unwrap_or_default();
        let names: Vec<String> = prizes.iter().map(|z| format!("({}, {}, {})", z.kind, z.pra1, z.pra2)).collect();
        println!("lucky bag: mail {} gave {}", req.sn, names.join(" "));
        mailbox::GetMailLuckyBagResponse { version: p.mail_version + 1, sn: req.sn, prizes }
    });
    Ok(ok(&res))
}

/// `POST gs/mailbox/remove`, `RemoveMailsRequest{sn}` -> `RemoveMailsResponse`.
pub async fn remove(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: mailbox::RemoveMailsRequest = decode(&headers, &body)?;
    let res = players.with(id, |p| {
        let before = p.mails.len();
        p.mails.retain(|m| !req.sn.contains(&m.sn));
        if p.mails.len() != before {
            p.mail_version += 1;
        }
        mailbox::RemoveMailsResponse { version: p.mail_version + 1, sn: req.sn.clone() }
    });
    Ok(ok(&res))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: u32, n: u32) -> model::Prize {
        model::Prize { kind: ITEM, rarity: 3, pra1: id, pra2: n }
    }

    #[test]
    fn collecting_gives_and_keeps_the_mail() {
        let mut p = Player::default();
        send(&mut p, "a", "b", vec![model::Prize { kind: 1, rarity: 0, pra1: 0, pra2: 500 }]);
        assert_eq!((p.mails.len(), p.mails[0].sn, p.mail_version), (1, 1, 1));
        assert_eq!(collect(&mut p, 1, None).map(|v| v.len()), Some(1));
        assert_eq!(p.money, 500);
        assert!(p.mails[0].claimed > 0);
        // a second collect gives nothing
        assert!(collect(&mut p, 1, None).is_none());
        assert_eq!(p.money, 500);
    }

    #[test]
    fn full_items_are_trimmed() {
        let mut p = Player::default();
        p.items.insert(21001, 99_999_990);
        p.items.insert(21002, 99_999_999);
        let got = fit(&p, &[item(21001, 20), item(21001, 5), item(21002, 3), item(21003, 4)]);
        let got: Vec<_> = got.iter().map(|z| (z.pra1, z.pra2)).collect();
        assert_eq!(got, vec![(21001, 9), (21003, 4)]);
    }

    #[test]
    fn custom_mail_is_sent_once_with_bags_apart() {
        let f: MailFile = serde_json::from_str(
            r#"{"mails":[{"id":"w","subject":"Hi","text":"T","prizes":[
                {"kind":"item","id":21001,"count":5},{"kind":"bag","id":60239},{"kind":2,"count":300}]}]}"#,
        )
        .unwrap();
        let mut p = Player::default();
        deliver(&mut p, &f);
        deliver(&mut p, &f);
        assert_eq!(p.mails.len(), 2);
        assert_eq!(p.mails[0].prizes, vec![(4, 3, 21001, 5), (2, 5, 1, 300)]);
        assert_eq!(p.mails[1].prizes, vec![(5, 4, 60239, 1)]);
    }

    #[test]
    fn a_picked_bag_gives_the_pick() {
        let mut p = Player::default();
        send(&mut p, "a", "b", vec![model::Prize { kind: BAG, rarity: 4, pra1: 1, pra2: 1 }]);
        assert!(collect(&mut p, 1, None).is_none());
        let got = collect(&mut p, 1, Some(&item(21001, 7))).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(p.items.get(&21001), Some(&7));
    }

    #[test]
    fn language_objects_pass_through() {
        let o = r#"{"en":"a","ja":"b","ko":"c","zhHans":"d","zhHant":"e"}"#;
        assert_eq!(translated(o), o);
        assert!(translated("plain").contains(r#""ko":"plain""#));
    }
}
