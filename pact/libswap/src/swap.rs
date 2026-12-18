//! Swap parameters and HTLC spend transactions — spec §6, §7, §9.

use anyhow::{ensure, Context, Result};
use bitcoin::absolute::LockTime;
use bitcoin::hashes::Hash;
use bitcoin::secp256k1::{Message, Secp256k1, SecretKey};
use bitcoin::sighash::{EcdsaSighashType, SighashCache};
use bitcoin::transaction::Version;
use bitcoin::{Amount, OutPoint, Script, ScriptBuf, Sequence, Transaction, TxIn, TxOut, Witness};
use serde::{Deserialize, Serialize};

use crate::htlc::{script_sig_from_items, Htlc, HtlcWrap};
use crate::params::ChainParams;

/// Both redeem and refund signal RBF and keep locktime enforceable
/// (spec §6.2/§6.3).
pub const HTLC_SPEND_SEQUENCE: u32 = 0xFFFF_FFFD;

/// Conservative dust fallback (spec §6.4) for the swept output when the exact
/// destination script isn't known: Bitcoin Core's P2PKH threshold at the
/// default 3 sat/vB dust-relay fee — the largest common output type, so it
/// never under-estimates. Spend paths that DO know their destination use
/// [`dust_threshold`] instead, which matches Core exactly for that output type
/// (294 P2WPKH / 330 P2TR-P2WSH) and so is never *stricter* than the network.
pub const DUST_LIMIT_SAT: u64 = 546;

/// Bitcoin Core's dust threshold for `script` at the default 3 sat/vB
/// dust-relay fee — [`bitcoin::Script::minimal_non_dust`] is a line-for-line
/// port of Core's `GetDustThreshold`. Use this, not the [`DUST_LIMIT_SAT`]
/// fallback, wherever the spend's real destination is known: our redeem/refund
/// sweep to a fresh **P2WPKH** wallet address (Core default), whose true dust
/// is 294 sat — the flat 546 rejected outputs the network would happily relay,
/// stranding otherwise-recoverable sub-dust legs.
pub fn dust_threshold(script: &Script) -> u64 {
    script.minimal_non_dust().to_sat()
}

/// Planning feerate (sat/vB) behind the pre-funding minimum-leg floor: the rate
/// a redeem/refund might have to pay to confirm before its deadline. Matches the
/// engine's fallback feerate when it has no live estimate. It is the dominant
/// term in [`MIN_LEG_VALUE_SAT`] — raise it to reject more marginal small swaps.
pub const OFFER_PLANNING_FEERATE: u64 = 20;

/// Minimum satoshi value for EITHER leg of an offer/take, enforced BEFORE any
/// funding (unlike [`dust_threshold`], which fires only at spend-build time,
/// after the coins are already committed). A viable leg must stay spendable by
/// both redeem AND refund above dust at a plausible near-deadline feerate:
/// segwit-conservative dust (330, P2TR/P2WSH) + one redeem's fee at
/// [`OFFER_PLANNING_FEERATE`], using the larger v1 redeem vsize so the floor
/// holds across output types and wire versions. NOT enforced on the
/// swap-processing path, so an already-created sub-minimum swap can still refund.
pub const MIN_LEG_VALUE_SAT: u64 = 330 + REDEEM_TX_VSIZE * OFFER_PLANNING_FEERATE;

/// Reject an offer/take whose either leg is below [`MIN_LEG_VALUE_SAT`] — a
/// swap that could fund but then strand, unspendable above dust once fees are
/// paid near its deadline (spec §6.4). Labels legs from the maker's view
/// (`give`/`get`), matching the offer body.
/// pep-dex: [`MIN_LEG_VALUE_SAT`] generalised per chain. The leg must stay
/// spendable above the chain's dust (Core per-script rule, at least 330, or
/// the chain's `dust_floor_sat`) after one redeem at a plausible
/// near-deadline feerate: [`OFFER_PLANNING_FEERATE`], or twice the chain's
/// own minimum feerate where that is higher (Pepecoin/Dogecoin: 0.02 coin/kB),
/// using the redeem size of the leg's wrap. For BTC/LTC/BTCX this equals
/// [`MIN_LEG_VALUE_SAT`].
pub fn min_leg_value_sat(chain: &ChainParams, wrap: HtlcWrap) -> u64 {
    let planning = OFFER_PLANNING_FEERATE.max(chain.min_feerate_sat_kvb.div_ceil(1000) * 2);
    let vsize = match wrap {
        HtlcWrap::P2wsh => REDEEM_TX_VSIZE,
        HtlcWrap::P2sh => REDEEM_TX_VSIZE_P2SH,
    };
    330u64
        .max(chain.dust_floor_sat)
        .saturating_add(vsize.saturating_mul(planning))
}

/// pep-dex: [`ensure_leg_values_viable`] against each leg's own chain
/// minimum ([`min_leg_value_sat`]). `give`/`get` are (chain, amount) from the
/// maker's view.
pub fn ensure_leg_values_viable_on(
    give: (&ChainParams, u64),
    get: (&ChainParams, u64),
) -> Result<()> {
    for (leg, (chain, amt)) in [("give", give), ("get", get)] {
        let wrap = crate::registry::htlc_wrap_for(chain.coin_id)?;
        let min = min_leg_value_sat(chain, wrap);
        ensure!(
            amt >= min,
            "{leg} leg {amt} base units is below the {min} minimum for {} — \
             too small to redeem or refund above dust once fees are paid near \
             the deadline (spec §6.4)",
            chain.coin_id
        );
    }
    Ok(())
}

pub fn ensure_leg_values_viable(give_sat: u64, get_sat: u64) -> Result<()> {
    for (leg, amt) in [("give", give_sat), ("get", get_sat)] {
        ensure!(
            amt >= MIN_LEG_VALUE_SAT,
            "{leg} leg {amt} sat is below the {MIN_LEG_VALUE_SAT}-sat minimum — \
             too small to redeem or refund above dust once fees are paid near \
             the deadline (spec §6.4)"
        );
    }
    Ok(())
}

/// Worst-case vsizes of the 1-in/1-out HTLC spends (P2WSH input with the
/// §6.2/§6.3 witnesses, one P2WSH-sized output) — used to turn a feerate
/// into an absolute fee before the witness exists.
pub const REDEEM_TX_VSIZE: u64 = 155;
pub const REFUND_TX_VSIZE: u64 = 146;

/// pep-dex: worst-case sizes of the same spends from a **P2SH** HTLC (chains
/// without SegWit, so no witness discount).
///
/// Redeem scriptSig: sig push (1+73), pubkey push (1+33), preimage push
/// (1+32), OP_1, and the redeem-script push (OP_PUSHDATA1, length, 98 bytes):
/// 242 bytes. Whole tx: version 4, input count 1, input (outpoint 36, length
/// 1, scriptSig 242, sequence 4), output count 1, one P2PKH output 34,
/// locktime 4: 327 bytes. The refund drops the preimage push (33 bytes) and
/// uses OP_0 as selector: 294 bytes. Checked against real pepecoind spends
/// in tools/pep-regtest.
pub const REDEEM_TX_VSIZE_P2SH: u64 = 327;
pub const REFUND_TX_VSIZE_P2SH: u64 = 294;

/// Estimated vsize of the HTLC *funding* tx (spec §6.1) — a normal wallet
/// send building the P2WSH output. Unlike the spends above this isn't a tx we
/// construct (the user's core wallet does, coin-selection and all), so it's an
/// estimate for the fee *preview* only: one P2WPKH input + the P2WSH HTLC
/// output + a P2WPKH change output ≈ 1-in/2-out segwit ≈ 150–170 vB. 160 is a
/// sensible mid-point; real wallet selection (more inputs) may differ.
pub const FUND_TX_VSIZE: u64 = 160;

/// pep-dex: funding-tx estimate on a legacy chain (Pepecoin/Dogecoin): one
/// P2PKH input (~148 B) + the P2SH HTLC output (32 B) + P2PKH change (34 B)
/// + 10 B overhead ≈ 224; rounded up. Fee preview only, like the above.
pub const FUND_TX_VSIZE_LEGACY: u64 = 226;

/// Default for the deprecated [`crate::fee_policy::FeeBumpPolicy::min_fee_sat`]
/// field — retained only so previously-persisted policies still deserialize. It
/// is **not** a fee floor: every spend/bump is market-derived (`spend_fee_sat` /
/// [`crate::fee_policy::FeeBumpPolicy::target_feerate`]).
pub const MIN_SPEND_FEE_SAT: u64 = 1000;

/// Absolute fee (sat) for an HTLC spend at the given feerate. The feerate is
/// already market-derived and clamped to ≥ 1 sat/vB upstream (`target_feerate`
/// and the estimator), 1 sat/vB being the relay minimum — so this is just
/// `rate × vsize` with a defensive min-relay guard, **not** an arbitrary
/// absolute floor (the old 1000-sat floor was removed: it overrode the market
/// price on quiet mempools).
pub fn spend_fee_sat(rate_sat_per_vb: u64, tx_vsize: u64) -> u64 {
    rate_sat_per_vb.max(1).saturating_mul(tx_vsize)
}

/// Legacy alias used by tests; production paths compute via
/// [`spend_fee_sat`].
pub const FLAT_FEE_SAT: u64 = MIN_SPEND_FEE_SAT;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Alice — holds the preimage, locks chain A, refund at T1.
    Initiator,
    /// Bob — locks chain B, refund at T2 < T1.
    Participant,
}

/// Spec §9 lifecycle (one party's view). Refund states are reachable from
/// any funded state via the clock, not via messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Created,
    Accepted,
    FundedA,
    FundedB,
    RedeemedB,
    Completed,
    Refunded,
    Aborted,
}

/// Everything both parties know after `accept` — sufficient to reconstruct
/// both HTLCs deterministically (spec §8.4).
#[derive(Debug, Clone)]
pub struct SwapParams {
    pub chain_a: &'static ChainParams,
    pub chain_b: &'static ChainParams,
    pub amount_a: u64,
    pub amount_b: u64,
    pub hash_h: [u8; 32],
    pub t1: u32,
    pub t2: u32,
    pub n_a: u32,
    pub n_b: u32,
    pub alice_refund_pubkey_a: bitcoin::secp256k1::PublicKey,
    pub alice_redeem_pubkey_b: bitcoin::secp256k1::PublicKey,
    pub bob_redeem_pubkey_a: bitcoin::secp256k1::PublicKey,
    pub bob_refund_pubkey_b: bitcoin::secp256k1::PublicKey,
}

impl SwapParams {
    /// Structural timelock rules that hold on every network (spec §7.1).
    /// Network-profile duration minimums (§7.3) are policy, checked by the
    /// caller against its own clock and profile.
    pub fn validate_structure(&self) -> Result<()> {
        ensure!(self.t2 < self.t1, "spec §7.1: T2 must be < T1");
        ensure!(
            self.amount_a > 0 && self.amount_b > 0,
            "amounts must be positive"
        );
        Ok(())
    }

    /// The chain-A HTLC: Bob redeems with `s`, Alice refunds at T1. Wrapped
    /// as P2WSH or P2SH according to chain A's capabilities (pep-dex).
    pub fn htlc_a(&self) -> Result<Htlc> {
        Ok(Htlc::new(
            self.hash_h,
            self.bob_redeem_pubkey_a,
            self.alice_refund_pubkey_a,
            self.t1,
        )?
        .with_wrap(crate::registry::htlc_wrap_for(self.chain_a.coin_id)?)
        .with_min_output(self.chain_a.dust_floor_sat))
    }

    /// The chain-B HTLC: Alice redeems with `s`, Bob refunds at T2. Wrapped
    /// as P2WSH or P2SH according to chain B's capabilities (pep-dex).
    pub fn htlc_b(&self) -> Result<Htlc> {
        Ok(Htlc::new(
            self.hash_h,
            self.alice_redeem_pubkey_b,
            self.bob_refund_pubkey_b,
            self.t2,
        )?
        .with_wrap(crate::registry::htlc_wrap_for(self.chain_b.coin_id)?)
        .with_min_output(self.chain_b.dust_floor_sat))
    }
}

/// Shared skeleton + BIP143 signature for both HTLC spend paths.
fn signed_htlc_spend(
    htlc: &Htlc,
    outpoint: OutPoint,
    htlc_value_sat: u64,
    destination: ScriptBuf,
    fee_sat: u64,
    lock_time: LockTime,
    key: &SecretKey,
    build_witness: impl FnOnce(Vec<u8>, Vec<u8>, &ScriptBuf) -> Witness,
) -> Result<Transaction> {
    // pep-dex: never below the chain's dust floor (Pepecoin/Dogecoin 0.01).
    let dust = dust_threshold(&destination).max(htlc.min_output_sat);
    ensure!(
        htlc_value_sat > fee_sat + dust,
        "HTLC value {htlc_value_sat} cannot cover fee {fee_sat} plus dust {dust} (spec §6.4)"
    );
    let witness_script = htlc.witness_script();
    let mut tx = Transaction {
        version: Version::TWO,
        lock_time,
        input: vec![TxIn {
            previous_output: outpoint,
            script_sig: ScriptBuf::new(),
            sequence: Sequence::from_consensus(HTLC_SPEND_SEQUENCE),
            witness: Witness::default(),
        }],
        output: vec![TxOut {
            value: Amount::from_sat(htlc_value_sat - fee_sat),
            script_pubkey: destination,
        }],
    };

    // pep-dex: P2SH legs sign the legacy sighash (scriptCode = the redeem
    // script) and carry the same items in the scriptSig instead of the
    // witness.
    let digest: [u8; 32] = match htlc.wrap {
        HtlcWrap::P2wsh => SighashCache::new(&tx)
            .p2wsh_signature_hash(
                0,
                &witness_script,
                Amount::from_sat(htlc_value_sat),
                EcdsaSighashType::All,
            )
            .context("sighash computation")?
            .to_byte_array(),
        HtlcWrap::P2sh => SighashCache::new(&tx)
            .legacy_signature_hash(0, &witness_script, EcdsaSighashType::All.to_u32())
            .context("legacy sighash computation")?
            .to_byte_array(),
    };
    let secp = Secp256k1::new();
    let signature = secp.sign_ecdsa(&Message::from_digest(digest), key);
    let mut sig_with_hashtype = signature.serialize_der().to_vec();
    sig_with_hashtype.push(EcdsaSighashType::All as u8);
    let pubkey = key.public_key(&secp).serialize().to_vec();

    let witness = build_witness(sig_with_hashtype, pubkey, &witness_script);
    match htlc.wrap {
        HtlcWrap::P2wsh => tx.input[0].witness = witness,
        HtlcWrap::P2sh => {
            let items: Vec<Vec<u8>> = witness.iter().map(|w| w.to_vec()).collect();
            tx.input[0].script_sig = script_sig_from_items(&items)?;
        }
    }
    Ok(tx)
}

/// Redeem transaction (spec §6.2): hash branch, witness
/// `[sig, pubkey, s, 0x01, witness_script]`, nLockTime 0.
pub fn build_redeem_tx(
    htlc: &Htlc,
    outpoint: OutPoint,
    htlc_value_sat: u64,
    destination: ScriptBuf,
    fee_sat: u64,
    preimage: &[u8; 32],
    key: &SecretKey,
) -> Result<Transaction> {
    signed_htlc_spend(
        htlc,
        outpoint,
        htlc_value_sat,
        destination,
        fee_sat,
        LockTime::ZERO,
        key,
        |sig, pubkey, witness_script| {
            let mut witness = Witness::new();
            witness.push(sig);
            witness.push(pubkey);
            witness.push(preimage);
            witness.push([0x01]); // select the OP_IF branch
            witness.push(witness_script.as_bytes());
            witness
        },
    )
}

/// Refund transaction (spec §6.3): timeout branch, witness
/// `[sig, pubkey, <>, witness_script]`, nLockTime = T. Valid only once the
/// chain's MTP reaches T; broadcasting earlier is rejected, not fatal.
pub fn build_refund_tx(
    htlc: &Htlc,
    outpoint: OutPoint,
    htlc_value_sat: u64,
    destination: ScriptBuf,
    fee_sat: u64,
    key: &SecretKey,
) -> Result<Transaction> {
    signed_htlc_spend(
        htlc,
        outpoint,
        htlc_value_sat,
        destination,
        fee_sat,
        LockTime::from_consensus(htlc.locktime),
        key,
        |sig, pubkey, witness_script| {
            let mut witness = Witness::new();
            witness.push(sig);
            witness.push(pubkey);
            witness.push([] as [u8; 0]); // empty item selects the OP_ELSE branch
            witness.push(witness_script.as_bytes());
            witness
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{DeriveScope, PactSeed, COIN_BTC, COIN_BTCX};
    use crate::params::{BTCX_REGTEST, BTC_REGTEST};
    use std::str::FromStr;

    fn test_params() -> (SwapParams, PactSeed, PactSeed, [u8; 32]) {
        let alice = PactSeed::from_seed(&[1u8; 64]).unwrap();
        let bob = PactSeed::from_seed(&[2u8; 64]).unwrap();
        let s = alice.preimage(DeriveScope::LEGACY, 0).unwrap();
        let params = SwapParams {
            chain_a: &BTCX_REGTEST,
            chain_b: &BTC_REGTEST,
            amount_a: 50_0000_0000,
            amount_b: 10_0000,
            hash_h: crate::keys::hash_preimage(&s),
            t1: 1_780_043_200,
            t2: 1_780_021_600,
            n_a: 1,
            n_b: 1,
            alice_refund_pubkey_a: alice
                .swap_pubkey(COIN_BTCX, DeriveScope::LEGACY, 0)
                .unwrap(),
            alice_redeem_pubkey_b: alice.swap_pubkey(COIN_BTC, DeriveScope::LEGACY, 0).unwrap(),
            bob_redeem_pubkey_a: bob.swap_pubkey(COIN_BTCX, DeriveScope::LEGACY, 0).unwrap(),
            bob_refund_pubkey_b: bob.swap_pubkey(COIN_BTC, DeriveScope::LEGACY, 0).unwrap(),
        };
        (params, alice, bob, s)
    }

    #[test]
    fn htlc_composition_uses_right_keys_and_locktimes() {
        let (params, ..) = test_params();
        params.validate_structure().unwrap();
        let a = params.htlc_a().unwrap();
        let b = params.htlc_b().unwrap();
        assert_eq!(a.locktime, params.t1);
        assert_eq!(b.locktime, params.t2);
        assert_eq!(a.redeem_pubkey, params.bob_redeem_pubkey_a);
        assert_eq!(b.redeem_pubkey, params.alice_redeem_pubkey_b);
        assert_ne!(a.witness_script(), b.witness_script());

        let mut bad = params.clone();
        bad.t2 = bad.t1;
        assert!(bad.validate_structure().is_err());
    }

    #[test]
    fn redeem_and_refund_tx_shape() {
        let (params, alice, bob, s) = test_params();
        let htlc_b = params.htlc_b().unwrap();
        let outpoint = OutPoint {
            txid: bitcoin::Txid::from_str(
                "1111111111111111111111111111111111111111111111111111111111111111",
            )
            .unwrap(),
            vout: 0,
        };
        let dest = ScriptBuf::new_p2wsh(&ScriptBuf::from(vec![0x51u8]).wscript_hash());

        let redeem = build_redeem_tx(
            &htlc_b,
            outpoint,
            params.amount_b,
            dest.clone(),
            FLAT_FEE_SAT,
            &s,
            &alice
                .swap_secret_key(COIN_BTC, DeriveScope::LEGACY, 0)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(redeem.lock_time, LockTime::ZERO);
        assert_eq!(redeem.input[0].sequence.0, HTLC_SPEND_SEQUENCE);
        assert_eq!(
            redeem.output[0].value.to_sat(),
            params.amount_b - FLAT_FEE_SAT
        );
        let witness: Vec<_> = redeem.input[0].witness.iter().map(|i| i.to_vec()).collect();
        assert_eq!(witness.len(), 5);
        assert_eq!(witness[2], s.to_vec());
        assert_eq!(witness[3], vec![0x01]);
        assert_eq!(witness[4], htlc_b.witness_script().as_bytes().to_vec());
        assert_eq!(
            crate::htlc::extract_preimage(&witness, &params.hash_h),
            Some(s)
        );

        let refund = build_refund_tx(
            &htlc_b,
            outpoint,
            params.amount_b,
            dest,
            FLAT_FEE_SAT,
            &bob.swap_secret_key(COIN_BTC, DeriveScope::LEGACY, 0)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(refund.lock_time.to_consensus_u32(), params.t2);
        let witness: Vec<_> = refund.input[0].witness.iter().map(|i| i.to_vec()).collect();
        assert_eq!(witness.len(), 4);
        assert!(witness[2].is_empty());

        // Value must cover fee + dust.
        let too_small = build_redeem_tx(
            &htlc_b,
            outpoint,
            FLAT_FEE_SAT + 100,
            ScriptBuf::new(),
            FLAT_FEE_SAT,
            &s,
            &alice
                .swap_secret_key(COIN_BTC, DeriveScope::LEGACY, 0)
                .unwrap(),
        );
        assert!(too_small.is_err());
    }

    #[test]
    fn dust_threshold_matches_core_per_output_type() {
        use bitcoin::hashes::Hash;
        use bitcoin::{PubkeyHash, WPubkeyHash, WScriptHash};
        // Bitcoin Core's GetDustThreshold at the default 3 sat/vB dust-relay fee.
        let p2wpkh = ScriptBuf::new_p2wpkh(&WPubkeyHash::from_byte_array([7u8; 20]));
        let p2wsh = ScriptBuf::new_p2wsh(&WScriptHash::from_byte_array([7u8; 32]));
        let p2pkh = ScriptBuf::new_p2pkh(&PubkeyHash::from_byte_array([7u8; 20]));
        assert_eq!(dust_threshold(&p2wpkh), 294, "P2WPKH");
        assert_eq!(dust_threshold(&p2wsh), 330, "P2WSH");
        assert_eq!(dust_threshold(&p2pkh), 546, "P2PKH");
        // The flat fallback is Core's P2PKH value — never below any real type,
        // so it is safe but stricter than the segwit outputs we actually use.
        assert_eq!(DUST_LIMIT_SAT, dust_threshold(&p2pkh));
    }

    #[test]
    fn refund_of_a_500_sat_leg_builds_to_p2wpkh_but_not_p2pkh() {
        // The rc12 field case (swap b590c699): a 500-sat leg. Against the real
        // P2WPKH dust (294) it IS refundable at 1 sat/vB — 500 − 146 = 354 > 294.
        // The flat 546 used to reject it, stranding the coins. This proves the
        // guard is now output-type-accurate, not merely loosened.
        use bitcoin::hashes::Hash;
        use bitcoin::WPubkeyHash;
        let (params, _alice, bob, _s) = test_params();
        let htlc_b = params.htlc_b().unwrap();
        let outpoint = OutPoint {
            txid: bitcoin::Txid::from_str(
                "2222222222222222222222222222222222222222222222222222222222222222",
            )
            .unwrap(),
            vout: 0,
        };
        let bob_key = bob
            .swap_secret_key(COIN_BTC, DeriveScope::LEGACY, 0)
            .unwrap();
        let fee = REFUND_TX_VSIZE; // 1 sat/vB
        let p2wpkh = ScriptBuf::new_p2wpkh(&WPubkeyHash::from_byte_array([9u8; 20]));
        let refund = build_refund_tx(&htlc_b, outpoint, 500, p2wpkh, fee, &bob_key)
            .expect("500-sat leg refunds above P2WPKH dust");
        assert_eq!(refund.output[0].value.to_sat(), 500 - fee); // 354

        // Same 500 sat to a legacy P2PKH output (dust 546) still can't: 354 < 546.
        let p2pkh = ScriptBuf::new_p2pkh(&bitcoin::PubkeyHash::from_byte_array([9u8; 20]));
        assert!(build_refund_tx(&htlc_b, outpoint, 500, p2pkh, fee, &bob_key).is_err());
    }

    #[test]
    fn min_leg_gate_rejects_sub_viable_legs() {
        assert_eq!(
            MIN_LEG_VALUE_SAT,
            330 + REDEEM_TX_VSIZE * OFFER_PLANNING_FEERATE
        );
        assert_eq!(MIN_LEG_VALUE_SAT, 3430);
        // Exactly at the floor passes; either leg below it is rejected, named.
        ensure_leg_values_viable(MIN_LEG_VALUE_SAT, MIN_LEG_VALUE_SAT).unwrap();
        let give_err = ensure_leg_values_viable(MIN_LEG_VALUE_SAT - 1, 10_000)
            .unwrap_err()
            .to_string();
        assert!(give_err.contains("give leg"), "{give_err}");
        let get_err = ensure_leg_values_viable(10_000, 500)
            .unwrap_err()
            .to_string();
        assert!(get_err.contains("get leg"), "{get_err}");
    }
    // ---- pep-dex: P2SH legs ----------------------------------------------

    #[test]
    fn p2sh_redeem_and_refund_are_authentic_with_items_in_script_sig() {
        use crate::reconstruct::{classify_v1_spend, witness_authentic, SpendKind};
        use bitcoin::hashes::Hash;
        use bitcoin::PubkeyHash;
        let (params, alice, bob, s) = test_params();
        let htlc = params.htlc_b().unwrap().with_wrap(HtlcWrap::P2sh);
        let spk = htlc.script_pubkey();
        assert!(spk.is_p2sh());
        let outpoint = OutPoint {
            txid: bitcoin::Txid::from_str(
                "3333333333333333333333333333333333333333333333333333333333333333",
            )
            .unwrap(),
            vout: 0,
        };
        let dest = ScriptBuf::new_p2pkh(&PubkeyHash::from_byte_array([9u8; 20]));
        let alice_key = alice
            .swap_secret_key(COIN_BTC, DeriveScope::LEGACY, 0)
            .unwrap();
        let bob_key = bob
            .swap_secret_key(COIN_BTC, DeriveScope::LEGACY, 0)
            .unwrap();

        // Redeem: no witness, items in the scriptSig, same order as P2WSH.
        let redeem = build_redeem_tx(
            &htlc,
            outpoint,
            params.amount_b,
            dest.clone(),
            FLAT_FEE_SAT,
            &s,
            &alice_key,
        )
        .unwrap();
        assert!(redeem.input[0].witness.is_empty());
        assert!(redeem.input[0].script_sig.is_push_only());
        let items = crate::htlc::spend_items(&redeem.input[0]).unwrap();
        assert_eq!(items.len(), 5);
        assert_eq!(items[2], s.to_vec());
        assert_eq!(items[3], vec![0x01]);
        assert_eq!(items[4], htlc.witness_script().as_bytes().to_vec());
        assert_eq!(
            crate::htlc::extract_preimage_from_input(&redeem.input[0], &params.hash_h),
            Some(s)
        );
        assert_eq!(classify_v1_spend(&items, &params.hash_h), SpendKind::Redeem);
        assert!(witness_authentic(&spk, params.amount_b, &redeem, 0));

        // Refund: OP_0 selector, nLockTime = T, also authentic.
        let refund = build_refund_tx(
            &htlc,
            outpoint,
            params.amount_b,
            dest.clone(),
            FLAT_FEE_SAT,
            &bob_key,
        )
        .unwrap();
        assert_eq!(refund.lock_time.to_consensus_u32(), params.t2);
        assert!(refund.input[0].witness.is_empty());
        let items = crate::htlc::spend_items(&refund.input[0]).unwrap();
        assert_eq!(items.len(), 4);
        assert!(items[2].is_empty());
        assert_eq!(classify_v1_spend(&items, &params.hash_h), SpendKind::Refund);
        assert!(witness_authentic(&spk, params.amount_b, &refund, 0));

        // Tampering breaks the legacy signature.
        let mut tampered = redeem.clone();
        tampered.output[0].value = Amount::from_sat(tampered.output[0].value.to_sat() - 1);
        assert!(!witness_authentic(&spk, params.amount_b, &tampered, 0));
        // The refund key cannot take the redeem branch (and vice versa).
        let wrong_branch = build_redeem_tx(
            &htlc,
            outpoint,
            params.amount_b,
            dest.clone(),
            FLAT_FEE_SAT,
            &s,
            &bob_key,
        )
        .unwrap();
        assert!(!witness_authentic(&spk, params.amount_b, &wrong_branch, 0));
        let wrong_refund = build_refund_tx(
            &htlc,
            outpoint,
            params.amount_b,
            dest,
            FLAT_FEE_SAT,
            &alice_key,
        )
        .unwrap();
        assert!(!witness_authentic(&spk, params.amount_b, &wrong_refund, 0));
        // A P2SH spend does not authenticate against the P2WSH output of the
        // same script (and the P2WSH spend not against the P2SH output).
        let p2wsh = params.htlc_b().unwrap();
        assert!(!witness_authentic(
            &p2wsh.script_pubkey(),
            params.amount_b,
            &redeem,
            0
        ));
        let segwit_redeem = build_redeem_tx(
            &p2wsh,
            outpoint,
            params.amount_b,
            ScriptBuf::new_p2pkh(&PubkeyHash::from_byte_array([9u8; 20])),
            FLAT_FEE_SAT,
            &s,
            &alice_key,
        )
        .unwrap();
        assert!(witness_authentic(
            &p2wsh.script_pubkey(),
            params.amount_b,
            &segwit_redeem,
            0
        ));
        assert!(!witness_authentic(&spk, params.amount_b, &segwit_redeem, 0));
    }

    #[test]
    fn swap_params_wrap_follows_chain_capabilities() {
        // Both shipped built-ins have segwit: upstream P2WSH unchanged.
        let (params, ..) = test_params();
        assert_eq!(params.htlc_a().unwrap().wrap, HtlcWrap::P2wsh);
        assert_eq!(params.htlc_b().unwrap().wrap, HtlcWrap::P2wsh);
        assert!(params.htlc_a().unwrap().script_pubkey().is_p2wsh());
    }
    /// A Pepecoin-like chain for the pep-dex fee/dust tests: values from
    /// Pepecoin Core 1.1.0 (0.01 PEP/kB to be mined, dust 0.01 PEP).
    fn pep_like() -> ChainParams {
        ChainParams {
            coin_id: "pep-test",
            min_feerate_sat_kvb: 1_000_000,
            dust_floor_sat: 1_000_000,
            p2pkh_prefix: 56,
            p2sh_prefix: 22,
            ..BTC_REGTEST
        }
    }

    #[test]
    fn leg_minimum_per_chain() {
        // BTC/LTC/BTCX: exactly the upstream constant.
        assert_eq!(
            min_leg_value_sat(&BTC_REGTEST, HtlcWrap::P2wsh),
            MIN_LEG_VALUE_SAT
        );
        // Pepecoin: dust floor 0.01 PEP + one P2SH redeem at 2x its minimum
        // feerate (2000 sat/vB): 1_000_000 + 327 * 2000 = 1_654_000.
        let pep = pep_like();
        assert_eq!(min_leg_value_sat(&pep, HtlcWrap::P2sh), 1_654_000);
    }

    #[test]
    fn p2sh_sizes_and_chain_dust_floor() {
        use bitcoin::hashes::Hash;
        use bitcoin::PubkeyHash;
        let (params, alice, _bob, s) = test_params();
        let htlc = params.htlc_b().unwrap().with_wrap(HtlcWrap::P2sh);
        assert_eq!(htlc.redeem_vsize(), REDEEM_TX_VSIZE_P2SH);
        assert_eq!(htlc.refund_vsize(), REFUND_TX_VSIZE_P2SH);
        assert_eq!(params.htlc_b().unwrap().redeem_vsize(), REDEEM_TX_VSIZE);
        let outpoint = OutPoint {
            txid: bitcoin::Txid::from_str(
                "4444444444444444444444444444444444444444444444444444444444444444",
            )
            .unwrap(),
            vout: 0,
        };
        let dest = ScriptBuf::new_p2pkh(&PubkeyHash::from_byte_array([9u8; 20]));
        let key = alice
            .swap_secret_key(COIN_BTC, DeriveScope::LEGACY, 0)
            .unwrap();
        // The real tx never exceeds the worst-case size used for fees.
        let redeem =
            build_redeem_tx(&htlc, outpoint, 50_000_000, dest.clone(), 1_000, &s, &key).unwrap();
        assert!(redeem.vsize() as u64 <= REDEEM_TX_VSIZE_P2SH);
        // With Pepecoin's 0.01 dust floor a 0.0105 leg paying a 0.001 fee
        // would leave 0.0095 < 0.01: refused before signing...
        let floored = htlc.with_min_output(1_000_000);
        assert!(build_redeem_tx(
            &floored,
            outpoint,
            1_050_000,
            dest.clone(),
            100_000,
            &s,
            &key
        )
        .is_err());
        // ...while the Core P2PKH rule alone (546) would have allowed it.
        assert!(
            build_redeem_tx(&htlc, outpoint, 1_050_000, dest.clone(), 100_000, &s, &key).is_ok()
        );
        assert!(build_redeem_tx(&floored, outpoint, 1_200_000, dest, 100_000, &s, &key).is_ok());
    }

    #[test]
    fn chain_fee_ceiling_and_dust() {
        use bitcoin::hashes::Hash;
        use bitcoin::PubkeyHash;
        let pep = pep_like();
        // Bitcoin-scaled operator ceiling kept on BTC...
        assert_eq!(BTC_REGTEST.fee_ceiling_sat_kvb(500), 500_000);
        // ...but never below 10x the chain minimum on Pepecoin.
        assert_eq!(pep.fee_ceiling_sat_kvb(500), 10_000_000);
        let p2pkh = ScriptBuf::new_p2pkh(&PubkeyHash::from_byte_array([1u8; 20]));
        assert_eq!(BTC_REGTEST.dust_for(&p2pkh), 546);
        assert_eq!(pep.dust_for(&p2pkh), 1_000_000);
        let policy = crate::fee_policy::FeeBumpPolicy::default();
        // Pepecoin market 1000 sat/vB is not clamped to 500.
        assert_eq!(
            policy.target_feerate_capped(
                1000,
                100_000_000,
                327,
                pep.fee_ceiling_sat_kvb(500) / 1000
            ),
            1000
        );
        assert_eq!(policy.target_feerate(1000, 100_000_000, 327), 500);
    }
}
