//! Coin packs — the engine's reader for `coins/<id>/coin.toml`.
//!
//! A coin pack is one folder per coin holding a `coin.toml` (and an icon).
//! The packs listed in `coins/index.toml` are embedded into every build (see
//! the `coin-packs` crate), so a new Bitcoin-Core-compatible chain becomes
//! tradable by adding a folder. A user can also drop a pack folder into the
//! app's `coins/` directory; such a coin is loaded as *unofficial*.
//!
//! This module owns the file *schema* and parsing/validation into an owned
//! [`BuiltCoin`]; `registry` does the `'static` leak and the merge.
//!
//! Only the chain facts are read here (what the engine needs to verify
//! genesis, build/parse addresses, and derive keys). Each per-network table
//! may also carry a `connection` sub-table (RPC host/port/auth/datadir and
//! Electrum defaults) — that is the app's concern and is ignored here (serde
//! drops unknown keys).
//!
//! Trust model: a shipped pack is trusted like code. A user pack is trusted
//! by whoever dropped it. Either way the engine validates each coin's genesis
//! against the live backend before any funds move, and a user pack can never
//! take a shipped coin's id.

use anyhow::{ensure, Context, Result};
use serde::Deserialize;

use crate::params::{HeaderFormat, Network};
use crate::registry::{Capabilities, SwapPolicy};

/// The `coin.toml` document of one pack.
#[derive(Debug, Deserialize)]
pub struct CoinEntry {
    /// Pack format version (currently 1).
    pub pack_version: u32,
    pub coin_id: String,
    pub display_name: String,
    pub symbol: String,
    pub decimals: u8,
    pub bip32_coin_type: u32,
    pub target_spacing_secs: u32,
    /// Icon file (relative to the pack folder) — read by the app, ignored here.
    #[serde(default)]
    pub icon: Option<String>,
    pub capabilities: CapsEntry,
    #[serde(default)]
    pub mainnet: Option<NetEntry>,
    #[serde(default)]
    pub testnet: Option<NetEntry>,
    #[serde(default)]
    pub regtest: Option<NetEntry>,
}

#[derive(Debug, Deserialize)]
pub struct CapsEntry {
    pub cltv: bool,
    pub segwit_v0: bool,
    pub taproot: bool,
}

/// One `[<network>]` table. The `connection` sub-table (the app's connection
/// defaults) is intentionally absent here — serde ignores it.
#[derive(Debug, Deserialize)]
pub struct NetEntry {
    /// Minimum feerate (sat/vB) this coin's node accepts for a wallet spend on
    /// this network. Litecoin's wallet `-mintxfee` is ~10 and is exposed by no
    /// RPC, so a spend below it is rejected (-6 "lower than the minimum fee rate
    /// setting"). Optional, per-network, HUMAN sat/vB (fractions allowed:
    /// 0.1); defaults to 0.1 (Core v30's relay floor).
    #[serde(default)]
    pub min_feerate_sat_vb: Option<f64>,
    /// Flat dust floor in base units, on top of the per-script dust rule
    /// (see `ChainParams::dust_floor_sat`). Optional; default 0 = the
    /// per-script rule only. Dogecoin-family nodes: 1_000_000 (0.01 coin).
    #[serde(default)]
    pub dust_floor_sat: Option<u64>,
    /// Swap policy: how far (seconds) a time-locked spend can confirm BEFORE
    /// its locktime on this chain. 0 (the default) for chains that enforce
    /// BIP113 (locktime vs. median time past). A chain that never activated
    /// BIP113 checks locktimes against the block timestamp, which a miner may
    /// set up to 2 h ahead: 7200.
    #[serde(default)]
    pub locktime_skew_secs: Option<u64>,
    /// Swap policy: default confirmation depth for this chain. Optional;
    /// absent = the engine's generic rule by block spacing.
    #[serde(default)]
    pub default_confirmations: Option<u32>,
    pub consensus: ConsensusEntry,
}

/// `[<network>].consensus` — the chain facts.
#[derive(Debug, Deserialize)]
pub struct ConsensusEntry {
    /// Genesis block hash, 32-byte hex in display (big-endian) order.
    /// Verified against the backend (`getblockhash 0`) before funds move.
    pub genesis_hash: String,
    /// bech32 HRP of the chain's SegWit addresses. Required for a chain with
    /// `segwit_v0` or `taproot`; omitted (or empty) for a chain without
    /// SegWit addresses, which is then base58-only and needs
    /// `p2pkh_prefix`/`p2sh_prefix`.
    #[serde(default)]
    pub bech32_hrp: String,

    /// `"bitcoin"` (80-byte header) | `"pocx"` (286-byte header) | `"auxpow"`
    /// (80-byte base plus a variable merged-mining proof, Dogecoin family).
    /// **Optional** — only consulted when a coin is reached over an
    /// Electrum/light backend; a Core-RPC coin ignores it. Defaults to
    /// `"bitcoin"`. Any other layout needs a code change.
    #[serde(default)]
    pub header_format: Option<String>,
    /// P2P network magic as 4-byte hex, e.g. `"f9beb4d9"`. Optional/unused at
    /// runtime today (kept for future P2P/light use).
    #[serde(default)]
    pub magic: String,
    #[serde(default)]
    pub default_p2p_port: u16,
    #[serde(default)]
    pub p2pkh_prefix: u8,
    #[serde(default)]
    pub p2sh_prefix: u8,
    #[serde(default)]
    pub wif_prefix: u8,
}

/// A validated, owned coin definition. `registry` leaks these into `'static`
/// [`ChainDef`](crate::registry::ChainDef)s.
#[derive(Debug, Clone)]
pub struct BuiltCoin {
    pub id: String,
    pub display_name: String,
    pub symbol: String,
    pub decimals: u8,
    pub bip32_coin_type: u32,
    pub target_spacing_secs: u32,
    pub capabilities: Capabilities,
    pub mainnet: Option<BuiltParams>,
    pub testnet: Option<BuiltParams>,
    pub regtest: Option<BuiltParams>,
}

/// Validated, owned per-(coin, network) params (mirror of
/// [`ChainParams`](crate::params::ChainParams) with owned strings).
#[derive(Debug, Clone)]
pub struct BuiltParams {
    pub coin_id: String,
    pub network: Network,
    pub header_format: HeaderFormat,
    pub magic: [u8; 4],
    pub default_p2p_port: u16,
    pub p2pkh_prefix: u8,
    pub p2sh_prefix: u8,
    pub wif_prefix: u8,
    pub bech32_hrp: String,
    pub genesis_hash: String,
    pub target_spacing_secs: u32,
    pub min_feerate_sat_kvb: u64,
    pub dust_floor_sat: u64,
    pub policy: SwapPolicy,
}

/// The pack format this engine reads.
pub const PACK_VERSION: u32 = 1;

/// Parse + validate one `coin.toml` document into an owned [`BuiltCoin`].
/// Validates: pack version, lowercase coin id, ≥1 network defined, known
/// header format, 4-byte magic, 32-byte genesis hash, parseable HRP.
pub fn parse_pack(toml_str: &str) -> Result<BuiltCoin> {
    let c: CoinEntry = toml::from_str(toml_str).context("parsing coin.toml")?;
    ensure!(
        c.pack_version == PACK_VERSION,
        "coin pack {:?} has pack_version {}, this engine reads version {PACK_VERSION}",
        c.coin_id,
        c.pack_version
    );
    let id = c.coin_id.clone();
    ensure!(!id.is_empty(), "coin_id must not be empty");
    ensure!(
        id.chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit()),
        "coin_id {id:?} must be lowercase ascii letters/digits"
    );
    let capabilities = Capabilities {
        cltv: c.capabilities.cltv,
        segwit_v0: c.capabilities.segwit_v0,
        taproot: c.capabilities.taproot,
    };
    let net = |network, entry: &Option<NetEntry>| {
        build_params(
            &id,
            network,
            entry.as_ref(),
            c.target_spacing_secs,
            capabilities,
        )
    };
    let mainnet = net(Network::Mainnet, &c.mainnet)?;
    let testnet = net(Network::Testnet, &c.testnet)?;
    let regtest = net(Network::Regtest, &c.regtest)?;
    ensure!(
        mainnet.is_some() || testnet.is_some() || regtest.is_some(),
        "coin {id:?} defines no networks (need at least one of [mainnet], [testnet], [regtest])"
    );
    Ok(BuiltCoin {
        id,
        display_name: c.display_name.clone(),
        symbol: c.symbol.clone(),
        decimals: c.decimals,
        bip32_coin_type: c.bip32_coin_type,
        target_spacing_secs: c.target_spacing_secs,
        capabilities,
        mainnet,
        testnet,
        regtest,
    })
}

fn build_params(
    coin_id: &str,
    network: Network,
    entry: Option<&NetEntry>,
    target_spacing_secs: u32,
    capabilities: Capabilities,
) -> Result<Option<BuiltParams>> {
    let Some(entry) = entry else { return Ok(None) };
    // Per-network fee floor; absent → Core v30's 0.1 sat/vB. Human sat/vB
    // (f64, edge-only) → internal integer sat/kvB.
    let min_feerate_sat_kvb =
        ((entry.min_feerate_sat_vb.unwrap_or(0.1) * 1000.0).round() as u64).max(1);
    let c = &entry.consensus;
    // header_format is optional (Core-RPC coins never use it); default Bitcoin.
    let header_format = match &c.header_format {
        Some(s) => {
            HeaderFormat::from_token(s).with_context(|| format!("coin {coin_id:?} {network:?}"))?
        }
        None => HeaderFormat::Bitcoin,
    };

    // magic is optional/unused at runtime today; absent → zeroed.
    let magic: [u8; 4] = if c.magic.trim().is_empty() {
        [0; 4]
    } else {
        let bytes = hex::decode(c.magic.trim())
            .with_context(|| format!("coin {coin_id:?} {network:?}: magic must be hex"))?;
        ensure!(
            bytes.len() == 4,
            "coin {coin_id:?} {network:?}: magic must be 4 bytes (8 hex chars), got {}",
            bytes.len()
        );
        bytes.try_into().expect("length checked")
    };

    let genesis_hash = c.genesis_hash.trim().to_ascii_lowercase();
    ensure!(
        genesis_hash.len() == 64 && hex::decode(&genesis_hash).is_ok(),
        "coin {coin_id:?} {network:?}: genesis_hash must be 32-byte hex (64 chars)"
    );

    // An empty HRP marks a chain without SegWit addresses (base58 only, see
    // `ChainParams::parse_address`). A chain that claims SegWit or Taproot
    // must have one.
    let hrp = c.bech32_hrp.trim().to_string();
    if hrp.is_empty() {
        ensure!(
            !capabilities.segwit_v0 && !capabilities.taproot,
            "coin {coin_id:?} {network:?}: bech32_hrp is required for a chain with segwit_v0 or taproot"
        );
        ensure!(
            c.p2pkh_prefix != c.p2sh_prefix,
            "coin {coin_id:?} {network:?}: a chain without bech32_hrp needs distinct p2pkh_prefix and p2sh_prefix"
        );
    } else {
        bech32::Hrp::parse(&hrp)
            .with_context(|| format!("coin {coin_id:?} {network:?}: invalid bech32_hrp {hrp:?}"))?;
    }
    // Sanity bound: a skew beyond a day is a typo, and would silently eat
    // every swap's timelock budget.
    let locktime_skew_secs = entry.locktime_skew_secs.unwrap_or(0);
    ensure!(
        locktime_skew_secs <= 86_400,
        "coin {coin_id:?} {network:?}: locktime_skew_secs {locktime_skew_secs} exceeds one day"
    );

    Ok(Some(BuiltParams {
        coin_id: coin_id.to_string(),
        network,
        header_format,
        magic,
        default_p2p_port: c.default_p2p_port,
        p2pkh_prefix: c.p2pkh_prefix,
        p2sh_prefix: c.p2sh_prefix,
        wif_prefix: c.wif_prefix,
        bech32_hrp: hrp,
        genesis_hash,
        target_spacing_secs,
        min_feerate_sat_kvb,
        dust_floor_sat: entry.dust_floor_sat.unwrap_or(0),
        policy: SwapPolicy {
            locktime_skew_secs,
            default_confirmations: entry.default_confirmations.filter(|n| *n > 0),
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOGE: &str = r#"
pack_version = 1
coin_id = "doge"
display_name = "Dogecoin"
symbol = "DOGE"
decimals = 8
bip32_coin_type = 3
target_spacing_secs = 60
icon = "icon.svg"
capabilities = { cltv = true, segwit_v0 = true, taproot = false }
[regtest]
consensus = { header_format = "bitcoin", magic = "fabfb5da", default_p2p_port = 18444, p2pkh_prefix = 111, p2sh_prefix = 196, wif_prefix = 239, bech32_hrp = "dcrt", genesis_hash = "0f9188f13cb7b2c71f2a335e3a4fc328bf5beb436012afca590b1a11466e2206" }
connection = { rpc_host = "127.0.0.1", rpc_port = 18332 }
"#;

    #[test]
    fn parses_a_new_coin() {
        let c = parse_pack(DOGE).unwrap();
        assert_eq!(c.id, "doge");
        assert_eq!(c.bip32_coin_type, 3);
        assert!(!c.capabilities.taproot);
        assert!(c.mainnet.is_none() && c.testnet.is_none());
        let rt = c.regtest.as_ref().unwrap();
        assert_eq!(rt.magic, [0xfa, 0xbf, 0xb5, 0xda]);
        assert_eq!(rt.header_format, HeaderFormat::Bitcoin);
        assert_eq!(rt.bech32_hrp, "dcrt");
    }

    // A Core-RPC coin needs only genesis_hash + bech32_hrp; header_format,
    // magic and the legacy prefixes are optional (unused without Electrum).
    #[test]
    fn minimal_consensus_parses() {
        let toml = r#"
pack_version = 1
coin_id = "min"
display_name = "Minimal"
symbol = "MIN"
decimals = 8
bip32_coin_type = 9
target_spacing_secs = 600
capabilities = { cltv = true, segwit_v0 = true, taproot = false }
[regtest]
consensus = { genesis_hash = "0f9188f13cb7b2c71f2a335e3a4fc328bf5beb436012afca590b1a11466e2206", bech32_hrp = "mcrt" }
"#;
        let coin = parse_pack(toml).unwrap();
        let rt = coin.regtest.as_ref().unwrap();
        assert_eq!(rt.header_format, HeaderFormat::Bitcoin); // defaulted
        assert_eq!(rt.magic, [0, 0, 0, 0]); // unused, zeroed
        assert_eq!(rt.bech32_hrp, "mcrt");
    }

    #[test]
    fn rejects_bad_inputs() {
        let bad_header = DOGE.replace("header_format = \"bitcoin\"", "header_format = \"scrypt\"");
        assert!(parse_pack(&bad_header).is_err());

        let bad_magic = DOGE.replace("magic = \"fabfb5da\"", "magic = \"fabf\"");
        assert!(parse_pack(&bad_magic).is_err());

        let bad_genesis = DOGE.replace(
            "genesis_hash = \"0f9188f13cb7b2c71f2a335e3a4fc328bf5beb436012afca590b1a11466e2206\"",
            "genesis_hash = \"deadbeef\"",
        );
        assert!(parse_pack(&bad_genesis).is_err());

        let upper = DOGE.replace("coin_id = \"doge\"", "coin_id = \"Doge\"");
        assert!(parse_pack(&upper).is_err(), "ids are lowercase");

        let future = DOGE.replace("pack_version = 1", "pack_version = 2");
        assert!(
            parse_pack(&future).is_err(),
            "unknown pack version rejected"
        );

        let unversioned = DOGE.replace("pack_version = 1\n", "");
        assert!(
            parse_pack(&unversioned).is_err(),
            "pack_version is required"
        );

        let no_net = "pack_version=1\ncoin_id=\"x\"\ndisplay_name=\"X\"\nsymbol=\"X\"\ndecimals=8\nbip32_coin_type=1\ntarget_spacing_secs=60\ncapabilities={cltv=true,segwit_v0=true,taproot=false}\n";
        assert!(parse_pack(no_net).is_err(), "no networks rejected");
    }

    const LEGACY: &str = r#"
pack_version = 1
coin_id = "old"
display_name = "Oldcoin"
symbol = "OLD"
decimals = 8
bip32_coin_type = 3
target_spacing_secs = 60
capabilities = { cltv = true, segwit_v0 = false, taproot = false }
[regtest]
dust_floor_sat = 1000000
locktime_skew_secs = 7200
default_confirmations = 40
consensus = { p2pkh_prefix = 111, p2sh_prefix = 196, genesis_hash = "0f9188f13cb7b2c71f2a335e3a4fc328bf5beb436012afca590b1a11466e2206" }
"#;

    #[test]
    fn chain_without_segwit_needs_no_hrp_and_carries_swap_policy() {
        let coin = parse_pack(LEGACY).unwrap();
        let rt = coin.regtest.as_ref().unwrap();
        assert!(rt.bech32_hrp.is_empty());
        assert_eq!(rt.dust_floor_sat, 1_000_000);
        let auxpow = LEGACY.replace("consensus = {", "consensus = { header_format = \"auxpow\",");
        let rt = parse_pack(&auxpow).unwrap().regtest.unwrap();
        assert_eq!(rt.header_format, HeaderFormat::AuxPow);
        assert_eq!(rt.policy.locktime_skew_secs, 7200);
        assert_eq!(rt.policy.default_confirmations, Some(40));
        // Defaults: BIP113 chain, generic confirmation rule, no dust floor.
        let plain = parse_pack(DOGE).unwrap();
        let rt = plain.regtest.as_ref().unwrap();
        assert_eq!(rt.dust_floor_sat, 0);
        assert_eq!(rt.policy, SwapPolicy::default());

        // A SegWit chain must name its HRP.
        let segwit = LEGACY.replace("segwit_v0 = false", "segwit_v0 = true");
        assert!(parse_pack(&segwit).is_err());
        // Without an HRP the two base58 prefixes must tell address kinds apart.
        let same = LEGACY.replace("p2sh_prefix = 196", "p2sh_prefix = 111");
        assert!(parse_pack(&same).is_err());
        let skew = LEGACY.replace("locktime_skew_secs = 7200", "locktime_skew_secs = 90000");
        assert!(parse_pack(&skew).is_err());
    }

    /// Every shipped pack parses with this engine's reader.
    /// The Dogecoin-family packs in the repo (not shipped until validated):
    /// values checked against the upstream node sources.
    #[test]
    fn doge_family_packs_parse() {
        for (toml, id, coin_type, mainnet_p2pkh) in [
            (include_str!("../../../coins/doge/coin.toml"), "doge", 3, 30),
            (
                include_str!("../../../coins/pep/coin.toml"),
                "pep",
                3434,
                56,
            ),
        ] {
            let built = parse_pack(toml).unwrap_or_else(|e| panic!("{id}: {e:#}"));
            assert_eq!(built.id, id);
            assert_eq!(built.bip32_coin_type, coin_type);
            let caps = built.capabilities;
            assert!(caps.cltv && !caps.segwit_v0 && !caps.taproot);
            for params in [&built.mainnet, &built.testnet, &built.regtest] {
                let params = params.as_ref().unwrap();
                assert_eq!(params.header_format, HeaderFormat::AuxPow);
                assert!(params.bech32_hrp.is_empty());
                assert_eq!(params.dust_floor_sat, 1_000_000);
                assert_eq!(params.min_feerate_sat_kvb, 1_000_000);
                assert_eq!(params.policy.locktime_skew_secs, 7200);
            }
            let mainnet = built.mainnet.as_ref().unwrap();
            assert_eq!(mainnet.p2pkh_prefix, mainnet_p2pkh);
            assert_eq!(mainnet.p2sh_prefix, 22);
            assert_eq!(mainnet.policy.default_confirmations, Some(20));
        }
    }

    #[test]
    fn shipped_packs_parse() {
        for pack in coin_packs::SHIPPED {
            let coin = parse_pack(pack.toml).unwrap_or_else(|e| panic!("{}: {e:#}", pack.id));
            assert_eq!(coin.id, pack.id);
        }
    }
}
