//! The pact-htlc-v1 witness script and its output — spec §5.
//!
//! The same script can be wrapped either as P2WSH (SegWit chains,
//! upstream behaviour) or as classic P2SH (chains without SegWit such as
//! Pepecoin and Dogecoin). The script itself never changes; see [`HtlcWrap`].
//!
//! ```text
//! OP_IF
//!     OP_SIZE 32 OP_EQUALVERIFY
//!     OP_SHA256 <H> OP_EQUALVERIFY
//!     OP_DUP OP_HASH160 <hash160(redeem_pubkey)>
//! OP_ELSE
//!     <T> OP_CHECKLOCKTIMEVERIFY OP_DROP
//!     OP_DUP OP_HASH160 <hash160(refund_pubkey)>
//! OP_ENDIF
//! OP_EQUALVERIFY
//! OP_CHECKSIG
//! ```

use anyhow::{bail, Result};
use bitcoin::hashes::{hash160, sha256, Hash};
use bitcoin::opcodes::all::{
    OP_CHECKSIG, OP_CLTV, OP_DROP, OP_DUP, OP_ELSE, OP_ENDIF, OP_EQUALVERIFY, OP_HASH160, OP_IF,
    OP_PUSHBYTES_0, OP_PUSHNUM_1, OP_PUSHNUM_16, OP_PUSHNUM_NEG1, OP_SHA256, OP_SIZE,
};
use bitcoin::script::{Builder, Instruction, PushBytesBuf};
use bitcoin::secp256k1::PublicKey;
use bitcoin::{Script, ScriptBuf, TxIn};

use crate::params::ChainParams;

/// Locktimes below this are block heights, which v1 forbids (spec §5).
pub const MIN_TIME_LOCKTIME: u32 = 500_000_000;

/// How the (unchanged) v1 script is wrapped into an output.
///
/// Pepecoin and Dogecoin have no SegWit, so their leg of a swap
/// uses classic P2SH. The witness script, the spend items and their order
/// are identical in both wraps; only where they live differs (witness vs.
/// scriptSig) and which sighash signs them (BIP143 vs. legacy).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HtlcWrap {
    /// `OP_0 <SHA256(script)>` — upstream pact-htlc-v1.
    #[default]
    P2wsh,
    /// `OP_HASH160 <HASH160(script)> OP_EQUAL` — chains without SegWit.
    P2sh,
}

/// One HTLC instance (one chain leg of a swap).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Htlc {
    pub hash_h: [u8; 32],
    pub redeem_pubkey: PublicKey,
    pub refund_pubkey: PublicKey,
    /// Absolute Unix-time locktime `T` (CLTV, evaluated against BIP113 MTP).
    pub locktime: u32,
    /// Output wrap of this leg. [`Htlc::new`] defaults to P2WSH.
    pub wrap: HtlcWrap,
    /// Chain dust floor for this leg's spends (sat; 0 = Bitcoin
    /// Core's per-script rule only). See `ChainParams::dust_floor_sat`.
    pub min_output_sat: u64,
}

impl Htlc {
    pub fn new(
        hash_h: [u8; 32],
        redeem_pubkey: PublicKey,
        refund_pubkey: PublicKey,
        locktime: u32,
    ) -> Result<Self> {
        if locktime < MIN_TIME_LOCKTIME {
            bail!(
                "locktime {locktime} is a block height; v1 requires Unix-time locktimes (spec §5)"
            );
        }
        Ok(Self {
            hash_h,
            redeem_pubkey,
            refund_pubkey,
            locktime,
            wrap: HtlcWrap::P2wsh,
            min_output_sat: 0,
        })
    }

    /// The same HTLC with another output wrap.
    pub fn with_wrap(mut self, wrap: HtlcWrap) -> Self {
        self.wrap = wrap;
        self
    }

    /// The same HTLC with the chain's dust floor for its spends.
    pub fn with_min_output(mut self, min_output_sat: u64) -> Self {
        self.min_output_sat = min_output_sat;
        self
    }

    /// Worst-case vsize of this leg's 1-in/1-out redeem: the
    /// upstream P2WSH figure, or the legacy P2SH size.
    pub fn redeem_vsize(&self) -> u64 {
        match self.wrap {
            HtlcWrap::P2wsh => crate::swap::REDEEM_TX_VSIZE,
            HtlcWrap::P2sh => crate::swap::REDEEM_TX_VSIZE_P2SH,
        }
    }

    /// Worst-case vsize of this leg's 1-in/1-out refund.
    pub fn refund_vsize(&self) -> u64 {
        match self.wrap {
            HtlcWrap::P2wsh => crate::swap::REFUND_TX_VSIZE,
            HtlcWrap::P2sh => crate::swap::REFUND_TX_VSIZE_P2SH,
        }
    }

    /// The exact v1 witness script (spec §5).
    pub fn witness_script(&self) -> ScriptBuf {
        let redeem_pkh = hash160::Hash::hash(&self.redeem_pubkey.serialize()).to_byte_array();
        let refund_pkh = hash160::Hash::hash(&self.refund_pubkey.serialize()).to_byte_array();
        Builder::new()
            .push_opcode(OP_IF)
            .push_opcode(OP_SIZE)
            .push_int(32)
            .push_opcode(OP_EQUALVERIFY)
            .push_opcode(OP_SHA256)
            .push_slice(self.hash_h)
            .push_opcode(OP_EQUALVERIFY)
            .push_opcode(OP_DUP)
            .push_opcode(OP_HASH160)
            .push_slice(redeem_pkh)
            .push_opcode(OP_ELSE)
            .push_int(i64::from(self.locktime))
            .push_opcode(OP_CLTV)
            .push_opcode(OP_DROP)
            .push_opcode(OP_DUP)
            .push_opcode(OP_HASH160)
            .push_slice(refund_pkh)
            .push_opcode(OP_ENDIF)
            .push_opcode(OP_EQUALVERIFY)
            .push_opcode(OP_CHECKSIG)
            .into_script()
    }

    /// The output script of this leg: P2WSH `OP_0 <SHA256(script)>` or, for
    /// [`HtlcWrap::P2sh`], `OP_HASH160 <HASH160(script)> OP_EQUAL`.
    pub fn script_pubkey(&self) -> ScriptBuf {
        let script = self.witness_script();
        match self.wrap {
            HtlcWrap::P2wsh => ScriptBuf::new_p2wsh(&script.wscript_hash()),
            HtlcWrap::P2sh => ScriptBuf::new_p2sh(&script.script_hash()),
        }
    }

    /// The leg's address: bech32 under the chain's HRP (P2WSH) or base58check
    /// with the chain's P2SH prefix (P2SH).
    pub fn address(&self, chain: &ChainParams) -> Result<String> {
        match self.wrap {
            HtlcWrap::P2wsh => chain.p2wsh_address(&self.witness_script()),
            HtlcWrap::P2sh => Ok(chain.p2sh_address(&self.witness_script())),
        }
    }
}

/// Encode spend items as a push-only scriptSig (P2SH legs). Items
/// use the witness conventions — an empty item selects OP_ELSE, `[0x01]`
/// selects OP_IF — and are pushed minimally (empty -> OP_0, a single byte
/// 1..=16 -> OP_1..OP_16), so the result passes the SCRIPT_VERIFY_MINIMALDATA
/// relay policy. [`spend_items`] is the exact inverse.
pub fn script_sig_from_items(items: &[Vec<u8>]) -> Result<ScriptBuf> {
    let mut b = Builder::new();
    for item in items {
        b = match item.as_slice() {
            [] => b.push_opcode(OP_PUSHBYTES_0),
            [n @ 1..=16] => b.push_int(i64::from(*n)),
            bytes => b.push_slice(PushBytesBuf::try_from(bytes.to_vec())?),
        };
    }
    Ok(b.into_script())
}

/// The spend items of an input in witness form. A SegWit input
/// yields its witness; a legacy input yields its scriptSig pushes, with
/// OP_0 mapped to an empty item and OP_1..OP_16 to the single byte `n` —
/// exactly the shape a P2WSH spend would carry. Returns `None` when the
/// scriptSig contains anything but pushes (never ours, so never trusted).
pub fn spend_items(input: &TxIn) -> Option<Vec<Vec<u8>>> {
    if !input.witness.is_empty() {
        return Some(input.witness.iter().map(|w| w.to_vec()).collect());
    }
    script_sig_items(&input.script_sig)
}

/// The pushes of a push-only script as items (see [`spend_items`]).
pub fn script_sig_items(script_sig: &Script) -> Option<Vec<Vec<u8>>> {
    let mut out = Vec::new();
    for ins in script_sig.instructions() {
        match ins.ok()? {
            Instruction::PushBytes(p) => out.push(p.as_bytes().to_vec()),
            Instruction::Op(op) => {
                let code = op.to_u8();
                if (OP_PUSHNUM_1.to_u8()..=OP_PUSHNUM_16.to_u8()).contains(&code) {
                    out.push(vec![code - OP_PUSHNUM_1.to_u8() + 1]);
                } else if code == OP_PUSHNUM_NEG1.to_u8() {
                    // The one other opcode a P2SH scriptSig may hold
                    // (consensus demands push-only): the number -1, which is
                    // as truthy a branch selector as OP_1.
                    out.push(vec![0x81]);
                } else {
                    return None;
                }
            }
        }
    }
    Some(out)
}

/// The items of a spend for the purpose of FINDING THE SECRET in it: the
/// structured items when the input parses, otherwise every 32-byte window of
/// its scriptSig. Learning the secret must never depend on the counterparty
/// (or anyone who can rewrite an unsigned scriptSig) shaping the claim the
/// way we would: every candidate is checked against `H` anyway. Not for
/// judging what kind of spend it is — use [`spend_items`] for that.
pub fn spend_items_lossy(input: &TxIn) -> Vec<Vec<u8>> {
    spend_items(input).unwrap_or_else(|| {
        input
            .script_sig
            .as_bytes()
            .windows(32)
            .map(|w| w.to_vec())
            .collect()
    })
}

/// [`extract_preimage`] over any input, SegWit or legacy.
pub fn extract_preimage_from_input(input: &TxIn, hash_h: &[u8; 32]) -> Option<[u8; 32]> {
    extract_preimage(&spend_items_lossy(input), hash_h)
}

/// Extract the swap preimage from the witness of a transaction input that
/// spends an HTLC via the hash branch (spec §9.4). Backend data is
/// untrusted, so the candidate is verified against `H` rather than taken
/// positionally on faith.
pub fn extract_preimage(witness_items: &[Vec<u8>], hash_h: &[u8; 32]) -> Option<[u8; 32]> {
    for item in witness_items {
        if item.len() == 32 {
            let candidate: [u8; 32] = item.as_slice().try_into().expect("length checked");
            if sha256::Hash::hash(&candidate).to_byte_array() == *hash_h {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Learning the secret must not depend on how the claimer shaped the
    /// scriptSig. `OP_1NEGATE` is a standard, truthy branch selector that
    /// anyone can swap in for `OP_1` (the scriptSig is not signed); and
    /// whatever else a scriptSig holds, a 32-byte value hashing to `H` in
    /// it is the secret.
    #[test]
    fn preimage_is_found_in_any_script_sig_shape() {
        use bitcoin::blockdata::script::Builder;
        use bitcoin::opcodes::all::{OP_NOP, OP_PUSHNUM_NEG1};
        let secret = [7u8; 32];
        let hash = sha256::Hash::hash(&secret).to_byte_array();
        let input = |script_sig: ScriptBuf| TxIn {
            script_sig,
            ..TxIn::default()
        };
        let claim = |selector: bitcoin::Opcode| {
            Builder::new()
                .push_slice([0x30u8; 71])
                .push_slice([2u8; 33])
                .push_slice(secret)
                .push_opcode(selector)
                .push_slice([0xaau8; 70])
                .into_script()
        };

        let ours = input(claim(OP_PUSHNUM_1));
        assert_eq!(spend_items(&ours).unwrap()[3], vec![1]);
        assert_eq!(extract_preimage_from_input(&ours, &hash), Some(secret));

        let neg1 = input(claim(OP_PUSHNUM_NEG1));
        let items = spend_items(&neg1).expect("OP_1NEGATE is a push");
        assert_eq!(items.len(), 5);
        assert_eq!(items[3], vec![0x81]);
        assert_eq!(extract_preimage_from_input(&neg1, &hash), Some(secret));

        // Not push-only: no structured items (so never judged authentic),
        // yet the secret is still found.
        let odd = input(claim(OP_NOP));
        assert!(spend_items(&odd).is_none());
        assert_eq!(extract_preimage_from_input(&odd, &hash), Some(secret));
        // A truncated trailing push defeats the parser, not the search.
        let mut raw = claim(OP_PUSHNUM_1).into_bytes();
        raw.extend_from_slice(&[0x4c, 0xff, 0x01]);
        let broken = input(ScriptBuf::from_bytes(raw));
        assert!(spend_items(&broken).is_none());
        assert_eq!(extract_preimage_from_input(&broken, &hash), Some(secret));
        // And nothing is found where the secret is not.
        assert_eq!(extract_preimage_from_input(&ours, &[0u8; 32]), None);
    }
    use bitcoin::hashes::{sha256, Hash};
    use std::str::FromStr;

    fn test_htlc() -> Htlc {
        // Arbitrary but fixed keys (generator point and 2G).
        let redeem = PublicKey::from_str(
            "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798",
        )
        .unwrap();
        let refund = PublicKey::from_str(
            "02c6047f9441ed7d6d3045406e95c07cd85c778e4b8cef3ca7abac09b95c709ee5",
        )
        .unwrap();
        let s = [0x11u8; 32];
        let hash_h = sha256::Hash::hash(&s).to_byte_array();
        Htlc::new(hash_h, redeem, refund, 1_780_000_000).unwrap()
    }

    #[test]
    fn script_structure() {
        let script = test_htlc().witness_script();
        let bytes = script.as_bytes();
        // OP_IF OP_SIZE PUSH1 0x20 OP_EQUALVERIFY OP_SHA256 PUSH32 ...
        assert_eq!(&bytes[..7], &[0x63, 0x82, 0x01, 0x20, 0x88, 0xa8, 0x20]);
        assert_eq!(*bytes.last().unwrap(), 0xac); // OP_CHECKSIG
        assert_eq!(bytes[bytes.len() - 2], 0x88); // OP_EQUALVERIFY
        assert_eq!(bytes[bytes.len() - 3], 0x68); // OP_ENDIF
                                                  // 4-byte minimal CScriptNum push of the locktime in the ELSE branch.
        let lt = 1_780_000_000u32.to_le_bytes();
        let needle = [0x67u8, 0x04, lt[0], lt[1], lt[2], lt[3], 0xb1, 0x75];
        assert!(bytes.windows(needle.len()).any(|w| w == needle));
    }

    #[test]
    fn height_locktime_rejected() {
        let h = test_htlc();
        assert!(Htlc::new(h.hash_h, h.redeem_pubkey, h.refund_pubkey, 800_000).is_err());
    }

    #[test]
    fn p2wsh_and_addresses() {
        let htlc = test_htlc();
        let spk = htlc.script_pubkey();
        assert!(spk.is_p2wsh());
        let pocx = htlc.address(&crate::params::BTCX_REGTEST).unwrap();
        let btc = htlc.address(&crate::params::BTC_REGTEST).unwrap();
        assert!(pocx.starts_with("rpocx1"));
        assert!(btc.starts_with("bcrt1"));
    }

    #[test]
    fn preimage_extraction() {
        let s = [0x11u8; 32];
        let hash_h = sha256::Hash::hash(&s).to_byte_array();
        let witness = vec![
            vec![0x30u8; 71],
            vec![0x02u8; 33],
            s.to_vec(),
            vec![0x01],
            vec![0u8; 90],
        ];
        assert_eq!(extract_preimage(&witness, &hash_h), Some(s));
        // A wrong 32-byte item must not be accepted.
        let witness_bad = vec![vec![0x22u8; 32]];
        assert_eq!(extract_preimage(&witness_bad, &hash_h), None);
    }
    // ---- P2SH wrap ------------------------------------------------

    #[test]
    fn p2sh_wrap_script_pubkey_and_address() {
        let htlc = test_htlc().with_wrap(HtlcWrap::P2sh);
        let spk = htlc.script_pubkey();
        assert!(spk.is_p2sh());
        assert_eq!(
            &spk.as_bytes()[2..22],
            htlc.witness_script().script_hash().as_byte_array()
        );
        // Same script, different wrap: P2WSH and P2SH outputs differ, the
        // witness script does not.
        assert_eq!(htlc.witness_script(), test_htlc().witness_script());
        assert_ne!(spk, test_htlc().script_pubkey());
        // Regtest P2SH prefix 0xc4 -> base58 "2...", and it parses back.
        let addr = htlc.address(&crate::params::BTC_REGTEST).unwrap();
        assert!(addr.starts_with('2'), "{addr}");
        assert_eq!(
            crate::params::BTC_REGTEST.parse_address(&addr).unwrap(),
            spk
        );
    }

    #[test]
    fn script_sig_items_round_trip_with_minimal_pushes() {
        let items = vec![
            vec![0x30u8; 71],
            vec![0x02u8; 33],
            vec![0x11u8; 32],
            vec![0x01],
            vec![],
            vec![0xaa; 97],
        ];
        let script_sig = script_sig_from_items(&items).unwrap();
        let bytes = script_sig.as_bytes();
        // [0x01] is OP_1 (0x51) and the empty item OP_0 (0x00): minimal pushes.
        let op1_pos = 1 + 71 + 1 + 33 + 1 + 32;
        assert_eq!(bytes[op1_pos], 0x51);
        assert_eq!(bytes[op1_pos + 1], 0x00);
        assert!(script_sig.is_push_only());
        assert_eq!(script_sig_items(&script_sig).unwrap(), items);
    }

    #[test]
    fn non_push_script_sig_is_not_parsed() {
        let script = Builder::new()
            .push_slice([0x11u8; 32])
            .push_opcode(OP_CHECKSIG)
            .into_script();
        assert!(script_sig_items(&script).is_none());
    }

    #[test]
    fn preimage_from_legacy_input() {
        let s = [0x11u8; 32];
        let hash_h = sha256::Hash::hash(&s).to_byte_array();
        let items = vec![
            vec![0x30u8; 71],
            vec![0x02u8; 33],
            s.to_vec(),
            vec![1],
            vec![0u8; 90],
        ];
        let input = bitcoin::TxIn {
            script_sig: script_sig_from_items(&items).unwrap(),
            ..Default::default()
        };
        assert_eq!(extract_preimage_from_input(&input, &hash_h), Some(s));
        assert_eq!(spend_items(&input).unwrap(), items);
    }
}
