//! # account-leg — family-generic account-chain interop for Satchel swaps
//!
//! The real (staged) home of the `SwapLeg` / `AccountLeg` seam proposed in
//! `spike/swapleg-proposal` and designed in `docs/design/usdt-tron.md`. It turns
//! the mechanism proven live on Nile (`spike/tron-rs-sign`, `spike/tron-rs-probe`)
//! into trait-shaped, verifying, testable code.
//!
//! ```text
//! engine  ↔  SwapLeg  ↔  AccountSwapLeg<A>  ↔  AccountLeg (A)  ↔  chain
//!    (UTXO leg implements SwapLeg directly)     evm | tvm/tron | …
//! ```
//!
//! Safety contract inherited from `spec/protocol.md` §10 and `protocol-tron.md`:
//! **every chain read is a hint the engine re-verifies.** The read methods here
//! return the on-chain facts AND the finality that qualifies them; they never
//! assert liveness, and the funding read re-derives the commitment id and
//! re-checks every agreed term before it reports a lock present.

pub mod abi;
pub mod history;
pub mod http;
pub mod tvm;

pub use tvm::TvmLeg;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum LegError {
    #[error("transport: {0}")]
    Transport(String),
    #[error("chain rejected tx: {0}")]
    Rejected(String),
    #[error("tx {txid} did not succeed: {detail}")]
    TxFailed { txid: String, detail: String },
    #[error("on-chain lock does not match agreed terms: {0}")]
    TermsMismatch(String),
    #[error("insufficient gas reserve (funds-trap guard): {0}")]
    GasReserve(String),
    #[error("revealed preimage does not hash to the agreed hashlock")]
    BadPreimage,
    #[error("bad input: {0}")]
    Bad(String),
    #[error("timeout waiting for {0}")]
    Timeout(String),
    /// A refund was attempted before the leg's timelock matured. The on-chain
    /// clock has not yet reached `locktime`, so broadcasting would only revert
    /// and burn gas; the driver holds and retries. Not a failure.
    #[error("refund too early: chain time {now} < timelock {locktime}")]
    TooEarly { now: u64, locktime: u64 },
}

pub type Result<T> = std::result::Result<T, LegError>;

pub type Hashlock = [u8; 32];
pub type Preimage = [u8; 32];

/// Who may claim/refund a leg, in that leg's own encoding (opaque to the engine).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Party {
    /// Compressed secp256k1 pubkey (UTXO HTLC key).
    Pubkey(Vec<u8>),
    /// 20-byte account identity (EVM/TVM `address`; base58check is display only).
    Account20([u8; 20]),
}

impl Party {
    pub fn as_account20(&self) -> Result<[u8; 20]> {
        match self {
            Party::Account20(a) => Ok(*a),
            Party::Pubkey(_) => Err(LegError::Bad("account leg needs an Account20 party".into())),
        }
    }
}

/// Chain-neutral agreed terms of one leg.
#[derive(Clone, Debug)]
pub struct LegTerms {
    pub coin_id: String,
    pub hashlock: Hashlock,
    /// Base units in THIS leg coin's own `decimals` (USDT: 6, BTC: 8).
    pub amount: u128,
    /// Absolute Unix-seconds timelock `T` (`T2 < T1`); same unit on both legs.
    pub locktime: u64,
    pub claimant: Party,
    pub refunder: Party,
}

/// Opaque funded-lock handle. UTXO: an outpoint. Account: `(contract, swap-id)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FundingRef {
    Utxo {
        txid: [u8; 32],
        vout: u32,
    },
    /// `tx`: the transaction that made the lock, known only to the side
    /// that sent it. A lock read back from the contract has none.
    Contract {
        contract: [u8; 20],
        id: [u8; 32],
        tx: Option<[u8; 32]>,
    },
}

/// Confirmation state, abstracting UTXO depth vs account-chain finality.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Finality {
    /// Not visible anywhere.
    Absent,
    /// Visible on the full node but not yet in a solidified block.
    Pending,
    /// In a solidified (irreversible) block.
    Final,
}

/// What the chain says about a contract lock, start to finish. A settled lock
/// (claimed or refunded) holds no funds: it is NOT "funded", and nothing may
/// be committed against it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockStatus {
    /// No lock under these terms has ever existed.
    Absent,
    /// The funds are locked, unsettled.
    Locked(Finality),
    /// Paid out to the receiver with the preimage.
    Claimed(Finality),
    /// Returned to the funder after the timelock.
    Refunded(Finality),
}

/// In-flight settlement (claim or refund) the engine nurses to confirmation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settlement {
    pub txid: Vec<u8>,
}

impl Settlement {
    pub fn txid_hex(&self) -> String {
        hex::encode(&self.txid)
    }
}

/// One chain leg of a swap, as the v1 state machine drives it. UTXO and account
/// legs both satisfy it; the machine is agnostic.
pub trait SwapLeg {
    fn coin_id(&self) -> &str;
    fn preflight(&self, terms: &LegTerms) -> Result<()>;
    fn fund(&self, terms: &LegTerms) -> Result<FundingRef>;
    /// The leg's funding, while it is locked and unsettled. A lock that was
    /// already claimed or refunded reads as not funded.
    fn verify_funding(&self, terms: &LegTerms) -> Result<(Option<FundingRef>, Finality)>;
    /// The leg's whole history: never locked, locked, claimed or refunded.
    /// The default knows only what `verify_funding` tells.
    fn lock_status(&self, terms: &LegTerms) -> Result<LockStatus> {
        Ok(match self.verify_funding(terms)? {
            (Some(_), finality) => LockStatus::Locked(finality),
            (None, _) => LockStatus::Absent,
        })
    }
    fn claim(&self, terms: &LegTerms, s: &Preimage) -> Result<Settlement>;
    fn watch_for_reveal(&self, terms: &LegTerms) -> Result<Option<Preimage>>;
    fn refund(&self, terms: &LegTerms) -> Result<Settlement>;
    fn nurse(&self, settlement: &Settlement) -> Result<Finality>;
    /// The leg's chain clock in Unix seconds — the head-block time the contract
    /// compares timelocks against. The engine uses it for the §7.4 reveal
    /// deadline on an account leg (the HTLC contract gates `refund` on this
    /// clock but puts NO upper bound on `claim`, so the deadline is the engine's
    /// to enforce, exactly as the UTXO leg uses median-time-past).
    fn now_secs(&self) -> Result<u64>;
}

/// The interop contract a chain *family* implements once. [`AccountSwapLeg`]
/// adapts it to [`SwapLeg`], so the state machine never sees a family.
pub trait AccountLeg {
    fn family(&self) -> &'static str;
    fn coin_id(&self) -> &str;
    /// Gas admission (the TRX / native-coin gate): enough to pay BOTH claim and
    /// refund, else the leg is a trap (`protocol-tron.md` §6). Fails closed.
    fn preflight_gas(&self, terms: &LegTerms) -> Result<()>;
    fn fund(&self, terms: &LegTerms) -> Result<FundingRef>;
    /// The lock, while it holds funds (unsettled); `None` once claimed or
    /// refunded.
    fn read_lock(&self, terms: &LegTerms) -> Result<(Option<FundingRef>, Finality)>;
    /// The lock entry's full status, settled states included.
    fn read_lock_status(&self, terms: &LegTerms) -> Result<LockStatus>;
    fn claim(&self, terms: &LegTerms, s: &Preimage) -> Result<Settlement>;
    fn read_revealed_preimage(&self, terms: &LegTerms) -> Result<Option<Preimage>>;
    fn refund(&self, terms: &LegTerms) -> Result<Settlement>;
    fn settlement_final(&self, settlement: &Settlement) -> Result<Finality>;
    /// The family's chain clock in Unix seconds (head-block time).
    fn now_secs(&self) -> Result<u64>;
}

/// Adapts any [`AccountLeg`] to [`SwapLeg`] — the one place the engine's leg
/// verbs map onto the family interop interface. Written once, reused by every
/// family (TVM/TRON today; EVM shares [`abi`] unchanged).
pub struct AccountSwapLeg<A: AccountLeg>(pub A);

impl<A: AccountLeg> SwapLeg for AccountSwapLeg<A> {
    fn coin_id(&self) -> &str {
        self.0.coin_id()
    }
    fn preflight(&self, t: &LegTerms) -> Result<()> {
        self.0.preflight_gas(t)
    }
    fn fund(&self, t: &LegTerms) -> Result<FundingRef> {
        self.0.fund(t)
    }
    fn verify_funding(&self, t: &LegTerms) -> Result<(Option<FundingRef>, Finality)> {
        self.0.read_lock(t)
    }
    fn lock_status(&self, t: &LegTerms) -> Result<LockStatus> {
        self.0.read_lock_status(t)
    }
    fn claim(&self, t: &LegTerms, s: &Preimage) -> Result<Settlement> {
        self.0.claim(t, s)
    }
    fn watch_for_reveal(&self, t: &LegTerms) -> Result<Option<Preimage>> {
        self.0.read_revealed_preimage(t)
    }
    fn refund(&self, t: &LegTerms) -> Result<Settlement> {
        self.0.refund(t)
    }
    fn nurse(&self, s: &Settlement) -> Result<Finality> {
        self.0.settlement_final(s)
    }
    fn now_secs(&self) -> Result<u64> {
        self.0.now_secs()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tvm_is_one_swap_leg() {
        // The adapter wraps a concrete family into the engine-facing trait.
        let leg = AccountSwapLeg(TvmLeg::new(
            "usdt-tron".into(),
            vec!["https://nile.trongrid.io".into()],
            [0u8; 20],
            [0u8; 20],
        ));
        let boxed: Box<dyn SwapLeg> = Box::new(leg);
        assert_eq!(boxed.coin_id(), "usdt-tron");
    }
}
