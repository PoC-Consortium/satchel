//! Sync TRON HTTP client (TronGrid / java-tron REST). Same pattern proven in
//! `spike/tron-rs-probe` and `spike/tron-rs-sign`: plain `ureq` POSTs, no async.
//!
//! Finality model: TRON finalizes at the **solid block**. The full-node
//! endpoints (`/wallet/...`) reflect the head; the solidity endpoints
//! (`/walletsolidity/...`) reflect only solidified (irreversible) state. Reading
//! the same fact from both tells us [`crate::Finality`] directly.
//!
//! # Several endpoints
//!
//! A public endpoint is somebody else's node: it can be down, throttled, or
//! wrong. So the client takes a LIST of them and treats it the way the
//! Electrum side treats its servers - absence is tolerated freely,
//! disagreement never:
//!
//! - up to [`ACTIVE_ENDPOINTS`] of the list are ACTIVE and carry the traffic;
//!   the rest are standbys that are only contacted when an active one fails;
//! - health is learned from real traffic (no prober): a failure opens a
//!   backoff window (5 s doubling to 5 min) and the next standby steps in;
//! - a read that money depends on is put to every active endpoint and needs
//!   `quorum` of them to answer AND all answers to be the same. An endpoint
//!   that does not answer is skipped; two that disagree stop the read, and the
//!   caller holds until they agree again. Never a majority vote;
//! - an endpoint is asked which network it serves before it is trusted with
//!   anything, when the network is known ([`TronHttp::with_chain_id`]);
//! - a transaction goes out through every active endpoint at once.

use crate::{LegError, Result};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// How many endpoints of the configured list carry traffic at a time.
pub const ACTIVE_ENDPOINTS: usize = 3;
/// First backoff after a failure; doubles per consecutive failure.
const BACKOFF_BASE: Duration = Duration::from_secs(5);
const BACKOFF_CAP: Duration = Duration::from_secs(300);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// Head clocks of healthy nodes sit within a block or two (3 s each) of one
/// another. Further apart than this and they are not describing the same
/// chain state.
const CLOCK_TOLERANCE_SECS: u64 = 60;

// --- per-endpoint health -----------------------------------------------------

#[derive(Default)]
struct Health {
    tested: bool,
    down_until: Option<Instant>,
    streak: u32,
    latency_ms: Option<f64>,
    last_ok: Option<Instant>,
    last_error: Option<(String, Instant)>,
    requests: u64,
    failures: u64,
    /// Network check: `None` not asked yet, `Some(true)` the expected one.
    chain_ok: Option<bool>,
}

struct Cell {
    url: String,
    health: Mutex<Health>,
}

impl Cell {
    fn available(&self) -> bool {
        let h = self.health.lock().unwrap();
        h.down_until.is_none_or(|t| Instant::now() >= t)
    }
    fn ok(&self, took: Duration) {
        let mut h = self.health.lock().unwrap();
        let ms = took.as_secs_f64() * 1000.0;
        h.latency_ms = Some(h.latency_ms.map_or(ms, |old| old + (ms - old) / 8.0));
        h.tested = true;
        h.down_until = None;
        h.streak = 0;
        h.last_ok = Some(Instant::now());
        h.requests += 1;
    }
    fn failed(&self, why: &str, backoff: Option<Duration>) {
        let mut h = self.health.lock().unwrap();
        h.tested = true;
        h.requests += 1;
        h.failures += 1;
        h.streak = h.streak.saturating_add(1);
        let window = backoff.unwrap_or_else(|| {
            BACKOFF_BASE
                .saturating_mul(1u32 << (h.streak - 1).min(10))
                .min(BACKOFF_CAP)
        });
        h.down_until = Some(Instant::now() + window);
        h.last_error = Some((why.to_string(), Instant::now()));
    }
}

fn cells() -> &'static Mutex<HashMap<String, Arc<Cell>>> {
    static CELLS: OnceLock<Mutex<HashMap<String, Arc<Cell>>>> = OnceLock::new();
    CELLS.get_or_init(Default::default)
}

fn cell(url: &str) -> Arc<Cell> {
    let mut map = cells().lock().unwrap();
    map.entry(url.to_string())
        .or_insert_with(|| {
            Arc::new(Cell {
                url: url.to_string(),
                health: Mutex::new(Health::default()),
            })
        })
        .clone()
}

/// The sticky active set per configured list (key: the list itself).
fn active_sets() -> &'static Mutex<HashMap<String, Vec<String>>> {
    static SETS: OnceLock<Mutex<HashMap<String, Vec<String>>>> = OnceLock::new();
    SETS.get_or_init(Default::default)
}

/// What is known about one endpoint - display data for a status page.
/// Reading it never contacts the endpoint.
#[derive(Clone, Debug)]
pub struct EndpointStatus {
    pub url: String,
    /// `"untested" | "healthy" | "down"`.
    pub state: &'static str,
    /// `Some(true)` active, `Some(false)` standby, `None` when this list has
    /// carried no traffic yet in this run.
    pub active: Option<bool>,
    pub retry_in_secs: Option<u64>,
    pub latency_ms: Option<f64>,
    pub last_ok_secs_ago: Option<u64>,
    pub last_error: Option<String>,
    pub last_error_secs_ago: Option<u64>,
    pub requests: u64,
    pub failures: u64,
}

fn clean(endpoints: &[String]) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    for e in endpoints {
        let e = e.trim().trim_end_matches('/').to_string();
        if !e.is_empty() && !seen.contains(&e) {
            seen.push(e);
        }
    }
    seen
}

/// Status of every endpoint of a configured list, in list order.
pub fn endpoint_status(endpoints: &[String]) -> Vec<EndpointStatus> {
    let endpoints = clean(endpoints);
    let active = active_sets()
        .lock()
        .unwrap()
        .get(&endpoints.join(","))
        .cloned();
    let now = Instant::now();
    endpoints
        .iter()
        .map(|url| {
            let c = cell(url);
            let h = c.health.lock().unwrap();
            let down = h.down_until.filter(|t| *t > now);
            EndpointStatus {
                url: url.clone(),
                state: if !h.tested {
                    "untested"
                } else if down.is_some() {
                    "down"
                } else {
                    "healthy"
                },
                active: active.as_ref().map(|set| set.contains(url)),
                retry_in_secs: down.map(|t| t.duration_since(now).as_secs()),
                latency_ms: h.latency_ms,
                last_ok_secs_ago: h.last_ok.map(|t| now.duration_since(t).as_secs()),
                last_error: h.last_error.as_ref().map(|(e, _)| e.clone()),
                last_error_secs_ago: h
                    .last_error
                    .as_ref()
                    .map(|(_, t)| now.duration_since(*t).as_secs()),
                requests: h.requests,
                failures: h.failures,
            }
        })
        .collect()
}

// --- the client --------------------------------------------------------------

enum Req<'a> {
    Post(&'a str, Value),
    Get(String),
}

/// What an endpoint's account index returned for one account: its own
/// transactions, the transfers of one token, and the time of the latest
/// irreversible block, all from the same endpoint.
pub struct HistoryPages {
    pub native: Vec<Value>,
    pub token: Vec<Value>,
    pub solid_ms: u64,
}

#[derive(Clone)]
pub struct TronHttp {
    /// Every configured endpoint, in the order the user gave them.
    endpoints: Vec<String>,
    /// How many endpoints must answer, and agree, on a read money depends on.
    quorum: usize,
    /// The expected network: the hex tail of its first block's id.
    chain_tail: Option<String>,
}

fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::AgentBuilder::new()
            .timeout_connect(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build()
    })
}

/// One request to one endpoint, no bookkeeping. `Err` carries the HTTP status
/// when there was one.
fn raw(base: &str, req: &Req) -> std::result::Result<Value, (Option<u16>, String)> {
    let sent = match req {
        Req::Post(path, body) => agent()
            .post(&format!("{base}{path}"))
            .set("content-type", "application/json")
            .send_json(body.clone()),
        Req::Get(path) => agent().get(&format!("{base}{path}")).call(),
    };
    match sent {
        Ok(resp) => resp.into_json::<Value>().map_err(|e| (None, e.to_string())),
        Err(ureq::Error::Status(code, _)) => Err((Some(code), format!("HTTP {code}"))),
        Err(e) => Err((None, e.to_string())),
    }
}

/// An error with the endpoint it came from, once.
fn named(url: &str, e: &str) -> String {
    if e.contains(url) {
        e.to_string()
    } else {
        format!("{url}: {e}")
    }
}

impl TronHttp {
    pub fn new(endpoints: Vec<String>) -> Self {
        TronHttp {
            endpoints: clean(&endpoints),
            quorum: 1,
            chain_tail: None,
        }
    }

    /// Require `quorum` agreeing endpoints for the reads money depends on.
    pub fn with_quorum(mut self, quorum: usize) -> Self {
        self.quorum = quorum.max(1);
        self
    }

    /// Name the network every endpoint must serve. `chain_id` in the `0x…`
    /// form is the last four bytes of the first block's id; any other form (a
    /// private test chain's label) is not checked.
    pub fn with_chain_id(mut self, chain_id: &str) -> Self {
        self.chain_tail = chain_id.strip_prefix("0x").map(str::to_lowercase);
        self
    }

    /// The endpoints that carry traffic now: those already active and still
    /// available, topped up from the list in order. Sticky, so a recovered
    /// endpoint does not push out the one that replaced it.
    fn active(&self) -> Vec<Arc<Cell>> {
        let mut sets = active_sets().lock().unwrap();
        let set = sets.entry(self.endpoints.join(",")).or_default();
        set.retain(|u| cell(u).available());
        for u in &self.endpoints {
            if set.len() >= ACTIVE_ENDPOINTS {
                break;
            }
            if !set.contains(u) && cell(u).available() {
                set.push(u.clone());
            }
        }
        if !set.is_empty() {
            return set.iter().map(|u| cell(u)).collect();
        }
        // Everything is inside a backoff window. Rather than refuse outright,
        // try the one due back soonest.
        self.endpoints
            .iter()
            .map(|u| cell(u))
            .min_by_key(|c| c.health.lock().unwrap().down_until)
            .into_iter()
            .collect()
    }

    /// Available endpoints outside the ones already asked, in list order.
    fn standbys(&self, asked: &[Arc<Cell>]) -> Vec<Arc<Cell>> {
        self.endpoints
            .iter()
            .filter(|u| !asked.iter().any(|c| &c.url == *u))
            .map(|u| cell(u))
            .filter(|c| c.available())
            .collect()
    }

    /// One request to one endpoint, with the network check before the first
    /// use and the outcome recorded in its health.
    fn ask(&self, c: &Cell, req: &Req) -> std::result::Result<Value, String> {
        self.on_our_network(c)?;
        let started = Instant::now();
        match raw(&c.url, req) {
            Ok(v) => {
                c.ok(started.elapsed());
                Ok(v)
            }
            Err((_, e)) => {
                c.failed(&e, None);
                Err(named(&c.url, &e))
            }
        }
    }

    /// The network check, made once per endpoint before its first use.
    fn on_our_network(&self, c: &Cell) -> std::result::Result<(), String> {
        if let Some(want) = &self.chain_tail {
            let known = c.health.lock().unwrap().chain_ok;
            if known != Some(true) {
                let first = Req::Post("/wallet/getblockbynum", serde_json::json!({ "num": 0 }));
                match raw(&c.url, &first) {
                    Ok(b) => {
                        let id = b["blockID"].as_str().unwrap_or("").to_lowercase();
                        if !id.ends_with(want.as_str()) {
                            let why = format!(
                                "serves a different network: expected chain id 0x{want}, \
                                 its first block is {id}"
                            );
                            c.health.lock().unwrap().chain_ok = Some(false);
                            c.failed(&why, Some(BACKOFF_CAP));
                            return Err(format!("{} {why}", c.url));
                        }
                        c.health.lock().unwrap().chain_ok = Some(true);
                    }
                    Err((_, e)) => {
                        c.failed(&e, None);
                        return Err(named(&c.url, &e));
                    }
                }
            }
        }
        Ok(())
    }

    /// An account's recent history, from the first endpoint that keeps an
    /// index of accounts (TronGrid's `/v1/accounts` routes; a plain node has
    /// none). `Ok(None)`: no configured endpoint keeps one.
    ///
    /// For display only. One endpoint's word is taken, so nothing here may
    /// decide a payment: balances and swap state come from the agreed reads.
    /// An endpoint without the index is not at fault, so this does not touch
    /// the health the swap traffic goes by.
    pub fn account_history(
        &self,
        addr_b58: &str,
        token_b58: &str,
        limit: usize,
    ) -> Result<Option<HistoryPages>> {
        let page = |c: &Cell, path: String| match raw(&c.url, &Req::Get(path)) {
            Ok(v) => match v["data"].as_array() {
                Some(rows) => Ok(Some(rows.clone())),
                None => Ok(None),
            },
            // No such route (or not for the public): this endpoint has no index.
            Err((Some(400..=404), _)) => Ok(None),
            Err((_, e)) => Err(named(&c.url, &e)),
        };
        let mut last = None;
        for url in &self.endpoints {
            let c = cell(url);
            if let Err(e) = self.on_our_network(&c) {
                last = Some(e);
                continue;
            }
            let got = (|| {
                let Some(native) = page(
                    &c,
                    format!("/v1/accounts/{addr_b58}/transactions?limit={limit}"),
                )?
                else {
                    return Ok(None);
                };
                let Some(token) = page(
                    &c,
                    format!(
                        "/v1/accounts/{addr_b58}/transactions/trc20?limit={limit}\
                         &contract_address={token_b58}"
                    ),
                )?
                else {
                    return Ok(None);
                };
                let solid = raw(
                    &c.url,
                    &Req::Post("/walletsolidity/getnowblock", serde_json::json!({})),
                )
                .map_err(|(_, e)| named(&c.url, &e))?;
                let solid_ms = solid["block_header"]["raw_data"]["timestamp"]
                    .as_u64()
                    .unwrap_or(0);
                Ok::<_, String>(Some(HistoryPages {
                    native,
                    token,
                    solid_ms,
                }))
            })();
            match got {
                Ok(Some(pages)) => return Ok(Some(pages)),
                Ok(None) => {}
                Err(e) => last = Some(e),
            }
        }
        match last {
            Some(e) => Err(LegError::Transport(e)),
            None => Ok(None),
        }
    }

    /// The first endpoint that answers: active ones, then standbys. For
    /// reads nothing depends on but a display, and for building blocks a wrong
    /// answer can only make useless (a transaction's reference block).
    fn first(&self, req: &Req) -> Result<Value> {
        let active = self.active();
        let mut last = None;
        for c in active.iter().chain(self.standbys(&active).iter()) {
            match self.ask(c, req) {
                Ok(v) => return Ok(v),
                Err(e) => last = Some(e),
            }
        }
        Err(LegError::Transport(
            last.unwrap_or_else(|| "no endpoints".into()),
        ))
    }

    fn post(&self, path: &str, body: &Value) -> Result<Value> {
        self.first(&Req::Post(path, body.clone()))
    }

    /// Every active endpoint at once; standbys step in while fewer than
    /// `need` have answered. Returns who answered what, and the errors of
    /// those that did not.
    fn fan(&self, req: &Req, need: usize) -> (Vec<(String, Value)>, Vec<String>) {
        let active = self.active();
        let results: Vec<_> = std::thread::scope(|s| {
            let handles: Vec<_> = active
                .iter()
                .map(|c| s.spawn(move || (c.url.clone(), self.ask(c, req))))
                .collect();
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        let (mut answers, mut errors) = (Vec::new(), Vec::new());
        for (url, r) in results {
            match r {
                Ok(v) => answers.push((url, v)),
                Err(e) => errors.push(e),
            }
        }
        if answers.len() < need {
            for c in self.standbys(&active) {
                match self.ask(&c, req) {
                    Ok(v) => answers.push((c.url.clone(), v)),
                    Err(e) => errors.push(e),
                }
                if answers.len() >= need {
                    break;
                }
            }
        }
        (answers, errors)
    }

    /// A read money depends on: `quorum` endpoints must answer with something
    /// `parse` accepts. With a quorum of one this is [`Self::first`].
    fn views<T>(
        &self,
        what: &str,
        req: &Req,
        parse: impl Fn(&Value) -> Option<T>,
    ) -> Result<Vec<(String, T)>> {
        if self.quorum <= 1 {
            let v = self.first(req)?;
            let t = parse(&v).ok_or_else(|| LegError::Transport(format!("{what}: no value")))?;
            return Ok(vec![(String::new(), t)]);
        }
        let (answers, mut errors) = self.fan(req, self.quorum);
        let mut views = Vec::new();
        for (url, v) in answers {
            match parse(&v) {
                Some(t) => views.push((url, t)),
                None => errors.push(format!("{url}: no value")),
            }
        }
        if views.len() < self.quorum {
            return Err(LegError::Transport(format!(
                "{what}: {} of {} endpoint(s) answered, {} needed{}",
                views.len(),
                self.endpoints.len(),
                self.quorum,
                errors
                    .first()
                    .map(|e| format!("; first error: {e}"))
                    .unwrap_or_default()
            )));
        }
        Ok(views)
    }

    /// As [`Self::views`], and every answer must be the same.
    fn agreed<T: PartialEq + std::fmt::Debug>(
        &self,
        what: &str,
        req: &Req,
        parse: impl Fn(&Value) -> Option<T>,
    ) -> Result<T> {
        let mut views = self.views(what, req, parse)?;
        let (url0, first) = views.remove(0);
        for (url, v) in &views {
            if *v != first {
                return Err(LegError::Transport(format!(
                    "{what}: the endpoints disagree - {url0} says {first:?}, {url} says {v:?}"
                )));
            }
        }
        Ok(first)
    }

    /// Head block number + blockID (hash) for the TAPoS ref-block fields.
    pub fn now_block(&self) -> Result<(i64, String)> {
        let b = self.post("/wallet/getnowblock", &serde_json::json!({}))?;
        let num = b["block_header"]["raw_data"]["number"]
            .as_i64()
            .ok_or_else(|| LegError::Transport("no block number".into()))?;
        let id = b["blockID"]
            .as_str()
            .ok_or_else(|| LegError::Transport("no blockID".into()))?;
        Ok((num, id.to_string()))
    }

    /// The head-block timestamp in Unix **seconds** — the chain's own clock, for
    /// comparing against a leg's absolute `locktime`. The node reports it in
    /// milliseconds; we floor to seconds. Deadlines hang on it, so it takes a
    /// quorum: the clocks must sit within a minute of one another, and the
    /// earliest is returned.
    pub fn now_block_time_secs(&self) -> Result<u64> {
        let views = self.views(
            "chain time",
            &Req::Post("/wallet/getnowblock", serde_json::json!({})),
            |b| {
                let ms = b["block_header"]["raw_data"]["timestamp"].as_i64()?;
                Some((ms.max(0) as u64) / 1000)
            },
        )?;
        let (lo_url, lo) = views.iter().min_by_key(|(_, t)| *t).expect("nonempty");
        let (hi_url, hi) = views.iter().max_by_key(|(_, t)| *t).expect("nonempty");
        if hi - lo > CLOCK_TOLERANCE_SECS {
            return Err(LegError::Transport(format!(
                "chain time: the endpoints disagree - {lo_url} says {lo}, {hi_url} says {hi}"
            )));
        }
        Ok(*lo)
    }

    /// The latest SOLIDIFIED (irreversible) block number: the LOWEST a quorum
    /// reports, so one endpoint cannot declare something final early.
    pub fn solid_block(&self) -> Result<i64> {
        let views = self.views(
            "solid block",
            &Req::Post("/walletsolidity/getnowblock", serde_json::json!({})),
            |b| b["block_header"]["raw_data"]["number"].as_i64(),
        )?;
        Ok(views.into_iter().map(|(_, n)| n).min().expect("nonempty"))
    }

    /// Broadcast signed protobuf bytes (hex) through every active endpoint.
    /// One acceptance is enough: the transaction is signed, so an endpoint can
    /// only relay it or not. Returns the accepted txid.
    pub fn broadcast_hex(&self, signed_hex: &str, expected_txid: &str) -> Result<String> {
        let req = Req::Post(
            "/wallet/broadcasthex",
            serde_json::json!({ "transaction": signed_hex }),
        );
        let (answers, errors) = self.fan(&req, 1);
        let mut refused = None;
        for (url, resp) in &answers {
            if resp.get("result").and_then(Value::as_bool) != Some(true) {
                refused.get_or_insert_with(|| resp.to_string());
                continue;
            }
            if let Some(node_txid) = resp.get("txid").and_then(Value::as_str) {
                if node_txid != expected_txid {
                    return Err(LegError::Rejected(format!(
                        "{url}: node txid {node_txid} != signed txid {expected_txid}"
                    )));
                }
            }
            return Ok(expected_txid.to_string());
        }
        Err(match refused {
            Some(resp) => LegError::Rejected(resp),
            None => LegError::Transport(
                errors
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| "no endpoints".into()),
            ),
        })
    }

    /// Transaction info (receipt) by id, or `None` until it is mined. With a
    /// quorum above one, `quorum` endpoints must show the receipt and agree on
    /// its block and outcome; fewer reads as "not yet", an endpoint that does
    /// not know the transaction does not veto, and a disagreement is an error.
    pub fn tx_info(&self, txid_hex: &str) -> Result<Option<Value>> {
        let req = Req::Post(
            "/wallet/gettransactioninfobyid",
            serde_json::json!({ "value": txid_hex }),
        );
        if self.quorum <= 1 {
            let info = self.first(&req)?;
            return Ok(info.get("blockNumber").is_some().then_some(info));
        }
        let (answers, errors) = self.fan(&req, self.quorum);
        if answers.len() < self.quorum {
            return Err(LegError::Transport(format!(
                "receipt: {} of {} endpoint(s) answered, {} needed{}",
                answers.len(),
                self.endpoints.len(),
                self.quorum,
                errors
                    .first()
                    .map(|e| format!("; first error: {e}"))
                    .unwrap_or_default()
            )));
        }
        let outcome = |v: &Value| {
            (
                v["blockNumber"].as_i64(),
                v["receipt"]["result"].as_str().unwrap_or("").to_string(),
                v.get("resMessage").is_some(),
            )
        };
        let seen: Vec<&(String, Value)> = answers
            .iter()
            .filter(|(_, v)| v.get("blockNumber").is_some())
            .collect();
        if seen.len() < self.quorum {
            return Ok(None);
        }
        for (url, v) in &seen[1..] {
            if outcome(v) != outcome(&seen[0].1) {
                return Err(LegError::Transport(format!(
                    "receipt: the endpoints disagree - {} says {:?}, {url} says {:?}",
                    seen[0].0,
                    outcome(&seen[0].1),
                    outcome(v)
                )));
            }
        }
        Ok(Some(seen[0].1.clone()))
    }

    /// A read-only (constant) contract call. Returns the first `constant_result`
    /// hex word-string, or empty if the node returned none. `param_hex` is the
    /// bare ABI-encoded parameter (no selector), per TRON's API. With
    /// `solid=true` the call runs against the solidified (irreversible) state.
    /// One endpoint answers: for a display, not for a decision.
    pub fn constant_call(
        &self,
        owner_hex41: &str,
        contract_hex41: &str,
        function_selector: &str,
        param_hex: &str,
        solid: bool,
    ) -> Result<String> {
        let v = self.first(&Self::constant_req(
            owner_hex41,
            contract_hex41,
            function_selector,
            param_hex,
            solid,
        ))?;
        Ok(v["constant_result"][0].as_str().unwrap_or("").to_string())
    }

    /// [`Self::constant_call`] for contract state a swap decision rests on:
    /// a quorum of endpoints must answer, and with the same words.
    pub fn constant_call_agreed(
        &self,
        owner_hex41: &str,
        contract_hex41: &str,
        function_selector: &str,
        param_hex: &str,
        solid: bool,
    ) -> Result<String> {
        self.agreed(
            if solid {
                "contract state (final)"
            } else {
                "contract state"
            },
            &Self::constant_req(
                owner_hex41,
                contract_hex41,
                function_selector,
                param_hex,
                solid,
            ),
            // A node that could not run the call says so in `result`; that is
            // no answer, not an empty one.
            |v| {
                v.get("constant_result")?;
                Some(
                    v["constant_result"][0]
                        .as_str()
                        .unwrap_or("")
                        .to_lowercase(),
                )
            },
        )
    }

    fn constant_req<'a>(
        owner_hex41: &str,
        contract_hex41: &str,
        function_selector: &str,
        param_hex: &str,
        solid: bool,
    ) -> Req<'a> {
        Req::Post(
            if solid {
                "/walletsolidity/triggerconstantcontract"
            } else {
                "/wallet/triggerconstantcontract"
            },
            serde_json::json!({
                "owner_address": owner_hex41,
                "contract_address": contract_hex41,
                "function_selector": function_selector,
                "parameter": param_hex,
                "visible": false,
            }),
        )
    }

    /// Estimated energy for a (would-be) call, via the constant-call receipt.
    pub fn estimate_energy(
        &self,
        owner_hex41: &str,
        contract_hex41: &str,
        function_selector: &str,
        param_hex: &str,
    ) -> Result<u64> {
        let v = self.post(
            "/wallet/triggerconstantcontract",
            &serde_json::json!({
                "owner_address": owner_hex41,
                "contract_address": contract_hex41,
                "function_selector": function_selector,
                "parameter": param_hex,
                "visible": false,
            }),
        )?;
        Ok(v["energy_used"].as_u64().unwrap_or(0))
    }

    /// The id (hash, hex) of block 0. A TRON network's chain id is the last
    /// four bytes of it, which is how one network is told from another.
    pub fn genesis_block_id(&self) -> Result<String> {
        let b = self.post("/wallet/getblockbynum", &serde_json::json!({ "num": 0 }))?;
        b["blockID"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| LegError::Transport("no genesis blockID".into()))
    }

    /// Is there contract code at this address on the node's chain?
    pub fn contract_exists(&self, addr_b58: &str) -> Result<bool> {
        let v = self.post(
            "/wallet/getcontract",
            &serde_json::json!({ "value": addr_b58, "visible": true }),
        )?;
        Ok(v["bytecode"].as_str().is_some_and(|code| !code.is_empty()))
    }

    /// What one unit of energy costs when it is paid for by burning the
    /// native coin, in sun — a chain parameter the network votes on.
    pub fn energy_price_sun(&self) -> Result<u64> {
        let v = self.post("/wallet/getchainparameters", &serde_json::json!({}))?;
        v["chainParameter"]
            .as_array()
            .and_then(|params| {
                params
                    .iter()
                    .find(|p| p["key"].as_str() == Some("getEnergyFee"))
            })
            .and_then(|p| p["value"].as_u64())
            .ok_or_else(|| LegError::Transport("no getEnergyFee chain parameter".into()))
    }

    /// TRX balance (sun) of an account by base58 address.
    pub fn balance_sun(&self, addr_b58: &str) -> Result<i64> {
        let v = self.post(
            "/wallet/getaccount",
            &serde_json::json!({ "address": addr_b58, "visible": true }),
        )?;
        Ok(v["balance"].as_i64().unwrap_or(0))
    }

    /// Free + delegated energy available to an account.
    pub fn energy_available(&self, addr_b58: &str) -> Result<u64> {
        let v = self.post(
            "/wallet/getaccountresource",
            &serde_json::json!({ "address": addr_b58, "visible": true }),
        )?;
        let limit = v["EnergyLimit"].as_u64().unwrap_or(0);
        let used = v["EnergyUsed"].as_u64().unwrap_or(0);
        Ok(limit.saturating_sub(used))
    }

    /// A constant call whose answer proves itself: the first `constant_result`
    /// that `proves` accepts, from whichever endpoint gives it.
    ///
    /// This is how a revealed secret is read (`secrets(id)` on the swap
    /// contract; the caller checks `sha256(s) == hashlock`). No endpoint can
    /// forge such an answer, only withhold it or lag behind - so there is no
    /// quorum here, and the opposite rule applies: every endpoint of the list
    /// is asked, the active ones at once, then the standbys, until one gives
    /// an answer that proves itself. `Ok(None)`: at least one answered, none
    /// with a proof. `Err`: nobody answered.
    ///
    /// Head state, not solidified: a secret is usable the instant it is seen,
    /// even if the claim that published it is later reorganised away.
    pub fn constant_call_proving(
        &self,
        owner_hex41: &str,
        contract_hex41: &str,
        function_selector: &str,
        param_hex: &str,
        proves: impl Fn(&str) -> bool,
    ) -> Result<Option<String>> {
        let req = Self::constant_req(
            owner_hex41,
            contract_hex41,
            function_selector,
            param_hex,
            false,
        );
        let word = |v: &Value| v["constant_result"][0].as_str().map(str::to_lowercase);
        let (answers, mut errors) = self.fan(&req, 0);
        let mut answered = !answers.is_empty();
        if let Some(hit) = answers
            .iter()
            .filter_map(|(_, v)| word(v))
            .find(|w| proves(w))
        {
            return Ok(Some(hit));
        }
        for c in self.standbys(&self.active()) {
            match self.ask(&c, &req) {
                Ok(v) => {
                    answered = true;
                    if let Some(hit) = word(&v).filter(|w| proves(w)) {
                        return Ok(Some(hit));
                    }
                }
                Err(e) => errors.push(e),
            }
        }
        if answered {
            Ok(None)
        } else {
            Err(LegError::Transport(
                errors
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| "no endpoints".into()),
            ))
        }
    }
}
