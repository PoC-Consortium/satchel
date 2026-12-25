//! `TvmLeg` — the TRON/TVM family [`AccountLeg`], the first concrete adapter.
//!
//! The tx-build / sign / broadcast path is exactly the one proven live on Nile
//! in `spike/tron-rs-sign`: `anychain-tron` builds the protobuf `raw_data`,
//! `libsecp256k1` signs `SHA256(raw_data)` explicitly, and the signed bytes go
//! out over the sync HTTP transport. The read/verify methods re-derive the
//! commitment id and re-check every agreed term — a chain read is only ever a
//! hint (`spec/protocol.md` §10).

use crate::abi;
use crate::http::TronHttp;
use crate::{
    AccountLeg, Finality, FundingRef, LegError, LegTerms, LockStatus, Preimage, Result, Settlement,
};
use anychain_core::{Address as _, Transaction as _};
use anychain_tron::{TronAddress, TronFormat, TronTransaction, TronTransactionParameters};
use libsecp256k1::{Message, SecretKey};
use sha2::{Digest, Sha256};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Per-tx TRX cap (a ceiling, not a charge). Conservative for Nile; the engine
/// derives the real value from the gas model (`protocol-tron.md` §6).
const FEE_LIMIT_SUN: i64 = 100_000_000; // 100 TRX
/// Fail-closed gas reserve: energy to cover BOTH a claim AND a refund, with
/// margin, so the leg is never a trap. Over-estimates on purpose.
const GAS_RESERVE_ENERGY: u64 = 150_000;
/// Conservative sun/energy used ONLY for the fail-closed TRX-balance fallback
/// (well above Nile's ~420 and mainnet's ~210).
const SUN_PER_ENERGY_CEIL: u64 = 1_000;
/// Energy the swap calls used on the public test network (Nile, 2026-12-24,
/// its copy of the real USDT contract): `approve` 22,688 + `newSwap` 133,382
/// to lock; `claim` 71,755 to an account that never held the token, 56,755
/// otherwise; `refund` 35,796 (48,237 with the test token). Rounded up. They
/// are what a fee PREVIEW is built from - the real charge is whatever the
/// chain meters.
pub const ENERGY_LOCK: u64 = 160_000;
pub const ENERGY_CLAIM: u64 = 75_000;
pub const ENERGY_REFUND: u64 = 50_000;
/// A token transfer out of the wallet, to an account that never held it.
pub const ENERGY_TOKEN_SEND: u64 = 35_000;
/// Bandwidth burned per transaction by an account without free bandwidth
/// left: about 350-480 bytes at 1,000 sun each.
pub const BANDWIDTH_SUN_PER_TX: u64 = 500_000;
/// Receipt poll budget.
const RECEIPT_TRIES: u32 = 24;
const RECEIPT_SLEEP_SECS: u64 = 3;

pub struct TvmLeg {
    coin_id: String,
    http: TronHttp,
    token20: [u8; 20],
    htlc20: [u8; 20],
    /// Throwaway/engine-supplied secp256k1 key (SLIP-44 195 in production). Only
    /// the write verbs need it; reads work without.
    signing_key: Option<[u8; 32]>,
}

impl TvmLeg {
    pub fn new(
        coin_id: String,
        endpoints: Vec<String>,
        token20: [u8; 20],
        htlc20: [u8; 20],
    ) -> Self {
        TvmLeg {
            coin_id,
            http: TronHttp::new(endpoints),
            token20,
            htlc20,
            signing_key: None,
        }
    }

    /// Build from base58check (`T...`) contract addresses — the form the coin
    /// catalog / packs carry. Read-capable immediately; call [`Self::with_key`]
    /// to enable the write verbs.
    pub fn from_base58(
        coin_id: String,
        endpoints: Vec<String>,
        token_b58: &str,
        htlc_b58: &str,
    ) -> Result<Self> {
        Ok(Self::new(
            coin_id,
            endpoints,
            addr20_from_base58(token_b58)?,
            addr20_from_base58(htlc_b58)?,
        ))
    }

    /// Attach the signing key (the engine wires this from the wallet/seed; the
    /// live test passes the throwaway Nile key).
    pub fn with_key(mut self, key32: [u8; 32]) -> Self {
        self.signing_key = Some(key32);
        self
    }

    /// Require `quorum` agreeing endpoints for every read a swap decision
    /// rests on (lock state, the chain clock, finality, receipts).
    pub fn with_quorum(mut self, quorum: usize) -> Self {
        self.http = self.http.with_quorum(quorum);
        self
    }

    /// Name the network every endpoint must serve; one that serves another is
    /// set aside before it is asked anything else.
    pub fn with_chain_id(mut self, chain_id: &str) -> Self {
        self.http = self.http.with_chain_id(chain_id);
        self
    }

    // --- address helpers -----------------------------------------------------

    fn addr_of(a20: [u8; 20]) -> TronAddress {
        let mut raw = [0u8; 21];
        raw[0] = 0x41;
        raw[1..].copy_from_slice(&a20);
        TronAddress::from_bytes(&raw).expect("21-byte tron address")
    }
    fn hex41(a20: [u8; 20]) -> String {
        Self::addr_of(a20).to_hex().to_lowercase()
    }
    fn b58(a20: [u8; 20]) -> String {
        Self::addr_of(a20).to_base58()
    }

    fn secret(&self) -> Result<SecretKey> {
        let k = self
            .signing_key
            .ok_or_else(|| LegError::Bad("no signing key for a write verb".into()))?;
        SecretKey::parse_slice(&k).map_err(|e| LegError::Bad(format!("bad key: {e}")))
    }

    /// Our own 20-byte account (the funder/refunder when we fund this leg).
    pub fn funder_addr20(&self) -> Result<[u8; 20]> {
        let sk = self.secret()?;
        let addr = TronAddress::from_secret_key(&sk, &TronFormat::Standard)
            .map_err(|e| LegError::Bad(e.to_string()))?;
        let mut o = [0u8; 20];
        o.copy_from_slice(&addr.as_bytes()[1..]);
        Ok(o)
    }

    fn funder_b58(&self) -> Result<String> {
        Ok(Self::b58(self.funder_addr20()?))
    }

    // --- the proven build+sign+broadcast+confirm path ------------------------

    /// Build, sign and broadcast one `TriggerSmartContract` call, then wait for
    /// a SUCCESS receipt. Returns the 32-byte txid (= SHA256(raw_data)).
    pub fn send_call(&self, contract20: [u8; 20], data: Vec<u8>) -> Result<[u8; 32]> {
        let owner_b58 = self.funder_b58()?;
        let contract_b58 = Self::b58(contract20);

        let contract = anychain_tron::trx::build_trigger_contract(&owner_b58, &contract_b58, data)
            .map_err(|e| LegError::Bad(format!("build_trigger_contract: {e}")))?;
        self.send_contract(contract)
    }

    /// Send `amount` base units of the token from the wallet account to `to`
    /// (a plain TRC-20 `transfer`). Returns the txid once the receipt is a
    /// SUCCESS.
    pub fn send_token(&self, to20: [u8; 20], amount: u128) -> Result<[u8; 32]> {
        self.send_call(self.token20, abi::transfer(to20, amount))
    }

    /// Send `sun` of the native coin from the wallet account to `to`.
    pub fn send_native(&self, to20: [u8; 20], sun: u64) -> Result<[u8; 32]> {
        let owner_b58 = self.funder_b58()?;
        let contract = anychain_tron::trx::build_transfer_contract(
            &owner_b58,
            &Self::b58(to20),
            &sun.to_string(),
        )
        .map_err(|e| LegError::Bad(format!("build_transfer_contract: {e}")))?;
        self.send_contract(contract)
    }

    /// The gas reserve [`Self::ensure_gas_reserve`] asks for when the account
    /// has no energy of its own, in sun.
    pub fn gas_reserve_sun() -> u64 {
        GAS_RESERVE_ENERGY * SUN_PER_ENERGY_CEIL
    }

    /// The network's current price of one unit of energy, in sun.
    pub fn energy_price_sun(&self) -> Result<u64> {
        self.http.energy_price_sun()
    }

    /// The node is on the chain `chain_id` names and both contracts exist
    /// there. `chain_id` in the `0x…` form is the last four bytes of the
    /// genesis block id; any other form (a private test chain's label) is not
    /// checked. Returns the head block number.
    pub fn verify_deployment(&self, chain_id: &str) -> Result<u64> {
        let (head, _) = self.http.now_block()?;
        if let Some(want) = chain_id.strip_prefix("0x") {
            let genesis = self.http.genesis_block_id()?;
            if !genesis.to_lowercase().ends_with(&want.to_lowercase()) {
                return Err(LegError::Bad(format!(
                    "this endpoint serves a different network: expected chain id {chain_id}, \
                     its first block is {genesis}"
                )));
            }
        }
        for (what, a20) in [("token", self.token20), ("swap", self.htlc20)] {
            let b58 = Self::b58(a20);
            if !self.http.contract_exists(&b58)? {
                return Err(LegError::Bad(format!(
                    "the {what} contract {b58} does not exist on this endpoint's network"
                )));
            }
        }
        Ok(u64::try_from(head).unwrap_or(0))
    }

    fn send_contract(
        &self,
        contract: anychain_tron::protocol::Tron::transaction::Contract,
    ) -> Result<[u8; 32]> {
        let sk = self.secret()?;

        // Pin the timestamp so the bytes we hash == the bytes the signed tx
        // embeds (parity bug from spike/tron-rs-sign).
        let (num, id_hex) = self.http.now_block()?;
        let mut params = TronTransactionParameters::default();
        params.set_timestamp(now_millis());
        params.set_ref_block(num, &id_hex);
        params.set_fee_limit(FEE_LIMIT_SUN);
        params.set_contract(contract);

        let mut tx = TronTransaction::new(&params).map_err(|e| LegError::Bad(e.to_string()))?;
        let raw = tx.to_bytes().map_err(|e| LegError::Bad(e.to_string()))?;
        let digest = sha256(&raw);
        let txid_hex = hex::encode(digest);

        let msg = Message::parse_slice(&digest).map_err(|e| LegError::Bad(e.to_string()))?;
        let (sig, recid) = libsecp256k1::sign(&msg, &sk);
        let signed = tx
            .sign(sig.serialize().to_vec(), recid.serialize())
            .map_err(|e| LegError::Bad(e.to_string()))?;

        self.http.broadcast_hex(&hex::encode(&signed), &txid_hex)?;

        // Wait for the receipt and require SUCCESS.
        for _ in 0..RECEIPT_TRIES {
            if let Some(info) = self.http.tx_info(&txid_hex)? {
                let result = info["receipt"]["result"].as_str().unwrap_or("");
                let ok =
                    info.get("resMessage").is_none() && (result.is_empty() || result == "SUCCESS");
                if ok {
                    return Ok(digest);
                }
                return Err(LegError::TxFailed {
                    txid: txid_hex,
                    detail: info.to_string(),
                });
            }
            std::thread::sleep(Duration::from_secs(RECEIPT_SLEEP_SECS));
        }
        Err(LegError::Timeout(format!("receipt for {txid_hex}")))
    }

    /// TRC-20 `balanceOf` (read-only), base units. Exposed for tests/callers.
    pub fn token_balance(&self, who20: [u8; 20]) -> Result<u128> {
        let param = hex::encode(abi::word_addr(who20));
        let owner = Self::hex41(who20);
        let token = Self::hex41(self.token20);
        let ret = self
            .http
            .constant_call(&owner, &token, abi::SIG_BALANCE_OF, &param, false)?;
        Ok(u128::from_str_radix(ret.trim_start_matches("0x"), 16).unwrap_or(0))
    }

    /// The wallet account's recent history, newest first, for display.
    /// `None`: none of the endpoints keeps an account index.
    pub fn history(&self, limit: usize) -> Result<Option<Vec<crate::history::Row>>> {
        let me = self.funder_addr20()?;
        let Some(pages) =
            self.http
                .account_history(&Self::b58(me), &Self::b58(self.token20), limit)?
        else {
            return Ok(None);
        };
        let sel = crate::history::Selectors {
            lock: abi::selector(abi::SIG_NEW_SWAP),
            claim: abi::selector(abi::SIG_CLAIM),
            refund: abi::selector(abi::SIG_REFUND),
            approve: abi::selector(abi::SIG_APPROVE),
            transfer: abi::selector(abi::SIG_TRANSFER),
        };
        Ok(Some(crate::history::rows(
            me,
            self.token20,
            self.htlc20,
            &sel,
            &pages,
            limit,
        )))
    }

    /// Native balance of an account (TRON: sun) — what pays for energy.
    pub fn native_balance(&self, who20: [u8; 20]) -> Result<u64> {
        let sun = self.http.balance_sun(&Self::b58(who20))?;
        Ok(u64::try_from(sun).unwrap_or(0))
    }

    /// The gas admission check for OUR account, independent of any one swap's
    /// terms: enough energy, or TRX to burn for it, to pay for a claim AND a
    /// refund. Fails closed. (`preflight_gas` is this, per leg.)
    pub fn ensure_gas_reserve(&self) -> Result<()> {
        let b58 = self.funder_b58()?;
        let energy = self.http.energy_available(&b58)?;
        if energy >= GAS_RESERVE_ENERGY {
            return Ok(());
        }
        // Fall back to burning TRX for the shortfall (fail closed on the ceiling).
        let shortfall = GAS_RESERVE_ENERGY - energy;
        let need_sun = (shortfall as i64).saturating_mul(SUN_PER_ENERGY_CEIL as i64);
        let have = self.http.balance_sun(&b58)?;
        if have >= need_sun {
            Ok(())
        } else {
            Err(LegError::GasReserve(format!(
                "need ~{need_sun} sun (or {GAS_RESERVE_ENERGY} energy) to cover claim+refund; have {have} sun, {energy} energy"
            )))
        }
    }

    // --- shared term projection ---------------------------------------------

    fn parties(t: &LegTerms) -> Result<([u8; 20], [u8; 20])> {
        // On an account leg: refunder == funder (who locks + can reclaim),
        // claimant == receiver (who the escrow releases to).
        Ok((t.refunder.as_account20()?, t.claimant.as_account20()?))
    }

    fn id_for(&self, t: &LegTerms) -> Result<[u8; 32]> {
        let (funder, receiver) = Self::parties(t)?;
        Ok(abi::swap_id(
            t.hashlock, funder, receiver, t.amount, t.locktime,
        ))
    }
}

impl AccountLeg for TvmLeg {
    fn family(&self) -> &'static str {
        "tvm"
    }
    fn coin_id(&self) -> &str {
        &self.coin_id
    }

    fn preflight_gas(&self, _t: &LegTerms) -> Result<()> {
        self.ensure_gas_reserve()
    }

    fn fund(&self, t: &LegTerms) -> Result<FundingRef> {
        let (funder, receiver) = Self::parties(t)?;
        // We must be the funder (msg.sender) on the leg we fund.
        if self.funder_addr20()? != funder {
            return Err(LegError::Bad(
                "our key is not the funder of these terms".into(),
            ));
        }
        // 1. approve the HTLC to pull exactly `amount`.
        self.send_call(self.token20, abi::calldata_approve(self.htlc20, t.amount))?;
        // 2. lock it under the hashlock.
        let tx = self.send_call(
            self.htlc20,
            abi::calldata_new_swap(t.hashlock, receiver, t.amount, t.locktime),
        )?;
        let id = abi::swap_id(t.hashlock, funder, receiver, t.amount, t.locktime);
        Ok(FundingRef::Contract {
            contract: self.htlc20,
            id,
            tx: Some(tx),
        })
    }

    fn read_lock(&self, t: &LegTerms) -> Result<(Option<FundingRef>, Finality)> {
        // Only an unsettled lock holds funds. A claimed or refunded entry
        // stays in contract storage for ever, and must never read as funded.
        match self.read_lock_status(t)? {
            LockStatus::Locked(finality) => Ok((
                Some(FundingRef::Contract {
                    contract: self.htlc20,
                    id: self.id_for(t)?,
                    tx: None,
                }),
                finality,
            )),
            _ => Ok((None, Finality::Absent)),
        }
    }

    fn read_lock_status(&self, t: &LegTerms) -> Result<LockStatus> {
        let (funder, receiver) = Self::parties(t)?;
        let id = self.id_for(t)?;
        let param = hex::encode(id);
        let owner = Self::hex41(funder);
        let htlc = Self::hex41(self.htlc20);

        let ret = self
            .http
            .constant_call_agreed(&owner, &htlc, abi::SIG_LOCKS, &param, false)?;
        let lock = match abi::decode_lock(
            &hex::decode(ret.trim_start_matches("0x")).unwrap_or_default(),
        ) {
            Some(l) if l.amount != 0 => l,
            _ => return Ok(LockStatus::Absent),
        };

        // Re-verify EVERY agreed term before reporting a lock present (fail closed).
        if lock.amount != t.amount
            || lock.timelock != t.locktime
            || lock.funder != funder
            || lock.receiver != receiver
        {
            return Err(LegError::TermsMismatch(format!(
                "on-chain lock {lock:?} != terms (amount {}, timelock {}, funder/receiver)",
                t.amount, t.locktime
            )));
        }

        // Finality: is the same state visible in solidified state?
        let solid = self
            .http
            .constant_call_agreed(&owner, &htlc, abi::SIG_LOCKS, &param, true)?;
        let solid =
            abi::decode_lock(&hex::decode(solid.trim_start_matches("0x")).unwrap_or_default())
                .filter(|l| l.amount != 0);
        let finality = |reached: bool| {
            if reached {
                Finality::Final
            } else {
                Finality::Pending
            }
        };
        Ok(if lock.claimed {
            LockStatus::Claimed(finality(solid.is_some_and(|l| l.claimed)))
        } else if lock.refunded {
            LockStatus::Refunded(finality(solid.is_some_and(|l| l.refunded)))
        } else {
            LockStatus::Locked(finality(solid.is_some()))
        })
    }

    fn claim(&self, t: &LegTerms, s: &Preimage) -> Result<Settlement> {
        // Defensive: never broadcast a claim whose preimage does not fit the lock.
        if sha256(s) != t.hashlock {
            return Err(LegError::BadPreimage);
        }
        let (funder, receiver) = Self::parties(t)?;
        let data = abi::calldata_claim(t.hashlock, funder, receiver, t.amount, t.locktime, *s);
        let txid = self.send_call(self.htlc20, data)?;
        Ok(Settlement {
            txid: txid.to_vec(),
        })
    }

    fn read_revealed_preimage(&self, t: &LegTerms) -> Result<Option<Preimage>> {
        // The contract keeps the secret a claim was made with (`secrets[id]`,
        // zero until then). It is accepted from any one endpoint, because it
        // is checked here against the hashlock: a wrong value proves nothing
        // and is passed over like an endpoint that has not seen the claim yet.
        let (funder, _) = Self::parties(t)?;
        let secret = |word: &str| -> Option<Preimage> {
            let bytes = hex::decode(word.trim_start_matches("0x")).ok()?;
            let s = Preimage::try_from(bytes.as_slice()).ok()?;
            (sha256(&s) == t.hashlock).then_some(s)
        };
        let hit = self.http.constant_call_proving(
            &Self::hex41(funder),
            &Self::hex41(self.htlc20),
            abi::SIG_SECRETS,
            &hex::encode(self.id_for(t)?),
            |word| secret(word).is_some(),
        )?;
        Ok(hit.as_deref().and_then(secret))
    }

    fn refund(&self, t: &LegTerms) -> Result<Settlement> {
        // Gas-free maturity guard: the HTLC contract rejects a refund before
        // `timelock`, and a reverted broadcast still burns energy every tick.
        // Read the head-block clock (a constant node read, no gas) and hold off
        // with a typed `TooEarly` until the lock has matured. Defence in depth:
        // the contract still enforces the same bound on-chain.
        let now = self.http.now_block_time_secs()?;
        if now < t.locktime {
            return Err(LegError::TooEarly {
                now,
                locktime: t.locktime,
            });
        }
        let (funder, receiver) = Self::parties(t)?;
        let data = abi::calldata_refund(t.hashlock, funder, receiver, t.amount, t.locktime);
        let txid = self.send_call(self.htlc20, data)?;
        Ok(Settlement {
            txid: txid.to_vec(),
        })
    }

    fn settlement_final(&self, s: &Settlement) -> Result<Finality> {
        let txid_hex = s.txid_hex();
        match self.http.tx_info(&txid_hex)? {
            None => Ok(Finality::Pending),
            Some(info) => {
                let block = info["blockNumber"].as_i64().unwrap_or(i64::MAX);
                let solid = self.http.solid_block()?;
                Ok(if block <= solid {
                    Finality::Final
                } else {
                    Finality::Pending
                })
            }
        }
    }
    fn now_secs(&self) -> Result<u64> {
        self.http.now_block_time_secs()
    }
}

// --- small utils -------------------------------------------------------------

/// The 20-byte TRON/TVM account identity from a secp256k1 public key (the swap
/// participant key the record carries): `keccak256(uncompressed[1..])[12..]`.
/// Accepts compressed (33) or uncompressed (65) SEC1 bytes. This is how a v1
/// swap's participant pubkey maps to its address on an account leg — the same
/// key material as the UTXO HTLC, re-encoded for the account family.
pub fn addr20_from_pubkey(pubkey: &[u8]) -> Result<[u8; 20]> {
    let pk = libsecp256k1::PublicKey::parse_slice(pubkey, None)
        .map_err(|e| LegError::Bad(format!("bad secp256k1 pubkey: {e}")))?;
    let uncompressed = pk.serialize(); // 65 bytes, 0x04 ‖ X ‖ Y
    let h = crate::abi::keccak256(&uncompressed[1..]);
    let mut o = [0u8; 20];
    o.copy_from_slice(&h[12..]);
    Ok(o)
}

/// Decode a base58check TRON address (`T...`) to its 20-byte account identity.
pub fn addr20_from_base58(s: &str) -> Result<[u8; 20]> {
    use std::str::FromStr;
    let a = TronAddress::from_str(s)
        .map_err(|e| LegError::Bad(format!("bad TRON address {s:?}: {e}")))?;
    let mut o = [0u8; 20];
    o.copy_from_slice(&a.as_bytes()[1..]);
    Ok(o)
}

/// Encode a 20-byte account identity as its base58check TRON address (`T...`).
pub fn base58_from_addr20(a20: [u8; 20]) -> String {
    TvmLeg::b58(a20)
}

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize().into()
}
fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_helpers_match_tronweb_vectors() {
        let mut a = [0u8; 20];
        a[19] = 1;
        assert_eq!(TvmLeg::b58(a), "T9yD14Nj9j7xAB4dbGeiX9h8unkKLxmGkn");
        let mut b = [0u8; 20];
        b[19] = 2;
        assert_eq!(TvmLeg::b58(b), "T9yD14Nj9j7xAB4dbGeiX9h8unkKT76qbH");
    }

    #[test]
    fn pubkey_to_address_agrees_with_secret_key_derivation() {
        // addr20_from_pubkey(pubkey(sk)) must equal the address TvmLeg derives
        // straight from sk — the two derivations are the same account.
        for byte in [1u8, 2, 7, 200] {
            let mut raw = [0u8; 32];
            raw[31] = byte;
            let sk = SecretKey::parse(&raw).unwrap();
            let pk = libsecp256k1::PublicKey::from_secret_key(&sk);
            let from_pub = addr20_from_pubkey(&pk.serialize_compressed()).unwrap();
            let via_secret = {
                let a = TronAddress::from_secret_key(&sk, &TronFormat::Standard).unwrap();
                let mut o = [0u8; 20];
                o.copy_from_slice(&a.as_bytes()[1..]);
                o
            };
            assert_eq!(from_pub, via_secret, "mismatch for sk={byte}");
        }
    }

    #[test]
    fn write_verbs_need_a_key() {
        let leg = TvmLeg::new(
            "usdt-tron".into(),
            vec!["https://nile.trongrid.io".into()],
            [1u8; 20],
            [2u8; 20],
        );
        assert!(leg.funder_addr20().is_err(), "no key => no funder address");
    }
}
