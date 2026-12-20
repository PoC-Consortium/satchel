//! Account-chain coin packs — the reader for a `kind = "tron-trc20"` (and, later,
//! `"evm-erc20"`) `coin.toml`, and their **token fingerprint** (spec
//! `protocol-tron.md` §7; design `docs/design/usdt-tron.md` Extensibility model).
//!
//! An account coin settles a token on an account/contract chain via the
//! `PactHtlc` contract rather than a UTXO script, so its consensus-relevant
//! facts differ from a UTXO chain's: there is no genesis header, address prefix
//! or SegWit/Taproot capability — instead a chain id, a token contract, the
//! audited HTLC contract address, a finality rule and a timestamp skew.
//!
//! This module is **additive and isolated**: the UTXO pack reader
//! ([`crate::pack`]) and the shipped-coin registry are untouched. Wiring account
//! coins into the unified registry / pair resolver / engine dispatch is a later
//! step; here we own only the account-pack *schema*, its validation, and the
//! token fingerprint, with tests.

use anyhow::{ensure, Context, Result};
use serde::Deserialize;

/// The account-chain families the engine can carry (one compiled-in adapter
/// each; see the design's Extensibility model). New tokens on a supported
/// family are config; a new family is code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountFamily {
    /// TRON / TVM (TRC-20). `kind = "tron-trc20"`.
    Tvm,
    /// EVM (ERC-20) — Ethereum and its L2s. `kind = "evm-erc20"`.
    Evm,
}

impl AccountFamily {
    fn from_kind(kind: &str) -> Option<Self> {
        match kind {
            "tron-trc20" => Some(Self::Tvm),
            "evm-erc20" => Some(Self::Evm),
            _ => None,
        }
    }
    /// The stable tag bound into the fingerprint (part of the wire contract).
    pub fn tag(self) -> &'static str {
        match self {
            Self::Tvm => "tron",
            Self::Evm => "evm",
        }
    }
}

/// The `coin.toml` document of an account pack.
#[derive(Debug, Deserialize)]
struct AccountEntry {
    pack_version: u32,
    kind: String,
    coin_id: String,
    display_name: String,
    symbol: String,
    decimals: u8,
    bip32_coin_type: u32,
    #[serde(default)]
    icon: Option<String>,
    #[serde(default)]
    mainnet: Option<AccountNet>,
    #[serde(default)]
    testnet: Option<AccountNet>,
    #[serde(default)]
    regtest: Option<AccountNet>,
}

/// One `[<network>]` table of an account pack.
#[derive(Debug, Deserialize)]
struct AccountNet {
    /// Chain id (hex or decimal string; opaque — bound into the fingerprint).
    chain_id: String,
    /// The TRC-20/ERC-20 token contract address (base58 on TRON, 0x-hex on EVM).
    token_contract: String,
    /// The audited `PactHtlc` contract address on this chain/network.
    htlc_contract: String,
    /// Finality rule token, e.g. "solid-block" (TRON) or "finalized"/"confs:N".
    finality_rule: String,
    /// Timestamp skew (seconds): how far before `T` a refund may become callable
    /// (SR/miner `block.timestamp` leeway). Widens the §7.4 margins; consensus-
    /// relevant, so it is in the fingerprint.
    #[serde(default)]
    locktime_skew_secs: u64,
}

/// Validated, owned per-(coin, network) account params.
#[derive(Debug, Clone)]
pub struct AccountParams {
    pub chain_id: String,
    pub token_contract: String,
    pub htlc_contract: String,
    pub finality_rule: String,
    pub locktime_skew_secs: u64,
}

/// A validated account coin.
#[derive(Debug, Clone)]
pub struct AccountCoin {
    pub id: String,
    pub display_name: String,
    pub symbol: String,
    pub decimals: u8,
    pub bip32_coin_type: u32,
    pub family: AccountFamily,
    pub mainnet: Option<AccountParams>,
    pub testnet: Option<AccountParams>,
    pub regtest: Option<AccountParams>,
}

impl AccountCoin {
    pub fn params(&self, network: crate::params::Network) -> Option<&AccountParams> {
        use crate::params::Network::*;
        match network {
            Mainnet => self.mainnet.as_ref(),
            Testnet => self.testnet.as_ref(),
            Regtest => self.regtest.as_ref(),
        }
    }

    /// The **token fingerprint** on `network`: a digest of exactly the facts two
    /// parties must agree on for a token swap to be safe — which chain/family,
    /// the token contract, how amounts are counted, the audited HTLC contract,
    /// the finality rule and the timestamp skew. Local policy (gas price,
    /// servers, display) is not part of it. First 16 bytes of SHA-256, hex —
    /// same width and placement as the UTXO fingerprint; carried in the same
    /// offer/`init` fields (`protocol-tron.md` §7). `None` if not on `network`.
    pub fn fingerprint(&self, network: crate::params::Network) -> Option<String> {
        use bitcoin::hashes::{sha256, Hash};
        let p = self.params(network)?;
        let net = match network {
            crate::params::Network::Mainnet => "mainnet",
            crate::params::Network::Testnet => "testnet",
            crate::params::Network::Regtest => "regtest",
        };
        let preimage = format!(
            "pact-token-fingerprint-v1|{}|{}|chainid={}|token={}|htlc={}|decimals={}|finality={}|skew={}|hash=sha256",
            self.family.tag(),
            net,
            p.chain_id,
            p.token_contract,
            p.htlc_contract,
            self.decimals,
            p.finality_rule,
            p.locktime_skew_secs,
        );
        let digest = sha256::Hash::hash(preimage.as_bytes());
        Some(hex::encode(&digest.as_byte_array()[..16]))
    }
}

/// Parse + validate one account `coin.toml` into an [`AccountCoin`].
pub fn parse_account_pack(toml_str: &str) -> Result<AccountCoin> {
    let c: AccountEntry = toml::from_str(toml_str).context("parsing account coin.toml")?;
    ensure!(
        c.pack_version == crate::pack::PACK_VERSION,
        "account pack {:?} has pack_version {}, this engine reads version {}",
        c.coin_id,
        c.pack_version,
        crate::pack::PACK_VERSION
    );
    let family = AccountFamily::from_kind(&c.kind)
        .with_context(|| format!("unknown account pack kind {:?}", c.kind))?;
    ensure!(!c.coin_id.is_empty(), "coin_id must not be empty");
    ensure!(
        c.coin_id
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-'),
        "coin_id {:?} must be lowercase ascii letters/digits/hyphen",
        c.coin_id
    );
    ensure!(c.decimals <= 30, "implausible decimals {}", c.decimals);

    let build = |n: Option<AccountNet>| -> Result<Option<AccountParams>> {
        let Some(n) = n else { return Ok(None) };
        ensure!(!n.chain_id.trim().is_empty(), "chain_id must not be empty");
        ensure!(
            !n.token_contract.trim().is_empty(),
            "token_contract must not be empty"
        );
        ensure!(
            !n.htlc_contract.trim().is_empty(),
            "htlc_contract must not be empty"
        );
        ensure!(
            !n.finality_rule.trim().is_empty(),
            "finality_rule must not be empty"
        );
        ensure!(
            n.locktime_skew_secs <= 86_400,
            "locktime_skew_secs {} exceeds one day",
            n.locktime_skew_secs
        );
        Ok(Some(AccountParams {
            chain_id: n.chain_id,
            token_contract: n.token_contract,
            htlc_contract: n.htlc_contract,
            finality_rule: n.finality_rule,
            locktime_skew_secs: n.locktime_skew_secs,
        }))
    };
    let coin = AccountCoin {
        id: c.coin_id,
        display_name: c.display_name,
        symbol: c.symbol,
        decimals: c.decimals,
        bip32_coin_type: c.bip32_coin_type,
        family,
        mainnet: build(c.mainnet)?,
        testnet: build(c.testnet)?,
        regtest: build(c.regtest)?,
    };
    let _ = &c.icon;
    ensure!(
        coin.mainnet.is_some() || coin.testnet.is_some() || coin.regtest.is_some(),
        "account coin {:?} defines no networks",
        coin.id
    );
    Ok(coin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::Network;

    const USDT_TRON: &str = r#"
pack_version = 1
kind = "tron-trc20"
coin_id = "usdt-tron"
display_name = "Tether USD (TRON)"
symbol = "USDT"
decimals = 6
bip32_coin_type = 195
icon = "icon.svg"

[mainnet]
chain_id = "0x2b6653dc"
token_contract = "TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t"
htlc_contract = "TPactHtlcMainnetDeployedAddrPlaceholder1"
finality_rule = "solid-block"
locktime_skew_secs = 120

[testnet]
chain_id = "0xcd8690dc"
token_contract = "TXYZNileUsdtTokenPlaceholderAddr00000000"
htlc_contract = "TPactHtlcNileDeployedAddrPlaceholder00000"
finality_rule = "solid-block"
locktime_skew_secs = 120
"#;

    #[test]
    fn parses_an_account_pack() {
        let c = parse_account_pack(USDT_TRON).unwrap();
        assert_eq!(c.id, "usdt-tron");
        assert_eq!(c.family, AccountFamily::Tvm);
        assert_eq!(c.decimals, 6);
        assert_eq!(c.bip32_coin_type, 195);
        assert!(c.regtest.is_none());
        let m = c.mainnet.as_ref().unwrap();
        assert_eq!(m.token_contract, "TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t");
        assert_eq!(m.finality_rule, "solid-block");
        assert_eq!(m.locktime_skew_secs, 120);
    }

    #[test]
    fn rejects_bad_account_packs() {
        assert!(parse_account_pack(&USDT_TRON.replace("tron-trc20", "wut")).is_err());
        assert!(parse_account_pack(&USDT_TRON.replace("pack_version = 1", "pack_version = 2")).is_err());
        assert!(parse_account_pack(
            &USDT_TRON.replace("token_contract = \"TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t\"", "token_contract = \"\"")
        )
        .is_err());
        // no networks
        let none = "pack_version=1\nkind=\"tron-trc20\"\ncoin_id=\"x\"\ndisplay_name=\"X\"\nsymbol=\"X\"\ndecimals=6\nbip32_coin_type=195\n";
        assert!(parse_account_pack(none).is_err());
    }

    #[test]
    fn fingerprint_binds_consensus_facts_only() {
        let base = parse_account_pack(USDT_TRON).unwrap();
        let fp = base.fingerprint(Network::Mainnet).unwrap();
        assert_eq!(fp.len(), 32);
        // network-bound
        assert_ne!(base.fingerprint(Network::Testnet).unwrap(), fp);
        assert!(base.regtest.is_none() || base.fingerprint(Network::Regtest).is_some());

        // Local policy / presentation does NOT change it.
        for (from, to) in [
            ("display_name = \"Tether USD (TRON)\"", "display_name = \"USDT on TRON\""),
            ("symbol = \"USDT\"", "symbol = \"USDT.trx\""),
            ("bip32_coin_type = 195", "bip32_coin_type = 1"),
            ("icon = \"icon.svg\"", "icon = \"other.png\""),
        ] {
            let c = parse_account_pack(&USDT_TRON.replace(from, to)).unwrap();
            assert_eq!(c.fingerprint(Network::Mainnet).unwrap(), fp, "changed by {from}");
        }

        // Every consensus-relevant fact DOES change it.
        for (from, to) in [
            ("decimals = 6", "decimals = 18"),
            ("token_contract = \"TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t\"", "token_contract = \"TOtherTokenAddr000000000000000000000000\""),
            ("htlc_contract = \"TPactHtlcMainnetDeployedAddrPlaceholder1\"", "htlc_contract = \"TMaliciousHtlcAddr0000000000000000000000\""),
            ("chain_id = \"0x2b6653dc\"", "chain_id = \"0xdeadbeef\""),
            ("finality_rule = \"solid-block\"\nlocktime_skew_secs = 120\n\n[testnet]", "finality_rule = \"confs:19\"\nlocktime_skew_secs = 120\n\n[testnet]"),
            ("locktime_skew_secs = 120\n\n[testnet]", "locktime_skew_secs = 300\n\n[testnet]"),
        ] {
            assert!(USDT_TRON.contains(from), "test precondition: {from}");
            let c = parse_account_pack(&USDT_TRON.replace(from, to)).unwrap();
            assert_ne!(c.fingerprint(Network::Mainnet).unwrap(), fp, "NOT changed by {from}");
        }
    }

    #[test]
    fn fingerprint_is_pinned() {
        // Part of the wire contract — a change here cuts this build off from
        // peers on the old definition (treat like a network upgrade).
        let c = parse_account_pack(USDT_TRON).unwrap();
        assert_eq!(c.fingerprint(Network::Mainnet).unwrap(), "72f2e5c5f4d315c22a06f1a5c0b3de83");
        assert_eq!(c.fingerprint(Network::Testnet).unwrap(), "fff59e807d8d1bf4fd6a113fc6048268");
    }
}
