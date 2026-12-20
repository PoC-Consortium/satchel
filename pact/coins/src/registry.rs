//! The trusted chain registry — chains are data, not a hardcoded enum.
//!
//! A [`ChainDef`] is the shipped, trusted definition of one coin: its stable
//! string `id` (which drives RPC routing, the wire `asset` field, and the
//! BIP32 coin-type), its per-network [`ChainParams`], and its capability
//! flags.
//!
//! The per-network [`ChainParams`] of BTCX come from the shared `params-btcx`
//! crate; everything else here — the other coins, the capability flags, the
//! registry itself — is Satchel's.
//!
//! The registry holds the **shipped** coins — the coin packs embedded in
//! every build (`coins/index.toml`, via the `coin-packs` crate) — plus any
//! **unofficial** coins a user dropped as pack folders (see
//! [`pack`](crate::pack)): the daemon calls [`init_from_dir`] at startup,
//! which leaks the parsed defs into `'static` and appends them. A user pack
//! whose id collides with a shipped coin is rejected, so a dropped folder can
//! never redirect `btc`/`btcx`/….
//!
//! Two shipped coins, BTCX and BTC, are also defined in code ([`BTCX`],
//! [`BTC`]) because the engine and its tests name them; the tests below hold
//! their packs to the same values.

use anyhow::{anyhow, Context, Result};
use serde::Serialize;
use std::path::Path;
use std::sync::OnceLock;

use crate::pack::{self, BuiltCoin, BuiltParams};
use crate::params::{
    ChainParams, Network, BTCX_MAINNET, BTCX_REGTEST, BTCX_TESTNET, BTC_MAINNET, BTC_REGTEST,
    BTC_TESTNET, COIN_BTC, COIN_BTCX,
};

pub use params_btcx::btcx_coin_type;

/// Consensus features a chain supports, consumed by the pair resolver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Capabilities {
    /// OP_CHECKLOCKTIMEVERIFY (BIP65) — the classic HTLC refund branch.
    pub cltv: bool,
    /// SegWit v0 (P2WSH) — the HTLC output type in pact-htlc-v1.
    pub segwit_v0: bool,
    /// Taproot (BIP341) — required by the v2 adaptor/MuSig2 path.
    pub taproot: bool,
}

/// A shipped, trusted chain definition (≈ the `params` consts, but as
/// data the engine and UI can enumerate).
pub struct ChainDef {
    /// Stable string id: drives RPC routing, the wire `asset` field, and the
    /// BIP32 coin-type. Lowercase.
    pub id: &'static str,
    pub display_name: &'static str,
    pub symbol: &'static str,
    pub decimals: u8,
    /// BIP32 coin-type for `coin(c)` (spec §4.1); SLIP-44 where it exists.
    pub bip32_coin_type: u32,
    /// Coin-level target block spacing (mirrors each network's `ChainParams`).
    pub target_spacing_secs: u32,
    pub capabilities: Capabilities,
    /// `true` for a coin shipped with the build; `false` for one loaded from
    /// a pack the user dropped in (the user vouches for its definition).
    pub official: bool,
    // Per-network params. `None` means the coin is not defined on that network
    // (a file coin may ship e.g. regtest only). Built-ins define all three.
    mainnet: Option<&'static ChainParams>,
    testnet: Option<&'static ChainParams>,
    regtest: Option<&'static ChainParams>,
    /// Per-network swap policy, indexed like the params above
    /// (mainnet, testnet, regtest).
    policy: [SwapPolicy; 3],
}

/// Per-(coin, network) swap policy: facts the swap engine needs about a
/// chain that a wallet does not. Lives here, with the coin definitions — the
/// shared wallet stack knows nothing about swaps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SwapPolicy {
    /// How far (seconds) a time-locked spend can confirm BEFORE its locktime.
    /// 0 on chains that enforce BIP113 (locktime vs. median time past). A
    /// chain without BIP113 compares against the block timestamp, which a
    /// miner may set up to 2 h ahead; the engine widens its timelock margins
    /// by this much.
    pub locktime_skew_secs: u64,
    /// Default confirmation depth; `None` = the engine's generic rule by
    /// block spacing.
    pub default_confirmations: Option<u32>,
}

fn network_index(network: Network) -> usize {
    match network {
        Network::Mainnet => 0,
        Network::Testnet => 1,
        Network::Regtest => 2,
    }
}

/// Coins that were traded before offers carried a coin fingerprint. A peer
/// on an older release sends none; for these ids — whose definitions every
/// release has shipped identically — a missing fingerprint is accepted. Every
/// other coin MUST come with one. Never add to this list.
pub const PRE_FINGERPRINT_COINS: &[&str] = &["btcx", "btc", "ltc"];

impl ChainDef {
    /// The fingerprint of this coin's definition on `network`: a digest of
    /// exactly the facts two parties must agree on for a swap to be safe —
    /// which chain it is (genesis), how amounts are counted (decimals), which
    /// script forms the chain supports (capabilities → swap protocol and HTLC
    /// wrap), and its lock-time skew (timelock margins). Local policy
    /// (fees, dust, confirmation depth, addresses, servers) is not part of
    /// it. `None` if the coin is not defined on `network`.
    ///
    /// Offers and swap inits carry it, so two clients whose coin packs
    /// disagree refuse each other before any funds move.
    pub fn fingerprint(&self, network: Network) -> Option<String> {
        use bitcoin::hashes::{sha256, Hash};
        let params = self.params(network)?;
        let caps = self.capabilities;
        let preimage = format!(
            "pact-coin-fingerprint-v1|{}|{}|{}|decimals={}|cltv={}|segwit_v0={}|taproot={}|locktime_skew_secs={}",
            self.id,
            match network {
                Network::Mainnet => "mainnet",
                Network::Testnet => "testnet",
                Network::Regtest => "regtest",
            },
            params.genesis_hash,
            self.decimals,
            caps.cltv,
            caps.segwit_v0,
            caps.taproot,
            self.swap_policy(network).locktime_skew_secs,
        );
        let digest = sha256::Hash::hash(preimage.as_bytes());
        Some(hex::encode(&digest.as_byte_array()[..16]))
    }

    /// This coin's swap policy on `network`.
    pub fn swap_policy(&self, network: Network) -> SwapPolicy {
        self.policy[network_index(network)]
    }

    /// Resolved per-network params for this coin, if it is defined on `network`.
    pub fn params(&self, network: Network) -> Option<&'static ChainParams> {
        match network {
            Network::Mainnet => self.mainnet,
            Network::Testnet => self.testnet,
            Network::Regtest => self.regtest,
        }
    }
}

pub const BTCX: ChainDef = ChainDef {
    id: "btcx",
    display_name: "Bitcoin PoCX",
    symbol: "BTCX",
    decimals: 8,
    bip32_coin_type: COIN_BTCX,
    target_spacing_secs: 120,
    // Bitcoin PoCX activated Taproot at genesis (ALWAYS_ACTIVE); CLTV +
    // segwit v0 are standard.
    capabilities: Capabilities {
        cltv: true,
        segwit_v0: true,
        taproot: true,
    },
    official: true,
    mainnet: Some(&BTCX_MAINNET),
    testnet: Some(&BTCX_TESTNET),
    regtest: Some(&BTCX_REGTEST),
    policy: [SwapPolicy {
        locktime_skew_secs: 0,
        default_confirmations: None,
    }; 3],
};

pub const BTC: ChainDef = ChainDef {
    id: "btc",
    display_name: "Bitcoin",
    symbol: "BTC",
    decimals: 8,
    bip32_coin_type: COIN_BTC,
    target_spacing_secs: 600,
    capabilities: Capabilities {
        cltv: true,
        segwit_v0: true,
        taproot: true,
    },
    official: true,
    mainnet: Some(&BTC_MAINNET),
    testnet: Some(&BTC_TESTNET),
    regtest: Some(&BTC_REGTEST),
    policy: [SwapPolicy {
        locktime_skew_secs: 0,
        default_confirmations: None,
    }; 3],
};

/// The shipped coins, in `coins/index.toml` order. BTCX and BTC resolve to
/// the in-code definitions; every other shipped pack is parsed once.
fn shipped() -> Vec<&'static ChainDef> {
    static SHIPPED: OnceLock<Vec<&'static ChainDef>> = OnceLock::new();
    SHIPPED
        .get_or_init(|| {
            coin_packs::SHIPPED
                .iter()
                .map(|p| match p.id {
                    "btcx" => &BTCX,
                    "btc" => &BTC,
                    _ => {
                        // A shipped pack is part of the build; one that does
                        // not parse is a build defect (covered by tests).
                        let coin = pack::parse_pack(p.toml)
                            .unwrap_or_else(|e| panic!("shipped coin pack {:?}: {e:#}", p.id));
                        leak_def(coin, true)
                    }
                })
                .collect()
        })
        .clone()
}

/// The active registry: shipped coins plus any unofficial coins loaded by
/// [`init_from_dir`]. Lazily initialized to the shipped coins if that was
/// never called (CLIs, harnesses, and library tests run this way).
static REGISTRY: OnceLock<Vec<&'static ChainDef>> = OnceLock::new();

/// All registered coins (shipped + unofficial), in display order.
pub fn all() -> &'static [&'static ChainDef] {
    REGISTRY.get_or_init(shipped).as_slice()
}

/// Leak an owned [`BuiltParams`] into a `'static` [`ChainParams`]. Called once
/// per pack coin/network at startup; the leak is intentional (registry lives
/// for the whole process).
fn leak_params(p: BuiltParams, bip32_coin_type: u32) -> &'static ChainParams {
    Box::leak(Box::new(ChainParams {
        coin_id: Box::leak(p.coin_id.into_boxed_str()),
        network: p.network,
        header_format: p.header_format,
        magic: p.magic,
        default_p2p_port: p.default_p2p_port,
        p2pkh_prefix: p.p2pkh_prefix,
        p2sh_prefix: p.p2sh_prefix,
        wif_prefix: p.wif_prefix,
        bech32_hrp: Box::leak(p.bech32_hrp.into_boxed_str()),
        genesis_hash: Box::leak(p.genesis_hash.into_boxed_str()),
        target_spacing_secs: p.target_spacing_secs,
        min_feerate_sat_kvb: p.min_feerate_sat_kvb,
        bip32_coin_type,
        dust_floor_sat: p.dust_floor_sat,
    }))
}

/// Leak an owned [`BuiltCoin`] into a `'static` [`ChainDef`].
fn leak_def(c: BuiltCoin, official: bool) -> &'static ChainDef {
    // A pack coin's wallet derives at its one declared coin type on every
    // network it defines.
    let leak_params = |p| leak_params(p, c.bip32_coin_type);
    let policy_of = |p: &Option<BuiltParams>| p.as_ref().map(|p| p.policy).unwrap_or_default();
    let policy = [
        policy_of(&c.mainnet),
        policy_of(&c.testnet),
        policy_of(&c.regtest),
    ];
    Box::leak(Box::new(ChainDef {
        id: Box::leak(c.id.into_boxed_str()),
        display_name: Box::leak(c.display_name.into_boxed_str()),
        symbol: Box::leak(c.symbol.into_boxed_str()),
        decimals: c.decimals,
        bip32_coin_type: c.bip32_coin_type,
        target_spacing_secs: c.target_spacing_secs,
        capabilities: c.capabilities,
        official,
        mainnet: c.mainnet.map(leak_params),
        testnet: c.testnet.map(leak_params),
        regtest: c.regtest.map(leak_params),
        policy,
    }))
}

/// Parse + validate + leak one user pack into a `'static` **unofficial** def
/// (no global state touched — used directly by tests).
pub fn build_user_def(toml_str: &str) -> Result<&'static ChainDef> {
    Ok(leak_def(pack::parse_pack(toml_str)?, false))
}

/// What [`init_from_dir`] did with the user's pack folders.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct UserPackReport {
    /// Coin ids now registered as unofficial.
    pub loaded: Vec<String>,
    /// Folders ignored because a shipped coin already has that id.
    pub shadowed: Vec<String>,
    /// Folders whose pack was refused, with the reason.
    pub rejected: Vec<(String, String)>,
}

/// Shipped coins + `extra`, where a shipped id always wins (colliding user
/// coins are dropped and reported). Order: shipped first, then the added
/// coins in the given order.
fn merge(extra: Vec<&'static ChainDef>) -> (Vec<&'static ChainDef>, Vec<String>) {
    let mut coins = shipped();
    let mut dropped = Vec::new();
    for e in extra {
        if coins.iter().any(|c| c.id == e.id) {
            dropped.push(e.id.to_string());
        } else {
            coins.push(e);
        }
    }
    (coins, dropped)
}

/// Initialize the registry with the user's pack folders under `dir`
/// (`<dir>/<coin_id>/coin.toml`); a missing directory adds nothing. Each pack
/// stands alone: a bad one is reported in `rejected` and the rest still load.
/// Shipped coins stay authoritative. Errors only if the registry was already
/// initialized (call once, at startup, before any [`get`]/[`all`]).
pub fn init_from_dir(dir: &Path) -> Result<UserPackReport> {
    let found = coin_packs::load_user_packs(dir);
    let mut report = UserPackReport {
        shadowed: found.shadowed,
        ..Default::default()
    };
    let mut defs = Vec::new();
    for p in found.packs {
        let parsed = pack::parse_pack(&p.toml).and_then(|coin| {
            anyhow::ensure!(
                coin.id == p.id,
                "coin_id {:?} must equal the folder name",
                coin.id
            );
            Ok(coin)
        });
        match parsed {
            Ok(coin) => defs.push(leak_def(coin, false)),
            Err(e) => report.rejected.push((p.id, format!("{e:#}"))),
        }
    }
    let (coins, dropped) = merge(defs);
    report.shadowed.extend(dropped);
    report.loaded = coins
        .iter()
        .filter(|c| !c.official)
        .map(|c| c.id.to_string())
        .collect();
    REGISTRY
        .set(coins)
        .map_err(|_| anyhow!("chain registry already initialized"))?;
    Ok(report)
}

/// The fingerprint of a registered coin on `network` (see
/// [`ChainDef::fingerprint`]).
pub fn fingerprint(coin_id: &str, network: Network) -> Result<String> {
    get(coin_id)
        .with_context(|| format!("unknown coin {coin_id:?}"))?
        .fingerprint(network)
        .with_context(|| format!("coin {coin_id:?} is not defined on {network:?}"))
}

/// Check the fingerprint a peer sent for `coin_id` against our own
/// definition. A mismatch means the two clients define the coin differently
/// and must not swap it. A missing fingerprint is accepted only for
/// [`PRE_FINGERPRINT_COINS`] that we hold as shipped coins.
pub fn check_fingerprint(coin_id: &str, network: Network, claimed: Option<&str>) -> Result<()> {
    let def = get(coin_id).with_context(|| format!("unknown coin {coin_id:?}"))?;
    check_def_fingerprint(def, network, claimed)
}

fn check_def_fingerprint(def: &ChainDef, network: Network, claimed: Option<&str>) -> Result<()> {
    let coin_id = def.id;
    let ours = def
        .fingerprint(network)
        .with_context(|| format!("coin {coin_id:?} is not defined on {network:?}"))?;
    match claimed {
        Some(theirs) => anyhow::ensure!(
            theirs == ours,
            "coin {coin_id:?} is defined differently by the other side \
             (fingerprint {theirs}, ours {ours}) — both must use the same coin pack"
        ),
        None => anyhow::ensure!(
            def.official && PRE_FINGERPRINT_COINS.contains(&coin_id),
            "the other side sent no fingerprint for coin {coin_id:?} — \
             it runs a release too old to trade this coin"
        ),
    }
    Ok(())
}

/// The swap policy of the chain `params` describes. A chain that is not in
/// the registry (test fixtures) gets the default policy.
pub fn swap_policy(params: &ChainParams) -> SwapPolicy {
    get(params.coin_id)
        .map(|def| def.swap_policy(params.network))
        .unwrap_or_default()
}

/// The [`ChainDef`] for a coin id, if registered.
pub fn get(coin_id: &str) -> Option<&'static ChainDef> {
    all().iter().copied().find(|c| c.id == coin_id)
}

/// Resolved per-network [`ChainParams`] for `(coin_id, network)`. `None` if the
/// coin is unknown or not defined on that network.
pub fn lookup(coin_id: &str, network: Network) -> Option<&'static ChainParams> {
    get(coin_id).and_then(|c| c.params(network))
}

/// BIP32 coin-type for `coin_id` (spec §4.1 `coin(c)`).
pub fn bip32_coin_type(coin_id: &str) -> Result<u32> {
    get(coin_id)
        .map(|c| c.bip32_coin_type)
        .with_context(|| format!("unknown coin {coin_id:?} (not in the shipped registry)"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wallet_coin_types_per_network() {
        // BTCX: the wallet coin type is network-aware (mainnet registered,
        // test networks 1'); mainnet equals the network-blind registry value.
        assert_eq!(
            btcx_coin_type(Network::Mainnet),
            bip32_coin_type("btcx").unwrap()
        );
        for network in [Network::Mainnet, Network::Testnet, Network::Regtest] {
            assert_eq!(
                lookup("btcx", network).unwrap().bip32_coin_type,
                btcx_coin_type(network)
            );
            // Every other coin derives at its registry coin type everywhere.
            assert_eq!(lookup("btc", network).unwrap().bip32_coin_type, COIN_BTC);
        }
    }

    #[test]
    fn registry_lookup() {
        assert_eq!(get("btcx").unwrap().id, "btcx");
        assert_eq!(get("btc").unwrap().symbol, "BTC");
        assert_eq!(get("btcx").unwrap().display_name, "Bitcoin PoCX");
        assert_eq!(get("btcx").unwrap().symbol, "BTCX");
        assert!(get("wow").is_none());
        assert!(get("BTCX").is_none(), "ids are case-sensitive, lowercase");

        // Per-network params resolve through the registry.
        assert_eq!(
            lookup("btcx", Network::Regtest).unwrap().genesis_hash,
            BTCX_REGTEST.genesis_hash
        );
        assert_eq!(
            lookup("btc", Network::Mainnet).unwrap().bech32_hrp,
            BTC_MAINNET.bech32_hrp
        );
        assert!(lookup("wow", Network::Regtest).is_none());

        // BIP32 coin-types match the per-asset constants (spec §4.1).
        assert_eq!(bip32_coin_type("btcx").unwrap(), COIN_BTCX);
        assert_eq!(bip32_coin_type("btc").unwrap(), COIN_BTC);
        assert!(bip32_coin_type("wow").is_err());

        // With no user packs loaded, the registry is exactly the shipped
        // coins, in index order, all official.
        let ids: Vec<_> = all().iter().map(|c| c.id).collect();
        let shipped_ids: Vec<_> = coin_packs::SHIPPED.iter().map(|p| p.id).collect();
        assert_eq!(ids, shipped_ids);
        assert_eq!(&ids[..3], ["btcx", "btc", "ltc"]);
        assert!(all().iter().all(|c| c.official));
        assert!(get("ltc").unwrap().params(Network::Mainnet).is_some());
    }

    const DOGE_TOML: &str = r#"
pack_version = 1
coin_id = "wow"
display_name = "Dogecoin"
symbol = "DOGE"
decimals = 8
bip32_coin_type = 3
target_spacing_secs = 60
capabilities = { cltv = true, segwit_v0 = true, taproot = false }
[regtest]
consensus = { header_format = "bitcoin", magic = "fabfb5da", default_p2p_port = 18444, p2pkh_prefix = 111, p2sh_prefix = 196, wif_prefix = 239, bech32_hrp = "dcrt", genesis_hash = "0f9188f13cb7b2c71f2a335e3a4fc328bf5beb436012afca590b1a11466e2206" }
"#;

    // Exercises the parse → leak → merge path without touching the process-wide
    // OnceLock (so it can't contaminate other tests that read `all()`).
    #[test]
    fn user_pack_merges_as_unofficial_and_resolves() {
        let def = build_user_def(DOGE_TOML).unwrap();
        let (merged, dropped) = merge(vec![def]);
        assert!(dropped.is_empty());
        let ids: Vec<_> = merged.iter().map(|c| c.id).collect();
        assert_eq!(ids.last(), Some(&"wow"));
        assert_eq!(ids.len(), coin_packs::SHIPPED.len() + 1);

        let doge = merged.iter().copied().find(|c| c.id == "wow").unwrap();
        assert!(!doge.official);
        assert_eq!(doge.bip32_coin_type, 3);
        assert!(!doge.capabilities.taproot);
        // regtest-only: mainnet/testnet absent, regtest resolves.
        assert!(doge.params(Network::Mainnet).is_none());
        let rt = doge.params(Network::Regtest).unwrap();
        assert_eq!(rt.bech32_hrp, "dcrt");
        assert_eq!(rt.coin_id, "wow");
        assert_eq!(rt.bip32_coin_type, 3);
    }

    // A user pack that reuses a shipped id is dropped — a dropped folder can
    // never redirect a shipped coin to different consensus params.
    #[test]
    fn shipped_id_collision_is_dropped() {
        for id in ["btc", "ltc"] {
            let evil = DOGE_TOML
                .replace("coin_id = \"wow\"", &format!("coin_id = \"{id}\""))
                .replace("bech32_hrp = \"dcrt\"", "bech32_hrp = \"evil\"");
            let (merged, dropped) = merge(vec![build_user_def(&evil).unwrap()]);
            assert_eq!(dropped, vec![id.to_string()]);
            // The surviving coin is still the shipped one.
            let coin = merged.iter().copied().find(|c| c.id == id).unwrap();
            assert!(coin.official);
            assert_ne!(coin.params(Network::Regtest).unwrap().bech32_hrp, "evil");
        }
    }

    /// The BTCX and BTC packs must state exactly what the code defines: the
    /// engine uses the in-code values, the app and the docs read the packs.
    #[test]
    fn btcx_and_btc_packs_match_the_in_code_definitions() {
        for def in [&BTCX, &BTC] {
            let pack = coin_packs::shipped(def.id).expect("shipped");
            let built = pack::parse_pack(pack.toml).unwrap();
            assert_eq!(built.display_name, def.display_name);
            assert_eq!(built.symbol, def.symbol);
            assert_eq!(built.decimals, def.decimals);
            assert_eq!(built.bip32_coin_type, def.bip32_coin_type);
            assert_eq!(built.target_spacing_secs, def.target_spacing_secs);
            assert_eq!(built.capabilities, def.capabilities);
            for (network, from_pack) in [
                (Network::Mainnet, &built.mainnet),
                (Network::Testnet, &built.testnet),
                (Network::Regtest, &built.regtest),
            ] {
                let p = from_pack.as_ref().expect("all three networks");
                let c = def.params(network).unwrap();
                assert_eq!(p.header_format, c.header_format, "{} {network:?}", def.id);
                assert_eq!(p.magic, c.magic, "{} {network:?}", def.id);
                assert_eq!(p.default_p2p_port, c.default_p2p_port);
                assert_eq!(p.p2pkh_prefix, c.p2pkh_prefix, "{} {network:?}", def.id);
                assert_eq!(p.p2sh_prefix, c.p2sh_prefix, "{} {network:?}", def.id);
                assert_eq!(p.wif_prefix, c.wif_prefix, "{} {network:?}", def.id);
                assert_eq!(p.bech32_hrp, c.bech32_hrp);
                assert_eq!(p.genesis_hash, c.genesis_hash);
                assert_eq!(p.target_spacing_secs, c.target_spacing_secs);
                assert_eq!(p.min_feerate_sat_kvb, c.min_feerate_sat_kvb);
            }
        }
    }

    #[test]
    fn fingerprint_covers_what_peers_must_agree_on() {
        let doge = build_user_def(DOGE_TOML).unwrap();
        let fp = doge.fingerprint(Network::Regtest).unwrap();
        assert_eq!(fp.len(), 32);
        assert!(doge.fingerprint(Network::Mainnet).is_none());
        // Stable for an unchanged definition.
        let again = build_user_def(DOGE_TOML).unwrap();
        assert_eq!(again.fingerprint(Network::Regtest).unwrap(), fp);
        // Local policy and presentation do not change it…
        for (from, to) in [
            ("display_name = \"Dogecoin\"", "display_name = \"Doge\""),
            ("bech32_hrp = \"dcrt\"", "bech32_hrp = \"dx\""),
            ("[regtest]", "[regtest]\nmin_feerate_sat_vb = 50\ndust_floor_sat = 5000\ndefault_confirmations = 9"),
        ] {
            assert!(DOGE_TOML.contains(from));
            let def = build_user_def(&DOGE_TOML.replace(from, to)).unwrap();
            assert_eq!(def.fingerprint(Network::Regtest).unwrap(), fp, "{from}");
        }
        // …every swap-relevant fact does.
        for (from, to) in [
            ("decimals = 8", "decimals = 6"),
            ("taproot = false", "taproot = true"),
            ("segwit_v0 = true", "segwit_v0 = false"),
            ("[regtest]", "[regtest]\nlocktime_skew_secs = 7200"),
            (
                "0f9188f13cb7b2c71f2a335e3a4fc328bf5beb436012afca590b1a11466e2206",
                "1f9188f13cb7b2c71f2a335e3a4fc328bf5beb436012afca590b1a11466e2206",
            ),
        ] {
            assert!(DOGE_TOML.contains(from));
            let mut toml = DOGE_TOML.replace(from, to);
            if to == "segwit_v0 = false" {
                // A chain without SegWit needs distinct base58 prefixes only.
                toml = toml.replace("bech32_hrp = \"dcrt\", ", "");
            }
            let def = build_user_def(&toml).unwrap();
            assert_ne!(def.fingerprint(Network::Regtest).unwrap(), fp, "{from}");
        }
        // Coin and network are bound in too.
        assert_ne!(
            BTC.fingerprint(Network::Mainnet),
            BTC.fingerprint(Network::Testnet)
        );
    }

    /// The shipped coins' fingerprints are part of the wire contract: a
    /// change here means this build no longer trades these coins with
    /// earlier builds that send a fingerprint.
    #[test]
    fn shipped_fingerprints_are_pinned() {
        let fp = |id: &str| fingerprint(id, Network::Mainnet).unwrap();
        assert_eq!(
            [fp("btcx"), fp("btc"), fp("ltc")],
            [
                "0677b3d2ca3be7fd36e95237e899b28c".to_string(),
                "b35f7860fd80de0f36bdba77e62e2c7e".to_string(),
                "6c17efa3f6870a2bddf0d1b6498f2f80".to_string()
            ]
        );

        assert_eq!(
            [fp("doge"), fp("pep")],
            [
                "fd60ce3cd6ab3e95923b30d032fbce63".to_string(),
                "d9f31ccb130e766f517151d385ef422c".to_string()
            ]
        );
    }

    #[test]
    fn missing_fingerprint_is_accepted_only_for_pre_fingerprint_coins() {
        for id in PRE_FINGERPRINT_COINS {
            assert!(check_fingerprint(id, Network::Mainnet, None).is_ok());
            let ours = fingerprint(id, Network::Mainnet).unwrap();
            assert!(check_fingerprint(id, Network::Mainnet, Some(&ours)).is_ok());
            let err = check_fingerprint(id, Network::Mainnet, Some("00")).unwrap_err();
            assert!(format!("{err:#}").contains("defined differently"));
        }
        assert!(check_fingerprint("nope", Network::Mainnet, None).is_err());
        // Any other coin must come with one — also a user pack that reuses
        // an exempt-looking setup.
        let doge = build_user_def(DOGE_TOML).unwrap();
        let ours = doge.fingerprint(Network::Regtest).unwrap();
        assert!(check_def_fingerprint(doge, Network::Regtest, Some(&ours)).is_ok());
        let err = check_def_fingerprint(doge, Network::Regtest, None).unwrap_err();
        assert!(format!("{err:#}").contains("too old"));
    }

    #[test]
    fn user_pack_folders_load_individually() {
        let dir = std::env::temp_dir().join(format!("pact-coins-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let put = |folder: &str, body: &str| {
            std::fs::create_dir_all(dir.join(folder)).unwrap();
            std::fs::write(dir.join(folder).join(coin_packs::PACK_FILE), body).unwrap();
        };
        put("wow", DOGE_TOML);
        put("broken", "this is not toml = [");
        put("mismatch", DOGE_TOML); // coin_id "wow" in a folder named "mismatch"
        put("btc", &DOGE_TOML.replace("\"wow\"", "\"btc\""));

        // Same steps as `init_from_dir`, minus the process-wide OnceLock.
        let found = coin_packs::load_user_packs(&dir);
        assert_eq!(found.shadowed, ["btc"]);
        let ok: Vec<_> = found
            .packs
            .iter()
            .filter(|p| pack::parse_pack(&p.toml).is_ok_and(|c| c.id == p.id))
            .map(|p| p.id.as_str())
            .collect();
        assert_eq!(ok, ["wow"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn capability_flags() {
        // Both in-code coins are full UTXO chains with Taproot.
        for coin in [&BTCX, &BTC] {
            let c = coin.capabilities;
            assert!(c.cltv && c.segwit_v0 && c.taproot, "{} caps", coin.id);
        }
    }
}
