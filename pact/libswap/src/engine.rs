//! The swap engine: drives one party's side of a swap through the spec §8
//! handshake and the §9 procedures. The CLI (and later pactd) is a thin
//! shell around this module.
//!
//! Phase 1 scope: regtest only (gate lifts per network as hardening
//! lands — PoCX testnet params are not even final yet), Core-RPC
//! backends, manual message transport.
//!
//! §6.3 compliance: the refund transaction is built and signed at funding
//! time, persisted in the swap record, and broadcast by [`Engine::tick`]
//! (pactd's scheduler) once the chain's MTP reaches T — no human present.
//! Rebuilding from seed + record remains the recovery fallback.

use anyhow::{bail, ensure, Context, Result};
use bitcoin::secp256k1::{PublicKey, SecretKey};
use bitcoin::{OutPoint, ScriptBuf};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::str::FromStr;
use std::sync::Mutex;

use crate::adaptor_swap::AdaptorState;
use crate::chain::{ChainBackend, MultiBackend, SendFee};
use crate::htlc::{extract_preimage, spend_items};
use crate::keys::{hash_preimage, swap_id, DeriveScope, PactSeed};
use crate::messages::{self, AbortBody, AcceptBody, ChainRef, Envelope, FundedBody, InitBody};
use crate::params::{ChainParams, Network};
use crate::registry;
use crate::store::{AdaptorSwapRecord, Store, SwapRecord};
use crate::swap::{
    build_redeem_tx, build_refund_tx, spend_fee_sat, Role, State, SwapParams, DUST_LIMIT_SAT,
    FUND_TX_VSIZE, HTLC_SPEND_SEQUENCE, REDEEM_TX_VSIZE, REFUND_TX_VSIZE,
};

pub struct Engine {
    pub store: Store,
    /// Per-coin chain-data backends, keyed by `coin_id` (Phase C). Each value
    /// is the comma-separated backend URL list a `MultiBackend` is built from;
    /// the first entry is the wallet-qualified Core-RPC URL that also funds
    /// swaps (funding wallet = core-rpc). Owned by Satchel (`satchel.json`) and
    /// passed in at launch; pactd holds no coin config of its own.
    pub coins: BTreeMap<String, String>,
    /// Per-coin confirmation depth (reorg-safety / finality), keyed by
    /// `coin_id`. The number of confirmations before a funding/redeem on that
    /// coin is treated as final — gates auto-redeem and completion in both v1
    /// and v2. A coin absent here falls back to [`default_confirmations`].
    /// Owned by Satchel (`satchel.json`, the Coins setup page) and passed in at
    /// launch, exactly like `coins`. Local safety policy, not consensus.
    pub coin_confirmations: BTreeMap<String, u32>,
    /// Corkboard base URL; enables the relay-based handshake (sync_board).
    pub board_url: Option<String>,
    /// Nostr relay URLs (comma-separated `wss://…`). When set, a
    /// `NostrBoard` joins the board fan-out alongside any HTTP corkboard;
    /// the async relay-pool service uses the URLs, the engine only touches
    /// the local `nostr_*` buffers (spec/protocol.md §8.8).
    pub nostr_relays: Option<String>,
    /// Lock our leg of a standard (v1) swap between two UTXO coins by itself
    /// once the swap is agreed. `pactd` sets this unless started with
    /// `--manual-fund`, which exists for tests and step-by-step command-line
    /// use (they call `fund` at the moment they choose). Adaptor swaps and
    /// swaps with an account leg never look at it: they always lock by
    /// themselves. What an automatic lock can cost: a counterparty who then
    /// never locks leaves our coins waiting for the refund timelock; an offer
    /// is one-shot, so that is bounded by what was offered.
    pub auto_fund: bool,
    /// Unified fee-bump policy (see [`crate::fee_policy`]). Loaded from this
    /// merchant's store at [`Engine::open`] (or the default if never set), and
    /// changed at runtime via [`Engine::set_fee_bump`] (pactd `setfeepolicy`).
    /// Defaults reproduce the historical hardcoded consts, so behaviour is
    /// unchanged until an operator overrides it.
    pub fee_bump: crate::fee_policy::FeeBumpPolicy,
    /// Live, in-memory progress snapshot per active swap (observability only —
    /// never ledger truth). Rebuilt every [`Engine::tick`] from the data the
    /// tick already gathers, and served verbatim by the `swapprogress` RPC so
    /// the UI shows confirmation depth + the latest scheduler action without a
    /// node call per poll. Ephemeral: empty after a restart until the next tick
    /// repopulates it.
    progress: Mutex<HashMap<String, SwapProgress>>,
    /// Per-coin nodeless (bdk) wallets, opened lazily by [`Engine::backend`]
    /// for coins configured with Electrum URLs only
    /// (docs/design/NODELESS_WALLET.md D2/D5). Stateful — sync position, revealed
    /// indexes, sqlite store — so it lives here rather than being rebuilt
    /// per backend construction.
    wallet_manager: crate::wallet_bdk::WalletManager,
    /// Long-lived Electrum connections, one per configured server (issue
    /// #87) — shared by every engine call and the per-coin sync workers
    /// instead of a fresh TCP+TLS handshake per call. Lazy + self-healing,
    /// so pooling never pins a dead socket.
    electrum_pool: crate::chain::ElectrumPool,
    /// Sticky per-coin choice of which configured Electrum servers are the
    /// ACTIVE views (issue #98). Everything not selected is cold standby:
    /// no pooled connection (the pool prunes it on the next `get`), no
    /// reads, promoted only when an active slot frees up — so a 10+-server
    /// list adds backup depth, never latency.
    server_set: crate::server_health::ServerSet,
    /// This install's per-machine seed-derivation scope (§1 of
    /// docs/design/MULTI_MACHINE_122.md) — stamped into every NEW swap record and used
    /// as the derivation salt for its initiator keys/preimage, and as the drive
    /// discriminator (`rec.derive_scope == machine_scope || adopted`). Loaded
    /// from the pactd data-dir root's `machine.json` and injected by the merchant
    /// registry so all merchants on one install share it. Defaults to
    /// [`DeriveScope::LEGACY`] for a bare `Engine::open` (harness/CLI/tests) —
    /// legacy means "no partition": new swaps derive on the pre-scope path and
    /// this machine drives every record, exactly as before scopes existed.
    pub machine_scope: crate::keys::DeriveScope,
    /// Swap-ids whose DRIVEN record has been reconciled against chain truth
    /// since this process started (#201: "first derive true status from chain,
    /// then continue driving"). Deliberately in-memory: it empties on restart,
    /// which IS the resume trigger — the first tick after boot reconciles every
    /// driven in-flight swap before its arms act on possibly-stale state. The
    /// steady-state anomaly triggers ([`Engine::request_reconcile`]) re-arm a
    /// swap whose tracked leg unexpectedly vanished.
    reconciled: Mutex<HashSet<String>>,
    /// Tier-L block-scan watermarks: `coin:outpoint` → the tip height when the
    /// last spend scan came up empty. The reconcile cadence retries an
    /// inconclusive swap every tick; the watermark makes each retry INCREMENTAL
    /// (only blocks since the last scan, with a small reorg overlap) instead of
    /// re-reading the whole range against the user's node. In-memory on
    /// purpose: a restart pays one full-range scan, then increments again.
    scan_tips: Mutex<HashMap<String, u64>>,
}

fn chain_params(chain: &ChainRef) -> Result<&'static ChainParams> {
    registry::lookup(&chain.coin_id, chain.network)
        .with_context(|| format!("unsupported chain {}/{:?}", chain.coin_id, chain.network))
}

/// Is this leg settled on an account chain (a contract HTLC) rather than by a
/// UTXO script — in a build that can swap account coins? Always `false` in the
/// default build, so every caller keeps its UTXO-only behaviour there.
pub(crate) fn is_account_chain(chain: &ChainRef) -> bool {
    cfg!(feature = "account-coins") && pact_coins::account::is_account_coin(&chain.coin_id)
}

/// The leg's coin is defined on its network: in the UTXO registry, or — for an
/// account leg — in the account catalog (which carries the token and HTLC
/// contracts there).
fn ensure_chain_known(chain: &ChainRef) -> Result<()> {
    if is_account_chain(chain) {
        pact_coins::account::account_lookup(&chain.coin_id, chain.network)
            .with_context(|| format!("unsupported chain {}/{:?}", chain.coin_id, chain.network))?;
        return Ok(());
    }
    chain_params(chain).map(|_| ())
}

/// Our fingerprint of a leg's coin definition, as carried in `init`: the UTXO
/// coin fingerprint, or the account coin's token fingerprint
/// (`protocol-tron.md` §7 — chain, token and HTLC contracts, finality, skew).
pub(crate) fn leg_fingerprint(chain: &ChainRef) -> Result<String> {
    if is_account_chain(chain) {
        return pact_coins::account::account_coin(&chain.coin_id)
            .and_then(|c| c.fingerprint(chain.network))
            .with_context(|| format!("unsupported chain {}/{:?}", chain.coin_id, chain.network));
    }
    registry::fingerprint(&chain.coin_id, chain.network)
}

/// Check the counterparty's fingerprint of a leg against ours. An account leg
/// has no legacy peers, so its fingerprint is mandatory: both sides must name
/// the same token and the same HTLC contract, or one would lock funds where
/// the other never looks.
pub(crate) fn check_leg_fingerprint(chain: &ChainRef, theirs: Option<&str>) -> Result<()> {
    if is_account_chain(chain) {
        let ours = leg_fingerprint(chain)?;
        ensure!(
            theirs == Some(ours.as_str()),
            "{} is defined differently on the two sides (token fingerprint {} here, {} there) \
             — both must run the same coin definition",
            chain.coin_id,
            ours,
            theirs.unwrap_or("none")
        );
        return Ok(());
    }
    registry::check_fingerprint(&chain.coin_id, chain.network, theirs)
}

/// The pubkey this party puts in a leg's handshake slot. A UTXO leg carries a
/// per-swap key (`utxo_key`, derived at the chain's coin type); an account leg
/// carries the seed's one wallet account key — the account that funds the leg
/// or receives its claim.
fn leg_handshake_pubkey(
    seed: &PactSeed,
    chain: &ChainRef,
    utxo_key: impl FnOnce(u32) -> Result<PublicKey>,
) -> Result<String> {
    #[cfg(feature = "account-coins")]
    if is_account_chain(chain) {
        return Ok(crate::account::account_wallet_pubkey(seed, &chain.coin_id)?.to_string());
    }
    let _ = seed;
    Ok(utxo_key(coin_of(chain)?)?.to_string())
}

/// Pair gate for a swap with an account leg: exactly one leg is an account
/// coin and the other is a UTXO chain that can carry a classic HTLC. The
/// account leg is contract-settled (HTLC only — never an adaptor swap).
fn ensure_mixed_pair_supported(chain_a: &ChainRef, chain_b: &ChainRef) -> Result<()> {
    let (account, utxo) = match (is_account_chain(chain_a), is_account_chain(chain_b)) {
        (true, false) => (chain_a, chain_b),
        (false, true) => (chain_b, chain_a),
        _ => bail!(
            "{}<->{}: a swap between two account coins is not supported",
            chain_a.coin_id,
            chain_b.coin_id
        ),
    };
    ensure_chain_known(account)?;
    let caps = registry::get(&utxo.coin_id)
        .with_context(|| format!("unknown coin {:?}", utxo.coin_id))?
        .capabilities;
    ensure!(
        registry::protocols_for(caps, caps).contains(&registry::Protocol::Htlc),
        "{}<->{}: {} cannot carry an HTLC",
        chain_a.coin_id,
        chain_b.coin_id,
        utxo.coin_id
    );
    Ok(())
}

/// Each leg's amount is large enough to be worth locking: a UTXO leg against
/// its chain's minimum (it must stay spendable above dust once fees are paid),
/// an account leg simply non-zero — its fees are paid in gas, never out of the
/// locked amount.
fn ensure_leg_values_viable_for(give: (&ChainRef, u64), get: (&ChainRef, u64)) -> Result<()> {
    if !is_account_chain(give.0) && !is_account_chain(get.0) {
        return crate::swap::ensure_leg_values_viable_on(
            (chain_params(give.0)?, give.1),
            (chain_params(get.0)?, get.1),
        );
    }
    for (chain, amount) in [give, get] {
        if is_account_chain(chain) {
            ensure_chain_known(chain)?;
            ensure!(amount > 0, "{} amount must be positive", chain.coin_id);
        } else {
            let params = chain_params(chain)?;
            crate::swap::ensure_leg_values_viable_on((params, amount), (params, amount))?;
        }
    }
    Ok(())
}

/// What the chain says about one leg of a mixed swap, whichever kind of leg
/// it is — the input of the takeover decision.
#[cfg(feature = "account-coins")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LegFact {
    Unfunded,
    /// Locked and unsettled; `true` once at the leg's confirmation target.
    Live(bool),
    /// Paid out with the preimage.
    Redeemed,
    /// Returned to its funder.
    Refunded,
}

/// Where a taken-over mixed swap resumes ([`mixed_takeover_target`]).
#[cfg(feature = "account-coins")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TakeoverTarget {
    /// Resume the driver at this state; its arms adopt what is on chain.
    Resume(State),
    /// Our UTXO settlement is on chain: adopt it as the final transaction
    /// and let the confirmation nurse bury it from this state.
    AdoptSettlement(State),
    /// Over, at a loss: the counterparty has our funding and our claim leg
    /// is gone. Nothing left to drive.
    Lost,
    /// Nothing on chain contradicts the record: leave it as it is.
    Keep,
}

/// The takeover decision for a swap with an account leg — a pure function of
/// both legs' chain facts. `claim`/`fund` are the legs this role claims and
/// funds (initiator: B and A; participant: A and B); `claim_is_utxo` says
/// which of the two is the UTXO leg. A follower's display state is not
/// trusted here: it reads "refunded" as soon as EITHER leg is refunded, while
/// our own leg may still be locked and waiting for its timelock.
#[cfg(feature = "account-coins")]
fn mixed_takeover_target(
    role: Role,
    claim_is_utxo: bool,
    claim: LegFact,
    fund: LegFact,
) -> TakeoverTarget {
    use LegFact::*;
    use TakeoverTarget::*;
    match (claim, fund) {
        // We were paid. A UTXO claim is adopted and buried; an account claim
        // is adopted by the claim arm itself (it reads the reveal on chain).
        (Redeemed, _) => match (claim_is_utxo, role) {
            (true, Role::Initiator) => AdoptSettlement(State::RedeemedB),
            (true, Role::Participant) => AdoptSettlement(State::Completed),
            (false, Role::Initiator) => Resume(State::FundedB),
            (false, Role::Participant) => Resume(State::RedeemedB),
        },
        // Our funding came back. A UTXO refund is adopted and buried; an
        // account refund is adopted by the refund arm.
        (_, Refunded) => match (claim_is_utxo, role) {
            // the fund leg is the OTHER leg
            (false, _) => AdoptSettlement(State::Refunded),
            (true, Role::Initiator) => Resume(State::FundedA),
            (true, Role::Participant) => Resume(State::FundedB),
        },
        // The counterparty holds the secret and took our funding; our claim
        // leg is still there — go and claim it.
        (Live(_), Redeemed) => Resume(State::FundedB),
        (Refunded | Unfunded, Redeemed) => Lost,
        (Live(_), Live(_)) => Resume(State::FundedB),
        // Only our own leg is locked: wait for the other, or for our timelock.
        (Refunded | Unfunded, Live(_)) => match role {
            Role::Initiator => Resume(State::FundedA),
            Role::Participant => Resume(State::FundedB),
        },
        // Only the counterparty's leg is locked (the participant's turn to fund).
        (Live(deep), Unfunded) => match role {
            Role::Participant if deep => Resume(State::FundedA),
            Role::Participant => Resume(State::Accepted),
            Role::Initiator => Keep,
        },
        (Refunded | Unfunded, Unfunded) => Keep,
    }
}

/// How far along a swap with an account leg is — the order in which
/// [`Engine::reconcile_driven_mixed`] lets the chain move a driven record:
/// forward only. Every way a swap ends shares the top rank.
#[cfg(feature = "account-coins")]
fn mixed_progress_rank(state: State) -> u8 {
    match state {
        State::Created => 0,
        State::Accepted => 1,
        State::FundedA => 2,
        State::FundedB => 3,
        State::RedeemedB => 4,
        State::Completed | State::Refunded | State::Aborted => 5,
    }
}

/// The wallet account of an account coin ([`Engine::account_wallet_view`]).
#[cfg(feature = "account-coins")]
#[derive(Debug, Clone)]
pub struct AccountWalletView {
    /// The account address in the chain's display form (TRON: `T…`).
    pub address: String,
    /// Token balance in base units (USDT: 6 decimals).
    pub token_balance: u128,
    /// Native gas balance in the chain's smallest unit (TRON: sun).
    pub gas_balance: u64,
    /// The account can pay the network fees of a swap right now - the same
    /// check that gates posting and taking.
    pub gas_ready: bool,
}

/// This party's MuSig2 signing inputs for one v2 redeem session.
struct LegSession {
    ctx: musig2::KeyAggContext,
    agg_point: musig2::secp::Point,
    my_point: musig2::secp::Point,
    my_scalar: musig2::secp::Scalar,
    _leg: crate::taproot::TaprootLeg,
}

/// Deterministic redeem sweep destination for a leg's claimer — the claimer's
/// swap key as P2TR, so both parties build the identical redeem tx. (Spec v2
/// note: production communicates a fresh core-wallet sweep address instead.)
fn adaptor_redeem_dest(chain: &ChainRef, claimer_swap: &PublicKey) -> Result<ScriptBuf> {
    let params = chain_params(chain)?;
    let xonly = claimer_swap.x_only_public_key().0;
    params.parse_address(&params.p2tr_address(&xonly)?)
}

/// Whether a v2 (adaptor) board offer is *possible* for this pair on this
/// network — both legs Taproot-capable and the adaptor allowed (built + not
/// mainnet-gated). This is "can it run v2", independent of what the default is.
fn adaptor_offer_allowed(give: &str, get: &str, network: Network) -> bool {
    let caps = |id: &str| registry::get(id).map(|c| c.capabilities);
    match (caps(give), caps(get)) {
        (Some(a), Some(b)) => {
            registry::protocols_for(a, b).contains(&registry::Protocol::Adaptor)
                && registry::adaptor_allowed(network)
        }
        _ => false,
    }
}

/// Protocol a board offer advertises by default. The whole suite defaults to
/// classic **HTLC (v1)** — auditable, battle-tested — whenever the pair supports
/// it. Only a Taproot-only pair (no HTLC) falls back to the v2 adaptor on
/// non-mainnet. v2 is otherwise opt-in: the maker pins it explicitly.
fn board_offer_protocol(give: &str, get: &str, network: Network) -> &'static str {
    let caps = |id: &str| registry::get(id).map(|c| c.capabilities);
    match (caps(give), caps(get)) {
        (Some(a), Some(b))
            if !registry::protocols_for(a, b).contains(&registry::Protocol::Htlc)
                && adaptor_offer_allowed(give, get, network) =>
        {
            crate::adaptor_swap::PROTOCOL_V2
        }
        _ => crate::PROTOCOL_VERSION,
    }
}

/// Resolve the protocol a new offer advertises. `None` uses the default
/// ([`board_offer_protocol`] — HTLC v1; v2 is opt-in); `Some` forces a choice
/// (a maker can opt into v2 for a Taproot pair). Forcing v2 on a pair/network
/// that can't run it is rejected.
fn resolve_offer_protocol(
    give: &str,
    get: &str,
    network: Network,
    forced: Option<&str>,
) -> Result<String> {
    match forced {
        None => Ok(board_offer_protocol(give, get, network).into()),
        Some(p) => {
            ensure!(
                p == crate::PROTOCOL_VERSION || p == crate::adaptor_swap::PROTOCOL_V2,
                "unknown offer protocol {p:?}"
            );
            if p == crate::adaptor_swap::PROTOCOL_V2 {
                ensure!(
                    adaptor_offer_allowed(give, get, network),
                    "{give}<->{get} cannot run v2 adaptor swaps on {network:?} (needs Taproot on both chains)"
                );
            }
            Ok(p.to_string())
        }
    }
}

/// A fresh CSPRNG nonce seed (spec v2 §3.2 — nonces are never seed-derived).
fn fresh_nonce_seed() -> [u8; 32] {
    use bitcoin::secp256k1::rand::RngCore;
    let mut s = [0u8; 32];
    bitcoin::secp256k1::rand::thread_rng().fill_bytes(&mut s);
    s
}

/// BIP32 coin-type for a chain leg (spec §4.1 `coin(c)`).
///
/// The **BTCX** asset is network-aware: mainnet keeps the registered per-asset
/// coin type, testnet/regtest use SLIP-44 `1'` (parity with Bitcoin Core and
/// Phoenix) — see [`crate::keys::btcx_coin_type`], the single source of truth.
/// Every other coin (BTC included) keeps its registry SLIP-44 mapping on all
/// networks.
fn coin_of(chain: &ChainRef) -> Result<u32> {
    if chain.coin_id == registry::BTCX.id {
        return Ok(crate::keys::btcx_coin_type(chain.network));
    }
    registry::bip32_coin_type(&chain.coin_id)
}

/// Gate for the **v1 HTLC** entry points (`offer`/`accept`): the pair must
/// resolve to classic HTLC (CLTV + segwit v0 on both legs). v2 adaptor swaps
/// don't come through here — they use `adaptor_init`/`adaptor_accept` and the
/// board autopilot, gated by [`ensure_adaptor_supported`]. This arm is only
/// reached for a (currently unshipped) Taproot-only pair, where the caller
/// should use the adaptor path instead.
fn ensure_pair_supported(chain_a: &ChainRef, chain_b: &ChainRef) -> Result<()> {
    if is_account_chain(chain_a) || is_account_chain(chain_b) {
        return ensure_mixed_pair_supported(chain_a, chain_b);
    }
    let caps_a = registry::get(&chain_a.coin_id)
        .with_context(|| format!("unknown coin {:?}", chain_a.coin_id))?
        .capabilities;
    let caps_b = registry::get(&chain_b.coin_id)
        .with_context(|| format!("unknown coin {:?}", chain_b.coin_id))?
        .capabilities;
    match registry::select_protocol(caps_a, caps_b) {
        Some(registry::Protocol::Htlc) => Ok(()),
        Some(registry::Protocol::Adaptor) => bail!(
            "{}<->{} resolves to a v2 adaptor swap — use the adaptor path \
             (adaptor_init/adaptor_accept or a pact-htlc-v2 board offer), not the HTLC offer",
            chain_a.coin_id,
            chain_b.coin_id
        ),
        None => bail!(
            "no supported swap protocol for {}<->{} (HTLC needs CLTV on both, adaptor needs Taproot on both)",
            chain_a.coin_id,
            chain_b.coin_id
        ),
    }
}

/// Ensure a pair can run a v2 adaptor swap: both legs Taproot-capable
/// (spec v2; see spec/protocol-v2.md).
fn ensure_adaptor_supported(chain_a: &ChainRef, chain_b: &ChainRef) -> Result<()> {
    let caps_a = registry::get(&chain_a.coin_id)
        .with_context(|| format!("unknown coin {:?}", chain_a.coin_id))?
        .capabilities;
    let caps_b = registry::get(&chain_b.coin_id)
        .with_context(|| format!("unknown coin {:?}", chain_b.coin_id))?
        .capabilities;
    ensure!(
        registry::protocols_for(caps_a, caps_b).contains(&registry::Protocol::Adaptor),
        "{}<->{} does not support adaptor swaps (both legs need Taproot)",
        chain_a.coin_id,
        chain_b.coin_id
    );
    for c in [chain_a, chain_b] {
        ensure!(
            registry::adaptor_allowed(c.network),
            "{}<->{}: v2 adaptor swaps are not available on {}",
            chain_a.coin_id,
            chain_b.coin_id,
            c.coin_id
        );
    }
    Ok(())
}

pub(crate) fn local_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock before 1970")
        .as_secs()
}

/// C8 — handshake / pre-funding stall timeout (seconds). After this long with
/// no progress we (a) drop a taker-side pending take the maker never answered
/// with an `init`, and (b) auto-abort a swap stuck in a pre-funding state
/// (`created`/`accepted`). Both are SAFE because nothing is locked on-chain
/// before funding — no funds can be lost, we are only tidying dead state. Kept
/// well inside the offer TTL (24h default) so a normal slow handshake is never
/// cut short. 15 minutes also matches `init_matches_offer`'s clock-skew
/// tolerance, so a take that times out here is one the maker could no longer
/// honour anyway.
pub(crate) const PRE_FUNDING_TIMEOUT_SECS: u64 = 15 * 60;

/// C8 test hook: `PACT_TEST_PREFUNDING_TIMEOUT_SECS` shrinks the pre-funding
/// window so the takeover e2e cells can observe the clean auto-abort without
/// waiting 15 wall-clock minutes (same pattern as
/// `PACT_TEST_OUTBOX_DRAIN_DELAY_MS`). Unset — i.e. production — this is
/// exactly `PRE_FUNDING_TIMEOUT_SECS`.
pub(crate) fn pre_funding_timeout_secs() -> u64 {
    std::env::var("PACT_TEST_PREFUNDING_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(PRE_FUNDING_TIMEOUT_SECS)
}

/// Meta-key prefix (§5): a followed swap we PURGED on deep terminal. Its shared
/// relay snapshot may still linger (only the owner tombstones it), so this memo
/// tells the rescue scan "already handled — do not re-import", preventing churn.
const PURGED_FOREIGN_PREFIX: &str = "purged_foreign:";
/// Meta-key prefix (§5): the chain tip height at which a followed swap was FIRST
/// observed with both legs resolved (spent). The reorg-safe purge waits until
/// the tip is ≥ finality-depth blocks past this before deleting the record.
/// Tier-L only since STATE_RECONSTRUCTION: history-capable backends measure
/// depth on the spend itself instead of tip drift.
const FOREIGN_RESOLVED_AT_PREFIX: &str = "foreign_resolved_at:";
/// Meta-key prefix: cached spend classification of a FOLLOWED leg
/// (`follow_spend:<swap_id>:<leg>` → [`FollowSpendCache`] JSON). Written once
/// a spend is CONFIRMED, so steady-state follow ticks cost one tip read
/// instead of a history scan; the terminal purge re-verifies FRESH from the
/// chain (reorg safety), so the cache can accelerate but never decide.
const FOLLOW_SPEND_PREFIX: &str = "follow_spend:";
/// Meta-key prefix: tip height at the last wallet-evidence scan of a FOLLOWED
/// leg that found nothing (`follow_wallet_tip:<swap_id>:<leg>`). Wallet scans
/// (#171: one `listsinceblock` + a `gettransaction` per wallet tx) re-run at
/// block cadence instead of every 30s tick while a tier-L leg stays
/// unresolved; a positive result is cached/persisted and ends the scanning.
const FOLLOW_WALLET_TIP_PREFIX: &str = "follow_wallet_tip:";

/// A followed leg's freshly discovered funding pointer (+ height when
/// confirmed), for the caller to persist as a status-only record update.
struct FollowLegHint {
    txid: String,
    vout: u32,
    height: Option<u64>,
}

/// The persisted shape behind [`FOLLOW_SPEND_PREFIX`] keys.
#[derive(serde::Serialize, serde::Deserialize)]
struct FollowSpendCache {
    /// The spending txid — kept for the activity trail / debugging.
    #[allow(dead_code)]
    txid: String,
    /// Spend block height (only CONFIRMED spends are cached).
    height: u64,
    kind: crate::reconstruct::SpendKind,
}

/// One followed leg's verdict, reduced to what the terminal decision needs.
enum LegVerdict {
    /// Chain error / no capable view — keep the record untouched, retry.
    Unknown,
    Unfunded,
    FundedLive {
        #[allow(dead_code)]
        confs: u64,
    },
    /// Funding existed and is spent (history-classified, depth measurable).
    Spent {
        kind: crate::reconstruct::SpendKind,
        spend_confs: u64,
    },
    /// Tier L: the recorded pointer vanished from the UTXO set — an
    /// unambiguous spend, but with no script history its depth is
    /// unknowable; terminal only via the legacy tip-drift buffer.
    ResolvedNoDepth,
}

/// Marker context for handshake errors that are DETERMINISTIC given the same
/// envelope — validation and parse failures that can never succeed on retry.
/// The relay loop gives up immediately on these (one clear event instead of
/// ten silent `relay-retry`s), and the taker's init path turns them into a
/// reasoned abort to the maker. Attached via [`permanent_err`], detected via
/// [`is_permanent`]. Born of the 2026-07-08 mainnet incident, where a
/// config-rejected init retried 10× invisibly and then reported "no init
/// within 900s" — an init that had arrived ten times.
#[derive(Debug)]
struct PermanentError;

impl std::fmt::Display for PermanentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("permanent handshake failure (will not retry)")
    }
}

/// Tag an error as [`PermanentError`] (deterministic — retrying is useless).
fn permanent_err(e: anyhow::Error) -> anyhow::Error {
    e.context(PermanentError)
}

/// Whether `err` carries the [`PermanentError`] marker anywhere in its chain.
fn is_permanent(err: &anyhow::Error) -> bool {
    err.downcast_ref::<PermanentError>().is_some()
}

/// `ensure!` whose failure is tagged [`PermanentError`] — for deterministic
/// validation of a received envelope (same input → same failure, retrying is
/// useless). Transient checks (chain/backend/seed access) keep plain
/// `ensure!`/`?` so the relay loop's retry still covers them.
macro_rules! ensure_permanent {
    ($cond:expr, $($arg:tt)*) => {
        if !($cond) {
            return Err(permanent_err(anyhow::anyhow!($($arg)*)));
        }
    };
}

/// Allowed confirmation-depth band for `chain` — spec §7.3 as amended for the
/// rc12 recut: floor **2** on mainnet/testnet (a single stale block is routine
/// on every chain, depth-2 reorgs are rare even at 2-min spacing; 0/1-conf
/// trading stays disallowed), cap **the chain default** (the trustless
/// standard is the maximum — anything deeper only stalls the swap toward its
/// timelocks). Regtest is exempt (§7.5): floor 1, uncapped, so the e2e suite
/// can drive arbitrary depths.
pub fn confirmation_bounds(params: &ChainParams) -> (u32, u32) {
    match params.network {
        Network::Regtest => (1, u32::MAX),
        _ => (2, default_confirmations(params)),
    }
}

/// The nominal confirmation depth an account leg carries in the handshake. The
/// real gate is the chain's finality rule (TRON: solid block), read through
/// the account `SwapLeg`.
const ACCOUNT_LEG_CONFS: u32 = 1;

/// Ensure a confirmation depth sits inside [`confirmation_bounds`] for its
/// chain. Used both for OUR values (backstop — [`Engine::confirmations_for`]
/// already clamps config into the band) and for the counterparty's advisory
/// values from init/accept (an out-of-band advertised depth is a foreseeable
/// liveness stall, rejected up-front).
fn ensure_confs_in_bounds(chain: &ChainRef, n: u32, leg: &str) -> Result<()> {
    if is_account_chain(chain) {
        // An account leg has no confirmation depth to negotiate: it is final at
        // the chain's finality rule. The slot carries the nominal 1.
        ensure!(
            n == ACCOUNT_LEG_CONFS,
            "{leg} for {} must be {ACCOUNT_LEG_CONFS} (finality is the chain's rule, got {n})",
            chain.coin_id
        );
        return Ok(());
    }
    let (floor, cap) = confirmation_bounds(chain_params(chain)?);
    ensure!(
        n >= floor && n <= cap,
        "spec §7.3: {leg} for {} must be within {floor}..={cap} (got {n}) — the chain default is the maximum",
        chain.coin_id
    );
    Ok(())
}

/// Spec §7.3 network-profile minimums (regtest is exempt, §7.5). Durations
/// are checked against the local clock at offer/accept time; confirmation
/// depths against the per-chain [`confirmation_bounds`]. Each side validates
/// only its OWN depths here — the counterparty's advisory copies are checked
/// separately where they arrive.
fn validate_profile(
    chain_a: &ChainRef,
    chain_b: &ChainRef,
    t1: u32,
    t2: u32,
    n_a: u32,
    n_b: u32,
) -> Result<()> {
    if chain_a.network == Network::Regtest {
        return Ok(());
    }
    check_timelock_profile(
        local_now(),
        t1,
        t2,
        locktime_skew(&chain_a.coin_id, chain_a.network),
        locktime_skew(&chain_b.coin_id, chain_b.network),
    )?;
    ensure_confs_in_bounds(chain_a, n_a, "N_A")?;
    ensure_confs_in_bounds(chain_b, n_b, "N_B")?;
    Ok(())
}

/// The timelock part of [`validate_profile`], against an explicit clock and
/// explicit per-chain lock-time skews.
fn check_timelock_profile(now: u64, t1: u32, t2: u32, skew_a: u64, skew_b: u64) -> Result<()> {
    // Guard the ordering BEFORE the `t1 - t2` subtraction below: without it a
    // caller with t2 >= t1 (e.g. a misconfigured offer builder) underflows the
    // u32 in release builds and wraps to a huge value that passes the ≥ 4h check,
    // silently accepting an inverted (unsafe) timelock ordering.
    ensure!(t2 < t1, "spec §7.1: T2 must be < T1");
    // A chain without BIP113 lets a miner confirm a time-locked refund up to
    // `locktime_skew_secs` before its locktime, so each timelock is
    // effectively that much earlier. This is the accept-side boundary: it
    // must demand the same widened profile `validate_offer_offsets_skewed`
    // demands of the maker, or a counterparty could hand us a swap whose
    // windows are shorter than they look.
    let min_t2_lead = 3 * 3600 + skew_b;
    ensure!(
        u64::from(t2) >= now + min_t2_lead,
        "spec §7.3: T2 must be at least {}h away (got {}s)",
        min_t2_lead / 3600,
        i64::try_from(u64::from(t2))
            .unwrap_or(0)
            .saturating_sub(now as i64)
    );
    let min_gap = min_timelock_gap(skew_a, skew_b);
    ensure!(
        u64::from(t1 - t2) >= min_gap,
        "spec §7.3: T1 − T2 must be ≥ {}h",
        min_gap / 3600
    );
    ensure!(
        u64::from(t1) <= now + 48 * 3600,
        "spec §7.3: T1 must be ≤ 48h away"
    );
    Ok(())
}

/// Minimum `T1 − T2` (spec §7.3: 4h), grown by chain A's lock-time skew.
/// The secret can be revealed as late as about T2 (an honest participant
/// refunds chain B only once its median time passes T2), while the
/// initiator's chain-A refund can confirm from `T1 − skew_a`: the
/// participant's window to claim chain A is `T1 − skew_a − T2`, whatever
/// chain B's skew is. (`_skew_b` moves the funding and reveal deadlines
/// instead — see [`action_margins_for`].)
fn min_timelock_gap(skew_a: u64, _skew_b: u64) -> u64 {
    4 * 3600 + skew_a
}

/// Spec §7.4 action-deadline margins — the lead-time before a timelock by
/// which a party must have *acted*, so the action confirms before the
/// counterparty's window opens. Returned as `(fund, reveal, redeem_a)`:
/// - `fund`: Bob must broadcast his chain-B funding no later than `T2 − 3h`.
/// - `reveal`: Alice must broadcast her chain-B redeem (revealing `s`) no
///   later than `T2 − 2h`; a redeem lingering past `T2` reveals `s` while Bob
///   can already refund chain B, letting him take *both* legs.
/// - `redeem_a`: once the secret is public, Bob claims any still-unspent leg A.
///
/// These are the normative flat numbers from the spec (calibrated for the
/// mainnet/testnet profile, accounting for BIP113 MTP lag + ~2h adversarial
/// skew, §7.2). Regtest is exempt (§7.5): the e2e suite drives swaps to
/// completion in seconds, so all margins are zero and behaviour is unchanged.
pub(crate) fn action_margins(network: Network) -> (u64, u64, u64) {
    if network == Network::Regtest {
        (0, 0, 0)
    } else {
        (3 * 3600, 2 * 3600, 3600)
    }
}

/// [`action_margins`] for a deadline against a timelock on `chain`,
/// widened by the chain's `locktime_skew_secs` (Pepecoin/Dogecoin: 2 h — no
/// BIP113, so a miner can confirm a time-locked refund up to 2 h before its
/// locktime by stamping the block in the future). Regtest stays exempt.
pub(crate) fn action_margins_for(chain: &ChainRef) -> (u64, u64, u64) {
    let (fund, reveal, redeem_a) = action_margins(chain.network);
    if chain.network == Network::Regtest {
        return (fund, reveal, redeem_a);
    }
    let skew = locktime_skew(&chain.coin_id, chain.network);
    (fund + skew, reveal + skew, redeem_a + skew)
}

/// How far ahead of its lock-time a refund on `chain` can confirm (0 on
/// BIP113 chains; regtest stays exempt like [`action_margins_for`]).
pub(crate) fn refund_skew(chain: &ChainRef) -> u64 {
    if chain.network == Network::Regtest {
        return 0;
    }
    locktime_skew(&chain.coin_id, chain.network)
}

/// The conservative "now" for a §7.4 action-deadline gate against a timelock
/// on one chain: the later of our NTP-synced wall clock and that chain's MTP.
/// MTP *lags* wall-clock (§7.2), so for a "stop acting in time" deadline,
/// trusting MTP alone is unsafe (it would let us act too late); taking the max
/// means neither a lagging chain nor a slow local clock can push us past the
/// deadline. Mirrors `coordination_now`'s philosophy, applied per-leg.
///
/// On regtest we keep the historical pure-MTP behaviour: the e2e chains start
/// with an MTP at the 2011 genesis time, and the suite relies on that lag, so
/// folding in the (2026) wall clock there would spuriously trip the gates.
pub(crate) fn deadline_clock(network: Network, local: u64, chain_mtp: u64) -> u64 {
    if network == Network::Regtest {
        chain_mtp
    } else {
        local.max(chain_mtp)
    }
}

/// Deadline-aware market estimate parameters for a **redeem** (spec §7.4
/// "MUST fee-bump aggressively"; issues #47/#48). Given the time remaining until
/// the redeem's confirm-by deadline, pick the estimator's `(conf_target,
/// conservative)`. The relaxed baseline is `funding_target` — the coin's
/// wall-clock-normalized ~30-min class ([`crate::chain::funding_conf_target_for`],
/// = 3 on Bitcoin) — NOT the old flat 6-block tier: a claim is the leg a human
/// is actively waiting on (the 2026-07-21 mainnet claim at the 6-econ rate
/// missed four slow blocks and settled 73 min after the reveal), and for v2 the
/// signing-time commitment can never be re-signed, so the baseline is also the
/// parent's committed rate. Escalation stretches earlier than the deadline
/// suggests because a single block can take an hour: the final `conf_target = 1`
/// band (notoriously flaky in Core, reserved for the last stretch) arms at 90
/// minutes, leaving the §7.4 margin behind it as a true reserve instead of the
/// primary buffer. A late redeem loses the leg, so the going fast rate is
/// value-justified insurance, not overpay (the value cap in `claim_feerate`
/// still bounds the absolute fee).
pub(crate) fn redeem_conf_target(remaining_secs: u64, funding_target: u16) -> (u16, bool) {
    match remaining_secs {
        r if r > 6 * 3600 => (funding_target, false), // relaxed: the ~30-min class
        r if r > 3 * 3600 => (3, true),               // closer: robust conservative estimate
        r if r > REDEEM_FINAL_BAND_SECS => (2, true), // closer still
        _ => (1, true), // final stretch: fastest, worth almost any fee
    }
}

/// The final escalation band of [`redeem_conf_target`] (90 min). Inside it the
/// bump CADENCE escalates too: once-per-block becomes every tick. Per-block
/// cadence bumps at the first tick of a block interval and then goes deaf for
/// the rest of it — a fee run-up inside a single (possibly hour-long) interval,
/// or the 2→1 band transition itself firing mid-block, would wait a full block
/// to be acted on, at exactly the moment the leg is on the line. The bump gate
/// (market must exceed what the tx pays, Rule-4-floored, value-capped) still
/// bounds the cost: a flat estimate stays a no-op at any cadence.
pub(crate) const REDEEM_FINAL_BAND_SECS: u64 = 90 * 60;

/// Is an action whose lead margin is `margin` still safe to broadcast at
/// conservative time `clock`, given absolute deadline `deadline`? True iff
/// `clock + margin < deadline`. Pure (no clock/backend) so the §7.4 timing
/// logic is unit-testable without a node.
pub(crate) fn action_safe(clock: u64, margin: u64, deadline: u32) -> bool {
    clock + margin < u64::from(deadline)
}

/// Sentinel returned when a leg-B reveal is refused for being within the §7.4
/// reveal-deadline window (now + margin ≥ T2). It is not a failure: the caller
/// catches it (via `downcast_ref`) and falls back to reclaiming its own leg A
/// once T1 matures. A typed error — not a string — so the mixed-swap tick arm
/// can distinguish "too late to safely reveal" from any other redeem error and
/// pick the refund fallback, exactly as the whole-swap arm's `refund_after`
/// does with its `Flow`.
#[derive(Debug)]
pub(crate) struct RevealDeadlinePassed {
    pub now: u64,
    pub t2: u32,
    pub margin: u64,
}

impl std::fmt::Display for RevealDeadlinePassed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "REFUSING to reveal: now {} is within {}h of T2 {} — revealing s now \
             risks losing both legs; wait for the T1 refund (spec §7.4)",
            self.now,
            self.margin / 3600,
            self.t2
        )
    }
}

impl std::error::Error for RevealDeadlinePassed {}

/// Spec §7.3/§7.4 sanity for an offer's *relative* timelock offsets (seconds
/// from the future take time), enforced when advertising/creating an offer so
/// we never publish a swap that the taker's accept-time `validate_profile`
/// would reject — or one that leaves no room for the §7.4 action margins.
/// Regtest is exempt (§7.5). The UI's Short/Medium/Long presets all satisfy
/// this; this guards the CLI and any future caller.
#[cfg(test)]
fn validate_offer_offsets(network: Network, t1_secs: u32, t2_secs: u32) -> Result<()> {
    validate_offer_offsets_skewed(network, t1_secs, t2_secs, 0, 0)
}

/// [`validate_offer_offsets`] with each chain's lock-time skew
/// (`SwapPolicy::locktime_skew_secs`; Pepecoin/Dogecoin 2 h). Bob's fund
/// deadline moves earlier by chain B's skew, and the T1 − T2 gap grows by how
/// much more chain A is skewed than chain B, so the participant keeps the
/// same redeem window as on BIP113 chains.
fn validate_offer_offsets_skewed(
    network: Network,
    t1_secs: u32,
    t2_secs: u32,
    skew_a: u64,
    skew_b: u64,
) -> Result<()> {
    ensure!(t2_secs < t1_secs, "spec §7.1: T2 must be < T1");
    if network == Network::Regtest {
        return Ok(());
    }
    let (fund_margin, _, _) = action_margins(network);
    let fund_margin = fund_margin + skew_b;
    ensure!(
        u64::from(t2_secs) >= fund_margin,
        "T2 must be ≥ {}h out so Bob can fund before the §7.4 deadline (got {}h)",
        fund_margin / 3600,
        t2_secs / 3600
    );
    let min_gap = min_timelock_gap(skew_a, skew_b);
    ensure!(
        u64::from(t1_secs - t2_secs) >= min_gap,
        "spec §7.3: T1 − T2 must be ≥ {}h (got {}h)",
        min_gap / 3600,
        (t1_secs - t2_secs) / 3600
    );
    Ok(())
}

/// The lock-time skew of a coin on a network (0 if unknown).
fn locktime_skew(coin_id: &str, network: Network) -> u64 {
    if cfg!(feature = "account-coins") {
        if let Some(p) = pact_coins::account::account_lookup(coin_id, network) {
            return p.locktime_skew_secs;
        }
    }
    chain_params(&ChainRef {
        coin_id: coin_id.to_string(),
        network,
    })
    .map(|p| crate::registry::swap_policy(p).locktime_skew_secs)
    .unwrap_or(0)
}

/// Min-relay floor (sat/vB) for the cooperative-redeem feerate negotiated into
/// the init. The committed redeem can't be RBF'd but IS CPFP-bumpable, so we
/// commit at market with no over-provision and let this floor (and the nurse)
/// catch the bottom. On regtest the node can't estimate, so the redeem lands on
/// market's fallback (≈1), i.e. this floor.
pub(crate) const MIN_REDEEM_FEERATE: u64 = 1;

// The v2 cooperative redeem is committed at live market and can't be RBF'd; the
// deadline-aware CPFP child lifts it if the market rises (no over-provision knob).

/// Upper bound on a negotiated redeem feerate (sat/vB) — the **protocol** bound
/// (spec v2 §5), distinct from the local `FeeBumpPolicy::max_feerate_sat_vb` bump
/// ceiling (which happens to equal it). Caps the initiator's committed rate AND
/// lets the participant reject an init that sets an absurd rate to grief the
/// counterparty (whose redeem fee would eat its output). Matches the estimator's
/// own clamp.
pub(crate) const MAX_REDEEM_FEERATE: u64 = 500;

/// Fallback redeem feerate for non-regtest when the initiator has no live
/// estimator to ask — conservative, but not catastrophically low.
const ADAPTOR_REDEEM_FEERATE_FALLBACK: u64 = 20;

// Funding-fee headroom for the pre-flight fundability gate
// ([`Engine::ensure_can_fund`]). The funding tx is the ONLY wallet-funded action
// in a swap — redeem/refund/bump fees all come out of the output being spent,
// never the spendable balance, but funding draws it. So above the bare swap amount
// we reserve the worst-case funding fee: the ceiling a funding bump would chase,
// `ceiling = min(reservation_mult × live feerate, max_feerate_sat_vb)`, times
// FUNDING_VSIZE_EST. The reservation multiplier is now
// `FeeBumpPolicy::funding.reservation_mult` (default 3); see crate::fee_policy.
/// Padded vsize (vB) of a typical funding tx (1–2-in, 2-out segwit) used to turn
/// the ceiling feerate into a sat reserve. Over-estimated so the reserve is never
/// short.
const FUNDING_VSIZE_EST: u64 = 250;
/// Feerate (sat/vB) assumed for the headroom when the live estimator can't be
/// reached. Also the floor of the ceiling clamp.
const FUNDING_FEERATE_FALLBACK: u64 = 20;

/// Estimated vsize of the self-funded CPFP child that bumps a stuck cooperative
/// redeem (v2+): a 1-in (wallet-owned sweep output) 1-out wallet tx. Slightly
/// over-estimated so the realised package feerate meets or beats the target.
pub(crate) const CPFP_CHILD_VSIZE: u64 = 150;

/// The child fee (sat) that lifts a stuck cooperative redeem's PACKAGE feerate
/// to `target` sat/vB, or `None` when the parent already pays at least `target`
/// on its own (nothing to bump). `parent_fee` is the redeem's committed fee;
/// the package spans both vsizes. The child pays **exactly** the top-up needed
/// to reach `target` — no minimum-fee floor: we bump to market, and the caller's
/// dust check (`child_value > DUST_LIMIT_SAT`) already rejects an output too
/// small to fund the child. The committed redeem fee can't be RBF'd, so a child
/// is the only lever — see spec/protocol-v2.md. Pure, so the CPFP fee policy is
/// unit-testable without a node.
pub(crate) fn cpfp_child_fee_kvb(
    parent_fee: u64,
    parent_vsize: u64,
    target_kvb: u64,
) -> Option<u64> {
    let parent_feerate_kvb = parent_fee.saturating_mul(1000) / parent_vsize.max(1);
    if target_kvb <= parent_feerate_kvb {
        return None; // the parent already clears the target unaided
    }
    let package_vsize = parent_vsize + CPFP_CHILD_VSIZE;
    // sat/kvB × vsize → sat, rounded UP so the realised package feerate meets
    // (never undershoots) the target at the estimator's native resolution.
    let desired_package_fee = target_kvb.saturating_mul(package_vsize).div_ceil(1000);
    Some(desired_package_fee.saturating_sub(parent_fee))
}

/// The sat/kvB rate the v1 funding RBF nurse should bump to, or `None` when the
/// market hasn't risen above what the funding already pays (no bump warranted).
/// All inputs sat/kvB (the estimator's native resolution) — so `old_feerate_kvb`
/// is the funding tx's TRUE feerate (fee×1000/vsize), never truncated to a whole
/// sat/vB. The offered rate is floored to `old + incr`: a BIP125 replacement must
/// beat the old feerate by the node's incremental relay fee (Rule 4), and the
/// old code's whole-sat/vB offer landed just below the node's fractional minimum
/// (a 1.004 sat/vB tx, offered "2", needed 2.004) and re-offered the same value
/// every tick → funding stranded for blocks. Pure, so that floor is unit-tested.
pub(crate) fn funding_bump_rate_kvb(
    old_feerate_kvb: u64,
    market_kvb: u64,
    incr_kvb: u64,
    ceiling_kvb: u64,
    reservation_mult: u64,
) -> Option<u64> {
    // Chase market, bounded by the policy ceiling AND the funds-gate reservation
    // (× old_feerate, the headroom that gate set aside).
    let target_kvb = market_kvb
        .min(ceiling_kvb)
        .min(reservation_mult.saturating_mul(old_feerate_kvb));
    if target_kvb <= old_feerate_kvb {
        return None; // market hasn't risen above what we already pay
    }
    Some(target_kvb.max(old_feerate_kvb.saturating_add(incr_kvb)))
}

/// The output index of `tx` paying the HTLC `(spk, amount)` — where a funding
/// replacement left the lock. An RBF keeps the HTLC output byte-identical
/// (same script, same value) but its INDEX can move (the bump re-funds itself
/// from change), so the bookkeeping must re-locate it on the replacement's
/// own outputs. Script AND value must both match, mirroring
/// `locate_funding`'s verification. Pure, so it is unit-testable.
pub(crate) fn htlc_vout_in(tx: &bitcoin::Transaction, spk: &ScriptBuf, amount: u64) -> Option<u32> {
    tx.output
        .iter()
        .position(|o| o.script_pubkey == *spk && o.value.to_sat() == amount)
        .map(|i| i as u32)
}

/// Default confirmation requirement per chain — the fallback when the operator
/// hasn't set a per-coin depth (see [`Engine::confirmations_for`]): regtest → 1;
/// fast chains (<5-min blocks, e.g. BTCX's 2-min spacing) → 10; slower chains
/// (≥5-min blocks, e.g. Bitcoin's 10-min) → 6, the classic Bitcoin finality rule.
pub fn default_confirmations(chain: &ChainParams) -> u32 {
    // A per-chain default from the coin pack wins (Pepecoin/Dogecoin:
    // 1-minute blocks on small/merged-mined chains need far more than 10).
    default_confirmations_with(chain, crate::registry::swap_policy(chain))
}

/// [`default_confirmations`] with the chain's swap policy given explicitly.
fn default_confirmations_with(chain: &ChainParams, policy: crate::registry::SwapPolicy) -> u32 {
    if chain.network != Network::Regtest {
        if let Some(n) = policy.default_confirmations {
            return n;
        }
    }
    match (chain.network, chain.target_spacing_secs < 300) {
        (Network::Regtest, _) => 1,
        (_, true) => 10,
        (_, false) => 6,
    }
}

/// The progress phase a maker (initiator) surfaces while in the v2 `Signed`
/// state. Pure (no chain I/O) so the two-phase display is unit-testable.
///
/// Leg B's funding txid is BUILT at accept, so it exists from the moment we
/// reach `Signed` — but the taker only BROADCASTS leg B once our leg A is
/// `n_a`-deep (`adaptor_leg_a_confirmed`). The phase must therefore be driven by
/// OBSERVATION of the output, never by the txid merely being set: until leg B
/// is seen on the network the honest wait is our own leg A burying, not the
/// taker's lock. `leg_b_seen` is `None` until the leg-B outpoint is visible;
/// the mempool counts as `Some(0)` — v1's maker flips to `their_lock` on the
/// taker's `funded` message at broadcast time, so gating v2 on the first
/// confirmation instead made it lag v1 by exactly one block. `leg_a_confs` is
/// `None` when our leg-A funding isn't recorded yet.
#[derive(Debug, PartialEq, Eq)]
enum MakerSignedPhase {
    /// Leg B is observed (mempool or deeper), burying toward `n_b` → "their
    /// lock confirming".
    TheirLockB,
    /// Leg B not observed yet; our leg A buries toward `n_a` → "your lock confirming".
    OurLockA,
    /// Our leg A is `n_a`-deep; now awaiting the taker's leg-B broadcast.
    AwaitingLock,
    /// Nothing of ours is on-chain to anchor a count to yet.
    AwaitingLockUnanchored,
}

fn maker_signed_phase(
    leg_b_seen: Option<u32>,
    leg_a_confs: Option<u32>,
    n_a: u32,
) -> MakerSignedPhase {
    if leg_b_seen.is_some() {
        MakerSignedPhase::TheirLockB
    } else {
        match leg_a_confs {
            Some(c) if c < n_a => MakerSignedPhase::OurLockA,
            Some(_) => MakerSignedPhase::AwaitingLock,
            None => MakerSignedPhase::AwaitingLockUnanchored,
        }
    }
}

fn parse_pubkey(hex_key: &str, what: &str) -> Result<PublicKey> {
    PublicKey::from_str(hex_key).with_context(|| format!("invalid pubkey for {what}"))
}

fn parse_hash(hex_hash: &str) -> Result<[u8; 32]> {
    hex::decode(hex_hash)
        .ok()
        .and_then(|b| <[u8; 32]>::try_from(b).ok())
        .context("hash_h must be 32 bytes of hex")
}

/// Swap key for a v1 record (spec §4.2): the initiator's rides its local BIP32
/// counter (`hash_h` — and so the swap id — derive from the deterministic
/// preimage at that index); the participant's is anchored to `hash_h` itself,
/// which it knows before deriving any key and which sits in both on-chain HTLC
/// scripts — so it is re-derivable from the chain alone, with no counter to
/// collide across machines sharing the seed.
fn v1_swap_key(seed: &PactSeed, rec: &SwapRecord, coin: u32) -> Result<SecretKey> {
    match rec.swap_index {
        // Re-derive under the swap's ORIGINATING scope (immutable salt, §1), so
        // an adopted foreign swap re-derives the same keys the maker did.
        Some(i) => seed.swap_secret_key(coin, DeriveScope(rec.derive_scope), i),
        None => seed.swap_secret_key_anchored(coin, &parse_hash(&rec.hash_h)?),
    }
}

/// The v2 participant's key anchor: the compressed adaptor point `T` — the
/// value the v2 swap id itself is derived from (spec v2 §3.3).
fn v2_anchor(rec: &AdaptorSwapRecord) -> Result<[u8; 33]> {
    Ok(parse_pubkey(&rec.adaptor_point, "adaptor point")?.serialize())
}

/// Swap (MuSig2 signer) key for a v2 record — the v2 analog of [`v1_swap_key`].
fn v2_swap_key(seed: &PactSeed, rec: &AdaptorSwapRecord, coin: u32) -> Result<SecretKey> {
    match rec.swap_index {
        Some(i) => seed.swap_secret_key(coin, DeriveScope(rec.derive_scope), i),
        None => seed.swap_secret_key_anchored(coin, &v2_anchor(rec)?),
    }
}

/// Refund (CLTV tapleaf) key for a v2 record — same counter/anchored split.
fn v2_refund_key(seed: &PactSeed, rec: &AdaptorSwapRecord, coin: u32) -> Result<SecretKey> {
    match rec.swap_index {
        Some(i) => seed.refund_secret_key(coin, DeriveScope(rec.derive_scope), i),
        None => seed.refund_secret_key_anchored(coin, &v2_anchor(rec)?),
    }
}

/// One decoded rescue snapshot (#54) — either protocol's record.
enum RescuedRecord {
    V1(Box<SwapRecord>),
    V2(Box<AdaptorSwapRecord>),
}

impl RescuedRecord {
    fn swap_id(&self) -> &str {
        match self {
            Self::V1(r) => &r.swap_id,
            Self::V2(r) => &r.swap_id,
        }
    }

    /// Terminal snapshots are never adopted — a missed tombstone is harmless.
    fn terminal(&self) -> bool {
        match self {
            Self::V1(r) => matches!(r.state, State::Completed | State::Refunded | State::Aborted),
            Self::V2(r) => matches!(
                r.state,
                AdaptorState::Completed | AdaptorState::Refunded | AdaptorState::Aborted
            ),
        }
    }

    /// The scope this snapshot's swap was derived under (§1).
    fn derive_scope(&self) -> u64 {
        match self {
            Self::V1(r) => r.derive_scope,
            Self::V2(r) => r.derive_scope,
        }
    }

    /// Force `adopted = false` on import (§1 invariant — must NEVER travel): an
    /// adopter re-publishes snapshots as it drives, so an imported snapshot may
    /// carry `adopted = true`; honoring it would let a third machine drive with
    /// no confirm. Whether *we* drive an imported record is decided locally
    /// (own scope → yes; foreign → follow until an explicit take-over sets
    /// `adopted`), never by the snapshot.
    fn with_adopted_cleared(self) -> Self {
        match self {
            Self::V1(mut r) => {
                r.adopted = false;
                Self::V1(r)
            }
            Self::V2(mut r) => {
                r.adopted = false;
                Self::V2(r)
            }
        }
    }
}

/// How far back the account-coin activity list reaches.
#[cfg(feature = "account-coins")]
const ACCOUNT_HISTORY_ROWS: usize = 50;

impl Engine {
    pub fn open(
        data_dir: &Path,
        passphrase: Option<&str>,
        coins: BTreeMap<String, String>,
    ) -> Result<Self> {
        let store = Store::open(data_dir, passphrase)?;
        // A previously CLI/RPC-set policy survives restart; else the default.
        let fee_bump = store.fee_policy()?.unwrap_or_default();
        Ok(Self {
            store,
            coins,
            coin_confirmations: BTreeMap::new(),
            board_url: None,
            nostr_relays: None,
            auto_fund: false,
            fee_bump,
            progress: Mutex::new(HashMap::new()),
            wallet_manager: crate::wallet_bdk::WalletManager::new(data_dir),
            electrum_pool: crate::chain::ElectrumPool::new(),
            server_set: crate::server_health::ServerSet::new(),
            // Bare open = no partition (legacy scope). pactd's registry injects
            // the install's real machine.json scope after construction.
            machine_scope: crate::keys::DeriveScope::LEGACY,
            reconciled: Mutex::new(HashSet::new()),
            scan_tips: Mutex::new(HashMap::new()),
        })
    }

    /// Whether THIS machine drives `(derive_scope, adopted)` — the drive rule of
    /// §1/§5 (docs/design/MULTI_MACHINE_122.md): a record is driven when its scope is
    /// ours OR it has been explicitly adopted. A LEGACY machine scope (bare
    /// `Engine::open` — harness/CLI, no `machine.json`) drives everything, so the
    /// unpartitioned single-machine path behaves exactly as before. A followed
    /// record (foreign scope AND not adopted) is observed-only, never driven.
    pub fn drives(&self, derive_scope: u64, adopted: bool) -> bool {
        self.machine_scope.is_legacy() || adopted || derive_scope == self.machine_scope.0
    }

    /// Whether `swap_id` names a record this machine only FOLLOWS (holds, but
    /// does not drive — §5). False when we hold no such record at all, so
    /// callers can use it as a pure "is this another machine's swap" gate.
    fn followed_locally(&self, swap_id: &str) -> bool {
        if let Ok(r) = self.store.get(swap_id) {
            return !self.drives(r.derive_scope, r.adopted);
        }
        if let Ok(r) = self.store.get_adaptor(swap_id) {
            return !self.drives(r.derive_scope, r.adopted);
        }
        false
    }

    /// The single choke point every swap-tx broadcast funnels through (§3/§5 of
    /// docs/design/MULTI_MACHINE_122.md). A **followed** record (foreign scope AND not
    /// adopted) must never sign or broadcast — it is another machine's swap that
    /// we only observe; broadcasting for it would double-drive. Keyed on the
    /// drive decision, so an *adopted* foreign-scope swap (taken over behind the
    /// confirm) still broadcasts. Routing already keeps followed records out of
    /// `tick_one`, but putting the refusal at this lowest layer means no bug in
    /// any of the ~12 scattered redeem/refund/bump/nurse/rescue broadcast sites
    /// can let a follower broadcast. (Funding uses `wallet_send`, gated
    /// separately at its own site — see `fund`/`adaptor_fund`.)
    fn broadcast_swap_tx(
        &self,
        derive_scope: u64,
        adopted: bool,
        swap_id: &str,
        backend: &MultiBackend,
        tx: &bitcoin::Transaction,
    ) -> Result<bitcoin::Txid> {
        ensure!(
            self.drives(derive_scope, adopted),
            "refusing to broadcast for swap {swap_id}: it belongs to another machine \
             (followed, not driven) — take it over first if that machine is stopped"
        );
        backend.broadcast(tx)
    }

    fn reject_v1_claim(&self, rec: &SwapRecord, error: &anyhow::Error) -> Result<bool> {
        if rec.role != Role::Participant
            || rec.state != State::Completed
            || !crate::chain::is_inputs_spent(error)
        {
            return Ok(false);
        }
        self.abandon_v1_claim(rec)?;
        Ok(true)
    }

    fn abandon_v1_claim(&self, rec: &SwapRecord) -> Result<()> {
        let mut updated = rec.clone();
        updated.state = State::FundedB;
        updated.final_txid = None;
        updated.final_tx_hex = None;
        updated.settled = false;
        self.store.put(&updated)?;
        self.store
            .meta_del(&format!("claim_pending:{}", rec.swap_id))?;
        self.request_reconcile(&rec.swap_id);
        Ok(())
    }

    fn reject_v2_claim(&self, rec: &AdaptorSwapRecord, error: &anyhow::Error) -> Result<bool> {
        if rec.role != Role::Participant
            || rec.state != AdaptorState::Completed
            || !crate::chain::is_inputs_spent(error)
        {
            return Ok(false);
        }
        self.abandon_v2_claim(rec)?;
        Ok(true)
    }

    fn abandon_v2_claim(&self, rec: &AdaptorSwapRecord) -> Result<()> {
        let mut updated = rec.clone();
        updated.state = AdaptorState::Signed;
        updated.final_txid_a = None;
        updated.final_tx_a_hex = None;
        updated.settled = false;
        self.store.put_adaptor(&updated)?;
        self.store
            .meta_del(&format!("claim_pending:{}", rec.swap_id))?;
        self.request_reconcile(&rec.swap_id);
        Ok(())
    }

    fn broadcast_adaptor_claim(
        &self,
        rec: &AdaptorSwapRecord,
        backend: &MultiBackend,
        tx: &bitcoin::Transaction,
    ) -> Result<bitcoin::Txid> {
        ensure!(
            self.drives(rec.derive_scope, rec.adopted),
            "cannot broadcast a followed swap"
        );
        match self.broadcast_swap_tx(rec.derive_scope, rec.adopted, &rec.swap_id, backend, tx) {
            Ok(id) => Ok(id),
            Err(parent_error) => {
                if crate::chain::is_inputs_spent(&parent_error) {
                    return Err(parent_error);
                }
                let amount = if rec.role == Role::Initiator {
                    rec.amount_b
                } else {
                    rec.amount_a
                };
                match self.adaptor_cpfp_bump(backend, tx, amount, 1, true, true) {
                    Ok(Some(_)) => Ok(tx.compute_txid()),
                    _ => Err(parent_error.context("claim relay failed, including package rescue")),
                }
            }
        }
    }

    /// Update the live fee-bump policy and persist it for this merchant (pactd
    /// `setfeepolicy`). Validated before it takes effect; the persisted value is
    /// reloaded on the next [`Engine::open`].
    pub fn set_fee_bump(&mut self, policy: crate::fee_policy::FeeBumpPolicy) -> Result<()> {
        let policy = policy.validated()?;
        self.store.set_fee_policy(&policy)?;
        self.fee_bump = policy;
        Ok(())
    }

    fn backend(&self, chain: &ChainRef) -> Result<MultiBackend> {
        // Account-chain (contract-settled) coins have no UTXO ChainBackend: they
        // settle through the account `SwapLeg` path, not a MultiBackend. Guard
        // the choke point so the ~60 callers of `backend()` fail clearly rather
        // than with a confusing "unsupported chain" from `chain_params`. The
        // account leg is built via `crate::account::build_tvm_leg`, driven from
        // `tick_one_inner` (P2 increment 4), not from here.
        #[cfg(feature = "account-coins")]
        if pact_coins::account::is_account_coin(&chain.coin_id) {
            anyhow::bail!(
                "coin {:?} is account-chain settled and has no UTXO chain backend; \
                 it is driven through the account swap leg",
                chain.coin_id
            );
        }
        let urls = self.coins.get(&chain.coin_id).with_context(|| {
            format!(
                "coin {:?} has no chain-data backend configured — set it up in Satchel \
                 (or pass --coin {0}=<url>)",
                chain.coin_id
            )
        })?;
        let params = chain_params(chain)?;
        let first = urls.split(',').map(str::trim).find(|u| !u.is_empty());
        let backend = match first {
            // No Core-RPC primary ⇒ nodeless mode (docs/design/NODELESS_WALLET.md D5).
            Some(url) if !url.starts_with("http://") => {
                self.nodeless_backend(&chain.coin_id, params, urls)?
            }
            _ => self.node_backend(&chain.coin_id, params, urls)?,
        };
        backend.verify_chain()?;
        Ok(backend)
    }

    /// Build the account-chain `SwapLeg` for leg `'a'`/`'b'` of a record, keyed
    /// from the seed (role-aware, via `crate::account`). This is the dispatch the
    /// account tick arms use in place of `backend()`; the UTXO path never reaches
    /// it. Feature-gated, so it does not exist in the default build. (P2
    /// increment 4b — `docs/design/usdt-tron-p2-wiring.md`.)
    #[cfg(feature = "account-coins")]
    fn account_swap_leg(
        &self,
        rec: &SwapRecord,
        leg: char,
    ) -> Result<Box<dyn account_leg::SwapLeg>> {
        // Test seam (P2 increment 4b-3): a thread-local hook lets a constructed
        // test `Engine` drive `tick_account_swap` against an in-memory mock leg
        // with NO TRON node (the real `TvmLeg` is proven live on Nile). Absent
        // outside `cfg(test)`, so production always builds the real adapter.
        #[cfg(test)]
        if let Some(mock) = account_leg_hook_build(rec, leg) {
            return Ok(mock);
        }
        let coin_id = match leg {
            'a' => &rec.chain_a.coin_id,
            'b' => &rec.chain_b.coin_id,
            _ => anyhow::bail!("leg must be 'a' or 'b', got {leg:?}"),
        };
        let endpoints = self.account_endpoints(coin_id);
        let seed = self.store.seed()?;
        let tvm = crate::account::build_tvm_leg_for_record(&seed, rec, leg, endpoints)?;
        Ok(Box::new(account_leg::AccountSwapLeg(tvm)))
    }

    /// The node endpoints configured for an account coin (`--coin id=url[,url]`).
    #[cfg(feature = "account-coins")]
    fn account_endpoints(&self, coin_id: &str) -> Vec<String> {
        self.coins
            .get(coin_id)
            .map(|s| {
                s.split(',')
                    .map(|u| u.trim().to_string())
                    .filter(|u| !u.is_empty())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The seed's wallet account on an account coin: its address, its token
    /// balance (base units) and its native gas balance (TRON: sun). This one
    /// account funds every swap leg and receives every claim, so it is the
    /// whole wallet for the coin.
    #[cfg(feature = "account-coins")]
    pub fn account_wallet_view(
        &self,
        network: Network,
        coin_id: &str,
    ) -> Result<AccountWalletView> {
        let seed = self.store.seed()?;
        let leg = crate::account::build_tvm_wallet_leg(
            &seed,
            coin_id,
            network,
            self.account_endpoints(coin_id),
        )?;
        let to_anyhow = |e: account_leg::LegError| anyhow::anyhow!(e.to_string());
        let who = leg.funder_addr20().map_err(to_anyhow)?;
        Ok(AccountWalletView {
            address: account_leg::tvm::base58_from_addr20(who),
            token_balance: leg.token_balance(who).map_err(to_anyhow)?,
            gas_balance: leg.native_balance(who).map_err(to_anyhow)?,
            gas_ready: leg.ensure_gas_reserve().is_ok(),
        })
    }

    /// Check a proposed endpoint list for an account coin without saving it:
    /// the node answers, it is on the network the catalog names, and the
    /// token and swap contracts exist there. Returns the head block number.
    #[cfg(feature = "account-coins")]
    fn validate_account_coin(
        &self,
        network: Network,
        coin_id: &str,
        chain_data: &str,
    ) -> Result<u64> {
        let params = pact_coins::account::account_lookup(coin_id, network)
            .with_context(|| format!("{coin_id} is not available on {network:?}"))?;
        let endpoints: Vec<String> = chain_data
            .split(',')
            .map(|u| u.trim().to_string())
            .filter(|u| !u.is_empty())
            .collect();
        ensure!(!endpoints.is_empty(), "no endpoint given for {coin_id}");
        let quorum = crate::account::account_quorum(network);
        ensure!(
            endpoints.len() >= quorum,
            "{coin_id} needs at least {quorum} endpoints on this network, run by different \
             operators: a swap acts only on what {quorum} of them agree on"
        );
        // Each endpoint on its own: the list shares the work, so a wrong
        // entry would otherwise hide behind the good ones.
        let mut head = 0;
        for endpoint in endpoints.iter() {
            ensure!(
                endpoint.starts_with("http://") || endpoint.starts_with("https://"),
                "{endpoint:?} is not an http(s) address"
            );
            let leg = crate::account::build_tvm_leg(coin_id, network, vec![endpoint.clone()])?;
            head = leg.verify_deployment(&params.chain_id).map_err(|e| {
                let e = e.to_string();
                if e.contains(endpoint.as_str()) {
                    anyhow::anyhow!("{e}")
                } else {
                    anyhow::anyhow!("{endpoint}: {e}")
                }
            })?;
        }
        Ok(head)
    }

    /// What the swap steps on an account coin cost in its native coin, at the
    /// network's current energy price (the fallback is the adapter's ceiling).
    /// `give`: we lock (and may refund); otherwise we claim.
    #[cfg(feature = "account-coins")]
    fn account_fee_side(&self, network: Network, coin_id: &str, give: bool) -> Value {
        use account_leg::tvm::{
            TvmLeg, BANDWIDTH_SUN_PER_TX, ENERGY_CLAIM, ENERGY_LOCK, ENERGY_REFUND,
        };
        let price =
            crate::account::build_tvm_leg(coin_id, network, self.account_endpoints(coin_id))
                .ok()
                .and_then(|leg| leg.energy_price_sun().ok());
        let fallback = price.is_none();
        let price = price.unwrap_or(1_000);
        let leg = |name: &str, energy: u64, txs: u64| {
            serde_json::json!({
                "name": name,
                "energy": energy,
                "fee_native": energy * price + txs * BANDWIDTH_SUN_PER_TX,
            })
        };
        let legs = if give {
            // Locking is two transactions: the token approval and the lock.
            vec![leg("fund", ENERGY_LOCK, 2), leg("refund", ENERGY_REFUND, 1)]
        } else {
            vec![leg("redeem", ENERGY_CLAIM, 1)]
        };
        serde_json::json!({
            "coin_id": coin_id,
            "kind": "account",
            "fee_coin": "TRX",
            "fee_decimals": 6,
            "energy_price": price,
            "fee_rate_is_fallback": fallback,
            "reserve_native": TvmLeg::gas_reserve_sun(),
            "legs": legs,
        })
    }

    /// Send out of the wallet account of an account coin: the token, or (with
    /// `native`) the chain's own coin that pays its fees. `amount` in base
    /// units; `None` sends the whole token balance. Waits for the receipt.
    #[cfg(feature = "account-coins")]
    pub fn account_send(
        &self,
        network: Network,
        coin_id: &str,
        to: &str,
        amount: Option<u64>,
        native: bool,
    ) -> Result<String> {
        use account_leg::tvm::{TvmLeg, BANDWIDTH_SUN_PER_TX};
        let seed = self.store.seed()?;
        let leg = crate::account::build_tvm_wallet_leg(
            &seed,
            coin_id,
            network,
            self.account_endpoints(coin_id),
        )?;
        let to_anyhow = |e: account_leg::LegError| anyhow::anyhow!(e.to_string());
        let to20 = account_leg::tvm::addr20_from_base58(to)
            .map_err(|_| anyhow::anyhow!("{to:?} is not a valid address on this network"))?;
        let own = leg.funder_addr20().map_err(to_anyhow)?;
        ensure!(to20 != own, "that is this wallet's own address");
        let gas = leg.native_balance(own).map_err(to_anyhow)?;
        let txid = if native {
            let amount = amount.context(
                "give an amount: the whole balance cannot be sent, the fee is paid from it",
            )?;
            ensure!(amount > 0, "the amount must be positive");
            ensure!(
                gas >= amount.saturating_add(BANDWIDTH_SUN_PER_TX),
                "not enough in the wallet: the amount plus the network fee is more than it holds"
            );
            // A swap in flight on this coin still has a claim or a refund to
            // pay for. Sending the fee coin away under it would not lose the
            // tokens, but nothing could move them until it is topped up again.
            let left = gas - amount;
            if left < TvmLeg::gas_reserve_sun() && self.has_open_account_swap(coin_id)? {
                bail!(
                    "a swap on {coin_id} is still running and needs this for its network fees - \
                     send less, or wait until the swap has finished"
                );
            }
            leg.send_native(to20, amount).map_err(to_anyhow)?
        } else {
            let balance = leg.token_balance(own).map_err(to_anyhow)?;
            let amount = match amount {
                Some(a) => u128::from(a),
                None => balance,
            };
            ensure!(amount > 0, "there is nothing to send");
            ensure!(amount <= balance, "not enough in the wallet");
            leg.send_token(to20, amount).map_err(to_anyhow)?
        };
        Ok(hex::encode(txid))
    }

    /// The wallet account's recent history on an account coin, newest first:
    /// token and fee-coin transfers, the swap steps, and what each cost.
    /// `available: false` when none of the coin's network addresses keeps a
    /// history of accounts. For display: one address's word is taken.
    #[cfg(feature = "account-coins")]
    pub fn account_history(&self, network: Network, coin_id: &str) -> Result<Value> {
        let seed = self.store.seed()?;
        let leg = crate::account::build_tvm_wallet_leg(
            &seed,
            coin_id,
            network,
            self.account_endpoints(coin_id),
        )?;
        let rows = leg
            .history(ACCOUNT_HISTORY_ROWS)
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
        let Some(rows) = rows else {
            return Ok(
                serde_json::json!({ "kind": "account", "available": false, "transactions": [] }),
            );
        };
        let rows: Vec<Value> = rows
            .into_iter()
            .map(|r| {
                serde_json::json!({
                    "txid": r.txid,
                    "timestamp": r.time_secs,
                    "what": r.kind.as_str(),
                    "native": r.native,
                    "amount": r.amount.to_string(),
                    "incoming": r.incoming,
                    "counterparty": r.counterparty.map(account_leg::tvm::base58_from_addr20),
                    "fee_native": r.fee_native,
                    "confirmed": r.confirmed,
                    "failed": r.failed,
                })
            })
            .collect();
        Ok(serde_json::json!({ "kind": "account", "available": true, "transactions": rows }))
    }

    /// Is a swap with a leg on this account coin still on its way?
    #[cfg(feature = "account-coins")]
    fn has_open_account_swap(&self, coin_id: &str) -> Result<bool> {
        Ok(self.store.list()?.iter().any(|rec| {
            !rec.settled
                && mixed_progress_rank(rec.state) < 5
                && (rec.chain_a.coin_id == coin_id || rec.chain_b.coin_id == coin_id)
        }))
    }

    /// The send form's fee preview for an account coin, in its native coin.
    #[cfg(feature = "account-coins")]
    pub fn account_send_fee_estimates(&self, network: Network, coin_id: &str) -> Result<Value> {
        use account_leg::tvm::{BANDWIDTH_SUN_PER_TX, ENERGY_TOKEN_SEND};
        let price =
            crate::account::build_tvm_leg(coin_id, network, self.account_endpoints(coin_id))?
                .energy_price_sun()
                .map_err(|e| anyhow::anyhow!(e.to_string()))?;
        Ok(serde_json::json!({
            "kind": "account",
            "fee_coin": "TRX",
            "fee_decimals": 6,
            "token_fee_native": ENERGY_TOKEN_SEND * price + BANDWIDTH_SUN_PER_TX,
            "native_fee_native": BANDWIDTH_SUN_PER_TX,
        }))
    }

    /// The account coins this build can swap on `network`, in the shape of a
    /// `listcoins` entry (marked `"kind": "account"`), with a live probe of
    /// each configured one. Empty in a build without account coins.
    pub fn account_coins_view(&self, network: Network) -> Vec<serde_json::Value> {
        #[cfg(feature = "account-coins")]
        {
            let mut out = Vec::new();
            for coin in pact_coins::account::builtin_account_coins() {
                let Some(params) = coin.params(network) else {
                    continue;
                };
                let configured = self.coins.contains_key(&coin.id);
                let view = configured.then(|| self.account_wallet_view(network, &coin.id));
                let status = match &view {
                    None => "unconfigured".to_string(),
                    Some(Ok(_)) => "ok".to_string(),
                    Some(Err(e)) => format!("error: {e:#}"),
                };
                let view = view.and_then(|v| v.ok());
                let servers = if configured {
                    account_leg::http::endpoint_status(&self.account_endpoints(&coin.id))
                } else {
                    Vec::new()
                };
                out.push(serde_json::json!({
                    "id": coin.id,
                    "display_name": coin.display_name,
                    "symbol": coin.symbol,
                    "decimals": coin.decimals,
                    "kind": "account",
                    "family": coin.family.tag(),
                    "official": true,
                    "fingerprint": coin.fingerprint(network),
                    "configured": configured,
                    "status": status,
                    "confirmations": ACCOUNT_LEG_CONFS,
                    "default_confirmations": ACCOUNT_LEG_CONFS,
                    "min_confirmations": ACCOUNT_LEG_CONFS,
                    "token_contract": params.token_contract,
                    "htlc_contract": params.htlc_contract,
                    "default_endpoints": params.default_endpoints,
                    // The one wallet account of this seed on the chain, and
                    // what it holds: the token, and the native coin fees are
                    // paid in.
                    "address": view.as_ref().map(|v| v.address.clone()),
                    "balance": view.as_ref().map(|v| v.token_balance.to_string()),
                    "gas_balance": view.as_ref().map(|v| v.gas_balance),
                    // What the fees are paid in, what a swap asks the
                    // account to hold for them, and whether it does.
                    "gas_symbol": "TRX",
                    "gas_decimals": 6,
                    "gas_reserve": account_leg::tvm::TvmLeg::gas_reserve_sun(),
                    "gas_ready": view.as_ref().map(|v| v.gas_ready),
                    // The endpoint list, as the Network page counts it.
                    "servers_total": servers.len(),
                    "servers_healthy": servers.iter().filter(|s| s.state == "healthy").count(),
                    "servers_down": servers.iter().filter(|s| s.state == "down").count(),
                }));
            }
            out
        }
        #[cfg(not(feature = "account-coins"))]
        {
            let _ = network;
            Vec::new()
        }
    }

    /// Pair availability of each account coin on `network` against each UTXO
    /// coin that can carry an HTLC — the only pairs an account coin trades in.
    /// Empty in a build without account coins.
    pub fn account_pairs(&self, network: Network, configured: &[&str]) -> Vec<registry::PairInfo> {
        #[cfg(feature = "account-coins")]
        {
            let mut out = Vec::new();
            for coin in pact_coins::account::builtin_account_coins() {
                if coin.params(network).is_none() {
                    continue;
                }
                for utxo in registry::all().iter() {
                    let caps = utxo.capabilities;
                    if utxo.params(network).is_none()
                        || !registry::protocols_for(caps, caps).contains(&registry::Protocol::Htlc)
                    {
                        continue;
                    }
                    let both_configured =
                        configured.contains(&utxo.id) && configured.contains(&coin.id.as_str());
                    out.push(registry::PairInfo {
                        coin_a: utxo.id.to_string(),
                        coin_b: coin.id.clone(),
                        protocols: vec![registry::Protocol::Htlc],
                        selectable: Some(registry::Protocol::Htlc),
                        both_configured,
                        available: both_configured,
                    });
                }
            }
            out
        }
        #[cfg(not(feature = "account-coins"))]
        {
            let _ = (network, configured);
            Vec::new()
        }
    }

    /// The dedicated driver for a swap with an account leg (P2 increment 4b-3).
    /// Routed to from the top of [`Self::tick_one_inner`]; the all-UTXO arms are
    /// never entered for such a record. It drives the account leg through the
    /// `SwapLeg` verbs ([`Self::account_swap_leg`]) and the UTXO leg through
    /// leg-local primitives, keeping the hardened whole-swap helpers untouched.
    ///
    /// v1 role/leg convention (spec §6): Alice (initiator) funds leg A and
    /// redeems leg B; Bob (participant) funds leg B and redeems leg A. The
    /// preimage `s` is revealed on leg B (Alice's redeem) and extracted from
    /// there by Bob to redeem leg A.
    ///
    /// The arms land incrementally. Through 4b-3d the account leg is fully
    /// driven: fund (4b-3b), initiator claim + completion (4b-3c), participant
    /// reveal-watch and both parties' timeout refunds + refund finality (4b-3d).
    /// The UTXO leg of a mixed swap (its funding, verify, redeem and refund) is
    /// still a typed, non-erroring hold until 4b-3e. Feature-gated: absent in
    /// the default build.
    #[cfg(feature = "account-coins")]
    fn tick_account_swap(&self, rec: &SwapRecord) -> Result<Option<TickEvent>> {
        // Settled retirement, mirroring the UTXO path's first guard: a buried
        // account settlement is no longer watched.
        if rec.settled {
            self.store
                .meta_del(&format!("claim_pending:{}", rec.swap_id))?;
            return Ok(None);
        }

        // The leg this party funds: Alice funds leg A, Bob funds leg B (§6).
        let fund_leg = match rec.role {
            Role::Initiator => 'a',
            Role::Participant => 'b',
        };

        // A handshake stalled before any funding (the taker never accepted,
        // the maker never funded, or our own funding keeps failing) is
        // aborted once the pre-funding window has passed, like an all-UTXO
        // swap's. `abort` itself refuses while our leg is locked.
        if matches!(rec.state, State::Created | State::Accepted)
            && rec.created_at > 0
            && local_now().saturating_sub(rec.created_at) >= pre_funding_timeout_secs()
        {
            return self.abort_stale_mixed_handshake(rec, fund_leg);
        }

        match (rec.role, rec.state) {
            // Waiting for the counterparty's accept: nothing to do yet.
            (_, State::Created) => Ok(None),
            // Fund our leg as soon as the handshake lets us: Alice once the
            // offer is Accepted, Bob once he has verified Alice's leg-A funding
            // (FundedA). When our fund leg is the account leg, drive it through
            // `SwapLeg`; when it is the UTXO leg, through the shared fund body.
            //
            (Role::Initiator, State::Accepted) | (Role::Participant, State::FundedA) => {
                // Bob is about to commit leg B: the two checks the whole-swap
                // `fund()` makes at this moment (a followed record skips them
                // and is refused by the fund step's own drive belt).
                if rec.role == Role::Participant
                    && self.drives(rec.derive_scope, rec.adopted)
                    && !self.mixed_leg_b_already_locked(rec)?
                {
                    // §7.4 fund deadline: past it leg B can never be safely
                    // funded, and nothing is locked on our side — abort cleanly
                    // (Alice reclaims leg A at T1).
                    if !self.mixed_fund_deadline_ok(rec)? {
                        self.abort(&rec.swap_id, "missed the leg-B fund deadline")?;
                        return Ok(Some(TickEvent {
                            swap_id: rec.swap_id.clone(),
                            action: "abort-fund-deadline".into(),
                            detail: "too late to fund leg B; aborted (nothing locked on our side)"
                                .into(),
                        }));
                    }
                    // Reorg guard: leg A must still be there at the moment we
                    // commit money, not just when we first saw it.
                    self.reverify_leg_a_before_funding_b(rec)?;
                }
                if crate::account::is_account_leg(rec, fund_leg) {
                    self.fund_account_leg(rec, fund_leg)
                } else {
                    self.fund_utxo_leg_of_mixed(rec, fund_leg)
                }
            }
            // Alice, both legs funded: reveal `s` on leg B (account claim or UTXO
            // redeem) while inside the §7.4 window; past the reveal deadline she
            // refuses and falls back to reclaiming leg A at T1 — the mixed-clock
            // fallback lives in the helper.
            (Role::Initiator, State::FundedB) => self.tick_mixed_initiator_funded_b(rec),
            // Alice's reveal is out: complete once it reaches solid-block
            // finality on the account leg.
            (Role::Initiator, State::RedeemedB) => {
                if crate::account::is_account_leg(rec, 'b') {
                    self.complete_account_redeem_initiator(rec)
                } else {
                    self.bury_utxo_leg_b_of_mixed_initiator(rec)
                }
            }
            // Bob, both legs funded: watch leg B for Alice's reveal of `s`.
            // When it appears he extracts `s` (→ RedeemedB) and goes on to
            // redeem leg A; if instead leg B's timelock (T2) matures with no
            // reveal he reclaims his own leg B. Either orientation: the account
            // leg B (he claims leg A elsewhere) or the UTXO leg B (the mirror,
            // leg A is the account leg).
            (Role::Participant, State::FundedB) => {
                if crate::account::is_account_leg(rec, 'b') {
                    self.watch_account_leg_b_participant(rec)
                } else {
                    self.watch_utxo_leg_b_participant(rec)
                }
            }
            // Bob extracted `s` (→ RedeemedB) and now claims leg A with it: the
            // account leg A via `SwapLeg::claim` + finality, or — when leg A is
            // the UTXO leg (he extracted `s` from the account leg B) — the shared
            // redeem body. The claim stays eligible past T1; chain settlement
            // decides the race.
            (Role::Participant, State::RedeemedB) => {
                if crate::account::is_account_leg(rec, 'a') {
                    self.claim_account_leg_a_participant(rec)
                } else {
                    self.redeem_utxo_leg_a_of_mixed_participant(rec)
                }
            }
            // Bob at Accepted: detect Alice's leg-A funding and advance to
            // FundedA (the next tick funds his leg B). Nothing is locked on his
            // side yet, so a not-yet-funded leg A is a quiet wait.
            (Role::Participant, State::Accepted) => self.tick_mixed_participant_accepted(rec),
            // Alice funded leg A and is waiting on Bob: watch his leg-B funding
            // to FundedB (then she reveals), else reclaim her own leg A once T1
            // matures — a quiet hold until then.
            (Role::Initiator, State::FundedA) => self.tick_mixed_initiator_funded_a(rec),
            // A broadcast account refund nurses to solid-block finality, then
            // the watch is retired. The meta flag records which leg we
            // refunded so a mixed swap's UTXO-leg refund (4b-3e) is left alone.
            (_, State::Refunded) => {
                match self
                    .store
                    .meta_get(&format!("account_refund:{}", rec.swap_id))?
                    .as_deref()
                {
                    Some("a") => self.nurse_account_refund(rec, 'a'),
                    Some("b") => self.nurse_account_refund(rec, 'b'),
                    // No account-refund flag ⇒ the UTXO leg was reclaimed
                    // (`refund_utxo_leg_of_mixed`): bury it through the shared
                    // refund-finality path, the same as the whole-swap tick.
                    _ => self.bury_refunded_leg(rec),
                }
            }
            // Bob's claim of the UTXO leg A is out: keep it confirming (fee
            // bumps while unmined — his deadline is T1), then retire the watch
            // at n_a depth. The whole-swap `(Participant, Completed)` arm.
            (Role::Participant, State::Completed) if !crate::account::is_account_leg(rec, 'a') => {
                let backend_a = self.backend(&rec.chain_a)?;
                let txid = rec.final_txid.as_deref().context("no redeem txid")?;
                let confs = backend_a.tx_confirmations_min(txid, spend_spk(rec).as_ref())?;
                if confs >= 1 {
                    return self.latch_settled_v1(rec, txid, confs, rec.n_a);
                }
                self.nurse_settlement(rec, &backend_a)
            }
            // Over, with nothing left to watch.
            (_, State::Completed | State::Aborted) => Ok(None),
        }
    }

    /// The initiator's reveal is out but not yet buried: once T1 has passed,
    /// reclaim leg A too if it is still locked — the mixed counterpart of the
    /// whole-swap `try_refund_due(.., "a")` after a reveal. Quiet (no event)
    /// until there is a refund to report.
    #[cfg(feature = "account-coins")]
    fn try_refund_leg_a_after_reveal_mixed(&self, rec: &SwapRecord) -> Result<Option<TickEvent>> {
        if !crate::account::is_account_leg(rec, 'a') {
            return self.try_refund_utxo_leg_of_mixed(rec, 'a');
        }
        let terms = crate::account::account_leg_terms(rec, 'a')?;
        let adapter = self.account_swap_leg(rec, 'a')?;
        let to_anyhow = |e: account_leg::LegError| anyhow::anyhow!(e.to_string());
        if adapter.now_secs().map_err(to_anyhow)? < terms.locktime
            || !matches!(
                adapter.lock_status(&terms).map_err(to_anyhow)?,
                account_leg::LockStatus::Locked(_)
            )
        {
            return Ok(None); // not due, or the counterparty already claimed it
        }
        Ok(self
            .refund_account_leg(rec, 'a')?
            .filter(|ev| ev.action == "account-refund"))
    }

    /// The pre-funding window of a mixed swap has passed without funding.
    /// Past the window nothing new is ever funded — a stale record may belong
    /// to a swap that settled long ago, and funding it again would be a real
    /// double spend. A leg of ours that is already on chain is adopted (its
    /// refund path then governs it); a leg A the counterparty did fund lets
    /// the swap carry on; otherwise the swap aborts with nothing locked.
    #[cfg(feature = "account-coins")]
    fn abort_stale_mixed_handshake(
        &self,
        rec: &SwapRecord,
        fund_leg: char,
    ) -> Result<Option<TickEvent>> {
        if rec.role == Role::Initiator && rec.state == State::Accepted {
            if crate::account::is_account_leg(rec, fund_leg) {
                let terms = crate::account::account_leg_terms(rec, fund_leg)?;
                let (funded, _) = self
                    .account_swap_leg(rec, fund_leg)?
                    .verify_funding(&terms)
                    .map_err(|e| anyhow::anyhow!(e.to_string()))?;
                if funded.is_some() {
                    return self.fund_account_leg(rec, fund_leg); // adopts
                }
            } else {
                let htlc = Self::utxo_leg_htlc(rec, fund_leg)?;
                if self
                    .locate_funding_leg(rec, &fund_leg.to_string(), &htlc)?
                    .is_some()
                {
                    return self.fund_utxo_leg_of_mixed(rec, fund_leg); // adopts
                }
            }
        }
        // Bob looks for Alice's leg A one last time: a swap she did fund
        // carries on. If the chain cannot be read he keeps waiting.
        if rec.role == Role::Participant && rec.state == State::Accepted {
            if let Some(ev) = self.tick_mixed_participant_accepted(rec)? {
                return Ok(Some(ev));
            }
        }
        self.abort(&rec.swap_id, "pre-funding handshake timed out")?;
        Ok(Some(TickEvent {
            swap_id: rec.swap_id.clone(),
            action: "abort-timeout".into(),
            detail: format!("no funding within {}s; aborted", pre_funding_timeout_secs()),
        }))
    }

    /// Tell the counterparty that our leg of a mixed swap is locked: the same
    /// `funded` courtesy a Bitcoin-only swap sends, so all swap types announce
    /// a lock. Best effort and never relied on — the counterparty finds the
    /// lock on the chain (by its terms, or by the HTLC's script) whether or not
    /// this arrives.
    #[cfg(feature = "account-coins")]
    fn announce_mixed_funding(&self, rec: &SwapRecord, envelope: &Envelope) {
        if let Some(cp) = rec.counterparty_identity.as_deref() {
            let _ = self.relay_send_all(cp, envelope);
        }
    }

    /// The counterparty's `funded` note on a swap with an account leg. It is a
    /// hint and nothing else:
    ///
    /// - it never changes the state. The mixed driver advances a swap only on
    ///   what the chain says (the account lock in an irreversible block, the
    ///   UTXO lock at its agreed depth), with its own checks at that moment;
    /// - a note about the ACCOUNT leg carries nothing we need: that lock is
    ///   found by its terms. It is accepted so the mailbox moves on;
    /// - a note about the UTXO leg carries where the lock is. The pointer is
    ///   kept only if that output is there now with the agreed script and
    ///   amount — it then saves the address scan and shows the lock in the
    ///   swap's detail while it confirms. A pointer that does not check out is
    ///   dropped, never an error;
    /// - only the leg the COUNTERPARTY funds is considered. Our own leg's
    ///   pointer means "we have locked" to `abort` and is never set from a
    ///   message.
    #[cfg(feature = "account-coins")]
    fn note_mixed_funded(&self, rec: &mut SwapRecord, body: &FundedBody) -> Result<()> {
        let leg = match body.chain.as_str() {
            "a" => 'a',
            "b" => 'b',
            other => {
                return Err(permanent_err(anyhow::anyhow!(
                    "funded: unknown chain {other:?}"
                )))
            }
        };
        let their_leg = match rec.role {
            Role::Initiator => 'b',
            Role::Participant => 'a',
        };
        let already_known = match leg {
            'a' => rec.htlc_a_txid.is_some(),
            _ => rec.htlc_b_txid.is_some(),
        };
        if leg != their_leg || already_known || crate::account::is_account_leg(rec, leg) {
            return Ok(());
        }
        let Ok(txid) = bitcoin::Txid::from_str(&body.txid) else {
            return Ok(());
        };
        let outpoint = OutPoint {
            txid,
            vout: body.vout,
        };
        let (chain, amount) = match leg {
            'a' => (&rec.chain_a, rec.amount_a),
            _ => (&rec.chain_b, rec.amount_b),
        };
        let Ok(htlc) = Self::utxo_leg_htlc(rec, leg) else {
            return Ok(());
        };
        let spk = htlc.script_pubkey();
        let seen = self
            .backend(chain)
            .and_then(|b| b.get_txout(&outpoint, &spk))
            .ok()
            .flatten();
        if let Some(out) = seen {
            if out.script_pubkey_hex == hex::encode(spk.as_bytes()) && out.value_sat == amount {
                match leg {
                    'a' => {
                        rec.htlc_a_txid = Some(body.txid.clone());
                        rec.htlc_a_vout = Some(body.vout);
                    }
                    _ => {
                        rec.htlc_b_txid = Some(body.txid.clone());
                        rec.htlc_b_vout = Some(body.vout);
                    }
                }
            }
        }
        Ok(())
    }

    /// Fund the account leg `'a'`/`'b'` of `rec` through `SwapLeg`, idempotently,
    /// and advance the record's state (leg A → `FundedA`, leg B → `FundedB`) —
    /// the account-leg counterpart of the UTXO `fund()`'s per-leg body.
    ///
    /// Safety mirrors `fund()`:
    /// - the §5 drive belt: a followed record never commits funds;
    /// - idempotency: `verify_funding` (self-verifying — it re-checks the terms)
    ///   is consulted first; if the HTLC is already on-chain (a crash before we
    ///   persisted, a same-seed machine) we ADOPT it rather than fund a second
    ///   time. The TRON HTLC also rejects a duplicate `newSwap` for the same
    ///   `swap_id` at the contract, so a residual retry cannot double-lock;
    /// - the gas preflight fails closed unless there is enough TRX/energy for the
    ///   claim AND the refund (funds-trap guard).
    #[cfg(feature = "account-coins")]
    fn fund_account_leg(&self, rec: &SwapRecord, leg: char) -> Result<Option<TickEvent>> {
        anyhow::ensure!(
            self.drives(rec.derive_scope, rec.adopted),
            "refusing to fund the account leg of swap {}: it belongs to another \
             machine (followed, not driven) — take it over first",
            rec.swap_id
        );
        let terms = crate::account::account_leg_terms(rec, leg)?;
        let adapter = self.account_swap_leg(rec, leg)?;
        let to_anyhow = |e: account_leg::LegError| anyhow::anyhow!(e.to_string());

        let (existing, _finality) = adapter.verify_funding(&terms).map_err(to_anyhow)?;
        let adopted = existing.is_some();
        let mut lock_txid = None;
        if !adopted {
            adapter.preflight(&terms).map_err(to_anyhow)?;
            if let account_leg::FundingRef::Contract { tx: Some(tx), .. } =
                adapter.fund(&terms).map_err(to_anyhow)?
            {
                lock_txid = Some(hex::encode(tx));
            }
        }

        let mut updated = rec.clone();
        if lock_txid.is_some() {
            updated.account_lock_txid = lock_txid;
        }
        updated.state = match leg {
            'a' => State::FundedA,
            _ => State::FundedB,
        };
        self.store.put(&updated)?;
        // The courtesy note. An account lock has no outpoint; the transaction
        // id goes along when we have it (an adopted lock has none).
        if let Ok(envelope) = self.signed_envelope(
            "funded",
            &rec.swap_id,
            serde_json::to_value(FundedBody {
                chain: leg.to_string(),
                txid: updated.account_lock_txid.clone().unwrap_or_default(),
                vout: 0,
            })?,
        ) {
            self.announce_mixed_funding(&updated, &envelope);
        }
        Ok(Some(TickEvent {
            swap_id: rec.swap_id.clone(),
            action: if adopted {
                "account-fund-adopt"
            } else {
                "account-fund"
            }
            .into(),
            detail: format!(
                "{} account leg '{leg}' on {}",
                if adopted {
                    "adopted existing"
                } else {
                    "funded"
                },
                adapter.coin_id()
            ),
        }))
    }

    /// Has Bob's account leg B already been locked on-chain (a crash between the
    /// lock and the state write, or a same-seed machine)? Then the fund step
    /// only ADOPTS it, and the pre-funding checks no longer apply — above all
    /// the deadline abort, which must never abandon a funded leg. A UTXO leg B
    /// needs no probe here: `abort()` itself refuses while a funding attempt
    /// may exist.
    #[cfg(feature = "account-coins")]
    fn mixed_leg_b_already_locked(&self, rec: &SwapRecord) -> Result<bool> {
        if !crate::account::is_account_leg(rec, 'b') {
            return Ok(false);
        }
        let terms = crate::account::account_leg_terms(rec, 'b')?;
        let adapter = self.account_swap_leg(rec, 'b')?;
        let (existing, _) = adapter
            .verify_funding(&terms)
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
        Ok(existing.is_some())
    }

    /// §7.4 fund deadline for Bob's leg B of a mixed swap, on leg B's own
    /// clock (account: head-block time; UTXO: median time), folded with the
    /// wall clock off regtest exactly like the whole-swap gate. `false` = too
    /// late to fund. An unreadable clock is an error, never "too late": a node
    /// hiccup must not abort a still-fundable swap.
    #[cfg(feature = "account-coins")]
    fn mixed_fund_deadline_ok(&self, rec: &SwapRecord) -> Result<bool> {
        let (fund_margin, _, _) = action_margins_for(&rec.chain_b);
        let chain_now = if crate::account::is_account_leg(rec, 'b') {
            self.account_swap_leg(rec, 'b')?
                .now_secs()
                .map_err(|e| anyhow::anyhow!(e.to_string()))?
        } else {
            self.backend(&rec.chain_b)?.tip_median_time()?
        };
        let now = deadline_clock(rec.chain_b.network, local_now(), chain_now);
        Ok(action_safe(now, fund_margin, rec.t2))
    }

    /// Reorg guard before Bob funds leg B of a mixed swap: Alice's leg-A lock
    /// must still be visible and final/deep. The mixed counterpart of the
    /// chain-A re-verify in the whole-swap `fund()`.
    #[cfg(feature = "account-coins")]
    fn reverify_leg_a_before_funding_b(&self, rec: &SwapRecord) -> Result<()> {
        if crate::account::is_account_leg(rec, 'a') {
            let terms = crate::account::account_leg_terms(rec, 'a')?;
            let adapter = self.account_swap_leg(rec, 'a')?;
            let (funded, finality) = adapter
                .verify_funding(&terms)
                .map_err(|e| anyhow::anyhow!(e.to_string()))?;
            anyhow::ensure!(
                funded.is_some() && finality == account_leg::Finality::Final,
                "refusing to fund: the leg-A lock on {} is no longer visible and final (reorg?)",
                adapter.coin_id()
            );
            return Ok(());
        }
        let htlc_a = Self::utxo_leg_htlc(rec, 'a')?;
        let outpoint_a = OutPoint {
            txid: bitcoin::Txid::from_str(rec.htlc_a_txid.as_deref().context("no chain-A HTLC")?)?,
            vout: rec.htlc_a_vout.context("no chain-A HTLC vout")?,
        };
        let txout = self
            .backend(&rec.chain_a)?
            .get_txout(&outpoint_a, &htlc_a.script_pubkey())?
            .context("refusing to fund: the chain-A HTLC is no longer visible (reorg?)")?;
        anyhow::ensure!(
            txout.confirmations >= u64::from(rec.n_a),
            "refusing to fund: chain-A HTLC dropped to {} confirmations (reorg?)",
            txout.confirmations
        );
        Ok(())
    }

    /// Alice redeems the account leg B with the seed preimage `s`, revealing it
    /// (spec §9.3). The account-leg counterpart of `redeem()`'s initiator body.
    /// Advances `FundedB → RedeemedB`, stashing `s` and the claim txid in the
    /// coin-agnostic `preimage` / `final_txid` fields.
    ///
    /// Idempotency: `watch_for_reveal` (which re-checks `sha256(s)==H`) is
    /// consulted first — only the claimant (us) can reveal on leg B, so an
    /// existing reveal means a prior attempt already claimed; we ADOPT it rather
    /// than claim twice (the contract would reject the second claim anyway). The
    /// §5 drive belt still applies: a followed record never spends.
    #[cfg(feature = "account-coins")]
    fn claim_account_leg_b_initiator(&self, rec: &SwapRecord) -> Result<Option<TickEvent>> {
        anyhow::ensure!(
            self.drives(rec.derive_scope, rec.adopted),
            "cannot redeem a followed swap {}",
            rec.swap_id
        );
        let terms = crate::account::account_leg_terms(rec, 'b')?;
        let adapter = self.account_swap_leg(rec, 'b')?;
        let to_anyhow = |e: account_leg::LegError| anyhow::anyhow!(e.to_string());

        let seed = self.store.seed()?;
        let s = seed.preimage(
            DeriveScope(rec.derive_scope),
            rec.swap_index
                .context("initiator record missing its swap index")?,
        )?;
        // Belt: our own preimage must hash to the lock we are about to open.
        anyhow::ensure!(
            crate::account::sha256_eq(&s, &terms.hashlock),
            "refusing to reveal: sha256(s) != H for swap {}",
            rec.swap_id
        );

        let (action, claim_txid) = match adapter.watch_for_reveal(&terms).map_err(to_anyhow)? {
            // A reveal already on-chain: adopt it regardless of the deadline —
            // `s` is irreversibly public, so completing leg B is strictly better
            // than abandoning it (refusing would not un-reveal the secret).
            Some(_) => ("account-redeem-adopt", None),
            None => {
                // §7.4 reveal deadline on the account leg. The PactHtlc contract
                // gates `refund` on `block.timestamp >= timelock` but puts NO
                // upper bound on `claim`, so — exactly as the UTXO leg uses MTP —
                // the ENGINE must refuse a fresh reveal within `reveal_margin`
                // (+ the family's timestamp skew) of T2: past it the counterparty
                // can refund leg B at T2 and still claim leg A with the revealed
                // `s`, taking both legs. The clock is the account head-block time.
                let net = rec.chain_b.network;
                let skew = pact_coins::account::account_lookup(&rec.chain_b.coin_id, net)
                    .map(|p| p.locktime_skew_secs)
                    .unwrap_or(0);
                let reveal_margin = action_margins(net).1 + skew;
                let now = adapter.now_secs().map_err(to_anyhow)?;
                if !action_safe(now, reveal_margin, rec.t2) {
                    return Err(RevealDeadlinePassed {
                        now,
                        t2: rec.t2,
                        margin: reveal_margin,
                    }
                    .into());
                }
                let settlement = adapter.claim(&terms, &s).map_err(to_anyhow)?;
                ("account-auto-redeem", Some(hex::encode(&settlement.txid)))
            }
        };

        let mut updated = rec.clone();
        updated.preimage = Some(hex::encode(s));
        if let Some(txid) = &claim_txid {
            updated.final_txid = Some(txid.clone());
        }
        updated.state = State::RedeemedB;
        self.store.put(&updated)?;
        Ok(Some(TickEvent {
            swap_id: rec.swap_id.clone(),
            action: action.into(),
            detail: format!(
                "revealed s on account leg B of {}{}",
                adapter.coin_id(),
                claim_txid
                    .map(|t| format!(" (claim {t})"))
                    .unwrap_or_default()
            ),
        }))
    }

    /// Alice's `(Initiator, FundedB)` step of a mixed swap: reveal `s` on leg B
    /// while inside the §7.4 window, else reclaim leg A at T1. The per-leg reveal
    /// (account `claim` or UTXO redeem) carries its own deadline guard against
    /// the leg's own clock — the account head-block time, or the UTXO leg's MTP —
    /// and signals [`RevealDeadlinePassed`] when it is too late to reveal safely.
    /// On that signal we MUST NOT reveal (a late reveal could hand the
    /// counterparty both legs); we fall back to reclaiming our own leg A once its
    /// timelock (T1) matures — account leg A via `SwapLeg`, UTXO leg A via the
    /// shared refund body — a benign hold until then. This is the mixed-clock
    /// counterpart of the whole-swap arm's `refund_after(redeem_side)`.
    #[cfg(feature = "account-coins")]
    fn tick_mixed_initiator_funded_b(&self, rec: &SwapRecord) -> Result<Option<TickEvent>> {
        let reveal = if crate::account::is_account_leg(rec, 'b') {
            self.claim_account_leg_b_initiator(rec)
        } else {
            self.redeem_utxo_leg_b_of_mixed_initiator(rec)
        };
        match reveal {
            Err(e) if e.downcast_ref::<RevealDeadlinePassed>().is_some() => {
                let refund = if crate::account::is_account_leg(rec, 'a') {
                    self.refund_account_leg(rec, 'a')
                } else {
                    self.try_refund_utxo_leg_of_mixed(rec, 'a')
                }?;
                // A broadcast refund reports itself. While leg A is still
                // locked (T1 not reached) say WHY nothing moves: both legs are
                // funded and we are deliberately not claiming.
                Ok(Some(match refund {
                    Some(ev) if ev.action != "account-leg" => ev,
                    _ => TickEvent {
                        swap_id: rec.swap_id.clone(),
                        action: "reveal-refused".into(),
                        detail: format!("{e}; leg A is reclaimed once T1 passes"),
                    },
                }))
            }
            other => other,
        }
    }

    /// Reclaim the UTXO leg of a mixed swap only once its timelock has matured,
    /// holding QUIETLY (no tick error) before then — the leg-local counterpart
    /// of [`Self::try_refund_due`], and the UTXO analogue of
    /// [`Self::refund_account_leg`]'s gas-free `TooEarly` hold. Used where the
    /// refund is a fallback that is attempted every tick while the swap waits on
    /// something else (the leg-B reveal watch, the leg-B funding verify): the
    /// shared [`Self::refund_utxo_leg_body`] would otherwise surface a benign
    /// "refund not yet valid" MTP error every tick. (Pointer-RBF self-healing
    /// stays in the full `try_refund_due`; a mixed swap's UTXO funding pointer is
    /// written once by the fund body and not RBF-bumped in this path.)
    #[cfg(feature = "account-coins")]
    fn try_refund_utxo_leg_of_mixed(
        &self,
        rec: &SwapRecord,
        leg: char,
    ) -> Result<Option<TickEvent>> {
        let (chain, locktime) = match leg {
            'a' => (&rec.chain_a, rec.t1),
            _ => (&rec.chain_b, rec.t2),
        };
        // Conservative (min) MTP for refund readiness (M6), matching refund().
        if self.backend(chain)?.tip_median_time_min()? < u64::from(locktime) {
            return Ok(None); // not due yet — quiet hold
        }
        self.refund_utxo_leg_of_mixed(rec, leg)
    }

    /// Bob's `(Participant, Accepted)` step of a mixed swap: detect Alice's
    /// leg-A funding and advance to `FundedA` (the next tick funds his leg B).
    /// Leg A account → `verify_funding` must report the lock present AND
    /// solid-block-final; leg A UTXO → `locate_funding_leg` must find the HTLC at
    /// n_a depth, persisting the discovered pointer (parity with the whole-swap
    /// `(Participant, Accepted)` arm). Nothing is locked on Bob's side here, so a
    /// not-yet-funded leg A is just a quiet wait (the fund-deadline abort is a
    /// 4b-3f refinement). Every chain read is a hint the funding step re-verifies.
    #[cfg(feature = "account-coins")]
    fn tick_mixed_participant_accepted(&self, rec: &SwapRecord) -> Result<Option<TickEvent>> {
        if crate::account::is_account_leg(rec, 'a') {
            let terms = crate::account::account_leg_terms(rec, 'a')?;
            let adapter = self.account_swap_leg(rec, 'a')?;
            let to_anyhow = |e: account_leg::LegError| anyhow::anyhow!(e.to_string());
            let (funded, finality) = adapter.verify_funding(&terms).map_err(to_anyhow)?;
            if funded.is_some() && finality == account_leg::Finality::Final {
                let mut updated = rec.clone();
                updated.state = State::FundedA;
                self.store.put(&updated)?;
                return Ok(Some(TickEvent {
                    swap_id: rec.swap_id.clone(),
                    action: "funded-a".into(),
                    detail: format!(
                        "account leg A of {} confirmed; ready to fund leg B",
                        adapter.coin_id()
                    ),
                }));
            }
            return Ok(None);
        }
        let htlc = Self::utxo_leg_htlc(rec, 'a')?;
        if let Some((outpoint, confs)) = self.locate_funding_leg(rec, "a", &htlc)? {
            if confs >= u64::from(rec.n_a) {
                let mut updated = rec.clone();
                updated.htlc_a_txid = Some(outpoint.txid.to_string());
                updated.htlc_a_vout = Some(outpoint.vout);
                updated.htlc_a_height = Some(
                    self.backend(&rec.chain_a)?
                        .tip_height()?
                        .saturating_sub(confs),
                );
                updated.state = State::FundedA;
                self.store.put(&updated)?;
                return Ok(Some(TickEvent {
                    swap_id: rec.swap_id.clone(),
                    action: "funded-a".into(),
                    detail: format!(
                        "UTXO leg A of {} confirmed; ready to fund leg B",
                        rec.chain_a.coin_id
                    ),
                }));
            }
        }
        Ok(None)
    }

    /// Alice's `(Initiator, FundedA)` step of a mixed swap: watch Bob's leg-B
    /// funding and advance to `FundedB` (the next tick reveals `s`), else reclaim
    /// her own leg A once T1 matures. Leg B account → `verify_funding` present +
    /// final; leg B UTXO → `locate_funding_leg` at n_b depth, persisting the
    /// pointer. The refund fallback holds QUIETLY until T1 (account via the
    /// gas-free `TooEarly`, UTXO via the MTP pre-check). Mirrors the whole-swap
    /// `(Initiator, FundedA)` arm (watch leg B → FundedB, else `refund_after`).
    ///
    /// Deferred to a later 4b-3f step: the chain-A reorg re-verify the whole-swap
    /// `fund`/arm runs before trusting leg B (here leg A may be the account leg).
    #[cfg(feature = "account-coins")]
    fn tick_mixed_initiator_funded_a(&self, rec: &SwapRecord) -> Result<Option<TickEvent>> {
        // Our own UTXO funding of leg A: heal a stale pointer, then fee-bump
        // it while unconfirmed (the whole-swap arm does the same). Best
        // effort — a chain-A hiccup here must not stop the leg-B watch or the
        // refund below.
        if !crate::account::is_account_leg(rec, 'a') && self.drives(rec.derive_scope, rec.adopted) {
            if let Ok(backend_a) = self.backend(&rec.chain_a) {
                if let Ok(Some(ev)) = self.maybe_resync_funding_v1(rec, "a", &backend_a) {
                    return Ok(Some(ev));
                }
                if let Ok(Some(ev)) = self.maybe_bump_funding_v1(rec, "a", &backend_a) {
                    return Ok(Some(ev));
                }
            }
        }
        // Watching Bob's leg B must NEVER suppress our due leg-A refund — a
        // chain-B (or account-B) outage is isolated (security review 2026-09-09
        // #9): on any error we fall through to the refund below, which has its
        // own maturity gate. The closure advances to FundedB (persisting) only on
        // a confirmed-final leg-B funding.
        let advanced = (|| -> Result<Option<TickEvent>> {
            let detail = if crate::account::is_account_leg(rec, 'b') {
                let terms = crate::account::account_leg_terms(rec, 'b')?;
                let adapter = self.account_swap_leg(rec, 'b')?;
                let to_anyhow = |e: account_leg::LegError| anyhow::anyhow!(e.to_string());
                let (funded, finality) = adapter.verify_funding(&terms).map_err(to_anyhow)?;
                if funded.is_some() && finality == account_leg::Finality::Final {
                    let mut updated = rec.clone();
                    updated.state = State::FundedB;
                    self.store.put(&updated)?;
                    Some(format!(
                        "account leg B of {} confirmed; ready to redeem",
                        adapter.coin_id()
                    ))
                } else {
                    None
                }
            } else {
                let htlc = Self::utxo_leg_htlc(rec, 'b')?;
                match self.locate_funding_leg(rec, "b", &htlc)? {
                    Some((outpoint, confs)) if confs >= u64::from(rec.n_b) => {
                        let mut updated = rec.clone();
                        updated.htlc_b_txid = Some(outpoint.txid.to_string());
                        updated.htlc_b_vout = Some(outpoint.vout);
                        updated.htlc_b_height = Some(
                            self.backend(&rec.chain_b)?
                                .tip_height()?
                                .saturating_sub(confs),
                        );
                        updated.state = State::FundedB;
                        self.store.put(&updated)?;
                        Some(format!(
                            "UTXO leg B of {} confirmed; ready to redeem",
                            rec.chain_b.coin_id
                        ))
                    }
                    _ => None,
                }
            };
            Ok(detail.map(|detail| TickEvent {
                swap_id: rec.swap_id.clone(),
                action: "funded-b".into(),
                detail,
            }))
        })();
        if let Ok(Some(ev)) = advanced {
            return Ok(Some(ev));
        }
        // Leg B not funded yet (or its chain could not be read) — reclaim our own
        // leg A once T1 matures (quiet hold until then), the §9.5 timeout
        // fallback that a chain-B outage must not block.
        if crate::account::is_account_leg(rec, 'a') {
            self.refund_account_leg(rec, 'a')
        } else {
            self.try_refund_utxo_leg_of_mixed(rec, 'a')
        }
    }

    /// Alice's reveal is out on the account leg B; complete the swap once the
    /// claim reaches solid-block finality (spec §9.5 completion gate — the T1
    /// refund of leg A stays armed until this point). Mirrors the UTXO
    /// `(Initiator, RedeemedB)` arm's n_b-deep → `Completed` + `settled`.
    #[cfg(feature = "account-coins")]
    fn complete_account_redeem_initiator(&self, rec: &SwapRecord) -> Result<Option<TickEvent>> {
        let adapter = self.account_swap_leg(rec, 'b')?;
        let to_anyhow = |e: account_leg::LegError| anyhow::anyhow!(e.to_string());
        let txid_hex = rec.final_txid.clone().unwrap_or_default();
        let finality = if rec.final_txid.is_some() {
            let settlement = account_leg::Settlement {
                txid: hex::decode(&txid_hex).unwrap_or_default(),
            };
            adapter.nurse(&settlement).map_err(to_anyhow)?
        } else {
            // An adopted reveal (the claim was not ours to record): there is
            // no transaction to nurse, the contract's record is the witness.
            let terms = crate::account::account_leg_terms(rec, 'b')?;
            match adapter.lock_status(&terms).map_err(to_anyhow)? {
                account_leg::LockStatus::Claimed(f) => f,
                _ => account_leg::Finality::Pending,
            }
        };
        if finality == account_leg::Finality::Final {
            let mut updated = rec.clone();
            updated.state = State::Completed;
            updated.settled = true; // solid-block-final on leg B: watch retired
            self.store.put(&updated)?;
            let _ = self.tombstone_swap(&rec.swap_id); // terminal (#54)
            return Ok(Some(TickEvent {
                swap_id: rec.swap_id.clone(),
                action: "completed".into(),
                detail: txid_hex,
            }));
        }
        Ok(Some(TickEvent {
            swap_id: rec.swap_id.clone(),
            action: "account-leg".into(),
            detail: "awaiting solid-block finality of the account claim".into(),
        }))
    }

    /// Bob watches the account leg B for Alice's reveal of `s` (spec §9.4), the
    /// account-leg counterpart of the participant reveal-watch. `watch_for_reveal`
    /// re-checks `sha256(s)==H` inside the adapter; when a reveal is present we
    /// stash `s` and advance to `RedeemedB` (his redeem of leg A follows — a UTXO
    /// leg B here would mean leg A is the account leg, but in a mixed swap leg A
    /// is then UTXO, so that redeem is 4b-3e). With no reveal yet he falls through
    /// to [`Self::refund_account_leg`]: a gas-free hold until leg B's timelock
    /// (T2) matures, then he reclaims his own funded leg. The §5 drive belt (in
    /// `refund_account_leg`) still forbids a followed record from spending.
    #[cfg(feature = "account-coins")]
    fn watch_account_leg_b_participant(&self, rec: &SwapRecord) -> Result<Option<TickEvent>> {
        let terms = crate::account::account_leg_terms(rec, 'b')?;
        let adapter = self.account_swap_leg(rec, 'b')?;
        let to_anyhow = |e: account_leg::LegError| anyhow::anyhow!(e.to_string());

        if let Some(s) = adapter.watch_for_reveal(&terms).map_err(to_anyhow)? {
            let mut updated = rec.clone();
            updated.preimage = Some(hex::encode(s));
            updated.state = State::RedeemedB;
            self.store.put(&updated)?;
            return Ok(Some(TickEvent {
                swap_id: rec.swap_id.clone(),
                action: "account-reveal-seen".into(),
                detail: format!("extracted s from account leg B of {}", adapter.coin_id()),
            }));
        }
        // No reveal yet — reclaim our own leg B once its timelock matures.
        self.refund_account_leg(rec, 'b')
    }

    /// Refund the account leg `leg` of `rec` once its on-chain timelock has
    /// matured, idempotently (spec §9.6). The adapter's `refund` performs a
    /// gas-free head-block-clock pre-check and returns [`LegError::TooEarly`]
    /// before maturity, so the driver can attempt every tick and simply HOLD
    /// until the lock opens — no energy is ever spent on a premature revert. On a
    /// successful broadcast we record the refund txid, flag which leg we refunded
    /// (so the finality nurse knows it was the account leg, not the UTXO leg of a
    /// mixed swap — that refund is 4b-3e), and move to `Refunded`; the
    /// `(_, Refunded)` arm nurses it to solid-block finality.
    ///
    /// Safety mirrors the UTXO refund: the §5 drive belt forbids a followed
    /// record from spending, and the contract enforces the same timelock bound
    /// on-chain (defence in depth behind the read-only pre-check).
    #[cfg(feature = "account-coins")]
    fn refund_account_leg(&self, rec: &SwapRecord, leg: char) -> Result<Option<TickEvent>> {
        anyhow::ensure!(
            self.drives(rec.derive_scope, rec.adopted),
            "cannot refund a followed swap {}",
            rec.swap_id
        );
        let terms = crate::account::account_leg_terms(rec, leg)?;
        let adapter = self.account_swap_leg(rec, leg)?;
        let to_anyhow = |e: account_leg::LegError| anyhow::anyhow!(e.to_string());

        // Past the timelock the lock may already be refunded (another machine
        // of ours, or anyone — the contract lets any caller trigger it, and
        // the tokens only ever return to us). Adopt that instead of paying
        // for a transaction the contract would reject.
        if adapter.now_secs().map_err(to_anyhow)? >= terms.locktime {
            if let account_leg::LockStatus::Refunded(finality) =
                adapter.lock_status(&terms).map_err(to_anyhow)?
            {
                if finality != account_leg::Finality::Final {
                    return Ok(Some(TickEvent {
                        swap_id: rec.swap_id.clone(),
                        action: "account-leg".into(),
                        detail: "awaiting solid-block finality of the account refund".into(),
                    }));
                }
                let mut updated = rec.clone();
                updated.state = State::Refunded;
                updated.settled = true;
                self.store.put(&updated)?;
                let _ = self.tombstone_swap(&rec.swap_id); // terminal (#54)
                return Ok(Some(TickEvent {
                    swap_id: rec.swap_id.clone(),
                    action: "refunded".into(),
                    detail: format!(
                        "account leg '{leg}' on {} was already refunded on chain",
                        adapter.coin_id()
                    ),
                }));
            }
        }

        match adapter.refund(&terms) {
            // Not yet mature: hold cheaply (no gas spent). The contract would
            // reject this refund, so the adapter never broadcast it.
            Err(account_leg::LegError::TooEarly { now, locktime }) => Ok(Some(TickEvent {
                swap_id: rec.swap_id.clone(),
                action: "account-leg".into(),
                detail: format!(
                    "holding refund of account leg '{leg}': chain time {now} < timelock {locktime}"
                ),
            })),
            Err(e) => Err(anyhow::anyhow!(e.to_string())),
            Ok(settlement) => {
                let mut updated = rec.clone();
                updated.final_txid = Some(hex::encode(&settlement.txid));
                updated.state = State::Refunded;
                self.store.put(&updated)?;
                // Tell the finality nurse this was the account leg.
                self.store
                    .meta_set(&format!("account_refund:{}", rec.swap_id), &leg.to_string())?;
                Ok(Some(TickEvent {
                    swap_id: rec.swap_id.clone(),
                    action: "account-refund".into(),
                    detail: format!("refunded account leg '{leg}' on {}", adapter.coin_id()),
                }))
            }
        }
    }

    /// Nurse a broadcast account refund to solid-block finality, then retire the
    /// watch (settled + tombstone) — the refund counterpart of
    /// [`Self::complete_account_redeem_initiator`]. Clears the `account_refund`
    /// flag on completion.
    #[cfg(feature = "account-coins")]
    fn nurse_account_refund(&self, rec: &SwapRecord, leg: char) -> Result<Option<TickEvent>> {
        let adapter = self.account_swap_leg(rec, leg)?;
        let to_anyhow = |e: account_leg::LegError| anyhow::anyhow!(e.to_string());
        let txid_hex = rec.final_txid.clone().unwrap_or_default();
        let settlement = account_leg::Settlement {
            txid: hex::decode(&txid_hex).unwrap_or_default(),
        };
        if adapter.nurse(&settlement).map_err(to_anyhow)? == account_leg::Finality::Final {
            let mut updated = rec.clone();
            updated.settled = true; // solid-block-final refund: watch retired
            self.store.put(&updated)?;
            self.store
                .meta_del(&format!("account_refund:{}", rec.swap_id))?;
            let _ = self.tombstone_swap(&rec.swap_id); // terminal (#54)
            return Ok(Some(TickEvent {
                swap_id: rec.swap_id.clone(),
                action: "refunded".into(),
                detail: txid_hex,
            }));
        }
        Ok(Some(TickEvent {
            swap_id: rec.swap_id.clone(),
            action: "account-leg".into(),
            detail: "awaiting solid-block finality of the account refund".into(),
        }))
    }

    /// Bob watches the UTXO leg B for Alice's reveal of `s` (spec §9.4) in the
    /// MIRROR orientation of a mixed swap — leg A the account leg he will claim,
    /// leg B the UTXO leg he funded. The UTXO counterpart of
    /// [`Self::watch_account_leg_b_participant`]: when a spend of his leg-B HTLC
    /// carries a valid preimage he stashes `s` and advances to `RedeemedB` (his
    /// account leg-A claim follows); a spend WITHOUT a preimage is his own refund
    /// or a same-seed settlement, so he re-arms the chain reconcile (#201) rather
    /// than guess; with no spend yet he falls through to reclaim his own leg B
    /// once T2 matures ([`Self::refund_utxo_leg_of_mixed`], a benign MTP hold
    /// until then). `s` here is public, re-checked against `H` by
    /// `extract_preimage`.
    ///
    /// Deferred to 4b-3f (needs the account sibling's state / a mixed clock): the
    /// leg-B funding resync + fee-bump belts (`maybe_resync_funding_v1` /
    /// `maybe_bump_funding_v1`) the whole-swap participant arm runs first — both
    /// build their `Htlc` via `swap_params`, which a mixed swap has none for.
    #[cfg(feature = "account-coins")]
    fn watch_utxo_leg_b_participant(&self, rec: &SwapRecord) -> Result<Option<TickEvent>> {
        let backend_b = self.backend(&rec.chain_b)?;
        // As in the whole-swap arm: heal a stale leg-B pointer first (the
        // reveal watch below pins the outpoint), then nurse our own funding
        // while it is unconfirmed.
        // Best effort: a nurse error must not stop the reveal watch.
        if self.drives(rec.derive_scope, rec.adopted) {
            if let Ok(Some(ev)) = self.maybe_resync_funding_v1(rec, "b", &backend_b) {
                return Ok(Some(ev));
            }
            if let Ok(Some(ev)) = self.maybe_bump_funding_v1(rec, "b", &backend_b) {
                return Ok(Some(ev));
            }
        }
        let htlc = Self::utxo_leg_htlc(rec, 'b')?;
        let outpoint_b = OutPoint {
            txid: bitcoin::Txid::from_str(rec.htlc_b_txid.as_deref().context("no HTLC B")?)?,
            vout: rec.htlc_b_vout.context("no HTLC B vout")?,
        };
        let spend = backend_b.find_spend_witness(
            &outpoint_b,
            &htlc.script_pubkey(),
            rec.htlc_b_height.unwrap_or(0),
        )?;
        if let Some(witness) = spend {
            if let Some(s) = extract_preimage(&witness, &parse_hash(&rec.hash_h)?) {
                let mut updated = rec.clone();
                updated.preimage = Some(hex::encode(s));
                updated.state = State::RedeemedB;
                self.store.put(&updated)?;
                return Ok(Some(TickEvent {
                    swap_id: rec.swap_id.clone(),
                    action: "reveal-seen".into(),
                    detail: format!("extracted s from UTXO leg B of {}", rec.chain_b.coin_id),
                }));
            }
            // Spent without a preimage: our own refund, or a same-seed machine's
            // settlement we have not derived yet. Re-arm the chain reconcile.
            self.request_reconcile(&rec.swap_id);
            return Ok(None);
        }
        // No reveal yet — reclaim our own UTXO leg B once its timelock matures
        // (quiet hold until T2).
        self.try_refund_utxo_leg_of_mixed(rec, 'b')
    }

    /// Bob claims the account leg A with the `s` he extracted from the UTXO leg
    /// B (spec §9.4) in the MIRROR orientation — the account counterpart of
    /// [`Self::redeem_utxo_leg_a_of_mixed_participant`]. On the first visit
    /// (no claim txid yet) he claims through `SwapLeg` (idempotently — a reveal
    /// already present means a prior attempt landed, which he ADOPTs as final
    /// since the reveal IS the claim on-chain); once the claim txid is recorded
    /// he nurses it to solid-block finality, then completes + retires the watch.
    /// The §5 drive belt forbids a followed record from spending.
    #[cfg(feature = "account-coins")]
    fn claim_account_leg_a_participant(&self, rec: &SwapRecord) -> Result<Option<TickEvent>> {
        anyhow::ensure!(
            self.drives(rec.derive_scope, rec.adopted),
            "cannot redeem a followed swap {}",
            rec.swap_id
        );
        let terms = crate::account::account_leg_terms(rec, 'a')?;
        let adapter = self.account_swap_leg(rec, 'a')?;
        let to_anyhow = |e: account_leg::LegError| anyhow::anyhow!(e.to_string());

        let complete = |engine: &Self, detail: String| -> Result<Option<TickEvent>> {
            let mut updated = rec.clone();
            updated.state = State::Completed;
            updated.settled = true; // solid-block-final on leg A: watch retired
            engine.store.put(&updated)?;
            let _ = engine.tombstone_swap(&rec.swap_id); // terminal (#54)
            Ok(Some(TickEvent {
                swap_id: rec.swap_id.clone(),
                action: "completed".into(),
                detail,
            }))
        };

        // Not yet claimed by us: claim now (or adopt a reveal already on-chain).
        if rec.final_txid.is_none() {
            if adapter
                .watch_for_reveal(&terms)
                .map_err(to_anyhow)?
                .is_some()
            {
                // The reveal is already on-chain — the claim executed; adopt it.
                return complete(
                    self,
                    format!("adopted account leg-A claim of {}", adapter.coin_id()),
                );
            }
            let s = parse_hash(
                rec.preimage
                    .as_deref()
                    .context("participant at RedeemedB without the revealed preimage")?,
            )?;
            anyhow::ensure!(
                crate::account::sha256_eq(&s, &terms.hashlock),
                "refusing to claim: sha256(s) != H for swap {}",
                rec.swap_id
            );
            let settlement = adapter.claim(&terms, &s).map_err(to_anyhow)?;
            let mut updated = rec.clone();
            updated.final_txid = Some(hex::encode(&settlement.txid));
            self.store.put(&updated)?;
            return Ok(Some(TickEvent {
                swap_id: rec.swap_id.clone(),
                action: "account-redeem".into(),
                detail: format!(
                    "claimed account leg A of {} (claim {})",
                    adapter.coin_id(),
                    hex::encode(&settlement.txid)
                ),
            }));
        }

        // Claim broadcast — complete once it reaches solid-block finality.
        let settlement = account_leg::Settlement {
            txid: hex::decode(rec.final_txid.clone().unwrap_or_default()).unwrap_or_default(),
        };
        if adapter.nurse(&settlement).map_err(to_anyhow)? == account_leg::Finality::Final {
            return complete(self, rec.final_txid.clone().unwrap_or_default());
        }
        Ok(Some(TickEvent {
            swap_id: rec.swap_id.clone(),
            action: "account-leg".into(),
            detail: "awaiting solid-block finality of the account leg-A claim".into(),
        }))
    }

    /// The UTXO leg `'a'`/`'b'` of a mixed swap as a standalone [`crate::htlc::Htlc`],
    /// built from the record and that ONE leg's `ChainParams` — never the
    /// account leg's (which has none). This is the leg-local counterpart of
    /// [`crate::swap::SwapParams::htlc_a`] / `htlc_b`: it exists because
    /// `swap_params` demands BOTH legs' params (the account leg has none, so it
    /// cannot be built for a mixed swap), yet each per-leg HTLC only ever needs
    /// its own chain. The composition — keys, locktime, wrap, dust floor — is
    /// identical to the whole-swap builder, so a pure-UTXO leg reconstructs
    /// byte-for-byte; only the account leg of the pair is routed around. The
    /// foundation of 4b-3e's leg-local fund / verify / redeem / refund, none of
    /// which touch the hardened whole-swap helpers.
    #[cfg(feature = "account-coins")]
    fn utxo_leg_htlc(rec: &SwapRecord, leg: char) -> Result<crate::htlc::Htlc> {
        let hash_h = parse_hash(&rec.hash_h)?;
        let (redeem, refund, locktime, chain) = match leg {
            // Leg A: Bob redeems with `s`, Alice refunds at T1 (spec §6).
            'a' => (
                parse_pubkey(
                    rec.bob_redeem_pubkey_a
                        .as_deref()
                        .context("handshake incomplete: no accept yet")?,
                    "bob redeem A",
                )?,
                parse_pubkey(&rec.alice_refund_pubkey_a, "alice refund A")?,
                rec.t1,
                &rec.chain_a,
            ),
            // Leg B: Alice redeems with `s`, Bob refunds at T2.
            'b' => (
                parse_pubkey(&rec.alice_redeem_pubkey_b, "alice redeem B")?,
                parse_pubkey(
                    rec.bob_refund_pubkey_b
                        .as_deref()
                        .context("handshake incomplete: no accept yet")?,
                    "bob refund B",
                )?,
                rec.t2,
                &rec.chain_b,
            ),
            _ => anyhow::bail!("leg must be 'a' or 'b', got {leg:?}"),
        };
        // Fails for an account leg (no UTXO `ChainParams`) — by design: the
        // caller only ever asks for the UTXO leg of the mixed pair.
        let cp = chain_params(chain)?;
        Ok(crate::htlc::Htlc::new(hash_h, redeem, refund, locktime)?
            .with_wrap(crate::registry::htlc_wrap_for(cp.coin_id)?)
            .with_min_output(cp.dust_floor_sat))
    }

    /// Fund the UTXO leg `'a'`/`'b'` of a mixed swap through the SHARED hardened
    /// money-path ([`Self::fund_utxo_leg_body`]) — the account driver's
    /// counterpart of `fund`'s UTXO funding, reusing the F3 / adopt /
    /// `FundingQueued` / pointer / refund-presign belts rather than duplicating
    /// them (owner decision). Builds the leg's `Htlc` via
    /// [`Self::utxo_leg_htlc`] (no `swap_params`), carries the §5 drive belt, and
    /// advances state + persists inside the body. The `funded` courtesy envelope
    /// the body returns is sent to the counterparty, best effort: they find the
    /// lock by the HTLC's script without it, the note only says where it is.
    ///
    /// Deferred to 4b-3f (cross-leg, needs the account leg's state): the
    /// participant's §7.4 fund-deadline and the chain-A reorg re-verify that
    /// `fund` runs before funding leg B — here that sibling is the account leg.
    #[cfg(feature = "account-coins")]
    fn fund_utxo_leg_of_mixed(&self, rec: &SwapRecord, leg: char) -> Result<Option<TickEvent>> {
        anyhow::ensure!(
            self.drives(rec.derive_scope, rec.adopted),
            "refusing to fund the UTXO leg of swap {}: it belongs to another \
             machine (followed, not driven) — take it over first",
            rec.swap_id
        );
        // Gas gate on the OTHER leg, which we will claim: locking our coins
        // here while our account cannot pay for that claim would leave us
        // waiting out the refund timelock for nothing. Fail closed before any
        // funds move (the funder of an account leg is gated in
        // `fund_account_leg`).
        let claim_leg = if leg == 'a' { 'b' } else { 'a' };
        if crate::account::is_account_leg(rec, claim_leg) {
            let terms = crate::account::account_leg_terms(rec, claim_leg)?;
            let adapter = self.account_swap_leg(rec, claim_leg)?;
            adapter.preflight(&terms).map_err(|e| {
                anyhow::anyhow!(
                    "not funding the {} leg: the {} account cannot pay to claim \
                     the other leg ({e})",
                    if leg == 'a' {
                        &rec.chain_a.coin_id
                    } else {
                        &rec.chain_b.coin_id
                    },
                    adapter.coin_id()
                )
            })?;
        }
        let leg_s = leg.to_string();
        let htlc = Self::utxo_leg_htlc(rec, leg)?;
        let (chain, amount) = match leg {
            'a' => (rec.chain_a.clone(), rec.amount_a),
            _ => (rec.chain_b.clone(), rec.amount_b),
        };
        let (updated, funded_envelope) =
            self.fund_utxo_leg_body(rec.clone(), &leg_s, chain, htlc, amount, &rec.swap_id)?;
        self.announce_mixed_funding(&updated, &funded_envelope);
        Ok(Some(TickEvent {
            swap_id: rec.swap_id.clone(),
            action: "utxo-fund".into(),
            detail: format!(
                "funded UTXO leg '{leg}' of {} ({amount} sat), now {:?}",
                match leg {
                    'a' => &rec.chain_a.coin_id,
                    _ => &rec.chain_b.coin_id,
                },
                updated.state
            ),
        }))
    }

    /// Alice reveals `s` on the UTXO leg B of a mixed swap (leg A is the account
    /// leg she funded) through the shared [`Self::redeem_utxo_leg_b_initiator_body`]
    /// — the UTXO counterpart of [`Self::claim_account_leg_b_initiator`]. The
    /// §7.4 reveal-deadline guard and the confirmation gate live in that shared
    /// body, so this cannot skip them. Carries the §5 drive belt and advances
    /// `FundedB → RedeemedB`; the redeem's burial to `Completed` is the
    /// leg-B-UTXO branch of the `(Initiator, RedeemedB)` arm (4b-3e-3b).
    #[cfg(feature = "account-coins")]
    fn redeem_utxo_leg_b_of_mixed_initiator(&self, rec: &SwapRecord) -> Result<Option<TickEvent>> {
        anyhow::ensure!(
            self.drives(rec.derive_scope, rec.adopted),
            "cannot redeem a followed swap {}",
            rec.swap_id
        );
        let htlc = Self::utxo_leg_htlc(rec, 'b')?;
        let updated = self.redeem_utxo_leg_b_initiator_body(rec.clone(), &htlc)?;
        Ok(Some(TickEvent {
            swap_id: rec.swap_id.clone(),
            action: "utxo-auto-redeem".into(),
            detail: format!(
                "revealed s on UTXO leg B of {}{}",
                rec.chain_b.coin_id,
                updated
                    .final_txid
                    .map(|t| format!(" (redeem {t})"))
                    .unwrap_or_default()
            ),
        }))
    }

    /// Bury Alice's UTXO-leg-B redeem of a mixed swap to `Completed` through the
    /// shared [`Self::bury_redeemed_leg_b_initiator`] — the leg-B-UTXO branch of
    /// the `(Initiator, RedeemedB)` driver arm, the UTXO counterpart of
    /// [`Self::complete_account_redeem_initiator`]. Read-only until n_b depth, so
    /// no drive belt is needed (the nurse within re-broadcasts only our own,
    /// already-written redeem).
    #[cfg(feature = "account-coins")]
    fn bury_utxo_leg_b_of_mixed_initiator(&self, rec: &SwapRecord) -> Result<Option<TickEvent>> {
        let backend_b = self.backend(&rec.chain_b)?;
        self.bury_redeemed_leg_b_initiator(rec, &backend_b)
    }

    /// Bob claims the UTXO leg A of a mixed swap once he has extracted `s` from
    /// the account leg B ([`Self::watch_account_leg_b_participant`] stashed it in
    /// `preimage` on the → `RedeemedB` transition), through the shared
    /// [`Self::redeem_utxo_leg_a_participant_body`] — the UTXO counterpart of the
    /// account-leg-A claim. Advances to `Completed` and retires the watch,
    /// mirroring `redeem`'s post-match `claim_pending` clear + tombstone. The §5
    /// drive belt forbids a followed record from spending.
    #[cfg(feature = "account-coins")]
    fn redeem_utxo_leg_a_of_mixed_participant(
        &self,
        rec: &SwapRecord,
    ) -> Result<Option<TickEvent>> {
        anyhow::ensure!(
            self.drives(rec.derive_scope, rec.adopted),
            "cannot redeem a followed swap {}",
            rec.swap_id
        );
        let hex_s = rec
            .preimage
            .as_deref()
            .context("participant at RedeemedB without the revealed preimage")?;
        let preimage = parse_hash(hex_s)?;
        let htlc = Self::utxo_leg_htlc(rec, 'a')?;
        let updated = self.redeem_utxo_leg_a_participant_body(rec.clone(), &htlc, preimage)?;
        // Mirror redeem()'s post-match bookkeeping for a completed claim.
        self.store
            .meta_del(&format!("claim_pending:{}", updated.swap_id))?;
        let _ = self.tombstone_swap(&updated.swap_id); // terminal (#54)
        Ok(Some(TickEvent {
            swap_id: rec.swap_id.clone(),
            action: "utxo-redeem".into(),
            detail: format!(
                "claimed UTXO leg A of {} with the revealed s{}",
                rec.chain_a.coin_id,
                updated
                    .final_txid
                    .map(|t| format!(" (redeem {t})"))
                    .unwrap_or_default()
            ),
        }))
    }

    /// Reclaim the UTXO leg of a mixed swap once its on-chain timelock (T1 for
    /// the initiator's leg A, T2 for the participant's leg B) has matured,
    /// through the shared hardened [`Self::refund_utxo_leg_body`] — the UTXO
    /// counterpart of [`Self::refund_account_leg`]. Selects the per-leg
    /// `(chain, htlc, outpoint, amount, locktime)` the way `refund` does but by
    /// leg, building the leg-local `Htlc` via [`Self::utxo_leg_htlc`] (no
    /// `swap_params`). The §5 drive belt and the M6/M7 readiness + race backstops
    /// live in the shared body: before maturity it returns the body's benign
    /// "refund not yet valid" MTP error (the UTXO analogue of the account leg's
    /// gas-free `TooEarly` hold), so attempting every tick is safe.
    #[cfg(feature = "account-coins")]
    fn refund_utxo_leg_of_mixed(&self, rec: &SwapRecord, leg: char) -> Result<Option<TickEvent>> {
        let htlc = Self::utxo_leg_htlc(rec, leg)?;
        let (chain, amount, txid, vout, locktime) = match leg {
            'a' => (
                rec.chain_a.clone(),
                rec.amount_a,
                rec.htlc_a_txid.as_deref(),
                rec.htlc_a_vout,
                rec.t1,
            ),
            _ => (
                rec.chain_b.clone(),
                rec.amount_b,
                rec.htlc_b_txid.as_deref(),
                rec.htlc_b_vout,
                rec.t2,
            ),
        };
        let outpoint = OutPoint {
            txid: bitcoin::Txid::from_str(txid.context("nothing funded")?)?,
            vout: vout.context("nothing funded")?,
        };
        let updated =
            self.refund_utxo_leg_body(rec.clone(), chain, htlc, outpoint, amount, locktime)?;
        Ok(Some(TickEvent {
            swap_id: rec.swap_id.clone(),
            action: "utxo-refund".into(),
            detail: format!(
                "refunded UTXO leg '{leg}' of {}{}",
                match leg {
                    'a' => &rec.chain_a.coin_id,
                    _ => &rec.chain_b.coin_id,
                },
                updated
                    .final_txid
                    .map(|t| format!(" ({t})"))
                    .unwrap_or_default()
            ),
        }))
    }

    /// Core-RPC-primary backend list (the node-backed shape): the primary —
    /// and any further Core URLs — are stateless per-call HTTP clients;
    /// Electrum secondaries come from the shared pool so their TCP+TLS
    /// connections persist across calls (issue #87). Only the ACTIVE
    /// Electrum views join (issue #98) — the rest of the configured list
    /// is cold standby, promoted by the `ServerSet` when a slot frees up.
    fn node_backend(
        &self,
        coin_id: &str,
        params: &'static ChainParams,
        urls: &str,
    ) -> Result<MultiBackend> {
        let urls: Vec<&str> = urls
            .split(',')
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .collect();
        for url in &urls {
            anyhow::ensure!(
                url.starts_with("http://")
                    || url.starts_with("tcp://")
                    || url.starts_with("ssl://"),
                "unsupported backend URL scheme in {url:?} (http:// | tcp:// | ssl://)"
            );
        }
        let electrum: Vec<&str> = urls
            .iter()
            .copied()
            .filter(|u| u.starts_with("tcp://") || u.starts_with("ssl://"))
            .collect();
        let views = self
            .server_set
            .select(coin_id, &electrum, crate::server_health::ACTIVE_VIEWS);
        let mut backends: Vec<Box<dyn ChainBackend>> = Vec::new();
        for url in &urls {
            if url.starts_with("http://") {
                backends.push(Box::new(crate::chain::CoreRpcBackend::new(params, url)?));
            } else if views.contains(url) {
                backends.push(Box::new(
                    self.electrum_pool.get(params, coin_id, url, &views)?,
                ));
            }
        }
        MultiBackend::from_backends(backends)
    }

    /// Electrum-only URL list ⇒ nodeless mode: the primary becomes a
    /// [`crate::wallet_bdk::BdkWalletBackend`] (bdk wallet from the Pact
    /// mnemonic's BIP-86 branch over the ELECTED home server, #99); the
    /// active view servers join as independent chain views. A locked — or
    /// absent — seed keeps chain reads working and surfaces
    /// through `wallet_locked`, exactly like an encrypted, locked Core
    /// wallet.
    fn nodeless_backend(
        &self,
        coin_id: &str,
        params: &'static ChainParams,
        urls: &str,
    ) -> Result<MultiBackend> {
        let urls: Vec<&str> = urls
            .split(',')
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .collect();
        anyhow::ensure!(
            urls.iter()
                .all(|u| u.starts_with("tcp://") || u.starts_with("ssl://")),
            "nodeless coin {coin_id}: a Core-RPC (http://) URL must come FIRST in the \
             backend list to be the funding wallet — Electrum-first lists must be \
             Electrum-only"
        );
        // A single lying/withholding server must not be our only chain view
        // while real funds move (spec §10). Test networks may run on one.
        if params.network == Network::Mainnet {
            anyhow::ensure!(
                urls.len() >= 2,
                "nodeless coin {coin_id} on mainnet needs at least 2 Electrum servers \
                 (independent chain views) — add a second URL"
            );
        }
        // Active set (issue #98) + home election (#99): the wallet HOME is
        // ELECTED — sticky on the incumbent, re-homed only when it is
        // inside a failure backoff window. The sync worker follows via
        // `ensure_worker`/`set_chain` (its subscriptions are pinned to the
        // connection instance and rebuild with a full resync on the new
        // socket); the bdk store itself is server-agnostic (genesis-checked
        // at load, checkpoint reconciliation in `chain_update`). The view
        // slots are picked separately; everything else in the list is cold
        // standby with no pooled connection at all.
        let home = self
            .server_set
            .select_home(coin_id, &urls)
            .expect("nonempty url list");
        let view_candidates: Vec<&str> = urls.iter().copied().filter(|u| *u != home).collect();
        let views = self.server_set.select(
            coin_id,
            &view_candidates,
            crate::server_health::ACTIVE_VIEWS,
        );
        let live: Vec<&str> = std::iter::once(home).chain(views.iter().copied()).collect();
        // The primary chain view: the coin's pooled long-lived connection.
        // The sync worker dials the same server on its OWN connection (see
        // WalletManager::ensure_worker) so each socket has one caller
        // domain — engine RPCs here (serialized by the registry lock), the
        // worker there.
        let primary = self.electrum_pool.get(params, coin_id, home, &live)?;
        let view_backends: Vec<std::sync::Arc<crate::chain::ElectrumBackend>> = views
            .iter()
            .map(|url| self.electrum_pool.get(params, coin_id, url, &live))
            .collect::<Result<_>>()?;
        let wallet = match self.store.seed() {
            Ok(seed) => {
                // The nodeless wallet is a branch of the same mnemonic
                // (docs/design/NODELESS_WALLET.md D1): BIP-86 on every
                // Taproot chain, the best the chain supports otherwise.
                let handle = self.wallet_manager.open(
                    coin_id,
                    params,
                    seed.wallet(),
                    wallet_kind_for(coin_id)?,
                )?;
                let worker = self
                    .wallet_manager
                    .ensure_worker(coin_id, params, home, &handle)?;
                Some((handle, worker))
            }
            Err(_) => None, // locked or absent seed: chain-reads-only backend
        };
        let mut backends: Vec<Box<dyn ChainBackend>> =
            vec![Box::new(crate::wallet_bdk::BdkWalletBackend::new(
                params,
                primary,
                view_backends.clone(),
                wallet,
            ))];
        for view in view_backends {
            backends.push(Box::new(view));
        }
        MultiBackend::from_backends(backends)
    }

    /// Seconds since the coin's nodeless wallet cache was last confirmed
    /// against its home server — `None` for node-backed coins or before
    /// the worker's first completed pass. The "balance as of" signal
    /// (#99): it stops advancing while the home is unreachable.
    pub fn wallet_sync_age_secs(&self, coin_id: &str) -> Option<u64> {
        self.wallet_manager.sync_age(coin_id).map(|d| d.as_secs())
    }

    /// Passive health snapshots for one coin's configured Electrum servers,
    /// in configured order (pactd `serverstatus`, the Network page's data).
    /// A pure in-memory read of the shared health cells — it never dials,
    /// never probes: servers this run has not touched report `untested`
    /// (issue #98). Core-RPC (`http://`) entries are skipped — the health
    /// registry covers Electrum transports only.
    pub fn server_status(
        &self,
        coin_id: &str,
    ) -> Result<Vec<crate::server_health::HealthSnapshot>> {
        let urls = self
            .coins
            .get(coin_id)
            .with_context(|| format!("coin {coin_id:?} is not configured"))?;
        // An account coin's endpoints: the same picture, without a wallet
        // home (there is no wallet connection to keep - every request stands
        // alone). "view" = one of the active ones.
        #[cfg(feature = "account-coins")]
        if crate::is_account_coin(coin_id) {
            return Ok(
                account_leg::http::endpoint_status(&self.account_endpoints(coin_id))
                    .into_iter()
                    .map(|s| crate::server_health::HealthSnapshot {
                        coin_id: coin_id.to_string(),
                        url: s.url,
                        state: s.state.to_string(),
                        role: s
                            .active
                            .map(|a| if a { "view" } else { "standby" }.to_string()),
                        retry_in_secs: s.retry_in_secs,
                        latency_ms: s.latency_ms,
                        last_ok_secs_ago: s.last_ok_secs_ago,
                        last_error: s.last_error,
                        last_error_secs_ago: s.last_error_secs_ago,
                        requests: s.requests,
                        failures: s.failures,
                    })
                    .collect(),
            );
        }
        let urls: Vec<&str> = urls
            .split(',')
            .map(str::trim)
            .filter(|u| u.starts_with("tcp://") || u.starts_with("ssl://"))
            .collect();
        let mut snaps = crate::server_health::coin_snapshots(coin_id, &urls);
        // Roles from the sticky maps — a PEEK, not an election: display
        // reads must never move routing state. A coin that has not routed
        // this run shows no roles, which is the honest answer.
        let home = self.server_set.current_home(coin_id);
        let views = self.server_set.current_views(coin_id);
        let routed = home.is_some() || !views.is_empty();
        for snap in &mut snaps {
            snap.role = if home.as_deref() == Some(snap.url.as_str()) {
                Some("wallet".to_string())
            } else if views.iter().any(|v| v == &snap.url) {
                Some("view".to_string())
            } else if routed {
                Some("standby".to_string())
            } else {
                None
            };
        }
        Ok(snaps)
    }

    /// Live reachability gate for both legs of a swap: each coin's node must be
    /// reachable **and** serve the right chain (genesis check, via
    /// [`Self::backend`]) right now. Run at the network-facing swap-initiation
    /// entry points (`post_board_offer`, `take_board_offer`, `take_offer_slip`)
    /// so advertising or taking a swap with a down node is refused up front with
    /// a clear message, rather than failing later mid-swap. The pure envelope
    /// builders (`offer`/`accept`/`make_private_offer`) don't touch a node, so
    /// they're not gated here — funding still fails loudly if a chain is down.
    /// Mirrors the per-coin check the UI shows in `listcoins`.
    fn ensure_chains_live(&self, chains: &[&ChainRef]) -> Result<()> {
        for c in chains {
            #[cfg(feature = "account-coins")]
            if is_account_chain(c) {
                self.ensure_account_chain_ready(c)?;
                continue;
            }
            let backend = self.backend(c).with_context(|| {
                format!(
                    "chain {} is unreachable — check that its node is running and \
                     configured in Satchel before starting a swap",
                    c.coin_id
                )
            })?;
            backend.tip_height().with_context(|| {
                format!(
                    "chain {} is unreachable — check that its node is running and \
                     configured in Satchel before starting a swap",
                    c.coin_id
                )
            })?;
            // The quorum reads above tolerate a dead server behind healthy
            // siblings — right for display, but the FUNDING WALLET's own
            // server must answer before we commit to a swap it will have
            // to fund (issue #98; the wallet re-homes in #99).
            backend.wallet_view_live().with_context(|| {
                format!(
                    "the {} wallet's server is unreachable — the swap could not be \
                     funded; check the coin's first backend URL or wait for it to recover",
                    c.coin_id
                )
            })?;
        }
        Ok(())
    }

    /// An account chain is ready for a new swap: its node answers, and our
    /// wallet account holds the gas reserve. EVERY swap on the chain costs us
    /// gas, whichever side we are on — funding the leg (and maybe refunding
    /// it), or claiming it — so this gates posting and taking alike. A swap
    /// that cannot pay for its own exit is never started.
    #[cfg(feature = "account-coins")]
    fn ensure_account_chain_ready(&self, chain: &ChainRef) -> Result<()> {
        let seed = self.store.seed()?;
        let leg = crate::account::build_tvm_wallet_leg(
            &seed,
            &chain.coin_id,
            chain.network,
            self.account_endpoints(&chain.coin_id),
        )?;
        account_leg::AccountLeg::now_secs(&leg).map_err(|e| {
            anyhow::anyhow!(
                "chain {} is unreachable — check its endpoint in Satchel before \
                 starting a swap ({e})",
                chain.coin_id
            )
        })?;
        leg.ensure_gas_reserve().map_err(|e| {
            anyhow::anyhow!(
                "your {} account cannot pay the network fees of a swap: {e}",
                chain.coin_id
            )
        })
    }

    /// Funds gate for an account coin we are about to lock: the token balance
    /// covers `amount` (fees are gas, gated by `ensure_account_chain_ready`).
    #[cfg(feature = "account-coins")]
    fn ensure_account_balance(&self, chain: &ChainRef, amount: u64, what: &str) -> Result<()> {
        let balance = self
            .wallet_balance(chain.network, &chain.coin_id)
            .with_context(|| {
                format!(
                    "couldn't read the {} balance to confirm this swap is fundable",
                    chain.coin_id
                )
            })?;
        ensure!(
            balance >= amount,
            "insufficient {} balance {what}: have {balance} base units, need {amount}",
            chain.coin_id
        );
        self.ensure_account_chain_ready(chain)
    }

    /// Coin ids with a configured chain-data backend (display order: the
    /// shipped registry order, then any extras). Drives `listcoins`/`listpairs`.
    pub fn configured_coins(&self) -> Vec<String> {
        let mut ordered: Vec<String> = registry::all()
            .iter()
            .map(|c| c.id.to_string())
            .filter(|id| self.coins.contains_key(id))
            .collect();
        for id in self.coins.keys() {
            if !ordered.contains(id) {
                ordered.push(id.clone());
            }
        }
        ordered
    }

    /// The Core-wallet name a coin's primary backend is scoped to, parsed from
    /// its configured URL (`…/wallet/<name>`). `None` when the URL carries no
    /// wallet path (the node's *default* wallet — i.e. wallet ops are NOT
    /// explicitly scoped). Ground truth for display: it reflects exactly the
    /// endpoint every wallet RPC for this coin hits. The primary is the first
    /// comma-separated backend (the wallet-qualified Core RPC).
    pub fn coin_wallet(&self, coin_id: &str) -> Option<String> {
        let url = self.coins.get(coin_id)?;
        let primary = url.split(',').next().unwrap_or(url);
        let after = primary.split("/wallet/").nth(1)?;
        let name = after.split(['/', '?', '#']).next().unwrap_or(after);
        (!name.is_empty()).then(|| name.to_string())
    }

    /// Whether `coin_id` is configured NODELESS (docs/design/NODELESS_WALLET.md D5):
    /// its backend list has no Core-RPC primary, so the wallet is the bdk one
    /// derived from the Pact seed. Mirrors the [`Engine::backend`] dispatch
    /// without building a backend; the UI keys the send/receive/activity
    /// surface (and the "pact seed" wallet label) off this.
    pub fn coin_nodeless(&self, coin_id: &str) -> bool {
        let Some(urls) = self.coins.get(coin_id) else {
            return false;
        };
        match urls.split(',').map(str::trim).find(|u| !u.is_empty()) {
            Some(url) => !url.starts_with("http://"),
            None => false,
        }
    }

    /// The confirmation depth (reorg-safety / finality) to require for `chain`:
    /// the operator's per-coin setting if present, else the network/spacing
    /// [`default_confirmations`] heuristic. The single source of truth for
    /// N_a/N_b across v1 and v2. Operator values are CLAMPED into
    /// [`confirmation_bounds`] — a legacy or hand-edited config can therefore
    /// never produce a depth the handshake validation would reject (the
    /// failure mode of the 2026-07-08 mainnet incident, where a taker's
    /// btc=2 setting silently killed every v2 take under the old ≥6 floor).
    pub fn confirmations_for(&self, chain: &ChainRef) -> Result<u32> {
        if is_account_chain(chain) {
            ensure_chain_known(chain)?;
            return Ok(ACCOUNT_LEG_CONFS);
        }
        let params = chain_params(chain)?;
        let (floor, cap) = confirmation_bounds(params);
        if let Some(n) = self.coin_confirmations.get(&chain.coin_id) {
            return Ok((*n).clamp(floor, cap));
        }
        Ok(default_confirmations(params))
    }

    fn funding_fee(&self, backend: &MultiBackend, amount: u64) -> Result<SendFee> {
        let market = backend.fee_rate_for_kvb(backend.funding_conf_target(), false)?;
        // Per-chain ceiling (never below 10x the chain's minimum).
        let ceiling = self.fee_bump.chain_ceiling_sat_kvb(backend.params());
        let rate = market.min(ceiling);
        ensure!(
            rate >= backend.params().min_feerate_sat_kvb,
            "local funding fee ceiling below relay floor"
        );
        // Economics are checked before offering/taking. After commitment a
        // market jump lowers our chosen rate to the agreed value budget instead
        // of introducing a new refusal that strands the counterparty's funding.
        let rate = rate
            .min((amount.saturating_mul(1000) / 2000).max(backend.params().min_feerate_sat_kvb));
        Ok(SendFee::RatePerKvb(rate))
    }

    #[cfg(test)]
    fn check_funding_economics(amount: u64, market_kvb: u64) -> Result<()> {
        Self::check_funding_economics_on(amount, market_kvb, 330, REDEEM_TX_VSIZE)
    }

    /// [`Self::check_funding_economics`] with the leg's own dust base
    /// (`max(330, chain dust floor)`) and redeem size (P2WSH or P2SH).
    fn check_funding_economics_on(
        amount: u64,
        market_kvb: u64,
        dust_base: u64,
        redeem_vsize: u64,
    ) -> Result<()> {
        let reserve_rate = market_kvb
            .div_ceil(1000)
            .saturating_mul(3)
            .max(crate::swap::OFFER_PLANNING_FEERATE);
        let minimum = dust_base.saturating_add(reserve_rate.saturating_mul(redeem_vsize));
        ensure!(
            amount >= minimum,
            "leg too small for current settlement fee reserve (need {minimum} sat)"
        );
        ensure!(market_kvb <= amount.saturating_mul(1000) / 2000,
            "funding fee exceeds amount-relative budget; choose a larger leg or wait for lower fees");
        Ok(())
    }

    fn preflight_funding_economics(&self, chain: &ChainRef, amount: u64) -> Result<()> {
        if chain.network == Network::Regtest {
            return Ok(());
        }
        let backend = self.backend(chain)?;
        let params = backend.params();
        let rate = backend
            .fee_rate_for_kvb(backend.funding_conf_target(), false)?
            .min(self.fee_bump.chain_ceiling_sat_kvb(params));
        // The leg's own dust base and redeem size.
        let redeem_vsize = match crate::registry::htlc_wrap_for(&chain.coin_id)? {
            crate::htlc::HtlcWrap::P2wsh => REDEEM_TX_VSIZE,
            crate::htlc::HtlcWrap::P2sh => crate::swap::REDEEM_TX_VSIZE_P2SH,
        };
        Self::check_funding_economics_on(
            amount,
            rate,
            330u64.max(params.dust_floor_sat),
            redeem_vsize,
        )
    }

    /// The cooperative-redeem feerate (sat/vB) the initiator fixes at init for
    /// `chain` (M2): the **live market** rate at the funding-class (~30-min)
    /// target — the committed fee can't be re-signed, and hours may pass between
    /// signing and the actual claim, so the commitment must not start life in
    /// the slow lane (the 2026-07-21 mainnet claim committed at the old 6-econ
    /// rate and missed four blocks). Floored at [`MIN_REDEEM_FEERATE`]
    /// (min-relay) and clamped to the **protocol** [`MAX_REDEEM_FEERATE`] (NOT
    /// the local `max_feerate_sat_vb` bump ceiling); the deadline-aware CPFP
    /// child still lifts it if the market climbs while it's pending. On regtest
    /// the node can't estimate, so market lands on its ≈1 fallback (= the
    /// floor). The value is negotiated into the init and must pass the
    /// counterparty's protocol validation (§2 init check); a conservative
    /// fallback applies when no backend is reachable. Only the initiator calls
    /// this; the participant adopts the value from the signed init, so the two
    /// never diverge.
    fn adaptor_redeem_feerate(&self, chain: &ChainRef) -> u64 {
        match self
            .backend(chain)
            .and_then(|b| b.fee_rate_for(b.funding_conf_target(), false))
        {
            Ok(rate) => rate.clamp(MIN_REDEEM_FEERATE, MAX_REDEEM_FEERATE),
            Err(_) => ADAPTOR_REDEEM_FEERATE_FALLBACK,
        }
    }

    /// The effective confirmation depth per *configured* coin, for `listcoins`
    /// (so the setup UI can show the value in force, its default, and the
    /// allowed floor). Returns `(effective, default, min)` for the given coin
    /// on `network` — `default` doubles as the maximum (see
    /// [`confirmation_bounds`]), `effective` is clamped like
    /// [`Self::confirmations_for`].
    pub fn coin_confirmations_view(
        &self,
        network: Network,
        coin_id: &str,
    ) -> Result<(u32, u32, u32)> {
        let chain = ChainRef {
            coin_id: coin_id.to_string(),
            network,
        };
        let params = chain_params(&chain)?;
        let default = default_confirmations(params);
        let (floor, cap) = confirmation_bounds(params);
        let effective = self
            .coin_confirmations
            .get(coin_id)
            .copied()
            .map(|n| n.clamp(floor, cap))
            .unwrap_or(default);
        Ok((effective, default, floor))
    }

    /// Live connection probe for a *configured* coin: verifies the backend
    /// serves the right chain (genesis check, via `backend`) and
    /// returns its tip height. Errors describe what is wrong with the node.
    pub fn probe_coin(&self, network: Network, coin_id: &str) -> Result<u64> {
        self.backend(&ChainRef {
            coin_id: coin_id.to_string(),
            network,
        })?
        .tip_height()
    }

    /// Validate a *proposed* backend set for a coin against the live node
    /// (genesis-hash check, spec §3.3) before Satchel saves it — does not
    /// touch the engine's own config. Returns the node's tip on success.
    pub fn validate_coin(&self, network: Network, coin_id: &str, chain_data: &str) -> Result<u64> {
        #[cfg(feature = "account-coins")]
        if pact_coins::account::is_account_coin(coin_id) {
            return self.validate_account_coin(network, coin_id, chain_data);
        }
        let params = registry::lookup(coin_id, network).with_context(|| {
            format!("unknown coin {coin_id:?} for {network:?} (not in the shipped registry)")
        })?;
        let backend = MultiBackend::new(params, chain_data)?;
        backend.verify_chain()?;
        backend.tip_height()
    }

    /// Network admission policy: regtest is free; testnet and mainnet permit an
    /// unencrypted seed but warn. Post-#120 "unencrypted" means the obfuscation
    /// fallback (no OS keystore) or a legacy plaintext seed — a keystore or
    /// passphrase seed is encrypted and passes silently. Mainnet is open for
    /// both v1 (HTLC) and v2+ (adaptor) swaps.
    fn ensure_network_allowed(&self, network: Network) -> Result<()> {
        match network {
            Network::Regtest => Ok(()),
            Network::Testnet => {
                // Relaxed from a hard refusal to a warning (SATCHEL_PLAN, the
                // seed decision): an unencrypted hot transit seed is a
                // permitted trade-off — file/host access then exposes the
                // transit keys + identity, but auto-refund survives reboots
                // with no passphrase. The mainnet block below is the separate
                // audit gate and stays.
                if !self.store.seed_is_encrypted()? {
                    eprintln!(
                        "warning: running testnet with an UNENCRYPTED seed — anyone with \
                         file/host access gets the transit keys + identity. Encryption is \
                         recommended; this is permitted, like Bitcoin Core."
                    );
                }
                Ok(())
            }
            Network::Mainnet => {
                // Mainnet is enabled for both v1 (HTLC) and v2+ (adaptor;
                // registry::ADAPTOR_MAINNET_ENABLED). An unencrypted hot seed is
                // far riskier here than on testnet — warn loudly, but permit it
                // (Bitcoin-Core-style: your funds, your responsibility).
                if !self.store.seed_is_encrypted()? {
                    eprintln!(
                        "warning: running MAINNET with an UNENCRYPTED seed — anyone with \
                         file/host access gets your transit keys + identity, and these are \
                         REAL FUNDS. Encrypting the seed is strongly recommended."
                    );
                }
                Ok(())
            }
        }
    }

    /// Both locks of an accepted record can be built from its terms. All-UTXO:
    /// the full [`SwapParams`]. With an account leg: that leg's contract terms
    /// (two distinct account parties — a party cannot swap with itself, the
    /// contract lock would have one address on both sides) and the UTXO leg's
    /// HTLC script.
    fn ensure_legs_constructible(&self, rec: &SwapRecord) -> Result<()> {
        #[cfg(feature = "account-coins")]
        if crate::account::record_has_account_leg(rec) {
            ensure!(rec.t2 < rec.t1, "spec §7.1: T2 must be < T1");
            ensure!(
                rec.amount_a > 0 && rec.amount_b > 0,
                "amounts must be positive"
            );
            for leg in ['a', 'b'] {
                if crate::account::is_account_leg(rec, leg) {
                    let terms = crate::account::account_leg_terms(rec, leg)?;
                    ensure!(
                        terms.refunder != terms.claimant,
                        "the account leg {leg} has the same account on both sides — \
                         a wallet cannot swap with itself"
                    );
                } else {
                    Self::utxo_leg_htlc(rec, leg)?;
                }
            }
            return Ok(());
        }
        self.swap_params(rec).map(|_| ())
    }

    /// Reconstruct full SwapParams; requires the accept handshake done.
    fn swap_params(&self, rec: &SwapRecord) -> Result<SwapParams> {
        let params = SwapParams {
            chain_a: chain_params(&rec.chain_a)?,
            chain_b: chain_params(&rec.chain_b)?,
            amount_a: rec.amount_a,
            amount_b: rec.amount_b,
            hash_h: parse_hash(&rec.hash_h)?,
            t1: rec.t1,
            t2: rec.t2,
            n_a: rec.n_a,
            n_b: rec.n_b,
            alice_refund_pubkey_a: parse_pubkey(&rec.alice_refund_pubkey_a, "alice refund A")?,
            alice_redeem_pubkey_b: parse_pubkey(&rec.alice_redeem_pubkey_b, "alice redeem B")?,
            bob_redeem_pubkey_a: parse_pubkey(
                rec.bob_redeem_pubkey_a
                    .as_deref()
                    .context("handshake incomplete: no accept yet")?,
                "bob redeem A",
            )?,
            bob_refund_pubkey_b: parse_pubkey(
                rec.bob_refund_pubkey_b
                    .as_deref()
                    .context("handshake incomplete: no accept yet")?,
                "bob refund B",
            )?,
        };
        params.validate_structure()?;
        Ok(params)
    }

    fn signed_envelope(&self, msg_type: &str, swap_id: &str, body: Value) -> Result<Envelope> {
        let mut envelope = Envelope {
            v: 1,
            msg_type: msg_type.into(),
            swap_id: swap_id.into(),
            from: String::new(),
            body,
            sig: String::new(),
        };
        messages::sign(&mut envelope, &self.store.seed()?.identity_keypair()?)?;
        Ok(envelope)
    }

    /// Hard pre-flight for the gated paths (board post / take / private take):
    /// the leg we'll lock (the maker's `give`, the taker's `get`) must already be
    /// covered by the core wallet, INCLUDING funding-fee headroom. Called only
    /// after the chain-up gate (`ensure_chains_live`), so the node is reachable
    /// and the balance read should succeed — and unlike the old best-effort form
    /// this REFUSES when it can't, rather than silently letting an un-fundable
    /// swap onto the board. The pure envelope builders (`offer`,
    /// `make_private_offer`) deliberately do NOT call this — they must work
    /// offline; funding is hard-gated again at `fund` time.
    ///
    /// Headroom: we reserve `amount + ceiling × FUNDING_VSIZE_EST`, where
    /// `ceiling = min(MULT × live feerate, MAX_REDEEM_FEERATE)`. The funding tx is
    /// the only wallet-funded action (redeem/refund/bump fees come out of the
    /// output), so this is the only place wallet headroom matters — and sizing it
    /// to the funding-bump ceiling means an exact-balance offer can't pass here
    /// then fail at fund time, nor can a fee spike between post and broadcast.
    fn ensure_can_fund(&self, network: Network, coin_id: &str, amount: u64) -> Result<()> {
        let chain = ChainRef {
            coin_id: coin_id.to_string(),
            network,
        };
        #[cfg(feature = "account-coins")]
        if is_account_chain(&chain) {
            return self.ensure_account_balance(&chain, amount, "to fund this swap");
        }
        self.preflight_funding_economics(&chain, amount)?;
        let balance = self.wallet_balance_for(&chain)?;
        let fee_headroom = self.funding_fee_headroom(&chain);
        let needed = amount.saturating_add(fee_headroom);
        ensure!(
            balance >= needed,
            "insufficient {coin_id} balance to fund this swap: have {balance} sat, \
             need ~{needed} sat ({amount} to lock + ~{fee_headroom} funding-fee headroom)"
        );
        self.ensure_wallet_unlocked(&chain)?;
        Ok(())
    }

    /// Gate: refuse if the node's wallet is encrypted+locked. It would pass the
    /// balance read above but fail to SIGN the funding tx (RPC -13), stranding
    /// the swap at fund time. Checked at take (taker's get-leg) and post (maker's
    /// give-leg) so neither side commits to a swap it can't fund.
    fn ensure_wallet_unlocked(&self, chain: &ChainRef) -> Result<()> {
        // Fail-open on a probe error: the balance read already gates node
        // reachability, so don't block trading on a transient getwalletinfo hiccup.
        let locked = self.backend(chain)?.wallet_locked().unwrap_or(false);
        ensure!(
            !locked,
            "your {} wallet is locked — unlock it (walletpassphrase) before trading \
             and keep it unlocked until the swap completes. A locked wallet can read \
             your balance but cannot sign the funding transaction.",
            chain.coin_id
        );
        Ok(())
    }

    /// Read the live core-wallet balance (sat) for `chain`, with a friendly
    /// error if the node/wallet isn't reachable.
    fn wallet_balance_for(&self, chain: &ChainRef) -> Result<u64> {
        self.backend(chain)?.wallet_balance().with_context(|| {
            format!(
                "couldn't read {} balance to confirm this swap is fundable \
                 — is the node up and a wallet loaded?",
                chain.coin_id
            )
        })
    }

    /// Worst-case funding-fee headroom (sat) reserved per funding tx for `chain`.
    /// Sized to the funding-bump ceiling the nurse may chase, so an exact-balance
    /// offer can't pass a fund gate then fail at fund time, nor can a fee spike
    /// between post and broadcast.
    fn funding_fee_headroom(&self, chain: &ChainRef) -> u64 {
        let live = self
            .backend(chain)
            .and_then(|b| {
                let ct = b.funding_conf_target();
                b.fee_rate_for(ct, false)
            })
            .unwrap_or(FUNDING_FEERATE_FALLBACK);
        // The clamp is written panic-safe: `u64::clamp` panics if `min > max`,
        // and a low `max_feerate_sat_vb` (< FUNDING_FEERATE_FALLBACK) would
        // otherwise crash here, so the floor drops with the ceiling.
        // Per-chain ceiling and floor — Pepecoin/Dogecoin funding pays
        // >= 1000 sat/vB, so the Bitcoin-scaled 500 cap would under-reserve.
        let (max_feerate, min_feerate) = match chain_params(chain) {
            Ok(p) => (
                self.fee_bump.chain_ceiling_sat_kvb(p) / 1000,
                p.min_feerate_sat_kvb.div_ceil(1000),
            ),
            Err(_) => (self.fee_bump.max_feerate_sat_vb, 0),
        };
        let floor = FUNDING_FEERATE_FALLBACK.max(min_feerate).min(max_feerate);
        let ceiling = live
            .max(min_feerate)
            .saturating_mul(self.fee_bump.funding.reservation_mult)
            .clamp(floor, max_feerate);
        ceiling.saturating_mul(FUNDING_VSIZE_EST)
    }

    /// Sum of give-leg amounts (and the offer count) across this maker's
    /// still-live offers whose `give` leg is `coin_id` on `network`. Used by the
    /// post-time cumulative funds gate.
    fn committed_give_for_coin(&self, network: Network, coin_id: &str) -> Result<(u64, usize)> {
        let net_str = format!("{network:?}").to_lowercase();
        let mut sum = 0u64;
        let mut count = 0usize;
        for o in self.store.my_offers_live()? {
            // Skip anything that won't parse — a malformed local row shouldn't
            // block a legitimate new offer.
            let Ok(env) = serde_json::from_str::<Envelope>(&o.envelope) else {
                continue;
            };
            let Ok(body) = serde_json::from_value::<crate::board::OfferBody>(env.body) else {
                continue;
            };
            if body.give_asset == coin_id && body.network == net_str {
                sum = sum.saturating_add(body.give_amount);
                count += 1;
            }
        }
        Ok((sum, count))
    }

    /// Like [`Self::ensure_can_fund`], but also charges the give-leg amounts the
    /// maker has ALREADY committed across their still-live offers in the same
    /// coin. Nothing is locked on-chain (offers are advertisements, funded only
    /// when taken), so without this a maker could post many offers that each
    /// individually fit their balance but together exceed it; a taker who
    /// commits against the surplus would then see the maker's fund fail at take
    /// time. Best-effort — in-flight takes aren't subtracted and cross-coin
    /// balances aren't netted — but it stops the obvious cumulative-overcommit
    /// case. The new offer isn't in the store yet, so it's charged separately.
    fn ensure_can_fund_new_offer(
        &self,
        network: Network,
        coin_id: &str,
        amount: u64,
    ) -> Result<()> {
        let chain = ChainRef {
            coin_id: coin_id.to_string(),
            network,
        };
        #[cfg(feature = "account-coins")]
        if is_account_chain(&chain) {
            // Same cumulative rule as below, minus the per-offer fee headroom
            // (fees are gas, not token).
            let (committed, _) = self.committed_give_for_coin(network, coin_id)?;
            return self.ensure_account_balance(
                &chain,
                amount.saturating_add(committed),
                "to advertise this offer on top of your live offers",
            );
        }
        self.preflight_funding_economics(&chain, amount)?;
        let balance = self.wallet_balance_for(&chain)?;
        let fee_headroom = self.funding_fee_headroom(&chain);
        let (committed, n_live) = self.committed_give_for_coin(network, coin_id)?;
        // Every live offer plus this new one needs its own funding-fee headroom
        // when taken, so headroom scales with the offer count.
        let n_offers = (n_live as u64).saturating_add(1);
        let total_amount = amount.saturating_add(committed);
        let needed = total_amount.saturating_add(fee_headroom.saturating_mul(n_offers));
        ensure!(
            balance >= needed,
            "insufficient {coin_id} balance to advertise this offer: have {balance} sat, \
             need ~{needed} sat ({amount} for this offer + {committed} already committed \
             across {n_live} live offer(s) + ~funding-fee headroom). Withdraw or let some \
             offers expire first."
        );
        self.ensure_wallet_unlocked(&chain)?;
        Ok(())
    }

    pub fn offer(
        &self,
        network: Network,
        give: (String, u64),
        get: (String, u64),
        t1: u32,
        t2: u32,
        n_a: Option<u32>,
        n_b: Option<u32>,
    ) -> Result<(SwapRecord, Envelope)> {
        ensure!(give.0 != get.0, "give and get must be different coins");
        self.ensure_network_allowed(network)?;
        let chain_a = ChainRef {
            coin_id: give.0.clone(),
            network,
        };
        let chain_b = ChainRef {
            coin_id: get.0.clone(),
            network,
        };
        ensure_pair_supported(&chain_a, &chain_b)?;
        // No fund check here: `offer` is a pure envelope builder (works offline).
        // Fundability is hard-gated where money is actually committed — board
        // post / take (`ensure_can_fund`, after the chain-up gate) and `fund`.
        let n_a = match n_a {
            Some(n) => n,
            None => self.confirmations_for(&chain_a)?,
        };
        let n_b = match n_b {
            Some(n) => n,
            None => self.confirmations_for(&chain_b)?,
        };
        validate_profile(&chain_a, &chain_b, t1, t2, n_a, n_b)?;

        let seed = self.store.seed()?;
        let index = self.store.next_swap_index()?;
        // Every new initiator secret is scoped to THIS machine (§1) so two
        // machines on one seed never collide on preimage/H/swap-id at index `i`.
        let scope = self.machine_scope;
        let preimage = seed.preimage(scope, index)?;
        let hash_h = hash_preimage(&preimage);
        let id = swap_id(&hash_h);

        let alice_refund_pubkey_a =
            leg_handshake_pubkey(&seed, &chain_a, |c| seed.swap_pubkey(c, scope, index))?;
        let alice_redeem_pubkey_b =
            leg_handshake_pubkey(&seed, &chain_b, |c| seed.swap_pubkey(c, scope, index))?;

        let body = InitBody {
            protocol: crate::PROTOCOL_VERSION.into(),
            wire: crate::WIRE_V1,
            chain_a: chain_a.clone(),
            chain_b: chain_b.clone(),
            amount_a: give.1,
            amount_b: get.1,
            hash_h: hex::encode(hash_h),
            t1,
            t2,
            n_a,
            n_b,
            alice_refund_pubkey_a: alice_refund_pubkey_a.clone(),
            alice_redeem_pubkey_b: alice_redeem_pubkey_b.clone(),
            // No board context here; the board-driven `take` handler stamps the
            // originating offer_id into the init body before relaying (C11).
            offer_id: None,
            fp_a: Some(leg_fingerprint(&chain_a)?),
            fp_b: Some(leg_fingerprint(&chain_b)?),
        };

        let record = SwapRecord {
            swap_id: id.clone(),
            role: Role::Initiator,
            state: State::Created,
            created_at: local_now(),
            swap_index: Some(index),
            chain_a,
            chain_b,
            amount_a: give.1,
            amount_b: get.1,
            hash_h: hex::encode(hash_h),
            t1,
            t2,
            n_a,
            n_b,
            their_n_a: None,
            their_n_b: None,
            alice_refund_pubkey_a,
            alice_redeem_pubkey_b,
            bob_redeem_pubkey_a: None,
            bob_refund_pubkey_b: None,
            counterparty_identity: None,
            htlc_a_txid: None,
            htlc_a_vout: None,
            htlc_b_txid: None,
            htlc_b_vout: None,
            htlc_a_height: None,
            htlc_b_height: None,
            preimage: None,
            refund_tx_hex: None,
            final_txid: None,
            final_tx_hex: None,
            last_action_height: 0,
            // Stamp the machine scope the keys were derived under (immutable) and
            // mark it locally driven (own scope ⇒ not adopted).
            derive_scope: scope.0,
            adopted: false,
            settled: false,
            settlement_loss: false,
            account_lock_txid: None,
        };
        // Structural check on our own offer before anything is persisted.
        ensure!(t2 < t1, "spec §7.1: T2 must be < T1");
        self.store
            .create_swap(&record.swap_id, &serde_json::to_string(&record)?, false)?;
        let envelope = self.signed_envelope("init", &id, serde_json::to_value(&body)?)?;
        Ok((record, envelope))
    }

    /// §8.3 validation + §9 step 0, participant: build `accept`.
    pub fn accept(&self, init: &Envelope) -> Result<(SwapRecord, Envelope)> {
        messages::verify(init)?;
        ensure!(
            init.msg_type == "init",
            "expected an init message, got {}",
            init.msg_type
        );
        // Everything below up to the seed access is DETERMINISTIC validation
        // of the received init — failures are tagged permanent so the relay
        // loop fails fast (reasoned abort to the maker) instead of retrying.
        let body: InitBody = serde_json::from_value(init.body.clone())
            .context("malformed init body")
            .map_err(permanent_err)?;
        ensure_permanent!(
            body.protocol == crate::PROTOCOL_VERSION,
            "unknown protocol {} (we speak {})",
            body.protocol,
            crate::PROTOCOL_VERSION
        );
        ensure_permanent!(
            body.wire == crate::WIRE_V1,
            "peer speaks {} wire v{}, this build speaks v{} — both sides must run compatible releases",
            body.protocol,
            body.wire,
            crate::WIRE_V1
        );
        ensure_chain_known(&body.chain_a).map_err(permanent_err)?;
        ensure_chain_known(&body.chain_b).map_err(permanent_err)?;
        // Both sides must hold the same definition of each coin (genesis,
        // capabilities, lock-time skew) — or the swap is refused here.
        check_leg_fingerprint(&body.chain_a, body.fp_a.as_deref()).map_err(permanent_err)?;
        check_leg_fingerprint(&body.chain_b, body.fp_b.as_deref()).map_err(permanent_err)?;
        ensure_permanent!(
            body.chain_a.network == body.chain_b.network,
            "both legs must be on the same network tier"
        );
        self.ensure_network_allowed(body.chain_a.network)
            .map_err(permanent_err)?;
        ensure_permanent!(
            body.chain_a.coin_id != body.chain_b.coin_id,
            "chains must differ"
        );
        ensure_pair_supported(&body.chain_a, &body.chain_b).map_err(permanent_err)?;
        ensure_permanent!(body.t2 < body.t1, "spec §7.1: T2 must be < T1");
        ensure_permanent!(
            body.amount_a > 0 && body.amount_b > 0,
            "amounts must be positive"
        );
        // Per-side depth ownership (wire v2, rc12 recut): we derive OUR OWN
        // n_a/n_b from local config — the maker's body values are advisory
        // (display only), never adopted. Both sets must sit in the §7.3 band;
        // an out-of-band advisory value is a foreseeable liveness stall and
        // is refused before any state exists.
        let n_a = self.confirmations_for(&body.chain_a)?;
        let n_b = self.confirmations_for(&body.chain_b)?;
        validate_profile(&body.chain_a, &body.chain_b, body.t1, body.t2, n_a, n_b)
            .map_err(permanent_err)?;
        ensure_confs_in_bounds(&body.chain_a, body.n_a, "advisory N_A").map_err(permanent_err)?;
        ensure_confs_in_bounds(&body.chain_b, body.n_b, "advisory N_B").map_err(permanent_err)?;
        let hash_h = parse_hash(&body.hash_h).map_err(permanent_err)?;
        ensure_permanent!(
            init.swap_id == swap_id(&hash_h),
            "swap_id does not match hash_h (spec §4.4)"
        );
        parse_pubkey(&body.alice_refund_pubkey_a, "alice refund A").map_err(permanent_err)?;
        parse_pubkey(&body.alice_redeem_pubkey_b, "alice redeem B").map_err(permanent_err)?;

        let seed = self.store.seed()?;
        // Participant keys are anchored to the swap's hash H (spec §4.2): no
        // local counter is allocated — the same seed derives the same keys from
        // the init alone on any machine, and two different swaps can never
        // share a key (the initiator guarantees H unique via ITS counter).
        let bob_redeem_pubkey_a = leg_handshake_pubkey(&seed, &body.chain_a, |c| {
            seed.swap_pubkey_anchored(c, &hash_h)
        })?;
        let bob_refund_pubkey_b = leg_handshake_pubkey(&seed, &body.chain_b, |c| {
            seed.swap_pubkey_anchored(c, &hash_h)
        })?;

        let record = SwapRecord {
            swap_id: init.swap_id.clone(),
            role: Role::Participant,
            state: State::Accepted,
            created_at: local_now(),
            swap_index: None,
            chain_a: body.chain_a,
            chain_b: body.chain_b,
            amount_a: body.amount_a,
            amount_b: body.amount_b,
            hash_h: body.hash_h,
            t1: body.t1,
            t2: body.t2,
            n_a,
            n_b,
            their_n_a: Some(body.n_a),
            their_n_b: Some(body.n_b),
            alice_refund_pubkey_a: body.alice_refund_pubkey_a,
            alice_redeem_pubkey_b: body.alice_redeem_pubkey_b,
            bob_redeem_pubkey_a: Some(bob_redeem_pubkey_a.clone()),
            bob_refund_pubkey_b: Some(bob_refund_pubkey_b.clone()),
            counterparty_identity: Some(init.from.clone()),
            htlc_a_txid: None,
            htlc_a_vout: None,
            htlc_b_txid: None,
            htlc_b_vout: None,
            htlc_a_height: None,
            htlc_b_height: None,
            preimage: None,
            refund_tx_hex: None,
            final_txid: None,
            final_tx_hex: None,
            last_action_height: 0,
            // Participant keys are anchored, so scope is only a machine tag here
            // — but stamp OUR scope so the drive rule recognizes this as ours.
            derive_scope: self.machine_scope.0,
            adopted: false,
            settled: false,
            settlement_loss: false,
            account_lock_txid: None,
        };
        // Both locks must be constructible from the agreed terms before any
        // state exists (for an account leg: two distinct account parties).
        self.ensure_legs_constructible(&record)
            .map_err(permanent_err)?;
        self.store
            .create_swap(&record.swap_id, &serde_json::to_string(&record)?, false)?;
        let _ = self.snapshot_v1(&record); // rescue snapshot at accept (#54)
        let body = AcceptBody {
            wire: crate::WIRE_V1,
            bob_redeem_pubkey_a,
            bob_refund_pubkey_b,
            n_a,
            n_b,
        };
        let envelope =
            self.signed_envelope("accept", &init.swap_id, serde_json::to_value(&body)?)?;
        Ok((record, envelope))
    }

    /// v2 (pact-htlc-v2) initiator: build the adaptor-swap `init` (spec v2 §7).
    /// Reserves the swap index (so the v2 keys + adaptor secret are claimed)
    /// and returns the signed `InitV2` envelope. Runs on every network (v2+ is
    /// mainnet-enabled). The full stateful lifecycle (funding, redeem,
    /// scheduler) is driven here on top of the crypto/tx flow in `adaptor_engine`.
    pub fn adaptor_init(
        &self,
        network: Network,
        give: (String, u64),
        get: (String, u64),
        t1: u32,
        t2: u32,
    ) -> Result<(AdaptorSwapRecord, Envelope)> {
        ensure!(give.0 != get.0, "give and get must be different coins");
        let (amount_a, amount_b) = (give.1, get.1);
        ensure!(amount_a > 0 && amount_b > 0, "amounts must be positive");
        self.ensure_network_allowed(network)?;
        let chain_a = ChainRef {
            coin_id: give.0,
            network,
        };
        let chain_b = ChainRef {
            coin_id: get.0,
            network,
        };
        ensure_adaptor_supported(&chain_a, &chain_b)?;
        ensure!(t2 < t1, "spec v2 §6: T2 must be < T1");

        let seed = self.store.seed()?;
        let index = self.store.next_swap_index()?;
        // Scope this v2 initiator's adaptor secret/point to THIS machine (§1).
        let scope = self.machine_scope;
        let adaptor_point = seed.adaptor_point(scope, index)?;
        // Fresh core-wallet sweep address for the leg Alice will redeem (B),
        // communicated so both parties co-sign the identical redeem tx and the
        // proceeds land in a spendable core wallet. Best-effort: empty (→ the
        // deterministic swap-key fallback) if there's no node to ask.
        let alice_sweep_b = self
            .backend(&chain_b)
            .and_then(|b| b.wallet_new_address())
            .unwrap_or_default();
        // M2: fix the unbumpable cooperative-redeem feerates now, from live
        // estimators (over-provisioned), and carry them in the signed init so
        // both parties build byte-identical redeem txs.
        let redeem_feerate_a = self.adaptor_redeem_feerate(&chain_a);
        let redeem_feerate_b = self.adaptor_redeem_feerate(&chain_b);
        // OUR per-side confirmation depths (spec §7.3, local policy) — carried
        // in the init as ADVISORY values so the participant's "waiting for
        // them" display is exact; the participant derives its own gates.
        let (n_a, n_b) = (
            self.confirmations_for(&chain_a)?,
            self.confirmations_for(&chain_b)?,
        );
        let body = crate::messages::InitV2Body {
            protocol: crate::adaptor_swap::PROTOCOL_V2.into(),
            wire: crate::WIRE_V2,
            chain_a: chain_a.clone(),
            chain_b: chain_b.clone(),
            amount_a,
            amount_b,
            t1,
            t2,
            alice_swap_a: seed
                .swap_pubkey(coin_of(&chain_a)?, scope, index)?
                .to_string(),
            alice_swap_b: seed
                .swap_pubkey(coin_of(&chain_b)?, scope, index)?
                .to_string(),
            alice_refund_a: seed
                .refund_xonly_pubkey(coin_of(&chain_a)?, scope, index)?
                .to_string(),
            adaptor_point: adaptor_point.to_string(),
            alice_sweep_b: alice_sweep_b.clone(),
            redeem_feerate_a,
            redeem_feerate_b,
            n_a,
            n_b,
            offer_id: None,
            fp_a: Some(registry::fingerprint(&chain_a.coin_id, chain_a.network)?),
            fp_b: Some(registry::fingerprint(&chain_b.coin_id, chain_b.network)?),
        };
        let id = crate::keys::swap_id_v2(&adaptor_point);
        // v2 inherits v1 §7.3: enforce the full timelock profile (δ = T1−T2 ≥ 4h
        // is the safety-critical one — the window in which the participant must
        // confirm its unbumpable key-path leg-A redeem after the secret is
        // revealed), not just T2 < T1. Matches v1's take/accept discipline.
        validate_profile(&chain_a, &chain_b, t1, t2, n_a, n_b)?;
        let rec = AdaptorSwapRecord {
            swap_id: id.clone(),
            role: Role::Initiator,
            state: AdaptorState::Created,
            created_at: local_now(),
            swap_index: Some(index),
            chain_a,
            chain_b,
            amount_a,
            amount_b,
            t1,
            t2,
            n_a,
            n_b,
            their_n_a: None,
            their_n_b: None,
            adaptor_point: adaptor_point.to_string(),
            alice_swap_a: body.alice_swap_a.clone(),
            alice_swap_b: body.alice_swap_b.clone(),
            alice_refund_a: body.alice_refund_a.clone(),
            bob_swap_a: None,
            bob_swap_b: None,
            bob_refund_b: None,
            sweep_a: None,
            sweep_b: (!alice_sweep_b.is_empty()).then(|| alice_sweep_b.clone()),
            redeem_feerate_a,
            redeem_feerate_b,
            counterparty_identity: None,
            funding_a_txid: None,
            funding_a_vout: None,
            funding_b_txid: None,
            funding_b_vout: None,
            their_pubnonce_a: None,
            their_pubnonce_b: None,
            their_partial_a: None,
            their_partial_b: None,
            adaptor_sig_a: None,
            adaptor_sig_b: None,
            final_txid_a: None,
            final_txid_b: None,
            final_tx_a_hex: None,
            final_tx_b_hex: None,
            last_action_height: 0,
            funding_a_height: None,
            funding_b_height: None,
            funding_b_tx_hex: None,
            funding_b_broadcast: false,
            // Scope the keys were derived under (immutable); locally driven.
            derive_scope: scope.0,
            adopted: false,
            settled: false,
            settlement_loss: false,
        };
        self.store
            .create_swap(&rec.swap_id, &serde_json::to_string(&rec)?, true)?;
        let envelope = self.signed_envelope("init", &id, serde_json::to_value(&body)?)?;
        Ok((rec, envelope))
    }

    /// v2 participant: verify an `InitV2`, persist the swap, and build the
    /// `AcceptV2` reply. After this both sides hold every key needed to
    /// reconstruct identical Taproot legs (`AdaptorSwapParams`).
    pub fn adaptor_accept(&self, init: &Envelope) -> Result<(AdaptorSwapRecord, Envelope)> {
        messages::verify(init)?;
        ensure!(
            init.msg_type == "init",
            "expected an init message, got {}",
            init.msg_type
        );
        // Everything below up to the sweep/seed access is DETERMINISTIC
        // validation of the received init — failures are tagged permanent so
        // the relay loop fails fast (reasoned abort to the maker) instead of
        // retrying ten times in silence.
        let body: crate::messages::InitV2Body = serde_json::from_value(init.body.clone())
            .context("malformed init-v2 body")
            .map_err(permanent_err)?;
        ensure_permanent!(
            body.protocol == crate::adaptor_swap::PROTOCOL_V2,
            "unknown protocol {} (we speak {})",
            body.protocol,
            crate::adaptor_swap::PROTOCOL_V2
        );
        // Wire gate BEFORE any key material is derived: an epoch mismatch
        // would otherwise surface as a partial-signature failure deep in the
        // MuSig2 handshake (or worse, divergent redeem sighashes).
        ensure_permanent!(
            body.wire == crate::WIRE_V2,
            "peer speaks {} wire v{}, this build speaks v{} — both sides must run compatible releases",
            body.protocol,
            body.wire,
            crate::WIRE_V2
        );
        ensure_permanent!(
            body.chain_a.network == body.chain_b.network,
            "both legs must be on the same network"
        );
        self.ensure_network_allowed(body.chain_a.network)
            .map_err(permanent_err)?;
        ensure_permanent!(
            body.chain_a.coin_id != body.chain_b.coin_id,
            "chains must differ"
        );
        ensure_adaptor_supported(&body.chain_a, &body.chain_b).map_err(permanent_err)?;
        // Both sides must hold the same definition of each coin.
        registry::check_fingerprint(
            &body.chain_a.coin_id,
            body.chain_a.network,
            body.fp_a.as_deref(),
        )
        .map_err(permanent_err)?;
        registry::check_fingerprint(
            &body.chain_b.coin_id,
            body.chain_b.network,
            body.fp_b.as_deref(),
        )
        .map_err(permanent_err)?;
        ensure_permanent!(body.t2 < body.t1, "spec v2 §6: T2 must be < T1");
        ensure_permanent!(
            body.amount_a > 0 && body.amount_b > 0,
            "amounts must be positive"
        );
        // M2: reject an init that sets an absurd redeem feerate — the redeem fee
        // is committed and eats the claimer's own output, so a malicious maker
        // could grief us. Bounds-check (don't clamp: both parties must use the
        // exact same value or the MuSig2 sighashes won't match).
        ensure_permanent!(
            (1..=MAX_REDEEM_FEERATE).contains(&body.redeem_feerate_a)
                && (1..=MAX_REDEEM_FEERATE).contains(&body.redeem_feerate_b),
            "init sets an invalid redeem feerate (must be 1..={MAX_REDEEM_FEERATE} sat/vB) — refusing (spec v2 §5)"
        );
        ensure_permanent!(
            init.swap_id
                == crate::keys::swap_id_v2(
                    &parse_pubkey(&body.adaptor_point, "adaptor point").map_err(permanent_err)?
                ),
            "swap_id does not match the adaptor point (spec v2 §3.3)"
        );
        parse_pubkey(&body.alice_swap_a, "alice swap A").map_err(permanent_err)?;
        parse_pubkey(&body.alice_swap_b, "alice swap B").map_err(permanent_err)?;
        body.alice_refund_a
            .parse::<bitcoin::XOnlyPublicKey>()
            .context("alice refund A")
            .map_err(permanent_err)?;

        let estimate = self.adaptor_redeem_feerate(&body.chain_a);
        let minimum = estimate
            .saturating_sub(1)
            .max(estimate.saturating_mul(3) / 4);
        ensure_permanent!(
            body.redeem_feerate_a >= minimum,
            "initiator redeem fee is below our local claim policy"
        );
        // Carry Alice's leg-B sweep address through, and mint our own (Bob's)
        // fresh sweep address for the leg we redeem (A). Best-effort: empty →
        // the deterministic swap-key fallback.
        let alice_sweep_b = body.alice_sweep_b.clone();
        let bob_sweep_a = self
            .backend(&body.chain_a)
            .and_then(|b| b.wallet_new_address())
            .unwrap_or_default();

        let seed = self.store.seed()?;
        // v2 participant keys are anchored to the adaptor point T (spec §4.2)
        // — the value the swap id itself derives from — instead of a local
        // counter. Parsing T here also validates it before we sign anything.
        let anchor = parse_pubkey(&body.adaptor_point, "adaptor point")?.serialize();
        // OUR per-side depths (spec §7.3, local policy) — the initiator's
        // body values are advisory (display only), never adopted.
        let (n_a, n_b) = (
            self.confirmations_for(&body.chain_a)?,
            self.confirmations_for(&body.chain_b)?,
        );
        let body_out = crate::messages::AcceptV2Body {
            wire: crate::WIRE_V2,
            bob_swap_a: seed
                .swap_pubkey_anchored(coin_of(&body.chain_a)?, &anchor)?
                .to_string(),
            bob_swap_b: seed
                .swap_pubkey_anchored(coin_of(&body.chain_b)?, &anchor)?
                .to_string(),
            bob_refund_b: seed
                .refund_xonly_pubkey_anchored(coin_of(&body.chain_b)?, &anchor)?
                .to_string(),
            bob_sweep_a: bob_sweep_a.clone(),
            n_a,
            n_b,
        };
        // SECURITY BOUNDARY (spec v2 §8 inherits v1 §7.3 / §8.3): the participant
        // holds real funds against an untrusted counterparty, so it MUST validate
        // the absolute t1/t2 in the received init against its own clock — above
        // all δ = T1−T2 ≥ 4h. Without this a hostile maker could send a normal T2
        // but a tiny δ; the participant would fund leg B and then be unable to
        // confirm its unbumpable leg-A redeem before T1 → loses leg B.
        validate_profile(&body.chain_a, &body.chain_b, body.t1, body.t2, n_a, n_b)
            .map_err(permanent_err)?;
        // The initiator's advisory depths must sit in the §7.3 band too — an
        // out-of-band value is a foreseeable liveness stall (they'd act far
        // later than any honest profile allows), refused before state exists.
        ensure_confs_in_bounds(&body.chain_a, body.n_a, "advisory N_A").map_err(permanent_err)?;
        ensure_confs_in_bounds(&body.chain_b, body.n_b, "advisory N_B").map_err(permanent_err)?;
        let rec = AdaptorSwapRecord {
            swap_id: init.swap_id.clone(),
            role: Role::Participant,
            state: AdaptorState::Accepted,
            created_at: local_now(),
            swap_index: None,
            chain_a: body.chain_a,
            chain_b: body.chain_b,
            amount_a: body.amount_a,
            amount_b: body.amount_b,
            t1: body.t1,
            t2: body.t2,
            n_a,
            n_b,
            their_n_a: Some(body.n_a),
            their_n_b: Some(body.n_b),
            adaptor_point: body.adaptor_point,
            alice_swap_a: body.alice_swap_a,
            alice_swap_b: body.alice_swap_b,
            alice_refund_a: body.alice_refund_a,
            bob_swap_a: Some(body_out.bob_swap_a.clone()),
            bob_swap_b: Some(body_out.bob_swap_b.clone()),
            bob_refund_b: Some(body_out.bob_refund_b.clone()),
            sweep_a: (!bob_sweep_a.is_empty()).then(|| bob_sweep_a.clone()),
            sweep_b: (!alice_sweep_b.is_empty()).then(|| alice_sweep_b.clone()),
            redeem_feerate_a: body.redeem_feerate_a,
            redeem_feerate_b: body.redeem_feerate_b,
            counterparty_identity: Some(init.from.clone()),
            funding_a_txid: None,
            funding_a_vout: None,
            funding_b_txid: None,
            funding_b_vout: None,
            their_pubnonce_a: None,
            their_pubnonce_b: None,
            their_partial_a: None,
            their_partial_b: None,
            adaptor_sig_a: None,
            adaptor_sig_b: None,
            final_txid_a: None,
            final_txid_b: None,
            final_tx_a_hex: None,
            final_tx_b_hex: None,
            last_action_height: 0,
            funding_a_height: None,
            funding_b_height: None,
            funding_b_tx_hex: None,
            funding_b_broadcast: false,
            // Participant keys are anchored; stamp OUR scope as the machine tag
            // so the drive rule treats this taken swap as ours to drive.
            derive_scope: self.machine_scope.0,
            adopted: false,
            settled: false,
            settlement_loss: false,
        };
        self.store
            .create_swap(&rec.swap_id, &serde_json::to_string(&rec)?, true)?;
        let _ = self.snapshot_v2(&rec); // rescue snapshot at accept (#54)
        let envelope =
            self.signed_envelope("accept", &init.swap_id, serde_json::to_value(&body_out)?)?;
        Ok((rec, envelope))
    }

    // ---- v2 stateful lifecycle (spec v2 §7) ----

    /// Reconstruct the swap params from a record (requires the accept done).
    fn adaptor_params(
        &self,
        rec: &AdaptorSwapRecord,
    ) -> Result<crate::adaptor_swap::AdaptorSwapParams> {
        let need = |o: &Option<String>, what: &str| -> Result<String> {
            o.clone()
                .with_context(|| format!("handshake incomplete: no {what} yet"))
        };
        Ok(crate::adaptor_swap::AdaptorSwapParams {
            amount_a: rec.amount_a,
            amount_b: rec.amount_b,
            t1: rec.t1,
            t2: rec.t2,
            alice_swap_a: parse_pubkey(&rec.alice_swap_a, "alice swap A")?,
            alice_swap_b: parse_pubkey(&rec.alice_swap_b, "alice swap B")?,
            bob_swap_a: parse_pubkey(&need(&rec.bob_swap_a, "bob swap A")?, "bob swap A")?,
            bob_swap_b: parse_pubkey(&need(&rec.bob_swap_b, "bob swap B")?, "bob swap B")?,
            alice_refund_a: rec.alice_refund_a.parse().context("alice refund A")?,
            bob_refund_b: need(&rec.bob_refund_b, "bob refund B")?
                .parse()
                .context("bob refund B")?,
            adaptor_point: parse_pubkey(&rec.adaptor_point, "adaptor point")?,
        })
    }

    /// Build a leg's cooperative redeem tx + its key-path sighash. Both parties
    /// compute the identical tx: the sweep destination is deterministic (the
    /// claimer's swap key as P2TR) and the fee is a fixed feerate. (Production
    /// would communicate a fresh core-wallet sweep address.)
    fn adaptor_redeem_tx(
        &self,
        rec: &AdaptorSwapRecord,
        secp: &bitcoin::secp256k1::Secp256k1<bitcoin::secp256k1::All>,
        leg_tag: &str,
    ) -> Result<(bitcoin::Transaction, [u8; 32])> {
        let p = self.adaptor_params(rec)?;
        // M2: the cooperative redeem fee is the per-chain feerate negotiated at
        // init (see adaptor_redeem_feerate), NOT a hardcoded constant. Both
        // parties read the same stored value so the tx (and its sighash) is
        // identical. Always set at init/accept — a 0 here is a construction bug.
        let feerate = if leg_tag == "redeem_b" {
            rec.redeem_feerate_b
        } else {
            rec.redeem_feerate_a
        };
        ensure!(feerate > 0, "redeem feerate not set on the swap record");
        let fee = spend_fee_sat(feerate, crate::taproot::KEYPATH_REDEEM_VSIZE);
        let (leg, chain, amount, claimer, txid, vout, sweep) = if leg_tag == "redeem_b" {
            (
                p.leg_b(secp)?,
                &rec.chain_b,
                rec.amount_b,
                p.alice_swap_b,
                rec.funding_b_txid.as_deref(),
                rec.funding_b_vout,
                rec.sweep_b.as_deref(),
            )
        } else {
            (
                p.leg_a(secp)?,
                &rec.chain_a,
                rec.amount_a,
                p.bob_swap_a,
                rec.funding_a_txid.as_deref(),
                rec.funding_a_vout,
                rec.sweep_a.as_deref(),
            )
        };
        let outpoint = OutPoint {
            txid: bitcoin::Txid::from_str(txid.context("no funding txid for leg yet")?)?,
            vout: vout.context("no funding vout for leg yet")?,
        };
        // Sweep to the communicated fresh core-wallet address when present;
        // otherwise the deterministic swap-key destination. Both parties agree
        // on which, since the address travels in the signed init/accept.
        let dest = match sweep {
            Some(addr) if !addr.is_empty() => chain_params(chain)?.parse_address(addr)?,
            _ => adaptor_redeem_dest(chain, &claimer)?,
        };
        crate::taproot::build_keypath_redeem(secp, &leg, outpoint, amount, dest, fee)
    }

    /// Per-leg signing descriptor for THIS party (key order is funder-first).
    fn leg_session(
        &self,
        rec: &AdaptorSwapRecord,
        secp: &bitcoin::secp256k1::Secp256k1<bitcoin::secp256k1::All>,
        leg_tag: &str,
    ) -> Result<LegSession> {
        let p = self.adaptor_params(rec)?;
        let seed = self.store.seed()?;
        let (leg, ctx, coin, my_point) = if leg_tag == "redeem_b" {
            // funder Bob (idx0), counterparty Alice (idx1).
            let leg = p.leg_b(secp)?;
            let ctx = crate::adaptor_swap::tweaked_ctx_for_leg(
                secp,
                &leg,
                &p.bob_swap_b,
                &p.alice_swap_b,
            )?;
            let mine = if rec.role == Role::Initiator {
                p.alice_swap_b
            } else {
                p.bob_swap_b
            };
            (leg, ctx, coin_of(&rec.chain_b)?, mine)
        } else {
            // funder Alice (idx0), counterparty Bob (idx1).
            let leg = p.leg_a(secp)?;
            let ctx = crate::adaptor_swap::tweaked_ctx_for_leg(
                secp,
                &leg,
                &p.alice_swap_a,
                &p.bob_swap_a,
            )?;
            let mine = if rec.role == Role::Initiator {
                p.alice_swap_a
            } else {
                p.bob_swap_a
            };
            (leg, ctx, coin_of(&rec.chain_a)?, mine)
        };
        let my_scalar = crate::musig::seckey_to_scalar(&v2_swap_key(&seed, rec, coin)?)?;
        let agg_point: musig2::secp::Point = ctx.aggregated_pubkey();
        Ok(LegSession {
            ctx,
            agg_point,
            my_point: crate::musig::pubkey_to_point(&my_point)?,
            my_scalar,
            _leg: leg,
        })
    }

    /// Record OUR funding outpoint for the leg we fund and emit `funding_ready`
    /// (spec v2 §7). `adaptor_fund` calls the wallet first; this is the
    /// chain-free recorder so it is unit-testable.
    pub fn adaptor_funding_ready(&self, swap: &str, txid: &str, vout: u32) -> Result<Envelope> {
        let mut rec = self.store.get_adaptor(swap)?;
        bitcoin::Txid::from_str(txid).context("invalid funding txid")?;
        let (old_txid, old_vout) = if rec.role == Role::Initiator {
            (&rec.funding_a_txid, rec.funding_a_vout)
        } else {
            (&rec.funding_b_txid, rec.funding_b_vout)
        };
        let identical = old_txid.as_deref() == Some(txid) && old_vout == Some(vout);
        ensure!(
            identical
                || (rec.state == AdaptorState::Accepted
                    && old_txid.is_none()
                    && old_vout.is_none()
                    && self.store.nonce_session(swap, "redeem_a")?.is_none()
                    && self.store.nonce_session(swap, "redeem_b")?.is_none()),
            "funding commitment is immutable"
        );
        // Spend-scan start for followers/takeovers, who cannot recover the
        // funding height from the funding wallet (best-effort: a missing tip
        // read just leaves the pre-existing scan-bound behavior).
        let height = match rec.role {
            Role::Initiator => self.backend(&rec.chain_a),
            Role::Participant => self.backend(&rec.chain_b),
        }
        .and_then(|b| b.tip_height())
        .ok();
        match rec.role {
            Role::Initiator => {
                rec.funding_a_txid = Some(txid.into());
                rec.funding_a_vout = Some(vout);
                rec.funding_a_height = height.or(rec.funding_a_height);
            }
            Role::Participant => {
                rec.funding_b_txid = Some(txid.into());
                rec.funding_b_vout = Some(vout);
                rec.funding_b_height = height.or(rec.funding_b_height);
            }
        }
        self.store.put_adaptor(&rec)?;
        if rec.role == Role::Initiator {
            self.store
                .meta_del(&format!("funding_tx:{}:a", rec.swap_id))?;
            self.store
                .meta_del(&format!("funding_tx_height:{}:a", rec.swap_id))?;
        }
        let leg = if rec.role == Role::Initiator {
            "a"
        } else {
            "b"
        };
        let body = crate::messages::FundingReadyV2Body {
            chain: leg.into(),
            txid: txid.into(),
            vout,
        };
        self.signed_envelope("funding_ready", swap, serde_json::to_value(&body)?)
    }

    /// Generate OUR use-once nonces for both redeem sessions and emit `nonces`.
    pub fn adaptor_nonces(&self, swap: &str) -> Result<Envelope> {
        let rec = self.store.get_adaptor(swap)?;
        let secp = bitcoin::secp256k1::Secp256k1::new();
        let mut pubnonces = std::collections::BTreeMap::new();
        for leg_tag in ["redeem_a", "redeem_b"] {
            let (_tx, sighash) = self.adaptor_redeem_tx(&rec, &secp, leg_tag)?;
            let s = self.leg_session(&rec, &secp, leg_tag)?;
            let (_sn, pn) = crate::adaptor_engine::session_nonce(
                &self.store,
                swap,
                leg_tag,
                fresh_nonce_seed(),
                s.my_point,
                s.agg_point,
                &sighash,
            )?;
            pubnonces.insert(leg_tag, crate::adaptor_engine::pubnonce_hex(&pn));
        }
        let body = crate::messages::NoncesV2Body {
            redeem_a_pubnonce: pubnonces["redeem_a"].clone(),
            redeem_b_pubnonce: pubnonces["redeem_b"].clone(),
        };
        self.signed_envelope("nonces", swap, serde_json::to_value(&body)?)
    }

    /// Produce OUR partial adaptor signatures for both sessions and emit
    /// `partial_sigs`. Requires the counterparty nonces (recorded by `recv`).
    pub fn adaptor_sign(&self, swap: &str) -> Result<Envelope> {
        let rec = self.store.get_adaptor(swap)?;
        let secp = bitcoin::secp256k1::Secp256k1::new();
        let t_point = crate::musig::pubkey_to_point(&parse_pubkey(&rec.adaptor_point, "T")?)?;
        let mut partials = std::collections::BTreeMap::new();
        for leg_tag in ["redeem_a", "redeem_b"] {
            let their_hex = if leg_tag == "redeem_a" {
                &rec.their_pubnonce_a
            } else {
                &rec.their_pubnonce_b
            };
            let their_pn = crate::adaptor_engine::pubnonce_from_hex(
                their_hex
                    .as_deref()
                    .context("counterparty nonce not received yet")?,
            )?;
            let (_tx, sighash) = self.adaptor_redeem_tx(&rec, &secp, leg_tag)?;
            let s = self.leg_session(&rec, &secp, leg_tag)?;
            let (sn, our_pn) = crate::adaptor_engine::session_nonce(
                &self.store,
                swap,
                leg_tag,
                fresh_nonce_seed(),
                s.my_point,
                s.agg_point,
                &sighash,
            )?;
            let aggnonce = musig2::AggNonce::sum([our_pn, their_pn]);
            let partial = crate::adaptor_engine::session_partial(
                &self.store,
                swap,
                leg_tag,
                &s.ctx,
                s.my_scalar,
                sn,
                &aggnonce,
                t_point,
                &sighash,
            )?;
            partials.insert(leg_tag, crate::adaptor_engine::partial_hex(&partial));
        }
        let body = crate::messages::PartialSigsV2Body {
            redeem_a_partial: partials["redeem_a"].clone(),
            redeem_b_partial: partials["redeem_b"].clone(),
        };
        self.signed_envelope("partial_sigs", swap, serde_json::to_value(&body)?)
    }

    /// Assemble + verify both leg `AdaptorSignature`s from our partials (nonce
    /// store) and the counterparty partials (record); advance to `Signed`.
    pub fn adaptor_assemble(&self, swap: &str) -> Result<AdaptorSwapRecord> {
        let mut rec = self.store.get_adaptor(swap)?;
        let secp = bitcoin::secp256k1::Secp256k1::new();
        let t_point = crate::musig::pubkey_to_point(&parse_pubkey(&rec.adaptor_point, "T")?)?;
        for leg_tag in ["redeem_a", "redeem_b"] {
            let (_tx, sighash) = self.adaptor_redeem_tx(&rec, &secp, leg_tag)?;
            let s = self.leg_session(&rec, &secp, leg_tag)?;
            // Our partial: re-derive from the persisted nonce session.
            let (sn, our_pn) = crate::adaptor_engine::session_nonce(
                &self.store,
                swap,
                leg_tag,
                fresh_nonce_seed(),
                s.my_point,
                s.agg_point,
                &sighash,
            )?;
            let their_pn_hex = if leg_tag == "redeem_a" {
                &rec.their_pubnonce_a
            } else {
                &rec.their_pubnonce_b
            };
            let their_pn = crate::adaptor_engine::pubnonce_from_hex(
                their_pn_hex
                    .as_deref()
                    .context("counterparty nonce missing")?,
            )?;
            let aggnonce = musig2::AggNonce::sum([our_pn, their_pn]);
            let our_partial = crate::adaptor_engine::session_partial(
                &self.store,
                swap,
                leg_tag,
                &s.ctx,
                s.my_scalar,
                sn,
                &aggnonce,
                t_point,
                &sighash,
            )?;
            let their_partial_hex = if leg_tag == "redeem_a" {
                &rec.their_partial_a
            } else {
                &rec.their_partial_b
            };
            let their_partial = crate::adaptor_engine::partial_from_hex(
                their_partial_hex
                    .as_deref()
                    .context("counterparty partial missing")?,
            )?;
            // Funder is idx0: redeem_a -> Alice funds; redeem_b -> Bob funds.
            let we_are_funder = (leg_tag == "redeem_a" && rec.role == Role::Initiator)
                || (leg_tag == "redeem_b" && rec.role == Role::Participant);
            let ordered = if we_are_funder {
                [our_partial, their_partial]
            } else {
                [their_partial, our_partial]
            };
            let sig = crate::adaptor_engine::aggregate_adaptor(
                &s.ctx, &aggnonce, t_point, ordered, &sighash,
            )?;
            musig2::adaptor::verify_single(s.agg_point, &sig, sighash, t_point)
                .map_err(|e| anyhow::anyhow!("aggregate adaptor sig for {leg_tag} invalid: {e}"))?;
            let hexsig = crate::adaptor_engine::adaptor_sig_hex(&sig);
            if leg_tag == "redeem_a" {
                rec.adaptor_sig_a = Some(hexsig);
            } else {
                rec.adaptor_sig_b = Some(hexsig);
            }
        }
        rec.state = AdaptorState::Signed;
        self.store.put_adaptor(&rec)?;
        // Rescue snapshot at Signed (#54): the record now carries the assembled
        // adaptor signatures — the one datum that is neither seed- nor
        // chain-derivable — so a rescued machine can COMPLETE, not just refund.
        let _ = self.snapshot_v2(&rec);
        Ok(rec)
    }

    /// Verify + apply a counterparty v2 handshake message
    /// (accept / funding_ready / nonces / partial_sigs).
    pub fn recv_adaptor(&self, envelope: &Envelope) -> Result<AdaptorSwapRecord> {
        messages::verify(envelope)?;
        let mut rec = self.store.get_adaptor(&envelope.swap_id)?;
        match &rec.counterparty_identity {
            None => rec.counterparty_identity = Some(envelope.from.clone()),
            Some(pinned) => ensure_permanent!(
                *pinned == envelope.from,
                "message signed by {} but counterparty pinned as {pinned}",
                envelope.from
            ),
        }
        match envelope.msg_type.as_str() {
            "accept" => {
                ensure_permanent!(
                    rec.role == Role::Initiator,
                    "only the initiator receives accept"
                );
                // Replay-safe (#54): state is MONOTONIC. A rescued node re-reads
                // relay history from a fresh cursor, so a re-delivered accept
                // must be a silent no-op — regressing a Signed record to
                // Accepted re-opened the handshake (dead-ended by nonce-safety)
                // and starved the scheduler redeem. v1's recv() gets the same
                // safety from its strict `accept in state` ensure.
                if rec.state != AdaptorState::Created {
                    return Ok(rec);
                }
                let b: crate::messages::AcceptV2Body =
                    serde_json::from_value(envelope.body.clone())
                        .context("malformed accept-v2 body")?;
                ensure_permanent!(
                    b.wire == crate::WIRE_V2,
                    "peer speaks pact-htlc-v2 wire v{}, this build speaks v{} — both sides must run compatible releases",
                    b.wire,
                    crate::WIRE_V2
                );
                parse_pubkey(&b.bob_swap_a, "bob swap A")?;
                parse_pubkey(&b.bob_swap_b, "bob swap B")?;
                b.bob_refund_b
                    .parse::<bitcoin::XOnlyPublicKey>()
                    .context("bob refund B")?;
                // The participant's advisory depths (display: "waiting for
                // them" shows the depth they actually act at). Out-of-band =
                // foreseeable liveness stall, refused (spec §7.3 band).
                ensure_confs_in_bounds(&rec.chain_a, b.n_a, "advisory N_A")?;
                ensure_confs_in_bounds(&rec.chain_b, b.n_b, "advisory N_B")?;
                rec.their_n_a = Some(b.n_a);
                rec.their_n_b = Some(b.n_b);
                rec.bob_swap_a = Some(b.bob_swap_a);
                rec.bob_swap_b = Some(b.bob_swap_b);
                rec.bob_refund_b = Some(b.bob_refund_b);
                rec.sweep_a = (!b.bob_sweep_a.is_empty()).then_some(b.bob_sweep_a);
                rec.state = AdaptorState::Accepted;
            }
            "funding_ready" => {
                let b: crate::messages::FundingReadyV2Body =
                    serde_json::from_value(envelope.body.clone())
                        .context("malformed funding_ready body")?;
                let expected = if rec.role == Role::Initiator {
                    "b"
                } else {
                    "a"
                };
                ensure_permanent!(
                    b.chain == expected,
                    "funding_ready must describe the sender's leg"
                );
                bitcoin::Txid::from_str(&b.txid).context("invalid funding txid")?;
                let (txid, vout) = if expected == "a" {
                    (&rec.funding_a_txid, rec.funding_a_vout)
                } else {
                    (&rec.funding_b_txid, rec.funding_b_vout)
                };
                if txid.as_deref() == Some(&b.txid) && vout == Some(b.vout) {
                    return Ok(rec);
                }
                ensure!(
                    rec.state != AdaptorState::Created,
                    "funding_ready arrived before accept; retry after accept"
                );
                ensure_permanent!(rec.state == AdaptorState::Accepted, "late funding_ready");
                ensure_permanent!(
                    txid.is_none() && vout.is_none(),
                    "conflicting funding_ready"
                );
                ensure_permanent!(
                    self.store
                        .nonce_session(&rec.swap_id, "redeem_a")?
                        .is_none()
                        && self
                            .store
                            .nonce_session(&rec.swap_id, "redeem_b")?
                            .is_none(),
                    "funding is immutable once a nonce session exists"
                );
                let chain = if expected == "a" {
                    &rec.chain_a
                } else {
                    &rec.chain_b
                };
                let height = self.backend(chain).and_then(|b| b.tip_height()).ok();
                if expected == "a" {
                    rec.funding_a_height = height.or(rec.funding_a_height);
                    rec.funding_a_txid = Some(b.txid);
                    rec.funding_a_vout = Some(b.vout);
                } else {
                    rec.funding_b_height = height.or(rec.funding_b_height);
                    rec.funding_b_txid = Some(b.txid);
                    rec.funding_b_vout = Some(b.vout);
                }
            }
            "nonces" => {
                let b: crate::messages::NoncesV2Body =
                    serde_json::from_value(envelope.body.clone())?;
                if rec.their_pubnonce_a.as_ref() == Some(&b.redeem_a_pubnonce)
                    && rec.their_pubnonce_b.as_ref() == Some(&b.redeem_b_pubnonce)
                {
                    return Ok(rec);
                }
                ensure!(
                    rec.state != AdaptorState::Created,
                    "nonces arrived before accept; retry after accept"
                );
                ensure_permanent!(rec.state == AdaptorState::Accepted, "late nonces");
                ensure!(
                    rec.funding_a_txid.is_some() && rec.funding_b_txid.is_some(),
                    "nonces before funding"
                );
                ensure_permanent!(
                    rec.their_pubnonce_a.is_none() && rec.their_pubnonce_b.is_none(),
                    "conflicting nonces"
                );
                crate::adaptor_engine::pubnonce_from_hex(&b.redeem_a_pubnonce)?;
                crate::adaptor_engine::pubnonce_from_hex(&b.redeem_b_pubnonce)?;
                rec.their_pubnonce_a = Some(b.redeem_a_pubnonce);
                rec.their_pubnonce_b = Some(b.redeem_b_pubnonce);
            }
            "partial_sigs" => {
                let b: crate::messages::PartialSigsV2Body =
                    serde_json::from_value(envelope.body.clone())?;
                if rec.their_partial_a.as_ref() == Some(&b.redeem_a_partial)
                    && rec.their_partial_b.as_ref() == Some(&b.redeem_b_partial)
                {
                    return Ok(rec);
                }
                ensure!(
                    rec.state != AdaptorState::Created,
                    "partial signatures arrived before accept; retry after accept"
                );
                ensure_permanent!(
                    rec.state == AdaptorState::Accepted,
                    "late partial signatures"
                );
                ensure!(
                    rec.their_pubnonce_a.is_some() && rec.their_pubnonce_b.is_some(),
                    "partial signatures before nonces"
                );
                ensure_permanent!(
                    rec.their_partial_a.is_none() && rec.their_partial_b.is_none(),
                    "conflicting partial signatures"
                );
                rec.their_partial_a = Some(b.redeem_a_partial);
                rec.their_partial_b = Some(b.redeem_b_partial);
            }
            // Deterministic: a message type we'll never handle can't succeed on
            // retry — permanent so it advances the shared mailbox cursor instead
            // of head-of-line-blocking every other swap's mail (e.g. a `redeemed`
            // courtesy sent to a v2 swap, or junk sealed to our pubkey).
            other => {
                return Err(permanent_err(anyhow::anyhow!(
                    "unknown v2 message type {other:?}"
                )))
            }
        }
        self.store.put_adaptor(&rec)?;
        // Initiator snapshots once at accept (#54); Signed is snapshotted in
        // adaptor_assemble for both roles.
        if envelope.msg_type == "accept" {
            let _ = self.snapshot_v2(&rec);
        }
        Ok(rec)
    }

    /// Hard-P2 failure classification shared by the v1 `fund` and both v2
    /// legs: an "insufficient funds" from a confirmed-only send whose TOTAL
    /// spendable (own pending change included) still covers the amount is
    /// a [`FundingQueued`] wait behind a confirmation; anything else is the
    /// real error.
    fn classify_funding_failure(
        backend: &MultiBackend,
        amount: u64,
        err: anyhow::Error,
    ) -> anyhow::Error {
        if crate::chain::is_insufficient_funds(&err) {
            let total = backend.wallet_balance().unwrap_or(0);
            if total >= amount {
                return anyhow::Error::new(FundingQueued {
                    needed_sat: amount,
                    total_spendable_sat: total,
                });
            }
        }
        err
    }

    /// Scheduler-side v2 funding retry (closes the rc6 #2 liveness gap and
    /// carries the hard-P2 queue): a driven, still-`Accepted` record whose
    /// own leg is not yet funded/built — the initiator after `accept`, the
    /// participant once the `funding_ready(A)` pointer is in — re-attempts
    /// `adaptor_fund` each tick and relays the resulting `funding_ready`.
    /// A queued funding (confirmed coins short, own change pending) is
    /// narrated, never an error. `Ok(None)` = nothing to retry here.
    /// Gated on the §7.4 fund window of the leg we would commit.
    fn adaptor_retry_funding(&self, rec: &AdaptorSwapRecord) -> Result<Option<TickEvent>> {
        use AdaptorState::*;
        let (needs, chain, deadline) = match (rec.role, rec.state) {
            (Role::Initiator, Accepted) => (rec.funding_a_txid.is_none(), &rec.chain_a, rec.t1),
            (Role::Participant, Accepted) => (
                rec.funding_a_txid.is_some()
                    && rec.funding_b_txid.is_none()
                    && rec.funding_b_tx_hex.is_none(),
                &rec.chain_b,
                rec.t2,
            ),
            _ => (false, &rec.chain_a, 0),
        };
        if !needs || !self.drives(rec.derive_scope, rec.adopted) {
            return Ok(None);
        }
        let Some(counterparty) = rec.counterparty_identity.clone() else {
            return Ok(None); // pre-accept: nobody to relay to yet
        };
        let net = chain.network;
        let (fund_margin, _, _) = action_margins_for(chain);
        if let Ok(mtp) = self.backend(chain)?.tip_median_time() {
            if !action_safe(deadline_clock(net, local_now(), mtp), fund_margin, deadline) {
                return Ok(None); // §7.4: too late to commit this leg — let it age out
            }
        }
        let ev = |action: &str, detail: String| {
            Ok(Some(TickEvent {
                swap_id: rec.swap_id.clone(),
                action: action.into(),
                detail,
            }))
        };
        match self.adaptor_fund(&rec.swap_id) {
            Ok(fr) => {
                let _ = self.relay_send_all(&counterparty, &fr);
                let leg = if rec.role == Role::Initiator {
                    "A"
                } else {
                    "B"
                };
                ev(
                    "adaptor-fund",
                    format!("retried leg-{leg} funding + funding_ready"),
                )
            }
            Err(e) if e.downcast_ref::<FundingQueued>().is_some() => {
                ev("funding-queued", format!("{e:#}"))
            }
            Err(e) => Err(e),
        }
    }

    /// The gate every reveal of `t` must pass, on the RPC path as much as
    /// on the scheduler's (security review 2026-09-09 #4): leg B is on chain
    /// as the P2TR we rebuilt locally, pays exactly `amount_b`, is buried
    /// `n_b` deep, and its redeem pays a wallet this machine controls. A
    /// shallow leg B can be double-spent out from under the reveal, after
    /// which `t` is public and Bob takes leg A for free.
    fn ensure_v2_leg_b_revealable(&self, rec: &AdaptorSwapRecord) -> Result<()> {
        let secp = bitcoin::secp256k1::Secp256k1::new();
        let p = self.adaptor_params(rec)?;
        let spk_b = p.leg_b(&secp)?.script_pubkey(&secp)?;
        let op = OutPoint {
            txid: bitcoin::Txid::from_str(
                rec.funding_b_txid
                    .as_deref()
                    .context("REFUSING to reveal t: leg B is not funded")?,
            )?,
            vout: rec
                .funding_b_vout
                .context("REFUSING to reveal t: leg B funding has no vout")?,
        };
        let txout = self
            .backend(&rec.chain_b)?
            .get_txout(&op, &spk_b)?
            .with_context(|| {
                format!("REFUSING to reveal t: leg B funding {op} is not visible on chain")
            })?;
        ensure!(
            txout.script_pubkey_hex == hex::encode(spk_b.as_bytes())
                && txout.value_sat == rec.amount_b,
            "REFUSING to reveal t: leg B output {op} does not pay the negotiated script/amount"
        );
        let need = u64::from(rec.n_b.max(1));
        ensure!(
            txout.confirmations >= need,
            "REFUSING to reveal t: leg B funding {op} has {} confirmations < {need}",
            txout.confirmations
        );
        ensure!(
            self.v2_owns_redeem_payout(rec)?,
            "REFUSING to reveal t: the leg-B payout address is not owned by this machine's \
             wallet — this swap must ride to its refund"
        );
        Ok(())
    }

    /// Fund OUR leg's Taproot output via the core wallet, then emit
    /// `funding_ready` (spec v2 §7). Chain-touching: proven against live
    /// nodes (the in-process flow is covered by `adaptor_funding_ready`).
    pub fn adaptor_fund(&self, swap: &str) -> Result<Envelope> {
        let rec = self.store.get_adaptor(swap)?;
        // §5 belt, same as the v1 `fund`: a FOLLOWED record never commits
        // funds (nor pre-builds its leg for the scheduler to broadcast).
        ensure!(
            self.drives(rec.derive_scope, rec.adopted),
            "refusing to fund swap {swap}: it belongs to another machine \
             (followed, not driven) — take it over first if that machine is stopped"
        );
        ensure!(
            rec.sweep_a.is_some() && rec.sweep_b.is_some(),
            "both parties must provide wallet sweep addresses before funding"
        );
        ensure!(
            self.v2_owns_redeem_payout(&rec)?,
            "claim payout wallet unavailable; refusing funding"
        );
        // CRITICAL: the participant NEVER broadcasts leg B here — not even on the
        // manual RPC path. It builds + pre-signs leg B; the scheduler broadcasts it
        // only once the swap is `Signed` (σ_A held) AND leg A is verified on-chain
        // n_a-deep. This makes a hand-driven taker fail-SAFE: the obvious manual
        // order (fund → nonces → sign → assemble) would otherwise commit leg B
        // before σ_A exists — the exact fund-loss the autopilot fix closes. If a
        // manual taker never triggers the broadcast (`tick`), the swap merely
        // stalls and both refund; nothing is committed prematurely.
        if rec.role == Role::Participant {
            return self.adaptor_build_leg_b(swap);
        }
        let secp = bitcoin::secp256k1::Secp256k1::new();
        let p = self.adaptor_params(&rec)?;
        let leg = p.leg_a(&secp)?;
        let backend = self.backend(&rec.chain_a)?;
        let leg_spk = leg.script_pubkey(&secp)?;

        // Idempotency guard 1: a recorded pointer means leg A is already funded —
        // re-announce it, never fund twice (this also covers the still-unconfirmed
        // window that the confirmed-only find_funding below cannot see).
        if let (Some(txid), Some(vout)) = (rec.funding_a_txid.clone(), rec.funding_a_vout) {
            return self.adaptor_funding_ready(swap, &txid, vout);
        }
        // Idempotency guard 2 (locate-first, rc6 #2): adopt an existing confirmed
        // output at the leg address instead of funding again — covers a crash
        // between broadcast and the pointer persist, so a retry never double-funds.
        if let Some((op, info)) = backend.find_funding(&leg_spk)? {
            if info.value_sat == rec.amount_a {
                return self.adaptor_funding_ready(swap, &op.txid.to_string(), op.vout);
            }
        }
        // Idempotency guard 3 (historical, docs/design/STATE_RECONSTRUCTION.md §5.1):
        // the live reads above cannot see a funding that was already SPENT — a
        // rescued/taken-over record of a settled swap must never fund "again".
        let leg_a_class = self.classify_v2_legs(&rec).map(|(a, _)| a);
        match &leg_a_class {
            Some(crate::reconstruct::LegClass::Spent(s)) => bail!(
                "refusing to fund leg A of swap {swap}: its funding {} was already spent \
                 on-chain by {} ({:?}) — the swap settled; nothing to fund",
                s.outpoint,
                s.spend_txid,
                s.kind
            ),
            Some(crate::reconstruct::LegClass::Vanished { outpoint, .. }) => bail!(
                "refusing to fund leg A of swap {swap}: the wallet proves funding {} existed \
                 and its output is spent — the swap settled; nothing to fund",
                outpoint
            ),
            _ => {}
        }
        // F3 fail-closed belt (v1 twin — see `fund`): an ADOPTED record never
        // broadcasts leg A unless we can POSITIVELY prove it is unfunded; an
        // inconclusive read on a blind backend could otherwise re-fund a settled
        // swap. Same uniform rule on every backend; a fresh LOCAL swap is exempt.
        ensure!(
            !rec.adopted || matches!(leg_a_class, Some(crate::reconstruct::LegClass::Unfunded)),
            "refusing to fund leg A of adopted swap {swap}: cannot confirm it is unfunded \
             from this machine — a settled swap must not be re-funded. Add a chain view \
             (Electrum) for the coin, or point this machine at the wallet that holds this \
             swap, then retry."
        );

        // Initiator: broadcast leg A now. Safe — leg A is only claimable after the
        // initiator reveals `t` (which only it can do) and its refund is intact.
        let address = leg.address(&secp, backend.params())?;
        // Hard P2 (2026-08-09 post-mortem; security review 2026-09-09): the
        // funding spends CONFIRMED coins only — never a bump-eligible
        // unconfirmed parent whose RBF replacement would orphan it. For v2
        // that orphaning is unrecoverable: the funding txid is committed
        // into the pre-signed MuSig2 redeems. When confirmed coins are short
        // but own pending change covers it, the funding QUEUES (typed
        // `FundingQueued`) and the scheduler retries each tick.
        let intent_key = format!("funding_tx:{}:a", rec.swap_id);
        let (txid, vout, tx_hex): (String, u32, String) = match self.store.meta_get(&intent_key)? {
            Some(json) => serde_json::from_str(&json)?,
            None => {
                let built = match backend.wallet_build_funding(
                    &address,
                    rec.amount_a,
                    self.funding_fee(&backend, rec.amount_a)?,
                ) {
                    Ok(built) => built,
                    Err(e) if crate::chain::is_insufficient_funds(&e) => {
                        if backend.wallet_balance().unwrap_or(0) >= rec.amount_a {
                            return Err(anyhow::Error::new(FundingQueued {
                                needed_sat: rec.amount_a,
                                total_spendable_sat: backend.wallet_balance().unwrap_or(0),
                            }));
                        }
                        return Err(e);
                    }
                    Err(e) => return Err(e),
                };
                self.store.meta_set(
                    &format!("funding_tx_height:{}:a", rec.swap_id),
                    &backend.tip_height()?.to_string(),
                )?;
                self.store
                    .meta_set(&intent_key, &serde_json::to_string(&built)?)?;
                built
            }
        };
        let tx = bitcoin::consensus::deserialize(&hex::decode(&tx_hex)?)?;
        if let Err(e) = self.broadcast_swap_tx(rec.derive_scope, rec.adopted, swap, &backend, &tx) {
            if crate::chain::is_inputs_spent(&e) {
                let _ = self.cancel_conflicted_leg_a(&rec);
            }
            return Err(e);
        }
        self.adaptor_funding_ready(swap, &txid, vout)
    }

    /// CRITICAL two-phase leg-B funding for the board autopilot (spec v2 §7,
    /// xmr-btc-swap ordering): the participant BUILDS its leg-B funding tx but
    /// does NOT broadcast it. The redeems are pre-signed over this outpoint; the
    /// scheduler broadcasts it only after the swap is `Signed` (so the taker holds
    /// a verified σ_A) AND leg A is verified on-chain `n_a`-deep
    /// (`adaptor_tick_one`) — so the taker never commits leg B before it can
    /// guarantee claiming leg A. Persist the pointer AND the exact signed tx in
    /// one write so a crash between build and broadcast rebroadcasts the tx the
    /// adaptor signatures commit to, never a freshly re-selected one. Idempotent:
    /// a recorded pointer or an existing on-chain output is re-adopted.
    fn adaptor_build_leg_b(&self, swap: &str) -> Result<Envelope> {
        let rec = self.store.get_adaptor(swap)?;
        debug_assert_eq!(rec.role, Role::Participant);
        let secp = bitcoin::secp256k1::Secp256k1::new();
        let p = self.adaptor_params(&rec)?;
        let leg = p.leg_b(&secp)?;
        let backend = self.backend(&rec.chain_b)?;
        let leg_spk = leg.script_pubkey(&secp)?;
        // Idempotency: already built/broadcast (pointer set), or already on-chain.
        if let (Some(txid), Some(vout)) = (rec.funding_b_txid.clone(), rec.funding_b_vout) {
            return self.adaptor_funding_ready(swap, &txid, vout);
        }
        if let Some((op, info)) = backend.find_funding(&leg_spk)? {
            if info.value_sat == rec.amount_b {
                return self.adaptor_funding_ready(swap, &op.txid.to_string(), op.vout);
            }
        }
        // Historical guard (docs/design/STATE_RECONSTRUCTION.md §5.1): a leg-B funding
        // that was already spent is invisible to the live reads above — never
        // build/reserve inputs for a swap that settled.
        match self.classify_v2_legs(&rec).map(|(_, b)| b) {
            Some(crate::reconstruct::LegClass::Spent(s)) => bail!(
                "refusing to build leg B of swap {swap}: its funding {} was already spent \
                 on-chain by {} ({:?}) — the swap settled; nothing to fund",
                s.outpoint,
                s.spend_txid,
                s.kind
            ),
            Some(crate::reconstruct::LegClass::Vanished { outpoint, .. }) => bail!(
                "refusing to build leg B of swap {swap}: the wallet proves funding {} existed \
                 and its output is spent — the swap settled; nothing to fund",
                outpoint
            ),
            _ => {}
        }
        let address = leg.address(&secp, backend.params())?;
        // Confirmed-only on both wallet kinds (Core `minconf=1`, bdk
        // confirmed-only selection); a short confirmed balance that own
        // pending change covers is a QUEUED wait, not a failure.
        let (txid, vout, tx_hex) = match backend.wallet_build_funding(
            &address,
            rec.amount_b,
            self.funding_fee(&backend, rec.amount_b)?,
        ) {
            Ok(built) => built,
            Err(e) => return Err(Self::classify_funding_failure(&backend, rec.amount_b, e)),
        };
        let mut rec2 = self.store.get_adaptor(swap)?;
        rec2.funding_b_txid = Some(txid.clone());
        rec2.funding_b_vout = Some(vout);
        rec2.funding_b_tx_hex = Some(tx_hex);
        self.store.put_adaptor(&rec2)?;
        let body = crate::messages::FundingReadyV2Body {
            chain: "b".into(),
            txid,
            vout,
        };
        self.signed_envelope("funding_ready", swap, serde_json::to_value(&body)?)
    }

    /// CRITICAL gate (spec v2 §6.1/§8, xmr-btc-swap ordering): is the initiator's
    /// leg A on-chain as the P2TR we reconstructed locally, paying exactly
    /// `amount_a`, and buried `n_a` deep? The participant gates BOTH building leg
    /// B (so it never pre-signs a redeem for a leg that may not exist) AND
    /// broadcasting it on this — it must be certain it can claim leg A before it
    /// commits leg B. A bare `funding_ready(A)` pointer is NOT enough: it is
    /// untrusted, and a 0-conf leg A can be double-spent out from under us.
    fn adaptor_leg_a_confirmed(&self, rec: &AdaptorSwapRecord) -> Result<bool> {
        let (Some(txid), Some(vout)) = (rec.funding_a_txid.as_deref(), rec.funding_a_vout) else {
            return Ok(false);
        };
        let secp = bitcoin::secp256k1::Secp256k1::new();
        let p = self.adaptor_params(rec)?;
        let spk_a = p.leg_a(&secp)?.script_pubkey(&secp)?;
        let op = OutPoint {
            txid: bitcoin::Txid::from_str(txid)?,
            vout,
        };
        Ok(match self.backend(&rec.chain_a)?.get_txout(&op, &spk_a)? {
            Some(txout) => {
                txout.confirmations >= u64::from(rec.n_a.max(1))
                    && txout.script_pubkey_hex == hex::encode(spk_a.as_bytes())
                    && txout.value_sat == rec.amount_a
            }
            None => false,
        })
    }

    /// Is the participant's BUILT leg-B funding provably UNCOMMITTED — the
    /// signed tx never reached the network? Leg B is built at accept (spec v2
    /// §7) but broadcast only after `Signed` + leg A `n_a`-deep, so a set
    /// `funding_b_txid` alone commits nothing. True only when every observable
    /// agrees: we never two-phase-released it, its outpoint is not on
    /// chain/in the mempool, and it was never SPENT (a spent leg B means the
    /// maker redeemed it and revealed `t` — the swap must claim leg A, never
    /// abort; covers a pre-rescue incarnation having broadcast it).
    /// Conservative: any read error answers "committed".
    fn adaptor_leg_b_uncommitted(&self, rec: &AdaptorSwapRecord) -> bool {
        if rec.role != Role::Participant || rec.funding_b_broadcast {
            return false;
        }
        let Some(txid) = rec.funding_b_txid.as_deref() else {
            return true; // never even built
        };
        let Some(vout) = rec.funding_b_vout else {
            return false; // malformed pointer (txid without vout): be conservative
        };
        (|| -> Result<bool> {
            let secp = bitcoin::secp256k1::Secp256k1::new();
            let p = self.adaptor_params(rec)?;
            let spk_b = p.leg_b(&secp)?.script_pubkey(&secp)?;
            let op = OutPoint {
                txid: bitcoin::Txid::from_str(txid)?,
                vout,
            };
            let backend = self.backend(&rec.chain_b)?;
            if backend.get_txout(&op, &spk_b)?.is_some() {
                return Ok(false); // live on chain or in the mempool
            }
            let from = self.funding_scan_from_height(
                &backend,
                txid,
                &spk_b,
                rec.funding_b_height,
                rec.created_at,
            )?;
            Ok(backend.find_spend_witness(&op, &spk_b, from)?.is_none())
        })()
        .unwrap_or(false)
    }

    /// Best-effort release of a built-but-never-broadcast leg-B funding's
    /// input reservation (Core: `lockunspent`; nodeless bdk: evict the
    /// persisted phantom tx). Callers have already established the tx is
    /// uncommitted via [`Self::adaptor_leg_b_uncommitted`]. Returns whether
    /// the release succeeded, for tick-event detail; failure is non-fatal
    /// (Core locks clear on node restart, and a retry costs nothing).
    /// Release an impossible unbroadcast leg-A intent only after a confirmed
    /// competing spend proves one of its inputs cannot fund this transaction.
    fn cancel_conflicted_leg_a(&self, rec: &AdaptorSwapRecord) -> Result<bool> {
        if rec.role != Role::Initiator || rec.funding_a_txid.is_some() {
            return Ok(false);
        }
        let key = format!("funding_tx:{}:a", rec.swap_id);
        let Some(json) = self.store.meta_get(&key)? else {
            return Ok(false);
        };
        let (txid, _, tx_hex): (String, u32, String) = serde_json::from_str(&json)?;
        let tx: bitcoin::Transaction = bitcoin::consensus::deserialize(&hex::decode(&tx_hex)?)?;
        let backend = self.backend(&rec.chain_a)?;
        if backend.is_in_mempool(&txid)? || backend.tx_confirmations(&txid, None)? > 0 {
            return Ok(false);
        }
        let start = self
            .store
            .meta_get(&format!("funding_tx_height:{}:a", rec.swap_id))?
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        for input in &tx.input {
            let previous_id = input.previous_output.txid.to_string();
            let prev = match backend.wallet_tx(&previous_id)? {
                Some(tx) => tx,
                None => backend
                    .fetch_tx(&previous_id)?
                    .context("funding input transaction unavailable")?,
            };
            let output = prev
                .output
                .get(input.previous_output.vout as usize)
                .context("funding input vout missing")?;
            if backend
                .get_txout(&input.previous_output, &output.script_pubkey)?
                .is_some()
            {
                continue;
            }
            if let Some((spend, height)) =
                backend.find_spend_tx(&input.previous_output, &output.script_pubkey, start)?
            {
                if height > 0
                    && spend.compute_txid() != tx.compute_txid()
                    && backend.tx_confirmations_final(
                        &spend.compute_txid().to_string(),
                        Some(&output.script_pubkey),
                    )? > 0
                {
                    let mut updated = rec.clone();
                    updated.state = AdaptorState::Aborted;
                    self.store.put_adaptor(&updated)?;
                    backend.wallet_cancel_funding(&tx_hex)?;
                    self.store.meta_del(&key)?;
                    self.store
                        .meta_del(&format!("funding_tx_height:{}:a", rec.swap_id))?;
                    let _ = self.tombstone_swap(&rec.swap_id);
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn adaptor_cancel_built_leg_b(&self, rec: &AdaptorSwapRecord) -> bool {
        let Some(hex) = rec.funding_b_tx_hex.as_deref() else {
            return true; // nothing was built — nothing reserved
        };
        if rec.role != Role::Participant || rec.funding_b_broadcast {
            return true;
        }
        self.backend(&rec.chain_b)
            .and_then(|b| b.wallet_cancel_funding(hex))
            .is_ok()
    }

    /// Bounded block-scan start for watching the counterparty's redeem of OUR
    /// funding (`find_spend_witness` fallback). The funding is our own wallet tx,
    /// so its confirmations are readable without `-txindex` (and stay readable
    /// after its output is spent) — turn that into the funding's block height so
    /// the block scan covers `[funding_height, tip]` instead of scanning from
    /// genesis (which `from_height = 0` would do on mainnet).
    fn funding_scan_from_height(
        &self,
        backend: &MultiBackend,
        funding_txid: &str,
        spk: &ScriptBuf,
        recorded_height: Option<u64>,
        created_at: u64,
    ) -> Result<u64> {
        let tip = backend.tip_height()?;
        let confs = backend.tx_confirmations(funding_txid, Some(spk))?;
        if confs > 0 {
            return Ok(tip.saturating_sub(confs - 1));
        }
        // The backend doesn't know the tx — on a TAKEN-OVER swap over Core RPC
        // the funding is another machine's wallet tx (`gettransaction` misses,
        // `getrawtransaction` needs -txindex), so `confs = 0` here does NOT
        // mean unconfirmed. Fall back to the height persisted when the pointer
        // was recorded (docs/design/STATE_RECONSTRUCTION.md §5.3) so a mined spend
        // below the tip stays visible to the block scan.
        if let Some(height) = recorded_height {
            return Ok(height);
        }
        // No recorded height either — a followed snapshot is taken BEFORE the
        // leg confirms, so a taken-over record can carry none. The funding
        // cannot predate the swap, so the swap's age in blocks (+ reorg
        // margin) bounds the scan; the old tip fallback would miss any spend
        // mined before we first looked (#211). Unset created_at (never true
        // for real records) keeps the tip fallback.
        if created_at == 0 {
            return Ok(tip);
        }
        let spacing = u64::from(backend.params().target_spacing_secs.max(1));
        let blocks = local_now().saturating_sub(created_at) / spacing + 144;
        Ok(tip.saturating_sub(blocks))
    }

    /// Redeem: the initiator adapts leg B with her secret `t` and broadcasts
    /// (revealing `t`); the participant extracts `t` from Alice's on-chain
    /// leg-B signature and redeems leg A. Chain-touching.
    pub fn adaptor_redeem(&self, swap: &str) -> Result<AdaptorSwapRecord> {
        let mut rec = self.store.get_adaptor(swap)?;
        ensure!(
            self.drives(rec.derive_scope, rec.adopted),
            "cannot redeem a followed swap"
        );
        ensure!(
            rec.state == AdaptorState::Signed || rec.state == AdaptorState::RedeemedB,
            "redeem in state {:?} (assemble first)",
            rec.state
        );
        let secp = bitcoin::secp256k1::Secp256k1::new();
        let seed = self.store.seed()?;
        match rec.role {
            Role::Initiator => {
                // §7.4 reveal deadline (v2 inherits v1 §7.4): on the FIRST
                // reveal, refuse to broadcast the adapted leg-B redeem — which
                // exposes `t` — within 2h of T2 (margin 0 on regtest). Past it,
                // Bob could refund leg B and still extract `t` to take leg A.
                // A re-broadcast from RedeemedB (t already public) is exempt: we
                // MUST keep fee-bumping it to confirmation.
                if rec.state == AdaptorState::Signed {
                    let net = rec.chain_b.network;
                    let (_, reveal_margin, _) = action_margins_for(&rec.chain_b);
                    let mtp = self.backend(&rec.chain_b)?.tip_median_time()?;
                    let now = deadline_clock(net, local_now(), mtp);
                    ensure!(
                        action_safe(now, reveal_margin, rec.t2),
                        "REFUSING to reveal t: now {now} is within {}h of T2 {} — \
                         wait for the T1 refund of leg A instead (spec §7.4)",
                        reveal_margin / 3600,
                        rec.t2
                    );
                    // The scheduler verified leg B before calling here; the
                    // direct RPC path enforces the same gate itself.
                    self.ensure_v2_leg_b_revealable(&rec)?;
                }
                let t = crate::musig::seckey_to_scalar(
                    &seed.adaptor_secret(
                        DeriveScope(rec.derive_scope),
                        rec.swap_index
                            .context("initiator record missing its swap index")?,
                    )?,
                )?;
                let sig = crate::adaptor_engine::adaptor_sig_from_hex(
                    rec.adaptor_sig_b
                        .as_deref()
                        .context("no adaptor sig for leg B")?,
                )?;
                let final_b = sig
                    .adapt::<musig2::LiftedSignature>(t)
                    .context("adapt leg B")?;
                let (mut tx, _sh) = self.adaptor_redeem_tx(&rec, &secp, "redeem_b")?;
                crate::taproot::attach_keypath_signature(
                    &mut tx,
                    crate::adaptor_swap::lifted_to_bitcoin(&final_b)?,
                );
                let txid = tx.compute_txid();
                rec.final_txid_b = Some(txid.to_string());
                rec.final_tx_b_hex = Some(bitcoin::consensus::encode::serialize_hex(&tx));
                rec.state = AdaptorState::RedeemedB;
                self.store
                    .meta_set(&format!("claim_pending:{}", rec.swap_id), "v2")?;
                self.store.put_adaptor(&rec)?; // persist before revealing t
                self.broadcast_adaptor_claim(&rec, &self.backend(&rec.chain_b)?, &tx)?;
            }
            Role::Participant => {
                // Custody gate on the RPC path too: a cooperative claim must
                // pay a wallet THIS machine controls (else refund-only).
                ensure!(
                    self.v2_owns_redeem_payout(&rec)?,
                    "refusing to redeem leg A: its payout address is not owned by this \
                     machine's wallet — this swap must ride to its refund"
                );
                // Public-secret claims remain eligible after T1; chain settlement decides the race.
                let p = self.adaptor_params(&rec)?;
                let leg_b = p.leg_b(&secp)?;
                let outpoint_b = OutPoint {
                    txid: bitcoin::Txid::from_str(
                        rec.funding_b_txid.as_deref().context("no leg-B funding")?,
                    )?,
                    vout: rec.funding_b_vout.context("no leg-B vout")?,
                };
                let backend_b = self.backend(&rec.chain_b)?;
                let leg_b_spk = leg_b.script_pubkey(&secp)?;
                let from_b = self.funding_scan_from_height(
                    &backend_b,
                    rec.funding_b_txid.as_deref().context("no leg-B funding")?,
                    &leg_b_spk,
                    rec.funding_b_height,
                    rec.created_at,
                )?;
                let witness = backend_b
                    .find_spend_witness(&outpoint_b, &leg_b_spk, from_b)?
                    .context("leg B not yet redeemed by the initiator — `t` not on chain")?;
                let sig_b = crate::adaptor_engine::adaptor_sig_from_hex(
                    rec.adaptor_sig_b
                        .as_deref()
                        .context("no adaptor sig for leg B")?,
                )?;
                let t = crate::adaptor_engine::reveal_from_onchain(
                    &sig_b,
                    witness.first().context("empty witness")?,
                )?;
                let sig_a = crate::adaptor_engine::adaptor_sig_from_hex(
                    rec.adaptor_sig_a
                        .as_deref()
                        .context("no adaptor sig for leg A")?,
                )?;
                let final_a = sig_a
                    .adapt::<musig2::LiftedSignature>(t)
                    .context("adapt leg A")?;
                let (mut tx, _sh) = self.adaptor_redeem_tx(&rec, &secp, "redeem_a")?;
                crate::taproot::attach_keypath_signature(
                    &mut tx,
                    crate::adaptor_swap::lifted_to_bitcoin(&final_a)?,
                );
                let backend_a = self.backend(&rec.chain_a)?;
                let claim_input = tx
                    .input
                    .first()
                    .context("claim has no input")?
                    .previous_output;
                let spk_a = p.leg_a(&secp)?.script_pubkey(&secp)?;
                if backend_a.get_txout(&claim_input, &spk_a)?.is_none() {
                    self.request_reconcile(&rec.swap_id);
                    bail!("leg A is no longer unspent; reconciling settlement");
                }
                let txid = tx.compute_txid();
                rec.final_txid_a = Some(txid.to_string());
                rec.final_tx_a_hex = Some(bitcoin::consensus::encode::serialize_hex(&tx));
                rec.state = AdaptorState::Completed;
                self.store
                    .meta_set(&format!("claim_pending:{}", rec.swap_id), "v2")?;
                self.store.put_adaptor(&rec)?; // persist before revealing t
                if let Err(e) = self.broadcast_adaptor_claim(&rec, &backend_a, &tx) {
                    self.reject_v2_claim(&rec, &e)?;
                    return Err(e);
                }
            }
        }
        self.store
            .meta_del(&format!("claim_pending:{}", rec.swap_id))?;
        let _ = self.tombstone_swap(&rec.swap_id); // terminal: drop rescue snapshot (#54)
        Ok(rec)
    }

    /// Refund OUR funded leg via its single-key CLTV tapleaf once MTP ≥ T
    /// (spec v2 §5). No MuSig2 — the unattended path. Chain-touching.
    pub fn adaptor_refund(&self, swap: &str) -> Result<AdaptorSwapRecord> {
        let mut rec = self.store.get_adaptor(swap)?;
        let secp = bitcoin::secp256k1::Secp256k1::new();
        let seed = self.store.seed()?;
        let p = self.adaptor_params(&rec)?;
        let (chain, leg, amount, coin, txid_o, vout_o) = match rec.role {
            Role::Initiator => (
                rec.chain_a.clone(),
                p.leg_a(&secp)?,
                rec.amount_a,
                coin_of(&rec.chain_a)?,
                rec.funding_a_txid.clone(),
                rec.funding_a_vout,
            ),
            Role::Participant => (
                rec.chain_b.clone(),
                p.leg_b(&secp)?,
                rec.amount_b,
                coin_of(&rec.chain_b)?,
                rec.funding_b_txid.clone(),
                rec.funding_b_vout,
            ),
        };
        let mut outpoint = OutPoint {
            txid: bitcoin::Txid::from_str(txid_o.as_deref().context("our leg is not funded")?)?,
            vout: vout_o.context("no funding vout")?,
        };
        let backend = self.backend(&chain)?;
        let spk = leg.script_pubkey(&secp)?;
        if backend.get_txout(&outpoint, &spk)?.is_none() {
            let (replacement, info) = backend
                .find_funding(&spk)?
                .context("no live funding to refund")?;
            ensure!(
                info.value_sat == amount,
                "replacement funding value mismatch"
            );
            outpoint = replacement; // refund-only; old adaptor signatures remain bound to old outpoint
        }
        // Least-advanced backend MTP for refund readiness (M6) — see refund().
        let mtp = backend.tip_median_time_min()?;
        ensure!(
            mtp >= u64::from(leg.locktime),
            "too early to refund: MTP {mtp} < T {}",
            leg.locktime
        );
        let refund_kp = v2_refund_key(&seed, &rec, coin)?.keypair(&secp);
        let dest = backend
            .params()
            .parse_address(&backend.wallet_new_address()?)?;
        // A1: initial spend priced at the value-capped claim target (refund is a
        // claim spend — bounded by the leg value, not the funding fee ceiling).
        let fee = spend_fee_sat(
            self.fee_bump.claim_feerate(
                backend.fee_rate_sat_per_vb()?,
                amount,
                crate::taproot::SCRIPTPATH_REFUND_VSIZE,
            ),
            crate::taproot::SCRIPTPATH_REFUND_VSIZE,
        );
        let tx =
            crate::taproot::build_refund_tx(&secp, &leg, outpoint, amount, dest, fee, &refund_kp)?;
        ensure!(
            self.drives(rec.derive_scope, rec.adopted),
            "cannot refund a followed swap"
        );
        let txid = tx.compute_txid();
        let hex = bitcoin::consensus::encode::serialize_hex(&tx);
        match rec.role {
            // The refund spends our own funded leg: Alice's is leg A, Bob's leg B.
            Role::Initiator => {
                rec.final_txid_a = Some(txid.to_string());
                rec.final_tx_a_hex = Some(hex);
            }
            Role::Participant => {
                rec.final_txid_b = Some(txid.to_string());
                rec.final_tx_b_hex = Some(hex);
            }
        }
        rec.state = AdaptorState::Refunded;
        self.store
            .meta_set(&format!("claim_pending:{}", rec.swap_id), "refund")?;
        self.store.put_adaptor(&rec)?;
        self.broadcast_swap_tx(rec.derive_scope, rec.adopted, &rec.swap_id, &backend, &tx)?;
        self.store
            .meta_del(&format!("claim_pending:{}", rec.swap_id))?;
        let _ = self.tombstone_swap(&rec.swap_id); // terminal: drop rescue snapshot (#54)
        Ok(rec)
    }

    /// Unattended auto-refund for a funded-but-unfinished v2 swap (spec §9.5):
    /// if OUR leg is funded and its single-key CLTV timelock has matured, sweep
    /// it back. Covers the case where funding was broadcast but the handshake
    /// then stalled before `Signed` — `adaptor_tick_one` otherwise ignores such
    /// records, leaving the leg locked until a human intervenes. No adaptor
    /// signature exists in that state, so neither leg can be cooperatively spent:
    /// the refund races nothing. Returns `None` when our leg was never funded
    /// (nothing to reclaim) or the timelock is not yet mature.
    fn adaptor_refund_if_due(&self, rec: &AdaptorSwapRecord) -> Result<Option<TickEvent>> {
        let (chain, txid_o, timelock) = match rec.role {
            Role::Initiator => (&rec.chain_a, &rec.funding_a_txid, rec.t1),
            Role::Participant => (&rec.chain_b, &rec.funding_b_txid, rec.t2),
        };
        if txid_o.is_none() {
            return Ok(None); // our leg was never funded — nothing to reclaim
        }
        let mtp = self.backend(chain)?.tip_median_time_min()?;
        if mtp < u64::from(timelock) {
            return Ok(None); // timelock not yet mature — keep waiting
        }
        // The participant's pointer may be a BUILT leg B that was never
        // two-phase-released (spec v2 §7) — a pre-Signed handshake that died
        // with the tx still in our wallet. There is no on-chain leg to refund
        // (the refund would error-loop on a nonexistent outpoint); once the
        // same maturity the refund would need has passed, release the built
        // tx's input reservation and go terminal. Same retry rule as the
        // §7.4 dead-end: terminal only once the release succeeds.
        if rec.role == Role::Participant && self.adaptor_leg_b_uncommitted(rec) {
            if !self.adaptor_cancel_built_leg_b(rec) {
                return Ok(None); // release failed (locked seed?) — retry next tick
            }
            let mut dead = rec.clone();
            dead.state = AdaptorState::Aborted;
            self.store.put_adaptor(&dead)?;
            let _ = self.tombstone_swap(&rec.swap_id); // terminal (#54)
            return Ok(Some(TickEvent {
                swap_id: rec.swap_id.clone(),
                action: "abort-unbroadcast".into(),
                detail: "handshake died with leg B built but never broadcast; \
                         reserved inputs released, aborted"
                    .into(),
            }));
        }
        // A spent own leg needs winner reconciliation, not another refund.
        // Accept exact-value replacement funding only for this refund path.
        let secp = bitcoin::secp256k1::Secp256k1::new();
        let p = self.adaptor_params(rec)?;
        let (leg, vout, amount) = match rec.role {
            Role::Initiator => (p.leg_a(&secp)?, rec.funding_a_vout, rec.amount_a),
            Role::Participant => (p.leg_b(&secp)?, rec.funding_b_vout, rec.amount_b),
        };
        let op = OutPoint {
            txid: bitcoin::Txid::from_str(txid_o.as_deref().context("no funding txid")?)?,
            vout: vout.context("no funding vout")?,
        };
        let backend = self.backend(chain)?;
        let spk = leg.script_pubkey(&secp)?;
        if backend.get_txout(&op, &spk)?.is_none()
            && backend
                .find_funding(&spk)?
                .is_none_or(|(_, info)| info.value_sat != amount)
        {
            self.request_reconcile(&rec.swap_id);
            return Ok(None);
        }
        let r = self.adaptor_refund(&rec.swap_id)?;
        Ok(Some(TickEvent {
            swap_id: rec.swap_id.clone(),
            action: "adaptor-refund".into(),
            detail: format!("stalled swap refunded; state {:?}", r.state),
        }))
    }

    /// Scheduler step for one v2 swap (called from [`Self::tick`]) — mirrors
    /// the v1 `tick_one` policy: redeem while safe, else refund after the
    /// timelock, and keep an unconfirmed spend moving (spec v2 §8, inheriting
    /// v1 §7.4). Unattended: the participant auto-claims leg A once `t` is on
    /// chain so a closed GUI never loses funds.
    ///
    /// Two reorg-safety / liveness mechanics, new in this step:
    /// - **Reveal depth gate.** The initiator does not publish `t` (redeem leg
    ///   B) until Bob's leg-B funding is `n_b` confirmations deep, so a shallow
    ///   funding cannot reorg out from under the reveal (spec v2 §8 / v1 §9.5).
    /// - **Keep the spend moving.** While a redeem/refund sits unconfirmed the
    ///   scheduler re-broadcasts it; the single-key CLTV refund RBF-bumps the fee
    ///   (deterministic re-sign), and the cooperative MuSig2 redeem — which can't
    ///   be RBF'd — is CPFP-bumped with a self-funded child (v2+; see
    ///   [`Self::adaptor_keep_moving`]).
    fn adaptor_tick_one(&self, rec: &AdaptorSwapRecord) -> Result<Option<TickEvent>> {
        let result = self.adaptor_tick_one_inner(rec);
        if let Err(error) = &result {
            if crate::chain::is_inputs_spent(error) {
                self.request_reconcile(&rec.swap_id);
                if self.reject_v2_claim(rec, error)? {
                    return Ok(None);
                }
            }
        }
        // A failed/stalled first reveal must not disarm our independent T1
        // refund. Reload: nursing may have finalized the reveal this tick.
        if rec.role == Role::Initiator && rec.state == AdaptorState::RedeemedB && !rec.settled {
            let latest = self.store.get_adaptor(&rec.swap_id)?;
            if latest.state == AdaptorState::RedeemedB && !latest.settled {
                if let Some(refund) = self.adaptor_refund_if_due(&latest)? {
                    return Ok(Some(refund));
                }
            }
        }
        result
    }

    fn adaptor_tick_one_inner(&self, rec: &AdaptorSwapRecord) -> Result<Option<TickEvent>> {
        if rec.settled {
            self.store
                .meta_del(&format!("claim_pending:{}", rec.swap_id))?;
            return Ok(None);
        }
        let pending_key = format!("claim_pending:{}", rec.swap_id);
        if self.store.meta_get(&pending_key)?.is_some() {
            let chain = if (rec.role == Role::Initiator) != (rec.state == AdaptorState::Refunded) {
                &rec.chain_b
            } else {
                &rec.chain_a
            };
            let pending_hex =
                if (rec.role == Role::Initiator) != (rec.state == AdaptorState::Refunded) {
                    &rec.final_tx_b_hex
                } else {
                    &rec.final_tx_a_hex
                };
            if let Some(tx_hex) = pending_hex {
                let tx: bitcoin::Transaction =
                    bitcoin::consensus::deserialize(&hex::decode(tx_hex)?)?;
                let backend = self.backend(chain)?;
                if backend
                    .tx_confirmations(&tx.compute_txid().to_string(), None)
                    .unwrap_or(0)
                    == 0
                {
                    let result = if rec.state == AdaptorState::Refunded {
                        self.broadcast_swap_tx(
                            rec.derive_scope,
                            rec.adopted,
                            &rec.swap_id,
                            &backend,
                            &tx,
                        )
                    } else {
                        self.broadcast_adaptor_claim(rec, &backend, &tx)
                    };
                    if let Err(ref e) = result {
                        if self.reject_v2_claim(rec, e)? {
                            return Ok(None);
                        }
                    }
                    if result.is_ok() {
                        self.store.meta_del(&pending_key)?;
                        return Ok(Some(TickEvent {
                            swap_id: rec.swap_id.clone(),
                            action: "claim-rebroadcast".into(),
                            detail: "resubmitted saved claim".into(),
                        }));
                    }
                    // Package rescue was already attempted; do not submit twice
                    // in this tick. Chain reconciliation still runs next pass.
                    self.request_reconcile(&rec.swap_id);
                    return Err(result.unwrap_err());
                } else {
                    self.store.meta_del(&pending_key)?;
                }
            }
        }
        if rec.settled {
            return Ok(None); // settlement buried — nothing left to watch
        }
        use AdaptorState::*;
        let ev = |action: &str, detail: String| {
            Ok(Some(TickEvent {
                swap_id: rec.swap_id.clone(),
                action: action.into(),
                detail,
            }))
        };
        // C8 (v2 twin of the v1 pre-funding timeout-abort): a handshake
        // stalled strictly BEFORE any funding can exist (`Signed` is where
        // funding starts, so it is excluded — a counterparty's funding may be
        // in flight there) past the timeout is aborted LOCALLY, with NO
        // envelope: the counterparty's own clock clears their side
        // (minimal-relay-traffic decision, 2026-07-03). Nothing is locked
        // on-chain, so this loses no money. The funding-pointer guard is
        // belt-and-braces; `created_at == 0` (pre-timestamp records) must
        // not be judged infinitely old.
        let window = pre_funding_timeout_secs();
        if matches!(rec.state, Created | Accepted)
            && rec.funding_a_txid.is_none()
            && rec.funding_b_txid.is_none()
            && self
                .store
                .meta_get(&format!("funding_tx:{}:a", rec.swap_id))?
                .is_none()
            && rec.created_at > 0
            && local_now().saturating_sub(rec.created_at) >= window
        {
            // Hard-P2 queue (v1 twin): an initiator whose leg-A funding is
            // waiting for its own change to confirm is NOT a stale
            // handshake — retry right here and keep waiting while the §7.4
            // window is open; any other failure falls through to the abort.
            if let Ok(Some(retried)) = self.adaptor_retry_funding(rec) {
                return Ok(Some(retried));
            }
            let mut dead = rec.clone();
            dead.state = Aborted;
            self.store.put_adaptor(&dead)?;
            let _ = self.tombstone_swap(&rec.swap_id); // terminal (#54)
            return ev(
                "abort-timeout",
                format!("no funding within {window}s; aborted"),
            );
        }
        // Signed: drive redeem/refund. RedeemedB/Completed/Refunded: keep the
        // broadcast spend moving until it confirms. Anything else is inert.
        //
        // rc6 #2 (closed 2026-09-10): v2 funding IS retried by the scheduler
        // (`adaptor_retry_funding`) — the record carries the counterparty
        // identity, and `adaptor_fund` is locate-first idempotent.
        if !matches!(rec.state, Signed | RedeemedB | Completed | Refunded) {
            // Our own leg not yet funded/built (a queued or failed funding
            // left an honest `Accepted`): retry it here — the relay drive
            // only fires once per message, the scheduler carries the wait.
            if let Some(retried) = self.adaptor_retry_funding(rec)? {
                return Ok(Some(retried));
            }
            // Not yet Signed (e.g. funded, then the handshake stalled). We can't
            // drive the redeem, but we MUST still auto-refund our own funded leg
            // once its timelock matures — unattended-recovery invariant (§9.5).
            return self.adaptor_refund_if_due(rec);
        }
        let secp = bitcoin::secp256k1::Secp256k1::new();
        let p = self.adaptor_params(rec)?;

        // Rescue / chain-watch rediscovery (#54): the v2 tick is otherwise
        // pointer-based (pointers arrive via `funding_ready` messages). A node
        // restored from its seed alone — snapshot taken at `Signed`, before any
        // funding — has NEITHER pointer, so without this it could not even refund
        // a leg it already funded (stranded funds). While `Signed`, rediscover any
        // missing pointer by its derived leg script before deriving `both_funded`.
        // Idempotent: `find_funding` matches script+amount and a missing output
        // just leaves the pointer `None`; once found it is persisted and skipped.
        let mut owned = rec.clone();
        if owned.state == Signed {
            if owned.funding_a_txid.is_none() {
                let spk_a = p.leg_a(&secp)?.script_pubkey(&secp)?;
                if let Some((op, info)) = self.backend(&owned.chain_a)?.find_funding(&spk_a)? {
                    if info.value_sat == owned.amount_a {
                        owned.funding_a_txid = Some(op.txid.to_string());
                        owned.funding_a_vout = Some(op.vout);
                        self.store.put_adaptor(&owned)?;
                    }
                }
            }
            if owned.funding_b_txid.is_none() {
                let spk_b = p.leg_b(&secp)?.script_pubkey(&secp)?;
                if let Some((op, info)) = self.backend(&owned.chain_b)?.find_funding(&spk_b)? {
                    if info.value_sat == owned.amount_b {
                        owned.funding_b_txid = Some(op.txid.to_string());
                        owned.funding_b_vout = Some(op.vout);
                        self.store.put_adaptor(&owned)?;
                    }
                }
            }
            // Historical rediscovery (docs/design/STATE_RECONSTRUCTION.md §5.1): the
            // live scan above cannot see a funding that is ALREADY SPENT — a
            // taken-over participant whose counterparty revealed while we were
            // down would never find leg B, so it could never extract `t` and
            // claim leg A. History classification recovers the pointer (and
            // its height, the spend-scan bound) whether the output is live or
            // spent; the existing claim/refund arms take it from there.
            if owned.funding_a_txid.is_none() || owned.funding_b_txid.is_none() {
                if let Some((class_a, class_b)) = self.classify_v2_legs(&owned) {
                    use crate::reconstruct::LegClass;
                    let mut dirty = false;
                    let mut adopt = |class: &LegClass,
                                     txid: &mut Option<String>,
                                     vout: &mut Option<u32>,
                                     height: &mut Option<u64>| {
                        if txid.is_some() {
                            return;
                        }
                        let (op, h) = match class {
                            LegClass::Funded {
                                outpoint, height, ..
                            } => (outpoint, *height),
                            LegClass::Spent(s) => (&s.outpoint, s.funding_height),
                            LegClass::Vanished {
                                outpoint,
                                funding_height,
                            } => (outpoint, *funding_height),
                            LegClass::Unfunded => return,
                        };
                        *txid = Some(op.txid.to_string());
                        *vout = Some(op.vout);
                        *height = (h > 0).then_some(h).or(*height);
                        dirty = true;
                    };
                    adopt(
                        &class_a,
                        &mut owned.funding_a_txid,
                        &mut owned.funding_a_vout,
                        &mut owned.funding_a_height,
                    );
                    adopt(
                        &class_b,
                        &mut owned.funding_b_txid,
                        &mut owned.funding_b_vout,
                        &mut owned.funding_b_height,
                    );
                    if dirty {
                        self.store.put_adaptor(&owned)?;
                    }
                }
            }
        }
        let rec = &owned;

        let both_funded = rec.funding_a_txid.is_some() && rec.funding_b_txid.is_some();
        let outpoint = |txid: &Option<String>, vout: Option<u32>| -> Result<OutPoint> {
            Ok(OutPoint {
                txid: bitcoin::Txid::from_str(txid.as_deref().context("leg not funded")?)?,
                vout: vout.context("no vout")?,
            })
        };

        // Post-broadcast states: nurse the unconfirmed spend to confirmation.
        match (rec.role, rec.state) {
            (Role::Initiator, RedeemedB) => {
                // Redeem-B deep enough → leg B is ours for good: advance the
                // documented RedeemedB → Completed terminal.
                return self.adaptor_keep_moving(
                    rec,
                    &rec.chain_b,
                    &rec.final_txid_b,
                    &rec.final_tx_b_hex,
                    rec.n_b,
                    false,
                    true,
                );
            }
            (Role::Participant, RedeemedB) => {
                // A DRIVEN participant never writes RedeemedB itself (its claim
                // goes Signed → Completed atomically in `adaptor_redeem`): this
                // state is inherited from a follower's chain-derived ratchet
                // via takeover (#211). Exit it exactly like the Signed claim
                // arm would: the counterparty's leg-B claim revealed `t`, so
                // claim leg A while it remains unspent, without a depth or clock gate,
                // and only to a payout wallet this machine controls.
                if rec.final_txid_a.is_none()
                    && rec.funding_a_txid.is_some()
                    && rec.funding_b_txid.is_some()
                    && self.v2_owns_redeem_payout(rec)?
                {
                    {
                        // Public-secret claims have no clock cutoff.
                        let op_a = outpoint(&rec.funding_a_txid, rec.funding_a_vout)?;
                        let spk_a = p.leg_a(&secp)?.script_pubkey(&secp)?;
                        if self
                            .backend(&rec.chain_a)?
                            .get_txout(&op_a, &spk_a)?
                            .is_some()
                        {
                            let r = self.adaptor_redeem(&rec.swap_id)?;
                            return ev(
                                "adaptor-redeem-a",
                                format!("extracted t; state {:?}", r.state),
                            );
                        }
                    }
                }
                self.request_reconcile(&rec.swap_id);
                return Ok(None);
            }
            (Role::Participant, Completed) => {
                return self.adaptor_keep_moving(
                    rec,
                    &rec.chain_a,
                    &rec.final_txid_a,
                    &rec.final_tx_a_hex,
                    rec.n_a,
                    false,
                    false,
                );
            }
            // A completed initiator record that never latched (written
            // before the settled latch existed, or booked by the chain
            // reconcile): retire its watch once the leg-B redeem is deep.
            (Role::Initiator, Completed) => {
                return self.adaptor_keep_moving(
                    rec,
                    &rec.chain_b,
                    &rec.final_txid_b,
                    &rec.final_tx_b_hex,
                    rec.n_b,
                    false,
                    false,
                );
            }
            (Role::Initiator, Refunded) => {
                return self.adaptor_keep_moving(
                    rec,
                    &rec.chain_a,
                    &rec.final_txid_a,
                    &rec.final_tx_a_hex,
                    1,
                    true,
                    false,
                );
            }
            (Role::Participant, Refunded) => {
                return self.adaptor_keep_moving(
                    rec,
                    &rec.chain_b,
                    &rec.final_txid_b,
                    &rec.final_tx_b_hex,
                    1,
                    true,
                    false,
                );
            }
            _ => {}
        }

        match rec.role {
            Role::Initiator => {
                // Nurse our own (leg-A) funding while unconfirmed — CPFP it up to
                // market if it went out under-priced.
                if rec.state == Signed {
                    if let Some(ev) = self.maybe_bump_funding_v2(rec, "a")? {
                        return Ok(Some(ev));
                    }
                }
                // Redeem leg B (reveal t) once Bob's leg-B funding is n_b deep
                // and we are still before T2. The depth gate is the reveal's
                // reorg safety: never publish t against a funding that can still
                // reorg away.
                //
                // Multi-machine payout gate: on a REFUND-ONLY takeover (leg-B
                // sweep is a wallet this machine doesn't control), never reveal t
                // — the leg-B proceeds would go to the dead machine's wallet, and
                // revealing t would hand the counterparty leg A for nothing.
                // Skip to the reclaim-leg-A-after-T1 branch below (refund pays an
                // address we own).
                if rec.state == Signed && both_funded && self.v2_owns_redeem_payout(rec)? {
                    let backend_b = self.backend(&rec.chain_b)?;
                    let net = rec.chain_b.network;
                    let (_, reveal_margin, _) = action_margins_for(&rec.chain_b);
                    let now = deadline_clock(net, local_now(), backend_b.tip_median_time()?);
                    if action_safe(now, reveal_margin, rec.t2) {
                        let op_b = outpoint(&rec.funding_b_txid, rec.funding_b_vout)?;
                        let spk_b = p.leg_b(&secp)?.script_pubkey(&secp)?;
                        match backend_b.get_txout(&op_b, &spk_b)? {
                            // §6.1 parity with v1: verify the located output is the
                            // leg-B P2TR we reconstructed AND pays exactly amount_b,
                            // AND is n_b deep — before revealing t. (The pre-signed
                            // key-path sighash already binds script+amount, so a
                            // mismatch is self-protecting, but check explicitly so a
                            // mis-funding aborts cleanly instead of looping — and so
                            // `t` is never revealed against a wrong output.)
                            Some(txout)
                                if txout.confirmations >= u64::from(rec.n_b.max(1))
                                    && txout.script_pubkey_hex == hex::encode(spk_b.as_bytes())
                                    && txout.value_sat == rec.amount_b =>
                            {
                                let r = self.adaptor_redeem(&rec.swap_id)?;
                                return ev(
                                    "adaptor-redeem-b",
                                    format!("revealed t; state {:?}", r.state),
                                );
                            }
                            Some(_) => return Ok(None), // shallow / wrong script or value — wait
                            None => {
                                // Not yet funded/visible — wait (T1 protects
                                // leg A). But a leg we ONCE saw confirmed
                                // (height recorded) that is now gone was
                                // spent — possibly a same-seed machine's
                                // reveal while we were down: re-arm the chain
                                // reconciliation (#201).
                                if rec.funding_b_height.is_some() {
                                    self.request_reconcile(&rec.swap_id);
                                }
                                return Ok(None);
                            }
                        }
                    }
                }
                // Else reclaim leg A after T1 if it is still unspent. Only while
                // Signed: once we've revealed t (RedeemedB/Completed) leg A is
                // the counterparty's to claim — v1 parity (it does not reclaim
                // after redeeming either).
                if rec.state == Signed && rec.funding_a_txid.is_some() {
                    let mtp_a = self.backend(&rec.chain_a)?.tip_median_time_min()?; // M6 refund readiness
                    if mtp_a >= u64::from(rec.t1) {
                        let op = outpoint(&rec.funding_a_txid, rec.funding_a_vout)?;
                        let spk = p.leg_a(&secp)?.script_pubkey(&secp)?;
                        if self.backend(&rec.chain_a)?.get_txout(&op, &spk)?.is_some()
                            || self
                                .backend(&rec.chain_a)?
                                .find_funding(&spk)?
                                .is_some_and(|(_, info)| info.value_sat == rec.amount_a)
                        {
                            let r = self.adaptor_refund(&rec.swap_id)?;
                            return ev("adaptor-refund-a", format!("state {:?}", r.state));
                        }
                        // Leg A gone past T1 while we still think we're
                        // Signed: someone spent it (our own pre-crash refund,
                        // a standby's, or the counterparty's post-reveal
                        // claim) — reconcile instead of idling forever (#201).
                        self.request_reconcile(&rec.swap_id);
                    }
                }
                Ok(None)
            }
            Role::Participant => {
                // Rescue self-heal (#54): a taker restored at `Signed` has no
                // pre-built leg B (it is built by `adaptor_fund`, after the Signed
                // snapshot). If rediscovery above found no leg-B output either, we
                // never funded — rebuild it now so the two-phase broadcast below can
                // proceed. Idempotent: `adaptor_build_leg_b` re-adopts a recorded
                // pointer or an existing on-chain output, never double-funds. Gated
                // on the §7.4 fund deadline so we don't reserve wallet inputs for a
                // leg we could no longer safely broadcast.
                if rec.state == Signed
                    && !rec.funding_b_broadcast
                    && rec.funding_b_tx_hex.is_none()
                    && rec.funding_b_txid.is_none()
                {
                    let net = rec.chain_b.network;
                    let (fund_margin, _, _) = action_margins_for(&rec.chain_b);
                    let fundable = match self.backend(&rec.chain_b)?.tip_median_time() {
                        Ok(mtp) => {
                            action_safe(deadline_clock(net, local_now(), mtp), fund_margin, rec.t2)
                        }
                        Err(_) => true, // clock hiccup: don't block a still-fundable swap
                    };
                    if fundable {
                        self.adaptor_build_leg_b(&rec.swap_id)?;
                        return ev("adaptor-build-b", "rebuilt leg B (rescue self-heal)".into());
                    }
                }
                // CRITICAL two-phase broadcast (spec v2 §7): once the swap is
                // `Signed` (we hold a verified σ_A) AND leg A is verified on-chain
                // n_a-deep, broadcast our pre-built leg B. Until BOTH hold, leg B
                // stays unbroadcast — the taker never commits leg B before it is
                // certain it can claim leg A.
                if rec.state == Signed && !rec.funding_b_broadcast {
                    if let Some(hex) = rec.funding_b_tx_hex.as_deref() {
                        // §7.4 fund deadline (mirrors the manual `adaptor_fund`
                        // gate): never broadcast leg B within `fund_margin` of T2.
                        // This is the load-bearing gate for a RESCUED taker — a
                        // Signed snapshot re-adopted long after negotiation must
                        // NOT auto-commit leg B into a window too tight for Alice
                        // to redeem: leg B was never broadcast, so skipping costs
                        // nothing (Alice refunds leg A), while funding late risks
                        // Bob's funds. Conservative: an unreadable clock does not
                        // gate (a transient node hiccup must not strand a swap).
                        let net = rec.chain_b.network;
                        let (fund_margin, _, _) = action_margins_for(&rec.chain_b);
                        if let Ok(mtp) = self.backend(&rec.chain_b)?.tip_median_time() {
                            let now = deadline_clock(net, local_now(), mtp);
                            if !action_safe(now, fund_margin, rec.t2) {
                                // Too late to fund leg B safely — and the clock
                                // only moves forward, so it stays too late: this
                                // swap can never proceed. Instead of idling here
                                // forever with the built funding's inputs
                                // reserved, release them and go terminal. Guarded
                                // on the tx being provably off-network (a leg B
                                // broadcast by a pre-rescue incarnation must keep
                                // driving the claim path instead).
                                // Terminal only once the release succeeds — a
                                // failed release (locked seed on a nodeless
                                // coin) retries next tick; the record must not
                                // go terminal with inputs still reserved.
                                if self.adaptor_leg_b_uncommitted(rec)
                                    && self.adaptor_cancel_built_leg_b(rec)
                                {
                                    let mut dead = rec.clone();
                                    dead.state = Aborted;
                                    self.store.put_adaptor(&dead)?;
                                    let _ = self.tombstone_swap(&rec.swap_id); // terminal (#54)
                                    return ev(
                                        "abort-fund-deadline",
                                        "past the leg-B fund deadline (§7.4) with leg B \
                                         unbroadcast; reserved inputs released, aborted"
                                            .into(),
                                    );
                                }
                                return Ok(None);
                            }
                        }
                        if !self.adaptor_leg_a_confirmed(rec)? {
                            return Ok(None); // wait for leg A before committing leg B
                        }
                        ensure!(
                            rec.sweep_a.is_some()
                                && rec.sweep_b.is_some()
                                && self.v2_owns_redeem_payout(rec)?,
                            "claim payout wallet unavailable; refusing leg B"
                        );
                        let tx: bitcoin::Transaction =
                            bitcoin::consensus::encode::deserialize(&hex::decode(hex)?)
                                .context("corrupt funding_b_tx_hex")?;
                        let txid = self.broadcast_swap_tx(
                            rec.derive_scope,
                            rec.adopted,
                            &rec.swap_id,
                            &self.backend(&rec.chain_b)?,
                            &tx,
                        )?;
                        let mut updated = rec.clone();
                        updated.funding_b_broadcast = true;
                        self.store.put_adaptor(&updated)?;
                        return Ok(Some(TickEvent {
                            swap_id: rec.swap_id.clone(),
                            action: "adaptor-fund-b".into(),
                            detail: format!("broadcast leg B {txid} (σ_A held, leg A confirmed)"),
                        }));
                    }
                }
                // Nurse our own (leg-B) funding while unconfirmed.
                if rec.state == Signed {
                    if let Some(ev) = self.maybe_bump_funding_v2(rec, "b")? {
                        return Ok(Some(ev));
                    }
                }
                // Claim leg A as soon as Alice's leg-B redeem reveals t. No
                // depth gate: once t is on chain it is valid even if that spend
                // later reorgs. Keep trying even after T1 while leg A is unspent.
                //
                // Multi-machine payout gate: on a REFUND-ONLY takeover (leg-A
                // sweep is a wallet this machine doesn't control), don't redeem
                // leg A to the dead machine's wallet — ride to the reclaim-leg-B-
                // after-T2 branch below (refund pays an address we own). If the
                // counterparty already spent leg B, this leg simply waits until
                // the owning wallet is attached (never pays a wallet we can't use).
                if rec.state == Signed && both_funded && self.v2_owns_redeem_payout(rec)? {
                    {
                        // Public-secret claims have no clock cutoff.
                        let op_b = outpoint(&rec.funding_b_txid, rec.funding_b_vout)?;
                        let spk_b = p.leg_b(&secp)?.script_pubkey(&secp)?;
                        let backend_b = self.backend(&rec.chain_b)?;
                        let from_b = self.funding_scan_from_height(
                            &backend_b,
                            rec.funding_b_txid.as_deref().context("no leg-B funding")?,
                            &spk_b,
                            rec.funding_b_height,
                            rec.created_at,
                        )?;
                        if backend_b
                            .find_spend_witness(&op_b, &spk_b, from_b)?
                            .is_some()
                        {
                            let r = self.adaptor_redeem(&rec.swap_id)?;
                            return ev(
                                "adaptor-redeem-a",
                                format!("extracted t; state {:?}", r.state),
                            );
                        }
                    }
                }
                // Else reclaim leg B after T2 if still unspent (only while Signed,
                // i.e. before we've claimed leg A).
                if rec.state == Signed && rec.funding_b_txid.is_some() {
                    let mtp_b = self.backend(&rec.chain_b)?.tip_median_time_min()?; // M6 refund readiness
                    if mtp_b >= u64::from(rec.t2) {
                        let op_b = outpoint(&rec.funding_b_txid, rec.funding_b_vout)?;
                        let spk_b = p.leg_b(&secp)?.script_pubkey(&secp)?;
                        if self
                            .backend(&rec.chain_b)?
                            .get_txout(&op_b, &spk_b)?
                            .is_some()
                            || self
                                .backend(&rec.chain_b)?
                                .find_funding(&spk_b)?
                                .is_some_and(|(_, info)| info.value_sat == rec.amount_b)
                        {
                            let r = self.adaptor_refund(&rec.swap_id)?;
                            return ev("adaptor-refund-b", format!("state {:?}", r.state));
                        }
                        // Leg B gone past T2 while we still think we're
                        // Signed: spent by someone (our own pre-crash refund,
                        // a standby's settlement, or the maker's reveal) —
                        // reconcile instead of idling forever (#201).
                        self.request_reconcile(&rec.swap_id);
                    }
                }
                Ok(None)
            }
        }
    }

    /// Keep an already-broadcast v2 spend moving until it is `target_confs`
    /// deep (spec v2 §8, inheriting v1 §7.4 "MUST fee-bump aggressively"):
    ///
    /// - Confirmed to depth → done, nothing to do.
    /// - A **refund** (`is_refund`) is RBF-bumped: rebuilt at ~50% higher fee
    ///   and re-signed with the deterministic single-key refund key — safe by
    ///   construction (no MuSig2, deterministic nonce). Falls back to a plain
    ///   rebroadcast once a higher fee would dust the output.
    /// - A cooperative **redeem** can't be RBF'd (its fee is sealed into the
    ///   pre-signed adaptor signature), so it is re-anchored in the mempool and
    ///   **CPFP-bumped** with a self-funded child spending its own sweep output
    ///   ([`Self::adaptor_cpfp_bump`], v2+). Unilateral, byte-identical redeem,
    ///   no protocol change; see spec/protocol-v2.md.
    fn adaptor_keep_moving(
        &self,
        rec: &AdaptorSwapRecord,
        chain: &ChainRef,
        final_txid: &Option<String>,
        final_tx_hex: &Option<String>,
        target_confs: u32,
        is_refund: bool,
        complete_on_depth: bool,
    ) -> Result<Option<TickEvent>> {
        let (Some(txid), Some(tx_hex)) = (final_txid.as_deref(), final_tx_hex.as_deref()) else {
            return Ok(None); // record predates tx-hex persistence — nothing to nurse
        };
        let backend = self.backend(chain)?;
        let tx: bitcoin::Transaction =
            bitcoin::consensus::encode::deserialize(&hex::decode(tx_hex)?)
                .context("corrupt final_tx_hex")?;
        let spk = tx
            .output
            .first()
            .context("settlement has no output")?
            .script_pubkey
            .clone();
        // Finality gate (#101): MIN over a responder quorum, never the
        // display max — a single lying view must not stop this nurse or
        // fake a Completed.
        let confs = backend.tx_confirmations_min(txid, Some(&spk))?;
        if confs >= u64::from(target_confs.max(1)) {
            // Confirmed deep enough — the spend is final.
            let mut updated = rec.clone();
            let completing = complete_on_depth && rec.state != AdaptorState::Completed;
            if completing {
                updated.state = AdaptorState::Completed;
            }
            // Settled latch (v2 twin of `latch_settled_v1`): at the leg's own
            // depth policy the record retires its chain watch for good.
            let leg_depth = if chain.coin_id == rec.chain_a.coin_id {
                rec.n_a
            } else {
                rec.n_b
            };
            let settling = !rec.settled && confs >= u64::from(leg_depth.max(1));
            if settling {
                updated.settled = true;
            }
            if completing || settling {
                self.store.put_adaptor(&updated)?;
            }
            if completing {
                let _ = self.tombstone_swap(&rec.swap_id); // terminal (#54)
                return Ok(Some(TickEvent {
                    swap_id: rec.swap_id.clone(),
                    action: "adaptor-completed".into(),
                    detail: txid.to_string(),
                }));
            }
            if settling {
                return Ok(Some(Self::settled_event(&rec.swap_id, txid, confs)));
            }
            return Ok(None);
        }
        // Mined but shallow: a confirmed spend can't be RBF'd or usefully
        // CPFP-accelerated — just wait for depth (no per-tick churn).
        if confs >= 1 {
            return Ok(None);
        }
        // Deadline-aware CPFP target (#48): initiator leg-B redeem confirms by T2;
        // participant leg-A redeem by T1 − redeem-a margin. Escalate as it nears.
        // Computed BEFORE the cadence guard: the final band escalates cadence too.
        let remaining = if is_refund {
            None
        } else {
            let deadline = if chain.coin_id == rec.chain_b.coin_id {
                u64::from(rec.t2)
            } else {
                u64::from(rec.t1).saturating_sub(action_margins_for(chain).2)
            };
            let now = deadline_clock(chain.network, local_now(), backend.tip_median_time()?);
            Some(deadline.saturating_sub(now))
        };
        // Step 0: act at most once per block — EXCEPT a redeem inside the final
        // escalation band, which re-arms every tick (REDEEM_FINAL_BAND_SECS: a
        // fee run-up or the 2→1 band flip mid-interval must not wait a block).
        let tip_height = backend.tip_height()?;
        if tip_height == rec.last_action_height
            && remaining.is_none_or(|r| r > REDEEM_FINAL_BAND_SECS)
        {
            return Ok(None);
        }
        if is_refund {
            return self.adaptor_bump_refund(rec, &backend, tx_hex, tip_height);
        }
        // Cooperative redeem: its committed fee can't be RBF'd (it's baked into
        // the pre-signed adaptor signature), so re-anchor the parent only if it
        // was evicted, and CPFP-bump it toward market with a self-funded child
        // spending its own wallet-owned sweep output (v2+). Unilateral — the
        // signed redeem stays byte-identical, no fresh MuSig2 round. In steady
        // state an unchanged market makes the child a no-op (CPFP returns None)
        // or a self-rejecting same-fee replacement.
        let parent_txid = tx.compute_txid().to_string();
        if !backend.is_in_mempool(&parent_txid)? {
            self.broadcast_adaptor_claim(rec, &backend, &tx)?;
        }
        let amount = if chain.coin_id == rec.chain_b.coin_id {
            rec.amount_b
        } else {
            rec.amount_a
        };
        let (conf_target, conservative) = redeem_conf_target(
            remaining.expect("refunds returned above"),
            backend.funding_conf_target(),
        );
        match self.adaptor_cpfp_bump(&backend, &tx, amount, conf_target, conservative, false) {
            Ok(Some(child)) => {
                let mut updated = rec.clone();
                updated.last_action_height = tip_height;
                self.store.put_adaptor(&updated)?;
                Ok(Some(TickEvent {
                    swap_id: rec.swap_id.clone(),
                    action: "adaptor-cpfp".into(),
                    detail: format!("{parent_txid} (redeem) bumped by child {child}"),
                }))
            }
            // No bump warranted (parent already pays the target / output too
            // small) — silent until the next block or a market rise.
            Ok(None) => Ok(None),
            // CPFP unavailable (e.g. redeem not swept to a wallet address). The
            // parent is re-anchored if it was evicted; surface without failing.
            Err(e) => Ok(Some(TickEvent {
                swap_id: rec.swap_id.clone(),
                action: "adaptor-rebroadcast".into(),
                detail: format!("{parent_txid} (CPFP unavailable: {e:#})"),
            })),
        }
    }

    /// CPFP-bump a stuck cooperative redeem (v2+): broadcast a self-funded child
    /// spending the redeem's own (wallet-owned sweep) output at a fee that lifts
    /// the package to the live feerate. Unilateral — the claimer owns the sweep
    /// output, so the signed redeem is untouched and the counterparty is not
    /// involved. The child RBF-signals, so a later tick at a higher feerate
    /// replaces it (escalation). `None` when no bump is warranted (parent already
    /// pays the target, or the output is too small to fund a child).
    fn adaptor_cpfp_bump(
        &self,
        backend: &MultiBackend,
        parent: &bitcoin::Transaction,
        amount: u64,
        conf_target: u16,
        conservative: bool,
        rejected_parent: bool,
    ) -> Result<Option<bitcoin::Txid>> {
        let parent_out = parent.output.first().context("CPFP parent has no output")?;
        let parent_value = parent_out.value.to_sat();
        let parent_fee = amount.saturating_sub(parent_value);
        // Redeem CPFP is a claim spend: chase market bounded by the value at risk
        // (the leg amount), NOT the funding fee ceiling — near the redeem deadline
        // a spike above 500 sat/vB must still be payable (spec v2 §8). The market
        // estimate is deadline-aware (#48): `(conf_target, conservative)` escalate
        // as the redeem timelock nears, computed by the caller. The CPFP child is
        // funded out of the sweep output, so the package fee is also implicitly
        // hard-capped by `parent_value` (the dust check below).
        // sat/kvB (native estimator resolution). A CPFP child is not a BIP125
        // replacement, so no incremental-relay floor applies.
        let mut target_kvb = self.fee_bump.claim_feerate_kvb(
            backend.fee_rate_for_kvb(conf_target, conservative)?,
            amount,
            crate::taproot::KEYPATH_REDEEM_VSIZE,
        );
        if rejected_parent {
            // A stale estimator must not suppress rescue of a rejected parent.
            let parent_rate = parent_fee
                .saturating_mul(1000)
                .div_ceil(parent.vsize() as u64);
            target_kvb = target_kvb
                .max(backend.mempool_min_feerate_kvb()?)
                .max(parent_rate.saturating_add(1000));
        }
        let Some(child_fee) =
            cpfp_child_fee_kvb(parent_fee, crate::taproot::KEYPATH_REDEEM_VSIZE, target_kvb)
        else {
            return Ok(None); // parent already clears the target unaided
        };
        // CPFP budget is the sweep output value. If the child can't be funded to
        // the desired target, surface it — a silent under-bump near a deadline
        // otherwise reads as "we did everything" (#48 open question).
        let target_vb = target_kvb as f64 / 1000.0;
        let Some(child_value) = parent_value.checked_sub(child_fee) else {
            eprintln!(
                "warning: v2 redeem CPFP budget-limited (parent {}): sweep output {parent_value} sat \
                 cannot fund a child to reach {target_vb:.3} sat/vB (need {child_fee} sat)",
                parent.compute_txid()
            );
            return Ok(None); // output can't cover the child fee
        };
        // Conservative 546 (not per-script dust) is fine here: this only skips a
        // fee-bump CHILD that would be near-dust — it never strands funds (the
        // parent stands on its own), unlike the spend/claim guards above.
        if child_value <= DUST_LIMIT_SAT {
            eprintln!(
                "warning: v2 redeem CPFP budget-limited (parent {}): child would be dust at \
                 {target_vb:.3} sat/vB (sweep output {parent_value} sat)",
                parent.compute_txid()
            );
            return Ok(None);
        }
        let dest = backend
            .params()
            .parse_address(&backend.wallet_new_address()?)?;
        let child = bitcoin::Transaction {
            version: bitcoin::transaction::Version::TWO,
            lock_time: bitcoin::absolute::LockTime::ZERO,
            input: vec![bitcoin::TxIn {
                previous_output: OutPoint {
                    txid: parent.compute_txid(),
                    vout: 0,
                },
                script_sig: bitcoin::ScriptBuf::new(),
                sequence: bitcoin::Sequence::from_consensus(HTLC_SPEND_SEQUENCE),
                witness: bitcoin::Witness::default(),
            }],
            output: vec![bitcoin::TxOut {
                value: bitcoin::Amount::from_sat(child_value),
                script_pubkey: dest,
            }],
        };
        let txid =
            backend.wallet_sign_package(parent, &child, parent_value, &parent_out.script_pubkey)?;
        Ok(Some(txid))
    }

    /// v2 funding nurse: CPFP-bump our own unconfirmed funding (`leg` = "a"/"b")
    /// by spending its **change** output, leaving the funding outpoint UNCHANGED.
    /// RBF is forbidden here — the outpoint feeds the 2-of-2 MuSig2 adaptor sigs
    /// already exchanged with the counterparty, so changing the txid would
    /// invalidate them (re-doing the MuSig2 round needs the counterparty). Mirrors
    /// the redeem-side [`Self::adaptor_cpfp_bump`]. Liveness only: no change output
    /// (exact-UTXO funding) → can't CPFP → stall → refund. Returns an event only
    /// when it acts; no record change (the funding outpoint and refund stay valid).
    fn maybe_bump_funding_v2(
        &self,
        rec: &AdaptorSwapRecord,
        leg: &str,
    ) -> Result<Option<TickEvent>> {
        let secp = bitcoin::secp256k1::Secp256k1::new();
        let p = self.adaptor_params(rec)?;
        let (chain, leg_obj, txid, vout) = match leg {
            "a" => (
                &rec.chain_a,
                p.leg_a(&secp)?,
                rec.funding_a_txid.as_deref(),
                rec.funding_a_vout,
            ),
            _ => (
                &rec.chain_b,
                p.leg_b(&secp)?,
                rec.funding_b_txid.as_deref(),
                rec.funding_b_vout,
            ),
        };
        let (Some(txid), Some(_vout)) = (txid, vout) else {
            return Ok(None); // our leg not funded yet
        };
        let leg_spk = leg_obj.script_pubkey(&secp)?;
        let backend = self.backend(chain)?;
        let outpoint = OutPoint {
            txid: bitcoin::Txid::from_str(txid)?,
            vout: _vout,
        };
        // Only nurse while the funding is unconfirmed.
        match backend.get_txout(&outpoint, &leg_spk)? {
            Some(txout) if txout.confirmations == 0 => {}
            _ => return Ok(None),
        }
        // Deadline gate against this leg's OWN refund timelock (leg A → T1, leg B
        // → T2) with the fund margin; past it, let it stall → refund.
        let deadline = if leg == "a" { rec.t1 } else { rec.t2 };
        let net = chain.network;
        let (fund_margin, _, _) = action_margins_for(chain);
        let now = deadline_clock(net, local_now(), backend.tip_median_time()?);
        if !action_safe(now, fund_margin, deadline) {
            return Ok(None);
        }
        // The funding's change output is the CPFP budget. No change output
        // (exact-UTXO funding) → can't CPFP → stall → refund (acceptable).
        let Some((change_vout, change_value, change_spk)) =
            backend.wallet_change_output(txid, &leg_spk)?
        else {
            return Ok(None);
        };
        // If a CPFP child already spends this change output (it's spent in the
        // mempool), we have bumped this funding once already — don't churn a fresh
        // child (burning a new address + a guaranteed RBF-reject) every tick. One
        // CPFP to current market is the liveness win; a further spike past it stalls
        // → refund. If that child is later evicted, the change becomes spendable
        // again and the next tick re-bumps.
        let change_outpoint = OutPoint {
            txid: bitcoin::Txid::from_str(txid)?,
            vout: change_vout,
        };
        if backend.get_txout(&change_outpoint, &change_spk)?.is_none() {
            return Ok(None);
        }
        // sat/kvB throughout (native estimator resolution): a CPFP child needs no
        // BIP125 increment (it doesn't replace the parent), so unlike the v1 RBF
        // funding nurse there is no Rule-4 floor here — just chase market, bounded
        // by the ceiling and the funds-gate reservation.
        let (parent_fee, parent_vsize) = backend.wallet_tx_fee_vsize(txid)?;
        let old_feerate_kvb = parent_fee.saturating_mul(1000) / parent_vsize.max(1);
        let market_kvb = backend.fee_rate_for_kvb(backend.funding_conf_target(), false)?;
        let target_kvb = market_kvb
            .min(self.fee_bump.max_feerate_sat_vb.saturating_mul(1000))
            .min(
                self.fee_bump
                    .funding
                    .reservation_mult
                    .saturating_mul(old_feerate_kvb),
            );
        if target_kvb <= old_feerate_kvb {
            return Ok(None);
        }
        let Some(child_fee) = cpfp_child_fee_kvb(parent_fee, parent_vsize, target_kvb) else {
            return Ok(None); // parent already clears the target
        };
        let Some(child_value) = change_value.checked_sub(child_fee) else {
            return Ok(None); // change can't cover the child fee
        };
        // Conservative 546 (not per-script dust) is fine here: skipping a
        // near-dust fee-bump child never strands funds (parent stands alone).
        if child_value <= DUST_LIMIT_SAT {
            return Ok(None);
        }
        // A child spending the funding's change output → a fresh wallet address.
        let dest = backend
            .params()
            .parse_address(&backend.wallet_new_address()?)?;
        let child = bitcoin::Transaction {
            version: bitcoin::transaction::Version::TWO,
            lock_time: bitcoin::absolute::LockTime::ZERO,
            input: vec![bitcoin::TxIn {
                previous_output: OutPoint {
                    txid: bitcoin::Txid::from_str(txid)?,
                    vout: change_vout,
                },
                script_sig: bitcoin::ScriptBuf::new(),
                sequence: bitcoin::Sequence::from_consensus(HTLC_SPEND_SEQUENCE),
                witness: bitcoin::Witness::default(),
            }],
            output: vec![bitcoin::TxOut {
                value: bitcoin::Amount::from_sat(child_value),
                script_pubkey: dest,
            }],
        };
        // A recoverable signing/broadcast failure is a graceful no-op (liveness).
        let child_txid = match backend.wallet_sign_send(&child, change_value, &change_spk) {
            Ok(t) => t,
            Err(e) => {
                return Ok(Some(TickEvent {
                    swap_id: rec.swap_id.clone(),
                    action: "funding-cpfp-skipped".into(),
                    detail: format!("leg {leg}: {e:#}"),
                }));
            }
        };
        Ok(Some(TickEvent {
            swap_id: rec.swap_id.clone(),
            action: "funding-cpfp-bump".into(),
            detail: format!(
                "leg {leg}: {child_txid} (package -> {:.3} sat/vB)",
                target_kvb as f64 / 1000.0
            ),
        }))
    }

    /// RBF-replace an unconfirmed single-key CLTV refund at an escalated fee
    /// (spec v2 §8 / v1 §7.4). Reuses the original sweep destination and
    /// re-signs with the deterministic refund key. Mirrors v1's [`Self::maybe_bump`]:
    /// ~50% escalation, falling back to a rebroadcast once a higher fee would
    /// push the output under the dust limit.
    fn adaptor_bump_refund(
        &self,
        rec: &AdaptorSwapRecord,
        backend: &MultiBackend,
        old_tx_hex: &str,
        tip_height: u64,
    ) -> Result<Option<TickEvent>> {
        let old_tx: bitcoin::Transaction =
            bitcoin::consensus::encode::deserialize(&hex::decode(old_tx_hex)?)
                .context("corrupt refund tx hex")?;
        let old_txid = old_tx.compute_txid().to_string();
        let secp = bitcoin::secp256k1::Secp256k1::new();
        let seed = self.store.seed()?;
        let p = self.adaptor_params(rec)?;
        // Our refunded leg: Alice's is leg A, Bob's leg B.
        let (chain, leg, amount) = match rec.role {
            Role::Initiator => (&rec.chain_a, p.leg_a(&secp)?, rec.amount_a),
            Role::Participant => (&rec.chain_b, p.leg_b(&secp)?, rec.amount_b),
        };
        let destination = old_tx
            .output
            .first()
            .context("settlement has no output")?
            .script_pubkey
            .clone();
        let old_fee = amount.saturating_sub(
            old_tx
                .output
                .first()
                .context("settlement has no output")?
                .value
                .to_sat(),
        );
        let old_feerate_kvb = old_fee.saturating_mul(1000) / REFUND_TX_VSIZE.max(1);
        // The v2 refund is a single-key RBF spend — same unified strategy as the
        // v1 redeem/refund (was a market-blind escalate()): market-tracking,
        // value-capped target, bump only when it clears BIP125 Rule 4, else
        // re-anchor the same tx only if it was evicted. All sat/kvB (native
        // estimator resolution).
        let market_kvb = backend.fee_rate_for_kvb(6, false)?;
        let target_kvb = self
            .fee_bump
            .claim_feerate_kvb(market_kvb, amount, REFUND_TX_VSIZE);
        let incr_kvb = backend.incremental_relay_feerate_kvb()?;
        // BIP125 Rule 4 also constrains the ABSOLUTE fee: the replacement must
        // pay at least `incr * vsize` MORE than the tx it evicts, else the node
        // rejects the RBF (-26). Compute both fees in sat (kvB × vsize, rounded
        // up) and floor new_fee to old_fee + incr·vsize. The gate below only asks
        // whether the market rose above what we pay (mirrors `maybe_bump`); the
        // increment lives in the absolute floor, not the gate.
        let new_fee = target_kvb
            .saturating_mul(REFUND_TX_VSIZE)
            .div_ceil(1000)
            .max(old_fee.saturating_add(incr_kvb.saturating_mul(REFUND_TX_VSIZE).div_ceil(1000)));
        // Core-accurate dust for the real sweep output type (P2WPKH → 294), not
        // the conservative 546 — else a small-value bump is refused when the
        // network would still relay it.
        let dustless = amount > new_fee + crate::swap::dust_threshold(&destination);
        if target_kvb <= old_feerate_kvb || !dustless {
            if backend.is_in_mempool(&old_txid)? {
                return Ok(None);
            }
            let txid = self.broadcast_swap_tx(
                rec.derive_scope,
                rec.adopted,
                &rec.swap_id,
                backend,
                &old_tx,
            )?;
            return Ok(Some(TickEvent {
                swap_id: rec.swap_id.clone(),
                action: "adaptor-rebroadcast".into(),
                detail: txid.to_string(),
            }));
        }
        let refund_script = leg.refund_script();
        let outpoint = old_tx
            .input
            .iter()
            .find(|input| {
                let witness: Vec<_> = input.witness.iter().collect();
                witness.len() >= 2 && witness[witness.len() - 2] == refund_script.as_bytes()
            })
            .context("settlement has no matching refund input")?
            .previous_output;
        let refund_kp = v2_refund_key(&seed, rec, coin_of(chain)?)?.keypair(&secp);
        let new_tx = crate::taproot::build_refund_tx(
            &secp,
            &leg,
            outpoint,
            amount,
            destination,
            new_fee,
            &refund_kp,
        )?;
        let txid = self.broadcast_swap_tx(
            rec.derive_scope,
            rec.adopted,
            &rec.swap_id,
            backend,
            &new_tx,
        )?;
        let hex = bitcoin::consensus::encode::serialize_hex(&new_tx);
        let mut updated = rec.clone();
        match updated.role {
            Role::Initiator => {
                updated.final_txid_a = Some(txid.to_string());
                updated.final_tx_a_hex = Some(hex);
            }
            Role::Participant => {
                updated.final_txid_b = Some(txid.to_string());
                updated.final_tx_b_hex = Some(hex);
            }
        }
        updated.last_action_height = tip_height;
        self.store.put_adaptor(&updated)?;
        Ok(Some(TickEvent {
            swap_id: rec.swap_id.clone(),
            action: "adaptor-fee-bump".into(),
            detail: format!(
                "{txid} (refund fee {old_fee} -> {new_fee} sat, {:.3} -> {:.3} sat/vB)",
                old_feerate_kvb as f64 / 1000.0,
                target_kvb as f64 / 1000.0
            ),
        }))
    }

    /// Verify + apply a counterparty message (accept/funded/redeemed/abort).
    pub fn recv(&self, envelope: &Envelope) -> Result<SwapRecord> {
        messages::verify(envelope)?;
        let mut rec = self.store.get(&envelope.swap_id)?;
        match &rec.counterparty_identity {
            None => rec.counterparty_identity = Some(envelope.from.clone()),
            Some(pinned) => ensure!(
                *pinned == envelope.from,
                "message signed by {} but counterparty pinned as {pinned} (spec §8.2)",
                envelope.from
            ),
        }

        match envelope.msg_type.as_str() {
            "accept" => {
                ensure_permanent!(
                    rec.role == Role::Initiator,
                    "only the initiator receives accept"
                );
                // A duplicate `accept` (at-least-once redelivery) lands here in a
                // non-Created state; it's deterministic, so tag it permanent — the
                // first accept already advanced + auto-funded, and without this the
                // dup head-of-line-blocks the shared mailbox for MAX_ATTEMPTS passes.
                ensure_permanent!(
                    rec.state == State::Created,
                    "accept in state {:?}",
                    rec.state
                );
                let body: AcceptBody = serde_json::from_value(envelope.body.clone())
                    .context("malformed accept body")?;
                ensure!(
                    body.wire == crate::WIRE_V1,
                    "peer speaks pact-htlc-v1 wire v{}, this build speaks v{} — both sides must run compatible releases",
                    body.wire,
                    crate::WIRE_V1
                );
                parse_pubkey(&body.bob_redeem_pubkey_a, "bob redeem A")?;
                parse_pubkey(&body.bob_refund_pubkey_b, "bob refund B")?;
                // The taker's advisory depths (wire v2): display only, but an
                // out-of-band value is a foreseeable liveness stall — refuse.
                ensure_confs_in_bounds(&rec.chain_a, body.n_a, "advisory N_A")?;
                ensure_confs_in_bounds(&rec.chain_b, body.n_b, "advisory N_B")?;
                rec.their_n_a = Some(body.n_a);
                rec.their_n_b = Some(body.n_b);
                rec.bob_redeem_pubkey_a = Some(body.bob_redeem_pubkey_a);
                rec.bob_refund_pubkey_b = Some(body.bob_refund_pubkey_b);
                rec.state = State::Accepted;
                // Both HTLCs must now be constructible.
                self.ensure_legs_constructible(&rec)?;
            }
            "funded" => {
                // The `funded` message is a pointer HINT now, not the sole
                // authority. We record where the counterparty's HTLC funding is
                // (so tick() can skip the address scan) and advance synchronously
                // *iff* the output is already visible, verifies, and is confirmed
                // — the low-latency happy path. A not-yet-confirmed or missing
                // funding is NOT an error here, so it no longer exhausts relay
                // retries and drops the message; tick() (chain-watched) advances
                // it later, and also rediscovers the funding by its derivable
                // script if this message is ever lost.
                let body: FundedBody = serde_json::from_value(envelope.body.clone())
                    .context("malformed funded body")?;
                // A swap with an account leg: the note never advances it (its
                // own driver does, on the chain's word), see the fn.
                #[cfg(feature = "account-coins")]
                if crate::account::record_has_account_leg(&rec) {
                    self.note_mixed_funded(&mut rec, &body)?;
                    self.store.put(&rec)?;
                    return Ok(rec);
                }
                // Monotonic replay guard (#176/#181): at-least-once relay delivery
                // re-wraps an un-ACKed `funded` under a FRESH gift-wrap id that
                // event-id dedup cannot collapse, so the SAME message can arrive
                // twice (immediately, or a resend window later). It is a
                // non-authoritative pointer HINT — tick() is the real chain-watched
                // advancer — so a re-delivery that finds this leg already funded
                // must be a no-op and NEVER regress the record. A FundedB -> FundedA
                // drop would re-arm the participant's auto-fund arm (should_fund
                // matches (Participant, FundedA)) and, with the first funding
                // briefly mempool-evicted, double-fund leg B. The pointer was
                // already persisted on first delivery, so nothing is lost by
                // skipping the whole block here.
                let leg_already_funded = match body.chain.as_str() {
                    "a" => !matches!(rec.state, State::Created | State::Accepted),
                    "b" => !matches!(rec.state, State::Created | State::Accepted | State::FundedA),
                    // Deterministic junk — permanent so it advances the mailbox
                    // cursor instead of head-of-line-blocking every other swap.
                    other => {
                        return Err(permanent_err(anyhow::anyhow!(
                            "funded: unknown chain {other:?}"
                        )))
                    }
                };
                if !leg_already_funded {
                    let outpoint = OutPoint {
                        txid: bitcoin::Txid::from_str(&body.txid).context("funded: bad txid")?,
                        vout: body.vout,
                    };
                    let params = self.swap_params(&rec)?;
                    let (chain, htlc, amount, min_conf) = match body.chain.as_str() {
                        "a" => (&rec.chain_a, params.htlc_a()?, rec.amount_a, rec.n_a),
                        _ => (&rec.chain_b, params.htlc_b()?, rec.amount_b, rec.n_b),
                    };
                    // Record the pointer regardless of confirmation depth.
                    match body.chain.as_str() {
                        "a" => {
                            rec.htlc_a_txid = Some(body.txid.clone());
                            rec.htlc_a_vout = Some(body.vout);
                        }
                        _ => {
                            rec.htlc_b_txid = Some(body.txid.clone());
                            rec.htlc_b_vout = Some(body.vout);
                        }
                    }
                    // §6.1: the message is a pointer, not a proof — verify the
                    // output against the locally reconstructed script before
                    // advancing.
                    let backend = self.backend(chain)?;
                    let htlc_spk = htlc.script_pubkey();
                    if let Some(txout) = backend.get_txout(&outpoint, &htlc_spk)? {
                        if txout.script_pubkey_hex == hex::encode(htlc_spk.as_bytes())
                            && txout.value_sat == amount
                            && txout.confirmations >= u64::from(min_conf)
                        {
                            match body.chain.as_str() {
                                "a" => {
                                    rec.htlc_a_height = Some(
                                        backend.tip_height()?.saturating_sub(txout.confirmations),
                                    );
                                    rec.state = State::FundedA;
                                }
                                _ => {
                                    rec.htlc_b_height = Some(
                                        backend.tip_height()?.saturating_sub(txout.confirmations),
                                    );
                                    rec.state = State::FundedB;
                                }
                            }
                        }
                    }
                }
            }
            // Advisory courtesy (spec §8.6). The preimage is authoritatively
            // extracted from the on-chain redeem witness (`extract_preimage`),
            // never trusted from a message — so this implementation neither sends
            // nor consumes it. Accept and ignore for interop: a third-party client
            // MAY still send it, and dropping it is safe (we learn `s` from chain).
            "redeemed" => {}
            "abort" => {
                let body: AbortBody =
                    serde_json::from_value(envelope.body.clone()).unwrap_or(AbortBody {
                        reason: "unspecified".into(),
                    });
                // Advisory only after funding — timelocks are the safety.
                if rec.htlc_a_txid.is_none()
                    && rec.htlc_b_txid.is_none()
                    && !self.funding_may_exist(&rec.swap_id)
                {
                    rec.state = State::Aborted;
                }
                eprintln!("counterparty abort: {}", body.reason);
            }
            // Deterministic junk — permanent so the mailbox cursor advances.
            other => {
                return Err(permanent_err(anyhow::anyhow!(
                    "unknown message type {other:?}"
                )))
            }
        }
        self.store.put(&rec)?;
        // Initiator snapshots once at accept (#54); tombstone a pre-funding abort.
        if envelope.msg_type == "accept" {
            let _ = self.snapshot_v1(&rec);
        } else if rec.state == State::Aborted {
            let _ = self.tombstone_swap(&rec.swap_id);
        }
        Ok(rec)
    }

    /// The gate of the manual `fund` / `redeem` / `refund` commands. They
    /// exist for standard swaps between two Bitcoin-family coins. A swap with
    /// a token leg is driven by the scheduler alone, like an adaptor swap: its
    /// lock, claim and refund each run checks at that moment (fees in the
    /// chain's own coin, the funding and reveal deadlines) that a manual step
    /// would have to repeat. Refused by name, where it used to fail on a
    /// missing script.
    pub fn ensure_manual_steps(&self, swap: &str) -> Result<()> {
        #[cfg(feature = "account-coins")]
        if let Ok(rec) = self.store.get(swap) {
            ensure!(
                !crate::account::record_has_account_leg(&rec),
                "swap {swap} has a token leg: it locks, claims and refunds by \
                 itself (run `tick`); the manual fund / redeem / refund commands \
                 are for swaps between two Bitcoin-family coins"
            );
        }
        #[cfg(not(feature = "account-coins"))]
        let _ = swap;
        Ok(())
    }

    /// §9.1 (initiator, chain A) / §9.2 (participant, chain B).
    pub fn fund(&self, swap: &str) -> Result<(SwapRecord, Envelope)> {
        let rec = self.store.get(swap)?;
        // §5 belt at the one broadcast site outside `broadcast_swap_tx`
        // (funding pays via `wallet_send`): a FOLLOWED record never commits
        // funds — the owning machine may have funded this leg already
        // (double-fund). Keyed on the drive rule, so an adopted (taken-over)
        // swap still funds, exactly like the redeem/refund belt.
        ensure!(
            self.drives(rec.derive_scope, rec.adopted),
            "refusing to fund swap {swap}: it belongs to another machine \
             (followed, not driven) — take it over first if that machine is stopped"
        );
        let params = self.swap_params(&rec)?;

        let (leg, chain, htlc, amount) = match rec.role {
            Role::Initiator => {
                ensure!(
                    rec.state == State::Accepted,
                    "fund in state {:?}",
                    rec.state
                );
                ("a", rec.chain_a.clone(), params.htlc_a()?, rec.amount_a)
            }
            Role::Participant => {
                ensure!(
                    rec.state == State::FundedA,
                    "participant funds only after verifying the chain-A HTLC (spec §9.2), state is {:?}",
                    rec.state
                );
                ("b", rec.chain_b.clone(), params.htlc_b()?, rec.amount_b)
            }
        };
        if rec.role == Role::Participant {
            // §7.4: Bob MUST NOT fund after `T2 − 3h` (margin 0 on regtest).
            // Funding later shrinks Alice's redeem window to nothing and just
            // wastes fees — she would abort and both would refund.
            let net = rec.chain_b.network;
            let (fund_margin, _, _) = action_margins_for(&rec.chain_b);
            let mtp = self.backend(&rec.chain_b)?.tip_median_time()?;
            let now = deadline_clock(net, local_now(), mtp);
            ensure!(
                action_safe(now, fund_margin, rec.t2),
                "too late to fund: now {now} is within {}h of T2 {} (spec §7.4 fund deadline)",
                fund_margin / 3600,
                rec.t2
            );
            // Reorg guard: re-verify the chain-A HTLC at the moment we
            // commit money, not just when the `funded` message arrived.
            let htlc_a = params.htlc_a()?;
            let outpoint_a = OutPoint {
                txid: bitcoin::Txid::from_str(
                    rec.htlc_a_txid.as_deref().context("no chain-A HTLC")?,
                )?,
                vout: rec.htlc_a_vout.context("no chain-A HTLC vout")?,
            };
            let txout = self
                .backend(&rec.chain_a)?
                .get_txout(&outpoint_a, &htlc_a.script_pubkey())?
                .context("refusing to fund: the chain-A HTLC is no longer visible (reorg?)")?;
            ensure!(
                txout.confirmations >= u64::from(rec.n_a),
                "refusing to fund: chain-A HTLC dropped to {} confirmations (reorg?)",
                txout.confirmations
            );
        }

        self.fund_utxo_leg_body(rec, leg, chain, htlc, amount, swap)
    }

    /// The leg-local funding body: everything `fund` does once the leg is
    /// chosen — idempotency/adopt, the F3 fail-closed belt, history
    /// classification, confirmed-only spend (`FundingQueued`), the L2 pointer
    /// persist and the §6.3 refund pre-sign — none of which reference the OTHER
    /// leg. Extracted so the account driver can fund the UTXO leg of a mixed
    /// swap through the SAME hardened money-path (it supplies `htlc` via
    /// `utxo_leg_htlc`, skipping `swap_params`), rather than duplicating these
    /// belts (owner decision, 2026-12-21). `fund` keeps the cross-leg work that
    /// precedes this — `swap_params`, the role/state gate and the participant's
    /// §7.4 fund-deadline + chain-A reorg re-verify.
    #[allow(clippy::too_many_arguments)]
    fn fund_utxo_leg_body(
        &self,
        mut rec: SwapRecord,
        leg: &str,
        chain: ChainRef,
        htlc: crate::htlc::Htlc,
        amount: u64,
        swap: &str,
    ) -> Result<(SwapRecord, Envelope)> {
        let backend = self.backend(&chain)?;

        // Idempotency / retry-safety: if this leg is ALREADY funded on chain — a
        // prior attempt's broadcast we never persisted (a crash, or a fund retry
        // after a transient signing failure like a locked wallet → RPC -13) —
        // adopt that output instead of broadcasting a SECOND funding (which would
        // double-fund, real loss). `locate_funding` matches the HTLC by
        // script+amount (scantxoutset / stored pointer); confirmed-only, so the
        // residual double-fund window is just a crash in the seconds between
        // broadcast and the `put` below, before the tx is mined.
        let attempt_key = format!("funding_attempt:{}:{leg}", rec.swap_id);
        let pending_pointer = self
            .store
            .meta_get(&attempt_key)?
            .filter(|v| v != "pending")
            .map(|txid| -> Result<(OutPoint, u64)> {
                let vout =
                    backend.find_vout(&txid, &hex::encode(htlc.script_pubkey().as_bytes()))?;
                Ok((
                    OutPoint {
                        txid: bitcoin::Txid::from_str(&txid)?,
                        vout,
                    },
                    0,
                ))
            })
            .transpose()?;
        let located = if pending_pointer.is_some() {
            pending_pointer
        } else if let Some(op) = backend.wallet_find_funding(&htlc.script_pubkey(), amount)? {
            Some((op, 0))
        } else {
            // Leg-local: `htlc` is already the UTXO leg's, so no `swap_params`
            // (a mixed swap's account leg has none).
            self.locate_funding_leg(&rec, leg, &htlc)?
        };
        let (txid, vout) = match located {
            Some((op, _)) => (op.txid.to_string(), op.vout),
            None => {
                // Historical guard (docs/design/STATE_RECONSTRUCTION.md §5.1): the
                // live reads above cannot see a funding that is ALREADY SPENT
                // — for a rescued or taken-over record of a swap that settled
                // long ago, funding "again" here would be a real double-fund.
                // One history classification when the live view finds nothing.
                // Leg-local, so the UTXO leg of a mixed swap is guarded too.
                let leg_class =
                    self.classify_v1_utxo_leg(&rec, if leg == "a" { 'a' } else { 'b' }, &htlc);
                match &leg_class {
                    Some(crate::reconstruct::LegClass::Spent(s)) => bail!(
                        "refusing to fund leg {leg} of swap {swap}: its funding {} was already \
                         spent on-chain by {} ({:?}) — the swap settled; nothing to fund",
                        s.outpoint,
                        s.spend_txid,
                        s.kind
                    ),
                    Some(crate::reconstruct::LegClass::Vanished { outpoint, .. }) => bail!(
                        "refusing to fund leg {leg} of swap {swap}: the wallet proves funding {} \
                         existed and its output is spent — the swap settled; nothing to fund",
                        outpoint
                    ),
                    Some(crate::reconstruct::LegClass::Funded { outpoint, .. }) => {
                        self.store
                            .meta_set(&attempt_key, &outpoint.txid.to_string())?;
                        return self.fund(swap);
                    }
                    _ => {}
                }
                // F3 fail-closed belt: an ADOPTED (taken-over / rescued) record
                // must never broadcast a FRESH funding unless we can POSITIVELY
                // prove this leg is unfunded. On a backend blind to the leg (a
                // Core node with no script index and no wallet history for it)
                // classification is inconclusive (`None`) — and re-funding then
                // could pay a lock whose secret is already public on a swap that
                // settled (theft). A freshly-created LOCAL swap (not adopted) is
                // exempt: it has no prior incarnation to have settled, so a first
                // funding is safe even where the read is inconclusive — this is
                // the SAME uniform rule on every backend (Electrum simply returns
                // a conclusive `Unfunded` more often than a bare local node).
                ensure!(
                    !rec.adopted
                        || matches!(leg_class, Some(crate::reconstruct::LegClass::Unfunded)),
                    "refusing to fund leg {leg} of adopted swap {swap}: cannot confirm it is \
                     unfunded from this machine — a settled swap must not be re-funded. Add a \
                     chain view (Electrum) for the coin, or point this machine at the wallet \
                     that holds this swap, then retry."
                );
                let address = htlc.address(backend.params())?;
                // Hard P2 (2026-08-09 post-mortem): fundings spend CONFIRMED
                // coins only — never a bump-eligible unconfirmed parent whose
                // RBF replacement would orphan this funding irrecoverably.
                // When that leaves the confirmed balance short while the
                // TOTAL spendable (own pending change included) covers the
                // amount, the funding is QUEUED behind a confirmation — a
                // typed, catchable non-failure the retry arms narrate.
                let funding_fee = self.funding_fee(&backend, amount)?;
                let attempt_key = format!("funding_attempt:{}:{leg}", rec.swap_id);
                ensure!(self.store.meta_get(&attempt_key)?.is_none(),
                    "funding outcome unresolved; refusing a second send until the prior funding is located");
                ensure!(
                    !backend.wallet_locked()?,
                    "wallet locked; unlock before funding"
                );
                self.store.meta_set(&attempt_key, "pending")?;
                let txid = match backend.wallet_send_confirmed(&address, amount, funding_fee) {
                    Ok(txid) => {
                        self.store.meta_set(&attempt_key, &txid)?;
                        txid
                    }
                    Err(e) if crate::chain::is_insufficient_funds(&e) => {
                        self.store.meta_del(&attempt_key)?;
                        let total = backend.wallet_balance().unwrap_or(0);
                        if total >= amount {
                            return Err(anyhow::Error::new(FundingQueued {
                                needed_sat: amount,
                                total_spendable_sat: total,
                            }));
                        }
                        return Err(e);
                    }
                    Err(e) => {
                        if crate::chain::is_pre_send_rejection(&e) {
                            self.store.meta_del(&attempt_key)?;
                        }
                        return Err(e);
                    }
                };
                let vout =
                    backend.find_vout(&txid, &hex::encode(htlc.script_pubkey().as_bytes()))?;
                (txid, vout)
            }
        };

        // L2: persist the funding pointer IMMEDIATELY after the broadcast,
        // before the refund-building RPCs below. A crash between `wallet_send`
        // and this write would otherwise leave the funding on-chain with no
        // local record (recoverable only by a chain re-scan / seed rebuild);
        // persisting first shrinks that window to this single `put`.
        match leg {
            "a" => {
                rec.htlc_a_txid = Some(txid.clone());
                rec.htlc_a_vout = Some(vout);
                rec.htlc_a_height = backend.tip_height().ok();
                rec.state = State::FundedA;
            }
            _ => {
                rec.htlc_b_txid = Some(txid.clone());
                rec.htlc_b_vout = Some(vout);
                rec.htlc_b_height = backend.tip_height().ok();
                rec.state = State::FundedB;
            }
        }
        self.store.put(&rec)?;

        // §6.3: sign the refund NOW and persist it too, so a scheduler can
        // reclaim funds after T with no keys re-derived and no human present.
        // A separate write: if it fails, the pointer above is already durable
        // (refund() rebuilds the refund from the seed as a fallback).
        let outpoint = OutPoint {
            txid: bitcoin::Txid::from_str(&txid)?,
            vout,
        };
        let seed = self.store.seed()?;
        let key = v1_swap_key(&seed, &rec, coin_of(&chain)?)?;
        let destination = backend
            .params()
            .parse_address(&backend.wallet_new_address()?)?;
        // A1: price the initial spend at the unified target (market, capped by
        // the value at risk + ceiling), not raw market floored at 1000 — so the
        // first broadcast is competitive and the nurse is a rare safety net.
        let fee = spend_fee_sat(
            self.fee_bump.claim_feerate(
                backend.fee_rate_sat_per_vb()?,
                amount,
                htlc.refund_vsize(),
            ),
            htlc.refund_vsize(),
        );
        let refund_tx = build_refund_tx(&htlc, outpoint, amount, destination, fee, &key)?;
        rec.refund_tx_hex = Some(bitcoin::consensus::encode::serialize_hex(&refund_tx));
        self.store.put(&rec)?;

        let body = FundedBody {
            chain: leg.into(),
            txid,
            vout,
        };
        let envelope = self.signed_envelope("funded", swap, serde_json::to_value(&body)?)?;
        Ok((rec, envelope))
    }

    /// §9.3 (initiator: redeem chain B, revealing s) /
    /// §9.4 (participant: extract s from chain B, redeem chain A).
    pub fn redeem(&self, swap: &str) -> Result<SwapRecord> {
        let mut rec = self.store.get(swap)?;
        ensure!(
            self.drives(rec.derive_scope, rec.adopted),
            "cannot redeem a followed swap"
        );
        let params = self.swap_params(&rec)?;

        match rec.role {
            Role::Initiator => {
                ensure!(
                    rec.state == State::FundedB,
                    "redeem in state {:?}",
                    rec.state
                );
                let htlc = params.htlc_b()?;
                rec = self.redeem_utxo_leg_b_initiator_body(rec, &htlc)?;
            }
            Role::Participant => {
                // `RedeemedB` is admitted for the FOLLOW-RATCHET shape: a
                // driven participant goes FundedB → Completed atomically, but a
                // followed record ratcheted to RedeemedB off the maker's reveal
                // and then taken over must still be able to claim leg A — the
                // preimage is public either way (docs/design/STATE_RECONSTRUCTION.md).
                ensure!(
                    matches!(
                        rec.state,
                        State::FundedB | State::RedeemedB | State::Completed
                    ),
                    "redeem in state {:?}",
                    rec.state
                );
                let outpoint_b = OutPoint {
                    txid: bitcoin::Txid::from_str(
                        rec.htlc_b_txid.as_deref().context("no chain-B HTLC")?,
                    )?,
                    vout: rec.htlc_b_vout.context("no chain-B HTLC vout")?,
                };
                // Learn s: courtesy message if received, else the chain.
                let preimage = match &rec.preimage {
                    Some(hex_s) => parse_hash(hex_s)?,
                    None => {
                        let backend_b = self.backend(&rec.chain_b)?;
                        let witness = backend_b
                            .find_spend_witness(
                                &outpoint_b,
                                &params.htlc_b()?.script_pubkey(),
                                rec.htlc_b_height.unwrap_or(0),
                            )?
                            .context("chain-B HTLC not spent yet — nothing to redeem")?;
                        extract_preimage(&witness, &params.hash_h)
                            .context("chain-B spend does not reveal a valid preimage (refund?)")?
                    }
                };

                rec = self.redeem_utxo_leg_a_participant_body(rec, &params.htlc_a()?, preimage)?;
            }
        }
        self.store
            .meta_del(&format!("claim_pending:{}", rec.swap_id))?;
        if rec.state == State::Completed {
            let _ = self.tombstone_swap(&rec.swap_id); // terminal (#54)
        }
        Ok(rec)
    }

    /// The leg-local body of the initiator's leg-B redeem (spec §9.3): the
    /// §7.4 reveal-deadline guard, the confirmation gate, the seed preimage,
    /// `build_redeem_tx` and the write-ahead broadcast — all of it specific to
    /// leg B, taking the per-leg `Htlc` instead of deriving it from
    /// `swap_params` (a mixed swap's account leg has none). Verbatim move out of
    /// `redeem`, so the whole-swap path is unchanged and the account driver can
    /// reveal `s` on a UTXO leg B of a mixed swap through the SAME code — most
    /// importantly the §7.4 guard lives here, shared, never duplicated or
    /// skipped. Advances `FundedB → RedeemedB`.
    fn redeem_utxo_leg_b_initiator_body(
        &self,
        mut rec: SwapRecord,
        htlc: &crate::htlc::Htlc,
    ) -> Result<SwapRecord> {
        let seed = self.store.seed()?;
        let outpoint = OutPoint {
            txid: bitcoin::Txid::from_str(rec.htlc_b_txid.as_deref().context("no chain-B HTLC")?)?,
            vout: rec.htlc_b_vout.context("no chain-B HTLC vout")?,
        };
        let backend = self.backend(&rec.chain_b)?;

        // §7.4 reveal deadline: Alice MUST NOT broadcast her redeem after
        // `T2 − 2h` (margin 0 on regtest). A redeem that lingers in the mempool
        // past T2 reveals s while Bob can already refund chain B — he could then
        // take *both* legs. Past the deadline we refuse and fall back to the T1
        // refund of our own leg.
        let net = rec.chain_b.network;
        let (_, reveal_margin, _) = action_margins_for(&rec.chain_b);
        let mtp = backend.tip_median_time()?;
        let now = deadline_clock(net, local_now(), mtp);
        if !action_safe(now, reveal_margin, rec.t2) {
            return Err(RevealDeadlinePassed {
                now,
                t2: rec.t2,
                margin: reveal_margin,
            }
            .into());
        }
        let txout = backend
            .get_txout(&outpoint, &htlc.script_pubkey())?
            .context("chain-B HTLC gone")?;
        ensure!(
            txout.confirmations >= u64::from(rec.n_b),
            "chain-B HTLC has {} confirmations < {}",
            txout.confirmations,
            rec.n_b
        );

        let preimage = seed.preimage(
            DeriveScope(rec.derive_scope),
            rec.swap_index
                .context("initiator record missing its swap index")?,
        )?;
        let key = v1_swap_key(&seed, &rec, coin_of(&rec.chain_b)?)?;
        let destination = backend
            .params()
            .parse_address(&backend.wallet_new_address()?)?;
        // A1: initial spend priced at the unified value-capped target — at the
        // funding-class (~30-min) market: this is the leg the counterparty is
        // waiting on, and the nurse only bumps later.
        let fee = spend_fee_sat(
            self.fee_bump.claim_feerate(
                backend.fee_rate_for(backend.funding_conf_target(), false)?,
                rec.amount_b,
                htlc.redeem_vsize(),
            ),
            htlc.redeem_vsize(),
        );
        let tx = build_redeem_tx(
            htlc,
            outpoint,
            rec.amount_b,
            destination,
            fee,
            &preimage,
            &key,
        )?;
        let txid = tx.compute_txid();
        rec.preimage = Some(hex::encode(preimage));
        rec.final_txid = Some(txid.to_string());
        rec.final_tx_hex = Some(bitcoin::consensus::encode::serialize_hex(&tx));
        rec.state = State::RedeemedB;
        self.store
            .meta_set(&format!("claim_pending:{}", rec.swap_id), "v1")?;
        self.store.put(&rec)?; // write-ahead: reveal may escape even on an RPC error
        self.broadcast_swap_tx(rec.derive_scope, rec.adopted, &rec.swap_id, &backend, &tx)?;
        Ok(rec)
    }

    /// Bury Alice's leg-B redeem to `Completed` once it reaches n_b depth,
    /// nursing (fee-bumping) it while unconfirmed (spec §9.5). Completion needs
    /// the chain's full confirmation policy, not 1 conf — a shallow redeem can
    /// still reorg away, and the T1 refund of leg A stays armed until this
    /// point. The finality gate takes the MIN over the integrity quorum (#101,
    /// security review 2026-09-09 #6): one lying view must not stop the nurse or
    /// fake a `Completed`. A mined-but-shallow (1..n_b) redeem is in a block and
    /// cannot be RBF'd, so we simply wait for depth rather than emit rejected
    /// double-spends. Verbatim lift out of the `(Initiator, RedeemedB)` tick arm
    /// — leg-local on leg B, so a mixed swap's UTXO leg B buries through the SAME
    /// code via the account driver (its account leg B counterpart is
    /// [`Self::complete_account_redeem_initiator`]).
    fn bury_redeemed_leg_b_initiator(
        &self,
        rec: &SwapRecord,
        backend_b: &MultiBackend,
    ) -> Result<Option<TickEvent>> {
        let txid = rec.final_txid.as_deref().context("no redeem txid")?;
        let confs = backend_b.tx_confirmations_min(txid, spend_spk(rec).as_ref())?;
        if confs >= u64::from(rec.n_b) {
            let mut updated = rec.clone();
            updated.state = State::Completed;
            updated.settled = true; // n_b-deep on leg B: watch retired
            self.store.put(&updated)?;
            let _ = self.tombstone_swap(&rec.swap_id); // terminal (#54)
            return Ok(Some(TickEvent {
                swap_id: rec.swap_id.clone(),
                action: "completed".into(),
                detail: txid.to_string(),
            }));
        }
        if confs >= 1 {
            return Ok(None);
        }
        self.nurse_settlement(rec, backend_b)
    }

    /// Bury a broadcast refund to the leg's depth, nursing (fee-bumping) it while
    /// unconfirmed; once it is at least 1-deep, retire the watch via
    /// [`Self::latch_settled_v1`]. The refunding leg is our OWN leg — leg A for
    /// the initiator (T1), leg B for the participant (T2) — so the chain + depth
    /// are picked from the role. Verbatim lift out of the `(role, Refunded)` tick
    /// arm; in a mixed swap the refunded leg is the UTXO one (the account-leg
    /// refund nurses through [`Self::nurse_account_refund`] instead), so the
    /// account driver reuses this for its UTXO-leg refund finality.
    fn bury_refunded_leg(&self, rec: &SwapRecord) -> Result<Option<TickEvent>> {
        let (chain, depth) = match rec.role {
            Role::Initiator => (&rec.chain_a, rec.n_a),
            Role::Participant => (&rec.chain_b, rec.n_b),
        };
        let backend = self.backend(chain)?;
        let txid = rec.final_txid.as_deref().context("no refund txid")?;
        let confs = backend.tx_confirmations_min(txid, spend_spk(rec).as_ref())?;
        if confs >= 1 {
            return self.latch_settled_v1(rec, txid, confs, depth);
        }
        self.nurse_settlement(rec, &backend)
    }

    /// The leg-local body of the participant's leg-A redeem (spec §9.4): having
    /// learned `s`, spend our claim on leg A. Takes the already-learned preimage
    /// and the per-leg `Htlc` instead of deriving both from `swap_params` (a
    /// mixed swap's sibling account leg has no `ChainParams`). Verbatim lift out
    /// of `redeem`'s participant branch (the leg-A half, after `s` is in hand),
    /// so the whole-swap path is unchanged and the account driver — Bob having
    /// extracted `s` from the account leg B
    /// ([`Self::watch_account_leg_b_participant`]) — spends a UTXO leg A through
    /// the SAME code. A public-secret claim stays eligible after T1; chain
    /// settlement decides the race. Advances to `Completed`, writing the claim
    /// ahead of the broadcast so a revealed `s` is never lost on an RPC error.
    fn redeem_utxo_leg_a_participant_body(
        &self,
        mut rec: SwapRecord,
        htlc: &crate::htlc::Htlc,
        preimage: [u8; 32],
    ) -> Result<SwapRecord> {
        let seed = self.store.seed()?;
        let outpoint_a = OutPoint {
            txid: bitcoin::Txid::from_str(rec.htlc_a_txid.as_deref().context("no chain-A HTLC")?)?,
            vout: rec.htlc_a_vout.context("no chain-A HTLC vout")?,
        };
        let backend_a = self.backend(&rec.chain_a)?;
        if backend_a
            .get_txout(&outpoint_a, &htlc.script_pubkey())?
            .is_none()
        {
            self.request_reconcile(&rec.swap_id);
            bail!("leg A is no longer unspent; reconciling settlement");
        }
        let key = v1_swap_key(&seed, &rec, coin_of(&rec.chain_a)?)?;
        let destination = backend_a
            .params()
            .parse_address(&backend_a.wallet_new_address()?)?;
        // A1: initial spend priced at the unified value-capped target — at the
        // funding-class (~30-min) market (see the leg-B twin).
        let fee = spend_fee_sat(
            self.fee_bump.claim_feerate(
                backend_a.fee_rate_for(backend_a.funding_conf_target(), false)?,
                rec.amount_a,
                htlc.redeem_vsize(),
            ),
            htlc.redeem_vsize(),
        );
        let tx = build_redeem_tx(
            htlc,
            outpoint_a,
            rec.amount_a,
            destination,
            fee,
            &preimage,
            &key,
        )?;
        let txid = tx.compute_txid();
        rec.preimage = Some(hex::encode(preimage));
        rec.final_txid = Some(txid.to_string());
        rec.final_tx_hex = Some(bitcoin::consensus::encode::serialize_hex(&tx));
        rec.state = State::Completed;
        self.store
            .meta_set(&format!("claim_pending:{}", rec.swap_id), "v1")?;
        self.store.put(&rec)?; // write-ahead: reveal may escape even on an RPC error
        if let Err(e) =
            self.broadcast_swap_tx(rec.derive_scope, rec.adopted, &rec.swap_id, &backend_a, &tx)
        {
            self.reject_v1_claim(&rec, &e)?;
            return Err(e);
        }
        Ok(rec)
    }

    /// §9.5: reclaim our own HTLC once the chain's MTP reaches its T.
    pub fn refund(&self, swap: &str) -> Result<SwapRecord> {
        let rec = self.store.get(swap)?;
        let params = self.swap_params(&rec)?;

        let (chain, htlc, outpoint, amount, locktime) = match rec.role {
            Role::Initiator => (
                rec.chain_a.clone(),
                params.htlc_a()?,
                OutPoint {
                    txid: bitcoin::Txid::from_str(
                        rec.htlc_a_txid.as_deref().context("nothing funded")?,
                    )?,
                    vout: rec.htlc_a_vout.context("nothing funded")?,
                },
                rec.amount_a,
                rec.t1,
            ),
            Role::Participant => (
                rec.chain_b.clone(),
                params.htlc_b()?,
                OutPoint {
                    txid: bitcoin::Txid::from_str(
                        rec.htlc_b_txid.as_deref().context("nothing funded")?,
                    )?,
                    vout: rec.htlc_b_vout.context("nothing funded")?,
                },
                rec.amount_b,
                rec.t2,
            ),
        };

        self.refund_utxo_leg_body(rec, chain, htlc, outpoint, amount, locktime)
    }

    /// The leg-local body of [`Self::refund`] (spec §9.5): the M6 refund-
    /// readiness MTP gate, the spent + M7 mempool-race backstops, the signed-
    /// at-funding-time (§6.3) refund tx preferred over the seed rebuild, the §5
    /// drive belt, the losing-reveal proof preservation, and the write-ahead
    /// broadcast → `Refunded` + tombstone — all of it leg-local once the
    /// `(chain, htlc, outpoint, amount, locktime)` have been selected for the
    /// refunding leg. Takes them as parameters instead of deriving `htlc` from
    /// `swap_params` (a mixed swap's sibling account leg has no `ChainParams`),
    /// so the whole-swap entrypoint and the account driver reclaim a UTXO leg
    /// through the SAME code — the account-leg counterpart is
    /// [`Self::refund_account_leg`]. Verbatim lift; no logic change.
    #[allow(clippy::too_many_arguments)]
    fn refund_utxo_leg_body(
        &self,
        mut rec: SwapRecord,
        chain: ChainRef,
        htlc: crate::htlc::Htlc,
        outpoint: OutPoint,
        amount: u64,
        locktime: u32,
    ) -> Result<SwapRecord> {
        let seed = self.store.seed()?;
        let backend = self.backend(&chain)?;
        // Refund readiness uses the *least*-advanced backend MTP (M6): only
        // broadcast once every backend — including the node that will mine —
        // will accept the locktime, avoiding a `non-final` rejection.
        let mtp = backend.tip_median_time_min()?;
        ensure!(
            mtp >= u64::from(locktime),
            "refund not yet valid: chain MTP {mtp} < T {locktime} (BIP113 lag is normal — retry later)"
        );
        let htlc_spk = htlc.script_pubkey();
        ensure!(
            backend.get_txout(&outpoint, &htlc_spk)?.is_some(),
            "HTLC already spent — check whether the counterparty redeemed (status/recv)"
        );
        // M7: never broadcast a refund that would race a counterparty redeem we
        // can already see. `get_txout` above (gettxout include_mempool, and
        // MultiBackend treats any "spent" view as spent) is the primary guard;
        // this scans the mempool + tip explicitly as a cross-backend backstop
        // (e.g. an Electrum view whose listunspent lags a mempool spend). If a
        // spend is visible, the swap is resolving on its own — leave it.
        if backend
            .find_spend_witness(&outpoint, &htlc_spk, backend.tip_height()?)?
            .is_some()
        {
            bail!(
                "HTLC already has a spend in the mempool (counterparty redeem?) — \
                 not broadcasting a competing refund (status/recv)"
            );
        }

        // Prefer the refund signed at funding time (§6.3); rebuilding from
        // seed + record is the recovery fallback for pre-§6.3 records.
        let tx = match &rec.refund_tx_hex {
            Some(tx_hex) => bitcoin::consensus::encode::deserialize::<bitcoin::Transaction>(
                &hex::decode(tx_hex).context("corrupt refund_tx_hex")?,
            )
            .context("corrupt refund_tx_hex")?,
            None => {
                let key = v1_swap_key(&seed, &rec, coin_of(&chain)?)?;
                let destination = backend
                    .params()
                    .parse_address(&backend.wallet_new_address()?)?;
                // A1: initial spend priced at the unified value-capped target.
                let fee = spend_fee_sat(
                    self.fee_bump.claim_feerate(
                        backend.fee_rate_sat_per_vb()?,
                        amount,
                        htlc.refund_vsize(),
                    ),
                    htlc.refund_vsize(),
                );
                build_refund_tx(&htlc, outpoint, amount, destination, fee, &key)?
            }
        };
        ensure!(
            self.drives(rec.derive_scope, rec.adopted),
            "cannot refund a followed swap"
        );
        let txid = tx.compute_txid();
        // Keep proof of the published secret when the single v1 settlement
        // slot changes from a losing reveal to our refund (v2 has two slots).
        if rec.role == Role::Initiator && rec.state == State::RedeemedB {
            if let Some(reveal) = &rec.final_tx_hex {
                self.store
                    .meta_set(&format!("reveal_tx:{}:b", rec.swap_id), reveal)?;
            }
        }
        rec.final_txid = Some(txid.to_string());
        rec.final_tx_hex = Some(bitcoin::consensus::encode::serialize_hex(&tx));
        rec.state = State::Refunded;
        self.store
            .meta_set(&format!("claim_pending:{}", rec.swap_id), "refund")?;
        self.store.put(&rec)?;
        self.broadcast_swap_tx(rec.derive_scope, rec.adopted, &rec.swap_id, &backend, &tx)?;
        self.store
            .meta_del(&format!("claim_pending:{}", rec.swap_id))?;
        let _ = self.tombstone_swap(&rec.swap_id); // terminal (#54)
        Ok(rec)
    }

    /// One scheduler pass over every swap — pactd runs this periodically
    /// (and `pactd --once` runs exactly one pass). Performs only chain
    /// actions, never messaging: auto-redeem when a redeem is safe and
    /// due, auto-refund once MTP passes T, bookkeeping when our final tx
    /// confirms. Errors on one swap never block the others.
    /// Find and verify the HTLC funding for leg `leg` ("a"/"b"): try the
    /// recorded pointer (from the `funded` message) first, else discover it by
    /// the locally reconstructed HTLC scriptPubKey (the chain-watched fallback,
    /// so a lost `funded` message can't stall the swap). Returns (outpoint,
    /// confirmations) for an output whose script AND value match the agreed
    /// HTLC, or None if none is visible yet. The value+script match makes a
    /// wrong pointer or a stray same-address payment harmless.
    fn locate_funding(&self, rec: &SwapRecord, leg: &str) -> Result<Option<(OutPoint, u64)>> {
        let htlc = self.settlement_leg_htlc(rec, if leg == "a" { 'a' } else { 'b' })?;
        self.locate_funding_leg(rec, leg, &htlc)
    }

    /// The leg-local body of [`Self::locate_funding`], taking the per-leg `Htlc`
    /// instead of deriving it from `swap_params` (which a mixed swap's account
    /// leg has no params for). Lets the account driver locate the UTXO leg's
    /// funding with an `Htlc` from `utxo_leg_htlc`; the whole-swap entrypoint
    /// above builds it the usual way. Same reuse-by-extraction as
    /// [`Self::fund_utxo_leg_body`].
    fn locate_funding_leg(
        &self,
        rec: &SwapRecord,
        leg: &str,
        htlc: &crate::htlc::Htlc,
    ) -> Result<Option<(OutPoint, u64)>> {
        let (chain, amount, txid, vout) = match leg {
            "a" => (
                &rec.chain_a,
                rec.amount_a,
                rec.htlc_a_txid.as_deref(),
                rec.htlc_a_vout,
            ),
            _ => (
                &rec.chain_b,
                rec.amount_b,
                rec.htlc_b_txid.as_deref(),
                rec.htlc_b_vout,
            ),
        };
        let spk = htlc.script_pubkey();
        let expected_spk = hex::encode(spk.as_bytes());
        let backend = self.backend(chain)?;

        // 1) Message pointer (fast path).
        if let (Some(txid), Some(vout)) = (txid, vout) {
            let op = OutPoint {
                txid: bitcoin::Txid::from_str(txid)?,
                vout,
            };
            if let Some(info) = backend.get_txout(&op, &spk)? {
                if info.script_pubkey_hex == expected_spk && info.value_sat == amount {
                    return Ok(Some((op, info.confirmations)));
                }
            }
            // Pointer missing/spent/mismatched → fall through to a chain scan.
        }
        // 2) Chain-watched discovery by the derivable HTLC script. Re-read via
        //    get_txout (MultiBackend demands cross-backend agreement there)
        //    before trusting a discovered output.
        if let Some((op, _)) = backend.find_funding(&spk)? {
            if let Some(info) = backend.get_txout(&op, &spk)? {
                if info.script_pubkey_hex == expected_spk && info.value_sat == amount {
                    return Ok(Some((op, info.confirmations)));
                }
            }
        }
        Ok(None)
    }

    /// Timelock-relative safety deadline for the participant waiting on the
    /// chain-A funding (spec §7.3/§7.4): give up if it has not confirmed within
    /// ~25% of the window to our own chain-B refund (T2). Waiting longer would
    /// compress the rest of the swap (fund B, let the initiator redeem B before
    /// T2) into an unsafe window. Nothing is locked on our side at `accepted`,
    /// so the resulting abort costs nothing.
    fn funding_may_exist(&self, id: &str) -> bool {
        [
            format!("funding_attempt:{id}:a"),
            format!("funding_attempt:{id}:b"),
            format!("funding_tx:{id}:a"),
        ]
        .iter()
        .any(|key| self.store.meta_get(key).map_or(true, |v| v.is_some()))
    }

    fn funding_wait_expired(&self, rec: &SwapRecord) -> bool {
        if ["a", "b"].iter().any(|leg| {
            self.store
                .meta_get(&format!("funding_attempt:{}:{leg}", rec.swap_id))
                .map_or(true, |v| v.is_some())
        }) {
            return false;
        }
        let window = u64::from(rec.t2).saturating_sub(rec.created_at);
        let deadline = rec.created_at + window / 4;
        local_now() >= deadline
    }

    /// True once the §7.4 chain-B fund deadline (T2 − fund_margin) has passed:
    /// the taker can no longer safely fund leg B (mirrors the gate in `fund()`).
    /// Conservative — if the clock can't be read, return false so a transient
    /// node hiccup never aborts a still-fundable swap.
    fn fund_deadline_passed(&self, rec: &SwapRecord) -> bool {
        let net = rec.chain_b.network;
        let (fund_margin, _, _) = action_margins_for(&rec.chain_b);
        let Ok(backend) = self.backend(&rec.chain_b) else {
            return false;
        };
        let Ok(mtp) = backend.tip_median_time() else {
            return false;
        };
        let now = deadline_clock(net, local_now(), mtp);
        !action_safe(now, fund_margin, rec.t2)
    }

    /// Initiator twin of [`Self::fund_deadline_passed`]: the §7.4 chain-A
    /// fund window against T1, bounding how long a QUEUED leg-A funding
    /// (hard P2 — waiting for own change to confirm) may keep waiting before
    /// the C8 stale-abort reclaims the handshake. Same conservative clock
    /// handling.
    fn fund_deadline_passed_a(&self, rec: &SwapRecord) -> bool {
        let net = rec.chain_a.network;
        let (fund_margin, _, _) = action_margins_for(&rec.chain_a);
        let Ok(backend) = self.backend(&rec.chain_a) else {
            return false;
        };
        let Ok(mtp) = backend.tip_median_time() else {
            return false;
        };
        let now = deadline_clock(net, local_now(), mtp);
        !action_safe(now, fund_margin, rec.t1)
    }

    pub fn tick(&self) -> Vec<TickEvent> {
        let records = match self.store.list() {
            Ok(records) => records,
            Err(err) => {
                return vec![TickEvent {
                    swap_id: "-".into(),
                    action: "error".into(),
                    detail: format!("{err:#}"),
                }]
            }
        };
        let mut events = Vec::new();
        // C8: drop pending takes the maker never answered (no `init` within
        // the timeout). Done before the swap loop; these have no swap record
        // yet, so tick_one never sees them.
        if let Err(err) = self.prune_stale_pending_takes(&mut events) {
            events.push(TickEvent {
                swap_id: "-".into(),
                action: "error".into(),
                detail: format!("pending-take prune: {err:#}"),
            });
        }
        let adaptor_records = self.store.list_adaptor().unwrap_or_default();
        // Coins with a swap ACTIVE as of this tick (incl. ones going terminal
        // during it): swap progress moves the nodeless wallet — fundings
        // confirm, redeems land, refunds return — so poke those coins' sync
        // workers after the tick (issue #87: "swap events on the coin").
        // Long-terminal history swaps are excluded, so idle merchants poke
        // nothing.
        let mut active_coins: BTreeSet<String> = BTreeSet::new();
        for record in &records {
            if !matches!(
                record.state,
                State::Completed | State::Refunded | State::Aborted
            ) {
                active_coins.insert(record.chain_a.coin_id.clone());
                active_coins.insert(record.chain_b.coin_id.clone());
            }
        }
        for rec in &adaptor_records {
            if !matches!(
                rec.state,
                AdaptorState::Completed | AdaptorState::Refunded | AdaptorState::Aborted
            ) {
                active_coins.insert(rec.chain_a.coin_id.clone());
                active_coins.insert(rec.chain_b.coin_id.clone());
            }
        }
        for mut record in records {
            // Upgrade path (§1): a LEGACY record (derive_scope 0, written by a
            // pre-scope build) in a TERMINAL state is this machine's own
            // pre-upgrade HISTORY, not another machine's swap — claim it
            // (adopted=true) so it stays a local ledger entry and is never
            // follow-purged. ACTIVE legacy records keep the confirm-gated
            // takeover (two upgraded machines on one seed must not both
            // auto-drive the same in-flight swap); one that terminates while
            // followed is claimed here on a later tick.
            if record.derive_scope == 0
                && !record.adopted
                && !self.machine_scope.is_legacy()
                && matches!(
                    record.state,
                    State::Completed | State::Refunded | State::Aborted
                )
            {
                record.adopted = true;
                match self.store.put(&record) {
                    Ok(()) => events.push(TickEvent {
                        swap_id: record.swap_id.clone(),
                        action: "legacy-history-claimed".into(),
                        detail: "pre-upgrade swap claimed as this machine's history".into(),
                    }),
                    Err(err) => events.push(TickEvent {
                        swap_id: record.swap_id.clone(),
                        action: "error".into(),
                        detail: format!("legacy-claim: {err:#}"),
                    }),
                }
            }
            // §3/§5: drive only records this machine owns (own scope) or has
            // taken over (adopted). A FOLLOWED record (another machine's swap) is
            // never driven — the read-only `follow_one` evaluator observes it
            // (and purges it on deep terminal); the broadcast belt is the
            // lowest-layer backstop.
            if !self.drives(record.derive_scope, record.adopted) {
                match self.follow_one(&record) {
                    Ok(Some(event)) => events.push(event),
                    Ok(None) => {}
                    Err(err) => events.push(TickEvent {
                        swap_id: record.swap_id.clone(),
                        action: "error".into(),
                        detail: format!("follow: {err:#}"),
                    }),
                }
                continue;
            }
            // #201: a DRIVEN record derives its true status from chain BEFORE
            // driving — on resume (the reconciled set empties every process
            // start) and after a tracked-leg anomaly re-armed it. A terminal
            // another same-seed machine already achieved is written locally
            // with zero broadcasts, and the drive is skipped this tick; a
            // still-live (or inconclusive) swap falls through to `tick_one`
            // exactly as before.
            if self.reconcile_pending(&record.swap_id) {
                match self.reconcile_driven_v1(&record) {
                    Ok(Some(event)) => {
                        events.push(event);
                        continue;
                    }
                    Ok(None) => {}
                    Err(err) => events.push(TickEvent {
                        swap_id: record.swap_id.clone(),
                        action: "error".into(),
                        detail: format!("reconcile: {err:#}"),
                    }),
                }
            }
            match self.tick_one(&record) {
                Ok(Some(event)) => events.push(event),
                Ok(None) => {}
                Err(err) => events.push(TickEvent {
                    swap_id: record.swap_id.clone(),
                    action: "error".into(),
                    detail: format!("{err:#}"),
                }),
            }
        }
        // v2 (pact-htlc-v2) adaptor swaps: same auto-redeem/auto-refund policy.
        for mut rec in adaptor_records {
            // Upgrade path (§1): claim terminal LEGACY records as this
            // machine's history — same rule as the v1 loop above.
            if rec.derive_scope == 0
                && !rec.adopted
                && !self.machine_scope.is_legacy()
                && matches!(
                    rec.state,
                    AdaptorState::Completed | AdaptorState::Refunded | AdaptorState::Aborted
                )
            {
                rec.adopted = true;
                match self.store.put_adaptor(&rec) {
                    Ok(()) => events.push(TickEvent {
                        swap_id: rec.swap_id.clone(),
                        action: "legacy-history-claimed".into(),
                        detail: "pre-upgrade swap claimed as this machine's history".into(),
                    }),
                    Err(err) => events.push(TickEvent {
                        swap_id: rec.swap_id.clone(),
                        action: "error".into(),
                        detail: format!("legacy-claim: {err:#}"),
                    }),
                }
            }
            if !self.drives(rec.derive_scope, rec.adopted) {
                // followed — observe-only + purge-on-terminal (§3/§5)
                match self.follow_adaptor_one(&rec) {
                    Ok(Some(event)) => events.push(event),
                    Ok(None) => {}
                    Err(err) => events.push(TickEvent {
                        swap_id: rec.swap_id.clone(),
                        action: "error".into(),
                        detail: format!("follow: {err:#}"),
                    }),
                }
                continue;
            }
            // #201: reconcile-before-drive, v2 twin — see the v1 loop above.
            if self.reconcile_pending(&rec.swap_id) {
                match self.reconcile_driven_v2(&rec) {
                    Ok(Some(event)) => {
                        events.push(event);
                        continue;
                    }
                    Ok(None) => {}
                    Err(err) => events.push(TickEvent {
                        swap_id: rec.swap_id.clone(),
                        action: "error".into(),
                        detail: format!("reconcile: {err:#}"),
                    }),
                }
            }
            match self.adaptor_tick_one(&rec) {
                Ok(Some(event)) => events.push(event),
                Ok(None) => {}
                Err(err) => events.push(TickEvent {
                    swap_id: rec.swap_id.clone(),
                    action: "error".into(),
                    detail: format!("{err:#}"),
                }),
            }
        }
        for coin_id in &active_coins {
            self.wallet_manager.poke(coin_id);
        }
        // Observability: refresh the live progress snapshot from the records (and
        // fold in this round's latest event per swap). Never fails the tick.
        self.refresh_progress(&events);
        events
    }

    /// Rebuild the in-memory [`SwapProgress`] map from the current records. Called
    /// at the end of every [`Engine::tick`]; terminal swaps yield no progress so
    /// the map self-prunes. One light confirmations query per active swap per tick
    /// (the 30s scheduler cadence) — never on the UI's faster poll.
    fn refresh_progress(&self, events: &[TickEvent]) {
        // Previous snapshot — carries the awaiting-phase baseline forward so the
        // blocks-elapsed count survives across ticks.
        let prev = self.progress.lock().map(|g| g.clone()).unwrap_or_default();
        let mut latest: HashMap<&str, &TickEvent> = HashMap::new();
        for e in events {
            latest.insert(e.swap_id.as_str(), e); // events are in order → last wins
        }
        let mut snap: HashMap<String, SwapProgress> = HashMap::new();
        let fold = |mut p: SwapProgress| -> SwapProgress {
            if let Some(e) = latest.get(p.swap_id.as_str()) {
                if e.action != "error" {
                    p.last_action = Some(e.action.clone());
                    p.last_detail = Some(e.detail.clone());
                }
            }
            p
        };
        if let Ok(records) = self.store.list() {
            for rec in &records {
                if let Some(p) = self.swap_progress_v1(rec, &prev) {
                    snap.insert(rec.swap_id.clone(), fold(p));
                }
            }
        }
        for rec in self.store.list_adaptor().unwrap_or_default() {
            if let Some(p) = self.swap_progress_v2(&rec, &prev) {
                snap.insert(rec.swap_id.clone(), fold(p));
            }
        }
        if let Ok(mut g) = self.progress.lock() {
            *g = snap;
        }
    }

    /// A clone of the current progress snapshot (served by the `swapprogress` RPC).
    pub fn swap_progress_snapshot(&self) -> Vec<SwapProgress> {
        self.progress
            .lock()
            .map(|g| g.values().cloned().collect())
            .unwrap_or_default()
    }

    /// Progress for a FOLLOWED swap — another machine's, observed read-only
    /// (§5 / docs/design/STATE_RECONSTRUCTION.md §7.10), shared by v1 and v2. Every
    /// wait here is the OTHER machine's work, so both legs surface in the
    /// counterparty voice using EXISTING display keys (no new locale strings):
    /// a discovered lock burying → `their_lock` with the same `confs/needed`
    /// count the owner shows; a buried leg B → `awaiting_claim` (+N blocks,
    /// anchored to the lock's depth so it survives restarts); a buried leg A
    /// alone → `awaiting_lock` on chain B; nothing discovered → `awaiting_lock`
    /// on chain A. Once the follow evaluator has cached a spend the swap is
    /// settling toward its purge — no line (better silent than stale).
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn swap_progress_followed(
        &self,
        swap_id: &str,
        role: Role,
        chain_a: &ChainRef,
        chain_b: &ChainRef,
        ptr_a: (Option<&str>, Option<u32>, Option<ScriptBuf>),
        ptr_b: (Option<&str>, Option<u32>, Option<ScriptBuf>),
        n_a: u32,
        n_b: u32,
        their_n_a: Option<u32>,
        their_n_b: Option<u32>,
        prev: &HashMap<String, SwapProgress>,
    ) -> Option<SwapProgress> {
        let entry = |chain: &ChainRef, watching: &str, confs: u32, needed: u32| SwapProgress {
            swap_id: swap_id.to_string(),
            watching: watching.into(),
            coin: coin_symbol(chain),
            confs,
            needed,
            blocks_elapsed: None,
            feerate_sat_vb: None,
            last_action: None,
            last_detail: None,
            updated_at: local_now(),
            awaiting_since_height: None,
        };
        // Settlement: the merchant's own claim landing. On SUCCESS we secure the
        // leg we RECEIVE (participant → A, initiator → B — the redeem); on a
        // REFUND we reclaim the leg we FUNDED (participant → B, initiator → A).
        // Show "Securing your <coin>" tracking that spend's burial, matching the
        // owner — instead of dropping the line (which regressed narrate to the
        // frozen snapshot state). The record purges itself once both are deep.
        let read_spend = |leg: &str| -> Option<FollowSpendCache> {
            self.store
                .meta_get(&format!("{FOLLOW_SPEND_PREFIX}{swap_id}:{leg}"))
                .ok()
                .flatten()
                .and_then(|j| serde_json::from_str(&j).ok())
        };
        let (funded_leg, secured_leg) = match role {
            Role::Participant => ("b", "a"),
            Role::Initiator => ("a", "b"),
        };
        let leg_chain = |leg: &str| if leg == "a" { chain_a } else { chain_b };
        let leg_n = |leg: &str| if leg == "a" { n_a } else { n_b };
        let settle_confs = |chain: &ChainRef, c: &FollowSpendCache| -> u32 {
            self.backend(chain)
                .and_then(|b| b.tip_height())
                .ok()
                .map(|tip| {
                    if c.height > 0 && tip >= c.height {
                        (tip - c.height + 1).min(u64::from(u32::MAX)) as u32
                    } else {
                        0
                    }
                })
                .unwrap_or(0)
        };
        use crate::reconstruct::SpendKind;
        // Cap the settlement depth at `needed`: `follow_settle` purges once OUR
        // settlement leg is `needed`-deep, but the row is shown until then, and a
        // fast spend can read one deeper than the purge clock for a tick — which
        // would otherwise flash the target being exceeded ("5/4", "7/6"). Hold at
        // needed/needed until purge.
        if let Some(c) = read_spend(secured_leg).filter(|c| c.kind == SpendKind::Redeem) {
            let chain = leg_chain(secured_leg);
            let needed = leg_n(secured_leg).max(1);
            return Some(entry(
                chain,
                "settlement",
                settle_confs(chain, &c).min(needed),
                needed,
            ));
        }
        if let Some(c) = read_spend(funded_leg).filter(|c| c.kind == SpendKind::Refund) {
            let chain = leg_chain(funded_leg);
            let needed = leg_n(funded_leg).max(1);
            return Some(entry(
                chain,
                "settlement",
                settle_confs(chain, &c).min(needed),
                needed,
            ));
        }
        // Reveal window: our funded leg was claimed by the counterparty (the
        // secret is on chain) but our own claim isn't yet — our settlement is
        // imminent. Show the awaiting-claim liveness cue rather than a stale
        // lock count on the now-spent funding.
        if read_spend(funded_leg).is_some() {
            return self.progress_awaiting_anchored(
                swap_id,
                leg_chain(secured_leg),
                "awaiting_claim",
                0,
            );
        }
        // Uncached settling window (fixes the redeem-transition flicker): a
        // discovered funding whose output has VANISHED was spent — the swap has
        // moved to settlement. Until the follow evaluator caches the CONFIRMED
        // spend (≤1 tick, and never while the spend still sits in the mempool),
        // the raw lock read snaps to 0 — which would otherwise render a backwards
        // "lock 0/needed" or fall through to "awaiting lock". Detect the vanish
        // and show the forward cue the cache is about to confirm. `Ok(None)` =
        // gone (spent); any chain error stays `false` so we never flip on a hiccup.
        let vanished =
            |chain: &ChainRef, ptr: &(Option<&str>, Option<u32>, Option<ScriptBuf>)| -> bool {
                match (ptr.0, ptr.1, ptr.2.as_ref()) {
                    (Some(txid), Some(vout), Some(spk)) => bitcoin::Txid::from_str(txid)
                        .ok()
                        .and_then(|txid| {
                            self.backend(chain)
                                .ok()?
                                .get_txout(&OutPoint { txid, vout }, spk)
                                .ok()
                        })
                        .map(|o| o.is_none())
                        .unwrap_or(false),
                    _ => false,
                }
            };
        let secured_ptr = if secured_leg == "b" { &ptr_b } else { &ptr_a };
        let funded_ptr = if funded_leg == "b" { &ptr_b } else { &ptr_a };
        if vanished(leg_chain(secured_leg), secured_ptr) {
            // Our own claim of the leg we RECEIVE has landed → securing.
            let needed = leg_n(secured_leg).max(1);
            return Some(entry(leg_chain(secured_leg), "settlement", 0, needed));
        }
        if vanished(leg_chain(funded_leg), funded_ptr) {
            // The counterparty claimed the leg we FUNDED (secret now on chain) →
            // our own claim is imminent — the reveal-window liveness cue.
            return self.progress_awaiting_anchored(
                swap_id,
                leg_chain(secured_leg),
                "awaiting_claim",
                0,
            );
        }
        // Leg B gates the swap's resolution (the reveal happens once leg B is
        // deep), so it takes precedence once discovered.
        if let (Some(txid), vout, spk) = ptr_b {
            let confs = self.lock_confs(chain_b, txid, vout, spk)?;
            let (watching, needed) =
                Self::followed_leg_display(role, true, n_a, n_b, their_n_a, their_n_b);
            if confs < needed {
                return Some(entry(chain_b, watching, confs, needed));
            }
            return self.progress_awaiting_anchored(
                swap_id,
                chain_b,
                "awaiting_claim",
                confs - needed,
            );
        }
        if let (Some(txid), vout, spk) = ptr_a {
            let confs = self.lock_confs(chain_a, txid, vout, spk)?;
            let (watching, needed) =
                Self::followed_leg_display(role, false, n_a, n_b, their_n_a, their_n_b);
            if confs < needed {
                return Some(entry(chain_a, watching, confs, needed));
            }
            // Leg A is buried; the next lock is leg B — ours (participant) or
            // theirs (initiator).
            return self.progress_awaiting_anchored(
                swap_id,
                chain_b,
                Self::followed_await_lock_voice(role, true),
                confs - needed,
            );
        }
        // Nothing discovered yet: the first lock is leg A — ours (initiator) or
        // theirs (participant).
        self.progress_awaiting(
            swap_id,
            chain_a,
            Self::followed_await_lock_voice(role, false),
            prev,
        )
    }

    /// Advance a FOLLOWED v1 record's DISPLAY state to chain reality, from the
    /// leg verdicts the follow evaluator already computed (no extra chain
    /// reads). A followed record's state is otherwise frozen at its snapshot,
    /// so the narrate STORY (which is state-driven) would read "Terms agreed"
    /// for the swap's whole life while the progress line moved beneath it. The
    /// mapping is phase-only (what narrate needs) and monotonic — it never
    /// regresses on a transient/ reorg-flickered verdict. Never drives: a
    /// followed record's state is display-only (drive routing is gated on
    /// `drives()`, not state).
    fn followed_display_state_v1(
        cur: State,
        role: Role,
        va: &LegVerdict,
        vb: &LegVerdict,
        n_a: u32,
    ) -> State {
        use crate::reconstruct::SpendKind;
        let funded = |v: &LegVerdict| {
            matches!(
                v,
                LegVerdict::FundedLive { .. }
                    | LegVerdict::Spent { .. }
                    | LegVerdict::ResolvedNoDepth
            )
        };
        let funded_deep = |v: &LegVerdict, n: u32| match v {
            LegVerdict::FundedLive { confs } => *confs >= u64::from(n),
            LegVerdict::Spent { .. } | LegVerdict::ResolvedNoDepth => true,
            _ => false,
        };
        let redeemed = |v: &LegVerdict| {
            matches!(
                v,
                LegVerdict::Spent {
                    kind: SpendKind::Redeem,
                    ..
                }
            )
        };
        let refunded = |v: &LegVerdict| {
            matches!(
                v,
                LegVerdict::Spent {
                    kind: SpendKind::Refund,
                    ..
                }
            )
        };
        // Leg A "established" for the FundedA story: the MAKER established it by
        // funding its OWN leg A (any depth). The TAKER's FundedA narrate says
        // "their lock is verified, next lock yours", so it only counts once leg A
        // is n_a-DEEP — mirroring the owner, which stays `accepted`
        // (their-lock-confirming) until then rather than jumping ahead.
        let leg_a_established = match role {
            Role::Initiator => funded(va),
            Role::Participant => funded_deep(va, n_a),
        };
        let derived = if refunded(va) || refunded(vb) {
            State::Refunded
        } else if redeemed(va) && redeemed(vb) {
            State::Completed
        } else if redeemed(va) || redeemed(vb) {
            State::RedeemedB // a claim revealed the secret — settlement underway
        } else if funded(va) && funded(vb) {
            State::FundedB
        } else if leg_a_established || funded(vb) {
            State::FundedA
        } else {
            return cur; // nothing on-chain (or taker's leg A not yet deep) — hold
        };
        let rank = |s: State| match s {
            State::Created => 0,
            State::Accepted => 1,
            State::FundedA => 2,
            State::FundedB => 3,
            State::RedeemedB => 4,
            State::Completed | State::Refunded | State::Aborted => 5,
        };
        if rank(derived) > rank(cur) {
            derived
        } else {
            cur
        }
    }

    /// Advance a FOLLOWED v2 record's DISPLAY state to chain reality — the v2
    /// twin of [`Engine::followed_display_state_v1`].
    fn followed_display_state_v2(
        cur: AdaptorState,
        va: &LegVerdict,
        vb: &LegVerdict,
        n_a: u32,
    ) -> AdaptorState {
        use crate::reconstruct::SpendKind;
        let funded = |v: &LegVerdict| {
            matches!(
                v,
                LegVerdict::FundedLive { .. }
                    | LegVerdict::Spent { .. }
                    | LegVerdict::ResolvedNoDepth
            )
        };
        let funded_deep = |v: &LegVerdict, n: u32| match v {
            LegVerdict::FundedLive { confs } => *confs >= u64::from(n),
            LegVerdict::Spent { .. } | LegVerdict::ResolvedNoDepth => true,
            _ => false,
        };
        let redeemed = |v: &LegVerdict| {
            matches!(
                v,
                LegVerdict::Spent {
                    kind: SpendKind::Redeem,
                    ..
                }
            )
        };
        let refunded = |v: &LegVerdict| {
            matches!(
                v,
                LegVerdict::Spent {
                    kind: SpendKind::Refund,
                    ..
                }
            )
        };
        let derived = if refunded(va) || refunded(vb) {
            AdaptorState::Refunded
        } else if redeemed(va) && redeemed(vb) {
            AdaptorState::Completed
        } else if redeemed(va) || redeemed(vb) {
            AdaptorState::RedeemedB
        } else if funded_deep(va, n_a) || (funded(va) && funded(vb)) {
            // v2 executes ENTIRELY within `Signed` (narrate sub-divides it by the
            // progress watching), never FundedA/FundedB. But advance there ONLY
            // once leg A is VERIFIED — n_a-deep, or both legs already funded
            // (which proves signing finished). The off-chain signing round is NOT
            // chain-observable, so while leg A is merely CONFIRMING we must not
            // claim "both signed": we hold the imported handshake state, whose
            // honest story is "your lock is confirming, waiting" — matching the
            // owner, which is still `accepted` then.
            AdaptorState::Signed
        } else {
            return cur;
        };
        let rank = |s: AdaptorState| match s {
            AdaptorState::Created => 0,
            AdaptorState::Accepted => 1,
            AdaptorState::Signed => 3,
            AdaptorState::RedeemedB => 6,
            AdaptorState::Completed | AdaptorState::Refunded | AdaptorState::Aborted => 7,
        };
        if rank(derived) > rank(cur) {
            derived
        } else {
            cur
        }
    }

    /// The (voice, depth) a FOLLOWED swap's progress line shows for one leg,
    /// mirroring the owner's `swap_progress_v1/v2`. The followed record is the
    /// SAME merchant's swap (driven by another of its machines), so its own
    /// funded leg is `our_lock` ("Your lock confirming"), not `their_lock`:
    /// participant (taker) funds leg B → ours = B, theirs = A; initiator
    /// (maker) funds leg A → ours = A, theirs = B. Depth is what the party WHO
    /// ACTS NEXT waits for: our own lock buries toward the COUNTERPARTY's depth
    /// (`their_n` — they act once it is deep), the counterparty's lock buries
    /// toward OUR depth (`n`). A missing advisory `their_n` falls back to our
    /// own (pre-exchange records). Pure, so the mapping is unit-testable.
    fn followed_leg_display(
        role: Role,
        leg_is_b: bool,
        n_a: u32,
        n_b: u32,
        their_n_a: Option<u32>,
        their_n_b: Option<u32>,
    ) -> (&'static str, u32) {
        let ours = leg_is_b == (role == Role::Participant);
        if ours {
            let their_n = if leg_is_b {
                their_n_b.unwrap_or(n_b)
            } else {
                their_n_a.unwrap_or(n_a)
            };
            ("our_lock", their_n.max(1))
        } else {
            ("their_lock", if leg_is_b { n_b } else { n_a }.max(1))
        }
    }

    /// Voice for an AWAITED (not-yet-broadcast) lock on a FOLLOWED swap: it is
    /// OUR OWN (`awaiting_our_lock` → "Awaiting your lock") when the awaited leg
    /// is ours — the same merchant's driving machine must still broadcast it —
    /// otherwise the counterparty's (`awaiting_lock` → "Awaiting their lock").
    /// Ownership matches [`Engine::followed_leg_display`]'s `ours` test
    /// (participant funds B, initiator funds A) so the awaiting phase names the
    /// same side the confirming phase then shows. Pure, so it is unit-testable.
    fn followed_await_lock_voice(role: Role, leg_is_b: bool) -> &'static str {
        if leg_is_b == (role == Role::Participant) {
            "awaiting_our_lock"
        } else {
            "awaiting_lock"
        }
    }

    /// Progress for one v1 swap. Surfaces only waits that are OURS: the
    /// counterparty's lock burying toward `n` (our gate before we act) and our
    /// own claim burying (settlement). One nuance for the maker after it locks
    /// A: the taker won't lock B until our A lock reaches `n_a` (enforced in
    /// `fund`), so while it buries we surface that as a determinate `our_lock`
    /// target — the wait there is genuinely on our own lock, not theirs. Only
    /// once it's buried (taker still silent) do we fall through to the
    /// `awaiting_lock` liveness count on their chain. `None` when nothing applies.
    fn swap_progress_v1(
        &self,
        rec: &SwapRecord,
        prev: &HashMap<String, SwapProgress>,
    ) -> Option<SwapProgress> {
        if rec.settled {
            return None; // settlement buried: no line, and no chain query
        }
        use Role::*;
        use State::*;
        let htlc_spk = |leg_a: bool| {
            self.swap_params(rec)
                .ok()
                .and_then(|p| {
                    if leg_a {
                        p.htlc_a().ok()
                    } else {
                        p.htlc_b().ok()
                    }
                })
                .map(|h| h.script_pubkey())
        };
        // A FOLLOWED record's state is frozen at its snapshot (the follower
        // advances by chain only), so the driven (role, state) derivations
        // below would show the import-time phase forever — the "locking… with
        // no block count" observer gap. Derive from the chain pointers the
        // follow evaluator persists instead (docs/design/STATE_RECONSTRUCTION.md
        // §7.10), so the dock counts confirmations exactly like the owner.
        if !self.drives(rec.derive_scope, rec.adopted) {
            return self.swap_progress_followed(
                &rec.swap_id,
                rec.role,
                &rec.chain_a,
                &rec.chain_b,
                (rec.htlc_a_txid.as_deref(), rec.htlc_a_vout, htlc_spk(true)),
                (rec.htlc_b_txid.as_deref(), rec.htlc_b_vout, htlc_spk(false)),
                rec.n_a,
                rec.n_b,
                rec.their_n_a,
                rec.their_n_b,
                prev,
            );
        }
        match (rec.role, rec.state) {
            // Maker: once the taker's B lock is in, wait for it to bury, then
            // secure our B redeem. Before that, the taker won't lock B until our
            // A lock reaches `n_a` — so while OUR lock buries show it as a
            // determinate target; only once it's buried (taker still silent)
            // does this become a liveness wait on their chain.
            (Initiator, FundedA) | (Initiator, FundedB) => match &rec.htlc_b_txid {
                Some(txid) => self.progress_confirming(
                    &rec.swap_id,
                    &rec.chain_b,
                    txid.clone(),
                    rec.htlc_b_vout,
                    htlc_spk(false),
                    rec.n_b,
                    "their_lock",
                    None,
                ),
                // Our leg A is in; the taker won't lock B until it reaches `n_a`
                // (enforced in `fund`). While it buries → determinate `our_lock`;
                // once buried (taker still silent) → a liveness count anchored to
                // its confirmations, so it survives a restart.
                None => match rec.htlc_a_txid.as_deref() {
                    Some(txid_a) => {
                        let confs_a = self
                            .lock_confs(&rec.chain_a, txid_a, rec.htlc_a_vout, htlc_spk(true))
                            .unwrap_or(0);
                        // The TAKER acts here, at THEIR n_a (per-side depths,
                        // rc12 recut) — their advisory value makes the target
                        // exact; own n_a is the pre-exchange fallback.
                        let taker_n_a = rec.their_n_a.unwrap_or(rec.n_a);
                        if confs_a < taker_n_a {
                            self.progress_confirming(
                                &rec.swap_id,
                                &rec.chain_a,
                                txid_a.to_string(),
                                rec.htlc_a_vout,
                                htlc_spk(true),
                                taker_n_a,
                                "our_lock",
                                None,
                            )
                        } else {
                            self.progress_awaiting_anchored(
                                &rec.swap_id,
                                &rec.chain_b,
                                "awaiting_lock",
                                confs_a - taker_n_a,
                            )
                        }
                    }
                    None => {
                        self.progress_awaiting(&rec.swap_id, &rec.chain_b, "awaiting_lock", prev)
                    }
                },
            },
            (Initiator, RedeemedB) => self.progress_confirming(
                &rec.swap_id,
                &rec.chain_b,
                rec.final_txid.clone()?,
                None,
                spend_spk(rec),
                rec.n_b,
                "settlement",
                feerate_of(rec.final_tx_hex.as_deref(), rec.amount_b),
            ),
            // Taker: wait for the maker's A lock to bury; after we lock B, wait for
            // their reveal; then secure our A redeem.
            (Participant, Accepted) => match &rec.htlc_a_txid {
                Some(txid) => self.progress_confirming(
                    &rec.swap_id,
                    &rec.chain_a,
                    txid.clone(),
                    rec.htlc_a_vout,
                    htlc_spk(true),
                    rec.n_a,
                    "their_lock",
                    None,
                ),
                None => self.progress_awaiting(&rec.swap_id, &rec.chain_a, "awaiting_lock", prev),
            },
            // We've locked leg B; waiting for the maker's reveal. Anchor the
            // liveness count to our lock's depth (`htlc_b_height`, persisted at
            // funding) so it survives a restart instead of re-seeding to 0.
            // #3: leg A is verified; now WE fund leg B. While that funding is
            // pending/retrying (e.g. a locked wallet, #2) our OWN action is
            // outstanding — show "funding", NOT "awaiting_claim" (which would
            // imply it's the maker's turn). A growing count here flags a stuck
            // fund (unlock the wallet). On success we advance to FundedB.
            (Participant, FundedA) => {
                self.progress_awaiting(&rec.swap_id, &rec.chain_b, "funding", prev)
            }
            // Leg B is locked (`htlc_b_height` persisted at funding); wait for the
            // maker's reveal, anchoring the liveness count to our lock's depth so
            // it survives a restart instead of re-seeding to 0.
            // Symmetry with the maker's (Initiator, FundedA): while OUR leg B
            // buries toward n_b show a determinate "your lock confirming · confs/
            // n_b" — the maker cannot claim (reveal) until then. Once n_b-deep,
            // switch to the awaiting-their-claim liveness wait. confs are read
            // from chain each time (resumable, no persisted anchor).
            (Participant, FundedB) => {
                let confs_b = rec
                    .htlc_b_txid
                    .as_deref()
                    .and_then(|txid| {
                        self.lock_confs(&rec.chain_b, txid, rec.htlc_b_vout, htlc_spk(false))
                    })
                    .unwrap_or(0);
                // The MAKER reveals here, at THEIR n_b (per-side depths, rc12
                // recut) — their advisory value makes the target exact.
                let maker_n_b = rec.their_n_b.unwrap_or(rec.n_b);
                if confs_b < maker_n_b {
                    self.progress_confirming(
                        &rec.swap_id,
                        &rec.chain_b,
                        rec.htlc_b_txid.clone()?,
                        rec.htlc_b_vout,
                        htlc_spk(false),
                        maker_n_b,
                        "our_lock",
                        None,
                    )
                } else {
                    self.progress_awaiting_anchored(
                        &rec.swap_id,
                        &rec.chain_b,
                        "awaiting_claim",
                        confs_b.saturating_sub(maker_n_b),
                    )
                }
            }
            (Participant, Completed) => self.progress_confirming(
                &rec.swap_id,
                &rec.chain_a,
                rec.final_txid.clone()?,
                None,
                spend_spk(rec),
                rec.n_a,
                "settlement",
                feerate_of(rec.final_tx_hex.as_deref(), rec.amount_a),
            ),
            // Maker just accepted; funding leg A (about to broadcast / retrying).
            // A growing count here flags a stuck fund (e.g. a locked wallet, #2).
            (Initiator, Accepted) => {
                self.progress_awaiting(&rec.swap_id, &rec.chain_a, "funding", prev)
            }
            // A broadcast refund burying — surface it as securing (parity with the
            // redeem `settlement`) so a refund's wait is never a blank line. Each
            // side refunds its OWN leg: initiator leg A, participant leg B.
            (Initiator, Refunded) => self.progress_confirming(
                &rec.swap_id,
                &rec.chain_a,
                rec.final_txid.clone()?,
                None,
                spend_spk(rec),
                rec.n_a,
                "settlement",
                feerate_of(rec.final_tx_hex.as_deref(), rec.amount_a),
            ),
            (Participant, Refunded) => self.progress_confirming(
                &rec.swap_id,
                &rec.chain_b,
                rec.final_txid.clone()?,
                None,
                spend_spk(rec),
                rec.n_b,
                "settlement",
                feerate_of(rec.final_tx_hex.as_deref(), rec.amount_b),
            ),
            _ => None,
        }
    }

    /// Progress for one v2 (adaptor) swap — same OURS-only model as v1. v2 funds
    /// and waits inside the `Signed` state; the Taproot leg scriptPubKey is
    /// derived from the adaptor params (as the tick does).
    fn swap_progress_v2(
        &self,
        rec: &AdaptorSwapRecord,
        prev: &HashMap<String, SwapProgress>,
    ) -> Option<SwapProgress> {
        if rec.settled {
            return None; // settlement buried: no line, and no chain query
        }
        use crate::adaptor_swap::AdaptorState::*;
        let leg_spk = |leg_a: bool| {
            let secp = bitcoin::secp256k1::Secp256k1::new();
            let p = self.adaptor_params(rec).ok()?;
            if leg_a {
                p.leg_a(&secp).ok()?.script_pubkey(&secp).ok()
            } else {
                p.leg_b(&secp).ok()?.script_pubkey(&secp).ok()
            }
        };
        // Followed record → chain-derived progress (see swap_progress_v1).
        if !self.drives(rec.derive_scope, rec.adopted) {
            return self.swap_progress_followed(
                &rec.swap_id,
                rec.role,
                &rec.chain_a,
                &rec.chain_b,
                (
                    rec.funding_a_txid.as_deref(),
                    rec.funding_a_vout,
                    leg_spk(true),
                ),
                (
                    rec.funding_b_txid.as_deref(),
                    rec.funding_b_vout,
                    leg_spk(false),
                ),
                rec.n_a,
                rec.n_b,
                rec.their_n_a,
                rec.their_n_b,
                prev,
            );
        }
        match (rec.role, rec.state) {
            // Maker: wait for the taker's B lock to bury, then secure our B redeem.
            // Leg B's txid is BUILT at accept (two-phase, spec §7), so it exists
            // the instant we reach `Signed` — but the taker only BROADCASTS it once
            // OUR leg A is `n_a`-deep. The phase is therefore driven by OBSERVING
            // the leg-B output (see `maker_signed_phase`), mirroring v1's maker:
            // while our leg A buries show a determinate `our_lock · confs/n_a`
            // ("Your lock confirming"), then a liveness `awaiting_lock` once it's
            // buried, then `their_lock · confs/n_b` from the FIRST SIGHTING of leg
            // B (mempool included — v1 flips on the taker's `funded` message at
            // broadcast, so gating on the first confirmation made v2 lag v1 by one
            // block) — never a misleading `their_lock` for a leg B that was never
            // broadcast (which drove narrate() to a false "both locked").
            (Role::Initiator, Signed) => {
                let leg_b_seen = rec.funding_b_txid.as_deref().and_then(|txid| {
                    self.lock_seen_confs(&rec.chain_b, txid, rec.funding_b_vout, leg_spk(false))
                });
                let leg_a_confs = rec.funding_a_txid.as_deref().map(|txid_a| {
                    self.lock_confs(&rec.chain_a, txid_a, rec.funding_a_vout, leg_spk(true))
                        .unwrap_or(0)
                });
                // The TAKER broadcasts leg B once leg A is n_a-deep BY THEIR
                // COUNT (per-side depths, rc12 recut) — their advisory value
                // makes both the phase flip and the displayed target exact.
                let taker_n_a = rec.their_n_a.unwrap_or(rec.n_a);
                match maker_signed_phase(leg_b_seen, leg_a_confs, taker_n_a) {
                    MakerSignedPhase::TheirLockB => self.progress_confirming(
                        &rec.swap_id,
                        &rec.chain_b,
                        rec.funding_b_txid.clone()?,
                        rec.funding_b_vout,
                        leg_spk(false),
                        rec.n_b,
                        "their_lock",
                        None,
                    ),
                    MakerSignedPhase::OurLockA => self.progress_confirming(
                        &rec.swap_id,
                        &rec.chain_a,
                        rec.funding_a_txid.clone()?,
                        rec.funding_a_vout,
                        leg_spk(true),
                        taker_n_a,
                        "our_lock",
                        None,
                    ),
                    // Anchor the liveness count to leg A's depth so it survives a
                    // restart (leg A is `n_a`-deep here, so this can't underflow).
                    MakerSignedPhase::AwaitingLock => self.progress_awaiting_anchored(
                        &rec.swap_id,
                        &rec.chain_b,
                        "awaiting_lock",
                        leg_a_confs.unwrap_or(taker_n_a).saturating_sub(taker_n_a),
                    ),
                    MakerSignedPhase::AwaitingLockUnanchored => {
                        self.progress_awaiting(&rec.swap_id, &rec.chain_b, "awaiting_lock", prev)
                    }
                }
            }
            (Role::Initiator, RedeemedB) => self.progress_confirming(
                &rec.swap_id,
                &rec.chain_b,
                rec.final_txid_b.clone()?,
                None,
                first_output_spk(rec.final_tx_b_hex.as_deref()),
                rec.n_b,
                "settlement",
                Some(rec.redeem_feerate_b),
            ),
            // Taker: wait for the maker's A lock; after we lock B, wait for their
            // reveal; then secure our A redeem.
            (Role::Participant, Signed) => {
                // Two-phase (spec §7): leg B is BUILT (funding_b_txid set) at accept
                // time but BROADCAST only after leg A is n_a-deep. So the honest
                // wait until we broadcast is on THEIR leg A burying — show that, not
                // a misleading "our lock 0/n_b" for a tx that isn't on-chain yet.
                if rec.funding_b_broadcast {
                    if let Some(txid_b) = &rec.funding_b_txid {
                        // OUR leg B is live and burying toward n_b (the maker can't
                        // reveal until then); once n_b-deep, the awaiting-their-claim
                        // wait. confs are a chain read (resumable).
                        let confs_b = self
                            .lock_confs(&rec.chain_b, txid_b, rec.funding_b_vout, leg_spk(false))
                            .unwrap_or(0);
                        // The MAKER reveals at THEIR n_b (per-side depths,
                        // rc12 recut) — their advisory value is the exact
                        // target we're waiting out.
                        let maker_n_b = rec.their_n_b.unwrap_or(rec.n_b);
                        if confs_b < maker_n_b {
                            self.progress_confirming(
                                &rec.swap_id,
                                &rec.chain_b,
                                txid_b.clone(),
                                rec.funding_b_vout,
                                leg_spk(false),
                                maker_n_b,
                                "our_lock",
                                None,
                            )
                        } else {
                            self.progress_awaiting_anchored(
                                &rec.swap_id,
                                &rec.chain_b,
                                "awaiting_claim",
                                confs_b.saturating_sub(maker_n_b),
                            )
                        }
                    } else {
                        self.progress_awaiting(&rec.swap_id, &rec.chain_a, "awaiting_lock", prev)
                    }
                } else if let Some(txid) = &rec.funding_a_txid {
                    // Leg B built, not yet broadcast: we are waiting for the maker's
                    // leg A to bury n_a-deep before we commit leg B — "their lock
                    // confirming · confs/n_a".
                    self.progress_confirming(
                        &rec.swap_id,
                        &rec.chain_a,
                        txid.clone(),
                        rec.funding_a_vout,
                        leg_spk(true),
                        rec.n_a,
                        "their_lock",
                        None,
                    )
                } else {
                    self.progress_awaiting(&rec.swap_id, &rec.chain_a, "awaiting_lock", prev)
                }
            }
            (Role::Participant, Completed) => self.progress_confirming(
                &rec.swap_id,
                &rec.chain_a,
                rec.final_txid_a.clone()?,
                None,
                first_output_spk(rec.final_tx_a_hex.as_deref()),
                rec.n_a,
                "settlement",
                Some(rec.redeem_feerate_a),
            ),
            // Pre-Signed (handshake): leg A is broadcast the INSTANT the taker's
            // `accept` lands (the autopilot funds on that message), but the swap
            // sits in this state for two more relay round-trips (nonces, then
            // partial sigs) before `Signed`. Mirror v1's maker once the lock is
            // out: `our_lock · confs/n_a` while it buries, then an anchored
            // liveness wait — a stale "funding" here reads as "not committed yet"
            // (and narrate's accepted line even offered free cancel) while the
            // coins are already locked. No pointer yet = the fund really is
            // pending (locked wallet, retry) → keep the "funding" hint.
            (Role::Initiator, Accepted) => match rec.funding_a_txid.as_deref() {
                Some(txid_a) => {
                    let confs_a = self
                        .lock_confs(&rec.chain_a, txid_a, rec.funding_a_vout, leg_spk(true))
                        .unwrap_or(0);
                    // The taker will act at THEIR n_a (per-side, rc12 recut).
                    let taker_n_a = rec.their_n_a.unwrap_or(rec.n_a);
                    if confs_a < taker_n_a {
                        self.progress_confirming(
                            &rec.swap_id,
                            &rec.chain_a,
                            txid_a.to_string(),
                            rec.funding_a_vout,
                            leg_spk(true),
                            taker_n_a,
                            "our_lock",
                            None,
                        )
                    } else {
                        self.progress_awaiting_anchored(
                            &rec.swap_id,
                            &rec.chain_b,
                            "awaiting_lock",
                            confs_a - taker_n_a,
                        )
                    }
                }
                None => self.progress_awaiting(&rec.swap_id, &rec.chain_a, "funding", prev),
            },
            (Role::Participant, Accepted) => match &rec.funding_a_txid {
                Some(txid) => self.progress_confirming(
                    &rec.swap_id,
                    &rec.chain_a,
                    txid.clone(),
                    rec.funding_a_vout,
                    leg_spk(true),
                    rec.n_a,
                    "their_lock",
                    None,
                ),
                None => self.progress_awaiting(&rec.swap_id, &rec.chain_a, "awaiting_lock", prev),
            },
            // A broadcast refund burying — surface as securing (parity with the
            // redeem `settlement`). Each side refunds its OWN leg.
            (Role::Initiator, Refunded) => self.progress_confirming(
                &rec.swap_id,
                &rec.chain_a,
                rec.final_txid_a.clone()?,
                None,
                first_output_spk(rec.final_tx_a_hex.as_deref()),
                rec.n_a,
                "settlement",
                None,
            ),
            (Role::Participant, Refunded) => self.progress_confirming(
                &rec.swap_id,
                &rec.chain_b,
                rec.final_txid_b.clone()?,
                None,
                first_output_spk(rec.final_tx_b_hex.as_deref()),
                rec.n_b,
                "settlement",
                None,
            ),
            _ => None,
        }
    }

    /// Confirmations of a leg's funding lock, read the robust way: scan the
    /// unspent output by outpoint+spk (works even when the tx isn't in our
    /// wallet or, on regtest, txindex is off), falling back to a wallet
    /// `gettransaction` for our own spends. A DEAD pointer (the outpoint no
    /// longer exists) falls back to a scan by the HTLC script alone: the
    /// counterparty may have RBF-bumped their funding after telling us its
    /// txid — the lock lives on, byte-identical, at a new outpoint — and
    /// without the fallback the dock froze at "confirming 0/n" against a
    /// buried replacement until the depth-adoption in the drive arm caught up
    /// (the display twin of the 2026-08-05 own-leg pointer case; the script is
    /// swap-unique, so a script match IS the lock). `None` if the backend is
    /// unreachable; `0` while the output is unconfirmed or unseen. Used both for
    /// the determinate `confs/needed` lines and to anchor the liveness counts.
    fn lock_confs(
        &self,
        chain: &ChainRef,
        txid: &str,
        vout: Option<u32>,
        spk: Option<ScriptBuf>,
    ) -> Option<u32> {
        let backend = self.backend(chain).ok()?;
        let confs = match (vout, spk.as_ref()) {
            // A funding lock — usually the COUNTERPARTY's tx, so it isn't in our
            // wallet and (on regtest) txindex may be off, which makes
            // `tx_confirmations` blind to it. Scan the unspent output by
            // outpoint+spk instead, exactly as the tick does — while the lock is
            // unspent (the wait is live) this returns its depth.
            (Some(vout), Some(spk)) => {
                let by_pointer = bitcoin::Txid::from_str(txid).ok().and_then(|txid| {
                    backend
                        .get_txout(&OutPoint { txid, vout }, spk)
                        .ok()
                        .flatten()
                });
                match by_pointer {
                    Some(o) => o.confirmations,
                    // Pointer dead → re-find the lock by its script (post-RBF
                    // replacement). Fires only while the pointer is stale, the
                    // same per-tick cost class as the drive arms' own
                    // `locate_funding` fallback in exactly those states.
                    None => backend
                        .find_funding(spk)
                        .ok()
                        .flatten()
                        .map(|(_, o)| o.confirmations)
                        .unwrap_or(0),
                }
            }
            // Our own settlement tx is a wallet tx, so `gettransaction` finds it.
            _ => backend.tx_confirmations(txid, spk.as_ref()).unwrap_or(0),
        }
        .min(u64::from(u32::MAX)) as u32;
        Some(confs)
    }

    /// Like [`Engine::lock_confs`] for a funding outpoint, but preserving
    /// VISIBILITY: `None` when the outpoint isn't seen at all (not broadcast, or
    /// not yet propagated to our node), `Some(0)` while it sits in the mempool
    /// (`gettxout` includes the mempool), `Some(c)` once buried `c` deep. The v2
    /// maker's `Signed` phase needs the distinction — leg B's txid is known from
    /// accept, so only observation tells broadcast apart from not-yet.
    fn lock_seen_confs(
        &self,
        chain: &ChainRef,
        txid: &str,
        vout: Option<u32>,
        spk: Option<ScriptBuf>,
    ) -> Option<u32> {
        let backend = self.backend(chain).ok()?;
        let outpoint = OutPoint {
            txid: bitcoin::Txid::from_str(txid).ok()?,
            vout: vout?,
        };
        backend
            .get_txout(&outpoint, &spk?)
            .ok()
            .flatten()
            .map(|o| o.confirmations.min(u64::from(u32::MAX)) as u32)
    }

    /// A "confirming X/n" entry — a wait that is ours: the counterparty's lock
    /// burying (our gate before we act), or our own claim burying (settlement).
    /// `None` once `confs >= needed` (the leg is final, so the line disappears).
    fn progress_confirming(
        &self,
        swap_id: &str,
        chain: &ChainRef,
        txid: String,
        vout: Option<u32>,
        spk: Option<ScriptBuf>,
        needed: u32,
        watching: &str,
        feerate: Option<u64>,
    ) -> Option<SwapProgress> {
        let confs = self.lock_confs(chain, &txid, vout, spk)?;
        if confs >= needed {
            return None;
        }
        Some(SwapProgress {
            swap_id: swap_id.to_string(),
            watching: watching.into(),
            coin: coin_symbol(chain),
            confs,
            needed,
            blocks_elapsed: None,
            feerate_sat_vb: feerate,
            last_action: None,
            last_detail: None,
            updated_at: local_now(),
            awaiting_since_height: None,
        })
    }

    /// An "awaiting <counterparty action>" entry whose `blocks_elapsed` is
    /// anchored to an on-chain fact the caller computed (a lock's depth) rather
    /// than carried in the in-memory snapshot — so the count survives a restart.
    /// Used once the relevant lock is on-chain; the pre-lock waits (nothing
    /// on-chain to anchor to yet) still use [`Engine::progress_awaiting`].
    fn progress_awaiting_anchored(
        &self,
        swap_id: &str,
        chain: &ChainRef,
        watching: &str,
        blocks: u32,
    ) -> Option<SwapProgress> {
        Some(SwapProgress {
            swap_id: swap_id.to_string(),
            watching: watching.into(),
            coin: coin_symbol(chain),
            confs: 0,
            needed: 0,
            blocks_elapsed: Some(blocks),
            feerate_sat_vb: None,
            last_action: None,
            last_detail: None,
            updated_at: local_now(),
            awaiting_since_height: None,
        })
    }

    /// An "awaiting <counterparty action>" entry for the PRE-LOCK waits — no
    /// on-chain anchor exists yet (the counterparty hasn't locked), so the
    /// blocks-elapsed baseline is carried forward from the prior snapshot while
    /// the phase is unchanged. This count re-seeds to 0 on a restart; the
    /// lock/reveal waits avoid that via [`Engine::progress_awaiting_anchored`].
    fn progress_awaiting(
        &self,
        swap_id: &str,
        chain: &ChainRef,
        watching: &str,
        prev: &HashMap<String, SwapProgress>,
    ) -> Option<SwapProgress> {
        let tip = self
            .backend(chain)
            .ok()?
            .tip_height()
            .unwrap_or(0)
            .min(u64::from(u32::MAX)) as u32;
        let since = prev
            .get(swap_id)
            .filter(|p| p.watching == watching)
            .and_then(|p| p.awaiting_since_height)
            .unwrap_or(tip);
        Some(SwapProgress {
            swap_id: swap_id.to_string(),
            watching: watching.into(),
            coin: coin_symbol(chain),
            confs: 0,
            needed: 0,
            blocks_elapsed: Some(tip.saturating_sub(since)),
            feerate_sat_vb: None,
            last_action: None,
            last_detail: None,
            updated_at: local_now(),
            awaiting_since_height: Some(since),
        })
    }

    /// C8: abandon taker-side pending takes older than the handshake timeout.
    /// An abandoned take (maker committed elsewhere / vanished) would otherwise
    /// linger in our db forever — the only other clock on a take is the 24h
    /// offer TTL. Nothing is locked, so dropping it is safe; we just stop
    /// waiting on a dead handshake and emit a `take-timeout` event per drop.
    fn prune_stale_pending_takes(&self, events: &mut Vec<TickEvent>) -> Result<()> {
        let now = local_now();
        let window = pre_funding_timeout_secs();
        for (offer_id, _offer_json, created_at) in self.store.pending_takes_with_age()? {
            // Prune a take whose maker never followed through within the
            // pre-funding window — the abandoned handshake the timeout targets.
            if now.saturating_sub(created_at) >= window {
                self.store.remove_pending_take(&offer_id)?;
                // Report the truth: if inits DID arrive but failed processing,
                // say what failed instead of claiming "no init" (the misread
                // that cost the 2026-07-08 incident hours of transport
                // debugging). The last transient failure is recorded by the
                // init path under `take_last_error:<offer_id>`.
                let last_error_key = format!("take_last_error:{offer_id}");
                let detail = match self.store.meta_get(&last_error_key)? {
                    Some(err) => format!(
                        "no usable init within {window}s; abandoning pending take (last init failed: {err})"
                    ),
                    None => format!("no init within {window}s; abandoning pending take"),
                };
                let _ = self.store.meta_del(&last_error_key);
                events.push(TickEvent {
                    swap_id: offer_id.clone(),
                    action: "take-timeout".into(),
                    detail,
                });
            }
        }
        Ok(())
    }

    // ---- read-only follow evaluator for FOLLOWED swaps (§5) ---------------
    //
    // A followed record is another machine's swap (foreign scope, not adopted):
    // observed here read-only, NEVER driven or broadcast (the tick routes these
    // away from `tick_one`, and the broadcast belt is the backstop). The
    // evaluator persists newly-seen funding pointers (status only) so the dock's
    // progress line tracks the chain, and PURGES the record once the swap is
    // deep terminal — otherwise a followed row would linger forever (its local
    // state never advances). Everything is guarded: any chain error or ambiguity
    // leaves the record untouched (a lingering row is harmless — we drive
    // nothing), so a bug here can never delete a live swap's money.
    //
    // STATE_RECONSTRUCTION (docs/design/STATE_RECONSTRUCTION.md): every evaluation is
    // an idempotent reconstruction from chain ground truth. On a history-capable
    // backend ([`ChainBackend::spk_history`], Electrum) a leg classifies
    // front-to-back — including swaps that were ALREADY OVER when first
    // observed, which the old live-UTXO evaluation could never resolve (the
    // 2026-07-12 permanent-ghost field bug). History-less backends (Core-only,
    // tier L) keep the live evaluation plus the timelock age-out. There is no
    // history/live mode switch: a restart or observation gap converges on the
    // next tick.

    /// Observe one leg of a followed swap, chain-minimal:
    /// - a cached CONFIRMED spend costs one tip read;
    /// - a live recorded pointer costs one `get_txout`;
    /// - everything else costs one history classification, whose confirmed
    ///   spend result is cached (so it is paid once per transition);
    /// - tier L falls back to wallet evidence (#171, block-cadence
    ///   throttled) before the live scan.
    ///
    /// A freshly discovered funding outpoint(+height) is written to `hint_out`
    /// for the caller to persist (status-only). Never touches record state.
    #[allow(clippy::too_many_arguments)]
    fn follow_eval_leg(
        &self,
        swap_id: &str,
        leg: &str,
        chain: &ChainRef,
        spk: &ScriptBuf,
        amount: u64,
        created_at: u64,
        ptr_txid: &Option<String>,
        ptr_vout: Option<u32>,
        classify_spend: &dyn Fn(&[Vec<u8>]) -> crate::reconstruct::SpendKind,
        wallet_evidence: &dyn Fn() -> Option<crate::reconstruct::WalletEvidence>,
        hint_out: &mut Option<FollowLegHint>,
    ) -> LegVerdict {
        use crate::reconstruct::{classify_leg, LegClass, WalletEvidence};
        let Ok(backend) = self.backend(chain) else {
            return LegVerdict::Unknown;
        };
        // 0. Cached confirmed spend → depth refresh from the tip alone. The
        //    cache accelerates; the terminal purge re-verifies fresh.
        let cache_key = format!("{FOLLOW_SPEND_PREFIX}{swap_id}:{leg}");
        if let Ok(Some(json)) = self.store.meta_get(&cache_key) {
            if let Ok(c) = serde_json::from_str::<FollowSpendCache>(&json) {
                let Ok(tip) = backend.tip_height() else {
                    return LegVerdict::Unknown;
                };
                let confs = if c.height > 0 && tip >= c.height {
                    tip - c.height + 1
                } else {
                    0
                };
                return LegVerdict::Spent {
                    kind: c.kind,
                    spend_confs: confs,
                };
            }
        }
        // 1. Live pointer fast path — one UTXO read while the leg sits locked.
        if let (Some(txid), Some(vout)) = (ptr_txid.as_deref(), ptr_vout) {
            if let Ok(txid) = bitcoin::Txid::from_str(txid) {
                match backend.get_txout(&OutPoint { txid, vout }, spk) {
                    Ok(Some(info)) => {
                        return LegVerdict::FundedLive {
                            confs: info.confirmations,
                        }
                    }
                    Ok(None) => {} // spent (or reorged) — reconstruct below
                    Err(_) => return LegVerdict::Unknown,
                }
            }
        }
        // 2. Full reconstruction from script history — answers identically for
        //    an in-flight leg and one that was spent long before we looked.
        match classify_leg(&backend, spk, amount, classify_spend) {
            Ok(Some(LegClass::Unfunded)) => LegVerdict::Unfunded,
            Ok(Some(LegClass::Funded {
                outpoint,
                height,
                confs,
            })) => {
                *hint_out = Some(FollowLegHint {
                    txid: outpoint.txid.to_string(),
                    vout: outpoint.vout,
                    height: (height > 0).then_some(height),
                });
                LegVerdict::FundedLive { confs }
            }
            Ok(Some(LegClass::Spent(s))) => {
                *hint_out = Some(FollowLegHint {
                    txid: s.outpoint.txid.to_string(),
                    vout: s.outpoint.vout,
                    height: (s.funding_height > 0).then_some(s.funding_height),
                });
                if s.spend_height > 0 {
                    let cache = FollowSpendCache {
                        txid: s.spend_txid.clone(),
                        height: s.spend_height,
                        kind: s.kind,
                    };
                    if let Ok(json) = serde_json::to_string(&cache) {
                        let _ = self.store.meta_set(&cache_key, &json);
                    }
                }
                LegVerdict::Spent {
                    kind: s.kind,
                    spend_confs: s.spend_confs,
                }
            }
            // History classification never yields Vanished (that shape only
            // comes from wallet evidence) — but keep the compiler honest.
            Ok(Some(LegClass::Vanished { outpoint, .. })) => {
                *hint_out = Some(FollowLegHint {
                    txid: outpoint.txid.to_string(),
                    vout: outpoint.vout,
                    height: None,
                });
                LegVerdict::ResolvedNoDepth
            }
            // Tier L — no script index on any view. Wallet-assisted evidence
            // first (#171: the shared node wallet proves fundings we sent and
            // claims we received, even long-spent), throttled to block
            // cadence; then the live-only degradation, exactly the
            // pre-reconstruction behavior.
            Ok(None) => {
                let throttle_key = format!("{FOLLOW_WALLET_TIP_PREFIX}{swap_id}:{leg}");
                let tip = backend.tip_height().ok();
                let last_scanned = self
                    .store
                    .meta_get(&throttle_key)
                    .ok()
                    .flatten()
                    .and_then(|s| s.parse::<u64>().ok());
                if tip.is_some() && tip != last_scanned {
                    if let Some(ev) = wallet_evidence() {
                        match ev {
                            WalletEvidence::Spent(s) => {
                                *hint_out = Some(FollowLegHint {
                                    txid: s.outpoint.txid.to_string(),
                                    vout: s.outpoint.vout,
                                    height: (s.funding_height > 0).then_some(s.funding_height),
                                });
                                if s.spend_height > 0 {
                                    let cache = FollowSpendCache {
                                        txid: s.spend_txid.clone(),
                                        height: s.spend_height,
                                        kind: s.kind,
                                    };
                                    if let Ok(json) = serde_json::to_string(&cache) {
                                        let _ = self.store.meta_set(&cache_key, &json);
                                    }
                                }
                                return LegVerdict::Spent {
                                    kind: s.kind,
                                    spend_confs: s.spend_confs,
                                };
                            }
                            WalletEvidence::FundingPointer { outpoint, height } => {
                                *hint_out = Some(FollowLegHint {
                                    txid: outpoint.txid.to_string(),
                                    vout: outpoint.vout,
                                    height: (height > 0).then_some(height),
                                });
                                match backend.get_txout(&outpoint, spk) {
                                    Ok(Some(info)) => {
                                        return LegVerdict::FundedLive {
                                            confs: info.confirmations,
                                        }
                                    }
                                    // We PROVED the funding; the output is
                                    // gone → unambiguous spend. Recover the
                                    // spending tx by block scan (#212) for a
                                    // conclusive kind + depth; only when even
                                    // that can't see it does depth stay
                                    // unknowable (tip-drift buffer).
                                    Ok(None) => {
                                        if let Some(s) = self.scan_spent_leg(
                                            chain,
                                            &outpoint,
                                            spk,
                                            amount,
                                            height,
                                            created_at,
                                            classify_spend,
                                        ) {
                                            if s.spend_height > 0 {
                                                let cache = FollowSpendCache {
                                                    txid: s.spend_txid.clone(),
                                                    height: s.spend_height,
                                                    kind: s.kind,
                                                };
                                                if let Ok(json) = serde_json::to_string(&cache) {
                                                    let _ = self.store.meta_set(&cache_key, &json);
                                                }
                                            }
                                            return LegVerdict::Spent {
                                                kind: s.kind,
                                                spend_confs: s.spend_confs,
                                            };
                                        }
                                        return LegVerdict::ResolvedNoDepth;
                                    }
                                    Err(_) => return LegVerdict::Unknown,
                                }
                            }
                        }
                    }
                    if let Some(t) = tip {
                        let _ = self.store.meta_set(&throttle_key, &t.to_string());
                    }
                }
                if let (Some(txid), Some(vout)) = (ptr_txid.as_deref(), ptr_vout) {
                    // We reached here through `get_txout → None` on a pointer
                    // we once saw live — an unambiguous spend. Block-scan for
                    // the spending tx first (#212); the legacy tip-drift
                    // buffer stays the fallback when nothing is recoverable.
                    if let Ok(txid) = bitcoin::Txid::from_str(txid) {
                        let op = OutPoint { txid, vout };
                        if let Some(s) = self.scan_spent_leg(
                            chain,
                            &op,
                            spk,
                            amount,
                            0,
                            created_at,
                            classify_spend,
                        ) {
                            if s.spend_height > 0 {
                                let cache = FollowSpendCache {
                                    txid: s.spend_txid.clone(),
                                    height: s.spend_height,
                                    kind: s.kind,
                                };
                                if let Ok(json) = serde_json::to_string(&cache) {
                                    let _ = self.store.meta_set(&cache_key, &json);
                                }
                            }
                            return LegVerdict::Spent {
                                kind: s.kind,
                                spend_confs: s.spend_confs,
                            };
                        }
                    }
                    return LegVerdict::ResolvedNoDepth;
                }
                match backend.find_funding(spk) {
                    Ok(Some((op, info))) if info.value_sat == amount => {
                        let height = (info.confirmations > 0)
                            .then(|| backend.tip_height().ok())
                            .flatten()
                            .map(|tip| tip.saturating_sub(info.confirmations - 1));
                        *hint_out = Some(FollowLegHint {
                            txid: op.txid.to_string(),
                            vout: op.vout,
                            height,
                        });
                        LegVerdict::FundedLive {
                            confs: info.confirmations,
                        }
                    }
                    Ok(_) => LegVerdict::Unfunded,
                    Err(_) => LegVerdict::Unknown,
                }
            }
            Err(_) => LegVerdict::Unknown,
        }
    }

    /// Whether a followed swap is provably past every rational continuation:
    /// its LAST refund timelock plus a safety margin has passed on the
    /// laggiest responding view of BOTH chains (conservative purge clock —
    /// MTP is consensus-monotone, so a reorg cannot un-pass it by more than
    /// the margin). The wall-clock prefilter keeps the common case free of
    /// chain I/O.
    fn follow_aged_out(
        &self,
        chain_a: &ChainRef,
        chain_b: &ChainRef,
        t1: u32,
        t2: u32,
        needed_confs: u32,
    ) -> bool {
        let last_t = u64::from(t1.max(t2));
        let mut margin = 0u64;
        for chain in [chain_a, chain_b] {
            // An account chain adds no margin of its own: the day-long floor
            // of the UTXO leg dwarfs its finality time.
            if is_account_chain(chain) {
                continue;
            }
            let Ok(backend) = self.backend(chain) else {
                return false;
            };
            let p = backend.params();
            margin = margin.max(crate::reconstruct::age_out_margin_secs(
                p.network,
                needed_confs,
                p.target_spacing_secs,
            ));
        }
        if local_now() < last_t.saturating_add(margin) {
            return false; // cheap prefilter — no chain reads for young swaps
        }
        for chain in [chain_a, chain_b] {
            let clock = if is_account_chain(chain) {
                self.chain_clock(chain)
            } else {
                self.backend(chain).and_then(|b| b.tip_median_time_min())
            };
            match clock {
                Ok(now) if now >= last_t.saturating_add(margin) => {}
                _ => return false,
            }
        }
        true
    }

    /// Delete a followed record that reached a terminal decision: record row,
    /// legacy resolution memo and spend caches go; the `purged_foreign` memo
    /// stays so the swap's lingering relay snapshot never re-imports.
    fn purge_followed(
        &self,
        swap_id: &str,
        is_v2: bool,
        action: &str,
        detail: String,
    ) -> Result<TickEvent> {
        if is_v2 {
            self.store.delete_adaptor(swap_id)?;
        } else {
            self.store.delete(swap_id)?;
        }
        let _ = self
            .store
            .meta_del(&format!("{FOREIGN_RESOLVED_AT_PREFIX}{swap_id}"));
        let _ = self
            .store
            .meta_del(&format!("{FOLLOW_SPEND_PREFIX}{swap_id}:a"));
        let _ = self
            .store
            .meta_del(&format!("{FOLLOW_SPEND_PREFIX}{swap_id}:b"));
        let _ = self
            .store
            .meta_del(&format!("{FOLLOW_WALLET_TIP_PREFIX}{swap_id}:a"));
        let _ = self
            .store
            .meta_del(&format!("{FOLLOW_WALLET_TIP_PREFIX}{swap_id}:b"));
        self.store
            .meta_set(&format!("{PURGED_FOREIGN_PREFIX}{swap_id}"), "1")?;
        Ok(TickEvent {
            swap_id: swap_id.to_string(),
            action: action.into(),
            detail,
        })
    }

    /// The follower's terminal decision — a pure function of both legs'
    /// verdicts, shared verbatim by v1 and v2 so their behavior cannot
    /// diverge. Any inconclusive or anomalous leg parks the record untouched
    /// (harmless — we drive nothing); a live funded leg parks it EVEN past
    /// the age-out (visible money is the takeover-worthy case, never purged).
    #[allow(clippy::too_many_arguments)]
    /// Whether a FOLLOWED swap may terminally purge: OUR settlement leg is spent
    /// `n`-deep at ITS OWN confirmation target, not the counterparty's. On a
    /// cooperative redeem our leg is the one we RECEIVE (participant→A,
    /// initiator→B) at that leg's target; on a refund it's the one we FUNDED
    /// (participant→B, initiator→A) — mirrors `settlementLeg`/`leg_n` in the UI,
    /// so the row clears exactly when its "securing N/N" completes. Once ours is
    /// reorg-deep our money is final; the co-leg is already spent (the caller
    /// only reaches this over two non-live legs) so neither its depth NOR its own
    /// (possibly deeper) target is ours to wait on. A mixed redeem/refund (§7.4
    /// window) is ambiguous → gate on the SHALLOWER leg at the stricter target.
    /// Pure/testable.
    fn follow_purge_ok(
        role: Role,
        ka: &crate::reconstruct::SpendKind,
        kb: &crate::reconstruct::SpendKind,
        ca: u64,
        cb: u64,
        n_a: u32,
        n_b: u32,
    ) -> bool {
        use crate::reconstruct::SpendKind::*;
        let (our_confs, our_needed) = match (ka, kb) {
            (Redeem, Redeem) => {
                if role == Role::Participant {
                    (ca, n_a)
                } else {
                    (cb, n_b)
                }
            }
            (Refund, Refund) => {
                if role == Role::Participant {
                    (cb, n_b)
                } else {
                    (ca, n_a)
                }
            }
            _ => (ca.min(cb), n_a.max(n_b)),
        };
        our_confs >= u64::from(our_needed.max(1))
    }

    #[allow(clippy::too_many_arguments)]
    fn follow_settle(
        &self,
        swap_id: &str,
        is_v2: bool,
        role: Role,
        chain_a: &ChainRef,
        chain_b: &ChainRef,
        t1: u32,
        t2: u32,
        n_a: u32,
        n_b: u32,
        va: LegVerdict,
        vb: LegVerdict,
        fresh_verify: &dyn Fn() -> bool,
    ) -> Result<Option<TickEvent>> {
        use crate::reconstruct::SpendKind;
        use LegVerdict::*;
        // The age-out and tier-L / inconclusive fallbacks have no per-leg notion,
        // so they use the STRICTER of the two targets (conservative). The
        // our-leg purge below gates on the SPECIFIC leg's own target instead.
        let needed_confs = n_a.max(n_b);
        let needed = u64::from(needed_confs.max(1));
        // The tip-drift buffer counts blocks: on a swap with an account leg
        // it runs on the UTXO chain (an all-UTXO swap keeps chain A).
        let tip_chain = if is_account_chain(chain_a) {
            chain_b
        } else {
            chain_a
        };
        let inconclusive = |v: &LegVerdict| {
            matches!(v, Unknown)
                || matches!(
                    v,
                    Spent {
                        kind: SpendKind::Unknown,
                        ..
                    }
                )
        };
        // Unknown = chain error (retry later); Spent-with-unclassifiable-
        // witness = anomaly (never a terminal signal). Both also reset the
        // legacy tier-L buffer, exactly like the pre-reconstruction code.
        if inconclusive(&va) || inconclusive(&vb) {
            return self.purge_followed_if_deep(swap_id, tip_chain, needed_confs, false, is_v2);
        }
        if matches!(va, FundedLive { .. }) || matches!(vb, FundedLive { .. }) {
            return self.purge_followed_if_deep(swap_id, tip_chain, needed_confs, false, is_v2);
        }
        // Legs are now ∈ {Unfunded, Spent(redeem|refund), ResolvedNoDepth}.
        let resolved = |v: &LegVerdict| matches!(v, Spent { .. }) || matches!(v, ResolvedNoDepth);
        if resolved(&va) && resolved(&vb) {
            // Tier-L depth is unknowable → the legacy tip-drift buffer.
            if matches!(va, ResolvedNoDepth) || matches!(vb, ResolvedNoDepth) {
                return self.purge_followed_if_deep(swap_id, tip_chain, needed_confs, true, is_v2);
            }
            let (
                Spent {
                    spend_confs: ca,
                    kind: ka,
                },
                Spent {
                    spend_confs: cb,
                    kind: kb,
                },
            ) = (&va, &vb)
            else {
                unreachable!("resolved legs are Spent here");
            };
            // The follower's OWN money is safe once OUR settlement leg is spent
            // deep at its OWN target; the co-leg's depth (and its possibly deeper
            // target) is the COUNTERPARTY's concern, so we don't hold the row
            // hostage to it. (We never purge over LIVE money — the `FundedLive`
            // guard above already parked that case — so here the co-leg is spent.)
            if Self::follow_purge_ok(role, ka, kb, *ca, *cb, n_a, n_b) {
                // Reorg belt: the decision that DELETES re-derives fresh from
                // the chain (never from the cache) before acting.
                if !fresh_verify() {
                    return Ok(None);
                }
                let detail = match (ka, kb) {
                    (SpendKind::Redeem, SpendKind::Redeem) =>
                        "another machine's swap completed on-chain; removed from this machine's view",
                    (SpendKind::Refund, SpendKind::Refund) =>
                        "another machine's swap refunded on-chain; removed from this machine's view",
                    _ =>
                        "another machine's swap settled on-chain (mixed redeem/refund — §7.4 window, check history); removed from this machine's view",
                };
                return Ok(Some(self.purge_followed(
                    swap_id,
                    is_v2,
                    "followed-purged",
                    detail.into(),
                )?));
            }
            return Ok(None); // wait for spend depth
        }
        // At least one leg never funded: only the timelock age-out may end
        // this (any funded-and-spent co-leg must itself be deep first).
        let deep_ok = |v: &LegVerdict| match v {
            Spent { spend_confs, .. } => *spend_confs >= needed,
            Unfunded => true,
            _ => false,
        };
        if deep_ok(&va)
            && deep_ok(&vb)
            && self.follow_aged_out(chain_a, chain_b, t1, t2, needed_confs)
        {
            return Ok(Some(self.purge_followed(
                swap_id,
                is_v2,
                "followed-aged-out",
                "another machine's swap is past every timelock with no funds on-chain; removed from this machine's view"
                    .into(),
            )?));
        }
        Ok(None)
    }

    /// Wallet-assisted evidence for one leg (#171): what the shared node
    /// wallet's own history proves. POSITIVE-ONLY — used to establish that a
    /// funding/spend happened, never that one didn't. `None` on any
    /// inconclusiveness (no wallet on this coin, scan too large, chain
    /// error). The scan is bounded to the swap's era: blocks since
    /// `created_at` plus a day of slack.
    fn wallet_leg_evidence(
        &self,
        chain: &ChainRef,
        spk: &ScriptBuf,
        amount: u64,
        created_at: u64,
        classify_spend: &dyn Fn(&[Vec<u8>]) -> crate::reconstruct::SpendKind,
        claim_probe: &dyn Fn(&bitcoin::Transaction, usize) -> bool,
    ) -> Option<crate::reconstruct::WalletEvidence> {
        let backend = self.backend(chain).ok()?;
        let tip = backend.tip_height().ok()?;
        let spacing = u64::from(backend.params().target_spacing_secs.max(1));
        let blocks = local_now().saturating_sub(created_at) / spacing + 144;
        let since = tip.saturating_sub(blocks);
        let txs = backend.wallet_txs_since(since).ok()??;
        crate::reconstruct::classify_leg_wallet(&txs, tip, spk, amount, classify_spend, claim_probe)
    }

    /// Map wallet evidence onto a [`LegClass`], resolving the one open
    /// question a funding pointer leaves: is the output still live? A
    /// vanished pointer is an unambiguous spend with unknowable depth.
    fn wallet_evidence_class(
        &self,
        chain: &ChainRef,
        spk: &ScriptBuf,
        evidence: crate::reconstruct::WalletEvidence,
    ) -> Option<crate::reconstruct::LegClass> {
        use crate::reconstruct::{LegClass, WalletEvidence};
        match evidence {
            WalletEvidence::Spent(s) => Some(LegClass::Spent(s)),
            WalletEvidence::FundingPointer { outpoint, height } => {
                match self.backend(chain).ok()?.get_txout(&outpoint, spk) {
                    Ok(Some(info)) => Some(LegClass::Funded {
                        outpoint,
                        height,
                        confs: info.confirmations,
                    }),
                    Ok(None) => Some(LegClass::Vanished {
                        outpoint,
                        funding_height: height,
                    }),
                    Err(_) => None,
                }
            }
        }
    }

    /// Tier-L spend recovery for one leg: when no script-index view exists but
    /// the funding OUTPOINT is known, recover the spending tx by scanning the
    /// mempool/blocks ([`crate::reconstruct::classify_spent_by_scan`] over
    /// [`ChainBackend::find_spend_tx`] — the same lookup the live driver uses
    /// to extract a counterparty's reveal). The scan floor is the recorded
    /// funding height when we have one; otherwise (a followed snapshot taken
    /// before the leg confirmed) the swap's age in blocks plus a reorg margin.
    /// A per-outpoint watermark keeps the reconcile retry cadence incremental:
    /// each empty scan advances it to the tip, and the next resumes just below
    /// it (6-block overlap so a mempool-then-mined spend is never missed).
    #[allow(clippy::too_many_arguments)]
    fn scan_spent_leg(
        &self,
        chain: &ChainRef,
        outpoint: &OutPoint,
        spk: &ScriptBuf,
        amount_sat: u64,
        funding_height: u64,
        created_at: u64,
        classify: &dyn Fn(&[Vec<u8>]) -> crate::reconstruct::SpendKind,
    ) -> Option<crate::reconstruct::SpentLeg> {
        let backend = self.backend(chain).ok()?;
        let tip = backend.tip_height().ok()?;
        let base = if funding_height > 0 {
            funding_height
        } else {
            let spacing = u64::from(backend.params().target_spacing_secs.max(1));
            let blocks = local_now().saturating_sub(created_at) / spacing + 144;
            tip.saturating_sub(blocks)
        };
        let key = format!("{}:{}:{}", chain.coin_id, outpoint.txid, outpoint.vout);
        let floor = self
            .scan_tips
            .lock()
            .ok()
            .and_then(|marks| marks.get(&key).map(|mark| mark.saturating_sub(6)))
            .map_or(base, |resume| resume.max(base));
        let found = crate::reconstruct::classify_spent_by_scan(
            &backend,
            outpoint,
            spk,
            amount_sat,
            funding_height,
            floor,
            classify,
        )
        .ok()?;
        if found.is_none() {
            if let Ok(mut marks) = self.scan_tips.lock() {
                marks.insert(key, tip);
            }
        }
        found
    }

    /// Combine tier-L wallet evidence with the block-scan fallback: a
    /// conclusive wallet `Spent` (or a live `Funded`) stands as-is; otherwise,
    /// when a funding outpoint is known — from the wallet's `Vanished` pointer
    /// or the record's own — try to upgrade it to a conclusive `Spent` by
    /// scanning for the spending tx. This is what lets a swap whose co-leg was
    /// settled by the COUNTERPARTY (never a wallet tx on any of our machines)
    /// still classify on a script-index-less node. Falls back to whatever the
    /// wallet said (possibly nothing) when no spend is visible.
    fn scan_upgrade_leg(
        &self,
        chain: &ChainRef,
        spk: &ScriptBuf,
        amount: u64,
        created_at: u64,
        classify: &dyn Fn(&[Vec<u8>]) -> crate::reconstruct::SpendKind,
        wallet_class: Option<crate::reconstruct::LegClass>,
        record_ptr: Option<(OutPoint, u64)>,
    ) -> Option<crate::reconstruct::LegClass> {
        use crate::reconstruct::LegClass;
        match wallet_class {
            Some(LegClass::Spent(_)) | Some(LegClass::Funded { .. }) => wallet_class,
            other => {
                let ptr = match &other {
                    Some(LegClass::Vanished {
                        outpoint,
                        funding_height,
                    }) => Some((*outpoint, *funding_height)),
                    _ => record_ptr,
                };
                if let Some((op, funding_height)) = ptr {
                    if let Some(spent) = self.scan_spent_leg(
                        chain,
                        &op,
                        spk,
                        amount,
                        funding_height,
                        created_at,
                        classify,
                    ) {
                        return Some(LegClass::Spent(spent));
                    }
                    // No spend visible. A RECORD pointer whose output is still
                    // LIVE (right script, right amount) is a conclusive
                    // `Funded` — parity with the wallet FundingPointer path and
                    // with what a script-indexed view reports — so a mid-swap
                    // tier-L reconcile concludes "provably in flight" (and
                    // stops re-running) instead of staying pending until
                    // settlement and then preempting the driver's own
                    // completion event. Skipped after a wallet `Vanished`
                    // (liveness was just checked and the output is gone).
                    if other.is_none() {
                        if let Ok(backend) = self.backend(chain) {
                            if let Ok(Some(info)) = backend.get_txout(&op, spk) {
                                if info.value_sat == amount {
                                    return Some(LegClass::Funded {
                                        outpoint: op,
                                        height: funding_height,
                                        confs: info.confirmations,
                                    });
                                }
                            }
                        }
                    }
                }
                other
            }
        }
    }

    /// Fresh (cache-free) classification of a v1 record's two legs from chain
    /// history. `None` on any inconclusiveness — handshake incomplete, no
    /// history-capable view (tier L), chain error.
    fn classify_v1_legs(
        &self,
        rec: &SwapRecord,
    ) -> Option<(crate::reconstruct::LegClass, crate::reconstruct::LegClass)> {
        let params = self.swap_params(rec).ok()?;
        let a = self.classify_v1_utxo_leg(rec, 'a', &params.htlc_a().ok()?)?;
        let b = self.classify_v1_utxo_leg(rec, 'b', &params.htlc_b().ok()?)?;
        Some((a, b))
    }

    /// One UTXO leg of a v1 record, classified from chain history. Leg-local:
    /// it needs only that leg's HTLC, so it also serves the UTXO leg of a swap
    /// whose other leg is an account coin. `None` on any inconclusiveness.
    fn classify_v1_utxo_leg(
        &self,
        rec: &SwapRecord,
        leg: char,
        htlc: &crate::htlc::Htlc,
    ) -> Option<crate::reconstruct::LegClass> {
        use crate::reconstruct::{classify_leg, classify_v1_spend};
        let hash_h = parse_hash(&rec.hash_h).ok()?;
        let classify = |w: &[Vec<u8>]| classify_v1_spend(w, &hash_h);
        let (chain, amount, txid, vout, height) = match leg {
            'a' => (
                &rec.chain_a,
                rec.amount_a,
                &rec.htlc_a_txid,
                rec.htlc_a_vout,
                &rec.htlc_a_height,
            ),
            'b' => (
                &rec.chain_b,
                rec.amount_b,
                &rec.htlc_b_txid,
                rec.htlc_b_vout,
                &rec.htlc_b_height,
            ),
            _ => return None,
        };
        let ptr = (|| {
            let txid = bitcoin::Txid::from_str(txid.as_deref()?).ok()?;
            Some((OutPoint { txid, vout: vout? }, height.unwrap_or(0)))
        })();
        let spk = htlc.script_pubkey();
        match classify_leg(&self.backend(chain).ok()?, &spk, amount, &classify) {
            Ok(Some(c)) => Some(c),
            // Tier L → wallet-assisted (#171): a v1 claim/refund of our
            // leg reveals the exact witness script we can rebuild — then
            // the block-scan fallback for spends no wallet can see.
            Ok(None) => {
                let ws = htlc.witness_script();
                let probe = |tx: &bitcoin::Transaction, idx: usize| {
                    spend_items(&tx.input[idx])
                        .and_then(|items| items.last().map(|w| w == ws.as_bytes()))
                        .unwrap_or(false)
                };
                let wallet_class = self
                    .wallet_leg_evidence(chain, &spk, amount, rec.created_at, &classify, &probe)
                    .and_then(|ev| self.wallet_evidence_class(chain, &spk, ev));
                self.scan_upgrade_leg(
                    chain,
                    &spk,
                    amount,
                    rec.created_at,
                    &classify,
                    wallet_class,
                    ptr,
                )
            }
            Err(_) => None,
        }
    }

    /// Fresh classification of a v2 record's two legs — see
    /// [`Engine::classify_v1_legs`]. Witness classification is per-leg (each
    /// leg has its own refund tapleaf).
    fn classify_v2_legs(
        &self,
        rec: &AdaptorSwapRecord,
    ) -> Option<(crate::reconstruct::LegClass, crate::reconstruct::LegClass)> {
        use crate::reconstruct::{classify_leg, classify_v2_spend, LegClass};
        let secp = bitcoin::secp256k1::Secp256k1::new();
        let p = self.adaptor_params(rec).ok()?;
        let leg_a = p.leg_a(&secp).ok()?;
        let leg_b = p.leg_b(&secp).ok()?;
        let spk_a = leg_a.script_pubkey(&secp).ok()?;
        let spk_b = leg_b.script_pubkey(&secp).ok()?;
        let refund_a = leg_a.refund_script();
        let refund_b = leg_b.refund_script();
        // Wallet-probe context (#171): a v2 refund reveals its leaf script;
        // a cooperative key-path claim is recognized by sweeping to the
        // record's per-swap negotiated sweep address.
        let sweep_spk = |chain: &ChainRef, addr: &Option<String>| -> Option<ScriptBuf> {
            let addr = addr.as_deref()?;
            self.backend(chain).ok()?.params().parse_address(addr).ok()
        };
        let sweep_a = sweep_spk(&rec.chain_a, &rec.sweep_a);
        let sweep_b = sweep_spk(&rec.chain_b, &rec.sweep_b);
        let leg = |chain: &ChainRef,
                   spk: &ScriptBuf,
                   amount: u64,
                   refund_script: &ScriptBuf,
                   sweep: &Option<ScriptBuf>,
                   ptr: Option<(OutPoint, u64)>|
         -> Option<LegClass> {
            let classify = |w: &[Vec<u8>]| classify_v2_spend(w, refund_script);
            match classify_leg(&self.backend(chain).ok()?, spk, amount, &classify) {
                Ok(Some(c)) => Some(c),
                Ok(None) => {
                    let probe = |tx: &bitcoin::Transaction, idx: usize| {
                        let win = &tx.input[idx].witness;
                        match win.len() {
                            1 => {
                                win.nth(0)
                                    .map(|s| s.len() == 64 || s.len() == 65)
                                    .unwrap_or(false)
                                    && sweep
                                        .as_ref()
                                        .map(|s| tx.output.iter().any(|o| &o.script_pubkey == s))
                                        .unwrap_or(false)
                            }
                            3 => win
                                .nth(1)
                                .map(|s| s == refund_script.as_bytes())
                                .unwrap_or(false),
                            _ => false,
                        }
                    };
                    let wallet_class = self
                        .wallet_leg_evidence(chain, spk, amount, rec.created_at, &classify, &probe)
                        .and_then(|ev| self.wallet_evidence_class(chain, spk, ev));
                    self.scan_upgrade_leg(
                        chain,
                        spk,
                        amount,
                        rec.created_at,
                        &classify,
                        wallet_class,
                        ptr,
                    )
                }
                Err(_) => None,
            }
        };
        let ptr = |txid: &Option<String>,
                   vout: Option<u32>,
                   height: &Option<u64>|
         -> Option<(OutPoint, u64)> {
            let txid = bitcoin::Txid::from_str(txid.as_deref()?).ok()?;
            Some((OutPoint { txid, vout: vout? }, height.unwrap_or(0)))
        };
        let a = leg(
            &rec.chain_a,
            &spk_a,
            rec.amount_a,
            &refund_a,
            &sweep_a,
            ptr(
                &rec.funding_a_txid,
                rec.funding_a_vout,
                &rec.funding_a_height,
            ),
        )?;
        let b = leg(
            &rec.chain_b,
            &spk_b,
            rec.amount_b,
            &refund_b,
            &sweep_b,
            ptr(
                &rec.funding_b_txid,
                rec.funding_b_vout,
                &rec.funding_b_height,
            ),
        )?;
        Some((a, b))
    }

    /// Do freshly classified legs PROVE the swap is over? Every funded leg
    /// must be spent through a classifiable witness and finality-deep; a
    /// never-funded leg additionally needs the timelock age-out (a young
    /// swap's empty leg may simply not be funded YET).
    #[allow(clippy::too_many_arguments)]
    fn legs_prove_resolved(
        &self,
        chain_a: &ChainRef,
        chain_b: &ChainRef,
        t1: u32,
        t2: u32,
        needed_confs: u32,
        a: &crate::reconstruct::LegClass,
        b: &crate::reconstruct::LegClass,
    ) -> bool {
        use crate::reconstruct::{LegClass, SpendKind};
        let needed = u64::from(needed_confs.max(1));
        let settled = |c: &LegClass| match c {
            LegClass::Spent(s) => s.kind != SpendKind::Unknown && s.spend_confs >= needed,
            LegClass::Unfunded => true,
            // A vanished funding is certainly spent, but with no spending tx
            // its depth (and kind) are unknowable — never PROOF of resolution
            // (the follower's tip-drift buffer handles it instead).
            LegClass::Funded { .. } | LegClass::Vanished { .. } => false,
        };
        if !(settled(a) && settled(b)) {
            return false;
        }
        let any_unfunded = matches!(a, LegClass::Unfunded) || matches!(b, LegClass::Unfunded);
        !any_unfunded || self.follow_aged_out(chain_a, chain_b, t1, t2, needed_confs)
    }

    /// Best-effort: is this snapshot's swap already settled on-chain? Any
    /// inconclusiveness reads as "no" — the caller imports/keeps the record
    /// and the follow evaluator decides on later ticks.
    fn rescued_record_resolved(&self, rec: &RescuedRecord) -> bool {
        match rec {
            RescuedRecord::V1(r) => self.classify_v1_legs(r).is_some_and(|(a, b)| {
                self.legs_prove_resolved(
                    &r.chain_a,
                    &r.chain_b,
                    r.t1,
                    r.t2,
                    r.n_a.max(r.n_b).max(1),
                    &a,
                    &b,
                )
            }),
            RescuedRecord::V2(r) => self.classify_v2_legs(r).is_some_and(|(a, b)| {
                self.legs_prove_resolved(
                    &r.chain_a,
                    &r.chain_b,
                    r.t1,
                    r.t2,
                    r.n_a.max(r.n_b).max(1),
                    &a,
                    &b,
                )
            }),
        }
    }

    // ---- adoption fast-forward (docs/design/STATE_RECONSTRUCTION.md §5.2) --------
    //
    // A snapshot freezes the record at accept (v1) / Signed (v2); a takeover
    // or #54 rescue that adopts it long after may be adopting a swap whose
    // chain reality has moved on — funded, revealed, or entirely settled. The
    // driver's arms act on `rec.state`, so the ONE-SHOT mapping below aligns
    // it with a fresh reconstruction before the first driving tick. It is
    // conservative by construction: state only ever moves FORWARD, only on
    // conclusive classifications, and any inconclusiveness (tier L, chain
    // error) changes nothing — the drive arms' own self-heal seams (leg
    // rediscovery, locate-first funding, the new historical fund guards)
    // remain the backstop.

    /// Fast-forward a v1 record to its chain reality at adoption. Returns a
    /// human-readable note when something moved.
    fn fast_forward_v1(&self, rec: &mut SwapRecord) -> Option<String> {
        use crate::reconstruct::{LegClass, SpendKind};
        if matches!(
            rec.state,
            State::Completed | State::Refunded | State::Aborted
        ) {
            return None; // terminal history is never touched
        }
        let (a, b) = self.classify_v1_legs(rec)?;
        // Adopt pointers/heights from the reconstruction (fresh chain truth).
        let adopt = |class: &LegClass,
                     txid: &mut Option<String>,
                     vout: &mut Option<u32>,
                     height: &mut Option<u64>| {
            let (op, h) = match class {
                LegClass::Funded {
                    outpoint, height, ..
                } => (outpoint, *height),
                LegClass::Spent(s) => (&s.outpoint, s.funding_height),
                LegClass::Vanished {
                    outpoint,
                    funding_height,
                } => (outpoint, *funding_height),
                LegClass::Unfunded => return,
            };
            *txid = Some(op.txid.to_string());
            *vout = Some(op.vout);
            *height = (h > 0).then_some(h).or(*height);
        };
        adopt(
            &a,
            &mut rec.htlc_a_txid,
            &mut rec.htlc_a_vout,
            &mut rec.htlc_a_height,
        );
        adopt(
            &b,
            &mut rec.htlc_b_txid,
            &mut rec.htlc_b_vout,
            &mut rec.htlc_b_height,
        );
        let rank = |s: State| match s {
            State::Created => 0,
            State::Accepted => 1,
            State::FundedA => 2,
            State::FundedB => 3,
            State::RedeemedB => 4,
            State::Completed | State::Refunded | State::Aborted => 5,
        };
        let conclusive = |s: &crate::reconstruct::SpentLeg| s.kind != SpendKind::Unknown;
        // Our own settled spend becomes our `final_*` so the existing
        // confirmation nurses converge on it (never clobber local data).
        let adopt_final = |rec: &mut SwapRecord, s: &crate::reconstruct::SpentLeg| {
            if rec.final_txid.is_none() {
                rec.final_txid = Some(s.spend_txid.clone());
                rec.final_tx_hex = Some(s.spend_tx_hex.clone());
            }
        };
        let target: Option<(State, String)> = match (&a, &b) {
            (LegClass::Spent(sa), LegClass::Spent(sb))
                if conclusive(sa)
                    && conclusive(sb)
                    && sa.spend_confs >= 1
                    && sb.spend_confs >= 1 =>
            {
                let (state, ours, detail) = Self::v1_settled_terminal(rec.role, sa, sb);
                if ours.is_none()
                    && !Self::follow_purge_ok(
                        rec.role,
                        &sa.kind,
                        &sb.kind,
                        sa.spend_confs,
                        sb.spend_confs,
                        rec.n_a,
                        rec.n_b,
                    )
                {
                    return None;
                }
                if let Some(ours) = ours {
                    adopt_final(rec, ours);
                } else {
                    rec.final_txid = None;
                    rec.final_tx_hex = None;
                    rec.settled = true;
                    rec.settlement_loss = true;
                }
                Some((state, detail))
            }
            (LegClass::Funded { .. }, LegClass::Spent(sb)) if sb.kind == SpendKind::Redeem => {
                match rec.role {
                    // The preimage is public — the FundedB arm extracts it and
                    // claims leg A on the next tick.
                    Role::Participant => Some((
                        State::FundedB,
                        "leg B redeemed — preimage on chain; resuming the leg-A claim".into(),
                    )),
                    // Our (past incarnation's) reveal: nurse it to depth.
                    Role::Initiator if sb.spend_confs >= 1 => {
                        adopt_final(rec, sb);
                        Some((
                            State::RedeemedB,
                            "our leg-B redeem is on-chain; resuming confirmation watch".into(),
                        ))
                    }
                    Role::Initiator => None,
                }
            }
            (LegClass::Spent(sa), LegClass::Funded { .. })
                if sa.kind == SpendKind::Refund && rec.role == Role::Participant =>
            {
                // Alice refunded leg A while our leg B sits locked — the
                // FundedB arm reclaims it after T2.
                Some((
                    State::FundedB,
                    "leg A refunded by the counterparty; resuming the leg-B refund watch".into(),
                ))
            }
            (LegClass::Funded { .. }, LegClass::Funded { .. }) => {
                Some((State::FundedB, "both legs are funded on-chain".into()))
            }
            (LegClass::Funded { .. }, LegClass::Unfunded) => {
                Some((State::FundedA, "leg A is funded on-chain".into()))
            }
            _ => None,
        };
        let (state, note) = target?;
        if rank(state) > rank(rec.state) {
            rec.state = state;
            return Some(format!("fast-forwarded to {state:?}: {note}"));
        }
        None
    }

    /// Fast-forward a v2 record to its chain reality at adoption. v2's drive
    /// arms all key off `Signed`, so in-flight records are left there (only
    /// pointers/heights are adopted) — the mapping only jumps to the
    /// post-broadcast nurse states and terminals.
    fn fast_forward_v2(&self, rec: &mut AdaptorSwapRecord) -> Option<String> {
        use crate::reconstruct::{LegClass, SpendKind};
        if matches!(
            rec.state,
            AdaptorState::Completed | AdaptorState::Refunded | AdaptorState::Aborted
        ) {
            return None;
        }
        let (a, b) = self.classify_v2_legs(rec)?;
        let adopt = |class: &LegClass,
                     txid: &mut Option<String>,
                     vout: &mut Option<u32>,
                     height: &mut Option<u64>| {
            let (op, h) = match class {
                LegClass::Funded {
                    outpoint, height, ..
                } => (outpoint, *height),
                LegClass::Spent(s) => (&s.outpoint, s.funding_height),
                LegClass::Vanished {
                    outpoint,
                    funding_height,
                } => (outpoint, *funding_height),
                LegClass::Unfunded => return,
            };
            *txid = Some(op.txid.to_string());
            *vout = Some(op.vout);
            *height = (h > 0).then_some(h).or(*height);
        };
        adopt(
            &a,
            &mut rec.funding_a_txid,
            &mut rec.funding_a_vout,
            &mut rec.funding_a_height,
        );
        adopt(
            &b,
            &mut rec.funding_b_txid,
            &mut rec.funding_b_vout,
            &mut rec.funding_b_height,
        );
        let rank = |s: AdaptorState| match s {
            AdaptorState::Created => 0,
            AdaptorState::Accepted => 1,
            AdaptorState::Signed => 3,
            AdaptorState::RedeemedB => 6,
            AdaptorState::Completed | AdaptorState::Refunded | AdaptorState::Aborted => 7,
        };
        let conclusive = |s: &crate::reconstruct::SpentLeg| s.kind != SpendKind::Unknown;
        let target: Option<(AdaptorState, String)> = match (&a, &b) {
            (LegClass::Spent(sa), LegClass::Spent(sb))
                if conclusive(sa)
                    && conclusive(sb)
                    && sa.spend_confs >= 1
                    && sb.spend_confs >= 1 =>
            {
                let (state, ours_is_a, ours, detail) = Self::v2_settled_terminal(rec.role, sa, sb);
                if ours.is_none()
                    && !Self::follow_purge_ok(
                        rec.role,
                        &sa.kind,
                        &sb.kind,
                        sa.spend_confs,
                        sb.spend_confs,
                        rec.n_a,
                        rec.n_b,
                    )
                {
                    return None;
                }
                Self::v2_adopt_final(rec, ours_is_a, ours);
                Some((state, detail))
            }
            (LegClass::Funded { .. }, LegClass::Spent(sb))
                if sb.kind == SpendKind::Redeem
                    && rec.role == Role::Initiator
                    && sb.spend_confs >= 1 =>
            {
                // Our (past incarnation's) reveal — nurse it to depth; the
                // participant twin stays `Signed` (its claim arm extracts `t`
                // from the pointer this fast-forward just persisted).
                if rec.final_txid_b.is_none() {
                    rec.final_txid_b = Some(sb.spend_txid.clone());
                    rec.final_tx_b_hex = Some(sb.spend_tx_hex.clone());
                }
                Some((
                    AdaptorState::RedeemedB,
                    "our leg-B redeem is on-chain; resuming confirmation watch".into(),
                ))
            }
            _ => None,
        };
        let (state, note) = target?;
        if rank(state) > rank(rec.state) {
            rec.state = state;
            return Some(format!("fast-forwarded to {state:?}: {note}"));
        }
        None
    }

    // ---- driver reconcile-before-drive (#201) -----------------------------
    //
    // On every restart/resume, a DRIVEN swap must first derive its true status
    // from chain, then continue driving — never drive forward from persisted
    // state alone. The observer/follow path always had this (follow_one →
    // classify → follow_settle); the driver did not, so an owner restarted
    // after a same-seed standby settled its swap lingered forever on a stale
    // state (and armed a refund against an already-spent leg). The reconcile
    // pass below closes that gap by reusing the SAME classification
    // (`classify_v1_legs`/`classify_v2_legs`) and the SAME depth gate
    // (`follow_purge_ok`) as the follower — one source of chain truth — but
    // maps the verdicts onto the LOCAL record (a terminal-state write, the
    // follower purges instead). Cadence: once per swap per process start
    // (resume), plus whenever a drive arm's fast UTXO read finds its tracked
    // leg unexpectedly gone (`request_reconcile`) — so the full classification
    // is never paid every tick in steady state. Zero broadcasts by
    // construction: it only reads chain and writes record status.

    /// Whether `swap_id` still owes a chain reconciliation (#201).
    fn reconcile_pending(&self, swap_id: &str) -> bool {
        self.reconciled
            .lock()
            .map(|s| !s.contains(swap_id))
            .unwrap_or(false)
    }

    /// Record that `swap_id`'s driven record now matches chain reality
    /// conclusively (terminal written, or provably still in flight).
    fn mark_reconciled(&self, swap_id: &str) {
        if let Ok(mut s) = self.reconciled.lock() {
            s.insert(swap_id.to_string());
        }
    }

    /// Re-arm the reconcile pass for `swap_id` — called by the drive arms when
    /// a leg they track unexpectedly vanished from the UTXO set (spent by a
    /// same-seed machine while we were down, or reorged out — only a fresh
    /// classification can tell the two apart, and the arms must never act
    /// blind on either).
    fn request_reconcile(&self, swap_id: &str) {
        if let Ok(mut s) = self.reconciled.lock() {
            s.remove(swap_id);
        }
    }

    /// The terminal a v1 record reaches once BOTH legs are conclusively spent
    /// — the single settled-swap matrix, shared by the adoption fast-forward
    /// and the driver reconcile so the two can never drift. Completion requires
    /// OUR claim leg to be redeemed. A mixed pair can leave us with neither a
    /// claim nor a refund: represent that terminal loss as Refunded with no
    /// own settlement transaction and an explicit loss detail.
    /// `ours` is OUR settlement spend (initiator claims leg B /
    /// refunds leg A; participant claims leg A / refunds leg B — the same
    /// role→leg mapping as [`Engine::follow_purge_ok`]), adopted as `final_tx`
    /// so the confirmation nurse converges on it. Pure/testable.
    fn v1_settled_terminal<'a>(
        role: Role,
        sa: &'a crate::reconstruct::SpentLeg,
        sb: &'a crate::reconstruct::SpentLeg,
    ) -> (State, Option<&'a crate::reconstruct::SpentLeg>, String) {
        use crate::reconstruct::SpendKind;
        let (claim, refund) = match role {
            Role::Initiator => (sb, sa),
            Role::Participant => (sa, sb),
        };
        let (state, ours) = if claim.kind == SpendKind::Redeem {
            (State::Completed, Some(claim))
        } else if refund.kind == SpendKind::Refund {
            (State::Refunded, Some(refund))
        } else {
            (State::Refunded, None)
        };
        let mixed = if sa.kind != sb.kind {
            " (mixed redeem/refund — §7.4 window, check history)"
        } else {
            ""
        };
        (
            state,
            ours,
            format!(
                "both legs settled on-chain (A {:?}, B {:?}){mixed}{}",
                sa.kind,
                sb.kind,
                if ours.is_none() {
                    "; loss: counterparty claimed our funding and refunded our claim leg"
                } else {
                    ""
                }
            ),
        )
    }

    /// v2 twin of [`Engine::v1_settled_terminal`]. v2 keeps per-leg `final_*`
    /// fields, so it also returns WHICH leg our settlement spend lives on.
    fn v2_settled_terminal<'a>(
        role: Role,
        sa: &'a crate::reconstruct::SpentLeg,
        sb: &'a crate::reconstruct::SpentLeg,
    ) -> (
        AdaptorState,
        bool,
        Option<&'a crate::reconstruct::SpentLeg>,
        String,
    ) {
        let (state, ours, detail) = Self::v1_settled_terminal(role, sa, sb);
        let completed = state == State::Completed;
        let ours_is_a = (role == Role::Participant) == completed;
        let state = if completed {
            AdaptorState::Completed
        } else {
            AdaptorState::Refunded
        };
        (state, ours_is_a, ours, detail)
    }

    /// Adopt our settlement spend into a v2 record's per-leg `final_*` fields
    /// replacing a losing local candidate — shared by fast-forward and reconcile.
    fn v2_adopt_final(
        rec: &mut AdaptorSwapRecord,
        ours_is_a: bool,
        ours: Option<&crate::reconstruct::SpentLeg>,
    ) {
        rec.settlement_loss = ours.is_none();
        let Some(ours) = ours else {
            rec.final_txid_a = None;
            rec.final_tx_a_hex = None;
            rec.final_txid_b = None;
            rec.final_tx_b_hex = None;
            rec.settled = true;
            return;
        };
        if ours_is_a {
            rec.final_txid_a = Some(ours.spend_txid.clone());
            rec.final_tx_a_hex = Some(ours.spend_tx_hex.clone());
        } else {
            rec.final_txid_b = Some(ours.spend_txid.clone());
            rec.final_tx_b_hex = Some(ours.spend_tx_hex.clone());
        }
    }

    /// #201: derive a driven v1 record's true status from chain before the
    /// drive arms act on it. `Some(event)` = the record was reconciled to a
    /// terminal (skip driving this tick); `None` = keep driving — either the
    /// swap is provably in flight (marked reconciled) or the view was
    /// inconclusive/shallow (stays pending, retried next tick — the arms'
    /// own guards make driving meanwhile harmless).
    ///
    /// Reorg safety: a terminal is written only when OUR settlement leg is
    /// spent deep at ITS OWN confirmation target ([`Engine::follow_purge_ok`],
    /// the follower's purge gate verbatim). `classify_v1_legs` is cache-free —
    /// every call is already the fresh, reorg-belt-grade read `follow_settle`
    /// demands before ITS terminal decision, so no second read is needed.
    fn reconcile_driven_v1(&self, rec: &SwapRecord) -> Result<Option<TickEvent>> {
        use crate::reconstruct::{LegClass, SpendKind};
        #[cfg(feature = "account-coins")]
        if crate::account::record_has_account_leg(rec) {
            return self.reconcile_driven_mixed(rec);
        }
        if rec.settled || rec.state == State::Aborted {
            self.mark_reconciled(&rec.swap_id);
            return Ok(None);
        }
        let Some((a, b)) = self.classify_v1_legs(rec) else {
            return Ok(None); // pre-accept / tier L / chain error — retry next tick
        };
        let conclusive = |s: &crate::reconstruct::SpentLeg| s.kind != SpendKind::Unknown;
        let deep = |confs: u64, n: u32| confs >= u64::from(n.max(1));
        let (state, ours, detail) = match (&a, &b) {
            (LegClass::Spent(sa), LegClass::Spent(sb)) if conclusive(sa) && conclusive(sb) => {
                if !Self::follow_purge_ok(
                    rec.role,
                    &sa.kind,
                    &sb.kind,
                    sa.spend_confs,
                    sb.spend_confs,
                    rec.n_a,
                    rec.n_b,
                ) {
                    return Ok(None); // settled but shallow — wait for depth (stays pending)
                }
                Self::v1_settled_terminal(rec.role, sa, sb)
            }
            // Our funded leg refunded (deep at its own target) while the co-leg
            // never funded — e.g. a refund-only standby reclaimed our leg while
            // we were down. The refund's on-chain existence proves the timelock
            // passed, so "not funded YET" is no longer a live possibility.
            (LegClass::Spent(sa), LegClass::Unfunded)
                if rec.role == Role::Initiator
                    && sa.kind == SpendKind::Refund
                    && deep(sa.spend_confs, rec.n_a) =>
            {
                (
                    State::Refunded,
                    Some(sa),
                    "leg A refunded on-chain; leg B never funded".to_string(),
                )
            }
            (LegClass::Unfunded, LegClass::Spent(sb))
                if rec.role == Role::Participant
                    && sb.kind == SpendKind::Refund
                    && deep(sb.spend_confs, rec.n_b) =>
            {
                (
                    State::Refunded,
                    Some(sb),
                    "leg B refunded on-chain; leg A never funded".to_string(),
                )
            }
            // A leg is spent but the pair isn't terminal-able yet (co-leg
            // still live, spend shallow, kind unclassifiable): the swap is
            // settling RIGHT NOW — stay pending so this pass re-derives every
            // tick until it resolves. Marking here would freeze a stale state
            // exactly when chain truth is in motion.
            (LegClass::Spent(_), _) | (_, LegClass::Spent(_)) => return Ok(None),
            // Live / unfunded / tier-L Vanished: the swap is (or may still
            // be) in flight — the drive arms take it from here, and the
            // anomaly triggers re-arm this pass if a tracked leg vanishes
            // later. (Vanished can never depth-verify — tier L's known gap —
            // so re-classifying forever would buy nothing.)
            _ => {
                self.mark_reconciled(&rec.swap_id);
                return Ok(None);
            }
        };
        let mut updated = rec.clone();
        // Adopt chain-truth funding pointers (same shape as the fast-forward).
        let adopt = |class: &LegClass,
                     txid: &mut Option<String>,
                     vout: &mut Option<u32>,
                     height: &mut Option<u64>| {
            let (op, h) = match class {
                LegClass::Funded {
                    outpoint, height, ..
                } => (outpoint, *height),
                LegClass::Spent(s) => (&s.outpoint, s.funding_height),
                LegClass::Vanished {
                    outpoint,
                    funding_height,
                } => (outpoint, *funding_height),
                LegClass::Unfunded => return,
            };
            *txid = Some(op.txid.to_string());
            *vout = Some(op.vout);
            *height = (h > 0).then_some(h).or(*height);
        };
        adopt(
            &a,
            &mut updated.htlc_a_txid,
            &mut updated.htlc_a_vout,
            &mut updated.htlc_a_height,
        );
        adopt(
            &b,
            &mut updated.htlc_b_txid,
            &mut updated.htlc_b_vout,
            &mut updated.htlc_b_height,
        );
        // Our settlement spend (a same-seed machine's redeem/refund IS ours)
        // replaces a losing local candidate in `final_tx`.
        updated.settlement_loss = ours.is_none();
        updated.final_txid = ours.map(|s| s.spend_txid.clone());
        updated.final_tx_hex = ours.map(|s| s.spend_tx_hex.clone());
        updated.state = state;
        // The terminal matrix above is depth-gated (`follow_purge_ok` / the
        // per-leg `deep`), so the settlement is already buried: latch it.
        updated.settled = true;
        self.store.put(&updated)?;
        self.store
            .meta_del(&format!("claim_pending:{}", rec.swap_id))?;
        let _ = self.tombstone_swap(&rec.swap_id); // terminal (#54)
        self.mark_reconciled(&rec.swap_id);
        Ok(Some(TickEvent {
            swap_id: rec.swap_id.clone(),
            action: "reconciled".into(),
            detail: format!("chain truth → {state:?}: {detail}"),
        }))
    }

    /// [`Engine::reconcile_driven_v1`] for a swap with an account leg: a driven
    /// record that fell behind the chain (a same-seed machine took the swap
    /// over and moved it on while this one was down) is brought forward by the
    /// same chain reading a takeover uses. It only ever moves a record
    /// FORWARD — a record that is ahead of the confirmed chain (its own
    /// settlement still unconfirmed) is left to its driver. Reads the chain,
    /// writes the record, broadcasts nothing.
    #[cfg(feature = "account-coins")]
    fn reconcile_driven_mixed(&self, rec: &SwapRecord) -> Result<Option<TickEvent>> {
        let rank = mixed_progress_rank;
        if rec.settled || rank(rec.state) == 5 {
            self.mark_reconciled(&rec.swap_id);
            return Ok(None);
        }
        let mut updated = rec.clone();
        // Unreadable chain (or a leg this backend cannot show): try again
        // next tick; the driver goes on from the record meanwhile.
        let Ok(note) = self.fast_forward_mixed(&mut updated) else {
            return Ok(None);
        };
        self.mark_reconciled(&rec.swap_id);
        let Some(detail) = note else {
            return Ok(None);
        };
        if rank(updated.state) <= rank(rec.state) {
            return Ok(None);
        }
        self.store.put(&updated)?;
        Ok(Some(TickEvent {
            swap_id: rec.swap_id.clone(),
            action: "reconciled".into(),
            detail,
        }))
    }

    /// v2 twin of [`Engine::reconcile_driven_v1`] — same cadence, same depth
    /// gate, same one-matrix terminal mapping, per-leg `final_*` adoption.
    fn reconcile_driven_v2(&self, rec: &AdaptorSwapRecord) -> Result<Option<TickEvent>> {
        use crate::reconstruct::{LegClass, SpendKind};
        if rec.settled || rec.state == AdaptorState::Aborted {
            self.mark_reconciled(&rec.swap_id);
            return Ok(None);
        }
        let Some((a, b)) = self.classify_v2_legs(rec) else {
            return Ok(None); // handshake incomplete / tier L / chain error — retry
        };
        let conclusive = |s: &crate::reconstruct::SpentLeg| s.kind != SpendKind::Unknown;
        let deep = |confs: u64, n: u32| confs >= u64::from(n.max(1));
        let (state, ours_is_a, ours, detail) = match (&a, &b) {
            (LegClass::Spent(sa), LegClass::Spent(sb)) if conclusive(sa) && conclusive(sb) => {
                if !Self::follow_purge_ok(
                    rec.role,
                    &sa.kind,
                    &sb.kind,
                    sa.spend_confs,
                    sb.spend_confs,
                    rec.n_a,
                    rec.n_b,
                ) {
                    return Ok(None); // settled but shallow — wait for depth
                }
                Self::v2_settled_terminal(rec.role, sa, sb)
            }
            (LegClass::Spent(sa), LegClass::Unfunded)
                if rec.role == Role::Initiator
                    && sa.kind == SpendKind::Refund
                    && deep(sa.spend_confs, rec.n_a) =>
            {
                (
                    AdaptorState::Refunded,
                    true,
                    Some(sa),
                    "leg A refunded on-chain; leg B never funded".to_string(),
                )
            }
            (LegClass::Unfunded, LegClass::Spent(sb))
                if rec.role == Role::Participant
                    && sb.kind == SpendKind::Refund
                    && deep(sb.spend_confs, rec.n_b) =>
            {
                (
                    AdaptorState::Refunded,
                    false,
                    Some(sb),
                    "leg B refunded on-chain; leg A never funded".to_string(),
                )
            }
            // Settling right now (a spent leg, pair not terminal-able) — stay
            // pending and re-derive every tick; see the v1 twin.
            (LegClass::Spent(_), _) | (_, LegClass::Spent(_)) => return Ok(None),
            _ => {
                self.mark_reconciled(&rec.swap_id);
                return Ok(None);
            }
        };
        let mut updated = rec.clone();
        let adopt = |class: &LegClass,
                     txid: &mut Option<String>,
                     vout: &mut Option<u32>,
                     height: &mut Option<u64>| {
            let (op, h) = match class {
                LegClass::Funded {
                    outpoint, height, ..
                } => (outpoint, *height),
                LegClass::Spent(s) => (&s.outpoint, s.funding_height),
                LegClass::Vanished {
                    outpoint,
                    funding_height,
                } => (outpoint, *funding_height),
                LegClass::Unfunded => return,
            };
            *txid = Some(op.txid.to_string());
            *vout = Some(op.vout);
            *height = (h > 0).then_some(h).or(*height);
        };
        adopt(
            &a,
            &mut updated.funding_a_txid,
            &mut updated.funding_a_vout,
            &mut updated.funding_a_height,
        );
        adopt(
            &b,
            &mut updated.funding_b_txid,
            &mut updated.funding_b_vout,
            &mut updated.funding_b_height,
        );
        Self::v2_adopt_final(&mut updated, ours_is_a, ours);
        updated.state = state;
        updated.settled = true; // depth-gated terminal — nothing left to watch
        self.store.put_adaptor(&updated)?;
        self.store
            .meta_del(&format!("claim_pending:{}", rec.swap_id))?;
        let _ = self.tombstone_swap(&rec.swap_id); // terminal (#54)
        self.mark_reconciled(&rec.swap_id);
        Ok(Some(TickEvent {
            swap_id: rec.swap_id.clone(),
            action: "reconciled".into(),
            detail: format!("chain truth → {state:?}: {detail}"),
        }))
    }

    /// Purge a followed swap once BOTH legs have been resolved (spent) and the
    /// tip is ≥ finality-depth blocks past when we first saw that — the reorg
    /// buffer. Resets the buffer if the legs are no longer both resolved.
    fn purge_followed_if_deep(
        &self,
        swap_id: &str,
        tip_chain: &ChainRef,
        needed_confs: u32,
        both_resolved: bool,
        is_v2: bool,
    ) -> Result<Option<TickEvent>> {
        let memo = format!("{FOREIGN_RESOLVED_AT_PREFIX}{swap_id}");
        if !both_resolved {
            let _ = self.store.meta_del(&memo);
            return Ok(None);
        }
        let tip = match self.backend(tip_chain).and_then(|b| b.tip_height()) {
            Ok(t) => t,
            Err(_) => return Ok(None),
        };
        let needed = u64::from(needed_confs.max(1));
        match self
            .store
            .meta_get(&memo)?
            .and_then(|s| s.parse::<u64>().ok())
        {
            None => {
                // First both-resolved observation — start the reorg buffer.
                let _ = self.store.meta_set(&memo, &tip.to_string());
                Ok(None)
            }
            Some(seen) if tip.saturating_sub(seen) >= needed => Ok(Some(self.purge_followed(
                swap_id,
                is_v2,
                "followed-purged",
                "another machine's swap reached deep terminal; removed from this machine's view"
                    .into(),
            )?)),
            Some(_) => Ok(None), // buffering — wait for depth
        }
    }

    /// Read-only chain evaluator for a followed v1 record.
    fn follow_one(&self, rec: &SwapRecord) -> Result<Option<TickEvent>> {
        use crate::reconstruct::{classify_v1_spend, LegClass, SpendKind};
        #[cfg(feature = "account-coins")]
        if crate::account::record_has_account_leg(rec) {
            return self.follow_mixed_one(rec);
        }
        let params = match self.swap_params(rec) {
            Ok(p) => p,
            Err(_) => return Ok(None), // handshake incomplete → nothing to observe yet
        };
        let (htlc_a, htlc_b) = match (params.htlc_a(), params.htlc_b()) {
            (Ok(a), Ok(b)) => (a, b),
            _ => return Ok(None),
        };
        let (spk_a, spk_b) = (htlc_a.script_pubkey(), htlc_b.script_pubkey());
        let hash_h = params.hash_h;
        let classify = |w: &[Vec<u8>]| classify_v1_spend(w, &hash_h);
        // Wallet evidence per leg (#171, tier-L fallback): a v1 claim/refund
        // reveals the exact witness script we can rebuild locally.
        let wallet_for = |chain: &ChainRef, spk: &ScriptBuf, amount: u64, ws: ScriptBuf| {
            let chain = chain.clone();
            let spk = spk.clone();
            let created_at = rec.created_at;
            move || {
                let probe = |tx: &bitcoin::Transaction, idx: usize| {
                    spend_items(&tx.input[idx])
                        .and_then(|items| items.last().map(|w| w == ws.as_bytes()))
                        .unwrap_or(false)
                };
                self.wallet_leg_evidence(&chain, &spk, amount, created_at, &classify, &probe)
            }
        };
        let wallet_a = wallet_for(&rec.chain_a, &spk_a, rec.amount_a, htlc_a.witness_script());
        let wallet_b = wallet_for(&rec.chain_b, &spk_b, rec.amount_b, htlc_b.witness_script());
        let mut hint_a = None;
        let mut hint_b = None;
        let va = self.follow_eval_leg(
            &rec.swap_id,
            "a",
            &rec.chain_a,
            &spk_a,
            rec.amount_a,
            rec.created_at,
            &rec.htlc_a_txid,
            rec.htlc_a_vout,
            &classify,
            &wallet_a,
            &mut hint_a,
        );
        let vb = self.follow_eval_leg(
            &rec.swap_id,
            "b",
            &rec.chain_b,
            &spk_b,
            rec.amount_b,
            rec.created_at,
            &rec.htlc_b_txid,
            rec.htlc_b_vout,
            &classify,
            &wallet_b,
            &mut hint_b,
        );
        // Advance the DISPLAY state to chain reality so the observer's narrate
        // story tracks the owner ("locking → securing → coins secured"); the
        // followed state is otherwise frozen at the snapshot. Display-only —
        // never drives (routing is gated on `drives()`, not state).
        let new_state = Self::followed_display_state_v1(rec.state, rec.role, &va, &vb, rec.n_a);
        if hint_a.is_some() || hint_b.is_some() || new_state != rec.state {
            let mut updated = rec.clone();
            if let Some(h) = hint_a {
                updated.htlc_a_txid = Some(h.txid);
                updated.htlc_a_vout = Some(h.vout);
                updated.htlc_a_height = h.height.or(updated.htlc_a_height);
            }
            if let Some(h) = hint_b {
                updated.htlc_b_txid = Some(h.txid);
                updated.htlc_b_vout = Some(h.vout);
                updated.htlc_b_height = h.height.or(updated.htlc_b_height);
            }
            updated.state = new_state;
            let _ = self.store.put(&updated); // status-only write (never a tx)
        }
        // Legacy belt: a derive_scope-0 record is pre-upgrade history (claimed
        // as local by the tick), NEVER "another machine's swap" — observe it,
        // but never purge it.
        if rec.derive_scope == 0 {
            return Ok(None);
        }
        // The purge's fresh re-verification — bypasses every cache and hint, and
        // applies the SAME our-leg gate as the cached decision (OUR settlement leg
        // spent deep at ITS OWN target; the co-leg need only be spent). One source
        // of chain truth: the same classification the driven reconcile uses —
        // history where indexed; wallet evidence + the #212 block scan on tier L —
        // so the belt can conclude on a script-index-less view too.
        let fresh_verify = || match self.classify_v1_legs(rec) {
            Some((LegClass::Spent(sa), LegClass::Spent(sb)))
                if sa.kind != SpendKind::Unknown && sb.kind != SpendKind::Unknown =>
            {
                Self::follow_purge_ok(
                    rec.role,
                    &sa.kind,
                    &sb.kind,
                    sa.spend_confs,
                    sb.spend_confs,
                    rec.n_a,
                    rec.n_b,
                )
            }
            _ => false,
        };
        self.follow_settle(
            &rec.swap_id,
            false,
            rec.role,
            &rec.chain_a,
            &rec.chain_b,
            rec.t1,
            rec.t2,
            rec.n_a,
            rec.n_b,
            va,
            vb,
            &fresh_verify,
        )
    }

    /// Align a mixed swap with the chain at takeover, before its first driving
    /// tick. Both legs are read fresh — the UTXO leg from chain history, the
    /// account leg from the contract's record — and
    /// [`mixed_takeover_target`] decides where the driver resumes. An error
    /// (a leg that cannot be read, a spend that cannot be classified) refuses
    /// the takeover: driving from a guessed state is how a leg gets funded
    /// twice or a refund missed. `Ok(None)` when nothing changed.
    #[cfg(feature = "account-coins")]
    fn fast_forward_mixed(&self, rec: &mut SwapRecord) -> Result<Option<String>> {
        use crate::reconstruct::{LegClass, SpendKind};
        use account_leg::{Finality, LockStatus};
        if rec.settled || rec.state == State::Aborted {
            return Ok(None);
        }
        let (utxo, acct) = if crate::account::is_account_leg(rec, 'a') {
            ('b', 'a')
        } else {
            ('a', 'b')
        };
        // Handshake incomplete: nothing can be on chain yet.
        let (Ok(htlc), Ok(terms)) = (
            Self::utxo_leg_htlc(rec, utxo),
            crate::account::account_leg_terms(rec, acct),
        ) else {
            return Ok(None);
        };
        let (utxo_chain, n_utxo) = match utxo {
            'a' => (&rec.chain_a, rec.n_a),
            _ => (&rec.chain_b, rec.n_b),
        };
        let utxo_coin = utxo_chain.coin_id.clone();
        // A backend without address history (an own node with no index)
        // cannot tell "never funded" from "funded and spent" for a lock it
        // holds no pointer to. For OUR OWN lock that is a refusal. For the
        // COUNTERPARTY's it must not be: this machine may still have its own
        // lock to reclaim, and waiting is what lets the secret's holder take
        // it. A lock that is not live is nothing we can claim either way, so
        // the takeover goes ahead on what a live read shows (`blind`).
        let utxo_is_ours = (utxo == 'a') == (rec.role == Role::Initiator);
        let mut blind = false;
        let class = match self.classify_v1_utxo_leg(rec, utxo, &htlc) {
            Some(class) => class,
            None if utxo_is_ours => bail!(
                "this backend cannot show our {utxo_coin} lock of swap {} (it has no \
                 address history, or {utxo_coin} is unreachable). If this wallet never \
                 locked {utxo_coin} for the swap there is nothing to recover; otherwise \
                 attach a server with address history for {utxo_coin} and try again",
                rec.swap_id
            ),
            None => {
                let live = self
                    .locate_funding_leg(rec, if utxo == 'a' { "a" } else { "b" }, &htlc)
                    .with_context(|| {
                        format!(
                            "the {utxo_coin} leg of swap {} could not be read from the \
                             chain — check the coin is reachable and try again",
                            rec.swap_id
                        )
                    })?;
                match live {
                    Some((outpoint, confs)) => LegClass::Funded {
                        outpoint,
                        height: 0,
                        confs,
                    },
                    None => {
                        blind = true;
                        LegClass::Unfunded
                    }
                }
            }
        };
        let status = self
            .account_swap_leg(rec, acct)?
            .lock_status(&terms)
            .map_err(|e| anyhow::anyhow!("the account leg could not be read: {e}"))?;

        let (utxo_fact, pointer, spent) = match &class {
            LegClass::Unfunded => (LegFact::Unfunded, None, None),
            LegClass::Funded {
                outpoint,
                height,
                confs,
            } => (
                LegFact::Live(*confs >= u64::from(n_utxo.max(1))),
                Some((*outpoint, *height)),
                None,
            ),
            LegClass::Spent(s) => {
                let fact = match s.kind {
                    SpendKind::Redeem => LegFact::Redeemed,
                    SpendKind::Refund => LegFact::Refunded,
                    SpendKind::Unknown => bail!(
                        "the {utxo_coin} leg of swap {} was spent by {}, which is neither \
                         a claim nor a refund of this swap — not taking it over blind",
                        rec.swap_id,
                        s.spend_txid
                    ),
                };
                (fact, Some((s.outpoint, s.funding_height)), Some(s))
            }
            LegClass::Vanished { outpoint, .. } => bail!(
                "the {utxo_coin} leg of swap {} ({outpoint}) is spent, but this backend \
                 cannot show the spending transaction — attach a server with address \
                 history for {utxo_coin} and try again",
                rec.swap_id
            ),
        };
        let acct_fact = match status {
            LockStatus::Absent => LegFact::Unfunded,
            LockStatus::Locked(f) => LegFact::Live(f == Finality::Final),
            LockStatus::Claimed(_) => LegFact::Redeemed,
            LockStatus::Refunded(_) => LegFact::Refunded,
        };
        // The UTXO leg's funding pointer, fresh from the chain.
        if let Some((outpoint, height)) = pointer {
            let (txid, vout, h) = match utxo {
                'a' => (
                    &mut rec.htlc_a_txid,
                    &mut rec.htlc_a_vout,
                    &mut rec.htlc_a_height,
                ),
                _ => (
                    &mut rec.htlc_b_txid,
                    &mut rec.htlc_b_vout,
                    &mut rec.htlc_b_height,
                ),
            };
            *txid = Some(outpoint.txid.to_string());
            *vout = Some(outpoint.vout);
            *h = (height > 0).then_some(height).or(*h);
        }
        let claim_leg = match rec.role {
            Role::Initiator => 'b',
            Role::Participant => 'a',
        };
        let claim_is_utxo = claim_leg == utxo;
        let (claim, fund) = if claim_is_utxo {
            (utxo_fact, acct_fact)
        } else {
            (acct_fact, utxo_fact)
        };
        let before = rec.state;
        let target = mixed_takeover_target(rec.role, claim_is_utxo, claim, fund);
        // "Lost" is a verdict on the counterparty's lock; a blind read cannot
        // carry it (the lock may have been claimed by a past run of ours).
        // Nothing of ours is locked here, so refusing costs nothing.
        if blind && target == TakeoverTarget::Lost {
            bail!(
                "the counterparty claimed our lock of swap {}, and this backend cannot \
                 show what became of the {utxo_coin} leg — attach a server with address \
                 history for {utxo_coin} and try again",
                rec.swap_id
            );
        }
        match target {
            TakeoverTarget::Keep => {}
            TakeoverTarget::Resume(state) => {
                rec.state = state;
                // No settlement of ours is recorded yet: the arm adopts it.
                rec.final_txid = None;
                rec.final_tx_hex = None;
            }
            TakeoverTarget::AdoptSettlement(state) => {
                let s = spent.context("a UTXO settlement without its transaction")?;
                rec.state = state;
                rec.final_txid = Some(s.spend_txid.clone());
                rec.final_tx_hex = Some(s.spend_tx_hex.clone());
                // A UTXO refund is buried by the shared path, not the
                // account-refund nurse.
                self.store
                    .meta_del(&format!("account_refund:{}", rec.swap_id))?;
            }
            TakeoverTarget::Lost => {
                rec.state = State::Refunded;
                rec.final_txid = None;
                rec.final_tx_hex = None;
                rec.settled = true;
                rec.settlement_loss = true;
            }
        }
        Ok((rec.state != before).then(|| {
            format!(
                "{before:?} -> {:?} from the chain (claim leg {claim:?}, funding leg {fund:?})",
                rec.state
            )
        }))
    }

    /// Read-only chain evaluator for a followed swap with an account leg: the
    /// UTXO leg is observed exactly like a v1 leg, the account leg through the
    /// contract's own record of the lock, and the two verdicts go through the
    /// SAME terminal decision as every other followed swap. Never drives.
    #[cfg(feature = "account-coins")]
    fn follow_mixed_one(&self, rec: &SwapRecord) -> Result<Option<TickEvent>> {
        use crate::reconstruct::{classify_v1_spend, LegClass, SpendKind};
        let (utxo, acct) = if crate::account::is_account_leg(rec, 'a') {
            ('b', 'a')
        } else {
            ('a', 'b')
        };
        // Handshake incomplete → nothing to observe yet.
        let (Ok(htlc), Ok(terms), Ok(hash_h)) = (
            Self::utxo_leg_htlc(rec, utxo),
            crate::account::account_leg_terms(rec, acct),
            parse_hash(&rec.hash_h),
        ) else {
            return Ok(None);
        };
        let classify = |w: &[Vec<u8>]| classify_v1_spend(w, &hash_h);
        let spk = htlc.script_pubkey();
        let (chain, amount, ptr_txid, ptr_vout) = match utxo {
            'a' => (
                &rec.chain_a,
                rec.amount_a,
                &rec.htlc_a_txid,
                rec.htlc_a_vout,
            ),
            _ => (
                &rec.chain_b,
                rec.amount_b,
                &rec.htlc_b_txid,
                rec.htlc_b_vout,
            ),
        };
        let ws = htlc.witness_script();
        let wallet = || {
            let probe = |tx: &bitcoin::Transaction, idx: usize| {
                spend_items(&tx.input[idx])
                    .and_then(|items| items.last().map(|w| w == ws.as_bytes()))
                    .unwrap_or(false)
            };
            self.wallet_leg_evidence(chain, &spk, amount, rec.created_at, &classify, &probe)
        };
        let mut hint = None;
        let v_utxo = self.follow_eval_leg(
            &rec.swap_id,
            &utxo.to_string(),
            chain,
            &spk,
            amount,
            rec.created_at,
            ptr_txid,
            ptr_vout,
            &classify,
            &wallet,
            &mut hint,
        );
        let v_acct = self.account_leg_verdict(rec, acct, &terms);
        let (va, vb) = if utxo == 'a' {
            (v_utxo, v_acct)
        } else {
            (v_acct, v_utxo)
        };
        // Display state and the UTXO leg's pointer follow the chain
        // (status-only write, never a transaction).
        let new_state = Self::followed_display_state_v1(rec.state, rec.role, &va, &vb, rec.n_a);
        if hint.is_some() || new_state != rec.state {
            let mut updated = rec.clone();
            if let Some(h) = hint {
                if utxo == 'a' {
                    updated.htlc_a_txid = Some(h.txid);
                    updated.htlc_a_vout = Some(h.vout);
                    updated.htlc_a_height = h.height.or(updated.htlc_a_height);
                } else {
                    updated.htlc_b_txid = Some(h.txid);
                    updated.htlc_b_vout = Some(h.vout);
                    updated.htlc_b_height = h.height.or(updated.htlc_b_height);
                }
            }
            updated.state = new_state;
            let _ = self.store.put(&updated);
        }
        // Pre-upgrade history is observed, never purged (as in `follow_one`).
        if rec.derive_scope == 0 {
            return Ok(None);
        }
        // The decision that deletes re-derives both legs fresh from the chain.
        let fresh_verify = || {
            let Some(LegClass::Spent(spent)) = self.classify_v1_utxo_leg(rec, utxo, &htlc) else {
                return false;
            };
            let LegVerdict::Spent {
                kind: acct_kind,
                spend_confs: acct_confs,
            } = self.account_leg_verdict(rec, acct, &terms)
            else {
                return false;
            };
            if spent.kind == SpendKind::Unknown {
                return false;
            }
            let (ka, kb, ca, cb) = if utxo == 'a' {
                (spent.kind, acct_kind, spent.spend_confs, acct_confs)
            } else {
                (acct_kind, spent.kind, acct_confs, spent.spend_confs)
            };
            Self::follow_purge_ok(rec.role, &ka, &kb, ca, cb, rec.n_a, rec.n_b)
        };
        self.follow_settle(
            &rec.swap_id,
            false,
            rec.role,
            &rec.chain_a,
            &rec.chain_b,
            rec.t1,
            rec.t2,
            rec.n_a,
            rec.n_b,
            va,
            vb,
            &fresh_verify,
        )
    }

    /// What the contract's record of an account leg's lock means for a
    /// follower. A settlement in a solid block counts as deep at the leg's
    /// own confirmation target; before that it has no depth. Any read failure
    /// is `Unknown` (the record is left untouched).
    #[cfg(feature = "account-coins")]
    fn account_leg_verdict(
        &self,
        rec: &SwapRecord,
        leg: char,
        terms: &account_leg::LegTerms,
    ) -> LegVerdict {
        use crate::reconstruct::SpendKind;
        use account_leg::{Finality, LockStatus};
        let needed = u64::from(if leg == 'a' { rec.n_a } else { rec.n_b }.max(1));
        let depth = |f: Finality| if f == Finality::Final { needed } else { 0 };
        let status = self.account_swap_leg(rec, leg).and_then(|l| {
            l.lock_status(terms)
                .map_err(|e| anyhow::anyhow!(e.to_string()))
        });
        match status {
            Ok(LockStatus::Absent) => LegVerdict::Unfunded,
            Ok(LockStatus::Locked(f)) => LegVerdict::FundedLive { confs: depth(f) },
            Ok(LockStatus::Claimed(f)) => LegVerdict::Spent {
                kind: SpendKind::Redeem,
                spend_confs: depth(f),
            },
            Ok(LockStatus::Refunded(f)) => LegVerdict::Spent {
                kind: SpendKind::Refund,
                spend_confs: depth(f),
            },
            Err(_) => LegVerdict::Unknown,
        }
    }

    /// Read-only chain evaluator for a followed v2 (adaptor) record.
    fn follow_adaptor_one(&self, rec: &AdaptorSwapRecord) -> Result<Option<TickEvent>> {
        use crate::reconstruct::{classify_v2_spend, LegClass, SpendKind};
        let secp = bitcoin::secp256k1::Secp256k1::new();
        let p = match self.adaptor_params(rec) {
            Ok(p) => p,
            Err(_) => return Ok(None),
        };
        let (leg_a, leg_b) = match (p.leg_a(&secp), p.leg_b(&secp)) {
            (Ok(a), Ok(b)) => (a, b),
            _ => return Ok(None),
        };
        let (spk_a, spk_b) = match (leg_a.script_pubkey(&secp), leg_b.script_pubkey(&secp)) {
            (Ok(a), Ok(b)) => (a, b),
            _ => return Ok(None),
        };
        // Witness classification is per-leg: each leg reveals ITS refund
        // tapleaf, which we rebuild locally and byte-compare.
        let refund_a = leg_a.refund_script();
        let refund_b = leg_b.refund_script();
        let classify_a = |w: &[Vec<u8>]| classify_v2_spend(w, &refund_a);
        let classify_b = |w: &[Vec<u8>]| classify_v2_spend(w, &refund_b);
        // Wallet evidence per leg (#171, tier-L fallback): a v2 refund
        // reveals its leaf script; a cooperative key-path claim sweeps to
        // the record's per-swap negotiated sweep address.
        let sweep_spk = |chain: &ChainRef, addr: &Option<String>| -> Option<ScriptBuf> {
            let addr = addr.as_deref()?;
            self.backend(chain).ok()?.params().parse_address(addr).ok()
        };
        let wallet_for = |chain: &ChainRef,
                          spk: &ScriptBuf,
                          amount: u64,
                          refund_script: ScriptBuf,
                          sweep: Option<ScriptBuf>| {
            let chain = chain.clone();
            let spk = spk.clone();
            let created_at = rec.created_at;
            move || {
                let classify = |w: &[Vec<u8>]| classify_v2_spend(w, &refund_script);
                let probe = |tx: &bitcoin::Transaction, idx: usize| {
                    let win = &tx.input[idx].witness;
                    match win.len() {
                        1 => {
                            win.nth(0)
                                .map(|s| s.len() == 64 || s.len() == 65)
                                .unwrap_or(false)
                                && sweep
                                    .as_ref()
                                    .map(|s| tx.output.iter().any(|o| &o.script_pubkey == s))
                                    .unwrap_or(false)
                        }
                        3 => win
                            .nth(1)
                            .map(|s| s == refund_script.as_bytes())
                            .unwrap_or(false),
                        _ => false,
                    }
                };
                self.wallet_leg_evidence(&chain, &spk, amount, created_at, &classify, &probe)
            }
        };
        let wallet_a = wallet_for(
            &rec.chain_a,
            &spk_a,
            rec.amount_a,
            refund_a.clone(),
            sweep_spk(&rec.chain_a, &rec.sweep_a),
        );
        let wallet_b = wallet_for(
            &rec.chain_b,
            &spk_b,
            rec.amount_b,
            refund_b.clone(),
            sweep_spk(&rec.chain_b, &rec.sweep_b),
        );
        let mut hint_a = None;
        let mut hint_b = None;
        let va = self.follow_eval_leg(
            &rec.swap_id,
            "a",
            &rec.chain_a,
            &spk_a,
            rec.amount_a,
            rec.created_at,
            &rec.funding_a_txid,
            rec.funding_a_vout,
            &classify_a,
            &wallet_a,
            &mut hint_a,
        );
        let vb = self.follow_eval_leg(
            &rec.swap_id,
            "b",
            &rec.chain_b,
            &spk_b,
            rec.amount_b,
            rec.created_at,
            &rec.funding_b_txid,
            rec.funding_b_vout,
            &classify_b,
            &wallet_b,
            &mut hint_b,
        );
        // Advance the DISPLAY state to chain reality (see follow_one).
        let new_state = Self::followed_display_state_v2(rec.state, &va, &vb, rec.n_a);
        if hint_a.is_some() || hint_b.is_some() || new_state != rec.state {
            let mut updated = rec.clone();
            if let Some(h) = hint_a {
                updated.funding_a_txid = Some(h.txid);
                updated.funding_a_vout = Some(h.vout);
                updated.funding_a_height = h.height.or(updated.funding_a_height);
            }
            if let Some(h) = hint_b {
                updated.funding_b_txid = Some(h.txid);
                updated.funding_b_vout = Some(h.vout);
                updated.funding_b_height = h.height.or(updated.funding_b_height);
            }
            updated.state = new_state;
            let _ = self.store.put_adaptor(&updated);
        }
        // Legacy belt: same as follow_one — pre-upgrade history is never purged.
        if rec.derive_scope == 0 {
            return Ok(None);
        }
        // Fresh re-verification applying the same our-leg gate as the cached
        // decision (OUR settlement leg spent deep at ITS OWN target; co-leg
        // spent). Reuses the driven reconcile's classification — history where
        // indexed; wallet evidence + the #212 block scan on tier L — so the
        // belt can conclude on a script-index-less view too.
        let fresh_verify = || match self.classify_v2_legs(rec) {
            Some((LegClass::Spent(sa), LegClass::Spent(sb)))
                if sa.kind != SpendKind::Unknown && sb.kind != SpendKind::Unknown =>
            {
                Self::follow_purge_ok(
                    rec.role,
                    &sa.kind,
                    &sb.kind,
                    sa.spend_confs,
                    sb.spend_confs,
                    rec.n_a,
                    rec.n_b,
                )
            }
            _ => false,
        };
        self.follow_settle(
            &rec.swap_id,
            true,
            rec.role,
            &rec.chain_a,
            &rec.chain_b,
            rec.t1,
            rec.t2,
            rec.n_a,
            rec.n_b,
            va,
            vb,
            &fresh_verify,
        )
    }

    /// Settled-record latch. A Completed/Refunded record whose settlement tx
    /// is buried to the leg's own depth policy (`n_a`/`n_b` — the depth this
    /// swap already trusted against reorgs for its locks) is final: persist
    /// `settled` so no later tick spends a chain round-trip on it. Before the
    /// latch every such record cost the scheduler two chain queries per tick
    /// FOREVER (nurse + progress line), and a merchant's growing history made
    /// the pass — which holds the RPC lock — take 30+ s, freezing the UI
    /// (2026-08-28 field diagnosis: 119 Electrum calls per tick with zero
    /// live swaps). Returns the one-time `settled` event, `None` while shallow.
    fn latch_settled_v1(
        &self,
        rec: &SwapRecord,
        txid: &str,
        confs: u64,
        depth: u32,
    ) -> Result<Option<TickEvent>> {
        if rec.settled || confs < u64::from(depth.max(1)) {
            return Ok(None);
        }
        let mut updated = rec.clone();
        updated.settled = true;
        self.store.put(&updated)?;
        Ok(Some(Self::settled_event(&rec.swap_id, txid, confs)))
    }

    /// The one-time event a record emits when its settlement is buried and
    /// its chain watch retires (v1 and v2).
    fn settled_event(swap_id: &str, txid: &str, confs: u64) -> TickEvent {
        TickEvent {
            swap_id: swap_id.to_string(),
            action: "settled".into(),
            detail: format!("{txid} {confs} deep — chain watch retired"),
        }
    }

    /// Recover a pre-upgrade broadcast whose state write was lost. Discovery
    /// is not finality: adopt authenticated shallow claims and keep nursing.
    fn recover_unrecorded_claim(&self, rec: &SwapRecord) -> Result<Option<TickEvent>> {
        if rec.state != State::FundedB || rec.final_tx_hex.is_some() {
            return Ok(None);
        }
        let p = self.swap_params(rec)?;
        let (chain, id, vout, height, htlc, amount) = if rec.role == Role::Initiator {
            (
                &rec.chain_b,
                &rec.htlc_b_txid,
                rec.htlc_b_vout,
                rec.htlc_b_height,
                p.htlc_b()?,
                rec.amount_b,
            )
        } else {
            (
                &rec.chain_a,
                &rec.htlc_a_txid,
                rec.htlc_a_vout,
                rec.htlc_a_height,
                p.htlc_a()?,
                rec.amount_a,
            )
        };
        let (Some(id), Some(vout)) = (id, vout) else {
            return Ok(None);
        };
        let op = OutPoint {
            txid: bitcoin::Txid::from_str(id)?,
            vout,
        };
        let backend = self.backend(chain)?;
        let Some((tx, _)) =
            backend.find_spend_tx(&op, &htlc.script_pubkey(), height.unwrap_or(0))?
        else {
            return Ok(None);
        };
        let Some(index) = tx.input.iter().position(|i| i.previous_output == op) else {
            return Ok(None);
        };
        let witness = crate::htlc::spend_items_lossy(&tx.input[index]);
        let Some(secret) = extract_preimage(&witness, &p.hash_h) else {
            return Ok(None);
        };
        if !crate::reconstruct::witness_authentic(&htlc.script_pubkey(), amount, &tx, index) {
            return Ok(None);
        }
        let mut updated = rec.clone();
        updated.preimage = Some(hex::encode(secret));
        updated.final_txid = Some(tx.compute_txid().to_string());
        updated.final_tx_hex = Some(bitcoin::consensus::encode::serialize_hex(&tx));
        updated.state = if rec.role == Role::Initiator {
            State::RedeemedB
        } else {
            State::Completed
        };
        self.store.put(&updated)?;
        Ok(Some(TickEvent {
            swap_id: rec.swap_id.clone(),
            action: "claim-recovered".into(),
            detail: "resumed confirmation and fee management for our prior claim".into(),
        }))
    }

    fn tick_one(&self, rec: &SwapRecord) -> Result<Option<TickEvent>> {
        let result = self.tick_one_inner(rec);
        if let Err(error) = &result {
            if crate::chain::is_inputs_spent(error) {
                self.request_reconcile(&rec.swap_id);
                if self.reject_v1_claim(rec, error)? {
                    return Ok(None);
                }
            }
        }
        if rec.role == Role::Initiator && rec.state == State::RedeemedB && !rec.settled {
            let latest = self.store.get(&rec.swap_id)?;
            if latest.state == State::RedeemedB && !latest.settled {
                #[cfg(feature = "account-coins")]
                if crate::account::record_has_account_leg(&latest) {
                    if let Some(refund) = self.try_refund_leg_a_after_reveal_mixed(&latest)? {
                        return Ok(Some(refund));
                    }
                    return result;
                }
                if let Some(refund) = self.try_refund_due(&latest, "a")? {
                    return Ok(Some(refund));
                }
            }
        }
        result
    }

    fn tick_one_inner(&self, rec: &SwapRecord) -> Result<Option<TickEvent>> {
        // Route-away for account-chain swaps (P2 increment 4b-3,
        // `docs/design/usdt-tron-p2-wiring.md`): a swap with an account leg is
        // driven by a dedicated, account-aware state machine. The whole-swap
        // UTXO helpers (`swap_params`/`fund`/`redeem`/`refund`) require a
        // `ChainParams` for BOTH legs, which an account coin does not have, so
        // the battle-tested all-UTXO arms below are left literally untouched and
        // never see an account record. Feature-gated: absent in the default build.
        #[cfg(feature = "account-coins")]
        if crate::account::record_has_account_leg(rec) {
            return self.tick_account_swap(rec);
        }
        if rec.settled {
            self.store
                .meta_del(&format!("claim_pending:{}", rec.swap_id))?;
            return Ok(None);
        }

        // A failed claim-side lookup must not suppress the opposite-chain refund.
        if let Ok(Some(event)) = self.recover_unrecorded_claim(rec) {
            return Ok(Some(event));
        }
        let pending_key = format!("claim_pending:{}", rec.swap_id);
        if self.store.meta_get(&pending_key)?.is_some() {
            let chain = if (rec.role == Role::Initiator) != (rec.state == State::Refunded) {
                &rec.chain_b
            } else {
                &rec.chain_a
            };
            let pending_hex = &rec.final_tx_hex;
            if let Some(tx_hex) = pending_hex {
                let tx: bitcoin::Transaction =
                    bitcoin::consensus::deserialize(&hex::decode(tx_hex)?)?;
                let backend = self.backend(chain)?;
                if backend
                    .tx_confirmations(&tx.compute_txid().to_string(), None)
                    .unwrap_or(0)
                    == 0
                {
                    let result = self.broadcast_swap_tx(
                        rec.derive_scope,
                        rec.adopted,
                        &rec.swap_id,
                        &backend,
                        &tx,
                    );
                    if let Err(ref e) = result {
                        if self.reject_v1_claim(rec, e)? {
                            return Ok(None);
                        }
                    }
                    if result.is_ok() {
                        self.store.meta_del(&pending_key)?;
                    }
                    // A rejected parent must not suppress fee nursing or winner adoption.
                } else {
                    self.store.meta_del(&pending_key)?;
                }
            }
        }
        if rec.settled {
            return Ok(None); // settlement buried — nothing left to watch
        }
        let event = |action: &str, detail: String| {
            Ok(Some(TickEvent {
                swap_id: rec.swap_id.clone(),
                action: action.into(),
                detail,
            }))
        };

        match (rec.role, rec.state) {
            // Alice with both legs funded: redeem chain B while safe, else
            // fall back to the T1 refund of chain A.
            (Role::Initiator, State::FundedB) => {
                // The redeem side needs chain B; the T1 refund of leg A needs
                // only chain A. A chain-B outage (security review 2026-09-09
                // #9) must never suppress a due refund: the redeem attempt
                // is isolated, and its error is reported only when no refund
                // fired (`refund_after`).
                let redeem_side = (|| -> Result<Flow> {
                    let backend_b = self.backend(&rec.chain_b)?;
                    let outpoint_b = OutPoint {
                        txid: bitcoin::Txid::from_str(
                            rec.htlc_b_txid.as_deref().context("no HTLC B")?,
                        )?,
                        vout: rec.htlc_b_vout.context("no HTLC B vout")?,
                    };
                    let htlc_b_spk = self.swap_params(rec)?.htlc_b()?.script_pubkey();
                    // Only auto-redeem (reveal s) while we are still inside the §7.4
                    // reveal deadline (T2 − 2h); past it, fall through to the refund.
                    let net = rec.chain_b.network;
                    let (_, reveal_margin, _) = action_margins_for(&rec.chain_b);
                    let now = deadline_clock(net, local_now(), backend_b.tip_median_time()?);
                    if action_safe(now, reveal_margin, rec.t2) {
                        match backend_b.get_txout(&outpoint_b, &htlc_b_spk)? {
                            Some(txout) if txout.confirmations >= u64::from(rec.n_b) => {
                                let updated = self.redeem(&rec.swap_id)?;
                                return Ok(Flow::Done(event(
                                    "auto-redeem",
                                    updated.final_txid.unwrap_or_default(),
                                )?));
                            }
                            Some(_) => return Ok(Flow::Done(None)), // waiting on confirmations
                            None => {
                                // A verified HTLC vanished without us spending
                                // it: reorged out (or in a mempool gap) — or
                                // already redeemed by a same-seed machine while
                                // we were down. No automatic action here — never
                                // reveal s for an output we can't see; T1
                                // protects our leg — but re-arm the chain
                                // reconciliation (#201): only a fresh
                                // classification can tell the two apart.
                                self.request_reconcile(&rec.swap_id);
                                return Ok(Flow::Done(event(
                                    "reorg-alert",
                                    format!("chain-B HTLC {outpoint_b} no longer visible"),
                                )?));
                            }
                        }
                    }
                    Ok(Flow::Refund)
                })();
                self.refund_after(rec, "a", redeem_side)
            }
            // Alice funded chain A; while chain B can still be redeemed safely
            // (before T2) watch chain B for Bob's funding — the `funded` message
            // is only a hint now — and advance to FundedB once it is
            // n_b-confirmed, so the FundedB arm above completes it. Once that
            // window has closed (or chain B never appeared) fall back to the T1
            // refund of chain A rather than chase a redeem we can't finish.
            (Role::Initiator, State::FundedA) => {
                let backend_a = self.backend(&rec.chain_a)?;
                // Heal a stale leg-A pointer first (post-RBF bookkeeping miss /
                // out-of-band wallet bump), so the nurse, the progress dock and
                // the refund all see the live outpoint; then nurse the funding
                // while it is unconfirmed — RBF it up to the current market if
                // it went out under-priced.
                if let Some(ev) = self.maybe_resync_funding_v1(rec, "a", &backend_a)? {
                    return Ok(Some(ev));
                }
                if let Some(ev) = self.maybe_bump_funding_v1(rec, "a", &backend_a)? {
                    return Ok(Some(ev));
                }
                // Chain-B work is isolated from the leg-A refund (see the
                // FundedB arm): an unreachable chain B never blocks a due T1
                // refund on chain A.
                let redeem_side = (|| -> Result<Flow> {
                    let backend_b = self.backend(&rec.chain_b)?;
                    // No point advancing to FundedB once we could no longer reveal s
                    // safely (§7.4 reveal deadline T2 − 2h): fall back to the T1
                    // refund of chain A rather than chase a redeem we can't finish.
                    let net = rec.chain_b.network;
                    let (_, reveal_margin, _) = action_margins_for(&rec.chain_b);
                    let now = deadline_clock(net, local_now(), backend_b.tip_median_time()?);
                    if action_safe(now, reveal_margin, rec.t2) {
                        if let Some((outpoint, confs)) = self.locate_funding(rec, "b")? {
                            if confs >= u64::from(rec.n_b) {
                                let mut updated = rec.clone();
                                updated.htlc_b_txid = Some(outpoint.txid.to_string());
                                updated.htlc_b_vout = Some(outpoint.vout);
                                updated.htlc_b_height =
                                    Some(backend_b.tip_height()?.saturating_sub(confs));
                                updated.state = State::FundedB;
                                self.store.put(&updated)?;
                                return Ok(Flow::Done(event(
                                    "funded-b",
                                    "chain-B HTLC confirmed (chain-watched)".into(),
                                )?));
                            }
                            // #6: record the leg-B funding pointer on FIRST chain
                            // detection (before n_b), so the maker's progress shows
                            // `their_lock confs/n_b` — parity with the relay path, which
                            // sets it from the `funded` message. State stays FundedA (the
                            // redeem still gates on n_b above). Not redundant derived
                            // state: htlc_b_txid is the core leg-B pointer the message
                            // path persists too — we just discovered it from chain.
                            if rec.htlc_b_txid.is_none() {
                                let mut updated = rec.clone();
                                updated.htlc_b_txid = Some(outpoint.txid.to_string());
                                updated.htlc_b_vout = Some(outpoint.vout);
                                updated.htlc_b_height =
                                    Some(backend_b.tip_height()?.saturating_sub(confs));
                                self.store.put(&updated)?;
                                return Ok(Flow::Done(event(
                                    "their-lock",
                                    "chain-B HTLC seen; burying to n_b (chain-watched)".into(),
                                )?));
                            }
                        } else if rec.htlc_b_txid.is_some() {
                            // A leg-B pointer we once recorded no longer resolves
                            // to a live output: spent (a same-seed machine settled
                            // while we were down?) or reorged. Re-arm the chain
                            // reconciliation (#201) before the T1 fallback below
                            // arms a refund against an already-settled swap.
                            self.request_reconcile(&rec.swap_id);
                        }
                    }
                    Ok(Flow::Refund)
                })();
                self.refund_after(rec, "a", redeem_side)
            }
            // Alice's redeem broadcast: mark completed once it confirms;
            // fee-bump while it does not (§7.4: the reveal must not linger
            // in a mempool as T2 approaches).
            (Role::Initiator, State::RedeemedB) => {
                let backend_b = self.backend(&rec.chain_b)?;
                self.bury_redeemed_leg_b_initiator(rec, &backend_b)
            }
            // Bob's chain-A redeem unconfirmed: bump until it lands (his
            // deadline is T1).
            (Role::Participant, State::Completed) => {
                let backend_a = self.backend(&rec.chain_a)?;
                let txid = rec.final_txid.as_deref().context("no redeem txid")?;
                let confs = backend_a.tx_confirmations_min(txid, spend_spk(rec).as_ref())?;
                if confs >= 1 {
                    // Mined: wait for n_a depth, then retire the watch.
                    return self.latch_settled_v1(rec, txid, confs, rec.n_a);
                }
                self.nurse_settlement(rec, &backend_a)
            }
            // Alice's completed swap that never latched: a record written
            // before the settled latch existed, or a completion booked by the
            // chain reconcile. Nothing to nurse (Completed is only written
            // n_b-deep), only the watch to retire.
            (Role::Initiator, State::Completed) => {
                let backend_b = self.backend(&rec.chain_b)?;
                let txid = rec.final_txid.as_deref().context("no redeem txid")?;
                let confs = backend_b.tx_confirmations_min(txid, spend_spk(rec).as_ref())?;
                self.latch_settled_v1(rec, txid, confs, rec.n_b)
            }
            // A refund that has not confirmed yet: keep it moving; once it is
            // buried to the leg's depth, retire the watch (`latch_settled_v1`).
            (_, State::Refunded) => self.bury_refunded_leg(rec),
            // Bob with both legs funded: watch chain B for Alice's reveal;
            // redeem chain A when it appears, refund chain B after T2.
            // `RedeemedB` matches here too: no driven writer produces it for a
            // participant (FundedB → Completed is atomic), but a FOLLOWED
            // record is ratcheted there off the maker's reveal
            // (`followed_display_state_v1`, one-leg-redeemed) and a takeover
            // inherits it — takeover fast-forward cannot repair it either (its
            // conclusive mapping targets FundedB, which the rank-only-forward
            // guard refuses over RedeemedB). Every sub-step below is
            // chain-guarded, so driving the ratcheted state through the same
            // arm is safe: the reveal is public → claim leg A.
            (Role::Participant, State::FundedB | State::RedeemedB) => {
                let backend_b = self.backend(&rec.chain_b)?;
                // Heal a stale leg-B pointer first — funds-critical here: the
                // reveal watch below pins `outpoint_b`, so a stale pointer
                // would watch a dead outpoint and miss the maker's reveal.
                if let Some(ev) = self.maybe_resync_funding_v1(rec, "b", &backend_b)? {
                    return Ok(Some(ev));
                }
                // Nurse our own (leg-B) funding while it is unconfirmed.
                if let Some(ev) = self.maybe_bump_funding_v1(rec, "b", &backend_b)? {
                    return Ok(Some(ev));
                }
                let outpoint_b = OutPoint {
                    txid: bitcoin::Txid::from_str(
                        rec.htlc_b_txid.as_deref().context("no HTLC B")?,
                    )?,
                    vout: rec.htlc_b_vout.context("no HTLC B vout")?,
                };
                let params = self.swap_params(rec)?;
                let spend = backend_b.find_spend_witness(
                    &outpoint_b,
                    &params.htlc_b()?.script_pubkey(),
                    rec.htlc_b_height.unwrap_or(0),
                )?;
                if let Some(witness) = spend {
                    if extract_preimage(&witness, &params.hash_h).is_some() {
                        let updated = self.redeem(&rec.swap_id)?;
                        return event("auto-redeem", updated.final_txid.unwrap_or_default());
                    }
                    // Spent without a preimage: our own refund — or a
                    // same-seed machine's settlement we haven't derived yet
                    // (our record still says FundedB). Re-arm the chain
                    // reconciliation (#201) to find out; nothing to do here.
                    self.request_reconcile(&rec.swap_id);
                    return Ok(None);
                }
                self.try_refund_due(rec, "b")
            }
            // Bob waiting on Alice's chain-A funding. The `funded` message is a
            // hint; we detect (or rediscover) the chain-A HTLC by its derivable
            // script and advance once it is n_a-confirmed, then fund chain B
            // (fund() re-verifies chain A as a reorg guard before committing).
            // If it has not confirmed by the timelock-relative safety deadline,
            // abort cleanly — nothing is locked on our side at `accepted`.
            (Role::Participant, State::Accepted) => {
                if let Some((outpoint, confs)) = self.locate_funding(rec, "a")? {
                    if confs >= u64::from(rec.n_a) {
                        let mut updated = rec.clone();
                        updated.htlc_a_txid = Some(outpoint.txid.to_string());
                        updated.htlc_a_vout = Some(outpoint.vout);
                        updated.htlc_a_height = Some(
                            self.backend(&rec.chain_a)?
                                .tip_height()?
                                .saturating_sub(confs),
                        );
                        updated.state = State::FundedA;
                        self.store.put(&updated)?;
                        if self.auto_fund {
                            let (funded, env) = self.fund(&updated.swap_id)?;
                            if let Some(cp) = funded.counterparty_identity.clone() {
                                // Best-effort: the initiator also chain-watches.
                                let _ = self.relay_send_all(&cp, &env);
                            }
                            return event("auto-fund", "chain-A confirmed; funded chain B".into());
                        }
                        return event(
                            "funded-a",
                            "chain-A HTLC confirmed; ready to fund chain B".into(),
                        );
                    }
                }
                if self.funding_wait_expired(rec) {
                    self.abort(
                        &rec.swap_id,
                        "chain-A funding not confirmed before the safety deadline",
                    )?;
                    return event(
                        "abort-timeout",
                        "chain-A funding not confirmed in time; aborted (nothing locked)".into(),
                    );
                }
                Ok(None)
            }
            // Retry the taker's leg-B funding (rc6 #2): the fund may have failed
            // to BROADCAST after the state advanced to FundedA — e.g. a locked
            // wallet (RPC -13) — stranding the swap with no retry. Re-attempt each
            // tick so it self-heals once the wallet is unlocked; fund() is
            // idempotent (adopts an on-chain funding rather than double-funding).
            (Role::Participant, State::FundedA) => {
                if !self.auto_fund {
                    return Ok(None);
                }
                // Past the §7.4 fund deadline leg B can never be safely funded, and
                // nothing is locked on our side — abort cleanly (maker refunds A at T1).
                if self.fund_deadline_passed(rec) {
                    self.abort(
                        &rec.swap_id,
                        "missed the chain-B fund deadline (wallet locked too long?)",
                    )?;
                    return event(
                        "abort-fund-deadline",
                        "too late to fund chain B; aborted (nothing locked on our side)".into(),
                    );
                }
                match self.fund(&rec.swap_id) {
                    Ok((funded, env)) => {
                        if let Some(cp) = funded.counterparty_identity.clone() {
                            let _ = self.relay_send_all(&cp, &env);
                        }
                        event("auto-fund", "retried chain-B funding".into())
                    }
                    // Hard-P2 queue (2026-08-09): waiting for our own change
                    // to confirm is a narrated wait, never a tick error; the
                    // §7.4 gate above bounds it.
                    Err(e) if e.downcast_ref::<FundingQueued>().is_some() => {
                        event("funding-queued", format!("chain B: {e:#}"))
                    }
                    Err(e) => Err(e),
                }
            }
            // C8: a swap stalled in a PRE-FUNDING state (`created`/`accepted`)
            // past the timeout is auto-aborted. Nothing is locked on-chain
            // before funding, so this loses no money — it just clears a
            // handshake the counterparty abandoned (init sent but never
            // accepted, or accept sent but the maker never funded). `abort`
            // marks the record `Aborted` and best-effort relays an `abort` to
            // the counterparty. Guarded on `created_at > 0`: a record predating
            // the timestamp field deserializes to 0 and must NOT be judged
            // infinitely old.
            (_, State::Created | State::Accepted)
                if rec.created_at > 0
                    && local_now().saturating_sub(rec.created_at) >= pre_funding_timeout_secs() =>
            {
                // Rescue safety (#54): a node restored from the accept snapshot is
                // `Accepted` with NO funding pointer even when our leg is already
                // funded on chain. `abort()` assumes nothing is committed (its
                // guard is pointer-based), so aborting here would strand a funded
                // leg. Rediscover our own leg by its derivable script FIRST: if
                // it is on chain, adopt the pointer and advance to the funded
                // state so the refund/redeem path — not a false abort — governs
                // the committed funds. Only a genuinely unfunded, stale handshake
                // aborts. (Participant `Accepted` is handled by an earlier arm.)
                let our_leg = match rec.role {
                    Role::Initiator => "a",
                    Role::Participant => "b",
                };
                // Only a swap PAST the accept handshake has a derivable funding
                // script; a `Created` record (no accept yet) can't build
                // `swap_params`, so `locate_funding` errors with "no accept yet"
                // and — via `?` — kills THIS tick before the `abort()` below ever
                // runs. That left a stalled pre-accept swap logging the same error
                // every tick and NEVER auto-timing-out, lingering in "active
                // swaps" forever. Treat an unbuildable script as "nothing funded"
                // and fall through to the clean pre-funding abort; a real backend
                // error (params buildable) still propagates.
                let located = if self.swap_params(rec).is_ok() {
                    self.locate_funding(rec, our_leg)?
                } else {
                    None
                };
                if let Some((outpoint, confs)) = located {
                    let mut updated = rec.clone();
                    match rec.role {
                        Role::Initiator => {
                            updated.htlc_a_txid = Some(outpoint.txid.to_string());
                            updated.htlc_a_vout = Some(outpoint.vout);
                            updated.htlc_a_height = Some(
                                self.backend(&rec.chain_a)?
                                    .tip_height()?
                                    .saturating_sub(confs),
                            );
                            updated.state = State::FundedA;
                        }
                        Role::Participant => {
                            updated.htlc_b_txid = Some(outpoint.txid.to_string());
                            updated.htlc_b_vout = Some(outpoint.vout);
                            updated.htlc_b_height = Some(
                                self.backend(&rec.chain_b)?
                                    .tip_height()?
                                    .saturating_sub(confs),
                            );
                            updated.state = State::FundedB;
                        }
                    }
                    self.store.put(&updated)?;
                    return event(
                        "rescue-adopt-funding",
                        format!(
                            "adopted our funded leg {our_leg}; state {:?}",
                            updated.state
                        ),
                    );
                }
                // Hard-P2 queue (2026-08-09): an initiator whose funding is
                // waiting for its own change to confirm is NOT a stale
                // handshake. This arm out-prioritizes the retry arm below
                // once the timeout passes, so retry the fund RIGHT HERE and
                // keep waiting while the §7.4 leg-A window is open; any
                // other failure falls through to the clean abort as before.
                if rec.role == Role::Initiator
                    && rec.state == State::Accepted
                    && self.auto_fund
                    && self.swap_params(rec).is_ok()
                    && !self.fund_deadline_passed_a(rec)
                {
                    match self.fund(&rec.swap_id) {
                        Ok((funded, env)) => {
                            if let Some(cp) = funded.counterparty_identity.clone() {
                                let _ = self.relay_send_all(&cp, &env);
                            }
                            return event("auto-fund", "retried chain-A funding".into());
                        }
                        Err(e) if e.downcast_ref::<FundingQueued>().is_some() => {
                            return event("funding-queued", format!("chain A: {e:#}"));
                        }
                        Err(_) => {} // genuinely stuck — abort below
                    }
                }
                self.abort(&rec.swap_id, "pre-funding handshake timed out")?;
                event(
                    "abort-timeout",
                    format!("no funding within {}s; aborted", pre_funding_timeout_secs()),
                )
            }
            // Retry the maker's leg-A funding (rc6 #2), mirroring the taker's
            // FundedA retry. The recv-driven fund may have failed to broadcast
            // (locked wallet → -13) with the state left at Accepted. Re-attempt
            // each tick; the C8 timeout-abort above matches first once expired,
            // so this only runs inside the pre-funding window. Idempotent fund().
            (Role::Initiator, State::Accepted) => {
                if !self.auto_fund {
                    return Ok(None);
                }
                match self.fund(&rec.swap_id) {
                    Ok((funded, env)) => {
                        if let Some(cp) = funded.counterparty_identity.clone() {
                            let _ = self.relay_send_all(&cp, &env);
                        }
                        event("auto-fund", "retried chain-A funding".into())
                    }
                    // Hard-P2 queue: narrate, never a tick error — bounded
                    // by the C8 branch above once the timeout passes.
                    Err(e) if e.downcast_ref::<FundingQueued>().is_some() => {
                        event("funding-queued", format!("chain A: {e:#}"))
                    }
                    Err(e) => Err(e),
                }
            }
            _ => Ok(None),
        }
    }

    /// Run the due-refund of `leg` after an isolated redeem-side attempt
    /// (`Flow`): a finished redeem side returns its own outcome; a fallen-
    /// through one refunds if due; a FAILED one (the other chain's backend
    /// down) still refunds if due, and only reports the failure when no
    /// refund fired — so an outage on the chain we don't need never blocks
    /// recovery on the chain we do (security review 2026-09-09 #9).
    fn refund_after(
        &self,
        rec: &SwapRecord,
        leg: &str,
        redeem_side: Result<Flow>,
    ) -> Result<Option<TickEvent>> {
        match redeem_side {
            Ok(Flow::Done(outcome)) => Ok(outcome),
            Ok(Flow::Refund) => self.try_refund_due(rec, leg),
            Err(err) => match self.try_refund_due(rec, leg)? {
                Some(refunded) => Ok(Some(refunded)),
                None => Err(err.context(format!(
                    "chain-{} unavailable (leg-{leg} refund checked independently: not due)",
                    if leg == "a" { "B" } else { "A" }
                ))),
            },
        }
    }

    /// Refund leg `leg` if its timelock has matured and the HTLC is still
    /// unspent; otherwise do nothing (the next tick retries).
    fn try_refund_due(&self, rec: &SwapRecord, leg: &str) -> Result<Option<TickEvent>> {
        let (chain, locktime) = match leg {
            "a" => (&rec.chain_a, rec.t1),
            _ => (&rec.chain_b, rec.t2),
        };
        let backend = self.backend(chain)?;
        // Conservative (min) MTP for refund readiness (M6) — matches refund().
        if backend.tip_median_time_min()? < u64::from(locktime) {
            return Ok(None);
        }
        // Locate the funding by the stored pointer, FALLING BACK to a spk-based
        // chain scan if the pointer is dead (`locate_funding`'s fallback). This
        // self-heals a pointer left stale by a funding RBF whose local bookkeeping
        // didn't land — normally `maybe_resync_funding_v1` has already re-adopted
        // it long before T1; this fallback keeps the refund correct even if that
        // arm never ran (e.g. the swap spent the whole window under a downed
        // daemon): without it a stale pointer reads as "already spent" and the
        // auto-refund would silently never fire.
        // `None` = genuinely nothing to refund (a real spend / not funded yet).
        let Some((outpoint, _confs)) = self.locate_funding(rec, leg)? else {
            let recorded = match leg {
                "a" => rec.htlc_a_txid.is_some(),
                _ => rec.htlc_b_txid.is_some(),
            };
            if recorded {
                // We RECORDED a funding that is now gone: someone spent it (a
                // same-seed machine, the counterparty) — re-arm the chain
                // reconciliation (#201) instead of silently idling forever on
                // a stale state.
                self.request_reconcile(&rec.swap_id);
            }
            return Ok(None);
        };
        // If the live outpoint differs from what we recorded, the record is stale
        // (post-RBF). Re-sync the pointer AND drop the pre-signed refund (it was
        // built against the old outpoint), so `refund()` rebuilds against the live
        // one; persist before refunding so the fix is durable.
        let stored = match leg {
            "a" => rec.htlc_a_txid.as_deref().zip(rec.htlc_a_vout),
            _ => rec.htlc_b_txid.as_deref().zip(rec.htlc_b_vout),
        };
        let live_txid = outpoint.txid.to_string();
        if stored != Some((live_txid.as_str(), outpoint.vout)) {
            let mut fixed = rec.clone();
            fixed.refund_tx_hex = None; // stale: signed against the old outpoint
            match leg {
                "a" => {
                    fixed.htlc_a_txid = Some(live_txid.clone());
                    fixed.htlc_a_vout = Some(outpoint.vout);
                }
                _ => {
                    fixed.htlc_b_txid = Some(live_txid.clone());
                    fixed.htlc_b_vout = Some(outpoint.vout);
                }
            }
            self.store.put(&fixed)?;
        }
        let updated = self.refund(&rec.swap_id)?;
        Ok(Some(TickEvent {
            swap_id: rec.swap_id.clone(),
            action: "auto-refund".into(),
            detail: updated.final_txid.unwrap_or_default(),
        }))
    }

    /// Nurse our unconfirmed HTLC spend (v1 redeem/refund) toward the live
    /// market, not by a market-blind geometric step. The unified strategy
    /// (post-mortem 2026-06-25, `fee-bump-design.md` §2.3):
    ///
    /// - **Block-driven cadence** — act at most once per block (`last_action_height`);
    ///   the 30s tick that produced the live-mainnet fee storm now backs out within
    ///   the same block.
    /// - **Market-tracking, value-capped target** — [`FeeBumpPolicy::target_feerate`]
    ///   = `min(market, value_at_risk·cap, ceiling)`; it can never bid 159 sat/vB
    ///   into a 1 sat/vB market, and never exceeds the amount being claimed.
    /// - **Bump only when it clears BIP125 Rule 4** — the target must beat the
    ///   current feerate by the node's incremental-relay fee (A4), else there is
    ///   nothing relayable to do.
    /// - **Evicted-only rebroadcast** — when no bump is warranted, re-anchor the
    ///   *same* tx only if it actually fell out of the mempool; steady state is
    ///   silent (no per-tick wallet churn).
    ///
    /// Only called with a 0-confirmation tx (callers gate on confirmations).
    fn maybe_bump(&self, rec: &SwapRecord, backend: &MultiBackend) -> Result<Option<TickEvent>> {
        let Some(tx_hex) = &rec.final_tx_hex else {
            return Ok(None); // record predates fee-bumping support
        };
        let tip_height = backend.tip_height()?;
        let old_tx: bitcoin::Transaction =
            bitcoin::consensus::encode::deserialize(&hex::decode(tx_hex)?)
                .context("corrupt final_tx_hex")?;
        let old_txid = old_tx.compute_txid().to_string();
        let (leg, chain, amount, is_redeem) = match (rec.role, rec.state) {
            (Role::Initiator, State::RedeemedB) => ('b', &rec.chain_b, rec.amount_b, true),
            (Role::Participant, State::Completed) => ('a', &rec.chain_a, rec.amount_a, true),
            (Role::Initiator, State::Refunded) => ('a', &rec.chain_a, rec.amount_a, false),
            (Role::Participant, State::Refunded) => ('b', &rec.chain_b, rec.amount_b, false),
            _ => return Ok(None),
        };
        let htlc = self.settlement_leg_htlc(rec, leg)?;
        // Deadline distance for a redeem (None for refunds), BEFORE the cadence
        // guard: the final band escalates cadence too.
        let remaining = if is_redeem {
            let deadline = match rec.role {
                // Our chain-B claim races the participant's refund, which
                // on a chain without BIP113 can confirm `skew` before T2.
                Role::Initiator => u64::from(rec.t2).saturating_sub(refund_skew(chain)),
                _ => u64::from(rec.t1).saturating_sub(action_margins_for(chain).2),
            };
            let now = deadline_clock(chain.network, local_now(), backend.tip_median_time()?);
            Some(deadline.saturating_sub(now))
        } else {
            None
        };
        // Step 0: act at most once per block — EXCEPT a redeem inside the final
        // escalation band, which re-arms every tick (REDEEM_FINAL_BAND_SECS: a
        // fee run-up or the 2→1 band flip mid-interval must not wait a block).
        if tip_height == rec.last_action_height
            && remaining.is_none_or(|r| r > REDEEM_FINAL_BAND_SECS)
        {
            return Ok(None);
        }

        let destination = old_tx
            .output
            .first()
            .context("settlement has no output")?
            .script_pubkey
            .clone();
        let vsize = if is_redeem {
            htlc.redeem_vsize()
        } else {
            htlc.refund_vsize()
        };
        let old_fee = amount.saturating_sub(
            old_tx
                .output
                .first()
                .context("settlement has no output")?
                .value
                .to_sat(),
        );
        let old_feerate_kvb = old_fee.saturating_mul(1000) / vsize.max(1);

        // Step 3: market-tracking, value-capped target. This nurses redeem and
        // refund (both claim spends) → value-capped, NOT the funding fee ceiling.
        // For REDEEM (#47) the market estimate is deadline-aware: escalate the
        // conf_target as the redeem's confirm-by deadline nears (Initiator leg-B
        // → T2; Participant leg-A → T1 − redeem-a margin), because a redeem that
        // misses its timelock loses the leg. Refunds keep the cheap baseline (we
        // are the only spender — no counterparty race).
        let (conf_target, conservative) = match remaining {
            Some(r) => redeem_conf_target(r, backend.funding_conf_target()),
            None => (6, false),
        };
        // sat/kvB throughout — Core/Electrum quote BTC/kvB, so keep that native
        // resolution instead of rounding the market to a whole sat/vB.
        let market_kvb = backend.fee_rate_for_kvb(conf_target, conservative)?;
        let target_kvb = self.fee_bump.claim_feerate_kvb(market_kvb, amount, vsize);

        // Step 4 gate: bump when the market has risen above what the tx already
        // pays — nothing to do otherwise (the "already paying enough" no-op that
        // escalate() lacked). Re-anchor the existing tx only if it was evicted
        // (step 5). The BIP125 Rule-4 increment is enforced by the ABSOLUTE
        // `new_fee` floor below, NOT by the gate: with a 1-sat/vB increment the
        // old integer gate `target < old + incr` collapsed to exactly this
        // `target <= old` test, so keeping the increment in the gate too (now in
        // precise kvB) would wrongly refuse a sub-sat/vB rise that master acted on.
        let incr_kvb = backend.incremental_relay_feerate_kvb()?;
        // Rule 4 constrains the ABSOLUTE fee: the replacement must pay at least
        // `incr * vsize` more than the tx it evicts. Compute both fees in sat
        // (kvB × vsize, rounded up) and floor to old_fee + incr·vsize — otherwise
        // the node rejects the RBF (-26).
        let new_fee = target_kvb
            .saturating_mul(vsize)
            .div_ceil(1000)
            .max(old_fee.saturating_add(incr_kvb.saturating_mul(vsize).div_ceil(1000)));
        // Core-accurate dust for the real sweep output type (P2WPKH → 294), not
        // the conservative 546 — else a small-value claim bump is refused when
        // the network would still relay it.
        // Raised to the chain's dust floor (Pepecoin/Dogecoin 0.01).
        let dustless = amount
            > new_fee
                + crate::swap::dust_threshold(
                    &old_tx
                        .output
                        .first()
                        .context("settlement has no output")?
                        .script_pubkey,
                )
                .max(htlc.min_output_sat);
        if target_kvb <= old_feerate_kvb || !dustless {
            return self.reanchor_if_evicted(rec, backend, &old_tx, &old_txid);
        }

        // Step 4: build and broadcast the higher-fee replacement, then record the
        // block we acted in so we don't act again until the next block.
        let script = htlc.witness_script();
        let outpoint = old_tx
            .input
            .iter()
            .find(|input| spends_script(input, &script))
            .context("settlement has no matching HTLC input")?
            .previous_output;
        let seed = self.store.seed()?;
        let key = v1_swap_key(&seed, rec, coin_of(chain)?)?;
        let new_tx = if is_redeem {
            let preimage = parse_hash(
                rec.preimage
                    .as_deref()
                    .context("no preimage for redeem bump")?,
            )?;
            build_redeem_tx(
                &htlc,
                outpoint,
                amount,
                destination,
                new_fee,
                &preimage,
                &key,
            )?
        } else {
            build_refund_tx(&htlc, outpoint, amount, destination, new_fee, &key)?
        };
        let txid = self.broadcast_swap_tx(
            rec.derive_scope,
            rec.adopted,
            &rec.swap_id,
            backend,
            &new_tx,
        )?;
        let mut updated = rec.clone();
        updated.final_txid = Some(txid.to_string());
        updated.final_tx_hex = Some(bitcoin::consensus::encode::serialize_hex(&new_tx));
        updated.last_action_height = tip_height;
        self.store.put(&updated)?;
        Ok(Some(TickEvent {
            swap_id: rec.swap_id.clone(),
            action: "fee-bump".into(),
            detail: format!(
                "{txid} (fee {old_fee} -> {new_fee} sat, {:.3} -> {:.3} sat/vB)",
                old_feerate_kvb as f64 / 1000.0,
                target_kvb as f64 / 1000.0
            ),
        }))
    }

    /// Step 5 of the bump loop: when no fee bump is warranted, re-broadcast the
    /// *same* tx (same txid — invisible to the wallet) only if it actually fell
    /// out of the mempool. In steady state the tx is present, so this is a silent
    /// no-op — eliminating the per-tick rebroadcast that the old escalator emitted.
    fn reanchor_if_evicted(
        &self,
        rec: &SwapRecord,
        backend: &MultiBackend,
        old_tx: &bitcoin::Transaction,
        old_txid: &str,
    ) -> Result<Option<TickEvent>> {
        if backend.is_in_mempool(old_txid)? {
            return Ok(None); // present → nothing to do
        }
        let txid =
            self.broadcast_swap_tx(rec.derive_scope, rec.adopted, &rec.swap_id, backend, old_tx)?;
        Ok(Some(TickEvent {
            swap_id: rec.swap_id.clone(),
            action: "rebroadcast".into(),
            detail: txid.to_string(),
        }))
    }

    /// Nurse an unconfirmed settlement (redeem/refund) with the two RBF-race
    /// protections from the 2026-08-10 post-mortem, in order:
    ///
    /// 1. **Adopt the winner.** When the HTLC outpoint is already spent by a
    ///    DIFFERENT tx that is provably our own settlement — a pre-bump
    ///    version that won the mining race while `final_txid` tracked the
    ///    replacement — re-point `final_*` at it instead of nursing dead hex.
    ///    The settlement twin of [`Self::maybe_resync_funding_v1`].
    /// 2. **Never error-loop on a spent input.** A rebroadcast/bump rejected
    ///    with "inputs missing or spent" means some other version settled the
    ///    HTLC: re-arm the chain reconciliation (#201) — its terminal matrix
    ///    judges by whom — and report an event. Propagating the error (the old
    ///    behavior) aborted the arm each tick BEFORE any reconcile could be
    ///    requested, wedging the record forever while the funds sat safely in
    ///    the wallet.
    fn nurse_settlement(
        &self,
        rec: &SwapRecord,
        backend: &MultiBackend,
    ) -> Result<Option<TickEvent>> {
        if let Some(ev) = self.adopt_settlement_winner(rec, backend)? {
            return Ok(Some(ev));
        }
        match self.maybe_bump(rec, backend) {
            Err(e) if crate::chain::is_inputs_spent(&e) => {
                self.request_reconcile(&rec.swap_id);
                Ok(Some(TickEvent {
                    swap_id: rec.swap_id.clone(),
                    action: "settlement-conflict".into(),
                    detail: format!(
                        "settlement inputs already spent — reconciling from chain ({e:#})"
                    ),
                }))
            }
            other => other,
        }
    }

    /// The HTLC of one UTXO leg, for the nurses that work on a single leg
    /// (funding resync and fee bump, settlement fee bump). An all-UTXO swap
    /// builds it from the whole-swap parameters, as ever; a swap with an
    /// account leg has none, so its UTXO leg is built leg-locally — the
    /// nurses must work for it too.
    fn settlement_leg_htlc(&self, rec: &SwapRecord, leg: char) -> Result<crate::htlc::Htlc> {
        #[cfg(feature = "account-coins")]
        if crate::account::record_has_account_leg(rec) {
            return Self::utxo_leg_htlc(rec, leg);
        }
        let params = self.swap_params(rec)?;
        match leg {
            'a' => params.htlc_a(),
            _ => params.htlc_b(),
        }
    }

    /// Step 1 of [`Self::nurse_settlement`]: find the tx actually spending
    /// the settled HTLC outpoint. If it is not the recorded settlement but IS
    /// provably ours ([`settlement_spend_is_ours`]), adopt it as `final_*` so
    /// the confirmation watch converges on the version the chain picked. A
    /// foreign spend re-arms reconciliation instead — never adopted.
    fn adopt_settlement_winner(
        &self,
        rec: &SwapRecord,
        backend: &MultiBackend,
    ) -> Result<Option<TickEvent>> {
        let Some(tx_hex) = &rec.final_tx_hex else {
            return Ok(None); // record predates fee-bumping support
        };
        let old_tx: bitcoin::Transaction =
            bitcoin::consensus::encode::deserialize(&hex::decode(tx_hex)?)
                .context("corrupt final_tx_hex")?;
        let old_txid = old_tx.compute_txid();
        let (leg, from_height, is_redeem) = match (rec.role, rec.state) {
            (Role::Initiator, State::RedeemedB) => ('b', rec.htlc_b_height, true),
            (Role::Participant, State::Completed) => ('a', rec.htlc_a_height, true),
            (Role::Initiator, State::Refunded) => ('a', rec.htlc_a_height, false),
            (Role::Participant, State::Refunded) => ('b', rec.htlc_b_height, false),
            _ => return Ok(None),
        };
        let htlc = self.settlement_leg_htlc(rec, leg)?;
        let hash_h = parse_hash(&rec.hash_h)?;
        let script = htlc.witness_script();
        let (Some(outpoint), Some(destination)) = (
            old_tx
                .input
                .iter()
                .find(|input| spends_script(input, &script))
                .map(|input| input.previous_output),
            old_tx
                .output
                .first()
                .map(|output| output.script_pubkey.clone()),
        ) else {
            return Ok(None);
        };
        let spend =
            backend.find_spend_tx(&outpoint, &htlc.script_pubkey(), from_height.unwrap_or(0))?;
        let Some((spend_tx, _height)) = spend else {
            return Ok(None); // unspent or invisible — the nurse takes it from here
        };
        let spend_txid = spend_tx.compute_txid();
        if spend_txid == old_txid {
            return Ok(None); // the recorded settlement itself — pending, not a race
        }
        if !settlement_spend_is_ours(&spend_tx, outpoint, &destination, &hash_h, is_redeem) {
            // Foreign spend (e.g. the counterparty's settlement won a §7.4
            // window race): only a fresh classification can judge it (#201).
            self.request_reconcile(&rec.swap_id);
            return Ok(Some(TickEvent {
                swap_id: rec.swap_id.clone(),
                action: "settlement-conflict".into(),
                detail: format!(
                    "HTLC {outpoint} spent by foreign tx {spend_txid} — reconciling from chain"
                ),
            }));
        }
        let mut updated = rec.clone();
        updated.final_txid = Some(spend_txid.to_string());
        updated.final_tx_hex = Some(bitcoin::consensus::encode::serialize_hex(&spend_tx));
        self.store.put(&updated)?;
        Ok(Some(TickEvent {
            swap_id: rec.swap_id.clone(),
            action: "settlement-pointer-heal".into(),
            detail: format!(
                "{old_txid} -> {spend_txid} (our settlement won the RBF race under the \
                 replaced txid; confirmation watch repointed)"
            ),
        }))
    }

    /// v1 funding nurse: RBF-bump our own unconfirmed funding (`leg` = "a"/"b")
    /// when the market has risen above the rate it went out at, before the
    /// fund-margin deadline. Returns an event only when it bumps (or skips on a
    /// recoverable `bumpfee` failure); a silent `Ok(None)` is the common no-op.
    ///
    /// Liveness only, never a loss: a stalled funding refunds at the timelock. RBF
    /// is safe vs the counterparty because they detect the lock by **scriptPubKey,
    /// not txid** (`find_funding` → `scantxoutset raw(<spk>)`), so an RBF that keeps
    /// the HTLC output identical is invisible to them — and we run only while the
    /// funding is unconfirmed, before they have waited out the confirmations. The
    /// v1 refund is a single-key CLTV spend, so re-signing it against the new
    /// outpoint is purely local (no counterparty round).
    fn maybe_bump_funding_v1(
        &self,
        rec: &SwapRecord,
        leg: &str,
        backend: &MultiBackend,
    ) -> Result<Option<TickEvent>> {
        let htlc = self.settlement_leg_htlc(rec, if leg == "a" { 'a' } else { 'b' })?;
        let (chain, amount, txid, vout) = match leg {
            "a" => (
                &rec.chain_a,
                rec.amount_a,
                rec.htlc_a_txid.as_deref(),
                rec.htlc_a_vout,
            ),
            _ => (
                &rec.chain_b,
                rec.amount_b,
                rec.htlc_b_txid.as_deref(),
                rec.htlc_b_vout,
            ),
        };
        let (Some(txid), Some(vout)) = (txid, vout) else {
            return Ok(None); // our leg isn't funded yet
        };
        let htlc_spk = htlc.script_pubkey();
        let outpoint = OutPoint {
            txid: bitcoin::Txid::from_str(txid)?,
            vout,
        };
        // Only nurse while the funding is unconfirmed; once it has a confirmation
        // (or vanished) there is nothing to bump.
        match backend.get_txout(&outpoint, &htlc_spk)? {
            Some(txout) if txout.confirmations == 0 => {}
            _ => return Ok(None),
        }
        // Deadline gate against this leg's OWN refund timelock on its OWN chain
        // (leg A → T1, leg B → T2), with the fund margin. Past it, stop bumping and
        // let it stall → refund.
        let deadline = if leg == "a" { rec.t1 } else { rec.t2 };
        let net = chain.network;
        let (fund_margin, _, _) = action_margins_for(chain);
        let now = deadline_clock(net, local_now(), backend.tip_median_time()?);
        if !action_safe(now, fund_margin, deadline) {
            return Ok(None);
        }
        // Recompute the broadcast feerate; chase market, bounded by the policy
        // ceiling AND the funds-gate reservation (× old_feerate, so the bump stays
        // within the headroom that gate set aside). All sat/kvB — the estimator's
        // native resolution — so a sub-integer market and the tx's true feerate
        // (fee/vsize, NOT truncated to a whole sat/vB) are compared exactly.
        let (old_fee, fvsize) = backend.wallet_tx_fee_vsize(txid)?;
        let old_feerate_kvb = old_fee.saturating_mul(1000) / fvsize.max(1);
        let market_kvb = backend.fee_rate_for_kvb(backend.funding_conf_target(), false)?;
        let incr_kvb = backend.incremental_relay_feerate_kvb()?;
        // Chase market (floored to the Rule-4 minimum so the RBF is ACCEPTED, not
        // rejected as it was in the field — see `funding_bump_rate_kvb`), or a
        // no-op when the market hasn't moved.
        let Some(rate_kvb) = funding_bump_rate_kvb(
            old_feerate_kvb,
            market_kvb,
            incr_kvb,
            self.fee_bump.chain_ceiling_sat_kvb(backend.params()),
            self.fee_bump.funding.reservation_mult,
        ) else {
            return Ok(None);
        };
        // RBF via the wallet. A recoverable failure (insufficient funds — the funds
        // gate is a soft pre-flight, not a lock — or not-replaceable) is a graceful
        // no-op for this tick, never a crash: the funding stalls → refund.
        let new_txid = match backend.wallet_bumpfee(txid, rate_kvb) {
            Ok(t) => t,
            Err(e) => {
                // Descendant refusal gets its own event (2026-08-09
                // post-mortem): replacing a parent with own-wallet children
                // would orphan them, so both wallet backends refuse with
                // Core's "descendants in the wallet" phrasing. Under the
                // confirmed-only funding rule no SWAP funding can be such a
                // child anymore — this catches ordinary sends the user
                // chained on the funding's change.
                let msg = format!("{e:#}");
                let action = if msg.contains("descendants in the wallet") {
                    "funding-bump-skipped-descendants"
                } else {
                    "funding-bump-skipped"
                };
                return Ok(Some(TickEvent {
                    swap_id: rec.swap_id.clone(),
                    action: action.into(),
                    detail: format!("leg {leg}: {msg}"),
                }));
            }
        };
        // Bookkeeping AFTER the on-chain bump succeeded: re-locate the HTLC
        // output on the replacement — from the WALLET'S OWN copy of the tx it
        // just built (a purely local, race-free read; fetching it back from a
        // chain server raced the server's index in the field: Electrum answered
        // "missing transaction" for a seconds-old broadcast), falling back to
        // the server fetch only on a backend with no local wallet copy — then
        // rebuild/re-sign the refund and persist pointer + refund in one atomic
        // put (`repoint_funding_v1`). If any of this fails the bump has ALREADY
        // happened, so we must NOT propagate a hard error: emit a warning
        // carrying the new txid and let [`Self::maybe_resync_funding_v1`]
        // re-adopt the live outpoint by script on a later tick — self-healing.
        // The same self-heal covers a crash before the put.
        let bookkeep = || -> Result<()> {
            let new_vout = match backend.wallet_tx(&new_txid)? {
                Some(tx) => htlc_vout_in(&tx, &htlc_spk, amount)
                    .context("replacement dropped the HTLC output")?,
                None => backend.find_vout(&new_txid, &hex::encode(htlc_spk.as_bytes()))?,
            };
            let new_outpoint = OutPoint {
                txid: bitcoin::Txid::from_str(&new_txid)?,
                vout: new_vout,
            };
            self.repoint_funding_v1(rec, leg, backend, new_outpoint, None)
        };
        if let Err(e) = bookkeep() {
            return Ok(Some(TickEvent {
                swap_id: rec.swap_id.clone(),
                action: "funding-bump-resync-pending".into(),
                detail: format!(
                    "leg {leg}: bumped to {new_txid} but local refund update failed \
                     ({e:#}); the pointer resync will re-adopt it"
                ),
            }));
        }
        Ok(Some(TickEvent {
            swap_id: rec.swap_id.clone(),
            action: "funding-fee-bump".into(),
            detail: format!(
                "leg {leg}: {new_txid} (funding {:.3} -> {:.3} sat/vB)",
                old_feerate_kvb as f64 / 1000.0,
                rate_kvb as f64 / 1000.0
            ),
        }))
    }

    /// Re-point leg `leg`'s funding record at `outpoint` and re-sign the
    /// single-key CLTV refund against it, persisted in ONE atomic put — the
    /// pointer and its refund must never diverge (a refund signed against a
    /// dead outpoint is unspendable). Purely local: the v1 refund key is ours
    /// alone, no counterparty round. `height` updates the leg's funding-height
    /// anchor when the caller knows it (the resync path); `None` keeps the
    /// recorded one (the nurse path — the replacement is unconfirmed).
    fn repoint_funding_v1(
        &self,
        rec: &SwapRecord,
        leg: &str,
        backend: &MultiBackend,
        outpoint: OutPoint,
        height: Option<u64>,
    ) -> Result<()> {
        let htlc = self.settlement_leg_htlc(rec, if leg == "a" { 'a' } else { 'b' })?;
        let (chain, amount) = match leg {
            "a" => (&rec.chain_a, rec.amount_a),
            _ => (&rec.chain_b, rec.amount_b),
        };
        let seed = self.store.seed()?;
        let key = v1_swap_key(&seed, rec, coin_of(chain)?)?;
        let destination = backend
            .params()
            .parse_address(&backend.wallet_new_address()?)?;
        // Per-chain ceiling instead of the Bitcoin-scaled operator one.
        let ceiling_vb = self.fee_bump.chain_ceiling_sat_kvb(backend.params()) / 1000;
        let fee = spend_fee_sat(
            self.fee_bump.target_feerate_capped(
                backend.fee_rate_sat_per_vb()?,
                amount,
                htlc.refund_vsize(),
                ceiling_vb,
            ),
            htlc.refund_vsize(),
        );
        let refund_tx = build_refund_tx(&htlc, outpoint, amount, destination, fee, &key)?;
        let mut updated = rec.clone();
        updated.refund_tx_hex = Some(bitcoin::consensus::encode::serialize_hex(&refund_tx));
        match leg {
            "a" => {
                updated.htlc_a_txid = Some(outpoint.txid.to_string());
                updated.htlc_a_vout = Some(outpoint.vout);
                updated.htlc_a_height = height.or(updated.htlc_a_height);
            }
            _ => {
                updated.htlc_b_txid = Some(outpoint.txid.to_string());
                updated.htlc_b_vout = Some(outpoint.vout);
                updated.htlc_b_height = height.or(updated.htlc_b_height);
            }
        }
        self.store.put(&updated)
    }

    /// Heal a STALE own-leg funding pointer: the record names an outpoint that
    /// no longer resolves while the derivable HTLC script has a live output
    /// elsewhere — the aftermath of a funding RBF whose local bookkeeping
    /// didn't land (`funding-bump-resync-pending`), or of a wallet-level bump
    /// made outside the engine. Until this arm existed, that "will re-sync"
    /// promise was kept only by the T1-gated refund path
    /// ([`Self::try_refund_due`]), so a stale pointer sat for the whole pre-T1
    /// window: the progress dock froze at "your lock confirming 0/n" against a
    /// buried replacement (field case, 2026-08-05), the nurse went silent (a
    /// dead outpoint reads as "nothing to bump"), and — worse, on the
    /// participant's own leg B — the reveal watch
    /// (`find_spend_witness(outpoint_b, ..)`) watched a dead outpoint, so the
    /// maker's reveal could slip by unseen. Re-adopt the live outpoint and
    /// re-sign the refund. A live pointer is untouched; a spent or invisible
    /// funding is left to the arms that know how to judge spends (redeem
    /// detection, [`Self::try_refund_due`]'s reconcile re-arm).
    fn maybe_resync_funding_v1(
        &self,
        rec: &SwapRecord,
        leg: &str,
        backend: &MultiBackend,
    ) -> Result<Option<TickEvent>> {
        let htlc = self.settlement_leg_htlc(rec, if leg == "a" { 'a' } else { 'b' })?;
        let (txid, vout) = match leg {
            "a" => (rec.htlc_a_txid.as_deref(), rec.htlc_a_vout),
            _ => (rec.htlc_b_txid.as_deref(), rec.htlc_b_vout),
        };
        let (Some(txid), Some(vout)) = (txid, vout) else {
            return Ok(None); // our leg isn't funded yet — nothing to heal
        };
        let stored = OutPoint {
            txid: bitcoin::Txid::from_str(txid)?,
            vout,
        };
        if backend.get_txout(&stored, &htlc.script_pubkey())?.is_some() {
            return Ok(None); // pointer resolves to a live output — not stale
        }
        let Some((live, confs)) = self.locate_funding(rec, leg)? else {
            return Ok(None); // spent or invisible — not ours to judge here
        };
        if live == stored {
            return Ok(None); // belt: the two reads disagree — change nothing
        }
        let height = backend.tip_height()?.saturating_sub(confs);
        match self.repoint_funding_v1(rec, leg, backend, live, Some(height)) {
            Ok(()) => Ok(Some(TickEvent {
                swap_id: rec.swap_id.clone(),
                action: "funding-pointer-resync".into(),
                detail: format!(
                    "leg {leg}: {stored} -> {live} (stale post-RBF pointer healed; \
                     refund re-signed)"
                ),
            })),
            // Recoverable (locked wallet, backend hiccup): warn and let the
            // next tick retry — the live lock itself is safely on-chain.
            Err(e) => Ok(Some(TickEvent {
                swap_id: rec.swap_id.clone(),
                action: "funding-resync-skipped".into(),
                detail: format!("leg {leg}: live lock {live} found but re-point failed ({e:#})"),
            })),
        }
    }
}

// ---------------------------------------------------------------------
// Board-driven coordination (Corkboard offers + blind relay) — see
// crate::board for the flow. These methods are additive: the manual
// file-based handshake keeps working without any board.
// ---------------------------------------------------------------------

impl Engine {
    /// All configured boards (comma-separated URLs). Offers, takes,
    /// relay messages go to every board; mail is polled
    /// from every board — so two parties only need *one* board in
    /// common.
    fn boards(&self) -> Result<Vec<(String, Box<dyn crate::board::Noticeboard + '_>)>> {
        let mut boards: Vec<(String, Box<dyn crate::board::Noticeboard + '_>)> = Vec::new();
        if let Some(urls) = self.board_url.as_deref() {
            for url in urls.split(',').map(str::trim).filter(|u| !u.is_empty()) {
                boards.push((
                    url.to_string(),
                    Box::new(crate::board::BoardClient::new(url)),
                ));
            }
        }
        // One logical Nostr board aggregates all configured relays; its
        // cursor key is `relay_cursor:nostr`. The relay URLs are consumed by
        // the async service, not here — NostrBoard only reads/writes the
        // local buffers.
        let nostr_configured = self
            .nostr_relays
            .as_deref()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        if nostr_configured {
            boards.push((
                "nostr".to_string(),
                Box::new(crate::nostr_board::NostrBoard::new(&self.store)),
            ));
        }
        ensure!(
            !boards.is_empty(),
            "no boards configured (set --board-url and/or --nostr-relay)"
        );
        Ok(boards)
    }

    /// Offers from ONE configured board, for the browse view: the board named
    /// `sel` if it matches (an HTTP corkboard URL, or `"nostr"`), else the first
    /// configured. Distinct from the post/take fan-out (which hits every board)
    /// — the UI browses a single board at a time. Works for the HTTP corkboard
    /// and the Nostr board alike, since both implement
    /// [`Noticeboard`](crate::board::Noticeboard). (This is
    /// what `boardlistoffers` calls; the old HTTP-only selector errored under a
    /// relays-only config.)
    pub fn list_board_offers(&self, sel: Option<&str>) -> Result<Vec<crate::messages::Envelope>> {
        let boards = self.boards()?;
        let chosen = match sel.map(str::trim).filter(|s| !s.is_empty()) {
            Some(name) => boards.iter().find(|(n, _)| n == name),
            None => boards.first(),
        }
        .with_context(|| match sel {
            Some(s) => format!("board '{s}' not configured"),
            None => "no boards configured".to_string(),
        })?;
        let offers = chosen.1.offers()?;
        // Honor our own local revocations. A withdrawn offer can still linger on a
        // stateless HTTP corkboard, or be re-served by a relay before the NIP-09
        // deletion propagates — so filter anything we've locally blocked
        // (`offer_revoked:<swap_id>`, the same marker the take guards check). Without
        // this, navigating away from and back to the board re-lists an offer the
        // maker just withdrew.
        let mut kept = Vec::with_capacity(offers.len());
        for o in offers {
            if self
                .store
                .meta_get(&format!("offer_revoked:{}", o.swap_id))?
                .is_some()
            {
                continue;
            }
            // Hard compatibility gate: a posting from an incompatible release
            // (unknown protocol name or a different wire epoch) never reaches
            // the corkboard — dropped here at the serving point, which covers
            // HTTP boards (served live, uncached) and any cache rows written
            // before an upgrade changed what this build speaks.
            if !crate::board::offer_compatible(&o) {
                continue;
            }
            kept.push(o);
        }
        Ok(kept)
    }

    // ---- Encrypted swap-state rescue (issue #54) ----

    /// Publish an encrypted-to-self snapshot of a v1 swap record. Taken once
    /// after `accept`: the negotiated params make any funding we commit
    /// refundable — and (via the seed preimage / chain-extracted secret)
    /// completable — from the seed alone. Best-effort across boards.
    fn snapshot_v1(&self, rec: &SwapRecord) -> Result<()> {
        let body = serde_json::json!({
            "v": 1,
            "record": serde_json::to_value(rec)?,
            "next_index": self.store.peek_next_swap_index()?,
        });
        // v1 snapshots once (accept) — no later state to outrank.
        self.publish_snapshot_body(&rec.swap_id, body, 0)
    }

    /// Publish an encrypted-to-self snapshot of a v2 record. Taken at `accept`
    /// (leg-A refund basis for the initiator) and again at `Signed`, where the
    /// record additionally carries the assembled adaptor signatures — the one
    /// datum that is neither seed- nor chain-derivable — so the swap can be
    /// COMPLETED, not just refunded, from the record alone.
    fn snapshot_v2(&self, rec: &AdaptorSwapRecord) -> Result<()> {
        let body = serde_json::json!({
            "v": 2,
            "record": serde_json::to_value(rec)?,
            "next_index": self.store.peek_next_swap_index()?,
        });
        // State rank: the Signed snapshot must strictly REPLACE the accept one
        // on the relay even when both publish within the same second — a
        // rescued maker restored to `accepted` cannot re-handshake (the
        // counterparty's nonces are consumed) and would strand until refund.
        let seq = match rec.state {
            AdaptorState::Created | AdaptorState::Accepted => 0,
            _ => 1,
        };
        self.publish_snapshot_body(&rec.swap_id, body, seq)
    }

    fn publish_snapshot_body(
        &self,
        swap_id: &str,
        body: serde_json::Value,
        seq: u64,
    ) -> Result<()> {
        let env = self.signed_envelope("swapstate", swap_id, body)?;
        let me = self.store.seed()?.identity_pubkey()?.to_string();
        let blob = crate::board::seal_envelope(&me, &env)?;
        for (_, board) in self.boards()? {
            let _ = board.publish_snapshot(swap_id, &blob, seq); // best-effort per board
        }
        Ok(())
    }

    /// Tombstone a swap's rescue snapshot once it reaches a terminal state, so a
    /// machine restored from seed never resurrects a finished swap.
    fn tombstone_swap(&self, swap_id: &str) -> Result<()> {
        for (_, board) in self.boards()? {
            let _ = board.tombstone_snapshot(swap_id);
        }
        Ok(())
    }

    /// Rebuild in-flight swaps from encrypted-to-self relay snapshots — the
    /// seed-only cross-machine recovery path (#54). `blobs` are the sealed
    /// `PACTSEALED1:` payloads pactd fetched from our own snapshot events. Each
    /// is decrypted with our identity key, its inner signature verified, and the
    /// record adopted IFF we have no local record for that swap_id (local always
    /// wins) and it is not terminal. Restores the next-swap-index high-water
    /// mark so a reissued index can never reuse a completed swap's keys. Returns
    /// `(restored, seen)`. The scheduler then drives each rescued swap to
    /// completion or refund via chain-watch — all later state is derivable.
    pub fn rescue_from_blobs(&self, blobs: &[String]) -> Result<(usize, usize)> {
        let (kp, me, have) = self.rescue_context()?;
        let mut restored = 0usize;
        let mut hi = self.store.peek_next_swap_index()?;
        for blob in blobs {
            match self.rescue_decode(&kp, &me, blob) {
                Ok((rec, next_index)) => {
                    // Only raise OUR counter from an OWN-scope snapshot (§3): a
                    // foreign swap's index lives in another machine's counter
                    // space under a different scope, so it can never collide with
                    // ours — raising from it would just waste indices. Legacy
                    // (scope 0) snapshots are foreign to a real machine.
                    if self.drives(rec.derive_scope(), false) {
                        hi = hi.max(next_index);
                    }
                    if !have.contains(rec.swap_id()) && !rec.terminal() {
                        // §1 invariant: clear `adopted` on import (must never
                        // travel). An own-scope record then drives via the drive
                        // rule; a foreign-scope one stays FOLLOWED until an
                        // explicit, confirm-gated take-over sets `adopted`.
                        // §5.2: fast-forward the snapshot-frozen state to chain
                        // reality first — an own-scope record starts DRIVING on
                        // the next tick, and driving a settled/moved-on past is
                        // exactly the re-fund hazard the reconstruction closes.
                        // Best-effort: inconclusive classification restores the
                        // record as-is (the drive arms self-heal).
                        match rec.with_adopted_cleared() {
                            RescuedRecord::V1(mut r) => {
                                if let Some(note) = self.fast_forward_v1(&mut r) {
                                    eprintln!("rescue {}: {note}", r.swap_id);
                                }
                                self.store.put(&r)?
                            }
                            RescuedRecord::V2(mut r) => {
                                if let Some(note) = self.fast_forward_v2(&mut r) {
                                    eprintln!("rescue {}: {note}", r.swap_id);
                                }
                                self.store.put_adaptor(&r)?
                            }
                        }
                        restored += 1;
                    }
                }
                Err(e) => eprintln!("rescue: skipping unreadable snapshot: {e:#}"),
            }
        }
        self.store.set_next_swap_index_at_least(hi)?;
        Ok((restored, blobs.len()))
    }

    /// Take over a **followed** swap so THIS machine starts driving it (§4/§5 of
    /// docs/design/MULTI_MACHINE_122.md): set the mutable `adopted` flag on the local
    /// record — the `derive_scope` (immutable salt) is never touched, so the
    /// swap keeps re-deriving its keys from the ORIGINATING machine's scope. From
    /// the next tick the drive rule (`drives`) returns true and the swap graduates
    /// from observe-only to full `tick_one` driving in place; the broadcast belt
    /// then permits its redeems/refunds.
    ///
    /// SAFETY: this is the one deliberate door through the partition wall. The
    /// caller MUST have confirmed the originating machine is stopped (the UI's
    /// "the other machine is stopped" / "recovered after re-import" dialog) —
    /// that confirmation IS the safety model. Two live machines both driving one
    /// swap can double-fund it. Idempotent; errors only if no such swap exists.
    ///
    /// Returns whether the adoption is REFUND-ONLY (v2 whose cooperative-redeem
    /// payout this machine cannot receive — including an INCONCLUSIVE wallet
    /// probe, which the redeem gates treat identically), so the caller can
    /// surface the verdict instead of it living only in a log line (state-matrix
    /// audit X-2). The gate itself is re-evaluated per tick, so a later
    /// successful probe re-enables completion without another takeover.
    pub fn take_over_swap(&self, swap_id: &str) -> Result<bool> {
        if let Ok(mut rec) = self.store.get(swap_id) {
            rec.adopted = true;
            // A swap with an account leg has its own fast-forward; it refuses
            // the takeover when the chain cannot be read (nothing is written).
            #[cfg(feature = "account-coins")]
            if crate::account::record_has_account_leg(&rec) {
                if let Some(note) = self.fast_forward_mixed(&mut rec)? {
                    eprintln!("takeover {swap_id}: {note}");
                }
                self.store.put(&rec)?;
                return Ok(false);
            }
            Self::drop_followed_terminal_v1(&mut rec);
            // §5.2 (docs/design/STATE_RECONSTRUCTION.md): align the snapshot-frozen
            // state with fresh chain reality BEFORE the first driving tick —
            // an already-settled swap becomes history (never re-driven, never
            // re-funded), an in-flight one resumes at the right arm.
            if let Some(note) = self.fast_forward_v1(&mut rec) {
                eprintln!("takeover {swap_id}: {note}");
            }
            self.store.put(&rec)?;
            return Ok(false); // v1 pins no payout destination — never gated
        }
        if let Ok(mut rec) = self.store.get_adaptor(swap_id) {
            // Payout-custody note (multi-machine): a v2 cooperative redeem is
            // pinned to the sweep address fixed in the MuSig2 sighash at init.
            // If THIS machine's wallet doesn't own that address, COMPLETING the
            // redeem would send the proceeds to the originating machine's wallet.
            // But a REFUND pays a fresh current-wallet address we always own, so
            // adoption must still succeed — otherwise a funded v2 leg left behind
            // by a dead machine can never be reclaimed at all (the followed record
            // drives neither redeem nor refund). So we ADOPT regardless; the
            // redeem driver (`adaptor_tick_one`) independently refuses to complete
            // to a foreign wallet (`v2_owns_redeem_payout`), riding the swap to its
            // refund instead. A sweep-unset v2 falls back to a seed-derived
            // destination (always ours); v1 pins no destination, so neither is
            // gated here.
            let refund_only = !self.v2_owns_redeem_payout(&rec)?;
            if refund_only {
                eprintln!(
                    "takeover {swap_id}: the cooperative-redeem payout is a wallet this \
                     machine does not control — adopted REFUND-ONLY. To complete a \
                     cooperative redeem, attach the owning wallet (or an Electrum view \
                     for the coin)."
                );
            }
            rec.adopted = true;
            Self::drop_followed_terminal_v2(&mut rec);
            if let Some(note) = self.fast_forward_v2(&mut rec) {
                eprintln!("takeover {swap_id}: {note}");
            }
            self.store.put_adaptor(&rec)?;
            return Ok(refund_only);
        }
        bail!("unknown swap {swap_id} — nothing to take over");
    }

    /// A FOLLOWED record's state is display-only, and the display reaches
    /// `Refunded` as soon as EITHER leg is refunded (`Completed` once both are
    /// claimed) — it says nothing about OUR settlement. Adopted as-is, such a
    /// record lands in the driver's "nurse our own refund/claim" arm with no
    /// transaction of its own to nurse, and the leg we still have locked is
    /// never reclaimed. So a takeover drops a terminal state that no own
    /// settlement backs (`final_txid` unset, not latched `settled`) down to
    /// what the funding pointers prove; the fast-forward then moves it
    /// forward again from a fresh chain read, and the driving arms — every
    /// one chain-guarded — take it from there. A driven record never matches:
    /// its own claim/refund writes `final_txid` with the state, and a
    /// reconciled loss is latched `settled`.
    fn drop_followed_terminal_v1(rec: &mut SwapRecord) {
        if !matches!(rec.state, State::Completed | State::Refunded)
            || rec.settled
            || rec.final_txid.is_some()
        {
            return;
        }
        rec.state = if rec.htlc_b_txid.is_some() {
            State::FundedB
        } else if rec.htlc_a_txid.is_some() {
            State::FundedA
        } else {
            State::Accepted
        };
    }

    /// v2 twin of [`Engine::drop_followed_terminal_v1`]. v2 runs entirely in
    /// `Signed`, which is exactly "both adaptor signatures assembled"; a
    /// record without them can only ride to its refund, from `Accepted`.
    fn drop_followed_terminal_v2(rec: &mut AdaptorSwapRecord) {
        if !matches!(rec.state, AdaptorState::Completed | AdaptorState::Refunded)
            || rec.settled
            || rec.final_txid_a.is_some()
            || rec.final_txid_b.is_some()
        {
            return;
        }
        rec.state = if rec.adaptor_sig_a.is_some() && rec.adaptor_sig_b.is_some() {
            AdaptorState::Signed
        } else {
            AdaptorState::Accepted
        };
    }

    /// The (sweep address, chain) a v2 takeover must own to COMPLETE the swap:
    /// the pinned destination of the cooperative redeem for the leg this
    /// record's role would claim (initiator → leg B / `sweep_b`, participant →
    /// leg A / `sweep_a`). `None` when the sweep is unset — the redeem then
    /// falls back to a seed-derived destination, which every same-seed machine
    /// owns, so there is nothing to gate. Pure (role + record fields only), so
    /// the role→leg mapping is unit-testable without a backend.
    fn v2_takeover_payout(rec: &AdaptorSwapRecord) -> Option<(&str, &ChainRef)> {
        let (sweep, chain) = match rec.role {
            Role::Initiator => (rec.sweep_b.as_deref(), &rec.chain_b),
            Role::Participant => (rec.sweep_a.as_deref(), &rec.chain_a),
        };
        sweep.filter(|s| !s.is_empty()).map(|s| (s, chain))
    }

    /// Whether THIS machine can COMPLETE the cooperative redeem — its proceeds
    /// land in a wallet we control. True when the sweep is seed-derived (unset,
    /// [`Self::v2_takeover_payout`] → `None`) or a core-wallet address this
    /// machine owns. When false, a driven/adopted swap must ride to its REFUND
    /// (which pays a fresh address we always own) rather than redeem to the
    /// originating machine's (possibly dead) wallet. Gates the auto-redeem in
    /// [`Self::adaptor_tick_one`]; the takeover path only warns (adoption stays
    /// allowed so the refund can be driven).
    fn v2_owns_redeem_payout(&self, rec: &AdaptorSwapRecord) -> Result<bool> {
        match Self::v2_takeover_payout(rec) {
            None => Ok(true), // seed-derived fallback — always ours
            Some((addr, chain)) => {
                Ok(self.backend(chain)?.wallet_owns_address(addr)? == Some(true))
            }
        }
    }

    /// Read-only twin of [`Engine::rescue_from_blobs`]: count the snapshots
    /// that WOULD be adopted, without adopting anything or moving the index
    /// high-water mark. This is the detection half of the gated rescue (#54):
    /// pactd surfaces the count + the two-machines warning and waits for an
    /// explicit `restorefromrelay` — silently re-driving a swap that another
    /// live machine on the same seed is still driving can double-fund it.
    pub fn rescue_preview(&self, blobs: &[String]) -> Result<(usize, usize)> {
        let (kp, me, have) = self.rescue_context()?;
        let mut pending = 0usize;
        for blob in blobs {
            match self.rescue_decode(&kp, &me, blob) {
                Ok((rec, _)) if !have.contains(rec.swap_id()) && !rec.terminal() => pending += 1,
                Ok(_) => {}
                Err(e) => eprintln!("rescue: skipping unreadable snapshot: {e:#}"),
            }
        }
        Ok((pending, blobs.len()))
    }

    /// Auto-import OTHER machines' relay snapshots as FOLLOWED records — the
    /// ungated visibility half of the multi-machine design (#163, §3–§5 of
    /// docs/design/MULTI_MACHINE_122.md). The confirm gate protects DRIVING (takeover /
    /// `restorefromrelay`), not read-only visibility: a same-seed standby must
    /// see the primary's in-flight swaps in its dock without any confirm.
    ///
    /// Per decoded snapshot (same-identity, encrypted-to-self — the #54
    /// machinery):
    /// - skip if the swap_id already exists locally, was follow-purged
    ///   (`purged_foreign:` memo, via [`Engine::rescue_context`]) or the
    ///   snapshot is terminal — a lingering relay snapshot never re-imports;
    /// - skip OWN-scope snapshots: that is the #54 self-rescue case, which
    ///   stays confirm-gated (`rescuestatus` warning + explicit
    ///   `restorefromrelay`, unchanged). A LEGACY machine scope (bare
    ///   `Engine::open` — harness/CLI, no partition) drives *everything*, so it
    ///   skips every snapshot here: an auto-import would instantly auto-DRIVE
    ///   it, the exact double-drive the gate exists to prevent;
    /// - skip LEGACY (scope 0) snapshots: a pre-upgrade record could be ANY
    ///   machine's — legacy is foreign to everyone and recoverable only via the
    ///   gated path (§1);
    /// - otherwise (foreign nonzero scope) import as FOLLOWED: `adopted` forced
    ///   false ([`RescuedRecord::with_adopted_cleared`], §1 — it must never
    ///   travel), the swap counter NOT raised (own-scope-only by design, §3),
    ///   and no nonce secrets — snapshots carry only the record + `next_index`,
    ///   never `nonce_sessions` (§1 invariant). The record then flows through
    ///   the existing routing: `drives()` = false → the read-only follow
    ///   evaluator; pactd's `listswaps` stamps `source = "foreign"` +
    ///   `machine_label` so the dock groups it per machine.
    ///
    /// Returns one `followed-imported` [`TickEvent`] per newly-followed swap so
    /// the activity log shows why a swap appeared. Idempotent: a second scan
    /// over the same blobs imports nothing.
    pub fn follow_foreign_from_blobs(&self, blobs: &[String]) -> Result<Vec<TickEvent>> {
        let (kp, me, have) = self.rescue_context()?;
        let mut events: Vec<TickEvent> = Vec::new();
        // A swap can surface as more than one event in a single fetch (accept +
        // Signed snapshots across relays). Mirror `rescue_from_blobs`: every
        // matching blob is stored (keyed upsert — last wins, exactly the proven
        // restore semantics), but announce each swap only once.
        let mut announced: std::collections::HashSet<String> = std::collections::HashSet::new();
        for blob in blobs {
            let rec = match self.rescue_decode(&kp, &me, blob) {
                Ok((rec, _next_index)) => rec,
                Err(e) => {
                    eprintln!("follow: skipping unreadable snapshot: {e:#}");
                    continue;
                }
            };
            if rec.terminal() {
                continue;
            }
            if have.contains(rec.swap_id()) {
                // Already following this swap. A LATER (Signed) snapshot can carry
                // the v2 adaptor MATERIAL a pre-sign import lacked (nonces, partial
                // sigs, assembled adaptor sigs) — refresh JUST that so a takeover
                // can COMPLETE the cooperative redeem, not only refund. The
                // followed record's STATE stays chain-derived (never taken from a
                // snapshot — chain-only); v1 carries no such material.
                if let RescuedRecord::V2(snap) = &rec {
                    if let Some(ev) = self.refresh_followed_material_v2(snap)? {
                        if announced.insert(snap.swap_id.clone()) {
                            events.push(ev);
                        }
                    }
                }
                continue;
            }
            let scope = rec.derive_scope();
            if self.drives(scope, false) || scope == 0 {
                continue; // ours-to-drive or legacy — both stay confirm-gated
            }
            // Import-time reconstruction (docs/design/STATE_RECONSTRUCTION.md): a
            // snapshot whose swap is provably settled on-chain must not enter
            // the dock as a ghost (the 2026-07-12 "Locking your BTC… forever"
            // field bug — the snapshot lingers because only the owner
            // tombstones it). Mark it purged so it never re-imports, and say
            // why once. Best-effort: any inconclusiveness imports as usual and
            // the follow evaluator settles it on a later tick.
            if self.rescued_record_resolved(&rec) {
                let swap_id = rec.swap_id().to_string();
                let _ = self
                    .store
                    .meta_set(&format!("{PURGED_FOREIGN_PREFIX}{swap_id}"), "1");
                if announced.insert(swap_id.clone()) {
                    events.push(TickEvent {
                        swap_id,
                        action: "followed-skipped-terminal".into(),
                        detail: "another machine's swap is already settled on-chain; not importing"
                            .into(),
                    });
                }
                continue;
            }
            let swap_id = rec.swap_id().to_string();
            match rec.with_adopted_cleared() {
                RescuedRecord::V1(r) => self.store.put(&r)?,
                RescuedRecord::V2(r) => self.store.put_adaptor(&r)?,
            }
            if announced.insert(swap_id.clone()) {
                let label = crate::machine::machine_label(crate::keys::DeriveScope(scope));
                events.push(TickEvent {
                    swap_id,
                    action: "followed-imported".into(),
                    detail: format!(
                        "following another machine's swap ({label}) from its relay snapshot — read-only until taken over"
                    ),
                });
            }
        }
        Ok(events)
    }

    /// A followed v2 record first seen PRE-SIGN (accept snapshot) holds the
    /// swap's scripts but not the adaptor MATERIAL (nonces, partial sigs,
    /// assembled adaptor sigs) — enough to observe and, on takeover, REFUND a
    /// stalled leg, but not to COMPLETE the cooperative redeem. When the owner's
    /// later Signed snapshot surfaces, fill that material in — POSITIVE-ONLY (only
    /// gaps, never overwrite) — so a takeover can finish the swap. Deliberately
    /// leaves the record's STATE and chain-discovered funding pointers untouched:
    /// the followed story stays CHAIN-derived (the material is drive data, not
    /// state). No-op for records we drive (ours/adopted) or that already hold it.
    fn refresh_followed_material_v2(&self, snap: &AdaptorSwapRecord) -> Result<Option<TickEvent>> {
        let Ok(mut rec) = self.store.get_adaptor(&snap.swap_id) else {
            return Ok(None);
        };
        // Only a genuinely FOLLOWED record (foreign scope, not adopted); never
        // touch a swap we drive or a legacy scope.
        if self.drives(rec.derive_scope, rec.adopted) || rec.derive_scope == 0 {
            return Ok(None);
        }
        // The snapshot must actually carry material, and we only fill what we lack.
        let snap_has_material = snap.adaptor_sig_a.is_some() || snap.adaptor_sig_b.is_some();
        let we_have_material = rec.adaptor_sig_a.is_some() && rec.adaptor_sig_b.is_some();
        if !snap_has_material || we_have_material {
            return Ok(None);
        }
        // Positive-only gap fill: set an absent field from the snapshot, never
        // overwrite one we already hold, never null one out.
        let fill = |dst: &mut Option<String>, src: &Option<String>| -> bool {
            if dst.is_none() && src.is_some() {
                dst.clone_from(src);
                true
            } else {
                false
            }
        };
        let mut changed = false;
        changed |= fill(&mut rec.their_pubnonce_a, &snap.their_pubnonce_a);
        changed |= fill(&mut rec.their_pubnonce_b, &snap.their_pubnonce_b);
        changed |= fill(&mut rec.their_partial_a, &snap.their_partial_a);
        changed |= fill(&mut rec.their_partial_b, &snap.their_partial_b);
        changed |= fill(&mut rec.adaptor_sig_a, &snap.adaptor_sig_a);
        changed |= fill(&mut rec.adaptor_sig_b, &snap.adaptor_sig_b);
        changed |= fill(&mut rec.counterparty_identity, &snap.counterparty_identity);
        changed |= fill(&mut rec.bob_swap_a, &snap.bob_swap_a);
        changed |= fill(&mut rec.bob_swap_b, &snap.bob_swap_b);
        changed |= fill(&mut rec.bob_refund_b, &snap.bob_refund_b);
        changed |= fill(&mut rec.sweep_a, &snap.sweep_a);
        changed |= fill(&mut rec.sweep_b, &snap.sweep_b);
        if !changed {
            return Ok(None);
        }
        self.store.put_adaptor(&rec)?; // status-only write — never a broadcast
        Ok(Some(TickEvent {
            swap_id: snap.swap_id.clone(),
            action: "followed-material-refreshed".into(),
            detail:
                "picked up the signing material from another machine's Signed backup — a takeover can now complete this swap, not just refund"
                    .into(),
        }))
    }

    /// Shared setup for a rescue pass: identity keypair + pubkey and the set
    /// of swap ids we already hold locally (local always wins over a snapshot).
    fn rescue_context(
        &self,
    ) -> Result<(
        bitcoin::secp256k1::Keypair,
        String,
        std::collections::HashSet<String>,
    )> {
        let seed = self.store.seed()?;
        let kp = seed.identity_keypair()?;
        let me = seed.identity_pubkey()?.to_string();
        let mut have: std::collections::HashSet<String> = std::collections::HashSet::new();
        for r in self.store.list()? {
            have.insert(r.swap_id);
        }
        for r in self.store.list_adaptor()? {
            have.insert(r.swap_id);
        }
        // §5 already-purged memo: a followed swap we purged on deep terminal must
        // NOT re-import from its lingering relay snapshot (the follower never
        // tombstones the shared snapshot — only the owner does, or it harmlessly
        // lingers). Treat purged ids as "already have" so rescue skips them,
        // avoiding the import→evaluate→purge→re-import churn.
        for (key, _) in self.store.meta_with_prefix(PURGED_FOREIGN_PREFIX)? {
            if let Some(id) = key.strip_prefix(PURGED_FOREIGN_PREFIX) {
                have.insert(id.to_string());
            }
        }
        Ok((kp, me, have))
    }

    /// Decrypt + validate one snapshot blob. Returns the decoded record and the
    /// counter high-water mark stamped into the snapshot.
    fn rescue_decode(
        &self,
        kp: &bitcoin::secp256k1::Keypair,
        me: &str,
        blob: &str,
    ) -> Result<(RescuedRecord, u32)> {
        let env = crate::board::open_envelope(kp, blob)?;
        messages::verify(&env)?;
        ensure!(env.msg_type == "swapstate", "not a swapstate snapshot");
        ensure!(env.from == me, "snapshot is not ours");
        let next_index = env
            .body
            .get("next_index")
            .and_then(|x| x.as_u64())
            .unwrap_or(0) as u32;
        let rec_val = env.body.get("record").context("snapshot has no record")?;
        let rec = match env.body.get("v").and_then(|x| x.as_u64()) {
            Some(1) => RescuedRecord::V1(serde_json::from_value(rec_val.clone())?),
            Some(2) => RescuedRecord::V2(serde_json::from_value(rec_val.clone())?),
            _ => bail!("unknown snapshot version"),
        };
        Ok((rec, next_index))
    }

    /// Seal to the recipient identity, then best-effort send to every
    /// board; success if any accepted. Board operators see only
    /// ciphertext addressed to a pubkey.
    fn relay_send_all(&self, to: &str, envelope: &Envelope) -> Result<()> {
        let blob = crate::board::seal_envelope(to, envelope)?;
        let relay = self.signed_envelope(
            "relay_post",
            &envelope.swap_id,
            serde_json::json!({"to": to, "blob": blob, "created": local_now()}),
        )?;
        let mut last_err = None;
        let mut sent = false;
        for (_, board) in self.boards()? {
            match board.relay_send_authenticated(&relay) {
                Ok(()) => sent = true,
                Err(err) => last_err = Some(err),
            }
        }
        if sent {
            Ok(())
        } else {
            Err(last_err.unwrap_or_else(|| anyhow::anyhow!("no boards")))
        }
    }

    /// Fund our leg AND relay the resulting `funded` envelope to the
    /// counterparty — what the auto-fund path does. The plain [`Engine::fund`]
    /// only broadcasts and RETURNS the envelope; a manual fund (e.g. a recovery
    /// via the `fund` RPC) must also notify, else the maker is never told and
    /// falls back to chain-watch (#5). Best-effort relay: the counterparty also
    /// chain-watches, so a relay hiccup doesn't strand the swap.
    pub fn fund_and_notify(&self, swap: &str) -> Result<(SwapRecord, Envelope)> {
        let (record, envelope) = self.fund(swap)?;
        if let Some(cp) = record.counterparty_identity.clone() {
            let _ = self.relay_send_all(&cp, &envelope);
        }
        Ok((record, envelope))
    }

    fn identity(&self) -> Result<String> {
        Ok(self.store.seed()?.identity_pubkey()?.to_string())
    }

    /// The reference "now" for fixing absolute timelocks in board-driven
    /// swaps: the latest of our clock and both chains' MTP. A lagging
    /// local clock (or, on regtest, mocktime-advanced chains) must never
    /// produce an HTLC that is already refundable at creation.
    fn coordination_now(&self, chain_a: &ChainRef, chain_b: &ChainRef) -> Result<u64> {
        let mtp_a = self.chain_clock(chain_a)?;
        let mtp_b = self.chain_clock(chain_b)?;
        Ok(local_now().max(mtp_a).max(mtp_b))
    }

    /// The clock a chain compares timelocks against: a UTXO chain's median
    /// time, an account chain's head-block time.
    fn chain_clock(&self, chain: &ChainRef) -> Result<u64> {
        #[cfg(feature = "account-coins")]
        if is_account_chain(chain) {
            let seed = self.store.seed()?;
            let leg = crate::account::build_tvm_wallet_leg(
                &seed,
                &chain.coin_id,
                chain.network,
                self.account_endpoints(&chain.coin_id),
            )?;
            return account_leg::AccountLeg::now_secs(&leg)
                .map_err(|e| anyhow::anyhow!(e.to_string()));
        }
        self.backend(chain)?.tip_median_time()
    }

    /// Post a signed offer advert to the board. Returns the offer id.
    pub fn post_board_offer(
        &self,
        network: Network,
        give: (String, u64),
        get: (String, u64),
        t1_secs: u32,
        t2_secs: u32,
        ttl_secs: Option<u64>,
        protocol: Option<&str>,
    ) -> Result<String> {
        self.ensure_network_allowed(network)?;
        // The maker is the initiator — chain A is what they give.
        validate_offer_offsets_skewed(
            network,
            t1_secs,
            t2_secs,
            locktime_skew(&give.0, network),
            locktime_skew(&get.0, network),
        )?;
        // Reject a swap that could fund but then strand, unspendable above dust
        // once fees are paid near its deadline — BEFORE it ever reaches a board.
        // Each leg against its own chain's minimum.
        let chain_a = ChainRef {
            coin_id: give.0.clone(),
            network,
        };
        let chain_b = ChainRef {
            coin_id: get.0.clone(),
            network,
        };
        ensure_leg_values_viable_for((&chain_a, give.1), (&chain_b, get.1))?;
        let proto = resolve_offer_protocol(&give.0, &get.0, network, protocol)?;
        if is_account_chain(&chain_a) || is_account_chain(&chain_b) {
            // An account leg is contract-settled: HTLC only, and only against
            // an HTLC-capable UTXO chain.
            ensure!(
                proto == crate::PROTOCOL_VERSION,
                "{}<->{} can only run as a {} swap",
                give.0,
                get.0,
                crate::PROTOCOL_VERSION
            );
            ensure_mixed_pair_supported(&chain_a, &chain_b)?;
        }
        // Don't advertise a swap we can't service: both legs' nodes must be live.
        self.ensure_chains_live(&[&chain_a, &chain_b])?;
        // We fund the `give` leg when this offer is taken — don't advertise a
        // swap the core wallet can't cover, and don't advertise more than the
        // wallet can cover across all our live offers in this coin combined.
        self.ensure_can_fund_new_offer(network, &give.0, give.1)?;
        let give_fp = Some(leg_fingerprint(&ChainRef {
            coin_id: give.0.clone(),
            network,
        })?);
        let get_fp = Some(leg_fingerprint(&ChainRef {
            coin_id: get.0.clone(),
            network,
        })?);
        let body = crate::board::OfferBody {
            wire: crate::wire_epoch(&proto),
            protocol: proto,
            network: format!("{network:?}").to_lowercase(),
            give_asset: give.0,
            give_amount: give.1,
            get_asset: get.0,
            get_amount: get.1,
            t1_secs,
            t2_secs,
            ttl_secs,
            created: local_now(),
            give_fp,
            get_fp,
        };
        // Offer ids are random nonces — swaps don't exist yet.
        use bitcoin::secp256k1::rand::RngCore;
        let mut nonce = [0u8; 8];
        bitcoin::secp256k1::rand::thread_rng().fill_bytes(&mut nonce);
        let offer =
            self.signed_envelope("offer", &hex::encode(nonce), serde_json::to_value(&body)?)?;
        let mut offer_id = None;
        for (_, board) in self.boards()? {
            offer_id = Some(board.post_offer(&offer)?);
        }
        let offer_id = offer_id.context("no boards accepted the offer")?;
        // Register in our own ledger (offer-lifecycle): the scheduler re-publishes
        // it to roll the relay TTL forward, and graceful shutdown revokes it.
        // `valid_for` mirrors expired()'s effective lifetime, so
        // `created + valid_for` is the FINAL expiry (after which we stop refreshing).
        self.store.my_offer_put(
            &offer.swap_id,
            &serde_json::to_string(&offer)?,
            body.created,
            ttl_secs.unwrap_or(24 * 3600),
            local_now(),
        )?;
        Ok(offer_id)
    }

    /// Withdraw an offer: signed revocation to every board (the listing
    /// disappears immediately) AND a local block, so a taker replaying
    /// the saved signed offer afterwards is refused. Withdrawing commits
    /// nothing — offers never lock funds.
    pub fn revoke_board_offer(&self, offer_id: &str) -> Result<()> {
        let revocation = self.signed_envelope("revoke", offer_id, serde_json::json!({}))?;
        self.store
            .meta_set(&format!("offer_revoked:{offer_id}"), "1")?;
        // Reflect in our own ledger so refresh skips it and the My-offers view
        // shows it withdrawn — but only from `live`, so the auto-revoke that fires
        // when a take commits doesn't overwrite the `taken` state. No-op if the
        // offer predates the registry.
        self.store.my_offer_mark_revoked(offer_id)?;
        let mut last_err = None;
        for (_, board) in self.boards()? {
            if let Err(err) = board.revoke(&revocation) {
                last_err = Some(err);
            }
        }
        match last_err {
            Some(err) => {
                Err(err.context("local block recorded, but a board rejected the revocation"))
            }
            None => Ok(()),
        }
    }

    /// Terminally revoke every live offer whose pair involves `coin_id` (either
    /// leg). Called at reconfigure time when a coin is removed — those offers can
    /// no longer be honored, so withdraw them for good BEFORE the relaunch's
    /// revoke-on-open would park them as `revoked_on_open`; a terminal `revoked`
    /// keeps them out of the revival dialog. Returns the revoked offer ids.
    /// Best-effort per offer: a board rejecting one revocation doesn't abort the
    /// rest, so a removed coin never leaves a serveable-looking listing behind.
    pub fn revoke_offers_for_coin(&self, coin_id: &str) -> Result<Vec<String>> {
        let mut revoked = Vec::new();
        for o in self.store.my_offers_live()? {
            let Ok(env) = serde_json::from_str::<Envelope>(&o.envelope) else {
                continue; // malformed local row — skip, don't block the removal
            };
            let Ok(body) = serde_json::from_value::<crate::board::OfferBody>(env.body) else {
                continue;
            };
            if body.give_asset == coin_id || body.get_asset == coin_id {
                if let Err(err) = self.revoke_board_offer(&o.offer_id) {
                    eprintln!(
                        "warning: revoke-on-coin-remove failed for {}: {err:#}",
                        o.offer_id
                    );
                }
                revoked.push(o.offer_id);
            }
        }
        Ok(revoked)
    }

    /// How often a live offer is re-published to roll its relay TTL forward.
    /// Must stay well under `pact_nostr::RELAY_TTL_SECS` (30 min) so a listing
    /// never lapses between refreshes while the maker is online.
    const REFRESH_SECS: u64 = 10 * 60;

    /// Offer-lifecycle maintenance, called every scheduler tick (it self-gates
    /// per offer via `last_refresh`, so it is cheap):
    ///  - past the maker-set FINAL expiry (`created + valid_for`) → retire the
    ///    offer (mark `expired` + de-list everywhere);
    ///  - otherwise, every `REFRESH_SECS`, re-publish the stored signed offer so
    ///    the Nostr listing's rolling relay TTL advances (addressable replace by
    ///    d-tag = swap_id). HTTP corkboards are stateless and keep a listing until
    ///    revoked, so they need no refresh.
    pub fn refresh_offers(&self) -> Result<Vec<TickEvent>> {
        let now = local_now();
        let mut events = Vec::new();
        for o in self.store.my_offers_live()? {
            let final_expiry = o.created.saturating_add(o.valid_for);
            // valid_for == 0 means "no expiry" — skip those.
            if o.valid_for != 0 && now >= final_expiry {
                // Mark expired FIRST so the de-list's auto-mark-revoked is a no-op
                // (it only flips `live`), keeping the terminal state `expired`.
                self.store.my_offer_set_state(&o.offer_id, "expired")?;
                if let Err(err) = self.revoke_board_offer(&o.offer_id) {
                    eprintln!("warning: could not de-list expired offer: {err:#}");
                }
                events.push(TickEvent {
                    swap_id: o.offer_id.clone(),
                    action: "offer-expired".into(),
                    detail: "past valid-for".into(),
                });
                continue;
            }
            if now.saturating_sub(o.last_refresh) >= Self::REFRESH_SECS {
                let offer: Envelope = serde_json::from_str(&o.envelope)?;
                for (name, board) in self.boards()? {
                    if name == "nostr" {
                        let _ = board.post_offer(&offer); // queues a fresh-TTL replace
                    }
                }
                self.store.my_offer_touch_refresh(&o.offer_id, now)?;
            }
        }
        Ok(events)
    }

    /// SOFT de-list of every live offer on a clean shutdown: tell the boards to
    /// drop the listing (so we don't advertise while offline) without touching
    /// any local state. Pure courtesy toward other users — without it their
    /// boards would keep showing our unhonorable listings until the relay TTL
    /// lapses. The deletion's own echo (a relay feeding it back to us on the
    /// next boot) is inert BY STATE: by the time it arrives,
    /// [`Self::retire_offers_on_open`] has already moved the rows to
    /// `revoked_on_open`/`expired`, and the withdraw-reconcile
    /// (`my_offer_mark_revoked`) only ever flips `live` rows — so the echo
    /// finds nothing to touch.
    pub fn delist_live_offers(&self) -> Result<usize> {
        let live = self.store.my_offers_live()?;
        let n = live.len();
        for o in &live {
            let revocation =
                match self.signed_envelope("revoke", &o.offer_id, serde_json::json!({})) {
                    Ok(env) => env,
                    Err(err) => {
                        eprintln!(
                            "warning: delist-on-close sign failed for {}: {err:#}",
                            o.offer_id
                        );
                        continue;
                    }
                };
            for (_, board) in self.boards()? {
                let _ = board.revoke(&revocation); // best-effort; TTL drops it anyway
            }
        }
        Ok(n)
    }

    /// On startup, sweep the offer ledger (revoke-on-open). Boot-time state is
    /// unknowable — the previous session may have closed cleanly, crashed, or
    /// an offer may have been withdrawn from another machine while we were
    /// offline — so instead of guessing and re-advertising possibly-stale
    /// terms, the engine retires firmly, per offer:
    ///  - a `live` OR already-parked (`revoked_on_open`) row past its own
    ///    validity (`created + valid_for`, when `valid_for != 0`) → terminal
    ///    `expired`, plus a board revocation as cleanup;
    ///  - a `live` row still within its validity → `revoked_on_open` + a signed
    ///    revocation to every board — parked for the UI's revive dialog;
    ///  - a parked row still within its validity stays parked untouched (e.g.
    ///    the app died mid-dialog — it is simply offered again).
    ///
    /// Revival is a FRESH post (`post_board_offer` with the same terms) under a
    /// NEW id — which also heals stale viewer-side tombstones by construction
    /// (an old deletion can never cover a new id). Returns how many offers are
    /// newly parked as revivable.
    pub fn retire_offers_on_open(&self) -> Result<usize> {
        // Fail closed while the seed is locked/unavailable: we could flip the
        // rows but not SIGN the board revocations, leaving stale listings up
        // with no queued deletion. Erroring out keeps the rows as they are so
        // the caller retries after unlock.
        self.store.seed()?;
        let now = local_now();
        let mut parked = 0;
        for o in self.store.my_offers_all()? {
            let live = o.state == "live";
            if !live && o.state != "revoked_on_open" {
                continue; // terminal (taken/revoked/expired) — nothing to do
            }
            // Mark FIRST in both arms so the revoke's auto-mark (which only
            // flips `live` → `revoked`) is a no-op and the row keeps its
            // terminal/revivable state — the same mark-first pattern as
            // `refresh_offers`' expiry path.
            if o.valid_for != 0 && now >= o.created.saturating_add(o.valid_for) {
                // Past its validity — no longer revivable, retire for good.
                self.store.my_offer_set_state(&o.offer_id, "expired")?;
                if let Err(err) = self.revoke_board_offer(&o.offer_id) {
                    eprintln!(
                        "warning: expiry sweep de-list failed for {}: {err:#}",
                        o.offer_id
                    );
                }
            } else if live {
                self.store
                    .my_offer_set_state(&o.offer_id, "revoked_on_open")?;
                if let Err(err) = self.revoke_board_offer(&o.offer_id) {
                    eprintln!("warning: revoke-on-open failed for {}: {err:#}", o.offer_id);
                }
                parked += 1;
            }
        }
        Ok(parked)
    }

    /// Take an offer from the board: remember it, signal interest to the
    /// maker through the relay (echoing the maker's signed offer so they
    /// can rebuild terms statelessly).
    pub fn take_board_offer(&self, offer_id: &str) -> Result<()> {
        let offer = self
            .boards()?
            .iter()
            .find_map(|(_, board)| {
                board
                    .offers()
                    .ok()?
                    .into_iter()
                    .find(|o| o.swap_id == offer_id)
            })
            .with_context(|| format!("offer {offer_id} not on any configured board"))?;
        messages::verify(&offer)?;
        let body: crate::board::OfferBody =
            serde_json::from_value(offer.body.clone()).context("malformed offer body")?;
        ensure!(
            body.protocol == crate::PROTOCOL_VERSION
                || body.protocol == crate::adaptor_swap::PROTOCOL_V2,
            "offer protocol {} unsupported",
            body.protocol
        );
        ensure!(
            body.wire == crate::wire_epoch(&body.protocol),
            "offer speaks {} wire v{}, this build speaks v{} — maker and taker must run compatible releases",
            body.protocol,
            body.wire,
            crate::wire_epoch(&body.protocol)
        );
        ensure!(!body.expired(local_now()), "offer has expired");
        ensure!(offer.from != self.identity()?, "that is our own offer");
        // Refuse to take a leg-too-small offer (e.g. from an older build without
        // this gate): it would fund but then strand, unspendable above dust.
        crate::swap::ensure_leg_values_viable(body.give_amount, body.get_amount)?;
        // Don't signal a take we can't honor: parse the offer's network, then
        // require both legs supported AND their nodes live before committing.
        let network = match body.network.as_str() {
            "regtest" => Network::Regtest,
            "testnet" => Network::Testnet,
            "mainnet" => Network::Mainnet,
            other => bail!("unsupported network in offer: {other}"),
        };
        self.ensure_network_allowed(network)?;
        let chain_a = ChainRef {
            coin_id: body.give_asset.clone(),
            network,
        };
        let chain_b = ChainRef {
            coin_id: body.get_asset.clone(),
            network,
        };
        ensure_pair_supported(&chain_a, &chain_b)?;
        // A contract-settled leg only exists in an HTLC swap.
        ensure!(
            body.protocol == crate::PROTOCOL_VERSION
                || !(is_account_chain(&chain_a) || is_account_chain(&chain_b)),
            "{}<->{} can only run as a {} swap",
            body.give_asset,
            body.get_asset,
            crate::PROTOCOL_VERSION
        );
        // The maker must define both coins exactly as we do.
        body.ensure_coins_match(network)?;
        // Each leg against its own chain's minimum (Pepecoin/Dogecoin
        // dust 0.01 coin), on top of the chain-agnostic gate.
        ensure_leg_values_viable_for((&chain_a, body.give_amount), (&chain_b, body.get_amount))?;
        self.ensure_chains_live(&[&chain_a, &chain_b])?;
        // Taking means WE fund the maker's `get` leg — refuse if we can't.
        self.ensure_can_fund(network, &body.get_asset, body.get_amount)?;
        self.store
            .put_pending_take(offer_id, &serde_json::to_string(&offer)?, local_now())?;
        // `taken_at` (signed, being part of the body) lets the maker drop a
        // take that reaches it stale — after our pending take will have
        // pruned itself — instead of committing to a dead handshake.
        let take = self.signed_envelope(
            "take",
            offer_id,
            serde_json::json!({
                "offer": serde_json::to_value(&offer)?,
                "taken_at": local_now(),
                // The TAKER's wire epoch for this protocol — the maker gates
                // on it (an offer's own epoch only proves the maker's side).
                "wire": crate::wire_epoch(&body.protocol),
            }),
        )?;
        self.relay_send_all(&offer.from, &take)
    }

    /// Outstanding pending takes (post-`boardtake`, pre-record). Read-only; the
    /// UI renders these as "initiating" pre-swaps that resolve into a real swap
    /// once the maker inits, or vanish on reject/timeout.
    pub fn list_pending_takes(&self) -> Result<Vec<PendingTakeInfo>> {
        let mut out = Vec::new();
        for (offer_id, offer_json, created_at) in self.store.pending_takes_with_age()? {
            let offer: Envelope = serde_json::from_str(&offer_json)?;
            let last_error = self
                .store
                .meta_get(&format!("take_last_error:{offer_id}"))?;
            out.push(PendingTakeInfo {
                offer_id,
                from: offer.from,
                body: offer.body,
                created_at,
                last_error,
            });
        }
        Ok(out)
    }

    // -----------------------------------------------------------------
    // Private (off-market) offers — the Pact handbook (private offers). A private offer is
    // the SAME signed `offer` envelope a board offer is, built and stored
    // locally, but NEVER posted to a board. It is handed to a friend as a
    // "slip" (pact_proto::slip) over their own chat. The friend's
    // `take_offer_slip` relays a `take` straight to the maker's mailbox, so
    // the existing take->init->accept->swap path runs unchanged. The only
    // difference from `post_board_offer` is: no HTTP POST, and a local copy
    // kept under `private_offer:<id>` so the maker can list/cancel and the
    // take handler's revoke/served guards apply.
    // -----------------------------------------------------------------

    /// Build + sign a private offer (identical envelope to `post_board_offer`),
    /// store it locally, and return a pasteable slip. Does NOT touch any board.
    pub fn make_private_offer(
        &self,
        network: Network,
        give: (String, u64),
        get: (String, u64),
        t1_secs: u32,
        t2_secs: u32,
        ttl_secs: Option<u64>,
        protocol: Option<&str>,
    ) -> Result<String> {
        self.ensure_network_allowed(network)?;
        ensure!(give.0 != get.0, "give and get must be different coins");
        // The maker is the initiator — chain A is what they give.
        validate_offer_offsets_skewed(
            network,
            t1_secs,
            t2_secs,
            locktime_skew(&give.0, network),
            locktime_skew(&get.0, network),
        )?;
        // Reject unknown coins / unsupported pairs up front, exactly as a board
        // offer would be (so a slip never advertises a pair the engine can't run).
        let chain_a = ChainRef {
            coin_id: give.0.clone(),
            network,
        };
        let chain_b = ChainRef {
            coin_id: get.0.clone(),
            network,
        };
        ensure_pair_supported(&chain_a, &chain_b)?;
        // No fund check here: `make_private_offer` is a pure builder (a slip can
        // be drafted offline). Fundability is hard-gated when the slip is taken
        // (after the chain-up gate) and again at `fund`.
        let proto = resolve_offer_protocol(&give.0, &get.0, network, protocol)?;

        let give_fp = Some(leg_fingerprint(&ChainRef {
            coin_id: give.0.clone(),
            network,
        })?);
        let get_fp = Some(leg_fingerprint(&ChainRef {
            coin_id: get.0.clone(),
            network,
        })?);
        let body = crate::board::OfferBody {
            wire: crate::wire_epoch(&proto),
            protocol: proto,
            network: format!("{network:?}").to_lowercase(),
            give_asset: give.0,
            give_amount: give.1,
            get_asset: get.0,
            get_amount: get.1,
            t1_secs,
            t2_secs,
            ttl_secs,
            created: local_now(),
            give_fp,
            get_fp,
        };
        // Offer ids are random nonces — no swap exists yet (same as the board).
        use bitcoin::secp256k1::rand::RngCore;
        let mut nonce = [0u8; 8];
        bitcoin::secp256k1::rand::thread_rng().fill_bytes(&mut nonce);
        let offer =
            self.signed_envelope("offer", &hex::encode(nonce), serde_json::to_value(&body)?)?;
        // Store locally so the incoming `take` is recognized (the take handler
        // reconstructs the offer from the take and verifies our own sig, so it
        // needs NO lookup — but the `offer_revoked`/`offer_served` guards and
        // list/cancel below read this), and so `list_private_offers` can show it.
        self.store.meta_set(
            &format!("private_offer:{}", offer.swap_id),
            &serde_json::to_string(&offer)?,
        )?;
        pact_proto::slip::encode_slip(&offer)
    }

    /// Take an offer delivered as a slip: decode + verify, run the same
    /// guards `take_board_offer` runs, then relay the `take` to the maker.
    /// This is `take_board_offer` with the offer sourced from the slip blob
    /// instead of a board GET — the take body still echoes the maker's full
    /// signed offer, so the maker proceeds with zero local state.
    pub fn take_offer_slip(&self, slip: &str) -> Result<()> {
        // decode_slip already rejects unknown prefix / bad base64 / non-offer /
        // bad signature, so the envelope here is a verified `offer`.
        let offer = pact_proto::slip::decode_slip(slip)?;
        let body: crate::board::OfferBody =
            serde_json::from_value(offer.body.clone()).context("malformed offer body")?;
        ensure!(
            body.protocol == crate::PROTOCOL_VERSION
                || body.protocol == crate::adaptor_swap::PROTOCOL_V2,
            "offer protocol {} unsupported",
            body.protocol
        );
        ensure!(
            body.wire == crate::wire_epoch(&body.protocol),
            "offer speaks {} wire v{}, this build speaks v{} — maker and taker must run compatible releases",
            body.protocol,
            body.wire,
            crate::wire_epoch(&body.protocol)
        );
        ensure!(!body.expired(local_now()), "offer has expired");
        ensure!(
            offer.from != self.identity()?,
            "that is our own private offer"
        );
        // Same pair-support gate as a board take (network from the signed body).
        let network = match body.network.as_str() {
            "regtest" => Network::Regtest,
            "testnet" => Network::Testnet,
            "mainnet" => Network::Mainnet,
            other => bail!("unsupported network in slip: {other}"),
        };
        self.ensure_network_allowed(network)?;
        let chain_a = ChainRef {
            coin_id: body.give_asset.clone(),
            network,
        };
        let chain_b = ChainRef {
            coin_id: body.get_asset.clone(),
            network,
        };
        ensure_pair_supported(&chain_a, &chain_b)?;
        // A contract-settled leg only exists in an HTLC swap.
        ensure!(
            body.protocol == crate::PROTOCOL_VERSION
                || !(is_account_chain(&chain_a) || is_account_chain(&chain_b)),
            "{}<->{} can only run as a {} swap",
            body.give_asset,
            body.get_asset,
            crate::PROTOCOL_VERSION
        );
        // The maker must define both coins exactly as we do.
        body.ensure_coins_match(network)?;
        // Each leg against its own chain's minimum (Pepecoin/Dogecoin
        // dust 0.01 coin), on top of the chain-agnostic gate.
        ensure_leg_values_viable_for((&chain_a, body.give_amount), (&chain_b, body.get_amount))?;
        self.ensure_chains_live(&[&chain_a, &chain_b])?;
        // Taking means WE fund the maker's `get` leg — refuse if we can't.
        self.ensure_can_fund(network, &body.get_asset, body.get_amount)?;

        self.store.put_pending_take(
            &offer.swap_id,
            &serde_json::to_string(&offer)?,
            local_now(),
        )?;
        // Same signed `taken_at` staleness stamp + taker wire as a board take.
        let take = self.signed_envelope(
            "take",
            &offer.swap_id,
            serde_json::json!({
                "offer": serde_json::to_value(&offer)?,
                "taken_at": local_now(),
                "wire": crate::wire_epoch(&body.protocol),
            }),
        )?;
        self.relay_send_all(&offer.from, &take)
    }

    /// The locally-stored private offers (those still outstanding). Mirrors the
    /// fields the board offer cards show. Corrupt rows are skipped, not fatal.
    pub fn list_private_offers(&self) -> Result<Vec<PrivateOfferInfo>> {
        let mut out = Vec::new();
        for (_key, json) in self.store.meta_with_prefix("private_offer:")? {
            let Ok(offer) = serde_json::from_str::<Envelope>(&json) else {
                continue;
            };
            let Ok(body) = serde_json::from_value::<crate::board::OfferBody>(offer.body.clone())
            else {
                continue;
            };
            // A cancelled offer keeps its row only until the next cancel deletes
            // it; defensively hide any that carry a revoke marker.
            if self
                .store
                .meta_get(&format!("offer_revoked:{}", offer.swap_id))?
                .is_some()
            {
                continue;
            }
            let expiry = body.created + body.ttl_secs.unwrap_or(24 * 3600);
            // Compute `expired` before moving body's String fields into the struct.
            let expired = body.expired(local_now());
            out.push(PrivateOfferInfo {
                offer_id: offer.swap_id,
                give_asset: body.give_asset,
                give_amount: body.give_amount,
                get_asset: body.get_asset,
                get_amount: body.get_amount,
                t1_secs: body.t1_secs,
                t2_secs: body.t2_secs,
                created: body.created,
                expiry,
                expired,
            });
        }
        Ok(out)
    }

    /// Cancel a private offer: set the same `offer_revoked:<id>` marker the
    /// board-revoke path sets (so the `take` handler rejects any late take that
    /// still holds our signed slip), and drop the local row. There is no board
    /// to notify — a private offer was never listed anywhere.
    pub fn cancel_private_offer(&self, offer_id: &str) -> Result<()> {
        ensure!(
            self.store
                .meta_get(&format!("private_offer:{offer_id}"))?
                .is_some(),
            "no private offer {offer_id}"
        );
        self.store
            .meta_set(&format!("offer_revoked:{offer_id}"), "1")?;
        self.store.meta_del(&format!("private_offer:{offer_id}"))?;
        Ok(())
    }

    /// One coordination pass: drain our relay mail and act on it. Chain actions
    /// stay in tick(); this layer only moves envelopes. Errors on one message
    /// never block the rest, and the cursor always advances (no poison-message
    /// loops).
    pub fn sync_board(&self) -> Vec<TickEvent> {
        let mut events = Vec::new();
        let boards = match self.boards() {
            Ok(boards) => boards,
            Err(_) => return events, // no board configured: nothing to do
        };
        // A message that fails transiently (e.g. `funded` arriving before
        // its confirmation) must NOT be consumed: keep the cursor, retry
        // next pass, and process strictly in order per board. A poison
        // message is skipped only after MAX_ATTEMPTS.
        const MAX_ATTEMPTS: u32 = 10;
        for (url, board) in &boards {
            let result: Result<()> = (|| {
                let cursor_key = format!("relay_cursor:{url}");
                let cursor: i64 = self
                    .store
                    .meta_get(&cursor_key)?
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                let poll = self.signed_envelope(
                    "relay_poll",
                    "-",
                    serde_json::json!({ "since_id": cursor }),
                )?;
                let identity = self.store.seed()?.identity_keypair()?;
                let mail = board.relay_poll(&poll)?;
                for (id, blob) in mail {
                    // The blob is REMOTE input (anyone who can post to the
                    // board). Opening it runs under the daemon's registry
                    // lock, so a panic anywhere in the parse would poison
                    // that lock and wedge every RPC and tick — and, because
                    // the cursor only advances below, the same blob would
                    // re-panic on every restart. Belt over the parser's own
                    // length checks: an unwind is junk mail, nothing more.
                    let opened = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        crate::board::open_envelope(&identity, &blob)
                    }));
                    let envelope = match opened {
                        Ok(Ok(envelope)) => envelope,
                        Ok(Err(_)) | Err(_) => {
                            // Undecryptable junk mail: skip, cursor advances.
                            self.store.meta_set(&cursor_key, &id.to_string())?;
                            continue;
                        }
                    };
                    match self.handle_relay_envelope(&envelope) {
                        Ok(Some(event)) => events.push(event),
                        Ok(None) => {}
                        // Deterministic failure (validation/parse): retrying
                        // the same envelope can never succeed — one clear
                        // event, cursor advances, done. (The taker's init path
                        // already turned its own permanent failures into
                        // `take-failed` + a reasoned abort before this.)
                        Err(err) if is_permanent(&err) => {
                            events.push(TickEvent {
                                swap_id: envelope.swap_id.clone(),
                                action: "relay-error".into(),
                                detail: format!("{err:#}"),
                            });
                        }
                        Err(err) => {
                            let retry_key = format!("relay_retry:{url}:{id}");
                            let attempts: u32 = self
                                .store
                                .meta_get(&retry_key)?
                                .and_then(|v| v.parse().ok())
                                .unwrap_or(0)
                                + 1;
                            if attempts < MAX_ATTEMPTS {
                                self.store.meta_set(&retry_key, &attempts.to_string())?;
                                events.push(TickEvent {
                                    swap_id: envelope.swap_id.clone(),
                                    action: "relay-retry".into(),
                                    detail: format!("attempt {attempts}: {err:#}"),
                                });
                                return Ok(()); // keep cursor + ordering; retry next pass
                            }
                            events.push(TickEvent {
                                swap_id: envelope.swap_id.clone(),
                                action: "relay-error".into(),
                                detail: format!("gave up after {attempts} attempts: {err:#}"),
                            });
                        }
                    }
                    self.store.meta_set(&cursor_key, &id.to_string())?;
                }
                Ok(())
            })();
            if let Err(err) = result {
                events.push(TickEvent {
                    swap_id: "-".into(),
                    action: "error".into(),
                    detail: format!("board {url}: {err:#}"),
                });
            }
        }
        events
    }

    /// Tell a rejected taker the offer is gone (instead of silence, which
    /// would leave their pending take dangling forever).
    fn reject_take(&self, taker: &str, offer_id: &str, reason: &str) -> Result<()> {
        let abort =
            self.signed_envelope("abort", offer_id, serde_json::json!({ "reason": reason }))?;
        self.relay_send_all(taker, &abort)
    }

    /// C11: find the pending take an incoming `init` fulfils. Prefer the
    /// offer_id the maker echoed in the init body (`echoed_offer_id`), so two
    /// concurrent takes from the SAME maker each resolve to their own take
    /// instead of cross-matching (which made `init_matches_offer` reject the
    /// mismatched one). Falls back to matching by maker identity alone when the
    /// init omits the offer_id (pre-C11 makers / direct boardless inits) —
    /// correct whenever there is only one pending take with that maker. The
    /// maker-identity check is always applied as a guard so a stray offer_id
    /// can never bind an init to a different maker's take.
    fn match_pending_take(
        &self,
        from: &str,
        echoed_offer_id: Option<&str>,
    ) -> Result<Option<(String, Envelope)>> {
        for (offer_id, offer_json) in self.store.pending_takes()? {
            let offer: Envelope = serde_json::from_str(&offer_json)?;
            let hit = match echoed_offer_id {
                Some(id) => offer_id == id && offer.from == from,
                None => offer.from == from,
            };
            if hit {
                return Ok(Some((offer_id, offer)));
            }
        }
        Ok(None)
    }

    // ---- v2 (pact-htlc-v2) board-driven autopilot ----

    fn adaptor_my_leg_funded(&self, rec: &AdaptorSwapRecord) -> bool {
        match rec.role {
            Role::Initiator => rec.funding_a_txid.is_some(),
            Role::Participant => rec.funding_b_txid.is_some(),
        }
    }
    fn adaptor_my_nonces_sent(&self, swap: &str) -> bool {
        matches!(self.store.nonce_session(swap, "redeem_a"), Ok(Some(_)))
    }
    fn adaptor_my_partial_sent(&self, swap: &str) -> bool {
        matches!(
            self.store.nonce_session(swap, "redeem_a"),
            Ok(Some(s)) if s.state == crate::store::NonceState::Consumed
        )
    }

    /// After a v2 handshake message is applied (`recv_adaptor`), advance the
    /// swap one step and relay the next message — the unattended board
    /// autopilot, mirroring v1. Idempotent / order-independent: emits at most
    /// one outgoing message per call from the record + nonce state. v2 ALWAYS
    /// auto-funds (the Satchel auto-fund toggle gates v1 only): v2 funding is
    /// one step of an automated handshake, so pausing it for manual funding just
    /// wedges the swap. nonce/sign/assemble are safe to automate (no new funds);
    /// redeem is the scheduler's job (`tick`).
    fn drive_adaptor_relay(
        &self,
        msg_type: &str,
        rec: &AdaptorSwapRecord,
        counterparty: &str,
    ) -> Result<Option<TickEvent>> {
        let swap = rec.swap_id.as_str();
        let ev = |action: &str, detail: String| {
            Ok(Some(TickEvent {
                swap_id: swap.into(),
                action: action.into(),
                detail,
            }))
        };
        let both_funded = rec.funding_a_txid.is_some() && rec.funding_b_txid.is_some();

        // Handshake already complete (Signed or beyond): nothing left to
        // drive here — completion is the scheduler's chain-watch. Load-bearing
        // for rescue (#54): a restored record carries the assembled sigs but a
        // WIPED nonce store, so without this gate the replayed relay history
        // re-arms the nonce/partial steps below — re-opening a signing session
        // that nonce-safety has already dead-ended — and their early returns
        // starve the scheduler-driven redeem forever.
        if !matches!(rec.state, AdaptorState::Created | AdaptorState::Accepted) {
            return ev("adaptor-recv", msg_type.into());
        }

        // 1. Fund my leg: initiator on `accept`; participant once leg A is in.
        // No `auto_fund` gate — v2 always auto-funds (see the fn doc): the
        // manual e2e drives via `adaptorrecv`, which never reaches this
        // autopilot, so production board swaps are the only caller here.
        if !self.adaptor_my_leg_funded(rec) {
            let ready = match rec.role {
                Role::Initiator => msg_type == "accept",
                // The participant BUILDS + pre-signs leg B on the funding_ready(A)
                // pointer (commits no funds — just a local unbroadcast tx and the
                // adaptor sigs). The CRITICAL safety gate is on the BROADCAST of
                // leg B (adaptor_tick_one): only once the swap is Signed (σ_A held)
                // AND leg A is verified on-chain n_a-deep. Alice cannot use σ_B
                // until B is on-chain, which the participant controls.
                Role::Participant => rec.funding_a_txid.is_some(),
            };
            if ready {
                // adaptor_fund routes by role: initiator broadcasts leg A;
                // participant BUILDS leg B unbroadcast (scheduler broadcasts it
                // post-Signed once leg A is verified n_a-deep).
                let fr = match self.adaptor_fund(swap) {
                    Ok(fr) => fr,
                    // Hard-P2 queue: our confirmed coins are short while own
                    // pending change covers the leg. Consume the message (the
                    // handshake state is correct) and let the scheduler's
                    // funding-retry arm fund once the change confirms.
                    Err(e) if e.downcast_ref::<FundingQueued>().is_some() => {
                        return ev("funding-queued", format!("{e:#}"));
                    }
                    Err(e) => return Err(e),
                };
                self.relay_send_all(counterparty, &fr)?;
                let detail = if rec.role == Role::Initiator {
                    "broadcast leg A + funding_ready"
                } else {
                    "built leg B (unbroadcast) + funding_ready"
                };
                return ev("adaptor-fund", detail.into());
            }
        }

        // 2. Both funded: exchange public nonces (initiator opens; participant
        //    answers once it holds the initiator's).
        if both_funded
            && !self.adaptor_my_nonces_sent(swap)
            && (rec.role == Role::Initiator || rec.their_pubnonce_a.is_some())
        {
            let n = self.adaptor_nonces(swap)?;
            self.relay_send_all(counterparty, &n)?;
            return ev("adaptor-nonces", "sent public nonces".into());
        }

        // 3. Both nonce sets in: send my partial adaptor signatures.
        if self.adaptor_my_nonces_sent(swap)
            && rec.their_pubnonce_a.is_some()
            && !self.adaptor_my_partial_sent(swap)
        {
            let p = self.adaptor_sign(swap)?;
            self.relay_send_all(counterparty, &p)?;
            // fall through: if the counterparty partial is already in, assemble.
        }

        // 4. Both partials in: assemble + verify (state -> Signed).
        if rec.their_partial_a.is_some()
            && self.adaptor_my_partial_sent(swap)
            && rec.adaptor_sig_a.is_none()
        {
            let r = self.adaptor_assemble(swap)?;
            return ev("adaptor-assembled", format!("state {:?}", r.state));
        }
        if self.adaptor_my_partial_sent(swap) {
            return ev("adaptor-signed", "partial adaptor sig sent".into());
        }
        ev("adaptor-recv", msg_type.into())
    }

    /// Every incoming `abort`, routed by what `envelope.swap_id` resolves to:
    ///  1. a v1 record → the legacy [`Self::recv`] path (advisory: flips the
    ///     state only while neither HTLC is funded);
    ///  2. a v2 adaptor record → flip to `Aborted` iff the sender is the
    ///     pinned counterparty and OUR leg is unfunded (after funding the
    ///     timelocks are the safety, same rule as v1);
    ///  3. an offer WE served → resolve `offer_served:<offer_id>` to the swap
    ///     record the take created and abort that (the taker cancels by OFFER
    ///     id when the handshake died before it ever learned the swap id);
    ///  4. a pending take WE sent → the maker rejected the take; drop it;
    ///  5. none of ours → ignore (junk).
    fn recv_abort(&self, envelope: &Envelope) -> Result<Option<TickEvent>> {
        let event = |swap_id: &str, action: &str, detail: String| {
            Ok(Some(TickEvent {
                swap_id: swap_id.into(),
                action: action.into(),
                detail,
            }))
        };
        messages::verify(envelope)?;
        let reason = envelope.body["reason"]
            .as_str()
            .unwrap_or("unspecified")
            .to_string();
        // 1. v1 record (recv re-checks the pinned counterparty).
        if self.store.get(&envelope.swap_id).is_ok() {
            let rec = self.recv(envelope)?;
            return event(
                &rec.swap_id,
                "recv",
                format!("counterparty abort: {reason}"),
            );
        }
        // 2. v2 record, directly by swap id.
        if self.store.get_adaptor(&envelope.swap_id).is_ok() {
            return self.abort_record_by_peer(&envelope.swap_id, &envelope.from, &reason);
        }
        // 3. An offer we served: the take-committed record carries a fresh
        //    swap id the taker may never have learned (init lost) — the
        //    served-marker maps offer id -> swap id.
        if let Some(swap_id) = self
            .store
            .meta_get(&format!("offer_served:{}", envelope.swap_id))?
        {
            return self.abort_record_by_peer(&swap_id, &envelope.from, &reason);
        }
        // 4. A pending take of ours the maker is rejecting.
        let pending: Vec<_> = self
            .store
            .pending_takes()?
            .into_iter()
            .filter(|(offer_id, offer_json)| {
                *offer_id == envelope.swap_id
                    && serde_json::from_str::<Envelope>(offer_json)
                        .map(|offer| offer.from == envelope.from)
                        .unwrap_or(false)
            })
            .collect();
        if pending.is_empty() {
            return Ok(None); // junk abort for nothing we know
        }
        for (offer_id, _) in pending {
            self.store.remove_pending_take(&offer_id)?;
        }
        event(&envelope.swap_id, "take-failed", reason)
    }

    /// Abort the (v1 or v2) record `swap_id` on a counterparty's signed
    /// abort: only the pinned counterparty is honored, and only while the
    /// pre-funding gate holds (v1: neither HTLC funded; v2: our leg
    /// unfunded) — funded swaps ignore aborts, timelocks are the safety.
    fn abort_record_by_peer(
        &self,
        swap_id: &str,
        sender: &str,
        reason: &str,
    ) -> Result<Option<TickEvent>> {
        let event = |action: &str, detail: String| {
            Ok(Some(TickEvent {
                swap_id: swap_id.into(),
                action: action.into(),
                detail,
            }))
        };
        if let Ok(mut rec) = self.store.get(swap_id) {
            ensure!(
                rec.counterparty_identity.as_deref() == Some(sender),
                "abort signed by {sender} but counterparty pinned otherwise (spec §8.2)"
            );
            if rec.htlc_a_txid.is_none()
                && rec.htlc_b_txid.is_none()
                && !self.funding_may_exist(&rec.swap_id)
            {
                rec.state = State::Aborted;
                self.store.put(&rec)?;
                let _ = self.tombstone_swap(&rec.swap_id); // terminal (#54)
                return event("counterparty-abort", reason.into());
            }
            return event(
                "counterparty-abort",
                "ignored (funded; timelocks protect)".into(),
            );
        }
        let mut rec = self.store.get_adaptor(swap_id)?;
        ensure!(
            rec.counterparty_identity.as_deref() == Some(sender),
            "abort signed by {sender} but counterparty pinned otherwise (spec §8.2)"
        );
        // Same commitment semantics as adaptor_abort: the participant's leg B
        // being merely BUILT (never broadcast, spec v2 §7) does not lock funds,
        // so the peer's abort can be honored — releasing the built tx's inputs.
        let our_leg_committed = match rec.role {
            Role::Initiator => rec.funding_a_txid.is_some(),
            Role::Participant => {
                rec.funding_b_txid.is_some() && !self.adaptor_leg_b_uncommitted(&rec)
            }
        };
        if our_leg_committed || self.funding_may_exist(swap_id) {
            return event(
                "counterparty-abort",
                "ignored (funded; timelocks protect)".into(),
            );
        }
        let _ = self.adaptor_cancel_built_leg_b(&rec); // release reserved inputs
        rec.state = AdaptorState::Aborted;
        self.store.put_adaptor(&rec)?;
        let _ = self.tombstone_swap(&rec.swap_id); // terminal (#54)
        event("counterparty-abort", reason.into())
    }

    fn handle_relay_envelope(&self, envelope: &Envelope) -> Result<Option<TickEvent>> {
        let event = |swap_id: &str, action: &str, detail: String| {
            Ok(Some(TickEvent {
                swap_id: swap_id.into(),
                action: action.into(),
                detail,
            }))
        };
        // §2 (docs/design/MULTI_MACHINE_122.md): a FOLLOWED record (foreign scope, not
        // adopted) ignores inbound protocol messages — a follower advances by
        // chain only, never by the handshake. Load-bearing with the #163
        // auto-follow: machines on one seed share the identity mailbox, so a
        // standby holds followed records for swaps whose protocol messages it
        // ALSO receives; processing one would mutate the record and — worst
        // case, `auto_fund` on the v1 `funded` arm below — commit funds to a
        // leg the owning machine already funded: the exact double-fund the
        // partition exists to prevent (caught live by the e2e rescue harness,
        // 2026-07-10: a replayed `funded` made a follower re-fund leg B). The
        // `take`/`init` arms need no record and have their own §2 ownership
        // gates; everything else keys on the local record's drive status. The
        // message is consumed (each machine keeps its own relay cursor, so
        // ignoring it here never starves the owning machine).
        if matches!(
            envelope.msg_type.as_str(),
            "abort"
                | "funding_ready"
                | "nonces"
                | "partial_sigs"
                | "accept"
                | "funded"
                | "redeemed"
        ) && self.followed_locally(&envelope.swap_id)
        {
            return event(
                &envelope.swap_id,
                "follow-ignored",
                format!(
                    "`{}` for another machine's swap — a follower advances by chain only (take it over to drive)",
                    envelope.msg_type
                ),
            );
        }
        match envelope.msg_type.as_str() {
            // We are the maker: someone took our offer.
            "take" => {
                let me = self.identity()?;
                let (offer, body) = crate::board::offer_from_take(envelope, &me)?;
                // §2 (docs/design/MULTI_MACHINE_122.md): serve a take ONLY if THIS
                // machine holds the originating offer — keyed on ownership
                // *existence*, not liveness. `offer_from_take` only checks
                // `offer.from == our identity`, which BOTH machines on a shared
                // seed pass; the take arm is the one inbound path that
                // auto-instantiates a driven swap, so this is the single gate
                // that stops two machines double-serving one take. A foreign
                // machine's offers are scope-distinct (§1), so it holds no such
                // row and drops the take SILENTLY (no reject — the real owner
                // answers; a second reject would just be noise). We hold an
                // offer if it's in our board `my_offers` registry OR our local
                // `private_offer:<id>` store (private slips never hit
                // `my_offers`). Existence not liveness: THIS gate only decides
                // silent-drop vs proceed (a foreign machine must stay mute so
                // the real owner answers). Liveness is enforced separately by
                // the lifecycle gate further down — AFTER the duplicate-take
                // guard, so the served taker's retries are still ignored
                // silently while a genuinely retired offer gets an explicit
                // permanent refusal.
                let we_own_offer = self.store.my_offer_get(&offer.swap_id)?.is_some()
                    || self
                        .store
                        .meta_get(&format!("private_offer:{}", offer.swap_id))?
                        .is_some();
                if !we_own_offer {
                    return event(
                        &offer.swap_id,
                        "take-ignored",
                        "take for an offer this machine does not own — ignored".into(),
                    );
                }
                // Blocklist gate: the user blocked this counterparty in the
                // app, so their take is dropped SILENTLY — no reject envelope
                // (a blocked peer learns nothing, not even that we saw the
                // take; to them the maker is simply unresponsive) and the
                // offer stays live for everyone else. This local tick event
                // is the only trace (the scheduler logs it). Sits BEFORE the
                // duplicate/staleness/lifecycle guards: none of their replies
                // may leak to a blocked sender either.
                if self.store.blocklist_contains(&envelope.from)? {
                    return event(
                        &offer.swap_id,
                        "take-blocked",
                        format!(
                            "take from blocked counterparty {} — ignored silently; offer stays live",
                            envelope.from
                        ),
                    );
                }
                // Idempotent re-take guard: a repeat `take` for an offer we have
                // ALREADY served to THIS SAME taker is a transport duplicate —
                // at-least-once relay delivery, an outbox re-drain (#176), or a
                // double-click — NOT a new taker racing for a withdrawn offer.
                // Ignore it silently. Replying is actively harmful: the only
                // reply we would send here is the "offer withdrawn" abort below
                // (we auto-revoke on commit), and the taker's `recv_abort`
                // matches that abort to its still-live pending take by offer_id
                // and DELETES it — killing the very handshake our `init` is
                // completing, after which we hang on "no accept yet". Distinct
                // from the `offer_served` first-take-wins reject further down,
                // which correctly refuses a DIFFERENT taker.
                let served_key = format!("offer_served:{}", offer.swap_id);
                if let Some(served_swap) = self.store.meta_get(&served_key)? {
                    let served_to_sender = self
                        .store
                        .get(&served_swap)
                        .ok()
                        .and_then(|r| r.counterparty_identity)
                        .or_else(|| {
                            self.store
                                .get_adaptor(&served_swap)
                                .ok()
                                .and_then(|r| r.counterparty_identity)
                        })
                        .as_deref()
                        == Some(envelope.from.as_str());
                    if served_to_sender {
                        return event(
                            &offer.swap_id,
                            "take-duplicate",
                            "repeat take from the taker we already served; ignored (transport duplicate)"
                                .into(),
                        );
                    }
                }
                // Staleness gate FIRST, before ANY side effect (serving,
                // revoking, record creation): a take older than the taker's
                // own pending-take prune window is a handshake the taker has
                // certainly given up on — e.g. it sat queued while our node
                // was unreachable. Acting on it would burn the offer and
                // strand a record on a counterparty that stopped listening.
                // Dropped SILENTLY (no reject envelope — the taker's card
                // pruned itself long ago, nobody is listening); the local
                // event is the only trace. `taken_at` is REQUIRED (this
                // product has never shipped a take without it); a missing or
                // unparsable stamp is treated as stale. A FUTURE stamp
                // (taker clock ahead) saturates to age 0 = fresh, so honest
                // clock skew within the 15-min window is tolerated.
                let taken_at = envelope.body["taken_at"].as_u64().unwrap_or(0);
                let window = pre_funding_timeout_secs();
                if local_now().saturating_sub(taken_at) >= window {
                    return event(
                        &offer.swap_id,
                        "take-stale",
                        format!(
                            "dropped a take older than {window}s (taker gave up); offer stays live"
                        ),
                    );
                }
                // Lifecycle gate (revoke-on-open model): honor a take ONLY
                // while our own ledger row says `live`. Everything else —
                // `revoked_on_open` (the boot-time firm de-list), a manual
                // `revoked`, `expired`, `taken` — is a permanent refusal: the
                // taker holds our valid signature, so retirement must be
                // enforced here, not just on the board listing. This runs
                // AFTER the duplicate-take guard above, so the served taker's
                // transport duplicates are still ignored silently instead of
                // being rejected. Private slips have no ledger row (they never
                // hit `my_offers`) and stay governed by the meta/served guards
                // below.
                if let Some(row) = self.store.my_offer_get(&offer.swap_id)? {
                    if row.state != "live" {
                        let reason = match row.state.as_str() {
                            "revoked_on_open" => {
                                "offer was de-listed when the maker's app closed (not re-posted)"
                            }
                            "revoked" => "offer withdrawn",
                            "expired" => "offer expired",
                            "taken" => "offer no longer available",
                            _ => "offer is not live",
                        };
                        self.reject_take(&envelope.from, &offer.swap_id, reason)?;
                        return event(
                            &offer.swap_id,
                            "take-rejected",
                            format!("offer state `{}` — {reason}", row.state),
                        );
                    }
                }
                // Withdrawn or expired offers are refused even though the
                // taker holds our valid signature — revocation is enforced
                // here, not just on the board listing (belt for private slips
                // and pre-registry offers, which have no `my_offers` row).
                if self
                    .store
                    .meta_get(&format!("offer_revoked:{}", offer.swap_id))?
                    .is_some()
                {
                    self.reject_take(&envelope.from, &offer.swap_id, "offer withdrawn")?;
                    return event(&offer.swap_id, "take-rejected", "offer withdrawn".into());
                }
                if body.expired(local_now()) {
                    self.reject_take(&envelope.from, &offer.swap_id, "offer expired")?;
                    return event(&offer.swap_id, "take-rejected", "offer expired".into());
                }
                // Wire gate: a taker on a different wire epoch cannot complete
                // the handshake — refuse before serving so the offer stays
                // live and the taker gets a clear reason (a pre-rc10 taker
                // sends no `wire`, which parses as epoch 1).
                let take_wire = envelope.body["wire"].as_u64().unwrap_or(1) as u32;
                let our_wire = crate::wire_epoch(&body.protocol);
                if take_wire != our_wire {
                    self.reject_take(
                        &envelope.from,
                        &offer.swap_id,
                        "incompatible release (protocol wire version) — please update Satchel",
                    )?;
                    return event(
                        &offer.swap_id,
                        "take-rejected",
                        format!("taker wire v{take_wire}, ours v{our_wire}; offer stays live"),
                    );
                }
                // Fixed-size offers, no partial fills: first take wins. (A
                // duplicate take from the taker we ALREADY served returned above;
                // reaching here means a DIFFERENT taker, so reject.)
                if self.store.meta_get(&served_key)?.is_some() {
                    self.reject_take(&envelope.from, &offer.swap_id, "offer no longer available")?;
                    return event(
                        &offer.swap_id,
                        "take-rejected",
                        "offer already served".into(),
                    );
                }
                let network = match body.network.as_str() {
                    "regtest" => Network::Regtest,
                    "testnet" => Network::Testnet,
                    "mainnet" => Network::Mainnet,
                    other => bail!("unsupported network in offer: {other}"),
                };
                // Coin ids come straight from the (signed) offer body; the
                // registry/backend routing validates them (offer() rejects
                // unknown coins or unsupported pairs).
                let chain_a = ChainRef {
                    coin_id: body.give_asset.clone(),
                    network,
                };
                let chain_b = ChainRef {
                    coin_id: body.get_asset.clone(),
                    network,
                };
                let now = self.coordination_now(&chain_a, &chain_b)? as u32;
                let give = (body.give_asset.clone(), body.give_amount);
                let get = (body.get_asset.clone(), body.get_amount);
                let (t1, t2) = (now + body.t1_secs, now + body.t2_secs);
                // v2 (pact-htlc-v2) offers build an adaptor init; v1 the HTLC
                // init. The taker branches the same way on the init protocol.
                let (swap_id, init) = if body.protocol == crate::adaptor_swap::PROTOCOL_V2 {
                    let (mut rec, init) = self.adaptor_init(network, give, get, t1, t2)?;
                    rec.counterparty_identity = Some(envelope.from.clone()); // pin taker
                    self.store.put_adaptor(&rec)?;
                    (rec.swap_id, init)
                } else {
                    let (mut rec, init) = self.offer(network, give, get, t1, t2, None, None)?;
                    rec.counterparty_identity = Some(envelope.from.clone()); // pin taker
                    self.store.put(&rec)?;
                    (rec.swap_id, init)
                };
                self.store.meta_set(&served_key, &swap_id)?;
                // Mark our own offer taken before the C5 auto-revoke below (which
                // only flips `live` offers, so this `taken` survives).
                self.store.my_offer_set_state(&offer.swap_id, "taken")?;
                // C11: stamp the originating offer_id into the init body and
                // re-sign, so the taker can match this init to the exact
                // pending take even when it holds several with us. `offer()`
                // builds the body without it (it has no board context); we add
                // it here where `offer.swap_id` is known. Re-signing over the
                // same swap_id + amended body keeps every downstream check
                // (`accept` deserialization, `init_matches_offer`) valid.
                let mut init = init;
                init.body["offer_id"] = serde_json::Value::String(offer.swap_id.clone());
                messages::sign(&mut init, &self.store.seed()?.identity_keypair()?)?;
                self.relay_send_all(&envelope.from, &init)?;
                // C5: maker auto-revoke-on-commit. Committing to a swap is the
                // mechanism by which the offer becomes "no longer available":
                // we post the signed `boardrevoke` so the listing disappears
                // for everyone (shown as "withdrawn", never "taken by X" — the
                // board never learns who took it, preserving the content-blind
                // bulletin model). This is best-effort: even if it fails, the
                // local `offer_served`/`offer_revoked` guards above reject any
                // late take, and C8's take timeout + board liveness cleanup are
                // the backstop for a maker that crashes between commit and
                // revoke.
                if let Err(err) = self.revoke_board_offer(&offer.swap_id) {
                    // Non-fatal: late takes are rejected above anyway.
                    eprintln!("warning: could not delist served offer: {err:#}");
                }
                event(&swap_id, "take->init", format!("offer {}", offer.swap_id))
            }
            // We are the taker: the maker sent the formal init.
            "init" => {
                // C11: prefer matching on the offer_id the maker echoed back,
                // so two concurrent takes from the SAME maker each land on
                // their own pending take instead of cross-matching (which made
                // `init_matches_offer` reject the wrong one). Pre-C11 makers
                // and direct (boardless) inits omit it; fall back to the old
                // identity match (correct whenever there is only one pending
                // take with this maker).
                let echoed_offer_id = envelope.body["offer_id"].as_str();
                let Some((offer_id, offer)) =
                    self.match_pending_take(&envelope.from, echoed_offer_id)?
                else {
                    // Not a failure on THIS machine: a shared-seed standby
                    // receives every handshake message through the identity
                    // mailbox, but the pending take lives only in the driving
                    // machine's DB — so an unmatched init here is expected
                    // fan-out noise (the 2026-07-21 soak had a healthy standby
                    // log it as "permanent handshake failure", reading like a
                    // broken swap). Consume it quietly as an INFO event, same
                    // terminal outcome as the old permanent-tagged drop; the
                    // driving machine (or the follow-import) owns the swap.
                    return event(
                        &envelope.swap_id,
                        "init-ignored",
                        "no pending take on this machine (another machine on \
                         this seed may be driving it) — ignored"
                            .into(),
                    );
                };
                // Build the accept; classify any failure. Deterministic
                // (permanent-tagged) failures — wire mismatch, §7.3 violations,
                // malformed bodies — can never succeed on retry: drop the
                // pending take NOW, tell the maker WHY (reasoned abort, so
                // their swap dies in seconds instead of at the 900s reaper),
                // and surface one clear `take-failed` event. Transient
                // failures (backend/seed access) record themselves for the
                // take-timeout message and bubble into the retry loop.
                let attempt = (|| -> Result<(String, Envelope)> {
                    let body: crate::board::OfferBody = serde_json::from_value(offer.body.clone())
                        .map_err(|e| {
                            permanent_err(anyhow::Error::new(e).context("malformed offer body"))
                        })?;
                    // The maker must honor their own advert. Compare against
                    // the same chain-aware "now" the maker used.
                    let chain_a: ChainRef =
                        serde_json::from_value(envelope.body["chain_a"].clone())
                            .context("init without chain_a")
                            .map_err(permanent_err)?;
                    let chain_b: ChainRef =
                        serde_json::from_value(envelope.body["chain_b"].clone())
                            .context("init without chain_b")
                            .map_err(permanent_err)?;
                    let now = self.coordination_now(&chain_a, &chain_b)?;
                    crate::board::init_matches_offer(&envelope.body, &body, now)
                        .map_err(permanent_err)?;
                    // Branch on the init protocol: v2 builds an adaptor accept.
                    let is_v2 = envelope.body["protocol"].as_str()
                        == Some(crate::adaptor_swap::PROTOCOL_V2);
                    if is_v2 {
                        let (rec, accept) = self.adaptor_accept(envelope)?;
                        Ok((rec.swap_id, accept))
                    } else {
                        let (rec, accept) = self.accept(envelope)?;
                        Ok((rec.swap_id, accept))
                    }
                })();
                let last_error_key = format!("take_last_error:{offer_id}");
                match attempt {
                    Ok((swap_id, accept)) => {
                        self.store.remove_pending_take(&offer_id)?;
                        let _ = self.store.meta_del(&last_error_key);
                        self.relay_send_all(&envelope.from, &accept)?;
                        event(&swap_id, "init->accept", format!("offer {offer_id}"))
                    }
                    Err(err) if is_permanent(&err) => {
                        self.store.remove_pending_take(&offer_id)?;
                        let _ = self.store.meta_del(&last_error_key);
                        let abort = self.signed_envelope(
                            "abort",
                            &envelope.swap_id,
                            serde_json::json!({
                                "reason": format!("take failed on the taker's side: {err:#}")
                            }),
                        )?;
                        // Best-effort: even if the abort doesn't land, the
                        // maker's C8 pre-funding reaper cleans up at 900s.
                        let _ = self.relay_send_all(&envelope.from, &abort);
                        event(
                            &envelope.swap_id,
                            "take-failed",
                            format!("offer {offer_id}: {err:#}"),
                        )
                    }
                    Err(err) => {
                        // Transient: remember the cause so a later take-timeout
                        // reports the truth, then let the relay loop retry.
                        let _ = self.store.meta_set(&last_error_key, &format!("{err:#}"));
                        Err(err)
                    }
                }
            }
            // Every abort — take rejections, counterparty cancels (by swap
            // id OR by offer id), v1 and v2 — routes through one resolver.
            "abort" => self.recv_abort(envelope),
            // v2 (pact-htlc-v2) handshake messages route to the adaptor
            // autopilot; the swap_id lives in the adaptor_swaps table.
            "funding_ready" | "nonces" | "partial_sigs" => {
                let rec = self.recv_adaptor(envelope)?;
                let counterparty = rec
                    .counterparty_identity
                    .clone()
                    .context("no counterparty pinned")?;
                self.drive_adaptor_relay(envelope.msg_type.as_str(), &rec, &counterparty)
            }
            // Protocol messages: apply, then keep the ball rolling. `accept`
            // is shared between v1 and v2 (disambiguated by which swap table
            // holds the swap_id).
            "accept" | "funded" | "redeemed" => {
                if self.store.get_adaptor(&envelope.swap_id).is_ok() {
                    let rec = self.recv_adaptor(envelope)?;
                    let counterparty = rec
                        .counterparty_identity
                        .clone()
                        .context("no counterparty pinned")?;
                    return self.drive_adaptor_relay(
                        envelope.msg_type.as_str(),
                        &rec,
                        &counterparty,
                    );
                }
                let record = self.recv(envelope)?;
                let counterparty = record
                    .counterparty_identity
                    .clone()
                    .context("no counterparty pinned")?;
                // A swap with an account leg is funded by its own driver on
                // the next tick, never from the message handler.
                #[cfg(feature = "account-coins")]
                if crate::account::record_has_account_leg(&record) {
                    return event(&record.swap_id, "recv", envelope.msg_type.clone());
                }
                let should_fund = self.auto_fund
                    && matches!(
                        (record.role, record.state),
                        (Role::Initiator, State::Accepted) | (Role::Participant, State::FundedA)
                    );
                if should_fund {
                    let (funded_record, funded_env) = self.fund(&record.swap_id)?;
                    self.relay_send_all(&counterparty, &funded_env)?;
                    return event(
                        &funded_record.swap_id,
                        "auto-fund",
                        format!("after {}", envelope.msg_type),
                    );
                }
                event(&record.swap_id, "recv", envelope.msg_type.clone())
            }
            // A message type we don't dispatch is deterministic — permanent so a
            // peer can't wedge the shared mailbox by sealing junk envelopes to us
            // (each would otherwise cost MAX_ATTEMPTS passes of head-of-line
            // blocking before sync_board gives up).
            other => Err(permanent_err(anyhow::anyhow!(
                "unexpected relay message type {other:?}"
            ))),
        }
    }

    /// Core-wallet view for the wallet tab. These pass through to the
    /// primary (wallet-qualified Core RPC) backend — the user's own
    /// node wallet, NOT the hot pactd seed. A pactd-seed light wallet
    /// (for Electrum-only users) is future bdk work.
    pub fn wallet_balance(&self, network: Network, coin_id: &str) -> Result<u64> {
        #[cfg(feature = "account-coins")]
        if pact_coins::account::is_account_coin(coin_id) {
            let view = self.account_wallet_view(network, coin_id)?;
            return Ok(u64::try_from(view.token_balance).unwrap_or(u64::MAX));
        }
        self.backend(&ChainRef {
            coin_id: coin_id.to_string(),
            network,
        })?
        .wallet_balance()
    }

    /// Balance buckets for the wallet card (display only — spend gates keep
    /// using [`Engine::wallet_balance`]).
    pub fn wallet_balances(
        &self,
        network: Network,
        coin_id: &str,
    ) -> Result<crate::chain::WalletBalances> {
        #[cfg(feature = "account-coins")]
        if pact_coins::account::is_account_coin(coin_id) {
            // An account balance has no pending/immature buckets: the token
            // balance is what the contract will let us lock.
            return Ok(crate::chain::WalletBalances {
                spendable_sat: self.wallet_balance(network, coin_id)?,
                pending_sat: 0,
                immature_sat: 0,
            });
        }
        self.backend(&ChainRef {
            coin_id: coin_id.to_string(),
            network,
        })?
        .wallet_balances()
    }

    pub fn wallet_address(&self, network: Network, coin_id: &str) -> Result<String> {
        #[cfg(feature = "account-coins")]
        if pact_coins::account::is_account_coin(coin_id) {
            // The one wallet account (no fresh-address rotation on an account
            // chain); known offline, straight from the seed.
            let _ = network;
            let seed = self.store.seed()?;
            return crate::account::account_wallet_address(&seed, coin_id);
        }
        self.backend(&ChainRef {
            coin_id: coin_id.to_string(),
            network,
        })?
        .wallet_new_address()
    }

    pub fn wallet_send(
        &self,
        network: Network,
        coin_id: &str,
        address: &str,
        amount_sat: u64,
        fee: SendFee,
    ) -> Result<String> {
        let backend = self.backend(&ChainRef {
            coin_id: coin_id.to_string(),
            network,
        })?;
        // The address must belong to this chain — catches pasting a BTC
        // address into the POCX send form before money moves.
        backend.params().parse_address(address)?;
        backend.wallet_send(address, amount_sat, fee)
    }

    /// Sweep the coin's whole wallet to `address` (the send form's "send
    /// everything"): fee comes out of the swept amount, wallet ends empty.
    pub fn wallet_send_all(
        &self,
        network: Network,
        coin_id: &str,
        address: &str,
        fee: SendFee,
    ) -> Result<String> {
        let backend = self.backend(&ChainRef {
            coin_id: coin_id.to_string(),
            network,
        })?;
        backend.params().parse_address(address)?;
        backend.wallet_send_all(address, fee)
    }

    /// Fee estimates for the send form's Slow/Normal/Fast presets (144/6/1
    /// blocks, phoenix parity), plus the coin's feerate floor. A preset is
    /// `None` when the estimator has no data for that target — the form
    /// disables it and, when ALL are `None`, falls back to a custom rate at
    /// the floor.
    pub fn wallet_fee_estimates(
        &self,
        network: Network,
        coin_id: &str,
    ) -> Result<crate::chain::SendFeeEstimates> {
        let backend = self.backend(&ChainRef {
            coin_id: coin_id.to_string(),
            network,
        })?;
        // Decimal sat/vB at the estimator's full sat/kvB resolution — the
        // fraction (1080 sat/kvB → 1.08) is real queue priority and the UI
        // shows it verbatim. `min_sat_per_vb` is the CUSTOM field's minimum,
        // i.e. the explicit-rate floor (0.1 on the built-ins) — deliberately
        // NOT the estimator's 1 sat/vB floor (two-floor policy).
        let vb = |kvb: Option<u64>| kvb.map(|k| k as f64 / 1000.0);
        Ok(crate::chain::SendFeeEstimates {
            min_sat_per_vb: backend.params().min_feerate_sat_kvb.max(1) as f64 / 1000.0,
            fast: vb(backend.fee_estimate_kvb(1)?),
            normal: vb(backend.fee_estimate_kvb(6)?),
            slow: vb(backend.fee_estimate_kvb(144)?),
        })
    }

    /// RBF-bump a wallet-owned unconfirmed send to `sat_per_vb`, returning the
    /// replacement txid. Every wallet send is broadcast BIP125-replaceable, so
    /// this is the "stuck tx" lever behind the Activity dialog's Bump fee
    /// action (nodeless coins; a node-backed coin bumps in the node's own
    /// wallet, which owns the tx).
    ///
    /// A LIVE SWAP'S FUNDING is refused: the funding nurse owns its fee — v1
    /// re-RBFs it under the swap's FeeBumpPolicy, and v2 deliberately CPFPs
    /// because replacing the funding would change its txid and invalidate the
    /// pre-signed MuSig2 redeems (the funding outpoint is committed into the
    /// adaptor signatures). A hand-RBF of a v2 funding could strand the swap.
    pub fn wallet_bumpfee(
        &self,
        network: Network,
        coin_id: &str,
        txid: &str,
        sat_per_vb: u64,
    ) -> Result<String> {
        let live_v1 = |s: &State| !matches!(s, State::Completed | State::Refunded | State::Aborted);
        let live_v2 = |s: &AdaptorState| {
            !matches!(
                s,
                AdaptorState::Completed | AdaptorState::Refunded | AdaptorState::Aborted
            )
        };
        for r in self.store.list()? {
            if live_v1(&r.state)
                && (r.htlc_a_txid.as_deref() == Some(txid)
                    || r.htlc_b_txid.as_deref() == Some(txid))
            {
                bail!(
                    "{txid} funds live swap {} — the swap engine manages its fee \
                     (see get/setfeepolicy), bumpfee must not replace it",
                    r.swap_id
                );
            }
        }
        for r in self.store.list_adaptor()? {
            if live_v2(&r.state)
                && (r.funding_a_txid.as_deref() == Some(txid)
                    || r.funding_b_txid.as_deref() == Some(txid))
            {
                bail!(
                    "{txid} funds live swap {} — the swap engine manages its fee \
                     (see get/setfeepolicy), bumpfee must not replace it",
                    r.swap_id
                );
            }
        }
        self.backend(&ChainRef {
            coin_id: coin_id.to_string(),
            network,
        })?
        // The RPC surface takes whole sat/vB from the user; the backend bumps at
        // sat/kvB resolution.
        .wallet_bumpfee(txid, sat_per_vb.saturating_mul(1000))
    }

    /// The wallet activity feed for a nodeless coin (`listtransactions`, design
    /// doc §4) — newest first, straight off the bdk tx graph. Refuses for
    /// Core-backed coins: Satchel keeps those read-only by design (the node's
    /// own wallet is the operator's tool).
    pub fn wallet_transactions(
        &self,
        network: Network,
        coin_id: &str,
    ) -> Result<Vec<crate::chain::WalletTxInfo>> {
        self.backend(&ChainRef {
            coin_id: coin_id.to_string(),
            network,
        })?
        .wallet_transactions()
    }

    /// Live fee rate (sat/vB) for a configured coin, or the same conservative
    /// fallback the backends use when a coin is unconfigured/unreachable. The
    /// `bool` is `true` when the rate is the fallback (the UI flags it as a
    /// guess) rather than a live estimate. Never errors — a fee *preview* must
    /// not fail just because one node is down.
    fn fee_rate_or_fallback(&self, network: Network, coin_id: &str) -> (u64, bool) {
        // Mirrors the per-backend fallback (chain.rs FALLBACK_SAT_PER_VB).
        const FALLBACK_SAT_PER_VB: u64 = 1;
        let chain = ChainRef {
            coin_id: coin_id.to_string(),
            network,
        };
        // The fallback never undercuts the coin's own minimum
        // (Pepecoin/Dogecoin: 1000 sat/vB = 0.01 coin/kB).
        let coin_min = chain_params(&chain)
            .map(|p| p.min_feerate_sat_kvb.div_ceil(1000))
            .unwrap_or(0);
        match self.backend(&chain).and_then(|b| b.fee_rate_sat_per_vb()) {
            Ok(rate) => (rate.max(coin_min), false),
            Err(_) => (FALLBACK_SAT_PER_VB.max(coin_min), true),
        }
    }

    /// Fee preview for a prospective swap (C3 / `estimateswapfees`). Exposes
    /// the same numbers the engine already uses to size HTLC spends — it does
    /// NOT build or broadcast anything.
    ///
    /// Legs are determined by the give/get sides, NOT by `role`: whoever you
    /// are, you fund the coin you *give* (the unhappy-path `refund` is the
    /// alternative to that funding being swept) and you `redeem` the coin you
    /// *get*. So `give_coin`/`get_coin` are from THIS user's perspective and
    /// the returned legs are always the ones this user pays. `role`/`protocol`
    /// are accepted for forward-compat (adaptor swaps will have other legs) but
    /// do not change the HTLC leg set today; documented assumption.
    ///
    /// Corkboard charges nothing, so `platform_fee_sat` is hard-wired 0.
    pub fn estimate_swap_fees(
        &self,
        network: Network,
        give_coin: &str,
        get_coin: &str,
    ) -> Result<Value> {
        ensure!(
            give_coin != get_coin,
            "give and get must be different coins"
        );
        let give = self.fee_side(network, give_coin, true)?;
        let get = self.fee_side(network, get_coin, false)?;
        Ok(serde_json::json!({
            // ALWAYS 0 — the Corkboard is a noticeboard, not an exchange: no
            // matching, no execution, no fees. This field reinforces that.
            "platform_fee_sat": 0,
            "give": give,
            "get": get,
        }))
    }

    /// One side of the fee preview: the steps we pay for on the coin we give
    /// (lock, and the refund that is the unhappy alternative) or on the coin
    /// we get (the claim).
    fn fee_side(&self, network: Network, coin: &str, give: bool) -> Result<Value> {
        #[cfg(feature = "account-coins")]
        if pact_coins::account::is_account_coin(coin) {
            ensure!(
                pact_coins::account::account_lookup(coin, network).is_some(),
                "{coin} is not available on {network:?}"
            );
            return Ok(self.account_fee_side(network, coin, give));
        }
        // The coin is in the registry (network-appropriate), so the preview
        // rejects nonsense pairs the same way `offer` would.
        chain_params(&ChainRef {
            coin_id: coin.to_string(),
            network,
        })?;
        let (rate, fallback) = self.fee_rate_or_fallback(network, coin);
        let leg = |name: &str, vbytes: u64| serde_json::json!({ "name": name, "vbytes": vbytes, "fee_sat": spend_fee_sat(rate, vbytes) });
        // Sizes follow the coin's HTLC wrap (P2SH spends are larger).
        let p2sh = matches!(
            crate::registry::htlc_wrap_for(coin),
            Ok(crate::htlc::HtlcWrap::P2sh)
        );
        let legs = if give {
            let (fund_vb, refund_vb) = if p2sh {
                (
                    crate::swap::FUND_TX_VSIZE_LEGACY,
                    crate::swap::REFUND_TX_VSIZE_P2SH,
                )
            } else {
                (FUND_TX_VSIZE, REFUND_TX_VSIZE)
            };
            // The refund is the unhappy-path alternative to redeeming on the
            // other chain.
            vec![leg("fund", fund_vb), leg("refund", refund_vb)]
        } else {
            vec![leg(
                "redeem",
                if p2sh {
                    crate::swap::REDEEM_TX_VSIZE_P2SH
                } else {
                    REDEEM_TX_VSIZE
                },
            )]
        };
        Ok(serde_json::json!({
            "coin_id": coin,
            "fee_rate_sat_per_vb": rate,
            "fee_rate_is_fallback": fallback,
            "legs": legs,
        }))
    }

    /// Abort a swap before any funding: marks it aborted locally and
    /// tells the counterparty (advisory). Refused once our HTLC is
    /// funded — from then on, refund is the only way out (spec §8.1).
    pub fn abort(&self, swap: &str, reason: &str) -> Result<SwapRecord> {
        let mut rec = self.store.get(swap)?;
        ensure!(
            !self.funding_may_exist(swap),
            "funding outcome pending; cannot abort"
        );
        let our_leg_funded = match rec.role {
            Role::Initiator => rec.htlc_a_txid.is_some(),
            Role::Participant => rec.htlc_b_txid.is_some(),
        };
        ensure!(
            !our_leg_funded,
            "cannot abort: our HTLC is funded — use refund after the timelock instead"
        );
        // An account leg records no funding pointer, so the check above cannot
        // see it. Aborting with our tokens locked in the contract would stop
        // the refund watch and strand them: refuse on the state, and — in the
        // crash window where the lock exists but the state was never written —
        // on the chain itself. If the chain cannot be read, fail closed.
        #[cfg(feature = "account-coins")]
        {
            let our_leg = match rec.role {
                Role::Initiator => 'a',
                Role::Participant => 'b',
            };
            if crate::account::is_account_leg(&rec, our_leg) {
                let funded_by_state = match rec.role {
                    Role::Initiator => !matches!(rec.state, State::Created | State::Accepted),
                    Role::Participant => {
                        !matches!(rec.state, State::Created | State::Accepted | State::FundedA)
                    }
                };
                ensure!(
                    !funded_by_state,
                    "cannot abort: our account leg is funded — it is refunded after the timelock"
                );
                // Before `accept` the counterparty's account is unknown: no lock
                // can exist yet, and there are no terms to look one up by.
                if let Ok(terms) = crate::account::account_leg_terms(&rec, our_leg) {
                    let (existing, _) = self
                        .account_swap_leg(&rec, our_leg)?
                        .verify_funding(&terms)
                        .map_err(|e| {
                            anyhow::anyhow!(
                                "cannot abort: could not check whether our account leg is \
                                 already locked ({e})"
                            )
                        })?;
                    ensure!(
                        existing.is_none(),
                        "cannot abort: our account leg is already locked on-chain — it is \
                         refunded after the timelock"
                    );
                }
            }
        }
        rec.state = State::Aborted;
        self.store.put(&rec)?;
        let _ = self.tombstone_swap(&rec.swap_id); // terminal (#54)
                                                   // Best-effort notify — an explicit user cancel is the ONE case that
                                                   // sends an abort envelope (automatic timeouts stay silent; the
                                                   // counterparty's own pre-funding clock clears their side). Not gated
                                                   // on board_url: relay_send_all fans out over whatever boards exist.
        if let Some(counterparty) = &rec.counterparty_identity {
            let abort = self.signed_envelope(
                "abort",
                &rec.swap_id,
                serde_json::json!({ "reason": reason }),
            )?;
            let _ = self.relay_send_all(counterparty, &abort);
        }
        Ok(rec)
    }

    /// v2 twin of [`Self::abort`]: back out of an adaptor swap while OUR leg
    /// is still uncommitted. Once our funding is on-chain the timelocked
    /// refund is the only safe exit, so this refuses. The participant's leg B
    /// being merely BUILT (txid known from accept, spec v2 §7) does NOT
    /// commit it — an abort then also releases the built tx's input
    /// reservation. Persisted nonce sessions are deliberately KEPT — the
    /// store's overwrite refusal is what guarantees an aborted swap can
    /// never sign again.
    pub fn adaptor_abort(&self, swap: &str, reason: &str) -> Result<AdaptorSwapRecord> {
        let mut rec = self.store.get_adaptor(swap)?;
        if self.cancel_conflicted_leg_a(&rec)? {
            return self.store.get_adaptor(swap);
        }
        ensure!(
            !self.funding_may_exist(swap),
            "funding outcome pending; cannot abort"
        );
        let our_leg_committed = match rec.role {
            Role::Initiator => rec.funding_a_txid.is_some(),
            Role::Participant => {
                rec.funding_b_txid.is_some() && !self.adaptor_leg_b_uncommitted(&rec)
            }
        };
        ensure!(
            !our_leg_committed,
            "cannot abort: our leg is funded — use the timelocked refund instead"
        );
        let _ = self.adaptor_cancel_built_leg_b(&rec); // release reserved inputs
        rec.state = AdaptorState::Aborted;
        self.store.put_adaptor(&rec)?;
        let _ = self.tombstone_swap(&rec.swap_id); // terminal (#54)
        if let Some(counterparty) = &rec.counterparty_identity {
            let abort = self.signed_envelope(
                "abort",
                &rec.swap_id,
                serde_json::json!({ "reason": reason }),
            )?;
            let _ = self.relay_send_all(counterparty, &abort);
        }
        Ok(rec)
    }

    /// Back out of a take we sent that the maker never answered — the UI's
    /// Cancel on an "initiating" pre-swap. Removes the pending take and
    /// best-effort relays an `abort` keyed by the OFFER id; the maker
    /// resolves that to its swap record via the `offer_served` marker
    /// ([`Self::recv_abort`]). The maker's own pre-funding timeout is the
    /// fallback when the envelope never arrives.
    pub fn cancel_pending_take(&self, offer_id: &str) -> Result<()> {
        let (_, offer_json) = self
            .store
            .pending_takes()?
            .into_iter()
            .find(|(id, _)| id == offer_id)
            .with_context(|| format!("no pending take for offer {offer_id}"))?;
        let offer: Envelope = serde_json::from_str(&offer_json)?;
        self.store.remove_pending_take(offer_id)?;
        let abort = self.signed_envelope(
            "abort",
            offer_id,
            serde_json::json!({ "reason": "taker cancelled" }),
        )?;
        let _ = self.relay_send_all(&offer.from, &abort);
        Ok(())
    }
}

/// Typed marker error: a swap funding could not go out ONLY because the
/// confirmed-only selection (hard P2, 2026-08-09 post-mortem) found the
/// confirmed balance short while the wallet's TOTAL spendable — own
/// unconfirmed change included — covers the amount. The funding is QUEUED
/// behind a confirmation, not failed: the auto-fund arms catch this
/// (downcast) and narrate `funding-queued`, and the C8 stale-abort keeps
/// waiting while the §7.4 fund window is open. A manual `fund` RPC surfaces
/// the Display text as-is.
/// Outcome of an isolated redeem-side attempt inside a v1 tick arm — see
/// [`Engine::refund_after`].
enum Flow {
    /// The arm produced its result (an event, or nothing this tick).
    Done(Option<TickEvent>),
    /// Nothing to do on the redeem side; check whether our refund is due.
    Refund,
}

#[derive(Debug)]
pub struct FundingQueued {
    pub needed_sat: u64,
    pub total_spendable_sat: u64,
}

impl std::fmt::Display for FundingQueued {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "funding queued: {} sat needed and confirmed coins are short, but total \
             spendable {} sat covers it — waiting for our own change to confirm \
             (fundings spend confirmed coins only)",
            self.needed_sat, self.total_spendable_sat
        )
    }
}

impl std::error::Error for FundingQueued {}

/// The scriptPubKey our final spend pays (output 0 of the stored tx) —
/// the script hint Electrum backends need to locate the transaction.
fn spend_spk(rec: &SwapRecord) -> Option<bitcoin::ScriptBuf> {
    first_output_spk(rec.final_tx_hex.as_deref())
}

/// Is `spend` OUR settlement of `outpoint` under a different txid — an RBF
/// version that won the mining race while `final_txid` tracked its sibling
/// (2026-08-10 post-mortem)? Positive proof only: it pays the same
/// destination the recorded settlement pays (every bump sibling keeps output
/// 0), or — for a REDEEM — its witness reveals the swap preimage (a
/// same-seed machine's redeem paying its own address; only preimage holders
/// can build one, and the counterparty cannot sign our leg's redeem path). A
/// refund must match by destination alone: a preimage-revealing spend of a
/// leg we hold a refund for is the counterparty's redeem winning a §7.4
/// window race — never ours. Pure/testable.
fn settlement_spend_is_ours(
    spend: &bitcoin::Transaction,
    outpoint: OutPoint,
    destination: &bitcoin::ScriptBuf,
    hash_h: &[u8; 32],
    is_redeem: bool,
) -> bool {
    let Some(input) = spend.input.iter().find(|i| i.previous_output == outpoint) else {
        return false; // the backend's hint didn't verify — never adopt
    };
    if spend
        .output
        .first()
        .is_some_and(|o| &o.script_pubkey == destination)
    {
        return true;
    }
    if !is_redeem {
        return false;
    }
    let witness: Vec<Vec<u8>> = crate::htlc::spend_items_lossy(input);
    extract_preimage(&witness, hash_h).is_some()
}

/// The nodeless wallet's descriptor family for a coin, from its
/// capabilities: BIP-86 for Taproot chains (BTCX, BTC, LTC — unchanged),
/// BIP-84 for SegWit without Taproot, BIP-44 P2PKH for chains with neither.
fn wallet_kind_for(coin_id: &str) -> Result<crate::keys::DescriptorKind> {
    let caps = registry::get(coin_id)
        .with_context(|| format!("unknown coin {coin_id:?}"))?
        .capabilities;
    Ok(wallet_kind(caps))
}

fn wallet_kind(caps: registry::Capabilities) -> crate::keys::DescriptorKind {
    use crate::keys::DescriptorKind;
    if caps.taproot {
        DescriptorKind::Bip86
    } else if caps.segwit_v0 {
        DescriptorKind::Bip84
    } else {
        DescriptorKind::Bip44
    }
}

/// Does this input reveal `script` as its last spend item — the witness
/// script of a P2WSH spend or the redeem script of a P2SH spend?
fn spends_script(input: &bitcoin::TxIn, script: &bitcoin::Script) -> bool {
    spend_items(input)
        .and_then(|items| items.last().map(|w| w.as_slice() == script.as_bytes()))
        .unwrap_or(false)
}

/// The first-output scriptPubKey of a serialized tx (our HTLC spends are 1-out),
/// used as a backend lookup hint. `None` if the hex is absent/corrupt.
fn first_output_spk(tx_hex: Option<&str>) -> Option<bitcoin::ScriptBuf> {
    let bytes = hex::decode(tx_hex?).ok()?;
    let tx: bitcoin::Transaction = bitcoin::consensus::encode::deserialize(&bytes).ok()?;
    Some(tx.output.first()?.script_pubkey.clone())
}

/// Effective feerate (sat/vB) of a 1-in/1-out settlement tx: `(claimed − output)
/// / vsize`. `None` if the hex is absent/corrupt or the arithmetic underflows.
fn feerate_of(tx_hex: Option<&str>, claimed_amount: u64) -> Option<u64> {
    let bytes = hex::decode(tx_hex?).ok()?;
    let tx: bitcoin::Transaction = bitcoin::consensus::encode::deserialize(&bytes).ok()?;
    let out = tx.output.first()?.value.to_sat();
    let fee = claimed_amount.checked_sub(out)?;
    let vsize = tx.vsize() as u64;
    (vsize > 0).then(|| fee / vsize)
}

/// Display symbol for a chain (e.g. `btcx` → `BTCX`), for "Securing your {coin}".
fn coin_symbol(chain: &ChainRef) -> String {
    chain.coin_id.to_uppercase()
}

/// Live per-swap progress for the UI (observability only). Rebuilt each
/// [`Engine::tick`] and served by `swapprogress`; see the field doc on
/// [`Engine::progress`]. Secret-free by construction (counts, txid-derived data,
/// feerate, the latest scheduler action text — no preimage or keys).
#[derive(Debug, Clone, serde::Serialize)]
pub struct SwapProgress {
    pub swap_id: String,
    /// The current wait, and how to display it:
    /// - `awaiting_lock` / `awaiting_claim` — waiting on the COUNTERPARTY to act
    ///   (their lock to appear, or their claim/reveal). No target; show
    ///   `blocks_elapsed` as a liveness count.
    /// - `their_lock` / `our_lock` — a lock burying toward `needed` (their lock
    ///   as our gate, or our own lock confirming). Show `confs/needed`.
    /// - `funding` — OUR funding of this leg is pending/retrying (#3); show
    ///   `blocks_elapsed` (a growing count flags a stuck fund, e.g. a locked wallet).
    /// - `settlement` — our own claim burying ("Securing your {coin}").
    ///   Show `confs/needed` (+ `feerate_sat_vb`).
    pub watching: String,
    /// Display symbol of the watched leg (e.g. `BTC`).
    pub coin: String,
    /// Confirmations so far — for the `their_lock`/`settlement` phases (`0` for
    /// the awaiting phases).
    pub confs: u32,
    /// Required depth for this leg (`n_a`/`n_b`); `0` for the awaiting phases.
    pub needed: u32,
    /// Blocks elapsed in the current awaiting phase (liveness cue, no deadline).
    /// Present only for `awaiting_lock`/`awaiting_claim`/`funding`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocks_elapsed: Option<u32>,
    /// Current feerate of our settlement tx (sat/vB); `settlement` phase only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feerate_sat_vb: Option<u64>,
    /// The most recent scheduler action for this swap, if any this tick.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_action: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_detail: Option<String>,
    /// When this snapshot was taken (unix seconds) — lets the UI grey out stale data.
    pub updated_at: u64,
    /// Internal carry-forward: the chain tip when the awaiting phase began, so
    /// `blocks_elapsed` grows across ticks. The UI ignores it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub awaiting_since_height: Option<u32>,
}

/// One scheduler action (or error) on one swap.
#[derive(Debug, Clone, serde::Serialize)]
pub struct TickEvent {
    pub swap_id: String,
    pub action: String,
    pub detail: String,
}

/// A locally-stored private (off-market) offer, for the maker's
/// "My private offers" list. Mirrors the board offer fields the UI cards show.
#[derive(Debug, Clone, serde::Serialize)]
pub struct PrivateOfferInfo {
    pub offer_id: String,
    pub give_asset: String,
    pub give_amount: u64,
    pub get_asset: String,
    pub get_amount: u64,
    pub t1_secs: u32,
    pub t2_secs: u32,
    /// Unix creation time (seconds), from the signed offer body.
    pub created: u64,
    /// Unix expiry (created + ttl); 0 when the offer carries no expiry.
    pub expiry: u64,
    /// Whether the offer's ttl has already lapsed (slip no longer takeable).
    pub expired: bool,
}

/// One outstanding take awaiting the maker's init (post-`boardtake`, before any
/// swap record exists). Surfaced so the UI can show an "initiating" pre-swap
/// immediately. `offer_id` equals the eventual swap's `swap_id`, so the UI can
/// dedupe the pre-swap against the real record once it lands.
#[derive(Debug, Clone, serde::Serialize)]
pub struct PendingTakeInfo {
    pub offer_id: String,
    /// Maker identity (the offer's signer).
    pub from: String,
    /// The signed offer body (give/get assets + amounts, timelocks, protocol).
    pub body: Value,
    /// Unix time (seconds) the take was recorded — drives the take-timeout.
    pub created_at: u64,
    /// Why the maker's init last failed to process (transient failures only —
    /// permanent ones drop the take immediately). `None` = no init seen yet.
    pub last_error: Option<String>,
}

// Test-only dispatch seam for the account driver (P2 increment 4b-3). A
// thread-local factory lets a constructed test `Engine` yield an in-memory mock
// `SwapLeg` from `account_swap_leg`, so `tick_account_swap` is driven
// deterministically with NO TRON node. Thread-local (not an `Engine` field) so
// the mock's interior mutability never has to be `Send + Sync`. Compiled only
// under `--features account-coins` tests.
#[cfg(all(test, feature = "account-coins"))]
type AccountLegFactory = Box<dyn Fn(&SwapRecord, char) -> Box<dyn account_leg::SwapLeg>>;

#[cfg(all(test, feature = "account-coins"))]
thread_local! {
    static ACCOUNT_LEG_HOOK: std::cell::RefCell<Option<AccountLegFactory>> =
        const { std::cell::RefCell::new(None) };
}

/// Build a mock account leg from the installed test hook, if any.
#[cfg(all(test, feature = "account-coins"))]
fn account_leg_hook_build(rec: &SwapRecord, leg: char) -> Option<Box<dyn account_leg::SwapLeg>> {
    ACCOUNT_LEG_HOOK.with(|h| h.borrow().as_ref().map(|f| f(rec, leg)))
}

/// Install the test account-leg factory for the current thread.
#[cfg(all(test, feature = "account-coins"))]
pub(crate) fn set_account_leg_hook(f: AccountLegFactory) {
    ACCOUNT_LEG_HOOK.with(|h| *h.borrow_mut() = Some(f));
}

/// Remove the test account-leg factory for the current thread.
#[cfg(all(test, feature = "account-coins"))]
pub(crate) fn clear_account_leg_hook() {
    ACCOUNT_LEG_HOOK.with(|h| *h.borrow_mut() = None);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine_with(tag: &str, passphrase: Option<&str>) -> (Engine, std::path::PathBuf) {
        // Tests must never write into the developer's real OS keystore
        // (seedstore's cfg!(test) guard cannot see libswap's test builds).
        std::env::set_var("PACT_DISABLE_KEYRING", "1");
        let dir = std::env::temp_dir().join(format!("libswap-engine-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Store::init(&dir, passphrase).unwrap();
        (
            Engine::open(&dir, passphrase, BTreeMap::new()).unwrap(),
            dir,
        )
    }

    // ---- P2 increment 4b-3a: the account route-away + dispatch seam ----------
    #[cfg(feature = "account-coins")]
    #[test]
    fn account_records_route_to_the_dedicated_driver() {
        // A swap with an account leg must bypass the all-UTXO arms entirely and
        // be driven by `tick_account_swap`. A thread-local mock leg stands in for
        // the real `TvmLeg`, so no TRON node is touched and the engine→adapter
        // dispatch seam is exercised end to end.
        struct RoutingMock;
        impl account_leg::SwapLeg for RoutingMock {
            fn coin_id(&self) -> &str {
                "usdt-tron"
            }
            fn preflight(&self, _t: &account_leg::LegTerms) -> account_leg::Result<()> {
                Ok(())
            }
            fn fund(
                &self,
                _t: &account_leg::LegTerms,
            ) -> account_leg::Result<account_leg::FundingRef> {
                unreachable!("4b-3a hold never moves funds")
            }
            fn verify_funding(
                &self,
                _t: &account_leg::LegTerms,
            ) -> account_leg::Result<(Option<account_leg::FundingRef>, account_leg::Finality)>
            {
                unreachable!()
            }
            fn claim(
                &self,
                _t: &account_leg::LegTerms,
                _s: &account_leg::Preimage,
            ) -> account_leg::Result<account_leg::Settlement> {
                unreachable!()
            }
            fn watch_for_reveal(
                &self,
                _t: &account_leg::LegTerms,
            ) -> account_leg::Result<Option<account_leg::Preimage>> {
                unreachable!()
            }
            fn refund(
                &self,
                _t: &account_leg::LegTerms,
            ) -> account_leg::Result<account_leg::Settlement> {
                unreachable!()
            }
            fn nurse(
                &self,
                _s: &account_leg::Settlement,
            ) -> account_leg::Result<account_leg::Finality> {
                unreachable!()
            }
            fn now_secs(&self) -> account_leg::Result<u64> {
                unreachable!()
            }
        }

        let (engine, dir) = engine_with("account-route", None);
        super::set_account_leg_hook(Box::new(|_rec, _leg| Box::new(RoutingMock)));

        // A Created record does not act yet (handshake incomplete): a quiet
        // wait, never the UTXO arms (which would fail on the account coin's
        // missing ChainParams), and never the mock's fund/claim verbs.
        let rec = crate::account::sample_account_record(Some(0));
        assert!(engine.tick_one_inner(&rec).unwrap().is_none());

        // A settled account record retires (None), exactly like the UTXO path.
        let mut settled = rec.clone();
        settled.settled = true;
        assert!(engine.tick_one_inner(&settled).unwrap().is_none());

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    // A stateful in-memory `SwapLeg` shared across `account_swap_leg` rebuilds
    // (the engine rebuilds the leg each tick), so funding done in one tick is
    // visible to the next. The test holds an `Rc` to the same state to drive the
    // clock and assert the verb order. Models the TRON HTLC closely enough for
    // the driver: fund locks it, claim publishes a SHA256-checked preimage,
    // refund is clock-gated. The real `TvmLeg` is proven live on Nile.
    #[cfg(feature = "account-coins")]
    #[derive(Default)]
    struct MockState {
        now: u64,
        funded: Option<account_leg::FundingRef>,
        funding_final: bool,
        revealed: Option<account_leg::Preimage>,
        refunded: bool,
        /// The account cannot pay for gas: `preflight` fails closed.
        out_of_gas: bool,
        calls: Vec<&'static str>,
    }

    #[cfg(feature = "account-coins")]
    #[derive(Clone)]
    struct SharedMock {
        st: std::rc::Rc<std::cell::RefCell<MockState>>,
    }

    #[cfg(feature = "account-coins")]
    impl SharedMock {
        fn new(now: u64) -> Self {
            SharedMock {
                st: std::rc::Rc::new(std::cell::RefCell::new(MockState {
                    now,
                    ..Default::default()
                })),
            }
        }
        /// Install this mock as the thread-local factory and return a handle to
        /// its shared state for assertions.
        fn install(now: u64) -> SharedMock {
            let mock = SharedMock::new(now);
            let handle = mock.clone();
            super::set_account_leg_hook(Box::new(move |_rec, _leg| Box::new(mock.clone())));
            handle
        }
        fn calls(&self) -> Vec<&'static str> {
            self.st.borrow().calls.clone()
        }
        fn id(t: &account_leg::LegTerms) -> [u8; 32] {
            let r = match &t.refunder {
                account_leg::Party::Account20(a) => *a,
                _ => [0u8; 20],
            };
            let c = match &t.claimant {
                account_leg::Party::Account20(a) => *a,
                _ => [0u8; 20],
            };
            account_leg::abi::swap_id(t.hashlock, r, c, t.amount, t.locktime)
        }
    }

    #[cfg(feature = "account-coins")]
    impl account_leg::SwapLeg for SharedMock {
        fn coin_id(&self) -> &str {
            "usdt-tron"
        }
        fn preflight(&self, _t: &account_leg::LegTerms) -> account_leg::Result<()> {
            let mut st = self.st.borrow_mut();
            st.calls.push("preflight");
            if st.out_of_gas {
                return Err(account_leg::LegError::GasReserve("no TRX".into()));
            }
            Ok(())
        }
        fn fund(&self, t: &account_leg::LegTerms) -> account_leg::Result<account_leg::FundingRef> {
            let mut st = self.st.borrow_mut();
            st.calls.push("fund");
            let fr = account_leg::FundingRef::Contract {
                contract: [9u8; 20],
                id: Self::id(t),
                tx: Some([7u8; 32]),
            };
            // The chain keeps the lock, not the transaction that made it.
            st.funded = Some(account_leg::FundingRef::Contract {
                contract: [9u8; 20],
                id: Self::id(t),
                tx: None,
            });
            Ok(fr)
        }
        fn verify_funding(
            &self,
            _t: &account_leg::LegTerms,
        ) -> account_leg::Result<(Option<account_leg::FundingRef>, account_leg::Finality)> {
            self.st.borrow_mut().calls.push("verify_funding");
            let st = self.st.borrow();
            // As on chain: a claimed or refunded lock holds nothing.
            if st.revealed.is_some() || st.refunded {
                return Ok((None, account_leg::Finality::Absent));
            }
            let fin = match (&st.funded, st.funding_final) {
                (None, _) => account_leg::Finality::Absent,
                (Some(_), true) => account_leg::Finality::Final,
                (Some(_), false) => account_leg::Finality::Pending,
            };
            Ok((st.funded.clone(), fin))
        }
        fn lock_status(
            &self,
            _t: &account_leg::LegTerms,
        ) -> account_leg::Result<account_leg::LockStatus> {
            use account_leg::{Finality, LockStatus};
            let st = self.st.borrow();
            Ok(if st.funded.is_none() {
                LockStatus::Absent
            } else if st.revealed.is_some() {
                LockStatus::Claimed(Finality::Final)
            } else if st.refunded {
                LockStatus::Refunded(Finality::Final)
            } else if st.funding_final {
                LockStatus::Locked(Finality::Final)
            } else {
                LockStatus::Locked(Finality::Pending)
            })
        }
        fn claim(
            &self,
            t: &account_leg::LegTerms,
            s: &account_leg::Preimage,
        ) -> account_leg::Result<account_leg::Settlement> {
            let mut st = self.st.borrow_mut();
            st.calls.push("claim");
            use bitcoin::hashes::{sha256, Hash};
            if sha256::Hash::hash(s).to_byte_array() != t.hashlock {
                return Err(account_leg::LegError::BadPreimage);
            }
            st.revealed = Some(*s);
            Ok(account_leg::Settlement {
                txid: vec![0xc1; 32],
            })
        }
        fn watch_for_reveal(
            &self,
            _t: &account_leg::LegTerms,
        ) -> account_leg::Result<Option<account_leg::Preimage>> {
            self.st.borrow_mut().calls.push("watch_for_reveal");
            Ok(self.st.borrow().revealed)
        }
        fn refund(
            &self,
            t: &account_leg::LegTerms,
        ) -> account_leg::Result<account_leg::Settlement> {
            let mut st = self.st.borrow_mut();
            st.calls.push("refund");
            // Mirrors `TvmLeg::refund`'s gas-free maturity guard: before the
            // leg's timelock the contract would only revert, so the adapter
            // returns the typed `TooEarly` and the driver holds.
            if st.now < t.locktime {
                return Err(account_leg::LegError::TooEarly {
                    now: st.now,
                    locktime: t.locktime,
                });
            }
            st.refunded = true;
            Ok(account_leg::Settlement {
                txid: vec![0xf1; 32],
            })
        }
        fn nurse(
            &self,
            _s: &account_leg::Settlement,
        ) -> account_leg::Result<account_leg::Finality> {
            self.st.borrow_mut().calls.push("nurse");
            Ok(account_leg::Finality::Final)
        }
        fn now_secs(&self) -> account_leg::Result<u64> {
            Ok(self.st.borrow().now)
        }
    }

    // ---- 4b-3b: funding our leg when it is the account leg -------------------
    #[cfg(feature = "account-coins")]
    #[test]
    fn participant_funds_the_account_leg_b() {
        // Bob (participant) in FundedA, leg B = USDT-TRON (account): the fund
        // step locks the account leg and advances to FundedB, with the gas
        // preflight first. Called leg-locally: through the tick Bob first
        // re-verifies leg A (btc here, which needs a node — that whole path runs
        // in the cross-chain e2e, tests/usdt_tron.py).
        let (engine, dir) = engine_with("acct-fund-b", None);
        let mock = SharedMock::install(1_000);

        let mut rec = crate::account::sample_account_record(None); // participant
        rec.state = State::FundedA;
        engine.store.put(&rec).unwrap();

        let ev = engine.fund_account_leg(&rec, 'b').unwrap().expect("event");
        assert_eq!(ev.action, "account-fund");
        assert_eq!(
            engine.store.get(&rec.swap_id).unwrap().state,
            State::FundedB
        );
        // Idempotency probe, then the gas gate, then the lock.
        assert_eq!(mock.calls(), vec!["verify_funding", "preflight", "fund"]);
        // The lock's transaction is kept for the swap's on-chain detail, and
        // the output pointers stay empty: nothing may read it as a UTXO.
        let kept = engine.store.get(&rec.swap_id).unwrap();
        assert_eq!(kept.account_lock_txid, Some("07".repeat(32)));
        assert!(kept.htlc_b_txid.is_none());

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn initiator_funds_the_account_leg_a() {
        // Alice (initiator) in Accepted, leg A = USDT-TRON (account): she funds
        // the account leg and advances to FundedA.
        let (engine, dir) = engine_with("acct-fund-a", None);
        let mock = SharedMock::install(1_000);

        let mut rec = crate::account::sample_account_record_side(Some(0), 'a');
        rec.state = State::Accepted;
        engine.store.put(&rec).unwrap();

        let ev = engine.tick_one_inner(&rec).unwrap().expect("event");
        assert_eq!(ev.action, "account-fund");
        assert_eq!(
            engine.store.get(&rec.swap_id).unwrap().state,
            State::FundedA
        );
        assert_eq!(mock.calls(), vec!["verify_funding", "preflight", "fund"]);

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn account_funding_is_idempotent_adopt_not_double_fund() {
        // If the account HTLC is already on-chain (crash before we persisted, or
        // a same-seed machine), the driver ADOPTS it: it advances state WITHOUT
        // a second fund. Pre-seed the mock as funded, then tick.
        let (engine, dir) = engine_with("acct-fund-adopt", None);
        let mock = SharedMock::install(1_000);
        mock.st.borrow_mut().funded = Some(account_leg::FundingRef::Contract {
            contract: [9u8; 20],
            id: [7u8; 32],
            tx: None,
        });

        let mut rec = crate::account::sample_account_record(None); // participant
        rec.state = State::FundedA;
        engine.store.put(&rec).unwrap();

        let ev = engine.tick_one_inner(&rec).unwrap().expect("event");
        assert_eq!(ev.action, "account-fund-adopt");
        assert_eq!(
            engine.store.get(&rec.swap_id).unwrap().state,
            State::FundedB
        );
        // Only lock probes ran (the tick's "already locked?" check, then the
        // fund step's own) — no clock read, no preflight, no second fund. An
        // already-locked leg also skips the deadline abort and the leg-A
        // re-verify: the money is committed, there is nothing left to decide.
        assert_eq!(mock.calls(), vec!["verify_funding", "verify_funding"]);
        // An adopted lock: we did not see its transaction.
        let kept = engine.store.get(&rec.swap_id).unwrap();
        assert!(kept.account_lock_txid.is_none());

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn participant_aborts_instead_of_funding_leg_b_past_the_fund_deadline() {
        // Bob at FundedA, leg B = usdt-tron, and the chain clock is inside the
        // §7.4 fund margin of T2: funding now would leave Alice no time to
        // claim. Nothing is locked on his side, so he aborts cleanly — and
        // never funds.
        let (engine, dir) = engine_with("acct-fund-b-deadline", None);
        let mock = SharedMock::install(1_900_000_000 - 100); // T2 = 1_900_000_000

        let mut rec = crate::account::sample_account_record(None); // participant
        rec.state = State::FundedA;
        engine.store.put(&rec).unwrap();

        let ev = engine.tick_one_inner(&rec).unwrap().expect("event");
        assert_eq!(ev.action, "abort-fund-deadline");
        assert_eq!(
            engine.store.get(&rec.swap_id).unwrap().state,
            State::Aborted
        );
        assert!(!mock.calls().contains(&"fund"), "calls: {:?}", mock.calls());

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn stale_mixed_handshake_aborts_once_the_window_passes() {
        // Bob accepted, Alice never funded leg A. Inside the pre-funding window
        // he waits quietly; past it the swap is aborted instead of lingering
        // as active for ever. Nothing was locked on his side.
        let (engine, dir) = engine_with("acct-stale-handshake", None);
        let mock = SharedMock::install(1_000);

        // Participant; leg A is the account leg.
        let mut rec = crate::account::sample_account_record_side(None, 'a');
        rec.state = State::Accepted;
        rec.created_at = local_now();
        engine.store.put(&rec).unwrap();
        assert!(engine.tick_one_inner(&rec).unwrap().is_none());
        assert_eq!(
            engine.store.get(&rec.swap_id).unwrap().state,
            State::Accepted
        );

        rec.created_at = local_now() - pre_funding_timeout_secs() - 1;
        engine.store.put(&rec).unwrap();
        let ev = engine.tick_one_inner(&rec).unwrap().expect("event");
        assert_eq!(ev.action, "abort-timeout");
        assert_eq!(
            engine.store.get(&rec.swap_id).unwrap().state,
            State::Aborted
        );
        assert!(!mock.calls().contains(&"fund"), "calls: {:?}", mock.calls());

        // Alice, stale at Accepted with her account leg A never locked: past
        // the window she aborts and does NOT fund — the record may belong to
        // a swap long over.
        let mut alice = crate::account::sample_account_record_side(Some(0), 'a');
        alice.swap_id = "stale-alice".into();
        alice.state = State::Accepted;
        alice.created_at = local_now() - pre_funding_timeout_secs() - 1;
        engine.store.put(&alice).unwrap();
        let ev = engine.tick_one_inner(&alice).unwrap().expect("event");
        assert_eq!(ev.action, "abort-timeout");
        assert!(!mock.calls().contains(&"fund"), "calls: {:?}", mock.calls());

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn board_offer_gates_know_account_legs() {
        let chain = |coin: &str| ChainRef {
            coin_id: coin.into(),
            network: Network::Testnet,
        };
        let (usdt, btc) = (chain("usdt-tron"), chain("btc"));
        // An account leg only has to be non-zero: its fees are gas, never paid
        // out of the locked amount. The UTXO leg keeps its dust minimum.
        ensure_leg_values_viable_for((&usdt, 1), (&btc, 100_000)).unwrap();
        ensure_leg_values_viable_for((&btc, 100_000), (&usdt, 1)).unwrap();
        assert!(ensure_leg_values_viable_for((&usdt, 0), (&btc, 100_000)).is_err());
        assert!(ensure_leg_values_viable_for((&usdt, 1), (&btc, 100)).is_err());

        // An offer names the contract deployment it means: a taker whose
        // catalog disagrees (or an offer without the fingerprint) is refused.
        let mut body = crate::board::OfferBody {
            wire: crate::wire_epoch(crate::PROTOCOL_VERSION),
            protocol: crate::PROTOCOL_VERSION.into(),
            network: "testnet".into(),
            give_asset: "usdt-tron".into(),
            give_amount: 1_000_000,
            get_asset: "btc".into(),
            get_amount: 100_000,
            t1_secs: 12 * 3600,
            t2_secs: 6 * 3600,
            ttl_secs: None,
            created: local_now(),
            give_fp: Some(leg_fingerprint(&usdt).unwrap()),
            get_fp: Some(leg_fingerprint(&btc).unwrap()),
        };
        body.ensure_coins_match(Network::Testnet).unwrap();
        body.give_fp = Some("0".repeat(64));
        assert!(body.ensure_coins_match(Network::Testnet).is_err());
        body.give_fp = None;
        assert!(body.ensure_coins_match(Network::Testnet).is_err());
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn participant_refuses_leg_b_when_the_account_leg_a_lock_is_gone() {
        // The reorg guard: Alice's account leg A must still be locked AND final
        // at the moment Bob commits leg B.
        let (engine, dir) = engine_with("acct-reverify-a", None);
        let mock = SharedMock::install(1_000);
        let mut rec = crate::account::sample_account_record_side(None, 'a'); // leg A account
        rec.state = State::FundedA;

        // Gone (never there / reorged out).
        let err = engine.reverify_leg_a_before_funding_b(&rec).unwrap_err();
        assert!(err.to_string().contains("no longer visible"), "{err}");
        // There but not final yet.
        mock.st.borrow_mut().funded = Some(account_leg::FundingRef::Contract {
            contract: [9u8; 20],
            id: [7u8; 32],
            tx: None,
        });
        assert!(engine.reverify_leg_a_before_funding_b(&rec).is_err());
        // Locked and final: go.
        mock.st.borrow_mut().funding_final = true;
        engine.reverify_leg_a_before_funding_b(&rec).unwrap();

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn abort_refuses_while_our_account_leg_is_locked() {
        // An account leg records no funding pointer, so `abort` must look at
        // the state and at the chain: aborting with tokens in the contract
        // would stop the refund watch and strand them.
        let (engine, dir) = engine_with("acct-abort-locked", None);
        let mock = SharedMock::install(1_000);

        // Bob, leg B = usdt-tron. Nothing locked yet: abort is fine.
        let mut rec = crate::account::sample_account_record(None);
        rec.swap_id = "free".into();
        rec.state = State::FundedA;
        engine.store.put(&rec).unwrap();
        assert_eq!(engine.abort("free", "test").unwrap().state, State::Aborted);

        // Locked on-chain but the state was never written (crash window).
        mock.st.borrow_mut().funded = Some(account_leg::FundingRef::Contract {
            contract: [9u8; 20],
            id: [7u8; 32],
            tx: None,
        });
        rec.swap_id = "crash".into();
        engine.store.put(&rec).unwrap();
        let err = engine.abort("crash", "test").unwrap_err().to_string();
        assert!(err.contains("already locked on-chain"), "{err}");
        assert_eq!(engine.store.get("crash").unwrap().state, State::FundedA);

        // Funded by state: refused without even asking the chain.
        rec.swap_id = "funded".into();
        rec.state = State::FundedB;
        engine.store.put(&rec).unwrap();
        let err = engine.abort("funded", "test").unwrap_err().to_string();
        assert!(err.contains("our account leg is funded"), "{err}");
        assert_eq!(engine.store.get("funded").unwrap().state, State::FundedB);

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn followed_account_record_never_funds() {
        // The §5 drive belt: a record this machine only FOLLOWS (foreign scope,
        // not adopted) must never commit funds.
        let (mut engine, dir) = engine_with("acct-fund-follow", None);
        engine.machine_scope = crate::keys::DeriveScope(0xABCD);
        let _mock = SharedMock::install(1_000);

        let mut rec = crate::account::sample_account_record(None); // participant
        rec.state = State::FundedA;
        rec.derive_scope = 0x9999; // foreign → followed
        rec.adopted = false;
        engine.store.put(&rec).unwrap();

        assert!(engine.tick_one_inner(&rec).is_err());
        // Unchanged: still FundedA, nothing funded.
        assert_eq!(
            engine.store.get(&rec.swap_id).unwrap().state,
            State::FundedA
        );

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    // ---- 4b-3c: initiator redeems the account leg B + completes --------------
    #[cfg(feature = "account-coins")]
    #[test]
    fn initiator_claims_account_leg_b_and_completes() {
        let (engine, dir) = engine_with("acct-claim-b", None);
        let mock = SharedMock::install(1_000);

        // The initiator's hashlock H = SHA256(seed preimage), so the real derived
        // `s` opens the lock (the belt and the mock's SHA256 check both pass).
        let seed = engine.store.seed().unwrap();
        let s = seed.preimage(crate::keys::DeriveScope(0), 0).unwrap();
        use bitcoin::hashes::{sha256, Hash};
        let h = sha256::Hash::hash(&s).to_byte_array();

        let mut rec = crate::account::sample_account_record(Some(0)); // initiator, leg B account
        rec.hash_h = hex::encode(h);
        rec.state = State::FundedB;
        engine.store.put(&rec).unwrap();

        // Redeem: reveal s, advance to RedeemedB, store preimage + claim txid.
        let ev = engine.tick_one_inner(&rec).unwrap().expect("event");
        assert_eq!(ev.action, "account-auto-redeem");
        let after = engine.store.get(&rec.swap_id).unwrap();
        assert_eq!(after.state, State::RedeemedB);
        assert_eq!(after.preimage.as_deref(), Some(hex::encode(s).as_str()));
        assert!(after.final_txid.is_some());
        assert_eq!(mock.calls(), vec!["watch_for_reveal", "claim"]);

        // Complete: solid-block finality on the account claim → Completed+settled.
        let ev2 = engine.tick_one_inner(&after).unwrap().expect("event2");
        assert_eq!(ev2.action, "completed");
        let done = engine.store.get(&rec.swap_id).unwrap();
        assert_eq!(done.state, State::Completed);
        assert!(done.settled);
        assert_eq!(*mock.calls().last().unwrap(), "nurse");

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn initiator_adopts_an_existing_account_reveal_without_reclaiming() {
        // If leg B already shows our reveal (a crash after the claim broadcast
        // but before we persisted), the driver adopts it — no second claim.
        let (engine, dir) = engine_with("acct-claim-adopt", None);
        let mock = SharedMock::install(1_000);

        let seed = engine.store.seed().unwrap();
        let s = seed.preimage(crate::keys::DeriveScope(0), 0).unwrap();
        use bitcoin::hashes::{sha256, Hash};
        mock.st.borrow_mut().revealed = Some(s); // reveal already on-chain

        let mut rec = crate::account::sample_account_record(Some(0));
        rec.hash_h = hex::encode(sha256::Hash::hash(&s).to_byte_array());
        rec.state = State::FundedB;
        engine.store.put(&rec).unwrap();

        let ev = engine.tick_one_inner(&rec).unwrap().expect("event");
        assert_eq!(ev.action, "account-redeem-adopt");
        let after = engine.store.get(&rec.swap_id).unwrap();
        assert_eq!(after.state, State::RedeemedB);
        assert_eq!(after.preimage.as_deref(), Some(hex::encode(s).as_str()));
        // Only the reveal probe ran — no claim.
        assert_eq!(mock.calls(), vec!["watch_for_reveal"]);

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    // ---- 4b-3d: participant reveal-watch + timeout refunds + refund finality -
    #[cfg(feature = "account-coins")]
    #[test]
    fn participant_extracts_reveal_from_leg_b() {
        // Bob in FundedB, leg B = account: Alice's reveal is on-chain, so he
        // extracts `s` and advances to RedeemedB (his leg-A redeem is 4b-3e).
        let (engine, dir) = engine_with("acct-watch-b", None);
        let mock = SharedMock::install(1_000);
        let s: account_leg::Preimage = [0x5au8; 32];
        mock.st.borrow_mut().revealed = Some(s);

        let mut rec = crate::account::sample_account_record(None); // participant
        rec.state = State::FundedB;
        engine.store.put(&rec).unwrap();

        let ev = engine.tick_one_inner(&rec).unwrap().expect("event");
        assert_eq!(ev.action, "account-reveal-seen");
        let after = engine.store.get(&rec.swap_id).unwrap();
        assert_eq!(after.state, State::RedeemedB);
        assert_eq!(after.preimage.as_deref(), Some(hex::encode(s).as_str()));
        assert_eq!(mock.calls(), vec!["watch_for_reveal"]);

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn participant_refunds_leg_b_when_no_reveal_then_t2_passes() {
        // Bob in FundedB, leg B = account, no reveal: before T2 he holds (gas
        // free); once the leg clock reaches T2 he reclaims leg B, then nurses
        // the refund to solid-block finality and the watch is retired.
        let (engine, dir) = engine_with("acct-refund-b", None);
        let mock = SharedMock::install(1_000); // well below T2
        let t2 = 1_900_000_000u64;

        let mut rec = crate::account::sample_account_record(None); // participant
        rec.state = State::FundedB;
        engine.store.put(&rec).unwrap();

        // Tick 1 — immature: watch finds nothing, refund holds, state unchanged.
        let ev = engine.tick_one_inner(&rec).unwrap().expect("event");
        assert_eq!(ev.action, "account-leg");
        assert!(
            ev.detail.contains("holding refund"),
            "detail: {}",
            ev.detail
        );
        assert_eq!(
            engine.store.get(&rec.swap_id).unwrap().state,
            State::FundedB
        );
        assert_eq!(mock.calls(), vec!["watch_for_reveal", "refund"]);

        // The leg clock reaches T2.
        mock.st.borrow_mut().now = t2;
        let rec = engine.store.get(&rec.swap_id).unwrap();
        let ev = engine.tick_one_inner(&rec).unwrap().expect("event");
        assert_eq!(ev.action, "account-refund");
        let after = engine.store.get(&rec.swap_id).unwrap();
        assert_eq!(after.state, State::Refunded);
        assert!(after.final_txid.is_some());
        assert_eq!(
            engine
                .store
                .meta_get(&format!("account_refund:{}", rec.swap_id))
                .unwrap()
                .as_deref(),
            Some("b")
        );

        // Nurse the refund to finality: settled + the flag cleared.
        let ev = engine.tick_one_inner(&after).unwrap().expect("event");
        assert_eq!(ev.action, "refunded");
        let done = engine.store.get(&rec.swap_id).unwrap();
        assert!(done.settled);
        assert_eq!(*mock.calls().last().unwrap(), "nurse");
        assert!(engine
            .store
            .meta_get(&format!("account_refund:{}", rec.swap_id))
            .unwrap()
            .is_none());

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn initiator_refunds_account_leg_a_after_t1() {
        // Alice stuck in FundedA, leg A = account, leg B = btc (UTXO). Bob never
        // funds leg B, and its chain is unreadable in this test — which must NOT
        // suppress her due leg-A refund (the leg-B verify is isolated): she holds
        // until T1, then reclaims leg A.
        let (engine, dir) = engine_with("acct-refund-a", None);
        let mock = SharedMock::install(1_000); // below T1
        let t1 = 1_900_000_001u64;

        let mut rec = crate::account::sample_account_record_side(Some(0), 'a'); // initiator
        rec.state = State::FundedA;
        rec.htlc_b_txid = Some("11".repeat(32)); // a leg-B pointer so the verify reaches backend
        rec.htlc_b_vout = Some(0);
        engine.store.put(&rec).unwrap();

        // Immature: a gas-free hold, state unchanged.
        let ev = engine.tick_one_inner(&rec).unwrap().expect("event");
        assert_eq!(ev.action, "account-leg");
        assert!(
            ev.detail.contains("holding refund"),
            "detail: {}",
            ev.detail
        );
        assert_eq!(
            engine.store.get(&rec.swap_id).unwrap().state,
            State::FundedA
        );
        assert_eq!(mock.calls(), vec!["refund"]);

        // T1 reached — reclaim leg A.
        mock.st.borrow_mut().now = t1;
        let ev = engine.tick_one_inner(&rec).unwrap().expect("event");
        assert_eq!(ev.action, "account-refund");
        let after = engine.store.get(&rec.swap_id).unwrap();
        assert_eq!(after.state, State::Refunded);
        assert_eq!(
            engine
                .store
                .meta_get(&format!("account_refund:{}", rec.swap_id))
                .unwrap()
                .as_deref(),
            Some("a")
        );

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn followed_account_record_never_refunds() {
        // The §5 drive belt also guards the refund path: a followed record must
        // never spend, even to reclaim.
        let (mut engine, dir) = engine_with("acct-refund-follow", None);
        engine.machine_scope = crate::keys::DeriveScope(0xABCD);
        let _mock = SharedMock::install(1_900_000_001); // past both timelocks

        let mut rec = crate::account::sample_account_record_side(Some(0), 'a'); // initiator
        rec.state = State::FundedA;
        rec.derive_scope = 0x9999; // foreign → followed
        rec.adopted = false;
        engine.store.put(&rec).unwrap();

        assert!(engine.tick_one_inner(&rec).is_err());
        assert_eq!(
            engine.store.get(&rec.swap_id).unwrap().state,
            State::FundedA
        );

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn a_reconcile_only_moves_a_mixed_swap_forward() {
        use super::mixed_progress_rank as rank;
        let order = [
            State::Created,
            State::Accepted,
            State::FundedA,
            State::FundedB,
            State::RedeemedB,
            State::Completed,
        ];
        for pair in order.windows(2) {
            assert!(rank(pair[0]) < rank(pair[1]), "{pair:?}");
        }
        // A claim still in the mempool reads as "both legs locked" on chain:
        // that is behind the record, and must not pull it back.
        assert!(rank(State::FundedB) < rank(State::RedeemedB));
        // No ending is ahead of another; a finished record is never rewritten.
        assert_eq!(rank(State::Completed), rank(State::Refunded));
        assert_eq!(rank(State::Completed), rank(State::Aborted));
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn mixed_takeover_resumes_where_the_chain_is() {
        use super::{mixed_takeover_target as target, LegFact::*, TakeoverTarget::*};
        use Role::{Initiator as I, Participant as P};
        // (role, claim leg is the UTXO leg, claim leg fact, funding leg fact)
        // We were paid: a UTXO claim is adopted and buried, an account claim
        // is adopted by the claim arm.
        assert_eq!(
            target(I, true, Redeemed, Live(true)),
            AdoptSettlement(State::RedeemedB)
        );
        assert_eq!(
            target(P, true, Redeemed, Redeemed),
            AdoptSettlement(State::Completed)
        );
        assert_eq!(target(I, false, Redeemed, Redeemed), Resume(State::FundedB));
        assert_eq!(
            target(P, false, Redeemed, Live(true)),
            Resume(State::RedeemedB)
        );
        // Our funding came back: a UTXO refund (the claim leg is the account
        // leg) is adopted; an account refund is adopted by the refund arm.
        assert_eq!(
            target(I, false, Refunded, Refunded),
            AdoptSettlement(State::Refunded)
        );
        assert_eq!(
            target(P, false, Unfunded, Refunded),
            AdoptSettlement(State::Refunded)
        );
        assert_eq!(
            target(I, true, Live(true), Refunded),
            Resume(State::FundedA)
        );
        assert_eq!(target(P, true, Refunded, Refunded), Resume(State::FundedB));
        // The case a follower's display state gets wrong: the counterparty
        // refunded, OUR leg is still locked — keep driving to our timelock.
        assert_eq!(
            target(I, true, Refunded, Live(true)),
            Resume(State::FundedA)
        );
        assert_eq!(
            target(P, false, Refunded, Live(true)),
            Resume(State::FundedB)
        );
        // The secret is out and our funding is gone: claim while we can.
        assert_eq!(
            target(P, true, Live(true), Redeemed),
            Resume(State::FundedB)
        );
        assert_eq!(
            target(I, false, Live(true), Redeemed),
            Resume(State::FundedB)
        );
        // ... or nothing is left to claim: a loss, and over.
        assert_eq!(target(P, true, Refunded, Redeemed), Lost);
        assert_eq!(target(I, false, Unfunded, Redeemed), Lost);
        // In flight.
        assert_eq!(
            target(I, true, Live(false), Live(true)),
            Resume(State::FundedB)
        );
        assert_eq!(
            target(I, true, Unfunded, Live(false)),
            Resume(State::FundedA)
        );
        assert_eq!(
            target(P, true, Live(true), Unfunded),
            Resume(State::FundedA)
        );
        assert_eq!(
            target(P, true, Live(false), Unfunded),
            Resume(State::Accepted)
        );
        // Nothing of ours on chain: the record stands.
        assert_eq!(target(P, false, Unfunded, Unfunded), Keep);
        assert_eq!(target(I, true, Refunded, Unfunded), Keep);
        assert_eq!(target(I, false, Live(true), Unfunded), Keep);
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn account_refund_already_on_chain_is_adopted_not_repeated() {
        // Past T1 the account leg A was refunded elsewhere (another machine,
        // or anyone: the contract lets any caller trigger it). The driver
        // books it and retires the swap without sending a second refund.
        let (engine, dir) = engine_with("acct-refund-adopt", None);
        let mock = SharedMock::install(2_000_000_000); // past both timelocks
        let mut rec = crate::account::sample_account_record_side(Some(0), 'a');
        rec.state = State::FundedA;
        engine.store.put(&rec).unwrap();
        {
            let mut st = mock.st.borrow_mut();
            st.funded = Some(account_leg::FundingRef::Contract {
                contract: [9u8; 20],
                id: [7u8; 32],
                tx: None,
            });
            st.refunded = true;
        }
        let ev = engine
            .refund_account_leg(&rec, 'a')
            .unwrap()
            .expect("event");
        assert_eq!(ev.action, "refunded");
        let after = engine.store.get(&rec.swap_id).unwrap();
        assert_eq!(after.state, State::Refunded);
        assert!(after.settled);
        assert!(
            !mock.calls().contains(&"refund"),
            "calls: {:?}",
            mock.calls()
        );

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn follower_reads_an_account_leg_from_the_contracts_record() {
        // A second machine never drives: it reads what the contract says about
        // the lock and reduces it to the same verdicts a UTXO leg yields.
        use crate::reconstruct::SpendKind;
        let (engine, dir) = engine_with("acct-follow-verdict", None);
        let mock = SharedMock::install(1_000);
        let rec = crate::account::sample_account_record_side(Some(0), 'a');
        let terms = crate::account::account_leg_terms(&rec, 'a').unwrap();
        let verdict = || engine.account_leg_verdict(&rec, 'a', &terms);

        assert!(matches!(verdict(), LegVerdict::Unfunded));
        mock.st.borrow_mut().funded = Some(account_leg::FundingRef::Contract {
            contract: [9u8; 20],
            id: [7u8; 32],
            tx: None,
        });
        assert!(matches!(verdict(), LegVerdict::FundedLive { confs: 0 }));
        mock.st.borrow_mut().funding_final = true;
        assert!(matches!(verdict(), LegVerdict::FundedLive { confs } if confs >= 1));
        mock.st.borrow_mut().refunded = true;
        assert!(matches!(
            verdict(),
            LegVerdict::Spent {
                kind: SpendKind::Refund,
                spend_confs
            } if spend_confs >= 1
        ));
        mock.st.borrow_mut().refunded = false;
        mock.st.borrow_mut().revealed = Some([1u8; 32]);
        assert!(matches!(
            verdict(),
            LegVerdict::Spent {
                kind: SpendKind::Redeem,
                ..
            }
        ));
        // A settled lock never reads as funded.
        let leg = engine.account_swap_leg(&rec, 'a').unwrap();
        assert!(leg.verify_funding(&terms).unwrap().0.is_none());

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    // ---- 4b-3e: the UTXO leg of a mixed swap (leg-local orchestration) -------
    #[cfg(feature = "account-coins")]
    #[test]
    fn utxo_leg_of_a_mixed_swap_builds_leg_locally_and_faithfully() {
        // Initiator record: leg A = btc (UTXO), leg B = usdt-tron (account).
        let rec = crate::account::sample_account_record(Some(0));

        // The account leg has no UTXO ChainParams, so building IT as a UTXO leg
        // must fail — that is exactly the choke point the leg-local builder
        // routes around. The UTXO leg builds fine despite its account sibling.
        assert!(Engine::utxo_leg_htlc(&rec, 'b').is_err());
        let leg_a = Engine::utxo_leg_htlc(&rec, 'a').expect("btc leg A builds");

        // Per-leg composition matches the record (spec §6 leg-A roles/locktime).
        assert_eq!(hex::encode(leg_a.hash_h), rec.hash_h);
        assert_eq!(leg_a.locktime, rec.t1);
        assert_eq!(
            leg_a.redeem_pubkey,
            parse_pubkey(rec.bob_redeem_pubkey_a.as_deref().unwrap(), "r").unwrap()
        );
        assert_eq!(
            leg_a.refund_pubkey,
            parse_pubkey(&rec.alice_refund_pubkey_a, "f").unwrap()
        );

        // Byte-faithful to the whole-swap builder: SwapParams::htlc_a reads only
        // chain_a, so reuse btc params in both slots and compare the scripts.
        let btc = chain_params(&rec.chain_a).unwrap();
        let params = crate::swap::SwapParams {
            chain_a: btc,
            chain_b: btc,
            amount_a: rec.amount_a,
            amount_b: rec.amount_a,
            hash_h: parse_hash(&rec.hash_h).unwrap(),
            t1: rec.t1,
            t2: rec.t2,
            n_a: rec.n_a,
            n_b: rec.n_b,
            alice_refund_pubkey_a: parse_pubkey(&rec.alice_refund_pubkey_a, "a").unwrap(),
            alice_redeem_pubkey_b: parse_pubkey(&rec.alice_redeem_pubkey_b, "b").unwrap(),
            bob_redeem_pubkey_a: parse_pubkey(rec.bob_redeem_pubkey_a.as_deref().unwrap(), "c")
                .unwrap(),
            bob_refund_pubkey_b: parse_pubkey(rec.bob_refund_pubkey_b.as_deref().unwrap(), "d")
                .unwrap(),
        };
        let whole_a = params.htlc_a().unwrap();
        assert_eq!(leg_a.witness_script(), whole_a.witness_script());
        assert_eq!(leg_a.script_pubkey(), whole_a.script_pubkey());
        assert_eq!(leg_a.wrap, whole_a.wrap);
        assert_eq!(leg_a.min_output_sat, whole_a.min_output_sat);
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn mixed_swap_routes_its_utxo_leg_to_the_shared_fund_body() {
        // Initiator: leg A = btc (UTXO), leg B = usdt-tron (account). She funds
        // her UTXO leg A. The driver must route to the SHARED fund body
        // (utxo_leg_htlc + backend lookup), NOT the account path and NOT a hold.
        // We prove that by reaching the real backend() lookup, which fails only
        // because the test engine has no btc chain-data configured — the money
        // path itself is the hardened, e2e-proven fund_utxo_leg_body. The
        // account leg is consulted for ONE thing only, the gas gate on the leg
        // she will claim, and nothing is funded/advanced.
        let (engine, dir) = engine_with("acct-utxo-fund-route", None);
        let mock = SharedMock::install(1_000);

        let mut rec = crate::account::sample_account_record(Some(0)); // leg A btc
        rec.state = State::Accepted;
        engine.store.put(&rec).unwrap();

        let err = engine.tick_one_inner(&rec).unwrap_err().to_string();
        assert!(
            err.contains("btc") && err.contains("backend"),
            "expected a btc backend-lookup error, got: {err}"
        );
        assert_eq!(mock.calls(), vec!["preflight"]);
        assert_eq!(
            engine.store.get(&rec.swap_id).unwrap().state,
            State::Accepted
        );

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn a_funded_note_on_a_mixed_swap_is_a_hint_and_never_moves_it() {
        // The counterparty says "I have locked". On a swap with an account leg
        // that note must never advance the swap (the driver does, on the
        // chain's word), never fail (a failure would be retried and block the
        // mailbox), and never set a pointer it could not check.
        let (engine, dir) = engine_with("acct-funded-note", None);
        let secp = bitcoin::secp256k1::Secp256k1::new();
        let cp_sk = bitcoin::secp256k1::SecretKey::from_slice(&[7u8; 32]).unwrap();
        let cp_kp = bitcoin::secp256k1::Keypair::from_secret_key(&secp, &cp_sk);
        let cp_x = cp_kp.x_only_public_key().0.to_string();
        let note = |swap: &str, chain: &str, txid: String| {
            let mut env = Envelope {
                v: 1,
                msg_type: "funded".into(),
                swap_id: swap.into(),
                from: String::new(),
                body: serde_json::to_value(FundedBody {
                    chain: chain.into(),
                    txid,
                    vout: 0,
                })
                .unwrap(),
                sig: String::new(),
            };
            crate::messages::sign(&mut env, &cp_kp).unwrap();
            env
        };
        let untouched = |rec: &SwapRecord, state: State| {
            let now = engine.store.get(&rec.swap_id).unwrap();
            assert_eq!(now.state, state);
            assert!(now.htlc_a_txid.is_none() && now.htlc_b_txid.is_none());
        };

        // We sell BTC (leg A) for USDT (leg B) and have locked; the
        // counterparty announces their USDT lock. Nothing to keep: an account
        // lock is found by its terms. An adopted lock sends no id at all.
        let mut alice = crate::account::sample_account_record(Some(0));
        alice.swap_id = "alice".into();
        alice.state = State::FundedA;
        alice.counterparty_identity = Some(cp_x.clone());
        engine.store.put(&alice).unwrap();
        for txid in ["07".repeat(32), String::new()] {
            let out = engine.recv(&note("alice", "b", txid)).unwrap();
            assert_eq!(out.state, State::FundedA);
            untouched(&alice, State::FundedA);
        }
        // A note about OUR leg is not theirs to send: ignored.
        engine.recv(&note("alice", "a", "aa".repeat(32))).unwrap();
        untouched(&alice, State::FundedA);

        // We buy BTC (leg A) with USDT; the counterparty announces their BTC
        // lock. The output cannot be checked here (no backend), so the pointer
        // is dropped, quietly. The same goes for an id that is not one.
        let mut bob = crate::account::sample_account_record(None);
        bob.swap_id = "bob".into();
        bob.state = State::Accepted;
        bob.counterparty_identity = Some(cp_x.clone());
        engine.store.put(&bob).unwrap();
        for txid in ["ab".repeat(32), "not a txid".into()] {
            engine.recv(&note("bob", "a", txid)).unwrap();
            untouched(&bob, State::Accepted);
        }

        // Junk is refused for good, so the mailbox moves past it.
        assert!(engine.recv(&note("bob", "z", String::new())).is_err());
        untouched(&bob, State::Accepted);
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn mixed_swap_does_not_fund_its_utxo_leg_without_gas_for_the_claim() {
        // Initiator: leg A = btc (UTXO), leg B = usdt-tron (account) — she will
        // CLAIM the account leg. If her account cannot pay for that claim she
        // must not lock her bitcoin: the gas gate fails closed BEFORE the fund
        // body (the btc backend lookup is never reached), and nothing advances.
        let (engine, dir) = engine_with("acct-utxo-fund-nogas", None);
        let mock = SharedMock::install(1_000);
        mock.st.borrow_mut().out_of_gas = true;

        let mut rec = crate::account::sample_account_record(Some(0)); // leg A btc
        rec.state = State::Accepted;
        engine.store.put(&rec).unwrap();

        let err = engine.tick_one_inner(&rec).unwrap_err().to_string();
        assert!(
            err.contains("cannot pay to claim") && !err.contains("backend"),
            "expected the gas gate to refuse, got: {err}"
        );
        assert_eq!(mock.calls(), vec!["preflight"]);
        assert_eq!(
            engine.store.get(&rec.swap_id).unwrap().state,
            State::Accepted
        );

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn mixed_swap_routes_its_utxo_leg_b_redeem_to_the_shared_body() {
        // Initiator: leg A = usdt-tron (account, funded), leg B = btc (UTXO).
        // She reveals s on her UTXO leg B. The driver routes to the shared
        // redeem body (which carries the §7.4 reveal-deadline guard + the
        // confirmation gate + build_redeem_tx), reaching the real backend()
        // lookup that fails only for lack of btc chain-data. The account mock is
        // never consulted and nothing advances. A dummy leg-B pointer lets us
        // reach backend() rather than stop at the "no chain-B HTLC" check.
        let (engine, dir) = engine_with("acct-utxo-redeem-route", None);
        let mock = SharedMock::install(1_000);

        let mut rec = crate::account::sample_account_record_side(Some(0), 'a'); // leg B btc
        rec.state = State::FundedB;
        rec.htlc_b_txid = Some("11".repeat(32));
        rec.htlc_b_vout = Some(0);
        engine.store.put(&rec).unwrap();

        let err = engine.tick_one_inner(&rec).unwrap_err().to_string();
        assert!(
            err.contains("btc") && err.contains("backend"),
            "expected a btc backend-lookup error, got: {err}"
        );
        assert!(
            mock.calls().is_empty(),
            "the UTXO redeem must not build the account leg, calls: {:?}",
            mock.calls()
        );
        assert_eq!(
            engine.store.get(&rec.swap_id).unwrap().state,
            State::FundedB
        );

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn mixed_swap_routes_its_utxo_leg_b_burial_to_the_shared_body() {
        // Initiator at RedeemedB: leg A = usdt-tron (account), leg B = btc
        // (UTXO) — her reveal is out on the UTXO leg B and must bury to Completed
        // through the SHARED `bury_redeemed_leg_b_initiator` (the finality gate +
        // nurse). The driver routes there, reaching the real backend() lookup
        // that fails only for lack of btc chain-data — NOT the account completion
        // path and NOT a hold. The account mock is never consulted.
        let (engine, dir) = engine_with("acct-utxo-bury-route", None);
        let mock = SharedMock::install(1_000);

        let mut rec = crate::account::sample_account_record_side(Some(0), 'a'); // leg B btc
        rec.state = State::RedeemedB;
        rec.final_txid = Some("11".repeat(32));
        engine.store.put(&rec).unwrap();

        let err = engine.tick_one_inner(&rec).unwrap_err().to_string();
        assert!(
            err.contains("btc") && err.contains("backend"),
            "expected a btc backend-lookup error, got: {err}"
        );
        assert!(
            mock.calls().is_empty(),
            "the UTXO burial must not build the account leg, calls: {:?}",
            mock.calls()
        );
        assert_eq!(
            engine.store.get(&rec.swap_id).unwrap().state,
            State::RedeemedB
        );

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn mixed_swap_routes_its_utxo_leg_a_redeem_to_the_shared_body() {
        // Participant at RedeemedB: leg A = btc (UTXO), leg B = usdt-tron
        // (account). Bob has already extracted s from the account leg B (it is in
        // `preimage`) and now claims the UTXO leg A through the SHARED
        // `redeem_utxo_leg_a_participant_body`. The driver routes there, building
        // the leg-local HTLC and reaching the real backend() lookup that fails
        // only for lack of btc chain-data — NOT a hold. The account mock is never
        // consulted (the reveal watch was a prior tick).
        let (engine, dir) = engine_with("acct-utxo-redeem-a-route", None);
        let mock = SharedMock::install(1_000);

        let mut rec = crate::account::sample_account_record_side(None, 'b'); // participant, leg A btc
        rec.state = State::RedeemedB;
        rec.preimage = Some("22".repeat(32));
        rec.htlc_a_txid = Some("33".repeat(32));
        rec.htlc_a_vout = Some(0);
        engine.store.put(&rec).unwrap();

        let err = engine.tick_one_inner(&rec).unwrap_err().to_string();
        assert!(
            err.contains("btc") && err.contains("backend"),
            "expected a btc backend-lookup error, got: {err}"
        );
        assert!(
            mock.calls().is_empty(),
            "the UTXO leg-A redeem must not build the account leg, calls: {:?}",
            mock.calls()
        );
        assert_eq!(
            engine.store.get(&rec.swap_id).unwrap().state,
            State::RedeemedB
        );

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn mixed_swap_routes_its_utxo_leg_a_refund_to_the_shared_body() {
        // Initiator at FundedA: leg A = btc (UTXO), leg B = usdt-tron (account).
        // She first checks Bob's account leg B (verify_funding on the mock →
        // Absent, not final), then — not funded — falls back to reclaiming her
        // UTXO leg A through the SHARED refund path, reaching the real backend()
        // lookup that fails only for lack of btc chain-data. So the account mock
        // sees ONLY the leg-B verify, the leg-A refund is the UTXO path, and
        // nothing advances.
        let (engine, dir) = engine_with("acct-utxo-refund-a-route", None);
        let mock = SharedMock::install(1_000);

        let mut rec = crate::account::sample_account_record_side(Some(0), 'b'); // leg A btc
        rec.state = State::FundedA;
        rec.htlc_a_txid = Some("44".repeat(32));
        rec.htlc_a_vout = Some(0);
        engine.store.put(&rec).unwrap();

        let err = engine.tick_one_inner(&rec).unwrap_err().to_string();
        assert!(
            err.contains("btc") && err.contains("backend"),
            "expected a btc backend-lookup error from the leg-A refund, got: {err}"
        );
        // The only account-leg call is the leg-B funding verify; the leg-A refund
        // never builds the account leg.
        assert_eq!(mock.calls(), vec!["verify_funding"]);
        assert_eq!(
            engine.store.get(&rec.swap_id).unwrap().state,
            State::FundedA
        );

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn mixed_swap_routes_its_utxo_leg_refund_burial_to_the_shared_body() {
        // A mixed swap whose UTXO leg was reclaimed reaches `Refunded` with NO
        // `account_refund` meta flag (that flag marks an account-leg refund). The
        // driver must bury it through the SHARED `bury_refunded_leg` — reaching
        // the real backend() lookup that fails only for lack of btc chain-data —
        // NOT treat it as an account refund and NOT hold.
        let (engine, dir) = engine_with("acct-utxo-refund-bury-route", None);
        let mock = SharedMock::install(1_000);

        let mut rec = crate::account::sample_account_record_side(Some(0), 'b'); // leg A btc
        rec.state = State::Refunded;
        rec.final_txid = Some("55".repeat(32));
        engine.store.put(&rec).unwrap();
        // No `account_refund:{id}` meta flag ⇒ the UTXO leg was the one refunded.

        let err = engine.tick_one_inner(&rec).unwrap_err().to_string();
        assert!(
            err.contains("btc") && err.contains("backend"),
            "expected a btc backend-lookup error, got: {err}"
        );
        assert!(
            mock.calls().is_empty(),
            "the UTXO refund burial must not build the account leg, calls: {:?}",
            mock.calls()
        );
        assert_eq!(
            engine.store.get(&rec.swap_id).unwrap().state,
            State::Refunded
        );

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    // ---- mirror orientation: account leg A, UTXO leg B (participant side) -----
    #[cfg(feature = "account-coins")]
    #[test]
    fn mixed_swap_routes_its_utxo_leg_b_reveal_watch_to_the_shared_body() {
        // Participant at FundedB, mirror orientation: leg A = usdt-tron
        // (account, he will claim it), leg B = btc (UTXO, he funded it). He
        // watches the UTXO leg B for Alice's reveal through the leg-local
        // `watch_utxo_leg_b_participant`, reaching the real backend() lookup that
        // fails only for lack of btc chain-data — NOT the account path, NOT a
        // hold. The account mock is never consulted and nothing advances.
        let (engine, dir) = engine_with("acct-utxo-watch-b-route", None);
        let mock = SharedMock::install(1_000);

        let mut rec = crate::account::sample_account_record_side(None, 'a'); // participant, leg B btc
        rec.state = State::FundedB;
        rec.htlc_b_txid = Some("66".repeat(32));
        rec.htlc_b_vout = Some(0);
        engine.store.put(&rec).unwrap();

        let err = engine.tick_one_inner(&rec).unwrap_err().to_string();
        assert!(
            err.contains("btc") && err.contains("backend"),
            "expected a btc backend-lookup error, got: {err}"
        );
        assert!(
            mock.calls().is_empty(),
            "the UTXO reveal watch must not build the account leg, calls: {:?}",
            mock.calls()
        );
        assert_eq!(
            engine.store.get(&rec.swap_id).unwrap().state,
            State::FundedB
        );

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn participant_claims_account_leg_a_and_completes() {
        // Participant at RedeemedB, mirror orientation: having extracted s from
        // the UTXO leg B (it is in `preimage`), he claims the account leg A and
        // completes once the claim reaches solid-block finality.
        let (engine, dir) = engine_with("acct-claim-a", None);
        let mock = SharedMock::install(1_000);

        use bitcoin::hashes::{sha256, Hash};
        let s = [0x5au8; 32];
        let h = sha256::Hash::hash(&s).to_byte_array();

        let mut rec = crate::account::sample_account_record_side(None, 'a'); // participant, leg A account
        rec.hash_h = hex::encode(h);
        rec.preimage = Some(hex::encode(s)); // learned from the UTXO leg B earlier
        rec.state = State::RedeemedB;
        engine.store.put(&rec).unwrap();

        // Claim: reveal s on the account leg A, record the claim txid; still
        // RedeemedB (completion gates on finality).
        let ev = engine.tick_one_inner(&rec).unwrap().expect("event");
        assert_eq!(ev.action, "account-redeem");
        let after = engine.store.get(&rec.swap_id).unwrap();
        assert_eq!(after.state, State::RedeemedB);
        assert!(after.final_txid.is_some());
        assert_eq!(mock.calls(), vec!["watch_for_reveal", "claim"]);

        // Complete: finality on the account leg-A claim → Completed + settled.
        let ev2 = engine.tick_one_inner(&after).unwrap().expect("event2");
        assert_eq!(ev2.action, "completed");
        let done = engine.store.get(&rec.swap_id).unwrap();
        assert_eq!(done.state, State::Completed);
        assert!(done.settled);
        assert_eq!(*mock.calls().last().unwrap(), "nurse");

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn initiator_refuses_account_leg_b_reveal_inside_the_s74_deadline() {
        // §7.4: within `reveal_margin` (+ skew) of T2 the initiator MUST NOT make
        // a fresh reveal on the account leg B — past it the counterparty can
        // refund leg B at T2 and still claim leg A with the revealed `s`. The
        // driver refuses (the mock's `claim` is NEVER called) and falls back to
        // reclaiming its own leg A (btc UTXO here) at T1 — which reaches the real
        // backend() lookup, failing only for lack of btc chain-data in the test.
        let (engine, dir) = engine_with("acct-claim-b-deadline", None);
        // leg A = btc (UTXO), leg B = usdt-tron (account): T2 = 1_900_000_000.
        let near_t2 = 1_900_000_000 - 100; // well inside the 2h + skew window
        let mock = SharedMock::install(near_t2);

        let seed = engine.store.seed().unwrap();
        let s = seed.preimage(crate::keys::DeriveScope(0), 0).unwrap();
        use bitcoin::hashes::{sha256, Hash};
        let mut rec = crate::account::sample_account_record_side(Some(0), 'b'); // leg B account
        rec.hash_h = hex::encode(sha256::Hash::hash(&s).to_byte_array());
        rec.state = State::FundedB;
        rec.htlc_a_txid = Some("77".repeat(32)); // her funded leg A (btc)
        rec.htlc_a_vout = Some(0);
        engine.store.put(&rec).unwrap();

        let err = engine.tick_one_inner(&rec).unwrap_err().to_string();
        assert!(
            err.contains("btc") && err.contains("backend"),
            "expected the leg-A (btc) refund fallback to reach backend(), got: {err}"
        );
        // The reveal was refused: only the idempotency probe ran, never `claim`.
        assert_eq!(mock.calls(), vec!["watch_for_reveal"]);
        assert_eq!(
            engine.store.get(&rec.swap_id).unwrap().state,
            State::FundedB
        );

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn initiator_adopts_account_leg_b_reveal_even_past_the_deadline() {
        // A reveal already on-chain is adopted REGARDLESS of the §7.4 deadline:
        // `s` is irreversibly public, so completing leg B beats abandoning it.
        let (engine, dir) = engine_with("acct-claim-b-adopt-late", None);
        let near_t2 = 1_900_000_000 - 100; // past the reveal deadline
        let mock = SharedMock::install(near_t2);

        let seed = engine.store.seed().unwrap();
        let s = seed.preimage(crate::keys::DeriveScope(0), 0).unwrap();
        use bitcoin::hashes::{sha256, Hash};
        mock.st.borrow_mut().revealed = Some(s); // reveal already on-chain

        let mut rec = crate::account::sample_account_record_side(Some(0), 'b');
        rec.hash_h = hex::encode(sha256::Hash::hash(&s).to_byte_array());
        rec.state = State::FundedB;
        engine.store.put(&rec).unwrap();

        let ev = engine.tick_one_inner(&rec).unwrap().expect("event");
        assert_eq!(ev.action, "account-redeem-adopt");
        assert_eq!(
            engine.store.get(&rec.swap_id).unwrap().state,
            State::RedeemedB
        );
        // Adopt bypasses the deadline: only the reveal probe ran, never `claim`.
        assert_eq!(mock.calls(), vec!["watch_for_reveal"]);

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn participant_adopts_an_existing_account_leg_a_claim() {
        // If leg A already shows our reveal (a crash after the claim broadcast
        // but before we persisted the txid), the driver adopts it as final — no
        // second claim, straight to Completed.
        let (engine, dir) = engine_with("acct-claim-a-adopt", None);
        let mock = SharedMock::install(1_000);

        use bitcoin::hashes::{sha256, Hash};
        let s = [0x5au8; 32];
        mock.st.borrow_mut().revealed = Some(s); // reveal already on-chain

        let mut rec = crate::account::sample_account_record_side(None, 'a');
        rec.hash_h = hex::encode(sha256::Hash::hash(&s).to_byte_array());
        rec.preimage = Some(hex::encode(s));
        rec.state = State::RedeemedB;
        engine.store.put(&rec).unwrap();

        let ev = engine.tick_one_inner(&rec).unwrap().expect("event");
        assert_eq!(ev.action, "completed");
        let done = engine.store.get(&rec.swap_id).unwrap();
        assert_eq!(done.state, State::Completed);
        assert!(done.settled);
        // Only the reveal probe ran — no claim, no nurse.
        assert_eq!(mock.calls(), vec!["watch_for_reveal"]);

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    // ---- 4b-3f-2: counterparty-funding verify advances the mixed swap --------
    #[cfg(feature = "account-coins")]
    #[test]
    fn participant_accepted_advances_to_funded_a_when_account_leg_a_is_final() {
        // Bob at Accepted, leg A = usdt-tron (account): once Alice's account leg A
        // is present AND solid-block-final he advances to FundedA (the next tick
        // funds his leg B). A single verify_funding probe, no funds moved.
        let (engine, dir) = engine_with("acct-accepted-verify-a", None);
        let mock = SharedMock::install(1_000);
        {
            let mut st = mock.st.borrow_mut();
            st.funded = Some(account_leg::FundingRef::Contract {
                contract: [9u8; 20],
                id: [7u8; 32],
                tx: None,
            });
            st.funding_final = true;
        }

        let mut rec = crate::account::sample_account_record_side(None, 'a'); // participant, leg A account
        rec.state = State::Accepted;
        engine.store.put(&rec).unwrap();

        let ev = engine.tick_one_inner(&rec).unwrap().expect("event");
        assert_eq!(ev.action, "funded-a");
        assert_eq!(
            engine.store.get(&rec.swap_id).unwrap().state,
            State::FundedA
        );
        assert_eq!(mock.calls(), vec!["verify_funding"]);

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn participant_accepted_holds_while_account_leg_a_not_final() {
        // Absent (or present-but-not-final) leg A keeps Bob at Accepted — nothing
        // locked on his side, so it is a quiet wait, not an advance.
        let (engine, dir) = engine_with("acct-accepted-hold-a", None);
        let mock = SharedMock::install(1_000); // funded = None ⇒ Absent

        let mut rec = crate::account::sample_account_record_side(None, 'a');
        rec.state = State::Accepted;
        engine.store.put(&rec).unwrap();

        assert!(engine.tick_one_inner(&rec).unwrap().is_none());
        assert_eq!(
            engine.store.get(&rec.swap_id).unwrap().state,
            State::Accepted
        );
        assert_eq!(mock.calls(), vec!["verify_funding"]);

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn initiator_funded_a_advances_to_funded_b_when_account_leg_b_is_final() {
        // Alice at FundedA, leg B = usdt-tron (account): once Bob's account leg B
        // is present AND final she advances to FundedB (the next tick reveals s).
        // The verify probe short-circuits before the leg-A refund fallback.
        let (engine, dir) = engine_with("acct-fundeda-verify-b", None);
        let mock = SharedMock::install(1_000);
        {
            let mut st = mock.st.borrow_mut();
            st.funded = Some(account_leg::FundingRef::Contract {
                contract: [9u8; 20],
                id: [7u8; 32],
                tx: None,
            });
            st.funding_final = true;
        }

        let mut rec = crate::account::sample_account_record_side(Some(0), 'b'); // initiator, leg B account
        rec.state = State::FundedA;
        engine.store.put(&rec).unwrap();

        let ev = engine.tick_one_inner(&rec).unwrap().expect("event");
        assert_eq!(ev.action, "funded-b");
        assert_eq!(
            engine.store.get(&rec.swap_id).unwrap().state,
            State::FundedB
        );
        assert_eq!(mock.calls(), vec!["verify_funding"]);

        super::clear_account_leg_hook();
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn early_v2_delivery_is_retryable_but_conflicting_delivery_is_permanent() {
        let (alice, ad) = engine_with("v2-reorder-alice", None);
        let (bob, bd) = engine_with("v2-reorder-bob", None);
        let rec = v2_record(&alice);
        let message = bob
            .signed_envelope(
                "funding_ready",
                &rec.swap_id,
                serde_json::json!({"chain":"b", "txid":"11".repeat(32), "vout":0}),
            )
            .unwrap();
        let early = alice.recv_adaptor(&message).unwrap_err();
        assert!(!is_permanent(&early));
        let mut signed = rec.clone();
        signed.state = AdaptorState::Signed;
        signed.counterparty_identity = Some(bob.identity().unwrap());
        alice.store.put_adaptor(&signed).unwrap();
        assert!(is_permanent(&alice.recv_adaptor(&message).unwrap_err()));
        std::fs::remove_dir_all(ad).ok();
        std::fs::remove_dir_all(bd).ok();
    }

    #[test]
    fn ambiguous_funding_cannot_be_aborted_by_timeout_or_rpc() {
        let (engine, dir) = engine_with("pending-fund-abort", None);
        let (record, _) = engine
            .offer(
                Network::Regtest,
                ("btcx".into(), 100),
                ("btc".into(), 100),
                1_700_000_002,
                1_700_000_001,
                None,
                None,
            )
            .unwrap();
        engine
            .store
            .meta_set(&format!("funding_attempt:{}:a", record.swap_id), "pending")
            .unwrap();
        assert!(engine.abort(&record.swap_id, "timeout").is_err());
        assert!(!engine.funding_wait_expired(&record));
        let _ = engine.tick();
        assert_eq!(
            engine.store.get(&record.swap_id).unwrap().state,
            record.state
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn funding_economics_match_offer_floor_and_fail_before_commitment() {
        let minimum = crate::swap::MIN_LEG_VALUE_SAT;
        assert!(Engine::check_funding_economics(minimum, 1000).is_ok());
        assert!(Engine::check_funding_economics(minimum - 1, 1000).is_err());
        assert!(Engine::check_funding_economics(199_999, 100_000).is_err());
        assert!(Engine::check_funding_economics(200_000, 100_000).is_ok());
        assert!(Engine::check_funding_economics(1, u64::MAX).is_err());
    }

    #[test]
    fn drive_rule_partitions_by_scope() {
        let (mut engine, dir) = engine_with("drive-rule", None);
        // A bare Engine::open is LEGACY (no machine.json) → drives everything,
        // so the unpartitioned single-machine path is unchanged.
        assert!(engine.machine_scope.is_legacy());
        assert!(engine.drives(0, false));
        assert!(engine.drives(0x1234_5678, false));
        // With a real machine scope: own-scope and adopted are driven; a foreign
        // scope (another machine's swap) is followed; a legacy (0) record is
        // foreign to a real machine.
        engine.machine_scope = crate::keys::DeriveScope(0xABCD);
        assert!(engine.drives(0xABCD, false), "own scope → driven");
        assert!(!engine.drives(0x1234, false), "foreign scope → followed");
        assert!(engine.drives(0x1234, true), "foreign but adopted → driven");
        assert!(
            !engine.drives(0, false),
            "legacy record on a real machine is foreign"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn two_machines_one_seed_partition_swaps() {
        // The core §1 property end-to-end: the SAME seed on two "machines"
        // (distinct scopes) building the SAME offer yields DISTINCT
        // swap_id / hash_h — so preimage/H, keys and relay coordinates never
        // collide — and each machine drives only its own, treating the other's
        // as foreign (followed, never driven).
        const MNEMONIC: &str =
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let mk = |tag: &str, scope: u64| {
            let dir = std::env::temp_dir().join(format!("libswap-mm-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let mut e = Engine::open(&dir, None, BTreeMap::new()).unwrap();
            e.store.import_seed(MNEMONIC, None).unwrap();
            e.machine_scope = crate::keys::DeriveScope(scope);
            (e, dir)
        };
        let (a, da) = mk("a", 0x1111_2222);
        let (b, db) = mk("b", 0x3333_4444);
        let mkoffer = |e: &Engine| {
            e.offer(
                Network::Regtest,
                ("btcx".into(), 100),
                ("btc".into(), 100),
                1_700_000_002,
                1_700_000_001,
                None,
                None,
            )
            .unwrap()
            .0
        };
        let ra = mkoffer(&a);
        let rb = mkoffer(&b);
        assert_ne!(ra.swap_id, rb.swap_id, "distinct swap_id per machine");
        assert_ne!(ra.hash_h, rb.hash_h, "distinct preimage/H per machine");
        assert_eq!(ra.derive_scope, 0x1111_2222);
        // Each machine drives its OWN swap, follows the other's.
        assert!(a.drives(ra.derive_scope, ra.adopted));
        assert!(
            !a.drives(rb.derive_scope, rb.adopted),
            "other machine's swap = followed"
        );
        assert!(b.drives(rb.derive_scope, rb.adopted));
        assert!(!b.drives(ra.derive_scope, ra.adopted));
        std::fs::remove_dir_all(&da).ok();
        std::fs::remove_dir_all(&db).ok();
    }

    #[test]
    fn funded_replay_does_not_regress_advanced_state() {
        // #176/#181 receive-side twin: a re-delivered `funded` (fresh gift-wrap
        // id, so event-id dedup can't catch it) for a leg that is already funded
        // must be an idempotent no-op — never drop FundedB back to FundedA, which
        // would re-arm the participant's auto-fund and risk a double-fund. The
        // guard short-circuits before any backend call, so this needs no chain.
        let (engine, dir) = engine_with("funded-replay", None);
        let (mut rec, _init) = engine
            .offer(
                Network::Regtest,
                ("btcx".into(), 1000),
                ("btc".into(), 1000),
                1_700_000_002,
                1_700_000_001,
                None,
                None,
            )
            .unwrap();

        // A counterparty keypair to sign the (replayed) funded message as the
        // pinned peer.
        let secp = bitcoin::secp256k1::Secp256k1::new();
        let cp_sk = bitcoin::secp256k1::SecretKey::from_slice(&[7u8; 32]).unwrap();
        let cp_kp = bitcoin::secp256k1::Keypair::from_secret_key(&secp, &cp_sk);
        let cp_x = cp_kp.x_only_public_key().0.to_string();

        // Drive the record to "both legs funded" by hand and persist it.
        let txid_a = "a".repeat(64);
        let txid_b = "b".repeat(64);
        rec.state = State::FundedB;
        rec.counterparty_identity = Some(cp_x.clone());
        rec.htlc_a_txid = Some(txid_a.clone());
        rec.htlc_a_vout = Some(0);
        rec.htlc_b_txid = Some(txid_b.clone());
        rec.htlc_b_vout = Some(1);
        engine.store.put(&rec).unwrap();

        // Replay the counterparty's leg-A `funded`.
        let mut env = Envelope {
            v: 1,
            msg_type: "funded".into(),
            swap_id: rec.swap_id.clone(),
            from: String::new(),
            body: serde_json::to_value(FundedBody {
                chain: "a".into(),
                txid: txid_a,
                vout: 0,
            })
            .unwrap(),
            sig: String::new(),
        };
        crate::messages::sign(&mut env, &cp_kp).unwrap();

        let out = engine.recv(&env).unwrap();
        assert_eq!(
            out.state,
            State::FundedB,
            "replayed funded(a) regressed an already-funded record"
        );
        assert_eq!(
            engine.store.get(&rec.swap_id).unwrap().state,
            State::FundedB,
            "persisted state regressed after a funded(a) replay"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn legacy_terminal_records_claimed_as_history() {
        // Upgrade regression (2026-07-09 field find): a machine's own
        // PRE-UPGRADE records carry derive_scope 0 → they read as foreign to
        // the freshly-scoped machine, vanish from the ledger, and — being
        // terminal — the follow evaluator queues them for purge: the user's
        // whole swap history self-deletes. The tick must instead CLAIM
        // terminal legacy records as local history (adopted=true), while an
        // ACTIVE legacy record stays takeover-gated (the real cross-machine
        // safety).
        let (mut engine, dir) = engine_with("legacy-claim", None);
        engine.machine_scope = crate::keys::DeriveScope(0xCCCC);
        let mk = |t1: u32| {
            engine
                .offer(
                    Network::Regtest,
                    ("btcx".into(), 100),
                    ("btc".into(), 100),
                    t1,
                    t1 - 1,
                    None,
                    None,
                )
                .unwrap()
                .0
        };
        let mut done = mk(1_700_000_002);
        done.derive_scope = 0; // pre-upgrade record
        done.state = State::Completed;
        engine.store.put(&done).unwrap();
        let mut live = mk(1_700_000_004);
        live.derive_scope = 0;
        engine.store.put(&live).unwrap();

        let events = engine.tick();
        assert!(
            events
                .iter()
                .any(|e| e.action == "legacy-history-claimed" && e.swap_id == done.swap_id),
            "claim event emitted"
        );
        let done = engine.store.get(&done.swap_id).unwrap();
        assert!(done.adopted, "terminal legacy record claimed as history");
        assert!(
            engine.drives(done.derive_scope, done.adopted),
            "claimed history is local (ledger-visible), not followed"
        );
        let live = engine.store.get(&live.swap_id).unwrap();
        assert!(
            !live.adopted,
            "ACTIVE legacy record stays confirm-gated (takeover)"
        );
        // Idempotent: a second tick claims nothing new.
        let again = engine.tick();
        assert!(
            !again.iter().any(|e| e.action == "legacy-history-claimed"),
            "claim is one-shot"
        );
        // And the follow belt never purges a legacy record either way.
        assert!(engine.follow_one(&live).unwrap().is_none());
        assert!(engine.store.get(&live.swap_id).is_ok());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn follow_evaluator_never_purges_without_backend() {
        // Safety default of the §5 follow evaluator: a followed record must
        // NEVER be purged (nor panic) when the chain can't be observed — a
        // lingering row is harmless, a wrongly-deleted one is not. Here there is
        // no backend configured, so the evaluator keeps the record.
        let (mut engine, dir) = engine_with("follow-safe", None);
        engine.machine_scope = crate::keys::DeriveScope(0xAAAA);
        let (mut rec, _) = engine
            .offer(
                Network::Regtest,
                ("btcx".into(), 100),
                ("btc".into(), 100),
                1_700_000_002,
                1_700_000_001,
                None,
                None,
            )
            .unwrap();
        // Re-stamp as ANOTHER machine's swap → this machine only follows it.
        rec.derive_scope = 0xBBBB;
        engine.store.put(&rec).unwrap();
        assert!(
            !engine.drives(rec.derive_scope, rec.adopted),
            "record is foreign"
        );
        let ev = engine.follow_one(&rec).unwrap();
        assert!(ev.is_none(), "no purge event without a backend");
        assert!(
            engine.store.get(&rec.swap_id).is_ok(),
            "followed record survives an unobservable tick"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Seal an encrypted-to-self snapshot blob exactly the way
    /// `publish_snapshot_body` does (#54/#163) — the shape `rescue_decode`
    /// expects back from the relays.
    fn sealed_snapshot(
        engine: &Engine,
        v: u64,
        swap_id: &str,
        record: serde_json::Value,
        next_index: u32,
    ) -> String {
        let body = serde_json::json!({ "v": v, "record": record, "next_index": next_index });
        let env = engine.signed_envelope("swapstate", swap_id, body).unwrap();
        let me = engine.identity().unwrap();
        crate::board::seal_envelope(&me, &env).unwrap()
    }

    #[test]
    fn foreign_snapshot_auto_imports_as_followed() {
        // #163: a foreign-scope snapshot imports as a FOLLOWED record with no
        // confirm — adopted forced false, never driven, counter untouched —
        // and a second scan is idempotent.
        let (mut engine, dir) = engine_with("follow-import", None);
        engine.machine_scope = crate::keys::DeriveScope(0xAAAA);
        let (mut rec, _) = engine
            .offer(
                Network::Regtest,
                ("btcx".into(), 100),
                ("btc".into(), 100),
                1_700_000_002,
                1_700_000_001,
                None,
                None,
            )
            .unwrap();
        // Rebuild the record as ANOTHER machine's: foreign scope, and adopted
        // stamped true in the snapshot (an adopter re-publishes as it drives) —
        // the import must clear it (§1: `adopted` never travels).
        engine.store.delete(&rec.swap_id).unwrap();
        rec.derive_scope = 0xBBBB;
        rec.adopted = true;
        let rec_json = serde_json::to_value(&rec).unwrap();
        // §1 invariant: snapshots never carry nonce secrets — only the record
        // (+ next_index), and no secnonce ever rides the record.
        assert!(
            !rec_json.to_string().contains("secnonce"),
            "snapshot record must never carry nonce secrets"
        );
        let blob = sealed_snapshot(&engine, 1, &rec.swap_id, rec_json, 999);
        let counter_before = engine.store.peek_next_swap_index().unwrap();

        let events = engine
            .follow_foreign_from_blobs(std::slice::from_ref(&blob))
            .unwrap();
        assert_eq!(events.len(), 1, "one followed-import event");
        assert_eq!(events[0].action, "followed-imported");
        assert_eq!(events[0].swap_id, rec.swap_id);
        let label = crate::machine::machine_label(crate::keys::DeriveScope(0xBBBB));
        assert!(
            events[0].detail.contains(&label),
            "event names the machine label: {}",
            events[0].detail
        );
        let got = engine.store.get(&rec.swap_id).unwrap();
        assert!(
            !got.adopted,
            "adopted forced false on import (never travels)"
        );
        assert_eq!(got.derive_scope, 0xBBBB, "originating scope preserved");
        assert!(
            !engine.drives(got.derive_scope, got.adopted),
            "followed = foreign and not adopted → never driven"
        );
        assert_eq!(
            engine.store.peek_next_swap_index().unwrap(),
            counter_before,
            "a foreign snapshot never raises OUR swap counter"
        );
        assert!(
            engine
                .store
                .nonce_session(&rec.swap_id, "redeem_a")
                .unwrap()
                .is_none(),
            "import creates no nonce sessions"
        );
        // Second scan: the record now exists locally → idempotent, no dup.
        let again = engine.follow_foreign_from_blobs(&[blob]).unwrap();
        assert!(again.is_empty(), "second scan imports nothing");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn foreign_v2_snapshot_auto_imports_as_followed() {
        // #163: same as the v1 case, through the adaptor (v2) store.
        let (mut engine, dir) = engine_with("follow-import-v2", None);
        engine.machine_scope = crate::keys::DeriveScope(0xAAAA);
        let mut rec = v2_record(&engine);
        engine.store.delete_adaptor(&rec.swap_id).unwrap();
        rec.derive_scope = 0xBBBB;
        rec.adopted = true;
        let blob = sealed_snapshot(
            &engine,
            2,
            &rec.swap_id,
            serde_json::to_value(&rec).unwrap(),
            999,
        );
        let events = engine.follow_foreign_from_blobs(&[blob]).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].action, "followed-imported");
        let got = engine.store.get_adaptor(&rec.swap_id).unwrap();
        assert!(!got.adopted, "adopted forced false on v2 import");
        assert!(!engine.drives(got.derive_scope, got.adopted));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn followed_v2_material_refreshes_from_a_later_signed_snapshot() {
        // A pre-sign (accept) import holds the scripts but not the adaptor
        // material — enough to observe/refund, not to COMPLETE. A later Signed
        // snapshot fills the material in (positive-only) so a takeover can finish
        // the swap — WITHOUT moving the chain-derived state.
        let (mut engine, dir) = engine_with("follow-material", None);
        engine.machine_scope = crate::keys::DeriveScope(0xAAAA);
        let mut rec = v2_record(&engine);
        engine.store.delete_adaptor(&rec.swap_id).unwrap();
        rec.derive_scope = 0xBBBB;
        rec.adopted = false;
        rec.state = AdaptorState::Accepted;
        rec.their_partial_a = None;
        rec.their_partial_b = None;
        rec.adaptor_sig_a = None;
        rec.adaptor_sig_b = None;
        let accept_blob = sealed_snapshot(
            &engine,
            2,
            &rec.swap_id,
            serde_json::to_value(&rec).unwrap(),
            0,
        );
        let ev = engine.follow_foreign_from_blobs(&[accept_blob]).unwrap();
        assert_eq!(ev[0].action, "followed-imported");
        assert!(
            engine
                .store
                .get_adaptor(&rec.swap_id)
                .unwrap()
                .adaptor_sig_b
                .is_none(),
            "no material from the pre-sign import"
        );

        // The owner's later Signed backup, carrying the material.
        let mut signed = rec.clone();
        signed.state = AdaptorState::Signed;
        signed.their_partial_a = Some("aa".into());
        signed.their_partial_b = Some("bb".into());
        signed.adaptor_sig_a = Some("cc".into());
        signed.adaptor_sig_b = Some("dd".into());
        let signed_blob = sealed_snapshot(
            &engine,
            2,
            &rec.swap_id,
            serde_json::to_value(&signed).unwrap(),
            1,
        );
        let ev2 = engine.follow_foreign_from_blobs(&[signed_blob]).unwrap();
        assert_eq!(ev2.len(), 1);
        assert_eq!(ev2[0].action, "followed-material-refreshed");
        let refreshed = engine.store.get_adaptor(&rec.swap_id).unwrap();
        assert_eq!(
            refreshed.adaptor_sig_b.as_deref(),
            Some("dd"),
            "material filled from the Signed backup"
        );
        assert_eq!(refreshed.their_partial_a.as_deref(), Some("aa"));
        assert_eq!(
            refreshed.state,
            AdaptorState::Accepted,
            "STATE stays chain-derived — never taken from the snapshot"
        );

        // Idempotent: re-seeing the pre-sign snapshot (no material) does nothing.
        let accept_again = sealed_snapshot(
            &engine,
            2,
            &rec.swap_id,
            serde_json::to_value(&rec).unwrap(),
            0,
        );
        assert!(engine
            .follow_foreign_from_blobs(&[accept_again])
            .unwrap()
            .is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn own_scope_legacy_and_terminal_snapshots_never_auto_import() {
        // #163: only FOREIGN NONZERO scopes auto-follow. Own-scope stays the
        // confirm-gated #54 self-rescue; legacy (0) is foreign to everyone and
        // stays gated; terminal snapshots never import; and a LEGACY machine
        // scope (unpartitioned engine) imports nothing — it would auto-DRIVE.
        let (mut engine, dir) = engine_with("follow-gates", None);
        engine.machine_scope = crate::keys::DeriveScope(0xAAAA);
        let mk = |t1: u32| {
            engine
                .offer(
                    Network::Regtest,
                    ("btcx".into(), 100),
                    ("btc".into(), 100),
                    t1,
                    t1 - 1,
                    None,
                    None,
                )
                .unwrap()
                .0
        };
        // Own scope (0xAAAA — what offer() stamped).
        let own = mk(1_700_000_002);
        engine.store.delete(&own.swap_id).unwrap();
        let own_blob = sealed_snapshot(
            &engine,
            1,
            &own.swap_id,
            serde_json::to_value(&own).unwrap(),
            0,
        );
        // Legacy scope 0.
        let mut legacy = mk(1_700_000_004);
        engine.store.delete(&legacy.swap_id).unwrap();
        legacy.derive_scope = 0;
        let legacy_blob = sealed_snapshot(
            &engine,
            1,
            &legacy.swap_id,
            serde_json::to_value(&legacy).unwrap(),
            0,
        );
        // Foreign but terminal.
        let mut done = mk(1_700_000_006);
        engine.store.delete(&done.swap_id).unwrap();
        done.derive_scope = 0xBBBB;
        done.state = State::Completed;
        let done_blob = sealed_snapshot(
            &engine,
            1,
            &done.swap_id,
            serde_json::to_value(&done).unwrap(),
            0,
        );
        let blobs = vec![own_blob, legacy_blob, done_blob];
        let events = engine.follow_foreign_from_blobs(&blobs).unwrap();
        assert!(events.is_empty(), "nothing auto-imports: {events:?}");
        assert!(
            engine.store.get(&own.swap_id).is_err(),
            "own-scope stays gated"
        );
        assert!(
            engine.store.get(&legacy.swap_id).is_err(),
            "legacy stays gated"
        );
        assert!(
            engine.store.get(&done.swap_id).is_err(),
            "terminal never imports"
        );
        // A LEGACY machine scope drives everything → auto-import would
        // auto-drive with no confirm; the scan must skip every snapshot.
        let mut foreign = mk(1_700_000_008);
        engine.store.delete(&foreign.swap_id).unwrap();
        foreign.derive_scope = 0xBBBB;
        let foreign_blob = sealed_snapshot(
            &engine,
            1,
            &foreign.swap_id,
            serde_json::to_value(&foreign).unwrap(),
            0,
        );
        engine.machine_scope = crate::keys::DeriveScope::LEGACY;
        let events = engine.follow_foreign_from_blobs(&[foreign_blob]).unwrap();
        assert!(events.is_empty(), "legacy machine scope imports nothing");
        assert!(engine.store.get(&foreign.swap_id).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn followed_record_ignores_inbound_and_refuses_funding() {
        // §2: a FOLLOWED record ignores inbound protocol messages (a follower
        // advances by chain only) and can never fund — the two holes that
        // would let a same-seed standby double-fund the owner's swap (found
        // live by the e2e rescue harness, 2026-07-10). Both gates key on the
        // drive rule, so the SAME record processes messages and funds again
        // once taken over.
        let (mut alice, ad) = engine_with("follow-inbound-alice", None);
        let (bob, bd) = engine_with("follow-inbound-bob", None);
        alice.machine_scope = crate::keys::DeriveScope(0xAAAA);
        let (mut rec, _) = alice
            .offer(
                Network::Regtest,
                ("btcx".into(), 100),
                ("btc".into(), 100),
                1_700_000_002,
                1_700_000_001,
                None,
                None,
            )
            .unwrap();
        rec.derive_scope = 0xBBBB; // another machine's swap → followed
        alice.store.put(&rec).unwrap();
        let state_before = alice.store.get(&rec.swap_id).unwrap().state;
        // Inbound protocol message for the followed swap → consumed + ignored,
        // record untouched.
        let env = bob
            .signed_envelope("funded", &rec.swap_id, serde_json::json!({}))
            .unwrap();
        let ev = alice.handle_relay_envelope(&env).unwrap().unwrap();
        assert_eq!(ev.action, "follow-ignored", "{ev:?}");
        assert_eq!(
            alice.store.get(&rec.swap_id).unwrap().state,
            state_before,
            "inbound message must not mutate a followed record"
        );
        // Funding a followed record is refused at the fund() belt.
        let err = alice.fund(&rec.swap_id).unwrap_err().to_string();
        assert!(err.contains("another machine"), "{err}");
        // Taken over → driven: the gates open (fund now fails on STATE, not
        // on the drive rule — the record is Created, not Accepted).
        alice.take_over_swap(&rec.swap_id).unwrap();
        let err = alice.fund(&rec.swap_id).unwrap_err().to_string();
        assert!(!err.contains("another machine"), "{err}");
        // And the v2 belt: a followed adaptor record refuses adaptor_fund.
        let mut v2 = v2_record(&alice);
        v2.derive_scope = 0xBBBB;
        alice.store.put_adaptor(&v2).unwrap();
        let err = alice.adaptor_fund(&v2.swap_id).unwrap_err().to_string();
        assert!(err.contains("another machine"), "{err}");
        std::fs::remove_dir_all(&ad).ok();
        std::fs::remove_dir_all(&bd).ok();
    }

    #[test]
    fn takeover_drops_a_followed_terminal_no_settlement_backs() {
        // A followed record shows `Refunded` as soon as EITHER leg is refunded.
        // Adopted as-is it would sit in the "nurse our own refund" arm with
        // nothing to nurse while our own leg stays locked; the takeover drops
        // it to what the funding pointers prove.
        let (engine, dir) = engine_with("takeover-display-terminal", None);
        let (mut rec, _) = engine
            .offer(
                Network::Regtest,
                ("btcx".into(), 100),
                ("btc".into(), 100),
                1_700_000_002,
                1_700_000_001,
                None,
                None,
            )
            .unwrap();
        let txid = "11".repeat(32);
        for shown in [State::Refunded, State::Completed] {
            let mut r = rec.clone();
            r.state = shown;
            Engine::drop_followed_terminal_v1(&mut r);
            assert_eq!(r.state, State::Accepted, "nothing funded: {shown:?}");
            r.state = shown;
            r.htlc_a_txid = Some(txid.clone());
            Engine::drop_followed_terminal_v1(&mut r);
            assert_eq!(r.state, State::FundedA, "{shown:?}");
            r.state = shown;
            r.htlc_b_txid = Some(txid.clone());
            Engine::drop_followed_terminal_v1(&mut r);
            assert_eq!(r.state, State::FundedB, "{shown:?}");
        }
        // Our OWN settlement — a recorded transaction, or a latched loss — and
        // every in-flight state are left alone.
        rec.htlc_a_txid = Some(txid.clone());
        rec.htlc_b_txid = Some(txid.clone());
        let mut own = rec.clone();
        own.state = State::Refunded;
        own.final_txid = Some(txid.clone());
        Engine::drop_followed_terminal_v1(&mut own);
        assert_eq!(own.state, State::Refunded);
        let mut lost = rec.clone();
        lost.state = State::Refunded;
        lost.settled = true;
        Engine::drop_followed_terminal_v1(&mut lost);
        assert_eq!(lost.state, State::Refunded);
        for live in [State::Aborted, State::RedeemedB, State::FundedA] {
            let mut r = rec.clone();
            r.state = live;
            Engine::drop_followed_terminal_v1(&mut r);
            assert_eq!(r.state, live);
        }

        // v2: `Signed` is exactly "both adaptor signatures assembled".
        let mut v2 = v2_record(&engine);
        v2.final_txid_a = None;
        v2.final_txid_b = None;
        v2.settled = false;
        v2.adaptor_sig_a = None;
        v2.adaptor_sig_b = None;
        v2.state = AdaptorState::Refunded;
        Engine::drop_followed_terminal_v2(&mut v2);
        assert_eq!(v2.state, AdaptorState::Accepted);
        v2.state = AdaptorState::Completed;
        v2.adaptor_sig_a = Some("aa".into());
        v2.adaptor_sig_b = Some("bb".into());
        Engine::drop_followed_terminal_v2(&mut v2);
        assert_eq!(v2.state, AdaptorState::Signed);
        v2.state = AdaptorState::Refunded;
        v2.final_txid_a = Some(txid);
        Engine::drop_followed_terminal_v2(&mut v2);
        assert_eq!(v2.state, AdaptorState::Refunded, "our own refund stands");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn purged_foreign_memo_blocks_reimport() {
        // §5: a follow-purged swap's lingering relay snapshot must not churn
        // back in — the `purged_foreign:` memo counts as "already have".
        let (mut engine, dir) = engine_with("follow-purged", None);
        engine.machine_scope = crate::keys::DeriveScope(0xAAAA);
        let (mut rec, _) = engine
            .offer(
                Network::Regtest,
                ("btcx".into(), 100),
                ("btc".into(), 100),
                1_700_000_002,
                1_700_000_001,
                None,
                None,
            )
            .unwrap();
        engine.store.delete(&rec.swap_id).unwrap();
        rec.derive_scope = 0xBBBB;
        let blob = sealed_snapshot(
            &engine,
            1,
            &rec.swap_id,
            serde_json::to_value(&rec).unwrap(),
            0,
        );
        engine
            .store
            .meta_set(&format!("{PURGED_FOREIGN_PREFIX}{}", rec.swap_id), "1")
            .unwrap();
        let events = engine.follow_foreign_from_blobs(&[blob]).unwrap();
        assert!(events.is_empty(), "purged memo blocks the re-import");
        assert!(engine.store.get(&rec.swap_id).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    fn offer_on(engine: &Engine, network: Network, t1: u32, t2: u32) -> Result<()> {
        engine
            .offer(
                network,
                ("btcx".into(), 100),
                ("btc".into(), 100),
                t1,
                t2,
                None,
                None,
            )
            .map(|_| ())
    }

    #[test]
    fn board_offers_default_to_htlc() {
        // The suite defaults to v1 (HTLC) whenever the pair supports it — every
        // network, including Taproot↔Taproot pairs. v2 is opt-in, not the default.
        assert_eq!(
            board_offer_protocol("btcx", "btc", Network::Regtest),
            "pact-htlc-v1"
        );
        assert_eq!(
            board_offer_protocol("btcx", "btc", Network::Testnet),
            "pact-htlc-v1"
        );
        assert_eq!(
            board_offer_protocol("btcx", "btc", Network::Mainnet),
            "pact-htlc-v1"
        );
        assert_eq!(
            board_offer_protocol("btcx", "doge", Network::Regtest),
            "pact-htlc-v1"
        );

        // …but opting into v2 is allowed for a Taproot pair on every network now
        // that v2+ is mainnet-enabled (resolve_offer_protocol relies on this).
        // A pair without Taproot on both legs still can't run v2.
        assert!(adaptor_offer_allowed("btcx", "btc", Network::Regtest));
        assert!(adaptor_offer_allowed("btcx", "btc", Network::Testnet));
        assert!(adaptor_offer_allowed("btcx", "btc", Network::Mainnet));
        assert!(!adaptor_offer_allowed("btcx", "doge", Network::Regtest));
    }

    #[test]
    fn adaptor_handshake_v2_routes_and_agrees() {
        use crate::adaptor_swap::AdaptorSwapParams;
        use crate::params::BTCX_REGTEST;
        use bitcoin::secp256k1::{PublicKey, Secp256k1};
        use bitcoin::XOnlyPublicKey;

        let (alice, ad) = engine_with("v2-alice", None);
        let (bob, bd) = engine_with("v2-bob", None);
        let now = local_now() as u32;
        let (t1, t2) = (now + 40_000, now + 20_000);

        let (_arec, init) = alice
            .adaptor_init(
                Network::Regtest,
                ("btcx".into(), 50_000_000),
                ("btc".into(), 100_000),
                t1,
                t2,
            )
            .unwrap();
        let ib: crate::messages::InitV2Body = serde_json::from_value(init.body.clone()).unwrap();
        assert_eq!(init.msg_type, "init");
        assert_eq!(ib.protocol, "pact-htlc-v2");

        let (_brec, accept) = bob.adaptor_accept(&init).unwrap();
        let ab: crate::messages::AcceptV2Body =
            serde_json::from_value(accept.body.clone()).unwrap();

        // Both sides reconstruct identical legs from the exchanged keys.
        let secp = Secp256k1::new();
        let params = AdaptorSwapParams {
            amount_a: ib.amount_a,
            amount_b: ib.amount_b,
            t1: ib.t1,
            t2: ib.t2,
            alice_swap_a: ib.alice_swap_a.parse::<PublicKey>().unwrap(),
            alice_swap_b: ib.alice_swap_b.parse::<PublicKey>().unwrap(),
            bob_swap_a: ab.bob_swap_a.parse::<PublicKey>().unwrap(),
            bob_swap_b: ab.bob_swap_b.parse::<PublicKey>().unwrap(),
            alice_refund_a: ib.alice_refund_a.parse::<XOnlyPublicKey>().unwrap(),
            bob_refund_b: ab.bob_refund_b.parse::<XOnlyPublicKey>().unwrap(),
            adaptor_point: ib.adaptor_point.parse::<PublicKey>().unwrap(),
        };
        params.validate_structure().unwrap();
        assert!(params
            .leg_a(&secp)
            .unwrap()
            .address(&secp, &BTCX_REGTEST)
            .unwrap()
            .starts_with("rpocx1p"));

        // Protocol gate: a v1 `offer` init must be rejected by adaptor_accept.
        let (_rec, v1_init) = alice
            .offer(
                Network::Regtest,
                ("btcx".into(), 100),
                ("btc".into(), 100),
                t1,
                t2,
                None,
                None,
            )
            .unwrap();
        assert!(bob.adaptor_accept(&v1_init).is_err());

        // Mainnet v2+ is enabled now (ADAPTOR_MAINNET_ENABLED) — init succeeds.
        assert!(alice
            .adaptor_init(
                Network::Mainnet,
                ("btcx".into(), 50_000_000),
                ("btc".into(), 100_000),
                t1,
                t2
            )
            .is_ok());

        std::fs::remove_dir_all(&ad).ok();
        std::fs::remove_dir_all(&bd).ok();
    }

    #[test]
    fn per_coin_confirmation_depth_overrides_default() {
        let (mut engine, dir) = engine_with("confs", None);
        let btc = ChainRef {
            coin_id: "btc".into(),
            network: Network::Regtest,
        };
        // No override → the network/spacing default (regtest = 1).
        assert_eq!(engine.confirmations_for(&btc).unwrap(), 1);
        // An explicit per-coin depth wins.
        engine.coin_confirmations.insert("btc".into(), 4);
        assert_eq!(engine.confirmations_for(&btc).unwrap(), 4);
        // The view reports (effective, default, min) for the setup UI.
        assert_eq!(
            engine
                .coin_confirmations_view(Network::Regtest, "btc")
                .unwrap(),
            (4, 1, 1)
        );
        // A bogus 0 is clamped up to a safe floor of 1 (never "act on 0 confs").
        engine.coin_confirmations.insert("btc".into(), 0);
        assert_eq!(engine.confirmations_for(&btc).unwrap(), 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn adaptor_records_carry_per_coin_confirmation_depth() {
        // Depth is local safety policy: each party sets N_a/N_b from its OWN
        // coin config, so the two records can differ and need no wire exchange.
        let (mut alice, ad) = engine_with("v2-confs-alice", None);
        let (mut bob, bd) = engine_with("v2-confs-bob", None);
        alice.coin_confirmations.insert("btc".into(), 5);
        bob.coin_confirmations.insert("btcx".into(), 7);
        let now = local_now() as u32;
        let (t1, t2) = (now + 40_000, now + 20_000);
        let (arec, init) = alice
            .adaptor_init(
                Network::Regtest,
                ("btcx".into(), 50_000_000),
                ("btc".into(), 100_000),
                t1,
                t2,
            )
            .unwrap();
        // chain_a = pocx (regtest default 1), chain_b = btc (Alice's override 5).
        assert_eq!((arec.n_a, arec.n_b), (1, 5));
        let (brec, accept) = bob.adaptor_accept(&init).unwrap();
        // Bob resolves from his config: pocx override 7, btc default 1.
        assert_eq!((brec.n_a, brec.n_b), (7, 1));
        // rc12 recut: the depths are also EXCHANGED as advisory display
        // values — Bob's record knows Alice's, and once Alice processes the
        // accept her record knows Bob's. Gates keep using own values.
        assert_eq!((brec.their_n_a, brec.their_n_b), (Some(1), Some(5)));
        let arec2 = alice.recv_adaptor(&accept).unwrap();
        assert_eq!((arec2.n_a, arec2.n_b), (1, 5), "own gates unchanged");
        assert_eq!((arec2.their_n_a, arec2.their_n_b), (Some(7), Some(1)));

        // No backward compat: record fields are required — a blob missing one
        // (e.g. a pre-depth record without n_a) no longer silently defaults, it
        // fails to load. A full record round-trips.
        let full = serde_json::to_value(&arec).unwrap();
        assert!(serde_json::from_value::<crate::store::AdaptorSwapRecord>(full.clone()).is_ok());
        let mut v = full;
        v.as_object_mut().unwrap().remove("n_a");
        assert!(
            serde_json::from_value::<crate::store::AdaptorSwapRecord>(v).is_err(),
            "a record missing a required field must not deserialize"
        );

        std::fs::remove_dir_all(&ad).ok();
        std::fs::remove_dir_all(&bd).ok();
    }

    #[test]
    fn confirmations_clamp_into_spec_band_on_mainnet() {
        // rc12 recut: floor 2 / cap = chain default on mainnet — a config
        // outside the band CLAMPS instead of poisoning every future
        // handshake (the 2026-07-08 incident: btc=2 under the old ≥6 floor).
        let (mut engine, dir) = engine_with("confs-band", None);
        let btc = ChainRef {
            coin_id: "btc".into(),
            network: Network::Mainnet,
        };
        let btcx = ChainRef {
            coin_id: "btcx".into(),
            network: Network::Mainnet,
        };
        // In-band values stand as configured (2 is legal now).
        engine.coin_confirmations.insert("btc".into(), 2);
        assert_eq!(engine.confirmations_for(&btc).unwrap(), 2);
        // Below the floor → raised to 2; above the default → capped at it.
        engine.coin_confirmations.insert("btc".into(), 1);
        assert_eq!(engine.confirmations_for(&btc).unwrap(), 2);
        engine.coin_confirmations.insert("btc".into(), 50);
        assert_eq!(engine.confirmations_for(&btc).unwrap(), 6);
        engine.coin_confirmations.insert("btcx".into(), 50);
        assert_eq!(engine.confirmations_for(&btcx).unwrap(), 10);
        // The listcoins view exposes (effective, default==max, min).
        assert_eq!(
            engine
                .coin_confirmations_view(Network::Mainnet, "btc")
                .unwrap(),
            (6, 6, 2)
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn out_of_band_advisory_depth_is_rejected_permanently() {
        // A peer advertising a depth outside [2, default] is a foreseeable
        // liveness stall — the participant refuses the init up-front, tagged
        // permanent so the relay loop fails fast instead of retrying 10×.
        let (alice, ad) = engine_with("v2-band-alice", None);
        let (bob, bd) = engine_with("v2-band-bob", None);
        let now = local_now() as u32;
        // A valid mainnet profile: T2 = now+12h, T1 = now+24h.
        let (t1, t2) = (now + 24 * 3600, now + 12 * 3600);
        let (_arec, init) = alice
            .adaptor_init(
                Network::Mainnet,
                ("btcx".into(), 50_000_000),
                ("btc".into(), 100_000),
                t1,
                t2,
            )
            .unwrap();
        // Sanity: the honest init passes.
        assert!(bob.adaptor_accept(&init).is_ok());

        // Tamper the advisory N_A to 50 (> btcx cap 10) and re-sign as Alice
        // (the signature is over the body, so tampering must re-sign).
        let mut evil = init.clone();
        evil.body["n_a"] = serde_json::json!(50u32);
        messages::sign(
            &mut evil,
            &alice.store.seed().unwrap().identity_keypair().unwrap(),
        )
        .unwrap();
        let err = bob.adaptor_accept(&evil).unwrap_err();
        assert!(is_permanent(&err), "band violation must be permanent");
        assert!(
            format!("{err:#}").contains("advisory N_A"),
            "error names the offending value: {err:#}"
        );

        // A wire-epoch mismatch fails the same way — loud and permanent.
        let mut old_peer = init.clone();
        old_peer.body["wire"] = serde_json::json!(2u32);
        messages::sign(
            &mut old_peer,
            &alice.store.seed().unwrap().identity_keypair().unwrap(),
        )
        .unwrap();
        let err = bob.adaptor_accept(&old_peer).unwrap_err();
        assert!(is_permanent(&err), "wire mismatch must be permanent");
        assert!(
            format!("{err:#}").contains("compatible releases"),
            "error tells the user to update: {err:#}"
        );

        std::fs::remove_dir_all(&ad).ok();
        std::fs::remove_dir_all(&bd).ok();
    }

    #[test]
    fn v1_taker_derives_own_depths_and_stores_makers_as_advisory() {
        // rc12 recut: the v1 taker no longer adopts the maker's n_a/n_b from
        // the init body — it derives its own from local config (per-side
        // ownership, matching v2) and keeps the maker's as display advisory.
        let (alice, ad) = engine_with("v1-perside-alice", None);
        let (mut bob, bd) = engine_with("v1-perside-bob", None);
        bob.coin_confirmations.insert("btcx".into(), 4);
        let now = local_now() as u32;
        let (t1, t2) = (now + 40_000, now + 20_000);
        let (arec, init) = alice
            .offer(
                Network::Regtest,
                ("btcx".into(), 50_000_000),
                ("btc".into(), 100_000),
                t1,
                t2,
                None,
                None,
            )
            .unwrap();
        // Alice (regtest defaults): 1/1.
        assert_eq!((arec.n_a, arec.n_b), (1, 1));
        let (brec, accept) = bob.accept(&init).unwrap();
        // Bob derives his OWN: btcx override 4, btc default 1 — NOT the
        // maker's body values — and stores Alice's as advisory.
        assert_eq!((brec.n_a, brec.n_b), (4, 1));
        assert_eq!((brec.their_n_a, brec.their_n_b), (Some(1), Some(1)));
        // Alice learns Bob's depths from the accept.
        let arec2 = alice.recv(&accept).unwrap();
        assert_eq!((arec2.their_n_a, arec2.their_n_b), (Some(4), Some(1)));
        std::fs::remove_dir_all(&ad).ok();
        std::fs::remove_dir_all(&bd).ok();
    }

    /// Full v2 handshake LIFECYCLE through persistence, two engines in-process
    /// (no chain backend): init -> accept -> funding_ready (simulated outpoints)
    /// -> nonces -> partial_sigs -> assemble, reaching `Signed` with verified
    /// adaptor signatures on both legs.
    #[test]
    fn adaptor_lifecycle_handshake_to_signed() {
        let (alice, ad) = engine_with("v2-lc-alice", None);
        let (bob, bd) = engine_with("v2-lc-bob", None);
        let now = local_now() as u32;
        let (t1, t2) = (now + 40_000, now + 20_000);

        // init / accept.
        let (arec, init) = alice
            .adaptor_init(
                Network::Regtest,
                ("btcx".into(), 50_000_000),
                ("btc".into(), 100_000),
                t1,
                t2,
            )
            .unwrap();
        let id = arec.swap_id.clone();
        let (_brec, accept) = bob.adaptor_accept(&init).unwrap();
        alice.recv_adaptor(&accept).unwrap();
        assert_eq!(
            alice.store.get_adaptor(&id).unwrap().state,
            AdaptorState::Accepted
        );

        // funding_ready: Alice funds A (pocx), Bob funds B (btc) — simulated
        // outpoints (the chain-free recorder; adaptor_fund would wallet_send).
        let fa = alice
            .adaptor_funding_ready(&id, &"aa".repeat(32), 0)
            .unwrap();
        let fb = bob.adaptor_funding_ready(&id, &"bb".repeat(32), 1).unwrap();
        bob.recv_adaptor(&fa).unwrap();
        alice.recv_adaptor(&fb).unwrap();

        // nonces, then partial sigs.
        let na = alice.adaptor_nonces(&id).unwrap();
        let nb = bob.adaptor_nonces(&id).unwrap();
        bob.recv_adaptor(&na).unwrap();
        alice.recv_adaptor(&nb).unwrap();

        let pa = alice.adaptor_sign(&id).unwrap();
        let pb = bob.adaptor_sign(&id).unwrap();
        bob.recv_adaptor(&pa).unwrap();
        alice.recv_adaptor(&pb).unwrap();

        // Both assemble identical, valid adaptor signatures and reach Signed.
        let ar = alice.adaptor_assemble(&id).unwrap();
        let br = bob.adaptor_assemble(&id).unwrap();
        assert_eq!(ar.state, AdaptorState::Signed);
        assert_eq!(br.state, AdaptorState::Signed);
        assert!(ar.adaptor_sig_a.is_some() && ar.adaptor_sig_b.is_some());
        // Both parties derived the SAME aggregate adaptor signatures.
        assert_eq!(ar.adaptor_sig_a, br.adaptor_sig_a);
        assert_eq!(ar.adaptor_sig_b, br.adaptor_sig_b);

        // Adversarial replays cannot alter a signed commitment or reset its record.
        let before = serde_json::to_value(&br).unwrap();
        for original in [&fa, &na, &pa] {
            bob.recv_adaptor(original).unwrap();
        }
        assert_eq!(
            serde_json::to_value(bob.store.get_adaptor(&id).unwrap()).unwrap(),
            before
        );
        for (chain, txid) in [("b", "cc".repeat(32)), ("a", "dd".repeat(32))] {
            let forged = alice
                .signed_envelope(
                    "funding_ready",
                    &id,
                    serde_json::json!({"chain": chain, "txid": txid, "vout": 0}),
                )
                .unwrap();
            assert!(bob.recv_adaptor(&forged).is_err());
        }
        assert!(bob.adaptor_accept(&init).is_err());
        assert!(bob.adaptor_funding_ready(&id, &"ee".repeat(32), 0).is_err());
        assert_eq!(
            serde_json::to_value(bob.store.get_adaptor(&id).unwrap()).unwrap(),
            before
        );
        for kind in ["nonces", "partial_sigs"] {
            let mut body = if kind == "nonces" {
                na.body.clone()
            } else {
                pa.body.clone()
            };
            for val in body.as_object_mut().unwrap().values_mut() {
                *val = serde_json::json!("00");
            }
            let forged = alice.signed_envelope(kind, &id, body).unwrap();
            assert!(bob.recv_adaptor(&forged).is_err());
        }

        std::fs::remove_dir_all(&ad).ok();
        std::fs::remove_dir_all(&bd).ok();
    }

    #[test]
    fn maker_signed_phase_tracks_observation_not_txid_presence() {
        use MakerSignedPhase::*;
        // Regression for the "Both locked / Their lock confirming · 0/10" bug:
        // leg B's funding txid is BUILT at accept, so it is always present by
        // `Signed`. The phase must be chosen from OBSERVATION of the output, so
        // the maker's display walks: our leg A confirming → awaiting the taker's
        // lock → their lock confirming — never jumping straight to `their_lock`
        // (which narrate() renders as a false "Both locked") before leg B is
        // actually broadcast.

        // Leg B not observed (never broadcast) while our leg A buries toward
        // n_a: this is the exact live-swap state the user hit — must be
        // `our_lock`, NOT `their_lock`. (n_a = 6 on mainnet BTC → "Your lock
        // confirming · 0/6".)
        assert_eq!(maker_signed_phase(None, Some(0), 6), OurLockA);
        assert_eq!(maker_signed_phase(None, Some(5), 6), OurLockA);

        // Our leg A is n_a-deep but leg B still isn't observed: we're genuinely
        // waiting on the taker to broadcast → an honest liveness wait.
        assert_eq!(maker_signed_phase(None, Some(6), 6), AwaitingLock);
        assert_eq!(maker_signed_phase(None, Some(9), 6), AwaitingLock);

        // Leg B observed from FIRST SIGHTING — the mempool (0 confs) counts:
        // v1's maker flips on the taker's `funded` message at broadcast time, so
        // gating v2 on the first confirmation made it lag v1 by exactly one
        // block ("Their lock confirming · 0/10" was skipped).
        assert_eq!(maker_signed_phase(Some(0), Some(6), 6), TheirLockB);
        assert_eq!(maker_signed_phase(Some(1), Some(6), 6), TheirLockB);
        assert_eq!(maker_signed_phase(Some(3), Some(6), 6), TheirLockB);
        // Even if our leg A were somehow shallow, an observed leg B wins.
        assert_eq!(maker_signed_phase(Some(0), Some(0), 6), TheirLockB);

        // No leg-A funding recorded yet → pre-lock liveness wait (no anchor).
        assert_eq!(maker_signed_phase(None, None, 6), AwaitingLockUnanchored);
    }

    #[test]
    fn mainnet_allowed_after_audit_gate_lifted() {
        // Mainnet was refused pending external review; with the protocol + impl
        // under audit the gate is lifted, so a valid-profile v1 offer now
        // succeeds entirely offline (like testnet/regtest).
        let (engine, dir) = engine_with("mainnet", Some("pw"));
        let now = local_now() as u32;
        let (record, _) = engine
            .offer(
                Network::Mainnet,
                ("btcx".into(), 100),
                ("btc".into(), 100),
                now + 10 * 3600,
                now + 5 * 3600,
                None,
                None,
            )
            .expect("mainnet v1 offer is now permitted (audit gate lifted)");
        assert_eq!(record.chain_a.network, Network::Mainnet);
        assert_eq!((record.n_a, record.n_b), (10, 6));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn action_margins_zero_on_regtest_spec_values_otherwise() {
        // Regtest is exempt (§7.5) so the e2e suite drives swaps in seconds.
        assert_eq!(action_margins(Network::Regtest), (0, 0, 0));
        // Mainnet/testnet carry the normative §7.4 lead-times: 3h fund,
        // 2h reveal, 1h redeem-A.
        assert_eq!(action_margins(Network::Mainnet), (3 * 3600, 2 * 3600, 3600));
        assert_eq!(action_margins(Network::Testnet), (3 * 3600, 2 * 3600, 3600));
    }

    #[test]
    fn deadline_clock_is_conservative_off_regtest() {
        // Regtest keeps the historical pure-MTP behaviour (the chain MTP starts
        // at the 2011 genesis time and the suite relies on that lag).
        assert_eq!(deadline_clock(Network::Regtest, 5_000, 1_000), 1_000);
        // Elsewhere we take the LATER of wall clock and chain MTP, so neither a
        // lagging chain nor a slow local clock pushes us past a deadline.
        assert_eq!(deadline_clock(Network::Mainnet, 5_000, 1_000), 5_000);
        assert_eq!(deadline_clock(Network::Mainnet, 1_000, 5_000), 5_000);
    }

    #[test]
    fn action_safe_enforces_margin_before_deadline() {
        let t2: u32 = 1_780_000_000;
        let reveal = 2 * 3600;
        // Comfortably before T2 − 2h: safe to reveal.
        assert!(action_safe(u64::from(t2) - 3 * 3600, reveal, t2));
        // Exactly at the deadline (now + margin == T2): NOT safe (strict <).
        assert!(!action_safe(u64::from(t2) - reveal, reveal, t2));
        // Inside the 2h window: refused.
        assert!(!action_safe(u64::from(t2) - 3600, reveal, t2));
        // Regtest margin 0 collapses to the old "now < deadline" rule.
        assert!(action_safe(u64::from(t2) - 1, 0, t2));
        assert!(!action_safe(u64::from(t2), 0, t2));
    }

    #[test]
    fn redeem_conf_target_escalates_as_deadline_nears() {
        // #47/#48 (+2026-07-21 field retune): the relaxed band is the coin's
        // wall-clock funding class — 3 economical on Bitcoin — not a flat 6.
        assert_eq!(redeem_conf_target(12 * 3600, 3), (3, false));
        assert_eq!(redeem_conf_target(6 * 3600 + 1, 3), (3, false));
        // Under 6h → robust conservative middle bands (stretched: a single
        // block can take an hour, so escalation starts earlier).
        assert_eq!(redeem_conf_target(6 * 3600, 3), (3, true));
        assert_eq!(redeem_conf_target(3 * 3600 + 1, 3), (3, true));
        assert_eq!(redeem_conf_target(3 * 3600, 3), (2, true));
        assert_eq!(redeem_conf_target(90 * 60 + 1, 3), (2, true));
        // Final stretch, armed at 90 min (the §7.4 margin behind it is a
        // reserve, not the primary buffer) → fastest, worth almost any fee.
        assert_eq!(redeem_conf_target(90 * 60, 3), (1, true));
        assert_eq!(redeem_conf_target(0, 3), (1, true));
    }

    #[test]
    fn redeem_conf_target_baseline_tracks_the_coin_funding_class() {
        // The relaxed band inherits the per-coin wall-clock class: a fast chain
        // (LTC-style clamp → 6) keeps its 6-block baseline; Bitcoin gets 3.
        assert_eq!(redeem_conf_target(12 * 3600, 6), (6, false));
        assert_eq!(redeem_conf_target(12 * 3600, 3), (3, false));
        // Escalation bands are absolute (deadline physics), independent of it.
        assert_eq!(redeem_conf_target(4 * 3600, 6), (3, true));
    }

    #[test]
    fn redeem_a_guard_uses_t1_margin_like_v1() {
        // M3: the v2 participant's leg-A claim is gated on the §7.4 redeem-A
        // margin (the 3rd slot, 1h on mainnet/testnet, 0 on regtest) against T1
        // — the same predicate the v1 participant `redeem` uses, so v1 and v2
        // stop racing Alice's refund at the same point.
        let t1: u32 = 1_780_000_000;
        let (_, _, redeem_a_margin) = action_margins(Network::Mainnet);
        assert_eq!(redeem_a_margin, 3600);
        // More than 1h before T1: safe to claim leg A.
        assert!(action_safe(u64::from(t1) - 2 * 3600, redeem_a_margin, t1));
        // Inside the final hour: refused (would race the T1 refund).
        assert!(!action_safe(u64::from(t1) - 1800, redeem_a_margin, t1));
        // Regtest margin 0: claim allowed up to T1 (e2e completes well before).
        let (_, _, rt_margin) = action_margins(Network::Regtest);
        assert!(action_safe(u64::from(t1) - 1, rt_margin, t1));
        assert!(!action_safe(u64::from(t1), rt_margin, t1));
    }

    #[test]
    fn init_v2_redeem_feerate_is_required_and_roundtrips() {
        use crate::messages::InitV2Body;
        // No backward compat: the negotiated redeem feerates are REQUIRED — an
        // init that omits them is rejected outright (no silent default).
        let without = serde_json::json!({
            "protocol": "pact-htlc-v2",
            "chain_a": { "asset": "btcx", "network": "regtest" },
            "chain_b": { "asset": "btc", "network": "regtest" },
            "amount_a": 1u64, "amount_b": 2u64, "t1": 1_780_050_000u32, "t2": 1_780_020_000u32,
            "alice_swap_a": "x", "alice_swap_b": "y", "alice_refund_a": "z",
            "adaptor_point": "p"
        });
        assert!(
            serde_json::from_value::<InitV2Body>(without).is_err(),
            "an init without redeem feerates must not deserialize"
        );
        // With every required field present, the body round-trips the
        // negotiated rates verbatim.
        let with = serde_json::from_value::<InitV2Body>(serde_json::json!({
            "protocol": "pact-htlc-v2",
            "chain_a": { "asset": "btcx", "network": "regtest" },
            "chain_b": { "asset": "btc", "network": "regtest" },
            "amount_a": 1u64, "amount_b": 2u64, "t1": 1_780_050_000u32, "t2": 1_780_020_000u32,
            "alice_swap_a": "x", "alice_swap_b": "y", "alice_refund_a": "z",
            "adaptor_point": "p", "alice_sweep_b": "",
            "redeem_feerate_a": 30u64, "redeem_feerate_b": 45u64
        }))
        .unwrap();
        assert_eq!(with.redeem_feerate_a, 30);
        let round: InitV2Body =
            serde_json::from_str(&serde_json::to_string(&with).unwrap()).unwrap();
        assert_eq!(round.redeem_feerate_a, 30);
        assert_eq!(round.redeem_feerate_b, 45);
    }

    #[test]
    fn cpfp_child_fee_lifts_package_to_target() {
        // v2+: the cooperative redeem can't be RBF'd, so a child bumps the
        // package. Parent: 111 vB at 10 sat/vB (= 10_000 sat/kvB) committed.
        let parent_vsize = crate::taproot::KEYPATH_REDEEM_VSIZE;
        let parent_fee = 10 * parent_vsize; // committed at 10 sat/vB

        // Target below what the parent already pays: no child needed.
        assert_eq!(cpfp_child_fee_kvb(parent_fee, parent_vsize, 5_000), None);
        assert_eq!(cpfp_child_fee_kvb(parent_fee, parent_vsize, 10_000), None);

        // Target 50 sat/vB (50_000 sat/kvB): the package (parent+child vsizes)
        // must pay 50 * (111 + 150) = 13050 sat; child covers the shortfall.
        let pkg_vsize = parent_vsize + CPFP_CHILD_VSIZE;
        let child = cpfp_child_fee_kvb(parent_fee, parent_vsize, 50_000).unwrap();
        assert_eq!(child, 50 * pkg_vsize - parent_fee);
        // The realised package feerate meets the target.
        assert!((parent_fee + child) / pkg_vsize >= 50);
        // No arbitrary floor: the child pays EXACTLY the top-up to reach market.
        // A zero-fee parent at target 1 sat/vB → the natural package fee
        // (1 × package vsize = 261 sat), not lifted to any minimum.
        assert_eq!(
            cpfp_child_fee_kvb(0, parent_vsize, 1_000).unwrap(),
            pkg_vsize
        );
        // Sub-integer precision now survives: a 1.5 sat/vB (1_500 sat/kvB) target
        // on a zero-fee parent lifts the package to ceil(1.5 × 261) = 392 sat —
        // not rounded down to 1 sat/vB the way the old integer path would have.
        assert_eq!(
            cpfp_child_fee_kvb(0, parent_vsize, 1_500).unwrap(),
            (1_500 * pkg_vsize).div_ceil(1000)
        );
    }

    #[test]
    fn funding_bump_clears_bip125_rule4_at_sub_sat_vb() {
        // Regression for the field deadlock (swap 084f20d3): a funding broadcast
        // at ~1.004 sat/vB (fee 1004 sat over ~1000 vB) stranded because the old
        // integer nurse truncated old→"1", offered "2", and the node required
        // 2.004 → rejected every tick. In sat/kvB the offer must clear old+incr.
        let old_kvb = 1_004; // 1.004 sat/vB, the true broadcast feerate
        let incr_kvb = 1_000; // 1 sat/vB incremental relay fee (mainnet default)
        let ceiling_kvb = 500_000; // default 500 sat/vB policy ceiling
        let mult = 3; // default funding.reservation_mult

        // Market risen to ~2.0 sat/vB: the offered rate MUST reach at least the
        // node's Rule-4 minimum (old + incr = 2.004 sat/vB), not the old "2".
        let rate = funding_bump_rate_kvb(old_kvb, 2_000, incr_kvb, ceiling_kvb, mult).unwrap();
        assert!(
            rate >= old_kvb + incr_kvb,
            "offer {rate} sat/kvB must clear the {}=old+incr Rule-4 floor",
            old_kvb + incr_kvb
        );
        assert_eq!(rate, 2_004); // exactly the required minimum, in kvB

        // Market well above the floor: chase it precisely (no rounding to a whole
        // sat/vB), still bounded by the reservation (3 × old = 3.012 sat/vB).
        assert_eq!(
            funding_bump_rate_kvb(old_kvb, 2_800, incr_kvb, ceiling_kvb, mult),
            Some(2_800)
        );
        assert_eq!(
            funding_bump_rate_kvb(old_kvb, 9_000, incr_kvb, ceiling_kvb, mult),
            Some(mult * old_kvb) // reservation cap: 3 × 1004 = 3012
        );

        // Market NOT risen above what we already pay → no bump (no churn).
        assert_eq!(
            funding_bump_rate_kvb(old_kvb, old_kvb, incr_kvb, ceiling_kvb, mult),
            None
        );
        assert_eq!(
            funding_bump_rate_kvb(old_kvb, 900, incr_kvb, ceiling_kvb, mult),
            None
        );

        // The offer never exceeds the reservation for any funding ≥ 1 sat/vB, so
        // the funds-gate headroom is respected even when the incr floor kicks in.
        let just_above = funding_bump_rate_kvb(old_kvb, old_kvb + 1, incr_kvb, ceiling_kvb, mult);
        assert!(just_above.unwrap() <= mult * old_kvb);
    }

    #[test]
    fn htlc_vout_relocated_on_a_replacement_by_script_and_value() {
        // The bump bookkeeping re-locates the HTLC on the replacement's own
        // outputs: an RBF keeps the lock byte-identical but can MOVE its
        // index (the bump re-funds itself from change). Both script and
        // value must match — a change output at the same value, or the same
        // script at a different value, is never the lock.
        use bitcoin::{Amount, TxOut};
        let htlc = ScriptBuf::from_bytes(vec![0xAA; 34]);
        let change = ScriptBuf::from_bytes(vec![0xBB; 22]);
        let tx = bitcoin::Transaction {
            version: bitcoin::transaction::Version::TWO,
            lock_time: bitcoin::absolute::LockTime::ZERO,
            input: vec![],
            output: vec![
                // Same value as the lock but the CHANGE script — must not
                // shadow the real HTLC at index 1.
                TxOut {
                    value: Amount::from_sat(30_000),
                    script_pubkey: change.clone(),
                },
                TxOut {
                    value: Amount::from_sat(30_000),
                    script_pubkey: htlc.clone(),
                },
            ],
        };
        assert_eq!(
            htlc_vout_in(&tx, &htlc, 30_000),
            Some(1),
            "moved to index 1"
        );
        assert_eq!(
            htlc_vout_in(&tx, &htlc, 29_999),
            None,
            "value must match, not just the script"
        );
        assert_eq!(
            htlc_vout_in(&tx, &ScriptBuf::from_bytes(vec![0xCC; 34]), 30_000),
            None,
            "script must match, not just the value"
        );
    }

    #[test]
    fn revoke_offers_for_coin_hits_only_that_coins_pairs() {
        // #97: removing a coin must terminally revoke every live offer whose pair
        // involves it (either leg) — and nothing else.
        let (engine, dir) = engine_with("revoke-coin", None);
        let put = |id: &str, give: &str, get: &str| {
            let body = serde_json::to_value(crate::board::OfferBody {
                protocol: "pact-htlc-v1".into(),
                wire: 1,
                network: "regtest".into(),
                give_asset: give.into(),
                give_amount: 1,
                get_asset: get.into(),
                get_amount: 1,
                t1_secs: 3600,
                t2_secs: 1800,
                ttl_secs: Some(3600),
                created: 1_700_000_000,
                give_fp: None,
                get_fp: None,
            })
            .unwrap();
            let env = engine.signed_envelope("offer", id, body).unwrap();
            engine
                .store
                .my_offer_put(
                    id,
                    &serde_json::to_string(&env).unwrap(),
                    1_700_000_000,
                    0,
                    1_700_000_000,
                )
                .unwrap();
        };
        put("o_btcx_btc", "btcx", "btc"); // btc on the GET leg
        put("o_btc_ltc", "btc", "ltc"); // btc on the GIVE leg
        put("o_pocx_ltc", "pocx", "ltc"); // no btc — must survive
        assert_eq!(engine.store.my_offers_live().unwrap().len(), 3);

        let revoked = engine.revoke_offers_for_coin("btc").unwrap();
        assert_eq!(revoked.len(), 2, "both btc-pair offers revoked");
        let live: Vec<String> = engine
            .store
            .my_offers_live()
            .unwrap()
            .into_iter()
            .map(|o| o.offer_id)
            .collect();
        assert_eq!(
            live,
            vec!["o_pocx_ltc".to_string()],
            "only the non-btc offer survives"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn retire_offers_on_open_parks_live_rows_and_leaves_terminal_states() {
        // Revoke-on-open is an expiry sweep over `live` AND already-parked
        // rows: past its own validity (`created + valid_for`) → terminal
        // `expired`; a `live` row within validity → the revivable
        // `revoked_on_open` (mark-first, so the revoke's auto-mark is a
        // no-op) with the board revocation queued; a parked row within
        // validity stays parked; rows already terminal — a manual `revoked`,
        // `expired`, `taken` — are untouched.
        let (mut engine, dir) = engine_with("retire-on-open", None);
        engine.nostr_relays = Some("wss://test.invalid".into());
        let now = local_now();
        let put = |id: &str, created: u64, valid_for: u64| {
            let body = serde_json::to_value(crate::board::OfferBody {
                protocol: "pact-htlc-v1".into(),
                wire: 1,
                network: "regtest".into(),
                give_asset: "btcx".into(),
                give_amount: 1,
                get_asset: "btc".into(),
                get_amount: 1,
                t1_secs: 3600,
                t2_secs: 1800,
                ttl_secs: Some(3600),
                created,
                give_fp: None,
                get_fp: None,
            })
            .unwrap();
            let env = engine.signed_envelope("offer", id, body).unwrap();
            engine
                .store
                .my_offer_put(
                    id,
                    &serde_json::to_string(&env).unwrap(),
                    created,
                    valid_for,
                    created,
                )
                .unwrap();
        };
        // Within validity: valid_for 0 = no expiry, or a window still open.
        put("o_live1", now, 0);
        put("o_live2", now, 24 * 3600);
        // Live but past its validity — the sweep expires it instead of parking.
        put("o_live_expired", now.saturating_sub(7200), 3600);
        // Parked from a previous boot: fresh stays parked, lapsed expires.
        put("o_parked_fresh", now, 24 * 3600);
        put("o_parked_expired", now.saturating_sub(7200), 3600);
        for id in ["o_taken", "o_revoked", "o_expired"] {
            put(id, now, 0);
        }
        for (id, state) in [
            ("o_parked_fresh", "revoked_on_open"),
            ("o_parked_expired", "revoked_on_open"),
            ("o_taken", "taken"),
            ("o_revoked", "revoked"),
            ("o_expired", "expired"),
        ] {
            engine.store.my_offer_set_state(id, state).unwrap();
        }

        let outbox_before = engine.store.nostr_outbox_pending().unwrap().len();
        // Newly parked = the two live-within-validity rows only.
        assert_eq!(engine.retire_offers_on_open().unwrap(), 2);
        let outbox_after = engine.store.nostr_outbox_pending().unwrap().len();

        let state_of = |id: &str| engine.store.my_offer_get(id).unwrap().unwrap().state;
        assert_eq!(state_of("o_live1"), "revoked_on_open");
        assert_eq!(state_of("o_live2"), "revoked_on_open");
        assert_eq!(state_of("o_live_expired"), "expired");
        assert_eq!(state_of("o_parked_fresh"), "revoked_on_open");
        assert_eq!(state_of("o_parked_expired"), "expired");
        assert_eq!(state_of("o_taken"), "taken");
        assert_eq!(state_of("o_revoked"), "revoked");
        assert_eq!(state_of("o_expired"), "expired");
        // The de-list went through revoke_board_offer: local block recorded and
        // a kind-5 deletion queued — for the swept rows only.
        assert!(engine
            .store
            .meta_get("offer_revoked:o_live1")
            .unwrap()
            .is_some());
        assert!(engine
            .store
            .meta_get("offer_revoked:o_live_expired")
            .unwrap()
            .is_some());
        assert!(engine
            .store
            .meta_get("offer_revoked:o_taken")
            .unwrap()
            .is_none());
        assert!(
            outbox_after >= outbox_before + 2,
            "retirements queue their board revocations ({outbox_before} -> {outbox_after})"
        );
        // Idempotent: nothing left `live`, a second boot parks nothing new and
        // leaves the parked-fresh row waiting for the dialog.
        assert_eq!(engine.retire_offers_on_open().unwrap(), 0);
        assert_eq!(state_of("o_parked_fresh"), "revoked_on_open");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn take_on_a_boot_retired_offer_is_permanently_refused() {
        // The taker still holds our valid signed offer, so retirement must be
        // enforced at the take arm: a `revoked_on_open` row is refused via the
        // reject path (permanent refusal with a clear reason), never served.
        let (mut maker, md) = engine_with("roo-take-maker", None);
        maker.nostr_relays = Some("wss://test.invalid".into());
        let (taker, td) = engine_with("roo-take-taker", None);
        let offer_id = "offer-roo-test";

        let proto = crate::adaptor_swap::PROTOCOL_V2;
        let offer_body = serde_json::json!({
            "protocol": proto,
            "wire": crate::wire_epoch(proto),
            "network": "regtest",
            "give_asset": "btcx", "give_amount": 50_000_000u64,
            "get_asset": "btc", "get_amount": 100_000u64,
            "t1_secs": 40_000u32, "t2_secs": 20_000u32,
            "ttl_secs": serde_json::Value::Null,
            "created": local_now(),
        });
        let offer = maker
            .signed_envelope("offer", offer_id, offer_body)
            .unwrap();
        maker
            .store
            .my_offer_put(
                offer_id,
                &serde_json::to_string(&offer).unwrap(),
                local_now(),
                0,
                local_now(),
            )
            .unwrap();
        assert_eq!(maker.retire_offers_on_open().unwrap(), 1);

        // A take arrives AFTER the boot retirement (fresh stamp, right wire).
        let take = taker
            .signed_envelope(
                "take",
                offer_id,
                serde_json::json!({
                    "offer": serde_json::to_value(&offer).unwrap(),
                    "taken_at": local_now(),
                    "wire": crate::wire_epoch(proto),
                }),
            )
            .unwrap();
        let ev = maker.handle_relay_envelope(&take).unwrap().unwrap();
        assert_eq!(ev.action, "take-rejected", "{}", ev.detail);
        assert!(
            ev.detail.contains("revoked_on_open"),
            "the refusal names the lifecycle state: {}",
            ev.detail
        );
        // Never served: no swap record was created for this take.
        assert!(maker
            .store
            .meta_get(&format!("offer_served:{offer_id}"))
            .unwrap()
            .is_none());

        std::fs::remove_dir_all(&md).ok();
        std::fs::remove_dir_all(&td).ok();
    }

    #[test]
    fn take_from_blocked_counterparty_is_silently_ignored() {
        // A blocked peer's take must be dropped with NO reply of any kind —
        // no serve, no reject, no revocation — leaving the offer live for
        // everyone else. The local `take-blocked` tick event is the only
        // trace.
        let (mut maker, md) = engine_with("blocked-take-maker", None);
        maker.nostr_relays = Some("wss://test.invalid".into());
        let (taker, td) = engine_with("blocked-take-taker", None);
        let offer_id = "offer-blocked-test";

        let proto = crate::adaptor_swap::PROTOCOL_V2;
        let offer_body = serde_json::json!({
            "protocol": proto,
            "wire": crate::wire_epoch(proto),
            "network": "regtest",
            "give_asset": "btcx", "give_amount": 50_000_000u64,
            "get_asset": "btc", "get_amount": 100_000u64,
            "t1_secs": 40_000u32, "t2_secs": 20_000u32,
            "ttl_secs": serde_json::Value::Null,
            "created": local_now(),
        });
        let offer = maker
            .signed_envelope("offer", offer_id, offer_body)
            .unwrap();
        maker
            .store
            .my_offer_put(
                offer_id,
                &serde_json::to_string(&offer).unwrap(),
                local_now(),
                0,
                local_now(),
            )
            .unwrap();

        // Block the taker — deliberately UPPERCASED to prove the check is
        // case-insensitive (envelopes carry lowercase hex).
        let taker_id = taker.identity().unwrap();
        maker
            .store
            .blocklist_set(&[taker_id.to_ascii_uppercase()])
            .unwrap();

        let outbox_before = maker.store.nostr_outbox_pending().unwrap().len();
        let take = taker
            .signed_envelope(
                "take",
                offer_id,
                serde_json::json!({
                    "offer": serde_json::to_value(&offer).unwrap(),
                    "taken_at": local_now(),
                    "wire": crate::wire_epoch(proto),
                }),
            )
            .unwrap();
        let ev = maker.handle_relay_envelope(&take).unwrap().unwrap();
        assert_eq!(ev.action, "take-blocked", "{}", ev.detail);
        // Never served, never answered: no record, no outbound message.
        assert!(maker
            .store
            .meta_get(&format!("offer_served:{offer_id}"))
            .unwrap()
            .is_none());
        assert_eq!(
            maker.store.nostr_outbox_pending().unwrap().len(),
            outbox_before,
            "a blocked take must not queue ANY reply"
        );
        // The offer stays live for everyone else.
        assert_eq!(
            maker.store.my_offer_get(offer_id).unwrap().unwrap().state,
            "live"
        );

        // Clearing the blocklist lets the same take pass the gate again: it
        // proceeds into the serve path (which may then fail deeper on this
        // test's unconfigured chains) instead of the silent drop.
        maker.store.blocklist_set(&[]).unwrap();
        if let Ok(Some(ev)) = maker.handle_relay_envelope(&take) {
            assert_ne!(ev.action, "take-blocked", "{}", ev.detail);
        }

        std::fs::remove_dir_all(&md).ok();
        std::fs::remove_dir_all(&td).ok();
    }

    #[test]
    fn fee_policy_defaults_then_persists_across_reopen() {
        let (mut engine, dir) = engine_with("feepolicy", None);
        // A fresh merchant starts on the defaults.
        assert_eq!(engine.fee_bump, crate::fee_policy::FeeBumpPolicy::default());

        // Change a couple of fields and persist.
        let mut pol = engine.fee_bump;
        pol.max_feerate_sat_vb = 250;
        pol.redeem.committed_mult = 4;
        engine.set_fee_bump(pol).unwrap();
        assert_eq!(engine.fee_bump.max_feerate_sat_vb, 250);
        drop(engine);

        // Reopening the same store reloads the persisted policy (survives restart
        // with no Satchel involved).
        let engine2 = Engine::open(&dir, None, BTreeMap::new()).unwrap();
        assert_eq!(engine2.fee_bump.max_feerate_sat_vb, 250);
        assert_eq!(engine2.fee_bump.redeem.committed_mult, 4);
        // Untouched fields keep their defaults.
        assert_eq!(engine2.fee_bump.funding.reservation_mult, 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn coin_wallet_parses_the_scoped_wallet_from_the_url() {
        let (mut e, dir) = engine_with("walletparse", None);
        // Wallet-qualified URL → the name; works with userpass or cookie auth and
        // with extra (comma-separated) backends after the primary.
        e.coins.insert(
            "btc".into(),
            "http://u:p@127.0.0.1:8332/wallet/alice,tcp://127.0.0.1:50001".into(),
        );
        assert_eq!(e.coin_wallet("btc"), Some("alice".into()));
        e.coins.insert(
            "btcx".into(),
            "http://__cookie__:deadbeef@127.0.0.1:19443/wallet/pocx".into(),
        );
        assert_eq!(e.coin_wallet("btcx"), Some("pocx".into()));
        // No wallet path → None (node default, not explicitly scoped).
        e.coins
            .insert("ltc".into(), "http://u:p@127.0.0.1:9332".into());
        assert_eq!(e.coin_wallet("ltc"), None);
        // Unconfigured coin → None.
        assert_eq!(e.coin_wallet("nope"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_fee_bump_rejects_invalid_and_keeps_old() {
        let (mut engine, dir) = engine_with("feepolicy-bad", None);
        let mut pol = engine.fee_bump;
        pol.max_feerate_sat_vb = crate::fee_policy::MAX_FEERATE_CEILING + 1; // over the ceiling
        assert!(engine.set_fee_bump(pol).is_err());
        // The live policy is unchanged after a rejected update.
        assert_eq!(engine.fee_bump, crate::fee_policy::FeeBumpPolicy::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn offer_offsets_reject_tight_lift_clears_presets() {
        // The old 3h/6h "short": gap 3h < 4h AND T2 == fund margin — rejected.
        assert!(validate_offer_offsets(Network::Mainnet, 6 * 3600, 3 * 3600).is_err());
        // A 4h-gap but too-near T2 (2h) is refused on the fund margin.
        assert!(validate_offer_offsets(Network::Mainnet, 6 * 3600, 2 * 3600).is_err());
        // Regtest is exempt — the e2e suite uses tiny offsets.
        assert!(validate_offer_offsets(Network::Regtest, 6 * 3600, 3 * 3600).is_ok());
        // Every shipped UI preset (post-lift) clears the gate on mainnet — keep
        // in sync with satchel/ui/src/components/OfferForm.tsx `TERMS`
        // (short 12/6, medium 24/12, long 36/18 hours).
        for (t1, t2) in [
            (12 * 3600, 6 * 3600),
            (24 * 3600, 12 * 3600),
            (36 * 3600, 18 * 3600),
        ] {
            validate_offer_offsets(Network::Mainnet, t1, t2)
                .unwrap_or_else(|e| panic!("preset {t1}/{t2} must be valid: {e}"));
        }
    }

    #[test]
    fn testnet_allows_unencrypted_seed() {
        // Relaxed gate: a plaintext seed on testnet now WARNS but is
        // permitted (it no longer hard-fails like it used to). A valid
        // profile offer must succeed entirely offline.
        let (engine, dir) = engine_with("testnet-plain", None);
        assert!(!engine.store.seed_is_encrypted().unwrap());
        let now = local_now() as u32;
        let (record, _) = engine
            .offer(
                Network::Testnet,
                ("btcx".into(), 100),
                ("btc".into(), 100),
                now + 10 * 3600,
                now + 5 * 3600,
                None,
                None,
            )
            .expect("plaintext testnet offer is permitted (with a warning)");
        assert_eq!(record.chain_a.network, Network::Testnet);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn testnet_with_encrypted_seed_enforces_profile() {
        let (engine, dir) = engine_with("testnet-enc", Some("pw"));
        let now = local_now() as u32;
        // Too-short T2 violates §7.3.
        assert!(offer_on(&engine, Network::Testnet, now + 10 * 3600, now + 3600).is_err());
        // Valid profile: offer succeeds entirely offline (no RPC needed),
        // with the §7.3 confirmation defaults baked into the init body.
        let (record, _) = engine
            .offer(
                Network::Testnet,
                ("btcx".into(), 100),
                ("btc".into(), 100),
                now + 10 * 3600,
                now + 5 * 3600,
                None,
                None,
            )
            .unwrap();
        assert_eq!((record.n_a, record.n_b), (10, 6));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn offer_rejects_unknown_coin() {
        // Exercises the coin_id -> registry path in the engine: an offer for
        // a coin that is not shipped is refused before any RPC, with a clear
        // message (the capability pair resolver cannot resolve it).
        let (engine, dir) = engine_with("unknown-coin", None);
        let err = engine
            .offer(
                Network::Regtest,
                ("nope".into(), 100),
                ("btc".into(), 100),
                1_700_000_002,
                1_700_000_001,
                None,
                None,
            )
            .unwrap_err()
            .to_string();
        assert!(err.contains("nope"), "{err}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn post_and_take_blocked_when_chain_down() {
        // The chain-up gate: advertising or taking a swap is refused up front
        // when a leg's node is unreachable (here, a dead loopback port). Pure
        // envelope builders (offer/accept/make_private_offer) are NOT gated, so
        // they still succeed with no live node — that's the altitude split.
        std::env::set_var("PACT_DISABLE_KEYRING", "1");
        let dir = std::env::temp_dir().join(format!("libswap-chaindown-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Store::init(&dir, None).unwrap();
        let mut coins = BTreeMap::new();
        // Port 1 refuses immediately — a stand-in for "node is down".
        coins.insert("btcx".to_string(), "http://127.0.0.1:1".to_string());
        coins.insert("btc".to_string(), "http://127.0.0.1:1".to_string());
        let engine = Engine::open(&dir, None, coins).unwrap();

        // Building an offer envelope needs no node — still works.
        engine
            .offer(
                Network::Regtest,
                ("btcx".into(), 100),
                ("btc".into(), 100),
                1_700_000_002,
                1_700_000_001,
                None,
                None,
            )
            .expect("offer envelope build needs no live node");

        // Posting to the board hits the chain-live gate (amounts are above the
        // MIN_LEG_VALUE_SAT floor so the value gate doesn't short-circuit first).
        let err = engine
            .post_board_offer(
                Network::Regtest,
                ("btcx".into(), 5_000),
                ("btc".into(), 5_000),
                10 * 3600,
                5 * 3600,
                None,
                None,
            )
            .unwrap_err()
            .to_string();
        assert!(err.contains("unreachable"), "{err}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn estimate_swap_fees_shape_and_fallback() {
        // No coins configured -> each side uses the fallback rate (flagged),
        // and the preview never errors on an unreachable node.
        let (engine, dir) = engine_with("fee-preview", None);
        let v = engine
            .estimate_swap_fees(Network::Regtest, "btcx", "btc")
            .unwrap();

        // Corkboard charges nothing — this is contractually 0, always.
        assert_eq!(v["platform_fee_sat"], 0);

        let give = &v["give"];
        let get = &v["get"];
        assert_eq!(give["coin_id"], "btcx");
        assert_eq!(get["coin_id"], "btc");
        // Fallback rate (chain.rs FALLBACK_SAT_PER_VB), flagged as a guess.
        assert_eq!(give["fee_rate_sat_per_vb"], 1);
        assert_eq!(give["fee_rate_is_fallback"], true);
        assert_eq!(get["fee_rate_is_fallback"], true);

        // give = fund + refund; get = redeem. Names + non-negative fees.
        let give_legs = give["legs"].as_array().unwrap();
        let get_legs = get["legs"].as_array().unwrap();
        assert_eq!(give_legs.len(), 2);
        assert_eq!(get_legs.len(), 1);
        assert_eq!(give_legs[0]["name"], "fund");
        assert_eq!(give_legs[1]["name"], "refund");
        assert_eq!(get_legs[0]["name"], "redeem");
        for leg in give_legs.iter().chain(get_legs.iter()) {
            let vbytes = leg["vbytes"].as_u64().unwrap();
            assert!(vbytes > 0);
            // No arbitrary floor: fee = market rate × vsize with only a 1 sat/vB
            // (min-relay) guard, so each leg pays at least its vsize in sats.
            assert!(leg["fee_sat"].as_u64().unwrap() >= vbytes);
        }
        // Fallback market is 1 sat/vB → each leg pays exactly its vsize (fund 160 vB
        // = 160 sat), no longer lifted to the old flat 1000-sat floor.
        assert_eq!(give_legs[0]["fee_sat"], give_legs[0]["vbytes"]);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn estimate_swap_fees_rejects_bad_pair() {
        let (engine, dir) = engine_with("fee-bad-pair", None);
        // Same coin both sides, and an unshipped coin, are both refused.
        assert!(engine
            .estimate_swap_fees(Network::Regtest, "btc", "btc")
            .is_err());
        assert!(engine
            .estimate_swap_fees(Network::Regtest, "nope", "btc")
            .is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn configured_coins_in_registry_order() {
        std::env::set_var("PACT_DISABLE_KEYRING", "1");
        let dir = std::env::temp_dir().join(format!("libswap-coins-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Store::init(&dir, None).unwrap();
        // Insert out of registry order; configured_coins normalizes to it.
        let mut coins = BTreeMap::new();
        coins.insert("btc".to_string(), "http://x".to_string());
        coins.insert("btcx".to_string(), "http://y".to_string());
        let engine = Engine::open(&dir, None, coins).unwrap();
        assert_eq!(engine.configured_coins(), vec!["btcx", "btc"]);

        // An offer for an unconfigured coin fails the moment a backend is
        // needed, with a message naming the coin (no panic, no RPC attempt for
        // the missing one). Here ltc is not even shipped, so it's caught earlier.
        let only_pocx = {
            let mut c = BTreeMap::new();
            c.insert("btcx".to_string(), "http://y".to_string());
            Engine::open(&dir, None, c).unwrap()
        };
        let err = only_pocx
            .wallet_balance(Network::Regtest, "btc")
            .unwrap_err()
            .to_string();
        assert!(err.contains("btc") && err.contains("backend"), "{err}");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Insert a live offer straight into the store, mirroring what `post_board_offer`
    /// registers, so `committed_give_for_coin` has rows to sum without a live node.
    fn put_live_offer(
        engine: &Engine,
        id: &str,
        network: Network,
        give_asset: &str,
        give_amount: u64,
    ) {
        let body = crate::board::OfferBody {
            protocol: "pact-htlc-v1".into(),
            wire: crate::WIRE_V1,
            network: format!("{network:?}").to_lowercase(),
            give_asset: give_asset.into(),
            give_amount,
            get_asset: "btc".into(),
            get_amount: 100,
            t1_secs: 1,
            t2_secs: 1,
            ttl_secs: None,
            created: 0,
            give_fp: None,
            get_fp: None,
        };
        let env = Envelope {
            v: 1,
            msg_type: "offer".into(),
            swap_id: id.into(),
            from: "maker".into(),
            body: serde_json::to_value(&body).unwrap(),
            sig: String::new(),
        };
        engine
            .store
            .my_offer_put(id, &serde_json::to_string(&env).unwrap(), 0, 0, 0)
            .unwrap();
    }

    #[test]
    fn committed_give_sums_only_matching_coin_and_network() {
        let (engine, dir) = engine_with("committed-give", None);
        // Two live btcx offers on regtest, one btc offer, one foreign-network
        // btcx offer, and one malformed row — only the two regtest btcx offers
        // should be charged against a new regtest btcx offer.
        put_live_offer(&engine, "a", Network::Regtest, "btcx", 100);
        put_live_offer(&engine, "b", Network::Regtest, "btcx", 250);
        put_live_offer(&engine, "c", Network::Regtest, "btc", 999);
        put_live_offer(&engine, "d", Network::Mainnet, "btcx", 500);
        engine.store.my_offer_put("e", "not json", 0, 0, 0).unwrap();

        let (sum, count) = engine
            .committed_give_for_coin(Network::Regtest, "btcx")
            .unwrap();
        assert_eq!((sum, count), (350, 2));

        // The btc leg is summed independently.
        let (btc_sum, btc_count) = engine
            .committed_give_for_coin(Network::Regtest, "btc")
            .unwrap();
        assert_eq!((btc_sum, btc_count), (999, 1));

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn regtest_skips_profile_minimums() {
        let (engine, dir) = engine_with("regtest", None);
        // Tiny regtest timelocks are fine (spec §7.5); structure still holds.
        offer_on(&engine, Network::Regtest, 1_700_000_002, 1_700_000_001).unwrap();
        assert!(offer_on(&engine, Network::Regtest, 1_700_000_001, 1_700_000_001).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A minimal stored pending-take envelope: the matcher only deserializes
    /// it and reads `from`, so the body/sig can be empty here.
    fn pending_offer_from(maker: &str) -> String {
        serde_json::to_string(&Envelope {
            v: 1,
            msg_type: "offer".into(),
            swap_id: "x".into(),
            from: maker.into(),
            body: serde_json::json!({}),
            sig: String::new(),
        })
        .unwrap()
    }

    /// Regression for the rc14 field failure (swaps 4551a67a / 71a9ee07): a
    /// taker's `take` reaches the maker TWICE — at-least-once relay delivery, an
    /// outbox re-drain (#176), or a genuine re-take. The maker commits to the
    /// first (`take->init`) and revokes the offer; the SECOND (duplicate) take
    /// must NOT tear down the handshake it is completing.
    ///
    /// Both halves are deterministic — no chains, no network: `boards()` writes
    /// the maker's outbound to the LOCAL SQLite outbox, and the duplicate-take
    /// guard returns before `coordination_now`, so no backend is touched.
    ///   Part A — the HARM: a maker `abort` keyed to the offer id deletes the
    ///     taker's LIVE pending take (what a mis-sent "offer withdrawn" does).
    ///   Part B — the FIX: a duplicate take from the taker we ALREADY served is a
    ///     `take-duplicate` no-op that sends NO abort. Revert the guard in the
    ///     `take` arm and Part B flips to `take-rejected` + an enqueued abort
    ///     which, via Part A, kills the handshake — i.e. this test goes red.
    #[test]
    fn duplicate_take_from_served_taker_does_not_cancel_the_handshake() {
        let (mut maker, md) = engine_with("dup-take-maker", None);
        maker.nostr_relays = Some("wss://test.invalid".into());
        let (taker, td) = engine_with("dup-take-taker", None);
        let taker_id = taker.identity().unwrap();
        let offer_id = "offer-dup-test";

        // The maker's signed offer envelope — what a take echoes back.
        let proto = crate::adaptor_swap::PROTOCOL_V2;
        let offer_body = serde_json::json!({
            "protocol": proto,
            "wire": crate::wire_epoch(proto),
            "network": "regtest",
            "give_asset": "btcx", "give_amount": 50_000_000u64,
            "get_asset": "btc", "get_amount": 100_000u64,
            "t1_secs": 40_000u32, "t2_secs": 20_000u32,
            "ttl_secs": serde_json::Value::Null,
            "created": local_now(),
        });
        let offer = maker
            .signed_envelope("offer", offer_id, offer_body)
            .unwrap();

        // ---- Part A: the harm mechanism (taker side) ----
        taker
            .store
            .put_pending_take(
                offer_id,
                &serde_json::to_string(&offer).unwrap(),
                local_now(),
            )
            .unwrap();
        assert_eq!(taker.store.pending_takes().unwrap().len(), 1);
        let withdrawn = maker
            .signed_envelope(
                "abort",
                offer_id,
                serde_json::json!({ "reason": "offer withdrawn" }),
            )
            .unwrap();
        taker.recv_abort(&withdrawn).unwrap();
        assert!(
            taker.store.pending_takes().unwrap().is_empty(),
            "a maker abort keyed to the offer id deletes the taker's LIVE pending take — \
             so the maker must NOT send it for a duplicate of an offer it already served"
        );

        // ---- Part B: the fix (maker side) ----
        // Post-commit state: we served THIS offer to THIS taker, then revoked it.
        let mut served = v2_record(&maker);
        served.counterparty_identity = Some(taker_id.clone());
        maker.store.put_adaptor(&served).unwrap();
        maker
            .store
            .meta_set(&format!("offer_served:{offer_id}"), &served.swap_id)
            .unwrap();
        maker
            .store
            .meta_set(&format!("offer_revoked:{offer_id}"), "1")
            .unwrap();
        maker
            .store
            .meta_set(&format!("private_offer:{offer_id}"), "1")
            .unwrap();

        // The duplicate take, from the SAME taker.
        let take = taker
            .signed_envelope(
                "take",
                offer_id,
                serde_json::json!({
                    "offer": serde_json::to_value(&offer).unwrap(),
                    "taken_at": local_now(),
                    "wire": crate::wire_epoch(proto),
                }),
            )
            .unwrap();

        let outbox_before = maker.store.nostr_outbox_pending().unwrap().len();
        let ev = maker.handle_relay_envelope(&take).unwrap().unwrap();
        let outbox_after = maker.store.nostr_outbox_pending().unwrap().len();

        assert_eq!(
            ev.action, "take-duplicate",
            "a duplicate take from an already-served taker must be ignored, not rejected"
        );
        assert_eq!(
            outbox_before, outbox_after,
            "the maker must send NO abort for a duplicate take (an abort would delete \
             the taker's live pending take — Part A)"
        );

        std::fs::remove_dir_all(&md).ok();
        std::fs::remove_dir_all(&td).ok();
    }

    /// Regression for the stuck-in-"active-swaps" bug (v1 twin of the field
    /// swap 71a9ee07): a v1 maker swap that never received an accept must
    /// auto-abort at the pre-funding timeout. Before the fix, the C8 timeout
    /// arm called `locate_funding` FIRST — which needs `swap_params`, and that
    /// is unbuildable with no accept ("no accept yet") — so the `?` killed the
    /// tick before `abort()` ran. The swap logged that error every tick and
    /// never went terminal, lingering in the UI forever. The guard treats an
    /// unbuildable script as "nothing funded" and falls through to the abort.
    #[test]
    fn v1_prefunding_timeout_aborts_a_created_swap_with_no_accept() {
        let (maker, md) = engine_with("v1-prefunding-timeout", None);
        let (mut rec, _init) = maker
            .offer(
                Network::Regtest,
                ("btcx".into(), 50_000_000),
                ("btc".into(), 100_000),
                local_now() as u32 + 40_000,
                local_now() as u32 + 20_000,
                None,
                None,
            )
            .unwrap();
        // A served swap awaiting accept: counterparty pinned, aged past the
        // pre-funding window, and NO accept (bob pubkeys stay None → the funding
        // script is not derivable, exactly the case that used to wedge the tick).
        rec.counterparty_identity = Some("taker-identity".into());
        rec.created_at = local_now().saturating_sub(PRE_FUNDING_TIMEOUT_SECS + 10);
        assert_eq!(rec.state, State::Created);
        assert!(rec.bob_redeem_pubkey_a.is_none(), "precondition: no accept");
        maker.store.put(&rec).unwrap();

        let ev = maker
            .tick_one(&rec)
            .unwrap()
            .expect("a timed-out pre-funding swap must produce an event");
        assert_eq!(
            ev.action, "abort-timeout",
            "a no-accept Created swap past the pre-funding window must auto-abort, \
             not error 'no accept yet' forever"
        );
        assert_eq!(maker.store.get(&rec.swap_id).unwrap().state, State::Aborted);

        std::fs::remove_dir_all(&md).ok();
    }

    #[test]
    fn c11_init_matches_the_right_pending_take_for_same_maker() {
        // Two concurrent takes with the SAME maker. The init echoes one
        // offer_id; the matcher must pick THAT pending take, not "first with
        // this identity" (the pre-C11 bug that cross-matched).
        let (engine, dir) = engine_with("c11-same-maker", None);
        let maker = "maker-identity-hex";
        engine
            .store
            .put_pending_take("offer-A", &pending_offer_from(maker), 1)
            .unwrap();
        engine
            .store
            .put_pending_take("offer-B", &pending_offer_from(maker), 2)
            .unwrap();

        let (id, offer) = engine
            .match_pending_take(maker, Some("offer-B"))
            .unwrap()
            .expect("offer-B matches");
        assert_eq!(id, "offer-B");
        assert_eq!(offer.from, maker);

        let (id_a, _) = engine
            .match_pending_take(maker, Some("offer-A"))
            .unwrap()
            .expect("offer-A matches");
        assert_eq!(id_a, "offer-A");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn c11_falls_back_to_identity_and_guards_against_wrong_maker() {
        let (engine, dir) = engine_with("c11-fallback", None);
        engine
            .store
            .put_pending_take("offer-A", &pending_offer_from("bob"), 1)
            .unwrap();

        // No echoed offer_id (pre-C11 / direct init): identity match still works.
        let (id, _) = engine
            .match_pending_take("bob", None)
            .unwrap()
            .expect("identity match");
        assert_eq!(id, "offer-A");

        // A stray/forged offer_id from a DIFFERENT maker never binds to bob's
        // take — the identity guard rejects it.
        assert!(engine
            .match_pending_take("carol", Some("offer-A"))
            .unwrap()
            .is_none());
        // Unknown maker with no echo: no match.
        assert!(engine.match_pending_take("carol", None).unwrap().is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn c8_prunes_stale_pending_takes_only() {
        // C8: a pending take older than the timeout is abandoned (with a
        // `take-timeout` event); a fresh one is left alone.
        let (engine, dir) = engine_with("c8-prune", None);
        let now = local_now();
        let stale = now.saturating_sub(PRE_FUNDING_TIMEOUT_SECS + 60);
        let fresh = now; // just taken
        engine
            .store
            .put_pending_take("stale", &pending_offer_from("m"), stale)
            .unwrap();
        engine
            .store
            .put_pending_take("fresh", &pending_offer_from("m"), fresh)
            .unwrap();

        let mut events = Vec::new();
        engine.prune_stale_pending_takes(&mut events).unwrap();

        let remaining: Vec<_> = engine
            .store
            .pending_takes()
            .unwrap()
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(remaining, vec!["fresh".to_string()]);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].swap_id, "stale");
        assert_eq!(events[0].action, "take-timeout");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn stale_pending_take_is_pruned() {
        // A take whose maker never followed through within the pre-funding
        // window is cleaned up on the next tick.
        let (engine, dir) = engine_with("stale-take", None);
        let stale = local_now() - PRE_FUNDING_TIMEOUT_SECS - 60;
        engine
            .store
            .put_pending_take("old", &pending_offer_from("m"), stale)
            .unwrap();
        let mut events = Vec::new();
        engine.prune_stale_pending_takes(&mut events).unwrap();
        assert!(engine.store.pending_takes().unwrap().is_empty());
        assert_eq!(events.len(), 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn private_offer_make_list_cancel() {
        // make_private_offer returns a valid slip, stores the offer locally so
        // it lists, and cancel removes it + arms the revoke guard the `take`
        // handler reads — all without any board.
        let (engine, dir) = engine_with("private-make", None);

        let slip = engine
            .make_private_offer(
                Network::Regtest,
                ("btcx".into(), 100),
                ("btc".into(), 50),
                1_700_000_002,
                1_700_000_001,
                None,
                None,
            )
            .unwrap();
        assert!(slip.starts_with("pactoffer1:"), "{slip}");
        // The slip decodes to our own signed offer.
        let offer = pact_proto::slip::decode_slip(&slip).unwrap();
        assert_eq!(offer.from, engine.identity().unwrap());

        let listed = engine.list_private_offers().unwrap();
        assert_eq!(listed.len(), 1);
        let info = &listed[0];
        assert_eq!(info.offer_id, offer.swap_id);
        assert_eq!((info.give_asset.as_str(), info.give_amount), ("btcx", 100));
        assert_eq!((info.get_asset.as_str(), info.get_amount), ("btc", 50));
        assert!(!info.expired);

        // Cancel: gone from the list, and the revoke marker is set so a late
        // take that still holds the slip is rejected by the take handler.
        engine.cancel_private_offer(&offer.swap_id).unwrap();
        assert!(engine.list_private_offers().unwrap().is_empty());
        assert!(engine
            .store
            .meta_get(&format!("offer_revoked:{}", offer.swap_id))
            .unwrap()
            .is_some());
        // Cancelling something that does not exist errors.
        assert!(engine.cancel_private_offer("deadbeef").is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn private_offer_rejects_bad_pair_and_timelocks() {
        let (engine, dir) = engine_with("private-bad", None);
        // T2 must be < T1.
        assert!(engine
            .make_private_offer(
                Network::Regtest,
                ("btcx".into(), 1),
                ("btc".into(), 1),
                5,
                5,
                None,
                None
            )
            .is_err());
        // Same coin both sides.
        assert!(engine
            .make_private_offer(
                Network::Regtest,
                ("btc".into(), 1),
                ("btc".into(), 1),
                2,
                1,
                None,
                None
            )
            .is_err());
        // Unknown coin.
        assert!(engine
            .make_private_offer(
                Network::Regtest,
                ("nope".into(), 1),
                ("btc".into(), 1),
                2,
                1,
                None,
                None
            )
            .is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn take_offer_slip_rejects_own_and_bad_slips() {
        let (engine, dir) = engine_with("private-take", None);
        // A garbage slip is rejected by the codec before anything else.
        assert!(engine.take_offer_slip("not-a-slip").is_err());
        // Our own private offer cannot be self-taken (mirrors take_board_offer).
        let slip = engine
            .make_private_offer(
                Network::Regtest,
                ("btcx".into(), 100),
                ("btc".into(), 50),
                1_700_000_002,
                1_700_000_001,
                None,
                None,
            )
            .unwrap();
        let err = engine.take_offer_slip(&slip).unwrap_err().to_string();
        assert!(err.contains("our own"), "{err}");
        std::fs::remove_dir_all(&dir).ok();
    }

    // ---- handshake cancel + staleness (the 2026-07-03 stuck-`created`
    // incident: a stale take burned the offer and stranded an uncancelable
    // v2 record; see HANDSHAKE_CANCEL_FIX_PLAN.md) ----

    /// A fresh v2 record on `engine` (initiator side), pre-funding.
    fn v2_record(engine: &Engine) -> crate::store::AdaptorSwapRecord {
        let now = local_now() as u32;
        let (rec, _init) = engine
            .adaptor_init(
                Network::Regtest,
                ("btcx".into(), 50_000_000),
                ("btc".into(), 100_000),
                now + 40_000,
                now + 20_000,
            )
            .unwrap();
        rec
    }

    #[test]
    fn followed_display_state_tracks_chain_phases() {
        use crate::reconstruct::SpendKind;
        use LegVerdict::*;
        let unf = Unfunded;
        let fund = FundedLive { confs: 1 };
        let redeem = Spent {
            kind: SpendKind::Redeem,
            spend_confs: 1,
        };
        let refund = Spent {
            kind: SpendKind::Refund,
            spend_confs: 1,
        };
        let s = Engine::followed_display_state_v1;
        // n_a = 4: a taker only reaches FundedA once the maker's leg A is that
        // deep (its FundedA narrate claims the lock is "verified").
        let fund_deep = FundedLive { confs: 4 };
        // Nothing on chain — hold the snapshot state.
        assert_eq!(
            s(State::Accepted, Role::Initiator, &unf, &unf, 4),
            State::Accepted
        );
        // MAKER funded its OWN leg A → FundedA at any depth.
        assert_eq!(
            s(State::Accepted, Role::Initiator, &fund, &unf, 4),
            State::FundedA,
            "maker funded its own leg A"
        );
        // TAKER holds at `accepted` while the maker's leg A is still shallow …
        assert_eq!(
            s(State::Accepted, Role::Participant, &fund, &unf, 4),
            State::Accepted,
            "taker waits for leg A to be n_a-deep"
        );
        // … then advances once leg A is n_a-deep (verified).
        assert_eq!(
            s(State::Accepted, Role::Participant, &fund_deep, &unf, 4),
            State::FundedA,
            "taker: leg A verified"
        );
        // Both legs funded → FundedB (either role).
        assert_eq!(
            s(State::Accepted, Role::Participant, &fund, &fund, 4),
            State::FundedB,
            "both funded"
        );
        assert_eq!(
            s(State::Accepted, Role::Initiator, &fund, &redeem, 4),
            State::RedeemedB,
            "a claim revealed s"
        );
        assert_eq!(
            s(State::Accepted, Role::Initiator, &redeem, &redeem, 4),
            State::Completed,
            "both claimed"
        );
        assert_eq!(
            s(State::Accepted, Role::Initiator, &refund, &unf, 4),
            State::Refunded,
            "a refund"
        );
        // Monotonic — never regress on a flickered/partial verdict.
        assert_eq!(
            s(State::FundedB, Role::Initiator, &fund, &unf, 4),
            State::FundedB,
            "no regress to FundedA"
        );
        assert_eq!(
            s(State::Completed, Role::Participant, &unf, &unf, 4),
            State::Completed,
            "terminal is sticky"
        );

        // v2 twin: the owner executes entirely within `Signed` (never
        // FundedA/FundedB), but the off-chain signing round is NOT chain-visible.
        let s2 = Engine::followed_display_state_v2;
        // Leg A only CONFIRMING (shallow) → hold the imported handshake state; we
        // can't claim "both signed" while the chain still shows it confirming.
        assert_eq!(
            s2(AdaptorState::Accepted, &fund, &unf, 4),
            AdaptorState::Accepted,
            "v2: leg A confirming → not yet Signed"
        );
        // Leg A VERIFIED (n_a-deep) → the executing phase (Signed).
        assert_eq!(
            s2(AdaptorState::Accepted, &fund_deep, &unf, 4),
            AdaptorState::Signed,
            "v2: leg A n_a-deep → Signed"
        );
        // Both legs funded proves signing finished → Signed (even if A shallow).
        assert_eq!(
            s2(AdaptorState::Accepted, &fund, &fund, 4),
            AdaptorState::Signed,
            "v2: both funded → Signed"
        );
        assert_eq!(
            s2(AdaptorState::Signed, &redeem, &redeem, 4),
            AdaptorState::Completed
        );
        assert_eq!(
            s2(AdaptorState::RedeemedB, &unf, &unf, 4),
            AdaptorState::RedeemedB,
            "no regress"
        );
    }

    #[test]
    fn followed_progress_mirrors_the_owners_voice_and_per_side_depth() {
        // Regression for the observer/owner mismatch (main "your lock · 1/2" vs
        // observer "their lock · 1/3"): a followed swap shows the merchant's
        // OWN funded leg as `our_lock` at the counterparty's acting depth
        // (`their_n`), and the counterparty's leg as `their_lock` at our depth.
        use Role::*;
        // Taker (participant): ours = leg B, theirs = leg A. Maker requires 2
        // confs on leg B (their_n_b), taker's own config wants 3 (n_b), 5 on A.
        let d = |leg_b| Engine::followed_leg_display(Participant, leg_b, 5, 3, Some(4), Some(2));
        assert_eq!(
            d(true),
            ("our_lock", 2),
            "taker's own leg B → our_lock · their_n_b"
        );
        assert_eq!(
            d(false),
            ("their_lock", 5),
            "maker's leg A → their_lock · our n_a"
        );

        // Maker (initiator): ours = leg A, theirs = leg B.
        let d = |leg_b| Engine::followed_leg_display(Initiator, leg_b, 5, 3, Some(4), Some(2));
        assert_eq!(
            d(false),
            ("our_lock", 4),
            "maker's own leg A → our_lock · their_n_a"
        );
        assert_eq!(
            d(true),
            ("their_lock", 3),
            "taker's leg B → their_lock · our n_b"
        );

        // Missing advisory their_n → fall back to our own depth.
        assert_eq!(
            Engine::followed_leg_display(Participant, true, 5, 3, None, None),
            ("our_lock", 3)
        );
    }

    #[test]
    fn followed_await_lock_voice_names_the_side_that_must_act() {
        // Regression for the observer showing "awaiting their lock" where the
        // owner would show "awaiting your lock": the awaited (not-yet-broadcast)
        // lock is OURS when the awaited leg is ours — participant funds B,
        // initiator funds A — mirroring `followed_leg_display`'s ownership.
        use Role::*;
        // Taker (participant): the FIRST lock (leg A) is the maker's → theirs;
        // the SECOND (leg B, after A buries) is the taker's OWN → ours.
        assert_eq!(
            Engine::followed_await_lock_voice(Participant, false),
            "awaiting_lock",
            "participant awaits the maker's leg A first"
        );
        assert_eq!(
            Engine::followed_await_lock_voice(Participant, true),
            "awaiting_our_lock",
            "participant then awaits its OWN leg B"
        );
        // Maker (initiator): the FIRST lock (leg A) is its OWN → ours; leg B is
        // the taker's → theirs.
        assert_eq!(
            Engine::followed_await_lock_voice(Initiator, false),
            "awaiting_our_lock",
            "initiator awaits its OWN leg A first"
        );
        assert_eq!(
            Engine::followed_await_lock_voice(Initiator, true),
            "awaiting_lock",
            "initiator then awaits the taker's leg B"
        );
    }

    #[test]
    fn follow_purge_gates_on_our_settlement_leg_at_its_own_target() {
        // A followed row must clear once OUR leg is spent deep at ITS OWN target —
        // never waiting on the counterparty's co-leg depth OR its (possibly
        // deeper) target. Redeem→received leg, refund→funded leg (settlementLeg).
        use crate::reconstruct::SpendKind::*;
        use Role::*;
        // Per-side targets: leg A needs 4, leg B needs 6 (btc/btcx in the field).
        let (na, nb) = (4u32, 6u32);
        // Success (both redeem): participant receives A (target 4), initiator
        // receives B (target 6). THE FIX: our leg at its own target clears even
        // though the co-leg has NOT reached its deeper target.
        assert!(
            Engine::follow_purge_ok(Participant, &Redeem, &Redeem, 4, 4, na, nb),
            "participant clears at received-leg-A target 4, not co-leg B's 6"
        );
        assert!(
            !Engine::follow_purge_ok(Participant, &Redeem, &Redeem, 3, 6, na, nb),
            "participant NOT cleared while received leg A is shallow (3<4)"
        );
        assert!(
            Engine::follow_purge_ok(Initiator, &Redeem, &Redeem, 1, 6, na, nb),
            "initiator clears at received-leg-B target 6 regardless of co-leg A"
        );
        // Refund (both refund): participant funded B (target 6), initiator funded
        // A (target 4).
        assert!(Engine::follow_purge_ok(
            Participant,
            &Refund,
            &Refund,
            1,
            6,
            na,
            nb
        ));
        assert!(Engine::follow_purge_ok(
            Initiator, &Refund, &Refund, 4, 1, na, nb
        ));
        // Mixed (§7.4) is ambiguous → shallower leg at the stricter target.
        assert!(!Engine::follow_purge_ok(
            Participant,
            &Redeem,
            &Refund,
            6,
            2,
            na,
            nb
        ));
        assert!(Engine::follow_purge_ok(
            Participant,
            &Redeem,
            &Refund,
            6,
            6,
            na,
            nb
        ));
    }

    fn spent_leg(
        kind: crate::reconstruct::SpendKind,
        confs: u64,
        tag: char,
    ) -> crate::reconstruct::SpentLeg {
        crate::reconstruct::SpentLeg {
            outpoint: OutPoint {
                txid: bitcoin::Txid::from_str(&tag.to_string().repeat(64)).unwrap(),
                vout: 0,
            },
            funding_height: 100,
            spend_txid: tag.to_string().repeat(64),
            spend_height: 110,
            spend_confs: confs,
            kind,
            spend_tx_hex: format!("00{tag}{tag}"),
        }
    }

    #[test]
    fn settled_terminal_maps_role_to_our_settlement_leg() {
        // The ONE settled-swap matrix (#201) shared by adoption fast-forward
        // and the driver reconcile: any redeem → Completed with OUR claim leg
        // as final (initiator claims B, participant claims A); double refund →
        // Refunded with OUR funded leg as final (initiator funded A,
        // participant funded B). Getting this backwards misreads a refund as a
        // completion — the money-critical mapping the issue calls out.
        use crate::reconstruct::SpendKind::*;
        use Role::*;
        let (ra, rb) = (spent_leg(Redeem, 5, 'a'), spent_leg(Redeem, 5, 'b'));
        let (fa, fb) = (spent_leg(Refund, 5, 'c'), spent_leg(Refund, 5, 'd'));

        let (state, ours, detail) = Engine::v1_settled_terminal(Initiator, &ra, &rb);
        assert_eq!(state, State::Completed);
        assert_eq!(
            ours.unwrap().spend_txid,
            rb.spend_txid,
            "initiator's claim is leg B"
        );
        assert!(!detail.contains("§7.4"), "clean completion is not mixed");

        let (state, ours, _) = Engine::v1_settled_terminal(Participant, &ra, &rb);
        assert_eq!(state, State::Completed);
        assert_eq!(
            ours.unwrap().spend_txid,
            ra.spend_txid,
            "participant's claim is leg A"
        );

        let (state, ours, _) = Engine::v1_settled_terminal(Initiator, &fa, &fb);
        assert_eq!(state, State::Refunded);
        assert_eq!(
            ours.unwrap().spend_txid,
            fa.spend_txid,
            "initiator refunds its leg A"
        );

        let (state, ours, _) = Engine::v1_settled_terminal(Participant, &fa, &fb);
        assert_eq!(state, State::Refunded);
        assert_eq!(
            ours.unwrap().spend_txid,
            fb.spend_txid,
            "participant refunds its leg B"
        );

        // Mixed spends (§7.4 double-spend window) are flagged for history.
        let (state, _, detail) = Engine::v1_settled_terminal(Initiator, &fa, &rb);
        assert_eq!(state, State::Completed, "a redeem is what moved value");
        assert!(detail.contains("§7.4"), "mixed settlement must be flagged");

        // v2 twin — also asserts WHICH per-leg final_* slot our spend fills.
        let (state, ours_a, ours, _) = Engine::v2_settled_terminal(Initiator, &ra, &rb);
        assert_eq!(state, AdaptorState::Completed);
        assert!(!ours_a, "initiator's v2 claim lands in final_txid_b");
        assert_eq!(ours.unwrap().spend_txid, rb.spend_txid);
        let (state, ours_a, ours, _) = Engine::v2_settled_terminal(Participant, &ra, &rb);
        assert_eq!(state, AdaptorState::Completed);
        assert!(ours_a, "participant's v2 claim lands in final_txid_a");
        assert_eq!(ours.unwrap().spend_txid, ra.spend_txid);
        let (state, ours_a, _, _) = Engine::v2_settled_terminal(Initiator, &fa, &fb);
        assert_eq!(state, AdaptorState::Refunded);
        assert!(ours_a, "initiator's v2 refund lands in final_txid_a");
        let (state, ours_a, _, _) = Engine::v2_settled_terminal(Participant, &fa, &fb);
        assert_eq!(state, AdaptorState::Refunded);
        assert!(!ours_a, "participant's v2 refund lands in final_txid_b");
    }

    #[test]
    fn mixed_settlements_do_not_adopt_the_counterpartys_spend() {
        use crate::reconstruct::SpendKind::*;
        for role in [Role::Initiator, Role::Participant] {
            let (sa, sb) = if role == Role::Participant {
                (spent_leg(Refund, 6, 'a'), spent_leg(Redeem, 6, 'b'))
            } else {
                (spent_leg(Redeem, 6, 'a'), spent_leg(Refund, 6, 'b'))
            };
            let (state, ours, detail) = Engine::v1_settled_terminal(role, &sa, &sb);
            assert_eq!(state, State::Refunded);
            assert!(ours.is_none());
            assert!(detail.contains("loss:"));
            let (state, _, ours, detail) = Engine::v2_settled_terminal(role, &sa, &sb);
            assert_eq!(state, AdaptorState::Refunded);
            assert!(ours.is_none());
            assert!(detail.contains("loss:"));
        }
    }

    #[test]
    fn missing_inputs_abandons_only_participant_claims_and_rearms_reconcile() {
        let (engine, dir) = engine_with("claim-rejection", None);
        let (mut v1, _) = engine
            .offer(
                Network::Regtest,
                ("btcx".into(), 50_000_000),
                ("btc".into(), 100_000),
                1_700_040_000,
                1_700_020_000,
                None,
                None,
            )
            .unwrap();
        let mut v2 = v2_record(&engine);
        v1.role = Role::Participant;
        v2.role = Role::Participant;
        v1.state = State::Completed;
        v2.state = AdaptorState::Completed;
        v1.final_txid = Some("11".repeat(32));
        v1.final_tx_hex = Some("deadbeef".into());
        v2.final_txid_a = v1.final_txid.clone();
        v2.final_tx_a_hex = v1.final_tx_hex.clone();
        engine.store.put(&v1).unwrap();
        engine.store.put_adaptor(&v2).unwrap();
        for sid in [&v1.swap_id, &v2.swap_id] {
            engine
                .store
                .meta_set(&format!("claim_pending:{sid}"), "pending")
                .unwrap();
            engine.mark_reconciled(sid);
        }
        let policy: anyhow::Error = crate::rpc::RpcError {
            code: -26,
            message: "min relay fee not met".into(),
        }
        .into();
        assert!(!engine.reject_v1_claim(&v1, &policy).unwrap());
        assert!(!engine.reject_v2_claim(&v2, &policy).unwrap());
        let spent: anyhow::Error = crate::rpc::RpcError {
            code: -25,
            message: "bad-txns-inputs-missingorspent".into(),
        }
        .into();
        assert!(engine.reject_v1_claim(&v1, &spent).unwrap());
        assert!(engine.reject_v2_claim(&v2, &spent).unwrap());
        let saved = engine.store.get(&v1.swap_id).unwrap();
        assert_eq!(saved.state, State::FundedB);
        assert!(saved.final_txid.is_none() && saved.final_tx_hex.is_none());
        let saved = engine.store.get_adaptor(&v2.swap_id).unwrap();
        assert_eq!(saved.state, AdaptorState::Signed);
        assert!(saved.final_txid_a.is_none() && saved.final_tx_a_hex.is_none());
        for sid in [&v1.swap_id, &v2.swap_id] {
            assert!(engine.reconcile_pending(sid));
            assert!(engine
                .store
                .meta_get(&format!("claim_pending:{sid}"))
                .unwrap()
                .is_none());
        }
        v1.role = Role::Initiator;
        v2.role = Role::Initiator;
        assert!(!engine.reject_v1_claim(&v1, &spent).unwrap());
        assert!(!engine.reject_v2_claim(&v2, &spent).unwrap());
        v1.role = Role::Participant;
        v2.role = Role::Participant;
        v1.state = State::Refunded;
        v2.state = AdaptorState::Refunded;
        assert!(!engine.reject_v1_claim(&v1, &spent).unwrap());
        assert!(!engine.reject_v2_claim(&v2, &spent).unwrap());
        // Settled records retire even malformed pending bytes before any RPC.
        v1.settled = true;
        v2.settled = true;
        for sid in [&v1.swap_id, &v2.swap_id] {
            engine
                .store
                .meta_set(&format!("claim_pending:{sid}"), "pending")
                .unwrap();
        }
        assert!(engine.tick_one(&v1).unwrap().is_none());
        assert!(engine.adaptor_tick_one(&v2).unwrap().is_none());
        for sid in [&v1.swap_id, &v2.swap_id] {
            assert!(engine
                .store
                .meta_get(&format!("claim_pending:{sid}"))
                .unwrap()
                .is_none());
        }
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn reconcile_pass_runs_once_then_rearms_on_request() {
        // #201 cadence bookkeeping: every swap owes ONE reconcile per process
        // start; a terminal record settles the debt without chain reads; an
        // anomaly trigger (request_reconcile) re-arms it. An inconclusive
        // classification (here: no backend configured at all) must NOT mark —
        // the pass retries next tick instead of silently giving up.
        let (engine, dir) = engine_with("reconcile-cadence", None);
        let (mut rec, _init) = engine
            .offer(
                Network::Regtest,
                ("btcx".into(), 1000),
                ("btc".into(), 1000),
                1_700_000_002,
                1_700_000_001,
                None,
                None,
            )
            .unwrap();

        assert!(
            engine.reconcile_pending(&rec.swap_id),
            "fresh process → every driven swap owes a reconcile"
        );
        // Pre-accept, no backends: classification is inconclusive → stays
        // pending, no terminal write, no error.
        assert!(engine
            .reconcile_driven_v1(&rec)
            .expect("inconclusive is not an error")
            .is_none());
        assert!(
            engine.reconcile_pending(&rec.swap_id),
            "inconclusive must retry, not mark"
        );
        // Unsettled terminal records still owe chain truth; only the settled
        // latch authorizes skipping classification.
        rec.state = State::Completed;
        engine.reconcile_driven_v1(&rec).unwrap();
        assert!(engine.reconcile_pending(&rec.swap_id));
        rec.state = State::Refunded;
        engine.reconcile_driven_v1(&rec).unwrap();
        assert!(engine.reconcile_pending(&rec.swap_id));
        rec.settled = true;
        engine.store.put(&rec).unwrap();
        assert!(engine.reconcile_driven_v1(&rec).unwrap().is_none());
        assert!(
            !engine.reconcile_pending(&rec.swap_id),
            "terminal record settles the reconcile debt"
        );
        // An anomaly trigger re-arms the pass.
        engine.request_reconcile(&rec.swap_id);
        assert!(engine.reconcile_pending(&rec.swap_id));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn v2_takeover_payout_picks_the_redeemed_legs_sweep() {
        // The payout-custody gate must check the sweep of the leg THIS role
        // would redeem (initiator → leg B, participant → leg A), and skip the
        // check when the sweep is unset (seed-derived destination, always ours).
        let (engine, dir) = engine_with("v2-payout-sel", None);
        let mut rec = v2_record(&engine);
        rec.sweep_a = Some("addr_a".into());
        rec.sweep_b = Some("addr_b".into());

        rec.role = Role::Initiator;
        let (addr, chain) = Engine::v2_takeover_payout(&rec).expect("initiator has a sweep");
        assert_eq!(addr, "addr_b", "initiator redeems leg B");
        assert_eq!(chain.coin_id, rec.chain_b.coin_id);

        rec.role = Role::Participant;
        let (addr, chain) = Engine::v2_takeover_payout(&rec).expect("participant has a sweep");
        assert_eq!(addr, "addr_a", "participant redeems leg A");
        assert_eq!(chain.coin_id, rec.chain_a.coin_id);

        // Unset / empty sweep → nothing to gate (fallback dest is seed-derived).
        rec.sweep_a = None;
        assert!(Engine::v2_takeover_payout(&rec).is_none());
        rec.role = Role::Initiator;
        rec.sweep_b = Some(String::new());
        assert!(Engine::v2_takeover_payout(&rec).is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn adaptor_abort_flips_prefunding_and_refuses_after_our_funding() {
        let (alice, ad) = engine_with("v2-abort-alice", None);
        let (bob, bd) = engine_with("v2-abort-bob", None);

        // Initiator, nothing funded → abort succeeds and persists.
        let rec = v2_record(&alice);
        let aborted = alice.adaptor_abort(&rec.swap_id, "test").unwrap();
        assert_eq!(aborted.state, AdaptorState::Aborted);
        assert_eq!(
            alice.store.get_adaptor(&rec.swap_id).unwrap().state,
            AdaptorState::Aborted
        );

        // Initiator with leg A funded → refused (refund is the only exit).
        let mut rec = v2_record(&alice);
        rec.funding_a_txid = Some("aa".repeat(32));
        alice.store.put_adaptor(&rec).unwrap();
        let err = alice
            .adaptor_abort(&rec.swap_id, "x")
            .unwrap_err()
            .to_string();
        assert!(err.contains("funded"), "{err}");

        // Participant: gate is OUR leg (B) — the counterparty's leg-A funding
        // does not block our abort (we lose nothing by walking away).
        let (_arec, init) = alice
            .adaptor_init(
                Network::Regtest,
                ("btcx".into(), 1_000),
                ("btc".into(), 500),
                local_now() as u32 + 40_000,
                local_now() as u32 + 20_000,
            )
            .unwrap();
        let (mut brec, _accept) = bob.adaptor_accept(&init).unwrap();
        brec.funding_a_txid = Some("bb".repeat(32));
        bob.store.put_adaptor(&brec).unwrap();
        assert_eq!(
            bob.adaptor_abort(&brec.swap_id, "x").unwrap().state,
            AdaptorState::Aborted
        );
        // …but not once WE funded leg B.
        let (_arec2, init2) = alice
            .adaptor_init(
                Network::Regtest,
                ("btcx".into(), 2_000),
                ("btc".into(), 900),
                local_now() as u32 + 40_000,
                local_now() as u32 + 20_000,
            )
            .unwrap();
        let (mut brec2, _accept2) = bob.adaptor_accept(&init2).unwrap();
        brec2.funding_b_txid = Some("cc".repeat(32));
        bob.store.put_adaptor(&brec2).unwrap();
        assert!(bob.adaptor_abort(&brec2.swap_id, "x").is_err());

        std::fs::remove_dir_all(&ad).ok();
        std::fs::remove_dir_all(&bd).ok();
    }

    #[test]
    fn recv_abort_flips_v2_only_from_pinned_counterparty_and_only_prefunding() {
        let (alice, ad) = engine_with("v2-recv-abort-alice", None);
        let (bob, bd) = engine_with("v2-recv-abort-bob", None);
        let (carol, cd) = engine_with("v2-recv-abort-carol", None);
        let bob_id = bob.identity().unwrap();

        // Pinned counterparty aborts a pre-funding record → flips.
        let mut rec = v2_record(&alice);
        rec.counterparty_identity = Some(bob_id.clone());
        alice.store.put_adaptor(&rec).unwrap();
        let abort = bob
            .signed_envelope(
                "abort",
                &rec.swap_id,
                serde_json::json!({ "reason": "bye" }),
            )
            .unwrap();
        let ev = alice.recv_abort(&abort).unwrap().unwrap();
        assert_eq!(ev.action, "counterparty-abort");
        assert_eq!(
            alice.store.get_adaptor(&rec.swap_id).unwrap().state,
            AdaptorState::Aborted
        );

        // A third party's signed abort is refused and flips nothing.
        let mut rec = v2_record(&alice);
        rec.counterparty_identity = Some(bob_id.clone());
        alice.store.put_adaptor(&rec).unwrap();
        let forged = carol
            .signed_envelope(
                "abort",
                &rec.swap_id,
                serde_json::json!({ "reason": "hah" }),
            )
            .unwrap();
        assert!(alice.recv_abort(&forged).is_err());
        assert_eq!(
            alice.store.get_adaptor(&rec.swap_id).unwrap().state,
            AdaptorState::Created
        );

        // Once our leg is funded the abort is advisory only.
        let mut rec = v2_record(&alice);
        rec.counterparty_identity = Some(bob_id);
        rec.funding_a_txid = Some("dd".repeat(32));
        alice.store.put_adaptor(&rec).unwrap();
        let abort = bob
            .signed_envelope(
                "abort",
                &rec.swap_id,
                serde_json::json!({ "reason": "bye" }),
            )
            .unwrap();
        let ev = alice.recv_abort(&abort).unwrap().unwrap();
        assert!(ev.detail.contains("ignored"), "{}", ev.detail);
        assert_eq!(
            alice.store.get_adaptor(&rec.swap_id).unwrap().state,
            AdaptorState::Created
        );

        std::fs::remove_dir_all(&ad).ok();
        std::fs::remove_dir_all(&bd).ok();
        std::fs::remove_dir_all(&cd).ok();
    }

    #[test]
    fn recv_abort_resolves_offer_id_via_served_marker() {
        // The taker may never have learned the swap id (its pending take
        // pruned before our init arrived) — it cancels by OFFER id and the
        // served marker maps that to the record the take created.
        let (alice, ad) = engine_with("v2-offer-abort-alice", None);
        let (bob, bd) = engine_with("v2-offer-abort-bob", None);
        let (carol, cd) = engine_with("v2-offer-abort-carol", None);
        let bob_id = bob.identity().unwrap();

        let mut rec = v2_record(&alice);
        rec.counterparty_identity = Some(bob_id);
        alice.store.put_adaptor(&rec).unwrap();
        alice
            .store
            .meta_set("offer_served:offer-Z", &rec.swap_id)
            .unwrap();

        // Wrong sender first: refused, nothing flips.
        let forged = carol
            .signed_envelope("abort", "offer-Z", serde_json::json!({ "reason": "hah" }))
            .unwrap();
        assert!(alice.recv_abort(&forged).is_err());
        assert_eq!(
            alice.store.get_adaptor(&rec.swap_id).unwrap().state,
            AdaptorState::Created
        );

        // The pinned taker cancelling by offer id aborts the record.
        let abort = bob
            .signed_envelope(
                "abort",
                "offer-Z",
                serde_json::json!({ "reason": "gave up" }),
            )
            .unwrap();
        let ev = alice.recv_abort(&abort).unwrap().unwrap();
        assert_eq!(ev.action, "counterparty-abort");
        assert_eq!(ev.swap_id, rec.swap_id);
        assert_eq!(
            alice.store.get_adaptor(&rec.swap_id).unwrap().state,
            AdaptorState::Aborted
        );

        std::fs::remove_dir_all(&ad).ok();
        std::fs::remove_dir_all(&bd).ok();
        std::fs::remove_dir_all(&cd).ok();
    }

    #[test]
    fn cancel_pending_take_removes_the_take() {
        let (engine, dir) = engine_with("cancel-take", None);
        engine
            .store
            .put_pending_take("offer-A", &pending_offer_from("some-maker"), 1)
            .unwrap();
        // The relay notify is best-effort (no boards here) — the local
        // removal must succeed regardless.
        engine.cancel_pending_take("offer-A").unwrap();
        assert!(engine.store.pending_takes().unwrap().is_empty());
        // Cancelling a take we don't hold errors.
        assert!(engine.cancel_pending_take("offer-A").is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn v2_prefunding_timeout_aborts_silently() {
        let (alice, dir) = engine_with("v2-timeout", None);
        let stale = local_now() - PRE_FUNDING_TIMEOUT_SECS - 5;

        // Created + past the window + nothing funded → aborted by the tick.
        let mut rec = v2_record(&alice);
        rec.created_at = stale;
        alice.store.put_adaptor(&rec).unwrap();
        let ev = alice.adaptor_tick_one(&rec).unwrap().unwrap();
        assert_eq!(ev.action, "abort-timeout");
        assert_eq!(
            alice.store.get_adaptor(&rec.swap_id).unwrap().state,
            AdaptorState::Aborted
        );

        // Accepted is still strictly pre-funding → also covered.
        let mut rec = v2_record(&alice);
        rec.state = AdaptorState::Accepted;
        rec.created_at = stale;
        alice.store.put_adaptor(&rec).unwrap();
        let ev = alice.adaptor_tick_one(&rec).unwrap().unwrap();
        assert_eq!(ev.action, "abort-timeout");

        // created_at == 0 (pre-timestamp record) must NOT read as infinitely
        // old: the tick leaves it alone.
        let mut rec = v2_record(&alice);
        rec.created_at = 0;
        alice.store.put_adaptor(&rec).unwrap();
        assert!(alice.adaptor_tick_one(&rec).unwrap().is_none());
        assert_eq!(
            alice.store.get_adaptor(&rec.swap_id).unwrap().state,
            AdaptorState::Created
        );

        // A funding pointer disarms the timeout (belt-and-braces guard).
        let mut rec = v2_record(&alice);
        rec.created_at = stale;
        rec.funding_a_txid = Some("ee".repeat(32));
        alice.store.put_adaptor(&rec).unwrap();
        let _ = alice.adaptor_tick_one(&rec); // may err (no backends here)
        assert_ne!(
            alice.store.get_adaptor(&rec.swap_id).unwrap().state,
            AdaptorState::Aborted
        );

        // Signed is excluded — funding may already be in flight there.
        let mut rec = v2_record(&alice);
        rec.state = AdaptorState::Signed;
        rec.created_at = stale;
        alice.store.put_adaptor(&rec).unwrap();
        let _ = alice.adaptor_tick_one(&rec); // may err (no backends here)
        assert_ne!(
            alice.store.get_adaptor(&rec.swap_id).unwrap().state,
            AdaptorState::Aborted
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn stale_take_is_dropped_before_any_side_effect() {
        let (maker, md) = engine_with("stale-take-maker", None);
        let (taker, td) = engine_with("stale-take-taker", None);

        // A real signed offer of ours (the slip codec hands back the envelope).
        let slip = maker
            .make_private_offer(
                Network::Regtest,
                ("btcx".into(), 100),
                ("btc".into(), 50),
                1_700_000_002,
                1_700_000_001,
                None,
                None,
            )
            .unwrap();
        let offer = pact_proto::slip::decode_slip(&slip).unwrap();
        let offer_id = offer.swap_id.clone();
        let take_with = |taken_at: serde_json::Value| {
            taker
                .signed_envelope(
                    "take",
                    &offer_id,
                    serde_json::json!({
                        "offer": serde_json::to_value(&offer).unwrap(),
                        "taken_at": taken_at,
                    }),
                )
                .unwrap()
        };
        let no_side_effects = |maker: &Engine| {
            assert!(maker
                .store
                .meta_get(&format!("offer_served:{offer_id}"))
                .unwrap()
                .is_none());
            assert!(maker
                .store
                .meta_get(&format!("offer_revoked:{offer_id}"))
                .unwrap()
                .is_none());
            assert!(maker.store.list().unwrap().is_empty());
            assert!(maker.store.list_adaptor().unwrap().is_empty());
        };

        // Older than the taker's own prune window → dropped silently, the
        // offer is NOT burned, no record is created.
        let stale = take_with(serde_json::json!(
            local_now() - PRE_FUNDING_TIMEOUT_SECS - 5
        ));
        let ev = maker.handle_relay_envelope(&stale).unwrap().unwrap();
        assert_eq!(ev.action, "take-stale");
        no_side_effects(&maker);

        // A take without the (required) stamp is treated as stale.
        let unstamped = take_with(serde_json::Value::Null);
        let ev = maker.handle_relay_envelope(&unstamped).unwrap().unwrap();
        assert_eq!(ev.action, "take-stale");
        no_side_effects(&maker);

        // A fresh take gets PAST the gate: with no chain backends configured
        // here it then fails on chain access — but is NOT "take-stale", and
        // still nothing was burned before that failure.
        let fresh = take_with(serde_json::json!(local_now()));
        assert!(maker.handle_relay_envelope(&fresh).is_err());
        no_side_effects(&maker);

        std::fs::remove_dir_all(&md).ok();
        std::fs::remove_dir_all(&td).ok();
    }

    /// 2026-08-10 post-mortem: the settlement-race winner proof. A tx is
    /// adopted as our own settlement only on positive evidence — destination
    /// match for any settlement, preimage reveal for redeems only.
    #[test]
    fn settlement_winner_proof() {
        use bitcoin::hashes::{sha256, Hash};
        let outpoint = OutPoint {
            txid: "1111111111111111111111111111111111111111111111111111111111111111"
                .parse()
                .unwrap(),
            vout: 0,
        };
        let dest = bitcoin::ScriptBuf::from_bytes(vec![0x00, 0x14]);
        let other = bitcoin::ScriptBuf::from_bytes(vec![0x51]);
        let preimage = [7u8; 32];
        let hash_h = sha256::Hash::hash(&preimage).to_byte_array();
        let spend = |spk: &bitcoin::ScriptBuf, witness_item: Option<[u8; 32]>| {
            let mut witness = bitcoin::Witness::new();
            if let Some(item) = witness_item {
                witness.push(item);
            }
            bitcoin::Transaction {
                version: bitcoin::transaction::Version::TWO,
                lock_time: bitcoin::absolute::LockTime::ZERO,
                input: vec![bitcoin::TxIn {
                    previous_output: outpoint,
                    script_sig: bitcoin::ScriptBuf::new(),
                    sequence: bitcoin::Sequence::ENABLE_RBF_NO_LOCKTIME,
                    witness,
                }],
                output: vec![bitcoin::TxOut {
                    value: bitcoin::Amount::from_sat(1000),
                    script_pubkey: spk.clone(),
                }],
            }
        };

        // Destination match proves ours, redeem or refund.
        assert!(settlement_spend_is_ours(
            &spend(&dest, None),
            outpoint,
            &dest,
            &hash_h,
            true
        ));
        assert!(settlement_spend_is_ours(
            &spend(&dest, None),
            outpoint,
            &dest,
            &hash_h,
            false
        ));
        // Preimage reveal proves a REDEEM (same-seed machine, own address)…
        assert!(settlement_spend_is_ours(
            &spend(&other, Some(preimage)),
            outpoint,
            &dest,
            &hash_h,
            true
        ));
        // …but NEVER a refund: a preimage spend of our refund leg is the
        // counterparty's redeem winning the §7.4 race.
        assert!(!settlement_spend_is_ours(
            &spend(&other, Some(preimage)),
            outpoint,
            &dest,
            &hash_h,
            false
        ));
        // No proof at all → foreign.
        assert!(!settlement_spend_is_ours(
            &spend(&other, Some([8u8; 32])),
            outpoint,
            &dest,
            &hash_h,
            true
        ));
        // A tx that doesn't even spend the outpoint never qualifies.
        let mut not_spending = spend(&dest, None);
        not_spending.input[0].previous_output.vout = 9;
        assert!(!settlement_spend_is_ours(
            &not_spending,
            outpoint,
            &dest,
            &hash_h,
            true
        ));
    }

    /// The -25 family must be classified as "inputs spent → reconcile", and
    /// benign rejections must not.
    #[test]
    fn inputs_spent_error_classification() {
        let spent = anyhow::anyhow!("sendrawtransaction: bad-txns-inputs-missingorspent");
        assert!(crate::chain::is_inputs_spent(&spent));
        let conflict = anyhow::anyhow!("broadcast: txn-mempool-conflict");
        assert!(crate::chain::is_inputs_spent(&conflict));
        let rule4 = anyhow::anyhow!("insufficient fee, rejecting replacement");
        assert!(!crate::chain::is_inputs_spent(&rule4));
        let unrelated = anyhow::anyhow!("connection refused");
        assert!(!crate::chain::is_inputs_spent(&unrelated));
    }

    /// Hard-P2 queue plumbing (2026-08-09): the insufficient-funds
    /// classification both wallets produce, and the typed FundingQueued
    /// marker the arms downcast on.
    #[test]
    fn funding_queued_classification() {
        // bdk phrasing and Core phrasing both classify.
        let bdk = anyhow::anyhow!(
            "building tx: Insufficient funds: 9000 sat available of 50000 sat needed"
        );
        assert!(crate::chain::is_insufficient_funds(&bdk));
        let core = anyhow::anyhow!("RPC error -6: Insufficient funds");
        assert!(crate::chain::is_insufficient_funds(&core));
        let unrelated = anyhow::anyhow!("connection refused");
        assert!(!crate::chain::is_insufficient_funds(&unrelated));

        // The typed marker survives an anyhow round-trip (what the arms do).
        let err = anyhow::Error::new(FundingQueued {
            needed_sat: 50_000,
            total_spendable_sat: 69_000,
        });
        let q = err
            .downcast_ref::<FundingQueued>()
            .expect("downcast must see the marker");
        assert_eq!((q.needed_sat, q.total_spendable_sat), (50_000, 69_000));
        assert!(format!("{err:#}").contains("funding queued"));
    }

    /// Chains without BIP113 (lock-time skew 2 h) push Bob's fund
    /// deadline and the T1 − T2 gap; a per-chain confirmation default wins.
    #[test]
    fn wallet_kind_follows_capabilities() {
        use crate::keys::DescriptorKind;
        let caps = |segwit_v0, taproot| registry::Capabilities {
            cltv: true,
            segwit_v0,
            taproot,
        };
        assert_eq!(wallet_kind(caps(true, true)), DescriptorKind::Bip86);
        assert_eq!(wallet_kind(caps(true, false)), DescriptorKind::Bip84);
        assert_eq!(wallet_kind(caps(false, false)), DescriptorKind::Bip44);
        // The Taproot coins keep the BIP-86 wallet they always had; the
        // Dogecoin family gets BIP-44.
        for id in ["btcx", "btc", "ltc"] {
            assert_eq!(wallet_kind_for(id).unwrap(), DescriptorKind::Bip86);
        }
        for id in ["doge", "pep"] {
            assert_eq!(wallet_kind_for(id).unwrap(), DescriptorKind::Bip44);
        }
    }

    #[test]
    fn locktime_skew_widens_offer_rules_and_conf_default_overrides() {
        let h = 3600u32;
        let s = 7200u64; // 2 h skew
                         // BTC/LTC (no skew): upstream rules.
        assert!(validate_offer_offsets_skewed(Network::Mainnet, 12 * h, 6 * h, 0, 0).is_ok());
        assert!(validate_offer_offsets_skewed(Network::Mainnet, 7 * h, 3 * h, 0, 0).is_ok());
        // PEP as chain B: Bob must fund >= 3 h + 2 h before T2.
        assert!(validate_offer_offsets_skewed(Network::Mainnet, 9 * h, 4 * h, 0, s).is_err());
        assert!(validate_offer_offsets_skewed(Network::Mainnet, 9 * h, 5 * h, 0, s).is_ok());
        // PEP as chain A, LTC as B: T1 − T2 >= 4 h + 2 h.
        assert!(validate_offer_offsets_skewed(Network::Mainnet, 11 * h, 6 * h, s, 0).is_err());
        assert!(validate_offer_offsets_skewed(Network::Mainnet, 12 * h, 6 * h, s, 0).is_ok());
        // Satchel's "short" preset (12 h / 6 h) still works for PEP<->LTC both ways
        // and PEP<->DOGE.
        for (a, b) in [(s, 0), (0, s), (s, s)] {
            assert!(validate_offer_offsets_skewed(Network::Mainnet, 12 * h, 6 * h, a, b).is_ok());
        }
        // Regtest stays exempt.
        assert!(validate_offer_offsets_skewed(Network::Regtest, 2, 1, s, s).is_ok());

        // The accept side enforces the same widened profile (absolute times).
        let now = 1_800_000_000u64;
        let at = |hours: u32| (now as u32) + hours * h;
        assert!(check_timelock_profile(now, at(7), at(3), 0, 0).is_ok());
        // Skewed chain B: T2 must be ≥ 3 h + 2 h away.
        assert!(check_timelock_profile(now, at(9), at(4), 0, s).is_err());
        assert!(check_timelock_profile(now, at(9), at(5), 0, s).is_ok());
        // Skewed chain A only: T1 − T2 must be ≥ 4 h + 2 h.
        assert!(check_timelock_profile(now, at(11), at(6), s, 0).is_err());
        assert!(check_timelock_profile(now, at(12), at(6), s, 0).is_ok());
        // Both skewed: BOTH rules stay widened — chain B's skew buys the
        // participant nothing back on chain A.
        assert!(check_timelock_profile(now, at(9), at(5), s, s).is_err());
        assert!(check_timelock_profile(now, at(11), at(5), s, s).is_ok());
        assert_eq!(min_timelock_gap(s, s), min_timelock_gap(s, 0));
        assert!(validate_offer_offsets_skewed(Network::Mainnet, 9 * h, 5 * h, s, s).is_err());
        assert!(validate_offer_offsets_skewed(Network::Mainnet, 11 * h, 5 * h, s, s).is_ok());
        // Inverted order and the 48 h cap are unaffected.
        assert!(check_timelock_profile(now, at(5), at(6), 0, 0).is_err());
        assert!(check_timelock_profile(now, at(49), at(6), 0, 0).is_err());

        let fast = ChainParams {
            target_spacing_secs: 60,
            ..crate::params::BTC_MAINNET
        };
        let policy = crate::registry::SwapPolicy {
            locktime_skew_secs: 7200,
            default_confirmations: Some(60),
        };
        assert_eq!(default_confirmations_with(&fast, policy), 60);
        // Without an override, the generic spacing rule (10 for fast chains).
        let generic = crate::registry::SwapPolicy::default();
        assert_eq!(default_confirmations_with(&fast, generic), 10);
        assert_eq!(default_confirmations(&fast), 10);
        // Regtest ignores the override.
        let fast_rt = ChainParams {
            network: Network::Regtest,
            ..fast
        };
        assert_eq!(default_confirmations_with(&fast_rt, policy), 1);
    }

    // ---- the v1 handshake for a swap with an account leg ---------------------
    #[cfg(feature = "account-coins")]
    fn mixed_handshake(
        tag: &str,
        give: &str,
        get: &str,
    ) -> (SwapRecord, SwapRecord, Engine, Engine) {
        let (alice, ad) = engine_with(&format!("{tag}-alice"), None);
        let (bob, bd) = engine_with(&format!("{tag}-bob"), None);
        let now = local_now() as u32;
        let (_, init) = alice
            .offer(
                Network::Testnet,
                (give.into(), 100_000),
                (get.into(), 100_000),
                now + 12 * 3600,
                now + 6 * 3600,
                None,
                None,
            )
            .unwrap();
        let (bob_rec, accept) = bob.accept(&init).unwrap();
        let alice_rec = alice.recv(&accept).unwrap();
        std::fs::remove_dir_all(ad).ok();
        std::fs::remove_dir_all(bd).ok();
        (alice_rec, bob_rec, alice, bob)
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn handshake_puts_the_wallet_account_in_the_account_leg_b_slots() {
        // BTC (leg A) for USDT-TRON (leg B): Bob funds the account leg, Alice
        // claims it. Both name their ONE wallet account there; the BTC leg keeps
        // its per-swap keys.
        let (alice_rec, bob_rec, alice, bob) = mixed_handshake("hs-acct-b", "btc", "usdt-tron");
        let wallet = |e: &Engine| {
            crate::account::account_wallet_pubkey(&e.store.seed().unwrap(), "usdt-tron")
                .unwrap()
                .to_string()
        };
        assert_eq!(alice_rec.state, State::Accepted);
        assert_eq!(bob_rec.state, State::Accepted);
        assert_eq!(alice_rec.alice_redeem_pubkey_b, wallet(&alice));
        assert_eq!(alice_rec.bob_refund_pubkey_b, Some(wallet(&bob)));
        assert_ne!(alice_rec.alice_refund_pubkey_a, wallet(&alice));
        assert_ne!(alice_rec.bob_redeem_pubkey_a, Some(wallet(&bob)));
        // Both sides hold the same four keys, and the account leg's nominal depth.
        assert_eq!(
            bob_rec.alice_redeem_pubkey_b,
            alice_rec.alice_redeem_pubkey_b
        );
        assert_eq!(bob_rec.bob_refund_pubkey_b, alice_rec.bob_refund_pubkey_b);
        assert_eq!((alice_rec.n_b, bob_rec.n_b), (1, 1));
        // The account leg's contract terms resolve to the two wallet accounts.
        let terms = crate::account::account_leg_terms(&alice_rec, 'b').unwrap();
        assert_ne!(terms.refunder, terms.claimant);
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn handshake_puts_the_wallet_account_in_the_account_leg_a_slots() {
        // The mirror: USDT-TRON (leg A) for BTC (leg B) — Alice funds the account
        // leg, Bob claims it.
        let (alice_rec, bob_rec, alice, bob) = mixed_handshake("hs-acct-a", "usdt-tron", "btc");
        let wallet = |e: &Engine| {
            crate::account::account_wallet_pubkey(&e.store.seed().unwrap(), "usdt-tron")
                .unwrap()
                .to_string()
        };
        assert_eq!(alice_rec.alice_refund_pubkey_a, wallet(&alice));
        assert_eq!(alice_rec.bob_redeem_pubkey_a, Some(wallet(&bob)));
        assert_ne!(alice_rec.alice_redeem_pubkey_b, wallet(&alice));
        assert_eq!((alice_rec.n_a, bob_rec.n_a), (1, 1));
        assert_eq!(bob_rec.state, State::Accepted);
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn handshake_refuses_unsupported_account_pairs() {
        let (alice, dir) = engine_with("hs-acct-pairs", None);
        let now = local_now() as u32;
        let offer = |network, give: &str, get: &str| {
            alice.offer(
                network,
                (give.into(), 100_000),
                (get.into(), 100_000),
                now + 12 * 3600,
                now + 6 * 3600,
                None,
                None,
            )
        };
        // Mainnet USDT-TRON is not in the catalog until the contract is deployed
        // and audited; regtest only with a deployments file.
        assert!(offer(Network::Regtest, "btc", "usdt-tron").is_err());
        // An account leg cannot swap against itself.
        assert!(offer(Network::Testnet, "usdt-tron", "usdt-tron").is_err());
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(feature = "account-coins")]
    #[test]
    fn a_wallet_cannot_swap_an_account_leg_with_itself() {
        // The same account on both sides of the contract lock (one seed playing
        // both parties) is refused before any state exists.
        let (engine, dir) = engine_with("hs-acct-self", None);
        let mut rec = crate::account::sample_account_record(Some(0));
        assert!(engine.ensure_legs_constructible(&rec).is_ok());
        rec.bob_refund_pubkey_b = Some(rec.alice_redeem_pubkey_b.clone());
        let err = engine.ensure_legs_constructible(&rec).unwrap_err();
        assert!(err.to_string().contains("cannot swap with itself"), "{err}");
        std::fs::remove_dir_all(dir).ok();
    }
}
