//! Corkboard client + relay-based swap coordination.
//!
//! The board is a noticeboard (signed offers) plus a blind
//! store-and-forward relay. This module gives the engine a board-driven
//! handshake: the same protocol envelopes that travel as files in the
//! manual flow travel through the relay here, with two additions that are
//! coordination-layer only (not part of pact-htlc-v1):
//!
//! - `offer`  — a posted advert: amounts, network, timelock durations.
//! - `take`   — a taker's interest, echoing the maker's signed offer back
//!   so the maker can rebuild the terms statelessly and trustlessly.
//!
//! Flow (maker = Alice/initiator, taker = Bob/participant):
//!
//! ```text
//! maker  --offer-->  board  <--list--  taker
//! taker  --take----> relay  --------->  maker (verifies own offer sig)
//! maker  --init----> relay  --------->  taker (verifies terms == offer)
//! taker  --accept--> relay  --------->  maker → fund A → funded(a) → …
//! ```

use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

use crate::messages::{self, Envelope};
use crate::rpc::http_json;

// Relay sealing lives in pact-proto now; re-exported so existing
// `crate::board::{seal_envelope, open_envelope}` callers are unchanged.
pub use pact_proto::seal::{open_envelope, seal_envelope};

pub struct BoardClient {
    base: String,
}

impl BoardClient {
    pub fn new(base_url: &str) -> Self {
        Self {
            base: base_url.trim_end_matches('/').to_string(),
        }
    }

    pub fn post_offer(&self, offer: &Envelope) -> Result<String> {
        let reply = http_json(
            &format!("{}/v1/offers", self.base),
            Some(&serde_json::to_value(offer)?),
        )?;
        reply["offer_id"]
            .as_str()
            .map(str::to_string)
            .context("board returned no offer_id")
    }

    pub fn offers(&self) -> Result<Vec<Envelope>> {
        let reply = http_json(&format!("{}/v1/offers", self.base), None)?;
        Ok(serde_json::from_value(reply["offers"].clone()).unwrap_or_default())
    }

    pub fn revoke(&self, revocation: &Envelope) -> Result<()> {
        http_json(
            &format!("{}/v1/offers/revoke", self.base),
            Some(&serde_json::to_value(revocation)?),
        )?;
        Ok(())
    }

    /// Send a pre-sealed blob to `to` (x-only identity pubkey, hex)
    /// through the blind relay (seal with [`seal_envelope`]).
    pub fn relay_send_blob(&self, to: &str, blob: &str) -> Result<()> {
        http_json(
            &format!("{}/v1/relay", self.base),
            Some(&json!({ "to": to, "blob": blob })),
        )?;
        Ok(())
    }

    /// Fetch our raw mail newer than `since_id` (open with
    /// [`open_envelope`]). `poll` must be a signed `relay_poll` envelope
    /// (proves we own the recipient identity).
    pub fn relay_poll(&self, poll: &Envelope) -> Result<Vec<(i64, String)>> {
        let reply = http_json(
            &format!("{}/v1/relay/poll", self.base),
            Some(&serde_json::to_value(poll)?),
        )?;
        let mut out = Vec::new();
        for message in reply["messages"].as_array().cloned().unwrap_or_default() {
            let id = message["id"].as_i64().context("relay message without id")?;
            let blob = message["blob"]
                .as_str()
                .context("relay message without blob")?;
            out.push((id, blob.to_string()));
        }
        Ok(out)
    }
}

/// A transport the engine can post offers to and relay sealed messages
/// through. The HTTP Corkboard ([`BoardClient`]) is one impl; a Nostr
/// transport (`NostrBoard`) is another. The engine fans every operation out
/// across all configured boards and polls mail from each, so two parties
/// need only *one* board in common.
///
/// Everything crossing this trait is a transport-agnostic signed
/// [`Envelope`]; the relay carries opaque sealed blobs (see
/// [`seal_envelope`]). `relay_poll` returns `(cursor, blob)` pairs where
/// `cursor` is a per-board monotonic id the engine persists to avoid
/// reprocessing — for HTTP it is the board's autoincrement id; a Nostr
/// board mimics the same contract via a local autoincrement inbox.
///
/// Not `Send + Sync`: boards are built on demand and used synchronously
/// within one engine call (no await, no thread hop), and `NostrBoard`
/// borrows the engine's `Store` (whose rusqlite connection is `!Sync`).
pub trait Noticeboard {
    fn post_offer(&self, offer: &Envelope) -> Result<String>;
    fn offers(&self) -> Result<Vec<Envelope>>;
    fn revoke(&self, revocation: &Envelope) -> Result<()>;
    fn relay_send_blob(&self, to: &str, blob: &str) -> Result<()>;
    fn relay_send_authenticated(&self, envelope: &Envelope) -> Result<()> {
        self.relay_send_blob(
            envelope.body["to"].as_str().context("relay recipient")?,
            envelope.body["blob"].as_str().context("relay blob")?,
        )
    }

    fn relay_poll(&self, poll: &Envelope) -> Result<Vec<(i64, String)>>;

    /// Publish an encrypted-to-self swap-state snapshot for seed-only rescue
    /// (issue #54). Nostr-only — the HTTP board has no rescue channel, so the
    /// default is a no-op. The Nostr service maps `swap_id` to an OPAQUE
    /// replaceable-event tag (`snapshot_dtag`), so the swap_id never leaves the
    /// machine in the clear. `seq` ranks snapshots of the SAME swap (v2:
    /// accept 0, Signed 1) — stamped into the event's `created_at` so a
    /// later-state snapshot strictly replaces an earlier one even when both
    /// publish within the same second (an equal-created_at NIP-33 replacement
    /// ties by lowest id and could keep the STALE state).
    fn publish_snapshot(&self, _swap_id: &str, _sealed_blob: &str, _seq: u64) -> Result<()> {
        Ok(())
    }
    /// Tombstone a swap's snapshot on a terminal state so a rescued machine
    /// never resurrects it. Nostr-only; default no-op.
    fn tombstone_snapshot(&self, _swap_id: &str) -> Result<()> {
        Ok(())
    }
}

// Inherent methods stay (direct callers in pactd use a concrete
// `BoardClient`); the trait impl delegates to them. Inherent methods take
// resolution priority, so `BoardClient::post_offer` here is not recursive.
impl Noticeboard for BoardClient {
    fn post_offer(&self, offer: &Envelope) -> Result<String> {
        BoardClient::post_offer(self, offer)
    }
    fn offers(&self) -> Result<Vec<Envelope>> {
        BoardClient::offers(self)
    }
    fn revoke(&self, revocation: &Envelope) -> Result<()> {
        BoardClient::revoke(self, revocation)
    }
    fn relay_send_blob(&self, to: &str, blob: &str) -> Result<()> {
        BoardClient::relay_send_blob(self, to, blob)
    }
    fn relay_send_authenticated(&self, envelope: &Envelope) -> Result<()> {
        http_json(
            &format!("{}/v1/relay", self.base),
            Some(&serde_json::to_value(envelope)?),
        )?;
        Ok(())
    }
    fn relay_poll(&self, poll: &Envelope) -> Result<Vec<(i64, String)>> {
        BoardClient::relay_poll(self, poll)
    }
}

/// Body of an `offer` envelope. Timelocks are *durations*: the absolute
/// T1/T2 are fixed only when an `init` is actually created.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct OfferBody {
    pub protocol: String,
    /// Wire-compatibility epoch of `protocol` (see [`crate::wire_epoch`]).
    /// Signed with the body; absent (a pre-rc10 maker) parses as 1, so old
    /// v1 offers stay takeable and old v2 offers gate cleanly.
    #[serde(default = "default_wire")]
    pub wire: u32,
    pub network: String,
    pub give_asset: String,
    pub give_amount: u64,
    pub get_asset: String,
    pub get_amount: u64,
    pub t1_secs: u32,
    pub t2_secs: u32,
    pub ttl_secs: Option<u64>,
    /// Unix creation time, *inside the signed body* so expiry can be
    /// verified from the envelope alone (the board's listing TTL is
    /// only a courtesy).
    pub created: u64,
    /// Fingerprints of the give/get coin definitions as the sender holds them
    /// (see `registry::ChainDef::fingerprint`). The receiver refuses a
    /// mismatch. Optional on the wire: a release from before fingerprints
    /// omits them, which is accepted for the coins of that era only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub give_fp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub get_fp: Option<String>,
}

/// Absent `wire` on any wire body = epoch 1, the pre-rc10 era.
pub(crate) fn default_wire() -> u32 {
    1
}

impl OfferBody {
    pub fn expired(&self, now: u64) -> bool {
        now > self.created + self.ttl_secs.unwrap_or(24 * 3600)
    }
}

/// True when this build can actually trade on `offer`: a protocol name it
/// speaks AND exactly the wire epoch it speaks for that protocol (equal
/// epochs trade; anything else cannot complete a handshake). Board ingest
/// and the board listing HARD-DROP everything that fails this — a posting
/// from an incompatible release is dead weight on the corkboard, not
/// something to badge (1.0 board hygiene). A malformed body fails too.
pub fn offer_compatible(offer: &Envelope) -> bool {
    let Ok(body) = serde_json::from_value::<OfferBody>(offer.body.clone()) else {
        return false;
    };
    let known = body.protocol == crate::PROTOCOL_VERSION
        || body.protocol == crate::adaptor_swap::PROTOCOL_V2;
    known && body.wire == crate::wire_epoch(&body.protocol) && offer_coins_match(&body)
}

/// The network named in an offer body.
pub fn parse_network(name: &str) -> Result<crate::params::Network> {
    use crate::params::Network;
    match name {
        "regtest" => Ok(Network::Regtest),
        "testnet" => Ok(Network::Testnet),
        "mainnet" => Ok(Network::Mainnet),
        other => anyhow::bail!("unsupported network in offer: {other}"),
    }
}

/// For each of the offer's coins this build knows: does the maker define it
/// the way we do? (A coin we do not know at all is left to the take path,
/// which refuses it with a clear message.)
fn offer_coins_match(body: &OfferBody) -> bool {
    let Ok(network) = parse_network(&body.network) else {
        return false;
    };
    [
        (&body.give_asset, &body.give_fp),
        (&body.get_asset, &body.get_fp),
    ]
    .into_iter()
    .all(|(coin, fp)| {
        let chain = crate::messages::ChainRef {
            coin_id: coin.clone(),
            network,
        };
        // A coin this build does not know at all stays listed (taking it is
        // refused with a clear message); a known one must match.
        (crate::registry::get(coin).is_none() && !crate::engine::is_account_chain(&chain))
            || crate::engine::check_leg_fingerprint(&chain, fp.as_deref()).is_ok()
    })
}

impl OfferBody {
    /// Refuse the offer unless the maker defines both coins as we do.
    pub fn ensure_coins_match(&self, network: crate::params::Network) -> Result<()> {
        let chain = |coin: &str| crate::messages::ChainRef {
            coin_id: coin.to_string(),
            network,
        };
        crate::engine::check_leg_fingerprint(&chain(&self.give_asset), self.give_fp.as_deref())?;
        crate::engine::check_leg_fingerprint(&chain(&self.get_asset), self.get_fp.as_deref())
    }
}

/// Validate a `take` envelope and extract the maker's own offer from it.
/// The taker echoes the full signed offer, so the maker needs no local
/// state and cannot be tricked into different terms: the offer signature
/// is checked AND the identity must be the maker's own.
pub fn offer_from_take(take: &Envelope, our_identity: &str) -> Result<(Envelope, OfferBody)> {
    ensure!(take.msg_type == "take", "not a take envelope");
    messages::verify(take)?;
    let offer: Envelope = serde_json::from_value(take.body["offer"].clone())
        .context("take without embedded offer")?;
    ensure!(
        offer.msg_type == "offer",
        "embedded envelope is not an offer"
    );
    messages::verify(&offer)?;
    ensure!(
        offer.from == our_identity,
        "take echoes an offer signed by {} — not ours",
        offer.from
    );
    ensure!(take.swap_id == offer.swap_id, "take/offer id mismatch");
    let body: OfferBody =
        serde_json::from_value(offer.body.clone()).context("malformed offer body")?;
    ensure!(
        body.protocol == crate::PROTOCOL_VERSION
            || body.protocol == crate::adaptor_swap::PROTOCOL_V2,
        "offer protocol {} unsupported",
        body.protocol
    );
    Ok((offer, body))
}

/// Validate that an incoming `init` honors the terms of the offer the
/// taker took: identical amounts/assets and timelocks within tolerance of
/// the advertised durations (the maker fixes absolute times at init).
pub fn init_matches_offer(init_body: &Value, offer: &OfferBody, now: u64) -> Result<()> {
    let tol: i64 = 15 * 60; // clock skew + relay latency tolerance
    ensure!(
        init_body["amount_a"].as_u64() == Some(offer.give_amount),
        "init amount_a != offer"
    );
    ensure!(
        init_body["amount_b"].as_u64() == Some(offer.get_amount),
        "init amount_b != offer"
    );
    ensure!(
        init_body["chain_a"]["asset"].as_str() == Some(offer.give_asset.as_str())
            && init_body["chain_b"]["asset"].as_str() == Some(offer.get_asset.as_str()),
        "init assets != offer"
    );
    for (key, dur) in [("t1", offer.t1_secs), ("t2", offer.t2_secs)] {
        let t = init_body[key].as_u64().context("init missing timelock")? as i64;
        let expected = now as i64 + i64::from(dur);
        ensure!(
            (t - expected).abs() <= tol,
            "init {key} deviates from the offered duration by {}s",
            (t - expected).abs()
        );
    }
    Ok(())
}

#[cfg(test)]
mod wire_tests {
    use super::*;

    /// The wire epochs are PROTOCOL constants (rc10): absent `wire` on a
    /// pre-rc10 body parses as 1, v1 stays 1, v2 is 2. Changing an epoch is
    /// a deliberate flag-day — see `crate::wire_epoch`.
    #[test]
    fn wire_defaults_and_epochs() {
        let old: OfferBody = serde_json::from_value(serde_json::json!({
            "protocol": "pact-htlc-v1",
            "network": "regtest",
            "give_asset": "btcx",
            "give_amount": 1u64,
            "get_asset": "btc",
            "get_amount": 1u64,
            "t1_secs": 1u32,
            "t2_secs": 1u32,
            "ttl_secs": null,
            "created": 0u64,
        }))
        .expect("a pre-rc10 offer body (no `wire`) must still parse");
        assert_eq!(old.wire, 1);
        assert_eq!(crate::wire_epoch(crate::PROTOCOL_VERSION), crate::WIRE_V1);
        assert_eq!(
            crate::wire_epoch(crate::adaptor_swap::PROTOCOL_V2),
            crate::WIRE_V2
        );
        // rc12 recut: v1 1→2 (per-side confirmation depths), v2 2→3
        // (advisory n_a/n_b exchange). Bump these when the epochs move.
        assert_eq!(crate::WIRE_V1, 2);
        assert_eq!(crate::WIRE_V2, 3);
    }

    /// The coin fingerprints ride in the signed offer body: an offer whose
    /// maker defines a coin differently is dropped from the board and
    /// refused at take; one from before fingerprints (none sent) still
    /// trades the coins of that era; a coin we do not know is not judged.
    #[test]
    fn offer_coin_fingerprints_gate_the_board() {
        use crate::params::Network;
        let fp = |id: &str| crate::registry::fingerprint(id, Network::Regtest).unwrap();
        let env = |get: &str, give_fp: Option<String>, get_fp: Option<String>| {
            let body = OfferBody {
                protocol: crate::PROTOCOL_VERSION.into(),
                wire: crate::WIRE_V1,
                network: "regtest".into(),
                give_asset: "btcx".into(),
                give_amount: 1,
                get_asset: get.into(),
                get_amount: 1,
                t1_secs: 1,
                t2_secs: 1,
                ttl_secs: None,
                created: 0,
                give_fp,
                get_fp,
            };
            Envelope {
                v: 1,
                msg_type: "offer".into(),
                swap_id: "x".into(),
                from: "aa".repeat(32),
                body: serde_json::to_value(body).unwrap(),
                sig: String::new(),
            }
        };
        let body = |e: &Envelope| serde_json::from_value::<OfferBody>(e.body.clone()).unwrap();

        let good = env("btc", Some(fp("btcx")), Some(fp("btc")));
        assert!(offer_compatible(&good));
        assert!(body(&good).ensure_coins_match(Network::Regtest).is_ok());

        // Either leg defined differently → invisible and untakeable.
        for bad in [
            env("btc", Some("00".repeat(16)), Some(fp("btc"))),
            env("btc", Some(fp("btcx")), Some(fp("btcx"))),
        ] {
            assert!(!offer_compatible(&bad));
            assert!(body(&bad).ensure_coins_match(Network::Regtest).is_err());
        }
        // The same definition on another network is a different fingerprint.
        let wrong_net = crate::registry::fingerprint("btc", Network::Mainnet).unwrap();
        assert!(!offer_compatible(&env(
            "btc",
            Some(fp("btcx")),
            Some(wrong_net)
        )));

        // A maker from before fingerprints: no fields on the wire at all.
        let old = env("btc", None, None);
        assert!(old.body.get("give_fp").is_none() && old.body.get("get_fp").is_none());
        assert!(offer_compatible(&old));
        assert!(body(&old).ensure_coins_match(Network::Regtest).is_ok());

        // A coin this build does not know stays listed (the take path
        // refuses it with a clear message), but cannot be taken.
        let unknown = env("nope", Some(fp("btcx")), Some("ab".repeat(16)));
        assert!(offer_compatible(&unknown));
        assert!(body(&unknown).ensure_coins_match(Network::Regtest).is_err());
    }

    /// The board hard-drop: only offers speaking a protocol this build knows
    /// AT the exact epoch this build speaks pass; old releases' postings and
    /// unknown protocols are invisible, not badged.
    #[test]
    fn offer_compatible_gates_protocol_and_epoch() {
        let env = |proto: &str, wire: Option<u32>| {
            let mut body = serde_json::json!({
                "protocol": proto,
                "network": "regtest",
                "give_asset": "btcx", "give_amount": 1u64,
                "get_asset": "btc", "get_amount": 1u64,
                "t1_secs": 1u32, "t2_secs": 1u32,
                "ttl_secs": null, "created": 0u64,
            });
            if let Some(w) = wire {
                body["wire"] = serde_json::json!(w);
            }
            Envelope {
                v: 1,
                msg_type: "offer".into(),
                swap_id: "x".into(),
                from: "aa".repeat(32),
                body,
                sig: String::new(),
            }
        };
        assert!(offer_compatible(&env("pact-htlc-v1", Some(crate::WIRE_V1))));
        assert!(offer_compatible(&env(
            crate::adaptor_swap::PROTOCOL_V2,
            Some(crate::WIRE_V2)
        )));
        // A pre-rc10 posting (no `wire` = epoch 1) and any other epoch drift.
        assert!(!offer_compatible(&env("pact-htlc-v1", None)));
        assert!(!offer_compatible(&env(
            crate::adaptor_swap::PROTOCOL_V2,
            Some(1)
        )));
        // Unknown protocol names never pass, whatever epoch they claim.
        assert!(!offer_compatible(&env(
            "pact-htlc-v99",
            Some(crate::WIRE_V1)
        )));
        // A malformed body fails closed.
        let mut broken = env("pact-htlc-v1", Some(crate::WIRE_V1));
        broken.body = serde_json::json!({ "protocol": "pact-htlc-v1" });
        assert!(!offer_compatible(&broken));
    }
}
