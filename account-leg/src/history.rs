//! The wallet account's history, for display: what an endpoint's account
//! index lists, put into rows a person can read.
//!
//! Two lists come from the index. The account's own transactions carry the
//! fee coin: its transfers in and out, and the fee of everything the account
//! sent. The token's transfer list carries the token amounts, whoever sent
//! the transaction. A token row and an own transaction with the same id are
//! one event: the token amount with the fee we paid for it.

use crate::http::HistoryPages;
use serde_json::Value;

/// What a row is. The swap kinds are read off the contract call the account
/// made; a token arriving from the swap contract by someone else's call is
/// `SwapIn`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Received,
    Sent,
    SwapLock,
    SwapClaim,
    SwapRefund,
    SwapIn,
    /// The allowance that lets the swap contract take the tokens of a lock.
    Approve,
    /// Any other transaction the account paid for.
    Call,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Received => "received",
            Kind::Sent => "sent",
            Kind::SwapLock => "swap_lock",
            Kind::SwapClaim => "swap_claim",
            Kind::SwapRefund => "swap_refund",
            Kind::SwapIn => "swap_in",
            Kind::Approve => "approve",
            Kind::Call => "call",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub txid: String,
    pub time_secs: u64,
    pub kind: Kind,
    /// True: the amount is in the fee coin (TRON: sun). False: token units.
    pub native: bool,
    /// Zero for a row that moved nothing (an allowance, a failed call).
    pub amount: u128,
    /// True when the amount came in.
    pub incoming: bool,
    /// The other side, as 20 address bytes: who paid, who was paid, or the
    /// contract that was called.
    pub counterparty: Option<[u8; 20]>,
    /// What the account paid for the transaction, when it sent it.
    pub fee_native: Option<u64>,
    /// In an irreversible block.
    pub confirmed: bool,
    /// The chain executed it and it failed; the fee was still paid.
    pub failed: bool,
}

/// The contract calls a row can be named after.
pub struct Selectors {
    pub lock: [u8; 4],
    pub claim: [u8; 4],
    pub refund: [u8; 4],
    pub approve: [u8; 4],
    pub transfer: [u8; 4],
}

fn hex20(v: &Value) -> Option<[u8; 20]> {
    let raw = hex::decode(v.as_str()?).ok()?;
    let tail = match raw.len() {
        21 => &raw[1..],
        20 => &raw[..],
        _ => return None,
    };
    tail.try_into().ok()
}

fn b58_20(v: &Value) -> Option<[u8; 20]> {
    crate::tvm::addr20_from_base58(v.as_str()?).ok()
}

/// One of the account's own transactions, as far as a row needs it.
struct Own {
    txid: String,
    ms: u64,
    fee: Option<u64>,
    failed: bool,
    transfer: Option<(u128, bool, [u8; 20])>,
    called: Option<[u8; 20]>,
    selector: Option<[u8; 4]>,
    /// The call's arguments, 32 bytes each.
    args: Vec<[u8; 32]>,
}

impl Own {
    fn arg_amount(&self, i: usize) -> Option<u128> {
        let w = self.args.get(i)?;
        w[..16]
            .iter()
            .all(|b| *b == 0)
            .then(|| u128::from_be_bytes(w[16..].try_into().expect("16 bytes")))
    }
    fn arg_addr(&self, i: usize) -> Option<[u8; 20]> {
        self.args.get(i)?[12..].try_into().ok()
    }
}

fn own(tx: &Value, me: [u8; 20]) -> Option<Own> {
    let txid = tx["txID"].as_str()?.to_string();
    let ms = tx["block_timestamp"].as_u64()?;
    let ret = &tx["ret"][0];
    let call = &tx["raw_data"]["contract"][0];
    let value = &call["parameter"]["value"];
    let sender = hex20(&value["owner_address"]);
    let ours = sender == Some(me);
    // The receipt's total; the two parts are a floor for an index that
    // leaves the total out.
    let fee = ret["fee"]
        .as_u64()
        .unwrap_or(0)
        .max(tx["net_fee"].as_u64().unwrap_or(0) + tx["energy_fee"].as_u64().unwrap_or(0));
    let failed = ret["contractRet"].as_str().is_some_and(|r| r != "SUCCESS");
    let mut out = Own {
        txid,
        ms,
        fee: ours.then_some(fee),
        failed,
        transfer: None,
        called: None,
        selector: None,
        args: Vec::new(),
    };
    match call["type"].as_str() {
        Some("TransferContract") => {
            let to = hex20(&value["to_address"])?;
            let amount = u128::from(value["amount"].as_u64()?);
            out.transfer = Some(if ours {
                (amount, false, to)
            } else {
                (amount, true, sender?)
            });
        }
        Some("TriggerSmartContract") => {
            out.called = hex20(&value["contract_address"]);
            let data = value["data"]
                .as_str()
                .and_then(|d| hex::decode(d).ok())
                .unwrap_or_default();
            if data.len() >= 4 {
                out.selector = data[..4].try_into().ok();
                out.args = data[4..].as_chunks::<32>().0.to_vec();
            }
        }
        _ => {}
    }
    Some(out)
}

/// Rows, newest first, at most `limit`.
///
/// Each list is the newest `limit` entries of its kind, so the two reach back
/// to different times. Rows older than where a full list ends are dropped:
/// there the other list would be telling half of an event.
///
/// A token movement the account made itself is also read off its own call,
/// so it is listed with its amount even where the index has no transfer
/// list for the token (or has not caught up).
pub fn rows(
    me: [u8; 20],
    token: [u8; 20],
    htlc: [u8; 20],
    sel: &Selectors,
    pages: &HistoryPages,
    limit: usize,
) -> Vec<Row> {
    let token_contract = token;
    let owns: Vec<Own> = pages.native.iter().filter_map(|t| own(t, me)).collect();
    // What a call of ours moved, by its own arguments: (amount, incoming,
    // the other side). The swap contract pays the receiver of a claim and
    // the funder of a refund, whoever sends the call.
    let moved = |o: &Own, kind: Kind| -> Option<(u128, bool, [u8; 20])> {
        if o.failed || o.fee.is_none() {
            return None;
        }
        match kind {
            Kind::SwapLock => Some((o.arg_amount(2)?, false, htlc)),
            Kind::SwapClaim if o.arg_addr(2)? == me => Some((o.arg_amount(3)?, true, htlc)),
            Kind::SwapRefund if o.arg_addr(1)? == me => Some((o.arg_amount(3)?, true, htlc)),
            Kind::Call if o.called == Some(token_contract) && o.selector == Some(sel.transfer) => {
                Some((o.arg_amount(1)?, false, o.arg_addr(0)?))
            }
            _ => None,
        }
    };
    let confirmed = |ms: u64| pages.solid_ms > 0 && ms <= pages.solid_ms;
    let named = |o: &Own| match o.selector {
        Some(s) if o.called == Some(htlc) && s == sel.lock => Kind::SwapLock,
        Some(s) if o.called == Some(htlc) && s == sel.claim => Kind::SwapClaim,
        Some(s) if o.called == Some(htlc) && s == sel.refund => Kind::SwapRefund,
        Some(s) if s == sel.approve => Kind::Approve,
        _ => Kind::Call,
    };

    let mut out = Vec::new();
    let mut told = std::collections::HashSet::new();
    let mut token_floor = 0u64;
    for t in &pages.token {
        let (Some(txid), Some(ms)) = (t["transaction_id"].as_str(), t["block_timestamp"].as_u64())
        else {
            continue;
        };
        if pages.token.len() >= limit {
            token_floor = if token_floor == 0 {
                ms
            } else {
                token_floor.min(ms)
            };
        }
        let (Some(from), Some(to)) = (b58_20(&t["from"]), b58_20(&t["to"])) else {
            continue;
        };
        let Some(amount) = t["value"].as_str().and_then(|v| v.parse::<u128>().ok()) else {
            continue;
        };
        if from != me && to != me {
            continue;
        }
        let incoming = to == me && from != me;
        let by_us = owns.iter().find(|o| o.txid == txid);
        let kind = match by_us.map(&named) {
            Some(k @ (Kind::SwapLock | Kind::SwapClaim | Kind::SwapRefund)) => k,
            _ if incoming && from == htlc => Kind::SwapIn,
            _ if incoming => Kind::Received,
            _ => Kind::Sent,
        };
        told.insert(txid.to_string());
        out.push(Row {
            txid: txid.to_string(),
            time_secs: ms / 1000,
            kind,
            native: false,
            amount,
            incoming,
            counterparty: Some(if incoming { from } else { to }),
            fee_native: by_us.and_then(|o| o.fee),
            confirmed: confirmed(ms),
            failed: false,
        });
    }
    let native_floor = if pages.native.len() >= limit {
        owns.iter().map(|o| o.ms).min().unwrap_or(0)
    } else {
        0
    };
    for o in &owns {
        if told.contains(&o.txid) {
            continue;
        }
        let (kind, amount, incoming, counterparty) = match o.transfer {
            Some((amount, true, from)) => (Kind::Received, amount, true, Some(from)),
            Some((amount, false, to)) => (Kind::Sent, amount, false, Some(to)),
            None if o.fee.is_none() => continue,
            None => {
                let kind = named(o);
                match moved(o, kind) {
                    Some((amount, incoming, other)) => (
                        if kind == Kind::Call { Kind::Sent } else { kind },
                        amount,
                        incoming,
                        Some(other),
                    ),
                    None => (kind, 0, false, o.called),
                }
            }
        };
        out.push(Row {
            txid: o.txid.clone(),
            time_secs: o.ms / 1000,
            kind,
            native: o.transfer.is_some(),
            // A failed transfer moved nothing.
            amount: if o.failed { 0 } else { amount },
            incoming,
            counterparty,
            fee_native: o.fee,
            confirmed: confirmed(o.ms),
            failed: o.failed,
        });
    }
    let floor = token_floor.max(native_floor) / 1000;
    out.retain(|r| r.time_secs >= floor);
    out.sort_by(|a, b| b.time_secs.cmp(&a.time_secs).then(a.txid.cmp(&b.txid)));
    out.truncate(limit);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ME: [u8; 20] = [0x11; 20];
    const OTHER: [u8; 20] = [0x22; 20];
    const HTLC: [u8; 20] = [0x33; 20];
    const TOKEN: [u8; 20] = [0x44; 20];

    fn sel() -> Selectors {
        Selectors {
            lock: [0xa4, 0x6c, 0x73, 0x11],
            claim: [0x9d, 0xab, 0xa8, 0x85],
            refund: [0x32, 0x57, 0xef, 0x4a],
            approve: [0x09, 0x5e, 0xa7, 0xb3],
            transfer: [0xa9, 0x05, 0x9c, 0xbb],
        }
    }
    fn h(a: [u8; 20]) -> String {
        format!("41{}", hex::encode(a))
    }
    fn b(a: [u8; 20]) -> String {
        crate::tvm::base58_from_addr20(a)
    }
    fn call(txid: &str, ms: u64, to: [u8; 20], selector: &str, fee: u64, ret: &str) -> Value {
        json!({
            "txID": txid, "block_timestamp": ms,
            "ret": [{ "contractRet": ret, "fee": fee }],
            "raw_data": { "contract": [{ "type": "TriggerSmartContract", "parameter": { "value": {
                "owner_address": h(ME), "contract_address": h(to),
                "data": format!("{selector}{}", "00".repeat(64)),
            }}}]},
        })
    }
    fn pay(txid: &str, ms: u64, from: [u8; 20], to: [u8; 20], sun: u64, fee: u64) -> Value {
        json!({
            "txID": txid, "block_timestamp": ms,
            "ret": [{ "contractRet": "SUCCESS", "fee": fee }],
            "raw_data": { "contract": [{ "type": "TransferContract", "parameter": { "value": {
                "owner_address": h(from), "to_address": h(to), "amount": sun,
            }}}]},
        })
    }
    fn token(txid: &str, ms: u64, from: [u8; 20], to: [u8; 20], units: &str) -> Value {
        json!({ "transaction_id": txid, "block_timestamp": ms,
                "from": b(from), "to": b(to), "value": units })
    }

    #[test]
    fn a_swap_reads_as_its_steps_with_the_fee_of_each() {
        let pages = HistoryPages {
            native: vec![
                call("claim", 9_000, HTLC, "9daba885", 7_700_000, "SUCCESS"),
                call("lock", 5_000, HTLC, "a46c7311", 13_000_000, "SUCCESS"),
                call("approve", 4_000, TOKEN, "095ea7b3", 2_300_000, "SUCCESS"),
                pay("trx-in", 3_000, OTHER, ME, 300_000_000, 1_100_000),
                pay("trx-out", 2_000, ME, OTHER, 10_000_000, 274_000),
            ],
            token: vec![
                token("claim", 9_000, HTLC, ME, "44000000"),
                token("gift", 8_000, HTLC, ME, "1000000"),
                token("lock", 5_000, ME, HTLC, "36400000"),
                token("usdt-in", 1_000, OTHER, ME, "100000000"),
            ],
            solid_ms: 8_500,
        };
        let rows = rows(ME, TOKEN, HTLC, &sel(), &pages, 50);
        let got: Vec<_> = rows
            .iter()
            .map(|r| (r.txid.as_str(), r.kind, r.native, r.amount, r.fee_native))
            .collect();
        assert_eq!(
            got,
            vec![
                ("claim", Kind::SwapClaim, false, 44_000_000, Some(7_700_000)),
                // Paid out by a call we did not make: no fee of ours.
                ("gift", Kind::SwapIn, false, 1_000_000, None),
                ("lock", Kind::SwapLock, false, 36_400_000, Some(13_000_000)),
                ("approve", Kind::Approve, false, 0, Some(2_300_000)),
                // The sender's fee is not ours.
                ("trx-in", Kind::Received, true, 300_000_000, None),
                ("trx-out", Kind::Sent, true, 10_000_000, Some(274_000)),
                ("usdt-in", Kind::Received, false, 100_000_000, None),
            ]
        );
        assert!(!rows[0].confirmed, "newer than the irreversible block");
        assert!(rows[1].confirmed);
        assert_eq!(rows[2].counterparty, Some(HTLC));
        assert!(rows[0].incoming && !rows[2].incoming);
    }

    fn word_addr(a: [u8; 20]) -> String {
        format!("{}{}", "00".repeat(12), hex::encode(a))
    }
    fn word_u(n: u128) -> String {
        format!("{n:064x}")
    }
    fn call_with(txid: &str, ms: u64, to: [u8; 20], data: String) -> Value {
        let mut v = call(txid, ms, to, "00000000", 1, "SUCCESS");
        v["raw_data"]["contract"][0]["parameter"]["value"]["data"] = json!(data);
        v
    }

    #[test]
    fn our_own_calls_carry_their_amounts_without_a_transfer_list() {
        let h32 = "ab".repeat(32);
        let pages = HistoryPages {
            native: vec![
                call_with(
                    "refund",
                    5_000,
                    HTLC,
                    format!(
                        "3257ef4a{h32}{}{}{}{}",
                        word_addr(ME),
                        word_addr(OTHER),
                        word_u(7),
                        word_u(99)
                    ),
                ),
                // A claim we sent for a lock that pays someone else.
                call_with(
                    "for-other",
                    4_000,
                    HTLC,
                    format!(
                        "9daba885{h32}{}{}{}{}{h32}",
                        word_addr(ME),
                        word_addr(OTHER),
                        word_u(5),
                        word_u(99)
                    ),
                ),
                call_with(
                    "claim",
                    3_000,
                    HTLC,
                    format!(
                        "9daba885{h32}{}{}{}{}{h32}",
                        word_addr(OTHER),
                        word_addr(ME),
                        word_u(44),
                        word_u(99)
                    ),
                ),
                call_with(
                    "lock",
                    2_000,
                    HTLC,
                    format!(
                        "a46c7311{h32}{}{}{}",
                        word_addr(OTHER),
                        word_u(36),
                        word_u(99)
                    ),
                ),
                call_with(
                    "send",
                    1_000,
                    TOKEN,
                    format!("a9059cbb{}{}", word_addr(OTHER), word_u(5)),
                ),
            ],
            token: vec![],
            solid_ms: 9_000,
        };
        let got: Vec<_> = rows(ME, TOKEN, HTLC, &sel(), &pages, 50)
            .into_iter()
            .map(|r| (r.txid, r.kind, r.amount, r.incoming, r.counterparty))
            .collect();
        assert_eq!(
            got,
            vec![
                ("refund".to_string(), Kind::SwapRefund, 7, true, Some(HTLC)),
                (
                    "for-other".to_string(),
                    Kind::SwapClaim,
                    0,
                    false,
                    Some(HTLC)
                ),
                ("claim".to_string(), Kind::SwapClaim, 44, true, Some(HTLC)),
                ("lock".to_string(), Kind::SwapLock, 36, false, Some(HTLC)),
                ("send".to_string(), Kind::Sent, 5, false, Some(OTHER)),
            ]
        );
    }

    #[test]
    fn a_failed_call_shows_its_fee_and_no_amount() {
        let pages = HistoryPages {
            native: vec![
                call("oog", 2_000, HTLC, "a46c7311", 30_000_000, "OUT_OF_ENERGY"),
                json!({ "txID": "x", "block_timestamp": 1_000,
                        "ret": [{ "contractRet": "REVERT" }], "net_fee": 345_000, "energy_fee": 1_000,
                        "raw_data": { "contract": [{ "type": "TransferContract", "parameter": { "value": {
                            "owner_address": h(ME), "to_address": h(OTHER), "amount": 5 }}}]}}),
            ],
            token: vec![],
            solid_ms: 0,
        };
        let rows = rows(ME, TOKEN, HTLC, &sel(), &pages, 50);
        assert_eq!(rows[0].kind, Kind::SwapLock);
        assert!(rows[0].failed && rows[0].amount == 0);
        assert_eq!(rows[0].fee_native, Some(30_000_000));
        assert_eq!((rows[1].amount, rows[1].fee_native), (0, Some(346_000)));
        assert!(
            !rows[0].confirmed,
            "no irreversible block known: nothing is confirmed"
        );
    }

    #[test]
    fn a_full_list_cuts_the_other_where_it_ends() {
        // Two token rows fill the page (limit 2), ending at 5,000: the own
        // transaction from before that is dropped, since its token half
        // would be missing.
        let pages = HistoryPages {
            native: vec![
                call("new", 6_000, TOKEN, "095ea7b3", 1, "SUCCESS"),
                call("old", 1_000, HTLC, "a46c7311", 1, "SUCCESS"),
            ],
            token: vec![
                token("t2", 7_000, OTHER, ME, "2"),
                token("t1", 5_000, OTHER, ME, "1"),
            ],
            solid_ms: 9_000,
        };
        let ids: Vec<_> = rows(ME, TOKEN, HTLC, &sel(), &pages, 3)
            .into_iter()
            .map(|r| r.txid)
            .collect();
        assert_eq!(ids, vec!["t2", "new", "t1", "old"][..3].to_vec());
        let ids: Vec<_> = rows(ME, TOKEN, HTLC, &sel(), &pages, 2)
            .into_iter()
            .map(|r| r.txid)
            .collect();
        assert_eq!(ids, vec!["t2", "new"]);
    }
}
