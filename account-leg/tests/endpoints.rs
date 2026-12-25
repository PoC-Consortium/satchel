//! The endpoint list: which endpoints carry traffic, what happens when one
//! fails, and what it takes for a money-relevant read to be believed. Runs
//! against small HTTP servers started inside the test - no network.

use account_leg::http::{endpoint_status, TronHttp};
use account_leg::LegError;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

struct Node {
    url: String,
    hits: Arc<AtomicUsize>,
    down: Arc<AtomicBool>,
}

/// A stand-in node: `answer(path)` is the JSON it returns, `None` a 404.
fn node(answer: impl Fn(&str) -> Option<Value> + Send + 'static) -> Node {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let down = Arc::new(AtomicBool::new(false));
    let (h, d) = (hits.clone(), down.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let (mut head_end, mut need) = (None, 0usize);
            while let Ok(n) = stream.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if head_end.is_none() {
                    if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        head_end = Some(i + 4);
                        let head = String::from_utf8_lossy(&buf[..i]).to_lowercase();
                        need = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse().ok())
                            .unwrap_or(0);
                    }
                }
                if head_end.is_some_and(|e| buf.len() >= e + need) {
                    break;
                }
            }
            let text = String::from_utf8_lossy(&buf);
            let path = text.split_whitespace().nth(1).unwrap_or("").to_string();
            // The network question is not counted: it is asked once per
            // endpoint, before the first real request.
            if !path.ends_with("getblockbynum") {
                h.fetch_add(1, Ordering::SeqCst);
            }
            let (code, body) = if d.load(Ordering::SeqCst) {
                (503, "{}".to_string())
            } else {
                match answer(&path) {
                    Some(v) => (200, v.to_string()),
                    None => (404, "{}".to_string()),
                }
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {code} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    Node { url, hits, down }
}

/// An address nothing listens on.
fn dead() -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    format!("http://{}", l.local_addr().unwrap())
}

fn head(number: i64, secs: i64) -> Value {
    json!({ "blockID": "00", "block_header": { "raw_data": { "number": number, "timestamp": secs * 1000 } } })
}

fn clock(secs: i64) -> Node {
    node(move |_| Some(head(1, secs)))
}

fn urls(nodes: &[&Node]) -> Vec<String> {
    nodes.iter().map(|n| n.url.clone()).collect()
}

fn hits(n: &Node) -> usize {
    n.hits.load(Ordering::SeqCst)
}

#[test]
fn a_dead_endpoint_is_stepped_over_and_set_aside() {
    let live = clock(100);
    let list = vec![dead(), live.url.clone()];
    let http = TronHttp::new(list.clone());
    assert_eq!(http.now_block_time_secs().unwrap(), 100);
    assert_eq!(http.now_block_time_secs().unwrap(), 100);
    let status = endpoint_status(&list);
    assert_eq!(status[0].state, "down");
    assert_eq!(status[0].active, Some(false));
    assert!(status[0].retry_in_secs.is_some());
    assert_eq!(status[1].state, "healthy");
    assert_eq!(status[1].active, Some(true));
    // Inside its backoff window the dead one is not even tried: one failure.
    assert_eq!(status[0].failures, 1);
}

#[test]
fn three_carry_the_traffic_and_a_standby_replaces_a_failure() {
    let n: Vec<Node> = (0..5).map(|_| clock(100)).collect();
    let list = urls(&n.iter().collect::<Vec<_>>());
    let http = TronHttp::new(list.clone()).with_quorum(2);
    http.now_block_time_secs().unwrap();
    assert_eq!(
        n.iter().map(hits).collect::<Vec<_>>(),
        [1, 1, 1, 0, 0],
        "only the active three are asked"
    );
    assert!(endpoint_status(&list)[3..]
        .iter()
        .all(|s| s.state == "untested"));

    // One of the three fails: the other two still make the quorum...
    n[0].down.store(true, Ordering::SeqCst);
    http.now_block_time_secs().unwrap();
    assert_eq!(n.iter().map(hits).collect::<Vec<_>>(), [2, 2, 2, 0, 0]);
    // ...and from then on the first standby has its place.
    http.now_block_time_secs().unwrap();
    assert_eq!(n.iter().map(hits).collect::<Vec<_>>(), [2, 3, 3, 1, 0]);
    let status = endpoint_status(&list);
    assert_eq!(status[0].active, Some(false));
    assert_eq!(status[3].active, Some(true));
    assert_eq!(status[4].active, Some(false));
}

#[test]
fn a_recovered_endpoint_does_not_push_its_replacement_out() {
    let n: Vec<Node> = (0..4).map(|_| clock(100)).collect();
    let list = urls(&n.iter().collect::<Vec<_>>());
    let http = TronHttp::new(list.clone()).with_quorum(2);
    n[0].down.store(true, Ordering::SeqCst);
    http.now_block_time_secs().unwrap();
    http.now_block_time_secs().unwrap();
    n[0].down.store(false, Ordering::SeqCst);
    let active: Vec<_> = endpoint_status(&list).iter().map(|s| s.active).collect();
    assert_eq!(active, [Some(false), Some(true), Some(true), Some(true)]);
}

fn state(word: &'static str) -> Node {
    node(move |_| Some(json!({ "constant_result": [word] })))
}

fn read(http: &TronHttp) -> Result<String, LegError> {
    http.constant_call_agreed("41", "41", "locks(bytes32)", "00", false)
}

#[test]
fn contract_state_is_believed_when_the_endpoints_agree() {
    let (a, b, c) = (state("01"), state("01"), state("01"));
    let http = TronHttp::new(urls(&[&a, &b, &c])).with_quorum(2);
    assert_eq!(read(&http).unwrap(), "01");
    // An endpoint that does not answer is absent, not a dissenter.
    c.down.store(true, Ordering::SeqCst);
    assert_eq!(read(&http).unwrap(), "01");
}

#[test]
fn contract_state_is_refused_when_the_endpoints_disagree() {
    // Two against one is still a disagreement: there is no majority vote.
    let (a, b, c) = (state("01"), state("01"), state("02"));
    let http = TronHttp::new(urls(&[&a, &b, &c])).with_quorum(2);
    let err = read(&http).unwrap_err().to_string();
    assert!(err.contains("disagree"), "{err}");
}

#[test]
fn one_endpoint_alone_is_not_believed() {
    let (a, b) = (state("01"), state("01"));
    b.down.store(true, Ordering::SeqCst);
    let http = TronHttp::new(urls(&[&a, &b])).with_quorum(2);
    let err = read(&http).unwrap_err().to_string();
    assert!(
        err.contains("1 of 2 endpoint(s) answered, 2 needed"),
        "{err}"
    );
    // With a quorum of one (a test network) the same list answers.
    assert_eq!(read(&TronHttp::new(urls(&[&a, &b]))).unwrap(), "01");
}

#[test]
fn a_node_that_could_not_run_the_call_has_not_answered() {
    let a = state("01");
    let b = node(|_| Some(json!({ "result": { "code": "OTHER_ERROR" } })));
    let http = TronHttp::new(urls(&[&a, &b])).with_quorum(2);
    assert!(read(&http).is_err());
}

#[test]
fn the_chain_clock_is_the_earliest_of_clocks_that_agree() {
    let (a, b) = (clock(1_000), clock(1_030));
    let http = TronHttp::new(urls(&[&a, &b])).with_quorum(2);
    assert_eq!(http.now_block_time_secs().unwrap(), 1_000);

    let (a, b) = (clock(1_000), clock(5_000));
    let http = TronHttp::new(urls(&[&a, &b])).with_quorum(2);
    let err = http.now_block_time_secs().unwrap_err().to_string();
    assert!(err.contains("disagree"), "{err}");
}

#[test]
fn finality_follows_the_slowest_endpoint() {
    let (a, b) = (node(|_| Some(head(500, 1))), node(|_| Some(head(480, 1))));
    let http = TronHttp::new(urls(&[&a, &b])).with_quorum(2);
    assert_eq!(http.solid_block().unwrap(), 480);
}

fn receipt(block: Option<i64>, result: &'static str) -> Node {
    node(move |_| {
        Some(match block {
            Some(b) => json!({ "blockNumber": b, "receipt": { "result": result } }),
            None => json!({}),
        })
    })
}

#[test]
fn a_receipt_needs_two_endpoints_that_show_the_same() {
    // Seen by one: not yet.
    let (a, b) = (receipt(Some(7), "SUCCESS"), receipt(None, ""));
    let http = TronHttp::new(urls(&[&a, &b])).with_quorum(2);
    assert!(http.tx_info("aa").unwrap().is_none());
    // Seen by two, the same: believed. A third that has not seen it does not veto.
    let (a, b, c) = (
        receipt(Some(7), "SUCCESS"),
        receipt(Some(7), "SUCCESS"),
        receipt(None, ""),
    );
    let http = TronHttp::new(urls(&[&a, &b, &c])).with_quorum(2);
    assert_eq!(http.tx_info("aa").unwrap().unwrap()["blockNumber"], 7);
    // Seen by two with different outcomes: refused.
    let (a, b) = (receipt(Some(7), "SUCCESS"), receipt(Some(7), "REVERT"));
    let http = TronHttp::new(urls(&[&a, &b])).with_quorum(2);
    assert!(http
        .tx_info("aa")
        .unwrap_err()
        .to_string()
        .contains("disagree"));
}

#[test]
fn a_transaction_goes_out_through_every_active_endpoint() {
    let refuses = node(|_| Some(json!({ "result": false, "code": "SERVER_BUSY" })));
    let accepts = node(|_| Some(json!({ "result": true, "txid": "ab" })));
    let http = TronHttp::new(urls(&[&refuses, &accepts]));
    assert_eq!(http.broadcast_hex("00", "ab").unwrap(), "ab");
    assert_eq!((hits(&refuses), hits(&accepts)), (1, 1));

    let (a, b) = (
        node(|_| Some(json!({ "result": false, "code": "SIGERROR" }))),
        node(|_| Some(json!({ "result": false, "code": "SIGERROR" }))),
    );
    let err = TronHttp::new(urls(&[&a, &b]))
        .broadcast_hex("00", "ab")
        .unwrap_err();
    assert!(matches!(err, LegError::Rejected(_)), "{err}");
}

fn on_network(tail: &'static str, number: i64) -> Node {
    node(move |path| {
        Some(if path.ends_with("getblockbynum") {
            json!({ "blockID": format!("0000{tail}") })
        } else {
            head(number, 100)
        })
    })
}

#[test]
fn an_endpoint_of_another_network_is_never_asked_anything_else() {
    let (other, ours) = (on_network("aaaa", 1), on_network("bbbb", 2));
    let list = urls(&[&other, &ours]);
    let http = TronHttp::new(list.clone()).with_chain_id("0xbbbb");
    assert_eq!(http.now_block().unwrap().0, 2);
    assert_eq!(hits(&other), 0);
    let status = endpoint_status(&list);
    assert_eq!(status[0].state, "down");
    assert!(status[0]
        .last_error
        .as_deref()
        .unwrap()
        .contains("different network"));
    // And alone it answers nothing.
    assert!(TronHttp::new(vec![other.url.clone()])
        .with_chain_id("0xbbbb")
        .now_block()
        .is_err());
}

#[test]
fn a_proof_is_taken_from_any_one_endpoint_standbys_included() {
    const ZERO: &str = "0000000000000000000000000000000000000000000000000000000000000000";
    const SECRET: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    const OTHER: &str = "2222222222222222222222222222222222222222222222222222222222222222";
    let proves = |w: &str| w == SECRET;
    // Three active endpoints have not seen the claim, one wrongly answers
    // something else; the fifth, a standby, has it.
    let behind: Vec<Node> = (0..3).map(|_| state(ZERO)).collect();
    let wrong = state(OTHER);
    let has_it = state(SECRET);
    let mut list = urls(&behind.iter().collect::<Vec<_>>());
    list.extend(urls(&[&wrong, &has_it]));
    let http = TronHttp::new(list).with_quorum(2);
    assert_eq!(
        http.constant_call_proving("41", "41", "secrets(bytes32)", "ab", proves)
            .unwrap(),
        Some(SECRET.to_string())
    );
    assert_eq!(hits(&has_it), 1);

    // Nobody has it: an answer, and it is "not yet".
    let quiet = TronHttp::new(urls(&[&behind[0], &wrong]));
    assert_eq!(
        quiet
            .constant_call_proving("41", "41", "secrets(bytes32)", "ab", proves)
            .unwrap(),
        None
    );
    // Nobody answers at all: an error, not "not yet".
    assert!(TronHttp::new(vec![dead()])
        .constant_call_proving("41", "41", "secrets(bytes32)", "ab", proves)
        .is_err());
}

#[test]
fn history_comes_from_the_first_endpoint_that_keeps_one() {
    // A plain node: no account index. Not a fault, so it stays healthy.
    let plain = node(|p| (!p.starts_with("/v1/")).then(|| head(1, 100)));
    let indexed = node(|p| {
        if p.starts_with("/v1/accounts/TMe/transactions/trc20") {
            assert!(p.contains("contract_address=TToken"), "{p}");
            Some(json!({ "data": [{ "transaction_id": "aa" }] }))
        } else if p.starts_with("/v1/accounts/TMe/transactions") {
            Some(json!({ "data": [{ "txID": "bb" }, { "txID": "cc" }] }))
        } else {
            Some(head(1, 100))
        }
    });
    let list = urls(&[&plain, &indexed]);
    let http = TronHttp::new(list.clone());
    let pages = http.account_history("TMe", "TToken", 50).unwrap().unwrap();
    assert_eq!((pages.native.len(), pages.token.len()), (2, 1));
    assert_eq!(pages.solid_ms, 100_000);
    assert!(endpoint_status(&list).iter().all(|s| s.state != "down"));

    // Nobody keeps one: that is an answer.
    let none = TronHttp::new(urls(&[&plain]));
    assert!(none.account_history("TMe", "TToken", 50).unwrap().is_none());
    // Nobody answers: an error, not "no history".
    assert!(TronHttp::new(vec![dead()])
        .account_history("TMe", "TToken", 50)
        .is_err());
}
