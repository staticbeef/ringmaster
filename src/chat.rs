//! Scenario chats (specs/events.md section 14): the chat stories of an event's "Collect" screen
//! (`UI_ScenarioCollect`), each unlocked once for event items. Only the Chessboard event 143 has
//! them in 5.6.0. The items are kept full at login while such an event runs, as the shop's
//! currencies are, and an unlock takes them.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};

use crate::accounts::Accounts;
use crate::api::{decode, fail, ok};
use crate::pb::{activity, model};
use crate::player::{Player, Players, Reply, player_id};
use crate::tables::Rd;

/// One chat story: its id and the items it costs, (item, count).
pub struct Chat {
    pub id: u32,
    pub cost: Vec<(u32, u32)>,
}

/// event id -> its chats
static CHATS: OnceLock<BTreeMap<u32, Vec<Chat>>> = OnceLock::new();

fn chats() -> &'static BTreeMap<u32, Vec<Chat>> {
    CHATS.get_or_init(BTreeMap::new)
}

pub fn load(dir: &Path) {
    let c = match read(dir) {
        Ok(c) => {
            crate::detail!("scenario chats: {:?}", c.iter().map(|(e, l)| (*e, l.len())).collect::<Vec<_>>());
            c
        }
        Err(e) => {
            crate::detail!("scenario chats: not loaded ({e})");
            BTreeMap::new()
        }
    };
    let _ = CHATS.set(c);
}

/// ScenarioChatList_C (`GData.LoadChatListData`): i32 count, lists of u16 event, u16 background,
/// u16 event picture, u16 chat picture; then i32 count, chats of u16 event, u32 id, u32 title,
/// u8 character and 2 costs of u16 item, i32 count (23 bytes).
fn read(dir: &Path) -> Result<BTreeMap<u32, Vec<Chat>>, String> {
    let b = std::fs::read(dir.join("ScenarioChatList_C.bytes")).map_err(|e| format!("ScenarioChatList_C: {e}"))?;
    let mut r = Rd { b: &b, p: 0 };
    let mut out: BTreeMap<u32, Vec<Chat>> = BTreeMap::new();
    for _ in 0..r.i32()? {
        out.entry(r.u16()?.into()).or_default();
        r.take(6)?;
    }
    for _ in 0..r.i32()? {
        let event = r.u16()?.into();
        let id = r.u32()?;
        r.take(4 + 1)?;
        let mut cost = vec![];
        for _ in 0..2 {
            let (item, n) = (r.u16()?, r.i32()?);
            if item > 0 && n > 0 {
                cost.push((u32::from(item), n as u32));
            }
        }
        out.entry(event).or_default().push(Chat { id, cost });
    }
    Ok(out)
}

/// The items chats are paid with, for events running now: kept full at login.
pub fn cost_items() -> Vec<u32> {
    let running = crate::event::running(crate::api::now());
    chats()
        .iter()
        .filter(|(e, _)| running.contains(e))
        .flat_map(|(_, l)| l.iter().flat_map(|c| c.cost.iter().map(|&(i, _)| i)))
        .collect()
}

/// `EventSave.chat_list_recs` of the login save (`GFunction.SetChatListData`).
pub fn recs(p: &Player) -> Vec<activity::ScenarioChatListRec> {
    p.chat_unlocks.iter().map(|(&event_id, ids)| activity::ScenarioChatListRec { event_id, ids: ids.clone() }).collect()
}

/// `POST gs/event/chatlist`, `ScenarioChatListRequest{event_id, id}` ->
/// `ScenarioChatListResponse{event_id, id, items}` (`CustomProtocol.UnlockChatListStory`). The
/// client marks the chat unlocked (`GData.SetChatListUnlock`) and sets each item's count to the
/// one sent, so `items` carries the counts left after paying.
pub async fn unlock(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap, body: Bytes) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: activity::ScenarioChatListRequest = decode(&headers, &body)?;
    let res = players.with(id, |p| unlock_in(p, req.event_id, req.id))?;
    println!("event/chatlist: player {id} unlocks chat {} of event {}", req.id, req.event_id);
    Ok(ok(&res))
}

fn unlock_in(p: &mut Player, event: u32, chat: u32) -> Result<activity::ScenarioChatListResponse, axum::response::Response> {
    let c = chats()
        .get(&event)
        .and_then(|l| l.iter().find(|c| c.id == chat))
        .ok_or_else(|| fail(StatusCode::BAD_REQUEST, "no such chat"))?;
    if p.chat_unlocks.get(&event).is_some_and(|l| l.contains(&chat)) {
        return Err(fail(StatusCode::BAD_REQUEST, "chat already unlocked"));
    }
    if c.cost.iter().any(|&(item, n)| p.items.get(&item).copied().unwrap_or(0) < n) {
        return Err(fail(StatusCode::BAD_REQUEST, "not enough items"));
    }
    let mut items = vec![];
    for &(item, n) in &c.cost {
        let held = p.items.entry(item).or_default();
        *held -= n;
        items.push(model::Item { id: item, qty: *held, exp_unix: 0 });
    }
    p.chat_unlocks.entry(event).or_default().push(chat);
    Ok(activity::ScenarioChatListResponse { event_id: event, id: chat, items })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chat_is_paid_once() {
        let _ = CHATS.set(BTreeMap::from([(143, vec![Chat { id: 57, cost: vec![(50086, 50), (50087, 55)] }])]));
        let mut p = Player::default();
        p.items.insert(50086, 60);
        assert!(unlock_in(&mut p, 143, 57).is_err(), "50087 missing");
        p.items.insert(50087, 100);
        let r = unlock_in(&mut p, 143, 57).unwrap();
        assert_eq!(r.items, vec![model::Item { id: 50086, qty: 10, exp_unix: 0 }, model::Item { id: 50087, qty: 45, exp_unix: 0 }]);
        assert_eq!(recs(&p), vec![activity::ScenarioChatListRec { event_id: 143, ids: vec![57] }]);
        assert!(unlock_in(&mut p, 143, 57).is_err(), "twice");
        assert!(unlock_in(&mut p, 143, 58).is_err(), "unknown chat");
    }
}
