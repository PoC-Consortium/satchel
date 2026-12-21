//! Feature-gated bridge from the engine to the account-chain `SwapLeg`.
//!
//! Compiled only under `--features account-coins`. It builds the concrete
//! family adapter (`account_leg::TvmLeg`) for a coin from the built-in account
//! catalog (`pact_coins::account`) + the node endpoints the engine already
//! holds in `Engine.coins`. This is P2 increment 2: the engine can *construct*
//! the adapter from its own config. The signing key (increment 3) and the
//! `tick_one_inner` dispatch (increment 4) come later; see
//! `docs/design/usdt-tron-p2-wiring.md`.

use account_leg::{LegTerms, Party, TvmLeg};
use anyhow::{bail, ensure, Context, Result};
use pact_coins::account::{self, AccountCoin, AccountFamily};
use pact_coins::params::Network;

/// The TVM/TRON key-derivation coin type, network-aware — mirrors
/// [`crate::keys::btcx_coin_type`]'s convention: mainnet keeps the registered
/// SLIP-44 asset coin type (`195` for USDT-TRON), testnet/regtest fall back to
/// the shared `1'`. Keeps the account leg's key derivation consistent with the
/// UTXO wallet/swap keys on every network.
fn tvm_coin_type(coin: &AccountCoin, network: Network) -> u32 {
    match network {
        Network::Mainnet => coin.bip32_coin_type,
        Network::Testnet | Network::Regtest => crate::keys::COIN_TESTNET,
    }
}

/// Build the account `SwapLeg` for `coin_id` on `network`, using the catalog's
/// contract addresses and the given node endpoints (the comma-split
/// `Engine.coins[coin_id]` list). Read-capable immediately; the write verbs need
/// a signing key attached by the caller (increment 3).
pub fn build_tvm_leg(coin_id: &str, network: Network, endpoints: Vec<String>) -> Result<TvmLeg> {
    let coin = account::account_coin(coin_id)
        .with_context(|| format!("{coin_id:?} is not a known account coin"))?;
    let p = coin
        .params(network)
        .with_context(|| format!("account coin {coin_id:?} is not configured on {network:?}"))?;
    ensure!(
        coin.family == AccountFamily::Tvm,
        "only the TVM/TRON account family is wired today (coin {coin_id:?} is {:?})",
        coin.family
    );
    TvmLeg::from_base58(coin_id.to_string(), endpoints, &p.token_contract, &p.htlc_contract)
        .map_err(|e| anyhow::anyhow!(e.to_string()))
}

/// Build the account leg WITH its signing key for a v1 swap (P2 increment 3).
///
/// The key is derived from the Pact seed at the v1 **anchored** path (anchor =
/// the swap's hashlock `H`) — the same scheme the engine uses for UTXO v1
/// participant keys ([`crate::keys::PactSeed::swap_secret_key_anchored`]), so it
/// is machine-portable (no per-machine counter) and the TRON account identity
/// matches the swap's participant key. TRON uses secp256k1, so the derived
/// `SecretKey`'s 32 bytes are the TRON key directly.
pub fn build_tvm_leg_v1(
    seed: &crate::keys::PactSeed,
    coin_id: &str,
    network: Network,
    endpoints: Vec<String>,
    hashlock: &[u8; 32],
) -> Result<TvmLeg> {
    let coin = account::account_coin(coin_id)
        .with_context(|| format!("{coin_id:?} is not a known account coin"))?;
    let ct = tvm_coin_type(coin, network);
    let sk = seed
        .swap_secret_key_anchored(ct, hashlock)
        .context("deriving the TRON account key from the seed")?;
    let leg = build_tvm_leg(coin_id, network, endpoints)?;
    Ok(leg.with_key(sk.secret_bytes()))
}

// =============================================================================
// Record -> LegTerms bridge (P2 increment 4, the heart of the integration).
//
// A SwapRecord is largely coin-agnostic (hash_h, amounts, t1/t2, and the four
// secp256k1 participant pubkeys). An account leg's parties are TRON addresses
// derived from those SAME pubkeys. These functions project one leg of a record
// into the chain-neutral `LegTerms` the account `SwapLeg` consumes.
//
// v1 role/timelock convention (spec/protocol.md §6): Alice funds leg A (refund
// timelock T1, Bob claims); Bob funds leg B (refund timelock T2 < T1, Alice
// claims). So on a leg, `refunder` = its funder, `claimant` = its receiver.
// =============================================================================

fn parse_hash32(hex_h: &str) -> Result<[u8; 32]> {
    let v = hex::decode(hex_h).context("hash_h not hex")?;
    ensure!(v.len() == 32, "hash_h must be 32 bytes, got {}", v.len());
    let mut o = [0u8; 32];
    o.copy_from_slice(&v);
    Ok(o)
}

fn party_from_pubkey_hex(pk_hex: &str) -> Result<Party> {
    let bytes = hex::decode(pk_hex).context("participant pubkey not hex")?;
    let a20 = account_leg::tvm::addr20_from_pubkey(&bytes).map_err(|e| anyhow::anyhow!(e.to_string()))?;
    Ok(Party::Account20(a20))
}

/// Build `LegTerms` from explicit parts (keeps the mapping trivially testable).
#[allow(clippy::too_many_arguments)]
pub fn leg_terms_from_parts(
    coin_id: &str,
    hash_h_hex: &str,
    amount: u64,
    locktime: u32,
    refunder_pubkey_hex: &str,
    claimant_pubkey_hex: &str,
) -> Result<LegTerms> {
    Ok(LegTerms {
        coin_id: coin_id.to_string(),
        hashlock: parse_hash32(hash_h_hex)?,
        amount: amount as u128,
        locktime: locktime as u64,
        refunder: party_from_pubkey_hex(refunder_pubkey_hex)?,
        claimant: party_from_pubkey_hex(claimant_pubkey_hex)?,
    })
}

/// Project leg `'a'` or `'b'` of a stored [`crate::store::SwapRecord`] into
/// `LegTerms`. Errors if the leg's counterparty key is not yet known (pre-accept)
/// or the leg is not an account coin.
pub fn account_leg_terms(rec: &crate::store::SwapRecord, leg: char) -> Result<LegTerms> {
    let (coin_id, amount, locktime, refunder_pk, claimant_pk) = match leg {
        'a' => (
            &rec.chain_a.coin_id,
            rec.amount_a,
            rec.t1,
            rec.alice_refund_pubkey_a.clone(),
            rec.bob_redeem_pubkey_a.clone().context("leg A claimant (bob_redeem_pubkey_a) not yet known")?,
        ),
        'b' => (
            &rec.chain_b.coin_id,
            rec.amount_b,
            rec.t2,
            rec.bob_refund_pubkey_b.clone().context("leg B refunder (bob_refund_pubkey_b) not yet known")?,
            rec.alice_redeem_pubkey_b.clone(),
        ),
        _ => bail!("leg must be 'a' or 'b', got {leg:?}"),
    };
    ensure!(
        account::is_account_coin(coin_id),
        "leg {leg} coin {coin_id:?} is not an account coin"
    );
    leg_terms_from_parts(coin_id, &rec.hash_h, amount, locktime, &refunder_pk, &claimant_pk)
}

#[cfg(test)]
mod tests {
    use super::*;
    use account_leg::AccountLeg;

    // Compressed secp256k1 pubkeys for sk=1 and sk=2 (well-known test vectors).
    const PK1: &str = "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
    const PK2: &str = "02c6047f9441ed7d6d3045406e95c07cd85c778e4b8cef3ca7abac09b95c709ee5";
    const H: &str = "78445fd4582c78526f83ecaeee3631ad4cb6dd429b3d0b29b0fa56289ebf5991";

    #[test]
    fn leg_terms_wire_parties_and_locktime() {
        let t = leg_terms_from_parts("usdt-tron", H, 100_000_000, 0x6b28f519, PK1, PK2).unwrap();
        assert_eq!(t.amount, 100_000_000u128);
        assert_eq!(t.locktime, 0x6b28f519u64);
        assert_eq!(hex::encode(t.hashlock), H);
        // refunder derives from PK1, claimant from PK2 — and they differ.
        let (r, c) = (
            match &t.refunder { Party::Account20(a) => *a, _ => panic!() },
            match &t.claimant { Party::Account20(a) => *a, _ => panic!() },
        );
        assert_ne!(r, c);
        // Pin PK1's account (sk=1): the well-known address for private key 1
        // (0x7E5F4552091A69125d5DfCb7b8C2659029395Bdf) — the same 20 bytes TRON
        // uses, confirming the pubkey→account derivation.
        assert_eq!(hex::encode(r), "7e5f4552091a69125d5dfcb7b8c2659029395bdf");
    }

    #[test]
    fn builds_the_nile_tvm_leg_from_catalog() {
        let leg = build_tvm_leg(
            "usdt-tron",
            Network::Testnet,
            vec!["https://nile.trongrid.io".into()],
        )
        .expect("build nile tvm leg");
        assert_eq!(leg.coin_id(), "usdt-tron");
        assert_eq!(leg.family(), "tvm");
    }

    #[test]
    fn mainnet_is_absent_until_deployed_and_audited() {
        assert!(build_tvm_leg("usdt-tron", Network::Mainnet, vec!["x".into()]).is_err());
    }

    #[test]
    fn unknown_coin_is_rejected() {
        assert!(build_tvm_leg("btc", Network::Mainnet, vec!["x".into()]).is_err());
    }

    #[test]
    fn derives_a_deterministic_tron_identity_from_the_seed() {
        // A fixed seed + fixed hashlock must derive the SAME TRON account every
        // time and on every machine (anchored, no counter) — the property the
        // v1 swap relies on. Pin the 20-byte account.
        let seed = crate::keys::PactSeed::from_seed(&[0x42u8; 32]).unwrap();
        let h = [0x11u8; 32];
        let leg = build_tvm_leg_v1(
            &seed,
            "usdt-tron",
            Network::Testnet,
            vec!["https://nile.trongrid.io".into()],
            &h,
        )
        .expect("build signed leg");
        let a1 = leg.funder_addr20().expect("funder");
        // Stable across a re-derivation.
        let leg2 = build_tvm_leg_v1(
            &seed,
            "usdt-tron",
            Network::Testnet,
            vec!["https://nile.trongrid.io".into()],
            &h,
        )
        .unwrap();
        assert_eq!(a1, leg2.funder_addr20().unwrap());
        // A different anchor derives a different account.
        let leg3 = build_tvm_leg_v1(
            &seed,
            "usdt-tron",
            Network::Testnet,
            vec!["https://nile.trongrid.io".into()],
            &[0x22u8; 32],
        )
        .unwrap();
        assert_ne!(a1, leg3.funder_addr20().unwrap());
        // Pin it (a change here means the derivation moved — treat seriously).
        assert_eq!(hex::encode(a1), "7a8d621210c2ee1fc7fa422330fbff80659a4761");
    }
}
