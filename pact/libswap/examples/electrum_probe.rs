// Manual diagnostic (kept on purpose): exercises the REAL nodeless backend
// ssl:// path (our rustls TLS setup + the genesis-checking verify_chain)
// against a live Electrum server, for ANY registered coin.
//
//   cargo run -p libswap --example electrum_probe
//     → the shipped BTC mainnet default servers (built-in coin).
//   cargo run -p libswap --example electrum_probe -- ltc ssl://host:50002 [ssl://host2:50002 …]
//     → a shipped coin (the packs under ../../coins) against the
//       given server(s). Proves whether a real LTC/etc. Electrum server
//       negotiates protocol 1.4+ AND reports the coin's own genesis — the two
//       things `verify_chain` gates a nodeless coin setup on.
//   cargo run -p libswap --example electrum_probe -- ltc --all
//   cargo run -p libswap --example electrum_probe -- --all
//     → probe every mainnet `electrum = [...]` default shipped in the coin packs
//       (one coin / all coins) — the vetting gate to re-run before every
//       change to the shipped server fleets (#102). Exits non-zero if any
//       configured server fails, so it can gate scripts.
use std::time::Instant;

use libswap::params::{ChainParams, Network};

/// `true` iff the server passed.
fn probe(params: &'static ChainParams, url: &str) -> bool {
    let started = Instant::now();
    match libswap::chain::ElectrumBackend::new(params, url) {
        Ok(b) => match b.verify_chain() {
            Ok(()) => {
                // Tip + median time: parses the newest headers too, which is
                // where a chain's header layout (e.g. AuxPoW) is exercised.
                let tip = b.tip_height().and_then(|h| Ok((h, b.tip_median_time()?)));
                let ms = started.elapsed().as_millis();
                match tip {
                    Ok((height, mtp)) => {
                        println!(
                            "OK  {url} — TLS + server.version + genesis verified; \
                             tip {height}, median time {mtp} ({ms} ms)"
                        );
                        true
                    }
                    Err(e) => {
                        println!("HEADER-ERR {url}: {e:#}");
                        false
                    }
                }
            }
            Err(e) => {
                println!("VERIFY-ERR {url}: {e:#}");
                false
            }
        },
        Err(e) => {
            println!("CONNECT-ERR {url}: {e:#}");
            false
        }
    }
}

/// The shipped mainnet `electrum = [...]` defaults per coin, straight from
/// the raw coin packs (the `connection` table is the app's — the engine's
/// pack reader deliberately ignores it, so read it raw here).
fn shipped_fleets() -> Vec<(String, Vec<String>)> {
    let mut fleets = Vec::new();
    for pack in libswap::coin_packs::SHIPPED {
        let coin: toml::Value = toml::from_str(pack.toml).expect("coin.toml parses");
        let id = pack.id;
        let urls: Vec<String> = coin
            .get("mainnet")
            .and_then(|n| n.get("connection"))
            .and_then(|c| c.get("electrum"))
            .and_then(|e| e.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|u| u.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        if !urls.is_empty() {
            fleets.push((id.to_string(), urls));
        }
    }
    fleets
}

fn probe_coin(coin: &str, urls: &[String]) -> (usize, usize) {
    let params = libswap::registry::lookup(coin, Network::Mainnet)
        .unwrap_or_else(|| panic!("no mainnet params for coin {coin:?} (no shipped pack?)"));
    println!(
        "probing {coin} mainnet — hrp {}, genesis {}… ({} server(s))",
        params.bech32_hrp,
        &params.genesis_hash[..16],
        urls.len()
    );
    let ok = urls.iter().filter(|url| probe(params, url)).count();
    (ok, urls.len())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // PACT_COINS_DIR: also load user coin packs (a coin not shipped yet).
    if let Ok(dir) = std::env::var("PACT_COINS_DIR") {
        let report = libswap::registry::init_from_dir(std::path::Path::new(&dir))
            .expect("load user coin packs");
        println!("user packs loaded: {:?}", report.loaded);
    }

    // --all forms: vet the SHIPPED fleets (one coin or every coin).
    if let Some(idx) = args.iter().position(|a| a == "--all") {
        let only_coin = (idx > 0).then(|| args[0].clone());
        let mut ok = 0usize;
        let mut total = 0usize;
        for (coin, urls) in shipped_fleets() {
            if only_coin.as_deref().is_some_and(|c| c != coin) {
                continue;
            }
            let (o, t) = probe_coin(&coin, &urls);
            ok += o;
            total += t;
        }
        println!("fleet: {ok}/{total} servers verified");
        std::process::exit(if ok == total && total > 0 { 0 } else { 1 });
    }

    let (coin, urls): (String, Vec<String>) = if args.is_empty() {
        // Default: BTC mainnet defaults (built-in coin, no registry init needed).
        (
            "btc".into(),
            vec![
                "ssl://electrum.blockstream.info:50002".into(),
                "ssl://electrum.emzy.de:50002".into(),
            ],
        )
    } else if args.len() >= 2 {
        (args[0].clone(), args[1..].to_vec())
    } else {
        eprintln!("usage: electrum_probe [--all | <coin> --all | <coin> <ssl://host:port> …]");
        std::process::exit(2);
    };
    let (ok, total) = probe_coin(&coin, &urls);
    std::process::exit(if ok == total { 0 } else { 1 });
}
