//! Typed message bodies — spec §8.
//!
//! The signed envelope, canonical JSON and BIP340 sign/verify live in
//! `pact-proto` (chain-agnostic) and are re-exported here so existing
//! `crate::messages::{Envelope, sign, verify, ...}` callers are unchanged.
//! This module keeps the *typed* bodies. `ChainRef` now names chains by
//! string `coin_id` (keyed into [`crate::registry`]); it serializes the id
//! under the wire key `asset` so pact-htlc-v1 bytes are unchanged.

use serde::{Deserialize, Serialize};

pub use pact_proto::envelope::{canonical_json, sign, signing_digest, verify, Envelope};

use crate::params::Network;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChainRef {
    /// Stable coin id ("btcx", "btc") keyed into the registry. Serialized as
    /// `asset` so pact-htlc-v1 wire bytes are unchanged — the value (the
    /// lowercase coin id) is exactly what the old `Asset` enum encoded to.
    #[serde(rename = "asset")]
    pub coin_id: String,
    pub network: Network,
}

/// Body of `init` (spec §8.3). All amounts are integer base units.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InitBody {
    pub protocol: String,
    /// Wire-compatibility epoch (see [`crate::wire_epoch`]); absent
    /// (pre-rc10 peers) parses as 1. The receiver rejects a mismatch
    /// up-front instead of failing mid-handshake.
    #[serde(default = "crate::board::default_wire")]
    pub wire: u32,
    pub chain_a: ChainRef,
    pub chain_b: ChainRef,
    pub amount_a: u64,
    pub amount_b: u64,
    pub hash_h: String,
    pub t1: u32,
    pub t2: u32,
    /// The maker's OWN confirmation depths — ADVISORY since wire v2 (rc12
    /// recut): the taker no longer adopts them (each side derives its own
    /// from local config, spec §7.3 per-side ownership); they exist so the
    /// taker's "waiting for them" display can show the depth the maker will
    /// actually act at. Out-of-band values are rejected as a foreseeable
    /// liveness stall.
    pub n_a: u32,
    pub n_b: u32,
    pub alice_refund_pubkey_a: String,
    pub alice_redeem_pubkey_b: String,
    /// Board offer this init fulfils, echoed back so the taker can match it
    /// to the exact pending take — required to run >1 swap with the same
    /// maker concurrently (C11). Optional for wire compat: direct (boardless)
    /// inits and pre-C11 makers omit it, and the taker falls back to matching
    /// by maker identity. `skip_serializing_if` keeps absent bodies signing /
    /// verifying byte-identically to the pre-C11 wire format.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offer_id: Option<String>,
    /// Fingerprints of the chain A / chain B coin definitions as the sender holds them
    /// (see `registry::ChainDef::fingerprint`). The receiver refuses a
    /// mismatch. Optional on the wire: a release from before fingerprints
    /// omits them, which is accepted for the coins of that era only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fp_a: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fp_b: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AcceptBody {
    /// Wire-compatibility epoch echoed back (see [`crate::wire_epoch`]);
    /// absent (pre-rc10 peers) parses as 1.
    #[serde(default = "crate::board::default_wire")]
    pub wire: u32,
    pub bob_redeem_pubkey_a: String,
    pub bob_refund_pubkey_b: String,
    /// The taker's OWN confirmation depths, advisory (wire v2, rc12 recut) —
    /// lets the maker's "waiting for them" display show the depth the taker
    /// will actually act at. `#[serde(default)]` only so a same-epoch body
    /// missing them fails the bounds check (not deserialization) with a
    /// readable error; the wire gate rejects old peers before this parses.
    #[serde(default)]
    pub n_a: u32,
    #[serde(default)]
    pub n_b: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FundedBody {
    /// "a" or "b".
    pub chain: String,
    pub txid: String,
    pub vout: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RedeemedBody {
    pub preimage: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AbortBody {
    pub reason: String,
}

// ---- v2 (pact-htlc-v2) message bodies (spec v2 §7) ----
// The signed envelope is shared with v1; only the bodies differ. `protocol`
// in InitV2Body is "pact-htlc-v2" — a party that doesn't recognise it aborts.

/// `init` (Alice → Bob): swap terms + Alice's keys + the adaptor point `T`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InitV2Body {
    pub protocol: String,
    /// Wire-compatibility epoch (see [`crate::wire_epoch`]); absent
    /// (pre-rc10 peers) parses as 1. The participant rejects a mismatch
    /// up-front — the alternative is a partial-signature failure deep in
    /// the MuSig2 handshake.
    #[serde(default = "crate::board::default_wire")]
    pub wire: u32,
    pub chain_a: ChainRef,
    pub chain_b: ChainRef,
    pub amount_a: u64,
    pub amount_b: u64,
    pub t1: u32,
    pub t2: u32,
    /// Full (33-byte compressed) MuSig2 signer keys, hex.
    pub alice_swap_a: String,
    pub alice_swap_b: String,
    /// x-only refund key for the leg Alice funds (A).
    pub alice_refund_a: String,
    /// Adaptor point `T = t·G`, compressed hex.
    pub adaptor_point: String,
    /// Alice's fresh core-wallet sweep address on chain B (where she redeems
    /// leg B). Communicated so both parties build the identical cooperative
    /// redeem tx AND the proceeds land in a spendable core wallet rather than a
    /// swap-key address. Empty = fall back to the deterministic swap-key
    /// destination (e.g. no node to ask for an address).
    pub alice_sweep_b: String,
    /// Cooperative-redeem feerates (sat/vB) the initiator picked from her live
    /// estimators at init, one per chain (A = the leg Bob redeems, B = the leg
    /// Alice redeems). Both parties build the redeem txs at exactly these rates
    /// so the MuSig2 sighashes match; the fee is committed into the adaptor
    /// signature and cannot be bumped, so the initiator over-provisions (M2).
    /// Required — an init without them is rejected (the participant also
    /// bounds-checks 1..=500 sat/vB).
    pub redeem_feerate_a: u64,
    pub redeem_feerate_b: u64,
    /// The initiator's OWN confirmation depths, advisory (wire v3, rc12
    /// recut): v2 depths were always per-side-local; these are exchanged so
    /// the participant's "waiting for them" display can show the depth the
    /// initiator will actually act at. `#[serde(default)]` so a same-epoch
    /// body missing them fails the bounds check with a readable error rather
    /// than a deserialization error; the wire gate rejects old peers first.
    #[serde(default)]
    pub n_a: u32,
    #[serde(default)]
    pub n_b: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offer_id: Option<String>,
    /// Fingerprints of the chain A / chain B coin definitions as the sender holds them
    /// (see `registry::ChainDef::fingerprint`). The receiver refuses a
    /// mismatch. Optional on the wire: a release from before fingerprints
    /// omits them, which is accepted for the coins of that era only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fp_a: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fp_b: Option<String>,
}

/// `accept` (Bob → Alice): Bob's keys — both parties can now build both legs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AcceptV2Body {
    /// Wire-compatibility epoch echoed back (see [`crate::wire_epoch`]);
    /// absent (pre-rc10 peers) parses as 1. The initiator gates on it so an
    /// old participant is refused before any funding is built.
    #[serde(default = "crate::board::default_wire")]
    pub wire: u32,
    pub bob_swap_a: String,
    pub bob_swap_b: String,
    pub bob_refund_b: String,
    /// Bob's fresh core-wallet sweep address on chain A (where he redeems leg
    /// A). See [`InitV2Body::alice_sweep_b`]. Empty = deterministic fallback.
    pub bob_sweep_a: String,
    /// The participant's OWN confirmation depths, advisory (wire v3, rc12
    /// recut) — see [`InitV2Body::n_a`].
    #[serde(default)]
    pub n_a: u32,
    #[serde(default)]
    pub n_b: u32,
}

/// `funding_ready` (each → other): the funding output, built but not yet
/// broadcast, so both redeem txs are determined (spec v2 §7).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FundingReadyV2Body {
    /// "a" or "b".
    pub chain: String,
    pub txid: String,
    pub vout: u32,
}

/// `nonces` (each → other): public nonces for both MuSig2 adaptor sessions,
/// hex-encoded.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NoncesV2Body {
    pub redeem_a_pubnonce: String,
    pub redeem_b_pubnonce: String,
}

/// `partial_sigs` (each → other): partial adaptor signatures for both sessions.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PartialSigsV2Body {
    pub redeem_a_partial: String,
    pub redeem_b_partial: String,
}
