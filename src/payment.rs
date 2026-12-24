//! Real-money purchase calls the free shop never needs (specs/payments.md): the pending purchase
//! retry (`CoreFacade.CheckPayment`, `ReExchangePoint`) and the DMM store build's payment check and
//! reward (`DMMNativeFacade.ReportPayment`, `DoPaymentRewardRequest`). Nothing is ever given here.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::HeaderMap;

use crate::accounts::Accounts;
use crate::api::{decode, ok};
use crate::pb::moneyflow;
use crate::player::{Player, Players, Reply, player_id};

/// Result the DMM calls give: never their success value ("0" for the check, "2" for the reward),
/// so the client shows it as a message and stops.
const OFFLINE: &str = "offline";
/// Result for a retry of a purchase the server never made.
const UNKNOWN: &str = "1004";

/// Whether `sn` is a transaction the free shop handed out (`moneyflow/exchange` replies
/// `local-N`, N the mail counter at that time).
fn known_transaction(p: &Player, sn: &str) -> bool {
    sn.strip_prefix("local-").and_then(|n| n.parse::<u64>().ok()).is_some_and(|n| n >= 1 && n <= p.mail_sn)
}

/// An `ExchangePointResponse` carrying the player's current gems and spending records.
fn current(p: &Player, result: &str, reason: &str) -> moneyflow::ExchangePointResponse {
    moneyflow::ExchangePointResponse {
        result: result.into(),
        reason: reason.into(),
        paid_point: p.gamept_paid,
        free_point: p.gamept_free,
        accumulate_cost: crate::spending::recs(p, crate::api::now()),
        retry: false,
        ..Default::default()
    }
}

fn retry_reply(p: &Player, sn: &str) -> moneyflow::ExchangePointResponse {
    if known_transaction(p, sn) {
        // already delivered by moneyflow/exchange: report success, give nothing again
        current(p, "0000", "")
    } else {
        current(p, UNKNOWN, "This purchase is not known to the local server.")
    }
}

/// `POST gs/moneyflow/payment/retry`, `PaymentRetry{transaction_sn, accname}` ->
/// `ExchangePointResponse`. Either way the client clears its pending purchase.
pub async fn retry(
    State(acc): State<Accounts>,
    State(players): State<Players>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: moneyflow::PaymentRetry = decode(&headers, &body)?;
    let res = players.with(id, |p| retry_reply(p, &req.transaction_sn));
    println!("payment/retry: {} -> {}", req.transaction_sn, res.result);
    Ok(ok(&res))
}

/// `POST gs/moneyflow/dmm/payment`, `DmmCheckPaymentRequest{item_id}` ->
/// `DmmCheckPaymentResponse{status, k}`. Never "0", so the client never opens the DMM store.
pub async fn dmm_check(State(acc): State<Accounts>, headers: HeaderMap, body: Bytes) -> Reply {
    player_id(&acc, &headers)?;
    let req: moneyflow::DmmCheckPaymentRequest = decode(&headers, &body)?;
    println!("dmm/payment: item {} refused (no DMM store offline)", req.item_id);
    Ok(ok(&dmm_check_reply()))
}

fn dmm_check_reply() -> moneyflow::DmmCheckPaymentResponse {
    moneyflow::DmmCheckPaymentResponse { status: OFFLINE.into(), k: String::new() }
}

/// `POST gs/moneyflow/dmm/payment/reward`, `DmmPaymentRewardRequest{payment_id, body, h}` ->
/// `ExchangePointResponse`. There are no DMM payments offline, so never "2" and nothing given.
pub async fn dmm_reward(
    State(acc): State<Accounts>,
    State(players): State<Players>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let id = player_id(&acc, &headers)?;
    let req: moneyflow::DmmPaymentRewardRequest = decode(&headers, &body)?;
    println!("dmm/payment/reward: payment {} refused (no DMM store offline)", req.payment_id);
    Ok(ok(&players.with(id, |p| current(p, OFFLINE, ""))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn player() -> Player {
        let mut p = Player::default();
        (p.mail_sn, p.gamept_paid, p.gamept_free) = (12, 500, 7000);
        p
    }

    #[test]
    fn retry_of_a_delivered_purchase_succeeds_and_gives_nothing() {
        let p = player();
        let r = retry_reply(&p, "local-12");
        assert_eq!((r.result.as_str(), r.paid_point, r.free_point, r.retry), ("0000", 500, 7000, false));
        assert_eq!(retry_reply(&p, "local-1").result, "0000");
    }

    #[test]
    fn retry_of_an_unknown_purchase_is_refused() {
        let p = player();
        for sn in ["local-13", "local-0", "local-x", "GPA.1234", ""] {
            let r = retry_reply(&p, sn);
            assert_eq!(r.result, UNKNOWN, "{sn}");
            assert!(!r.reason.is_empty() && !r.retry);
            assert_eq!((r.paid_point, r.free_point), (500, 7000));
        }
    }

    #[test]
    fn dmm_calls_never_report_success() {
        assert_ne!(dmm_check_reply().status, "0");
        let r = current(&player(), OFFLINE, "");
        assert_ne!(r.result, "2");
        assert_eq!((r.paid_point, r.free_point), (500, 7000));
    }
}
