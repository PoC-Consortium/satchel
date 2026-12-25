//! # `SwapLeg` / `AccountLeg` — the engine seam (PROPOSAL, not wired)
//!
//! Throwaway artifact for `docs/design/usdt-tron.md` (§3.2 and the Extensibility
//! model). NOT part of the pact workspace, NOT used by the engine. It makes the
//! seam reviewable as *compiling, partly-tested code*, built **family-generic**
//! per the owner's decision (TRON + EVM from the start, adapters compiled-in).
//!
//! ## Layering
//!
//! ```text
//! engine  ↔  SwapLeg  ↔  AccountSwapLeg<A>  ↔  AccountLeg (A)  ↔  chain
//!    (UTXO leg implements SwapLeg directly)     evm | tvm/tron | …
//! ```
//!
//! - [`SwapLeg`] is what the state machine drives; the UTXO path implements it
//!   directly over the existing `ChainBackend` (`pact/libswap/src/chain.rs`).
//! - [`AccountLeg`] is the **interop layer**: one compiled-in adapter per chain
//!   *family* (its RPC, tx format, signing, address encoding, gas model).
//! - [`AccountSwapLeg`] adapts ANY `AccountLeg` to `SwapLeg`, so the engine is
//!   family-agnostic. New tokens / new EVM chains are config (packs); a new
//!   family is one new `AccountLeg` impl.
//!
//! The EVM and TVM/TRON families share the audited HTLC contract source and its
//! ABI — see [`contract`] (real, tested) — and differ only in the per-family
//! transport the adapter supplies.

use anyhow::Result;

pub type Hashlock = [u8; 32];
pub type Preimage = [u8; 32];

/// Who may claim/refund a leg, in that leg's own encoding (opaque to the engine).
#[derive(Clone, Debug)]
pub enum Party {
    /// Compressed secp256k1 pubkey (UTXO HTLC key).
    Pubkey(Vec<u8>),
    /// 20-byte account identity (EVM/TVM `address`; base58check is display only).
    Account20([u8; 20]),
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
    Utxo { txid: [u8; 32], vout: u32 },
    Contract { contract: [u8; 20], id: [u8; 32] },
}

/// Confirmation state, abstracting UTXO depth vs account-chain finality.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Finality {
    Absent,
    Pending,
    Final,
}

/// In-flight settlement (claim or refund) the engine nurses to confirmation.
#[derive(Clone, Debug)]
pub struct Settlement {
    pub txid: Vec<u8>,
}

/// One chain leg of a swap, as the v1 state machine drives it. UTXO and account
/// legs both satisfy it; the machine is agnostic. (Safety contract inherited
/// from `protocol.md` §10: every read is a hint the engine re-verifies.)
pub trait SwapLeg {
    fn coin_id(&self) -> &str;
    fn preflight(&self, terms: &LegTerms) -> Result<()>;
    fn fund(&self, terms: &LegTerms) -> Result<FundingRef>;
    fn verify_funding(&self, terms: &LegTerms) -> Result<(Option<FundingRef>, Finality)>;
    fn claim(&self, terms: &LegTerms, s: &Preimage) -> Result<Settlement>;
    fn watch_for_reveal(&self, terms: &LegTerms) -> Result<Option<Preimage>>;
    fn refund(&self, terms: &LegTerms) -> Result<Settlement>;
    fn nurse(&self, settlement: &Settlement) -> Result<Finality>;
}

// =============================================================================
// contract — the HTLC ABI, shared by EVERY account family whose chain runs the
// contract (EVM + TVM/TRON). REAL and unit-tested: `swap_id`, function
// selectors, and the leg-identity helpers. This is the part that is identical
// across families; only transport/signing/gas differ (the AccountLeg impls).
// =============================================================================
pub mod contract {
    use tiny_keccak::{Hasher, Keccak};

    pub fn keccak256(data: &[u8]) -> [u8; 32] {
        let mut k = Keccak::v256();
        k.update(data);
        let mut out = [0u8; 32];
        k.finalize(&mut out);
        out
    }

    /// The 4-byte Solidity function selector of a signature like
    /// `"newSwap(bytes32,address,uint256,uint64)"`.
    pub fn selector(signature: &str) -> [u8; 4] {
        let h = keccak256(signature.as_bytes());
        [h[0], h[1], h[2], h[3]]
    }

    fn word_addr(a: [u8; 20]) -> [u8; 32] {
        let mut w = [0u8; 32];
        w[12..].copy_from_slice(&a);
        w
    }
    fn word_u128(x: u128) -> [u8; 32] {
        let mut w = [0u8; 32];
        w[16..].copy_from_slice(&x.to_be_bytes());
        w
    }
    fn word_u64(x: u64) -> [u8; 32] {
        let mut w = [0u8; 32];
        w[24..].copy_from_slice(&x.to_be_bytes());
        w
    }

    /// `keccak256(abi.encode(hashlock, funder, receiver, amount, timelock))` —
    /// the per-swap commitment id. MUST equal the contract's `swapId(...)` and
    /// the off-chain helper proven in `spike/usdt-tron/src/tron.mjs`.
    pub fn swap_id(
        hashlock: [u8; 32],
        funder: [u8; 20],
        receiver: [u8; 20],
        amount: u128,
        timelock: u64,
    ) -> [u8; 32] {
        let mut buf = Vec::with_capacity(160);
        buf.extend_from_slice(&hashlock);
        buf.extend_from_slice(&word_addr(funder));
        buf.extend_from_slice(&word_addr(receiver));
        buf.extend_from_slice(&word_u128(amount));
        buf.extend_from_slice(&word_u64(timelock));
        keccak256(&buf)
    }

    pub const SIG_NEW_SWAP: &str = "newSwap(bytes32,address,uint256,uint64)";
    pub const SIG_CLAIM: &str = "claim(bytes32,address,address,uint256,uint64,bytes32)";
    pub const SIG_REFUND: &str = "refund(bytes32,address,address,uint256,uint64)";
}

/// TRON family encodings (the per-family bit layered on the shared `contract`).
pub mod tron {
    use super::contract::keccak256;

    /// 20-byte account identity from an uncompressed secp256k1 pubkey (65 bytes,
    /// `0x04 ‖ X ‖ Y`): last 20 bytes of `keccak256(X ‖ Y)`.
    pub fn addr20_from_pubkey(uncompressed: &[u8]) -> [u8; 20] {
        let h = keccak256(&uncompressed[1..]);
        let mut a = [0u8; 20];
        a.copy_from_slice(&h[12..]);
        a
    }

    /// TRON base58check address (`T…`) over `0x41 ‖ addr20` (standard
    /// double-SHA-256 checksum). Matches TronWeb (proven in `tron.mjs`).
    pub fn address_base58(addr20: [u8; 20]) -> String {
        let mut payload = [0u8; 21];
        payload[0] = 0x41;
        payload[1..].copy_from_slice(&addr20);
        bs58::encode(payload).with_check().into_string()
    }
}

// =============================================================================
// AccountLeg — the interop layer (one compiled-in adapter per FAMILY).
// =============================================================================

/// The interop contract a chain *family* implements once. `AccountSwapLeg`
/// adapts it to `SwapLeg`, so the state machine never sees a family.
pub trait AccountLeg {
    fn family(&self) -> &'static str;
    fn coin_id(&self) -> &str;
    /// Gas admission (the TRX / native-coin gate): enough to pay BOTH claim and
    /// refund, else the leg is a trap (`protocol-tron.md` §6). Fails closed.
    fn preflight_gas(&self, terms: &LegTerms) -> Result<()>;
    fn fund(&self, terms: &LegTerms) -> Result<FundingRef>;
    fn read_lock(&self, terms: &LegTerms) -> Result<(Option<FundingRef>, Finality)>;
    fn claim(&self, terms: &LegTerms, s: &Preimage) -> Result<Settlement>;
    fn read_revealed_preimage(&self, terms: &LegTerms) -> Result<Option<Preimage>>;
    fn refund(&self, terms: &LegTerms) -> Result<Settlement>;
    fn settlement_final(&self, settlement: &Settlement) -> Result<Finality>;
}

/// Adapts any [`AccountLeg`] to [`SwapLeg`] — the one place the engine's leg
/// verbs map onto the family interop interface. Written once, reused by every
/// family.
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
}

/// TRON / TVM family adapter (the first concrete `AccountLeg`). Reads via
/// TronGrid / java-tron, signs secp256k1 protobuf txs, drives the contract.
/// The construction logic (swap-id, calldata, address) is already proven on
/// Nile and in `tron.mjs`; these bodies are the P3 transport work.
pub struct TvmLeg {
    pub coin_id: String,
    pub endpoints: Vec<String>,
    pub token: [u8; 20],
    pub htlc: [u8; 20],
}

/// EVM family adapter — the SAME contract/ABI (`super::contract`), a different
/// transport (eth_* JSON-RPC, RLP/EIP-1559 txs, hex addresses, gas in the
/// native coin). Present to prove the seam is family-generic: once this exists,
/// any EVM chain/stablecoin is config (chain id, RPC, token+HTLC address).
pub struct EvmLeg {
    pub coin_id: String,
    pub chain_id: u64,
    pub endpoints: Vec<String>,
    pub token: [u8; 20],
    pub htlc: [u8; 20],
}

macro_rules! account_leg_stub {
    ($t:ty, $fam:literal) => {
        impl AccountLeg for $t {
            fn family(&self) -> &'static str {
                $fam
            }
            fn coin_id(&self) -> &str {
                &self.coin_id
            }
            fn preflight_gas(&self, _t: &LegTerms) -> Result<()> {
                todo!("native-coin gas gate: require enough for claim + refund")
            }
            fn fund(&self, _t: &LegTerms) -> Result<FundingRef> {
                // approve + newSwap; id = contract::swap_id(..) (shared ABI).
                todo!("sign+broadcast approve + newSwap via this family's transport")
            }
            fn read_lock(&self, _t: &LegTerms) -> Result<(Option<FundingRef>, Finality)> {
                todo!("read locks[id] + verify terms + bytecode pin + finality")
            }
            fn claim(&self, _t: &LegTerms, _s: &Preimage) -> Result<Settlement> {
                todo!("sign+broadcast claim(.., s) — publishes s")
            }
            fn read_revealed_preimage(&self, _t: &LegTerms) -> Result<Option<Preimage>> {
                todo!("read s from the claim tx/event; verify SHA256(s)==hashlock")
            }
            fn refund(&self, _t: &LegTerms) -> Result<Settlement> {
                todo!("sign+broadcast refund(..) once block.timestamp >= timelock")
            }
            fn settlement_final(&self, _s: &Settlement) -> Result<Finality> {
                todo!("family finality rule (TRON solid-block; EVM confs/finalized)")
            }
        }
    };
}
account_leg_stub!(TvmLeg, "tvm");
account_leg_stub!(EvmLeg, "evm");

/// UTXO leg — implements `SwapLeg` directly over the existing engine (no
/// behaviour change); bodies map to real functions (see the P2 inventory in
/// `docs/design/usdt-tron.md` §3.2.1).
pub struct UtxoLeg {
    pub coin_id: String,
}
impl SwapLeg for UtxoLeg {
    fn coin_id(&self) -> &str {
        &self.coin_id
    }
    fn preflight(&self, _t: &LegTerms) -> Result<()> {
        todo!("existing UTXO funds/fee gate")
    }
    fn fund(&self, _t: &LegTerms) -> Result<FundingRef> {
        todo!("existing fund path (engine.rs:9484) -> FundingRef::Utxo")
    }
    fn verify_funding(&self, _t: &LegTerms) -> Result<(Option<FundingRef>, Finality)> {
        todo!("existing get_txout + depth (engine.rs:9243)")
    }
    fn claim(&self, _t: &LegTerms, _s: &Preimage) -> Result<Settlement> {
        todo!("existing redeem (swap.rs:314 / engine.rs:1013)")
    }
    fn watch_for_reveal(&self, _t: &LegTerms) -> Result<Option<Preimage>> {
        todo!("existing witness extraction (engine.rs:9446)")
    }
    fn refund(&self, _t: &LegTerms) -> Result<Settlement> {
        todo!("existing refund (swap.rs:346 / engine.rs:9685)")
    }
    fn nurse(&self, _s: &Settlement) -> Result<Finality> {
        todo!("existing RBF/CPFP nurse + tx_confirmations_min")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The shared HTLC ABI matches the deployed contract and the proven JS/
    // TronWeb helpers (canonical vectors).
    #[test]
    fn swap_id_matches_canonical_vector() {
        let h = hexlit("78445fd4582c78526f83ecaeee3631ad4cb6dd429b3d0b29b0fa56289ebf5991");
        let mut f = [0u8; 20];
        f[19] = 1;
        let mut r = [0u8; 20];
        r[19] = 2;
        let id = contract::swap_id(h, f, r, 100_000_000u128, 1_900_000_000u64);
        assert_eq!(
            to_hex(&id),
            "013e2980f53193ba7d401128f22f3782e1e2f5130a1b0d839199051db110c9f6"
        );
    }

    #[test]
    fn selectors_match_the_contract() {
        assert_eq!(to_hex(&contract::selector(contract::SIG_NEW_SWAP)), "a46c7311");
        assert_eq!(to_hex(&contract::selector(contract::SIG_CLAIM)), "9daba885");
        assert_eq!(to_hex(&contract::selector(contract::SIG_REFUND)), "3257ef4a");
    }

    #[test]
    fn tron_addresses_match_tronweb() {
        let mut a = [0u8; 20];
        a[19] = 1;
        assert_eq!(tron::address_base58(a), "T9yD14Nj9j7xAB4dbGeiX9h8unkKLxmGkn");
        let mut b = [0u8; 20];
        b[19] = 2;
        assert_eq!(tron::address_base58(b), "T9yD14Nj9j7xAB4dbGeiX9h8unkKT76qbH");
    }

    // Both families wrap into one engine-facing leg type.
    #[test]
    fn families_are_one_swap_leg() {
        let legs: Vec<Box<dyn SwapLeg>> = vec![
            Box::new(UtxoLeg { coin_id: "btc".into() }),
            Box::new(AccountSwapLeg(TvmLeg {
                coin_id: "usdt-tron".into(),
                endpoints: vec!["https://api.trongrid.io".into()],
                token: [0u8; 20],
                htlc: [0u8; 20],
            })),
            Box::new(AccountSwapLeg(EvmLeg {
                coin_id: "usdt-eth".into(),
                chain_id: 1,
                endpoints: vec!["https://rpc".into()],
                token: [0u8; 20],
                htlc: [0u8; 20],
            })),
        ];
        assert_eq!(legs.len(), 3);
        assert_eq!(legs[0].coin_id(), "btc");
        assert_eq!(legs[2].coin_id(), "usdt-eth");
    }

    fn to_hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }
    fn hexlit(s: &str) -> [u8; 32] {
        let mut o = [0u8; 32];
        for i in 0..32 {
            o[i] = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap();
        }
        o
    }
}
