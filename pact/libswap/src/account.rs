//! Feature-gated bridge from the engine to the account-chain `SwapLeg`.
//!
//! Compiled only under `--features account-coins`. It builds the concrete
//! family adapter (`account_leg::TvmLeg`) for a coin from the built-in account
//! catalog (`pact_coins::account`) + the node endpoints the engine already
//! holds in `Engine.coins`. This is P2 increment 2: the engine can *construct*
//! the adapter from its own config. The signing key (increment 3) and the
//! `tick_one_inner` dispatch (increment 4) come later; see
//! `docs/design/usdt-tron-p2-wiring.md`.

use account_leg::TvmLeg;
use anyhow::{ensure, Context, Result};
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

#[cfg(test)]
mod tests {
    use super::*;
    use account_leg::AccountLeg;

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
