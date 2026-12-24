//! Small calls (specs/social.md section 10): the energy list, item counts, the gem expiry
//! log, trigger stories and the login background (hidden codes: mkt.rs).

use axum::body::Bytes;
use axum::extract::State;
use axum::http::HeaderMap;

use crate::accounts::Accounts;
use crate::api::{decode, ok};
use crate::pb::{bonus, energy, model, save};
use crate::player::{Player, Players, Reply, empty, player_id};

/// The energies `CustomProtocol.AskEnergys` reads, in its order: 0 the common energy
/// (`GData.SetEnergyData`), 1 the Intimacy energy (`TPlayerData.nowFemdomPoint` and its time).
fn energys(p: &Player) -> energy::EnergyChecks {
    energy::EnergyChecks {
        energys: vec![
            energy::EnergyCheck { now_energy: p.now_energy, last_energy_rec: p.last_energy_rec },
            energy::EnergyCheck { now_energy: p.now_femdom, last_energy_rec: p.last_femdom_rec },
        ],
    }
}

/// `GET gs/energy/getenergys` -> `EnergyChecks`. Sent after a monthly pass is added
/// (`GData.AddSubscribeCard`).
pub async fn getenergys(State(acc): State<Accounts>, State(players): State<Players>, headers: HeaderMap) -> Reply {
    let id = player_id(&acc, &headers)?;
    Ok(ok(&players.with(id, |p| energys(p))))
}

/// The count of each asked item, as the save holds it.
fn item_nums(p: &Player, items: &[model::Item]) -> Vec<model::Item> {
    items
        .iter()
        .map(|i| model::Item { id: i.id, qty: p.items.get(&i.id).copied().unwrap_or(0), exp_unix: 0 })
        .collect()
}

/// `POST gs/game/item_num`, `GetItemNumRequest{items}` -> `GetItemNumResponse{items}`. Sent by the
/// Collection screen when an item is tapped (`UI_Collection.ClickedSubItem`).
pub async fn item_num(
    State(acc): State<Accounts>,
    State(players): State<Players>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: save::GetItemNumRequest = decode(&headers, &body)?;
    Ok(ok(&save::GetItemNumResponse { items: players.with(id, |p| item_nums(p, &req.items)) }))
}

/// `GET gs/game/expt` -> `ExpiredGamePt`: gem batches and when they expire, shown by the shop's
/// records button (`UI_CrsRecords`). Gems never expire on the local server, so both lists are empty.
pub async fn expt(State(acc): State<Accounts>, headers: HeaderMap) -> Reply {
    player_id(&acc, &headers)?;
    Ok(ok(&save::ExpiredGamePt::default()))
}

/// `POST gs/game/bonus/trigger_item`, `TriggerItemRequest{id}` -> `TriggerItemResponse{id}`: the
/// trigger stories reached (`GData.SendAndShowTriggerAvg`). The client queues the returned ids to
/// play (`GData.AddWaitShowTriggerAvg`). Every trigger story is owned from login
/// (`collection::trigger_items`), so the ids come back as they are.
pub async fn trigger_item(State(acc): State<Accounts>, headers: HeaderMap, body: Bytes) -> Reply {
    player_id(&acc, &headers)?;
    let req: bonus::TriggerItemRequest = decode(&headers, &body)?;
    Ok(ok(&bonus::TriggerItemResponse { id: req.id }))
}

/// `PUT gs/game/loginbg/{id}`, no body either way: the title screen background picked in
/// `UI_PopLogin`. The client keeps it itself (`TCommonData.loginBackgroundId`).
pub async fn login_bg(State(acc): State<Accounts>, headers: HeaderMap) -> Reply {
    player_id(&acc, &headers)?;
    Ok(empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn energys_list_common_then_intimacy() {
        let mut p = Player::default();
        (p.now_energy, p.last_energy_rec, p.now_femdom, p.last_femdom_rec) = (120, 10, 7, 20);
        let e = energys(&p).energys;
        assert_eq!((e[0].now_energy, e[0].last_energy_rec, e[1].now_energy, e[1].last_energy_rec), (120, 10, 7, 20));
    }

    #[test]
    fn item_counts_come_from_the_save() {
        let mut p = Player::default();
        p.items.insert(22001, 5);
        let asked = [model::Item { id: 22001, ..Default::default() }, model::Item { id: 9, ..Default::default() }];
        let got = item_nums(&p, &asked);
        assert_eq!(got.iter().map(|i| (i.id, i.qty)).collect::<Vec<_>>(), vec![(22001, 5), (9, 0)]);
    }
}
