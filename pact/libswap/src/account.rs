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
use pact_coins::account::{self, AccountFamily};
use pact_coins::params::Network;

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
}
