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
/// be in the shipped registry; the amount is scaled by **that coin's own
/// `decimals`**, not a hardcoded 8 (USDT has 6 — a hardcoded 1e8 would silently
/// mis-scale it by 100x; design docs/design/usdt-tron.md §5.4). Shared by CLIs
/// and daemon APIs so all speak the same amount grammar.
pub fn parse_coin_amount(input: &str) -> Result<(String, u64)> {
    let (coin, amount) = input
        .split_once(':')
        .with_context(|| format!("expected coin:amount, got {input:?}"))?;
    let coin_id = coin.to_ascii_lowercase();
    // A UTXO coin from the registry, else an account coin (a token counts in
    // its own decimals — USDT: 6). Whether a build can *swap* an account coin
    // is decided where the swap is created, not by this grammar.
    let decimals = match crate::registry::get(&coin_id) {
        Some(def) => def.decimals,
        None => crate::account::account_coin(&coin_id)
            .map(|c| c.decimals)
            .with_context(|| format!("unknown coin {coin_id:?} (not in the shipped registry)"))?,
    };
    let base = parse_amount_with_decimals(amount, decimals)?;
    Ok((coin_id, base))
}

/// The pure amount grammar: a decimal string → integer base units at a given
/// `decimals`. No leading sign, at most `decimals` fractional digits, no
/// overflow. Split out from [`parse_coin_amount`] so the scaling is testable
/// independent of the registry (which has no non-8-decimal coin yet).
pub fn parse_amount_with_decimals(amount: &str, decimals: u8) -> Result<u64> {
    anyhow::ensure!(!amount.is_empty(), "empty amount");
    let decimals = decimals as usize;
    let (whole, frac) = match amount.split_once('.') {
        Some((w, f)) => (w, f),
        None => (amount, ""),
    };
    anyhow::ensure!(
        frac.len() <= decimals,
        "more than {decimals} decimal places in {amount:?}"
    );
    let whole: u64 = if whole.is_empty() {
        0
    } else {
        whole.parse().context("bad amount")?
    };
    // Pad the fraction out to `decimals` digits, then parse. A 0-decimal coin
    // allows no fraction (frac.len() <= 0 above) and an empty pad.
    let frac: u64 = if frac.is_empty() {
        0
    } else {
        format!("{frac:0<width$}", width = decimals)
            .parse()
            .context("bad amount")?
    };
    let scale = 10u64
        .checked_pow(decimals as u32)
        .context("decimals too large")?;
    whole
        .checked_mul(scale)
        .and_then(|w| w.checked_add(frac))
        .context("amount overflows u64 base units")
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
        // An account coin scales by the token's own decimals (USDT: 6).
        assert_eq!(
            parse_coin_amount("usdt-tron:1.5").unwrap(),
            ("usdt-tron".to_string(), 1_500_000)
        );
        assert!(parse_coin_amount("wow:1").is_err());
        assert!(parse_coin_amount("btc:0.000000001").is_err());
        assert!(parse_coin_amount("btc").is_err());
        assert!(parse_coin_amount("btc:").is_err());
    }

    #[test]
    fn amount_scales_by_decimals() {
        // 6-decimal coin (USDT): 1e6 base units per whole, not 1e8.
        assert_eq!(parse_amount_with_decimals("1", 6).unwrap(), 1_000_000);
        assert_eq!(parse_amount_with_decimals("1.5", 6).unwrap(), 1_500_000);
        assert_eq!(parse_amount_with_decimals("0.000001", 6).unwrap(), 1);
        // the 6th decimal is the smallest unit; a 7th is rejected
        assert!(parse_amount_with_decimals("0.0000001", 6).is_err());
        // 8-decimal parity with the Bitcoin-family path
        assert_eq!(parse_amount_with_decimals("50.0", 8).unwrap(), 50_0000_0000);
        assert_eq!(parse_amount_with_decimals("0.00000001", 8).unwrap(), 1);
        // 0-decimal coin: whole units only, no fraction
        assert_eq!(parse_amount_with_decimals("42", 0).unwrap(), 42);
        assert!(parse_amount_with_decimals("1.0", 0).is_err());
        // empty and overflow
        assert!(parse_amount_with_decimals("", 6).is_err());
        assert!(parse_amount_with_decimals("99999999999999", 8).is_err());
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
