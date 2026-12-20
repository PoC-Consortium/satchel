//! # `SwapLeg` — the P2 engine seam (PROPOSAL, not wired)
//!
//! Throwaway artifact for `docs/design/usdt-tron.md` §3.2 / §3.2.1. It is **not**
//! part of the pact workspace and is **not** used by the engine; it exists so
//! the owner/team can react to the seam as *compiling code* rather than prose,
//! and so the account-chain (TRON) leg can be shown to fit beside the UTXO leg.
//!
//! ## Why a new seam (not another `ChainBackend`)
//!
//! `ChainBackend` (`pact/libswap/src/chain.rs:202`) is a **UTXO** interface:
//! every method speaks `OutPoint` / `ScriptBuf` / `Txid` / `bitcoin::Transaction`
//! (e.g. `get_txout` `:226`, `find_funding(spk)` `:234`, `find_spend_witness`
//! `:243`, `wallet_bumpfee` `:627`). An account/contract leg has none of those.
//! Rather than smuggle fake outpoints through it, this seam sits **above**
//! `ChainBackend`: the state machine drives a leg through the lifecycle verbs it
//! actually needs, and the UTXO path becomes *one* implementor delegating to the
//! existing `ChainBackend` + HTLC code, unchanged.
//!
//! The dispatch point to generalize in the real engine is `Engine::backend`
//! (`engine.rs:1116`) plus the per-arm bodies of `tick_one_inner`
//! (`engine.rs:9219+`); the `State`/`Role` enums (`swap.rs:174`) stay as-is.

use anyhow::Result;

/// 32-byte hashlock `H = SHA256(s)` — identical on both legs of a swap.
pub type Hashlock = [u8; 32];
/// 32-byte preimage `s`.
pub type Preimage = [u8; 32];

/// The party allowed to claim or refund a leg, in that leg's own encoding.
/// UTXO: a compressed secp256k1 pubkey (goes into the HTLC script). TRON: a
/// 20-byte account address (stored in the contract). Opaque to the engine.
#[derive(Clone, Debug)]
pub enum Party {
    /// Compressed secp256k1 pubkey, 33 bytes (UTXO redeem/refund key).
    Pubkey(Vec<u8>),
    /// 20-byte account identity (TRON `address`; base58check is display only).
    Account20([u8; 20]),
}

/// The agreed terms of one leg — everything both sides must reconstruct
/// identically to locate and verify the lock. This is the chain-neutral core
/// the state machine holds; a UTXO leg additionally derives the HTLC script
/// from it, a TRON leg additionally derives the contract commitment id.
#[derive(Clone, Debug)]
pub struct LegTerms {
    pub coin_id: String,
    pub hashlock: Hashlock,
    /// Base units in THIS leg coin's own `decimals` (USDT: 6, BTC: 8).
    pub amount: u64,
    /// Absolute Unix-seconds timelock `T` (`T1` on the initiator's leg, `T2` on
    /// the participant's; `T2 < T1`). Same unit on both legs.
    pub locktime: u64,
    /// Who may claim by revealing `s`.
    pub claimant: Party,
    /// Who may refund after `locktime`.
    pub refunder: Party,
}

/// An opaque handle to a funded lock, as found on-chain.
/// UTXO: an outpoint (`txid:vout`). TRON: `(contract, swap-id)`.
#[derive(Clone, Debug)]
pub enum FundingRef {
    Utxo { txid: [u8; 32], vout: u32 },
    Contract { contract: [u8; 20], id: [u8; 32] },
}

/// Confirmation state of a lock, abstracting UTXO depth vs TRON solidity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Finality {
    /// Not yet visible on-chain.
    Absent,
    /// Visible but not yet final (UTXO: < N confs; TRON: not solidified).
    Pending,
    /// Final by the leg's rule (UTXO: ≥ N confs; TRON: in a solidified block).
    Final,
}

/// A handle to an in-flight settlement (claim or refund) the engine must nurse
/// to confirmation. UTXO: a txid it may RBF/CPFP. TRON: a txid it may re-send /
/// re-price in energy.
#[derive(Clone, Debug)]
pub struct Settlement {
    pub txid: Vec<u8>,
}

/// One chain leg of a swap, as the v1 state machine drives it. Both a UTXO HTLC
/// leg and a TRON TRC-20 contract leg implement this; the machine is agnostic.
///
/// Safety contract (inherited from `protocol.md` §10): every read a leg returns
/// is a hint the engine re-verifies against locally reconstructed data; a leg
/// backend can withhold or delay, never steal.
pub trait SwapLeg {
    fn coin_id(&self) -> &str;

    /// Admission check BEFORE funding. UTXO: funds + fee reserve (fee comes out
    /// of the HTLC value). **TRON: the TRX gas gate** — enough TRX to pay for
    /// BOTH the eventual `claim` and the `refund`, or the leg is a trap
    /// (`protocol-tron.md` §6). MUST fail closed.
    fn preflight(&self, terms: &LegTerms) -> Result<()>;

    /// Lock `terms.amount` so it is claimable with the preimage and refundable
    /// after `terms.locktime`. UTXO: send to the P2WSH/P2SH HTLC address. TRON:
    /// `approve` + `newSwap`. Returns the on-chain lock handle.
    fn fund(&self, terms: &LegTerms) -> Result<FundingRef>;

    /// Verify the counterparty's lock exists with the agreed terms and report
    /// its finality. UTXO: `get_txout` + script/amount check + depth. TRON: read
    /// `locks[id]` + contract-bytecode pin + solid-block check.
    fn verify_funding(&self, terms: &LegTerms) -> Result<(Option<FundingRef>, Finality)>;

    /// Claim the counterparty's lock, revealing `s`. UTXO: redeem via the hash
    /// branch (publishes `s` in the witness). TRON: `claim(.., s)` (publishes
    /// `s` in calldata + the `Claimed` event).
    fn claim(&self, terms: &LegTerms, s: &Preimage) -> Result<Settlement>;

    /// Read `s` from the counterparty's claim of `terms`, if visible yet. UTXO:
    /// extract from the spend witness. TRON: from the claim transaction/event.
    /// Validated by `SHA256(s) == terms.hashlock` before returning `Some`.
    fn watch_for_reveal(&self, terms: &LegTerms) -> Result<Option<Preimage>>;

    /// Refund our own lock after `terms.locktime`. UTXO: spend the CLTV branch.
    /// TRON: `refund(..)` once `block.timestamp >= locktime`.
    fn refund(&self, terms: &LegTerms) -> Result<Settlement>;

    /// Push an in-flight settlement toward confirmation. UTXO: RBF/CPFP bump.
    /// TRON: re-broadcast / raise the energy budget. Idempotent per tick.
    fn nurse(&self, settlement: &Settlement) -> Result<Finality>;
}

// =============================================================================
// UTXO implementor — a thin wrapper over the EXISTING engine (no behaviour
// change). Fields and bodies are sketched to show the 1:1 mapping; the real
// adapter holds the live `MultiBackend` + `SwapParams`-derived `Htlc`.
// =============================================================================

/// Stand-in for the live chain backend (`dyn ChainBackend`) + the leg's
/// `SwapParams`/`Htlc` the real adapter would own.
pub struct UtxoLeg {
    pub coin_id: String,
    // backend: Arc<dyn ChainBackend>,   // pact/libswap/src/chain.rs
    // params:  SwapParams,              // pact/libswap/src/swap.rs:188
}

impl SwapLeg for UtxoLeg {
    fn coin_id(&self) -> &str {
        &self.coin_id
    }
    fn preflight(&self, _t: &LegTerms) -> Result<()> {
        // -> existing funds-gate + fee reserve admission (engine.rs funding path).
        todo!("delegate to the existing UTXO funds/fee gate")
    }
    fn fund(&self, _t: &LegTerms) -> Result<FundingRef> {
        // -> Htlc::address() + backend.wallet_send_confirmed(); build+persist the
        //    T-locktime refund now (protocol.md §9.1). Return the funding outpoint.
        todo!("existing fund path (engine.rs:9484), returned as FundingRef::Utxo")
    }
    fn verify_funding(&self, _t: &LegTerms) -> Result<(Option<FundingRef>, Finality)> {
        // -> backend.get_txout(outpoint, htlc_spk) + confs vs N (engine.rs:9243).
        todo!("existing get_txout + depth check")
    }
    fn claim(&self, _t: &LegTerms, _s: &Preimage) -> Result<Settlement> {
        // -> swap::build_redeem_tx (swap.rs:314) + broadcast_swap_tx (engine.rs:1013).
        todo!("existing redeem path")
    }
    fn watch_for_reveal(&self, _t: &LegTerms) -> Result<Option<Preimage>> {
        // -> backend.find_spend_witness(..) + extract_preimage(..) (engine.rs:9446).
        todo!("existing witness preimage extraction")
    }
    fn refund(&self, _t: &LegTerms) -> Result<Settlement> {
        // -> swap::build_refund_tx (swap.rs:346) + scheduled broadcast (engine.rs:9685).
        todo!("existing refund path")
    }
    fn nurse(&self, _s: &Settlement) -> Result<Finality> {
        // -> existing fee-bump nurse (engine.rs:9789) + tx_confirmations_min (:9359).
        todo!("existing RBF/CPFP nurse + finality")
    }
}

// =============================================================================
// TRON implementor — the genuinely NEW backend (P3). Reads via TronGrid/node,
// signs secp256k1 TRON transactions, drives the PactHtlcTrc20 contract. Bodies
// are the P3 work; the construction logic (swap-id, calldata, address) is
// already proven offline in spike/usdt-tron/src/tron.mjs.
// =============================================================================

pub struct TronLeg {
    pub coin_id: String,          // e.g. "usdt-tron"
    pub endpoints: Vec<String>,   // TronGrid / java-tron; ≥2 where available
    pub token_contract: [u8; 20], // pinned USDT (TR7NHq…)
    pub htlc_contract: [u8; 20],  // pinned, audited PactHtlcTrc20
    // signer: TronSigner,        // secp256k1, seed-derived (coin 195')
}

impl SwapLeg for TronLeg {
    fn coin_id(&self) -> &str {
        &self.coin_id
    }
    fn preflight(&self, _t: &LegTerms) -> Result<()> {
        // THE TRX gas gate (protocol-tron.md §6): require TRX for claim + refund.
        todo!("estimate energy for claim+refund; require TRX reserve; else fail closed")
    }
    fn fund(&self, _t: &LegTerms) -> Result<FundingRef> {
        // approve(token, htlc, amount) then newSwap(hashlock, receiver, amount, T);
        // commitment id = keccak256(abi.encode(..)) (proven in tron.mjs::swapId).
        todo!("approve + newSwap; return a FundingRef::Contract handle")
    }
    fn verify_funding(&self, _t: &LegTerms) -> Result<(Option<FundingRef>, Finality)> {
        // read locks[id]; check token/amount/receiver/timelock + bytecode pin;
        // Finality::Final iff the tx is in a solidified block.
        todo!("read contract state + solid-block finality")
    }
    fn claim(&self, _t: &LegTerms, _s: &Preimage) -> Result<Settlement> {
        // claim(hashlock, funder, receiver, amount, timelock, s) — publishes s.
        todo!("build+sign+broadcast claim calldata (tron.mjs::encodeClaim)")
    }
    fn watch_for_reveal(&self, _t: &LegTerms) -> Result<Option<Preimage>> {
        // scan the lock's claim tx / Claimed event for s; verify SHA256(s)==H.
        todo!("read s from the claim transaction")
    }
    fn refund(&self, _t: &LegTerms) -> Result<Settlement> {
        // refund(..) once block.timestamp >= timelock (+ skew margin).
        todo!("build+sign+broadcast refund calldata")
    }
    fn nurse(&self, _s: &Settlement) -> Result<Finality> {
        // re-broadcast / raise energy budget until solidified.
        todo!("resend/re-price; report solid-block finality")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The seam compiles and both legs satisfy it behind one trait object —
    // which is the whole point of this proposal.
    #[test]
    fn both_legs_are_swap_legs() {
        let legs: Vec<Box<dyn SwapLeg>> = vec![
            Box::new(UtxoLeg { coin_id: "btc".into() }),
            Box::new(TronLeg {
                coin_id: "usdt-tron".into(),
                endpoints: vec!["https://api.trongrid.io".into()],
                token_contract: [0u8; 20],
                htlc_contract: [0u8; 20],
            }),
        ];
        assert_eq!(legs[0].coin_id(), "btc");
        assert_eq!(legs[1].coin_id(), "usdt-tron");
    }
}
