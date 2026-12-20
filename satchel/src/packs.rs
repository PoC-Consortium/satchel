//! Coin packs — the app's reader.
//!
//! A coin pack is a folder `coins/<id>/` holding `coin.toml` and an icon. The
//! same file is read by BOTH pactd (chain facts, to know what's tradable — see
//! `pact_coins::pack`) and the app (this module: per-coin **connection
//! defaults** that pre-fill the setup form, plus the coin **icon**).
//!
//! - **Shipped** packs are embedded in the executable (the `coin-packs`
//!   crate), so an upgrade's new defaults always take effect and nothing has
//!   to be found on disk.
//! - **User** packs are folders in `<config dir>/coins/`. The app lists them
//!   as unofficial and hands the same folder to pactd (`--coins-dir`). A user
//!   pack can never replace a shipped coin, and a pack that does not parse is
//!   skipped.

use serde::Deserialize;
use serde_json::json;
use std::path::{Path, PathBuf};

/// One pack's `coin.toml` from the app's point of view. Only the fields the
/// app needs are declared; the engine's `consensus` sub-tables are ignored by
/// serde.
#[derive(Debug, Deserialize)]
struct CoinDoc {
    coin_id: String,
    display_name: String,
    symbol: String,
    #[serde(default)]
    decimals: Option<u8>,
    #[serde(default)]
    icon: Option<String>,
    #[serde(default)]
    mainnet: Option<NetDoc>,
    #[serde(default)]
    testnet: Option<NetDoc>,
    #[serde(default)]
    regtest: Option<NetDoc>,
}

#[derive(Debug, Deserialize)]
struct NetDoc {
    #[serde(default)]
    connection: Option<ConnDoc>,
}

/// Per-(coin, network) connection defaults that pre-fill the setup form.
#[derive(Debug, Deserialize, Clone, Default)]
struct ConnDoc {
    #[serde(default)]
    rpc_host: Option<String>,
    #[serde(default)]
    rpc_port: Option<u16>,
    #[serde(default)]
    auth_method: Option<String>,
    #[serde(default)]
    datadir: Option<String>,
    #[serde(default)]
    cookie_subpath: Option<String>,
    #[serde(default)]
    wallet: Option<String>,
    /// Default Electrum servers for the NODELESS mode (epic #58) — pre-fill
    /// the setup form's server list so the no-node path is one click.
    #[serde(default)]
    electrum: Vec<String>,
}

impl CoinDoc {
    fn net(&self, network: &str) -> Option<&NetDoc> {
        match network {
            "mainnet" => self.mainnet.as_ref(),
            "testnet" => self.testnet.as_ref(),
            "regtest" => self.regtest.as_ref(),
            _ => None,
        }
    }
}

/// Where a loaded pack came from (and so where its icon is).
enum Source {
    Shipped(&'static coin_packs::Pack),
    User(PathBuf),
}

struct LoadedPack {
    doc: CoinDoc,
    source: Source,
}

impl LoadedPack {
    fn official(&self) -> bool {
        matches!(self.source, Source::Shipped(_))
    }
}

/// The folder holding the user's own coin packs. Passed to pactd as
/// `--coins-dir`, so the engine and the app always see the same set.
pub fn user_packs_dir(config_dir: &Path) -> PathBuf {
    config_dir.join(coin_packs::USER_DIR)
}

/// Every pack the app knows: the shipped ones (in shipped order), then the
/// user's, by id. Read fresh on each call so a dropped folder shows up
/// without restarting the app (the engine picks it up on its next launch).
///
/// `show_all` keeps every shipped pack; without it the shipped ones are
/// narrowed to the brand's coin list.
fn load(config_dir: &Path, show_all: bool) -> Vec<LoadedPack> {
    let mut packs: Vec<LoadedPack> = coin_packs::SHIPPED
        .iter()
        .filter(|pack| show_all || brand_shows(env!("BRAND_COINS"), pack.id))
        .map(|pack| LoadedPack {
            // Shipped packs are part of the build; `shipped_packs_parse`
            // below keeps them valid.
            doc: toml::from_str(pack.toml).expect("shipped coin pack is valid"),
            source: Source::Shipped(pack),
        })
        .collect();
    for user in coin_packs::load_user_packs(&user_packs_dir(config_dir)).packs {
        match toml::from_str::<CoinDoc>(&user.toml) {
            Ok(doc) if doc.coin_id == user.id => packs.push(LoadedPack {
                doc,
                source: Source::User(user.dir),
            }),
            Ok(doc) => eprintln!(
                "satchel: coin pack {:?} skipped: coin_id {:?} must equal the folder name",
                user.id, doc.coin_id
            ),
            Err(err) => eprintln!("satchel: coin pack {:?} skipped: {err}", user.id),
        }
    }
    packs
}

/// Whether this face shows the shipped coin `id`: `selection` is the brand's
/// comma-separated coin list, empty meaning every shipped coin. The engine
/// still knows all coins — a brand narrows what its client offers, not the
/// network. Coins the user adds as packs are always shown.
fn brand_shows(selection: &str, id: &str) -> bool {
    selection.is_empty() || selection.split(',').any(|coin| coin == id)
}

/// Expand the OS tokens Satchel understands in a `datadir` value:
/// `~` → home dir, `%LOCALAPPDATA%` → local app data, `%APPDATA%` → config dir.
/// Anything else is left literal.
pub fn expand_datadir(raw: &str) -> String {
    let raw = raw.trim();
    // %NODEDIR%/<Name> → the Bitcoin-Core-family default data dir for a node
    // named <Name>, resolved per OS (this is where the node writes its .cookie):
    //   Windows → %LOCALAPPDATA%\<Name>   (modern Core + bitcoin-pocx)
    //   macOS   → ~/Library/Application Support/<Name>
    //   Linux   → ~/.<name lowercased>
    // Windows + macOS are both dirs::data_local_dir(); only Linux is the dotfile.
    // Mirrors phoenix-pocx's getDefaultDataDirectory.
    if let Some(rest) = raw.strip_prefix("%NODEDIR%") {
        let name = rest.trim().trim_start_matches(['/', '\\']);
        if cfg!(target_os = "linux") {
            if let Some(home) = dirs::home_dir() {
                return join_tail(&home, &format!(".{}", name.to_lowercase()));
            }
        } else if let Some(base) = dirs::data_local_dir() {
            return join_tail(&base, name);
        }
    }
    if let Some(rest) = raw.strip_prefix("~") {
        if let Some(home) = dirs::home_dir() {
            return join_tail(&home, rest);
        }
    }
    if let Some(rest) = raw.strip_prefix("%LOCALAPPDATA%") {
        if let Some(base) = dirs::data_local_dir() {
            return join_tail(&base, rest);
        }
    }
    if let Some(rest) = raw.strip_prefix("%APPDATA%") {
        if let Some(base) = dirs::config_dir() {
            return join_tail(&base, rest);
        }
    }
    raw.to_string()
}

fn join_tail(base: &Path, tail: &str) -> String {
    let tail = tail.trim_start_matches(['/', '\\']);
    if tail.is_empty() {
        base.display().to_string()
    } else {
        base.join(tail).display().to_string()
    }
}

/// The default cookie sub-path for a network when a template omits it
/// (bitcoind layout). Templates normally set this explicitly — the Bitcoin
/// (`btc`) template carries "testnet3/.cookie", so this fallback follows the
/// Bitcoin PoCX convention ("testnet") a PoCX-family file-coin expects.
pub fn default_cookie_subpath(network: &str) -> &'static str {
    match network {
        "testnet" => "testnet/.cookie",
        "regtest" => "regtest/.cookie",
        _ => ".cookie",
    }
}

/// The coin templates for the current network, as JSON for the picker. Each
/// entry carries the connection defaults (datadir already OS-expanded),
/// whether an icon is available, and whether the pack is shipped (`official`)
/// or one the user dropped in. `show_all` is the user's expert option
/// (`UiPrefs::all_coins`): list every shipped coin, not only the brand's.
pub fn templates_json(config_dir: &Path, network: &str, show_all: bool) -> serde_json::Value {
    let coins: Vec<serde_json::Value> = load(config_dir, show_all)
        .iter()
        .map(|pack| {
            let c = &pack.doc;
            let conn = c
                .net(network)
                .and_then(|n| n.connection.clone())
                .unwrap_or_default();
            json!({
                "coin_id": c.coin_id,
                "display_name": c.display_name,
                "symbol": c.symbol,
                "decimals": c.decimals.unwrap_or(8),
                "has_icon": c.icon.is_some(),
                "official": pack.official(),
                "defaults": {
                    // A pack without rpc_* connection defaults is reached
                    // through Electrum servers only (no "own node" option).
                    "node_supported": conn.rpc_port.is_some(),
                    "rpc_host": conn.rpc_host.unwrap_or_else(|| "127.0.0.1".into()),
                    "rpc_port": conn.rpc_port,
                    "auth_method": conn.auth_method.unwrap_or_else(|| "cookie".into()),
                    "datadir": conn.datadir.as_deref().map(expand_datadir).unwrap_or_default(),
                    "cookie_subpath": conn
                        .cookie_subpath
                        .unwrap_or_else(|| default_cookie_subpath(network).to_string()),
                    "wallet": conn.wallet.unwrap_or_default(),
                    "electrum": conn.electrum,
                },
            })
        })
        .collect();
    json!({ "network": network, "coins": coins })
}

/// The default Electrum server list a coin's pack carries for `network` —
/// empty when it declares none (e.g. `btcx` has no public PoCX Electrum
/// servers yet). Drives the coin-setup "reset to defaults" action and the
/// "new default servers available" reconcile prompt. Not narrowed by the
/// brand: a shipped coin's server list is the same in every face.
pub fn default_electrum(config_dir: &Path, coin_id: &str, network: &str) -> Vec<String> {
    load(config_dir, true)
        .iter()
        .find(|p| p.doc.coin_id == coin_id)
        .and_then(|p| p.doc.net(network))
        .and_then(|n| n.connection.as_ref())
        .map(|conn| conn.electrum.clone())
        .unwrap_or_default()
}

/// The icon for a coin as a `data:` URL, or `None` if the coin's pack has no
/// icon or it can't be read. Not narrowed by the brand either.
pub fn icon_data_url(config_dir: &Path, coin_id: &str) -> Option<String> {
    let packs = load(config_dir, true);
    let pack = packs.iter().find(|p| p.doc.coin_id == coin_id)?;
    let (name, bytes) = match &pack.source {
        Source::Shipped(shipped) => {
            let icon = shipped.icon?;
            (icon.file_name.to_string(), icon.bytes.to_vec())
        }
        Source::User(dir) => {
            let name = pack.doc.icon.clone()?;
            // The icon is a file INSIDE the pack folder — a pack must not
            // name a path that leaves it.
            if Path::new(&name).file_name().and_then(|n| n.to_str()) != Some(name.as_str()) {
                return None;
            }
            let bytes = std::fs::read(dir.join(&name)).ok()?;
            (name, bytes)
        }
    };
    let mime = match Path::new(&name).extension().and_then(|e| e.to_str()) {
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        _ => "application/octet-stream",
    };
    Some(format!("data:{mime};base64,{}", crate::base64(&bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Self-cleaning unique temp dir (no tempfile dep for a few tests).
    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "satchel-packs-test-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const USER_PACK: &str = r#"
pack_version = 1
coin_id = "foo"
display_name = "Foo"
symbol = "FOO"
icon = "icon.svg"
[regtest]
connection = { rpc_port = 12345, electrum = ["tcp://127.0.0.1:1"] }
"#;

    fn put_pack(cfg: &Path, folder: &str, toml: &str) -> PathBuf {
        let dir = user_packs_dir(cfg).join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(coin_packs::PACK_FILE), toml).unwrap();
        dir
    }

    fn template<'a>(list: &'a serde_json::Value, id: &str) -> Option<&'a serde_json::Value> {
        list["coins"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["coin_id"] == id)
    }

    /// The shipped coins the brand under test shows.
    fn shown_shipped() -> Vec<&'static str> {
        coin_packs::SHIPPED
            .iter()
            .map(|p| p.id)
            .filter(|id| brand_shows(env!("BRAND_COINS"), id))
            .collect()
    }

    #[test]
    fn a_brand_narrows_the_shipped_coins() {
        assert!(brand_shows("", "btc"));
        assert!(brand_shows("btc,ltc", "ltc"));
        assert!(!brand_shows("btc,ltc", "doge"));
        assert!(!brand_shows("btcx", "btc"));
    }

    /// With no user packs the templates are exactly the shipped coins, all
    /// official, with working Electrum fleets and icons.
    #[test]
    fn shipped_packs_parse() {
        let cfg = TempDir::new("shipped");
        let list = templates_json(cfg.path(), "mainnet", false);
        let ids: Vec<_> = list["coins"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["coin_id"].as_str().unwrap())
            .collect();
        // Every shipped coin the brand being built shows, in shipped order.
        assert_eq!(ids, shown_shipped());
        assert!(!ids.is_empty());
        // Dogecoin-family packs carry no rpc_* defaults: Electrum only.
        for coin in list["coins"].as_array().unwrap() {
            let id = coin["coin_id"].as_str().unwrap();
            let node = coin["defaults"]["node_supported"].as_bool().unwrap();
            assert_eq!(node, !matches!(id, "doge" | "pep"), "{id}");
        }
        for c in list["coins"].as_array().unwrap() {
            assert_eq!(c["official"], true);
            assert_eq!(c["has_icon"], true);
        }
        assert!(!default_electrum(cfg.path(), "btc", "mainnet").is_empty());
        assert!(icon_data_url(cfg.path(), "ltc")
            .unwrap()
            .starts_with("data:image/svg+xml;base64,"));
        // Regtest connection defaults match the playground node ports.
        let rt = templates_json(cfg.path(), "regtest", false);
        if let Some(btcx) = template(&rt, "btcx") {
            assert_eq!(btcx["defaults"]["rpc_port"], 19443);
        }
    }

    /// The expert option lists every shipped coin, whatever the brand shows,
    /// and still lists the user's packs after them.
    #[test]
    fn show_all_lists_every_shipped_pack() {
        let cfg = TempDir::new("all");
        put_pack(cfg.path(), "foo", USER_PACK);
        let list = templates_json(cfg.path(), "regtest", true);
        let ids: Vec<_> = list["coins"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["coin_id"].as_str().unwrap())
            .collect();
        let mut want: Vec<_> = coin_packs::SHIPPED.iter().map(|p| p.id).collect();
        want.push("foo");
        assert_eq!(ids, want);
        // The brand's own list is never longer than the full one.
        assert!(shown_shipped().len() <= coin_packs::SHIPPED.len());
        // Icons and default servers are not narrowed by the brand at all.
        for pack in coin_packs::SHIPPED {
            assert!(icon_data_url(cfg.path(), pack.id).is_some(), "{}", pack.id);
        }
        assert!(!default_electrum(cfg.path(), "doge", "mainnet").is_empty());
    }

    #[test]
    fn user_packs_are_listed_as_unofficial() {
        let cfg = TempDir::new("user");
        let dir = put_pack(cfg.path(), "foo", USER_PACK);
        std::fs::write(dir.join("icon.svg"), "<svg/>").unwrap();

        let list = templates_json(cfg.path(), "regtest", false);
        let foo = template(&list, "foo").expect("user pack listed");
        assert_eq!(foo["official"], false);
        assert_eq!(foo["defaults"]["rpc_port"], 12345);
        assert_eq!(
            default_electrum(cfg.path(), "foo", "regtest"),
            ["tcp://127.0.0.1:1"]
        );
        assert!(icon_data_url(cfg.path(), "foo").is_some());
        // It is listed after the shipped coins.
        let last = list["coins"].as_array().unwrap().last().unwrap();
        assert_eq!(last["coin_id"], "foo");
    }

    #[test]
    fn bad_user_packs_are_skipped_and_cannot_replace_shipped_coins() {
        let cfg = TempDir::new("bad");
        put_pack(cfg.path(), "broken", "not toml = [");
        put_pack(cfg.path(), "renamed", USER_PACK); // coin_id "foo" != folder
        put_pack(cfg.path(), "btc", &USER_PACK.replace("\"foo\"", "\"btc\""));

        let list = templates_json(cfg.path(), "regtest", false);
        assert_eq!(
            list["coins"].as_array().unwrap().len(),
            shown_shipped().len()
        );
        let btc = template(&list, "btc").unwrap();
        assert_eq!(btc["official"], true);
        assert_eq!(btc["display_name"], "Bitcoin");
    }

    #[test]
    fn user_pack_icon_must_stay_inside_the_pack_folder() {
        let cfg = TempDir::new("icon");
        std::fs::write(cfg.path().join("secret.svg"), "<svg/>").unwrap();
        put_pack(
            cfg.path(),
            "foo",
            &USER_PACK.replace("icon.svg", "../../secret.svg"),
        );
        assert!(icon_data_url(cfg.path(), "foo").is_none());
    }

    #[test]
    fn expands_home_token() {
        let home = dirs::home_dir().unwrap();
        assert_eq!(
            expand_datadir("~/.bitcoin"),
            home.join(".bitcoin").display().to_string()
        );
        assert_eq!(expand_datadir("/abs/path"), "/abs/path");
    }

    #[test]
    fn nodedir_token_resolves_per_os() {
        // %NODEDIR%/<Name> → the node's default data dir for this OS: the
        // dotted-lowercase home dir on Linux, the platform data-local dir
        // (%LOCALAPPDATA% / ~/Library/Application Support) elsewhere.
        let got = expand_datadir("%NODEDIR%/Bitcoin-PoCX");
        let want = if cfg!(target_os = "linux") {
            dirs::home_dir().unwrap().join(".bitcoin-pocx")
        } else {
            dirs::data_local_dir().unwrap().join("Bitcoin-PoCX")
        };
        assert_eq!(got, want.display().to_string());
    }
}
