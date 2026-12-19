//! Chain parameters as the swap engine sees them: the generic
//! [`ChainParams`] type and codec (shared wallet stack, `chain-params`), the
//! BTCX values (shared, `params-btcx`), and the values of the other built-in
//! coin, Bitcoin, which are Satchel's own.

use anyhow::{Context, Result};

pub use chain_params::{ChainParams, HeaderFormat, Network};
pub use params_btcx::{BTCX_MAINNET, BTCX_REGTEST, BTCX_TESTNET, COIN_BTCX};

/// BIP-32 coin type of the Bitcoin asset (SLIP-44 0) — asset, not network
/// (spec §4.1).
pub const COIN_BTC: u32 = 0;

pub const BTC_MAINNET: ChainParams = ChainParams {
    coin_id: "btc",
    network: Network::Mainnet,
    header_format: HeaderFormat::Bitcoin,
    magic: [0xf9, 0xbe, 0xb4, 0xd9],
    default_p2p_port: 8333,
    p2pkh_prefix: 0x00,
    p2sh_prefix: 0x05,
    wif_prefix: 0x80,
    bech32_hrp: "bc",
    genesis_hash: "000000000019d6689c085ae165831e934ff763ae46a2a6c172b3f1b60a8ce26f",
    target_spacing_secs: 600,
    min_feerate_sat_kvb: 100,
    bip32_coin_type: COIN_BTC,
    dust_floor_sat: 0,
};

pub const BTC_TESTNET: ChainParams = ChainParams {
    coin_id: "btc",
    network: Network::Testnet,
    header_format: HeaderFormat::Bitcoin,
    magic: [0x0b, 0x11, 0x09, 0x07],
    default_p2p_port: 18333,
    p2pkh_prefix: 0x6f,
    p2sh_prefix: 0xc4,
    wif_prefix: 0xef,
    bech32_hrp: "tb",
    genesis_hash: "000000000933ea01ad0ee984209779baaec3ced90fa3f408719526f8d77f4943",
    target_spacing_secs: 600,
    min_feerate_sat_kvb: 100,
    bip32_coin_type: COIN_BTC,
    dust_floor_sat: 0,
};

pub const BTC_REGTEST: ChainParams = ChainParams {
    coin_id: "btc",
    network: Network::Regtest,
    header_format: HeaderFormat::Bitcoin,
    magic: [0xfa, 0xbf, 0xb5, 0xda],
    default_p2p_port: 18444,
    p2pkh_prefix: 0x6f,
    p2sh_prefix: 0xc4,
    wif_prefix: 0xef,
    bech32_hrp: "bcrt",
    genesis_hash: "0f9188f13cb7b2c71f2a335e3a4fc328bf5beb436012afca590b1a11466e2206",
    target_spacing_secs: 600,
    min_feerate_sat_kvb: 100,
    bip32_coin_type: COIN_BTC,
    dust_floor_sat: 0,
};

/// Parse "btcx:50.0" / "btc:0.001" into (coin_id, base units). The coin must
/// be in the shipped registry. Shared by CLIs and daemon APIs so all speak
/// the same amount grammar.
pub fn parse_coin_amount(input: &str) -> Result<(String, u64)> {
    let (coin, amount) = input
        .split_once(':')
        .with_context(|| format!("expected coin:amount, got {input:?}"))?;
    let coin_id = coin.to_ascii_lowercase();
    anyhow::ensure!(
        crate::registry::get(&coin_id).is_some(),
        "unknown coin {coin_id:?} (not in the shipped registry)"
    );
    let (whole, frac) = match amount.split_once('.') {
        Some((w, f)) => (w, f),
        None => (amount, ""),
    };
    anyhow::ensure!(!amount.is_empty(), "empty amount");
    anyhow::ensure!(frac.len() <= 8, "more than 8 decimal places in {amount:?}");
    let whole: u64 = if whole.is_empty() {
        0
    } else {
        whole.parse().context("bad amount")?
    };
    let frac: u64 = if frac.is_empty() {
        0
    } else {
        format!("{frac:0<8}").parse().context("bad amount")?
    };
    Ok((coin_id, whole * 100_000_000 + frac))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coin_amount_parsing() {
        assert_eq!(
            parse_coin_amount("btcx:50.0").unwrap(),
            ("btcx".to_string(), 50_0000_0000)
        );
        assert_eq!(
            parse_coin_amount("btc:0.001").unwrap(),
            ("btc".to_string(), 10_0000)
        );
        assert_eq!(
            parse_coin_amount("btc:1").unwrap(),
            ("btc".to_string(), 1_0000_0000)
        );
        assert_eq!(
            parse_coin_amount("btcx:0.00000001").unwrap(),
            ("btcx".to_string(), 1)
        );
        // Case is normalized to the lowercase registry id.
        assert_eq!(
            parse_coin_amount("BTC:1").unwrap(),
            ("btc".to_string(), 1_0000_0000)
        );
        assert!(parse_coin_amount("doge:1").is_err());
        assert!(parse_coin_amount("btc:0.000000001").is_err());
        assert!(parse_coin_amount("btc").is_err());
        assert!(parse_coin_amount("btc:").is_err());
    }

    /// Raw genesis header captured from the regtest node
    /// (`getblockheader <hash> false`).
    const BTC_REGTEST_GENESIS_HDR: &str = "0100000000000000000000000000000000000000000000000000000000000000000000003ba3edfd7a7b12b27ac72c3e67768f617fc81bc3888a51323a9fb8aa4b1e5e4adae5494dffff7f2002000000";

    #[test]
    fn btc_regtest_genesis_header_hashes_to_the_declared_genesis() {
        let raw = hex::decode(BTC_REGTEST_GENESIS_HDR).unwrap();
        assert_eq!(
            BTC_REGTEST.header_hash(&raw).unwrap(),
            BTC_REGTEST.genesis_hash
        );
    }
}
