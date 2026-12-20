# Building from Source

Everything is Rust (cargo); Satchel's frontend adds a Node/Vite layer. This page echoes the repo README's build section concisely. For deeper notes see the handbooks: **Pact** <https://github.com/PoC-Consortium/satchel/tree/master/docs/handbook-pact> and **Satchel** <https://github.com/PoC-Consortium/satchel/tree/master/docs/handbook-satchel>.

## Prerequisites

- **Rust** (stable) + cargo.
- For **Satchel**: **Node ≥ 18 + npm** and the **Tauri CLI** (`cargo install tauri-cli --version "^2"`), plus a WebView2 runtime (ships with current Windows).
- For the **end-to-end harness**: **Python 3** and a `bitcoin-pocx` regtest build.

## Engine — Pact

```sh
cd pact
cargo build && cargo test            # unit + protocol-vector tests (v1 + v2)
cd harness
python test_runner.py                # the full regtest e2e set
python tests/swap_v1.py              # BTCX↔BTC v1 scenarios only
python tests/swap_v2_adaptor.py      # v2 adaptor scenarios only
python tests/dogefam.py              # Dogecoin/Pepecoin scenarios (needs their
                                     # nodes + ElectrumX, see harness/README.md)
```

The coin packs under `coins/` are embedded at compile time (the `coin-packs` crate), so a changed or added shipped pack needs a rebuild of the engine and the app.

Run the daemon and drive it with the CLI (see [Running pactd](Running-pactd) and [pact-cli](pact-cli)):

```sh
cargo run -p pactd -- --coin btcx=<rpc-url> --coin btc=<rpc-or-electrum-url>
cargo run -p pact-cli -- getinfo
```

## Transport — Corkboard

The default transport is Nostr (no infrastructure). To self-host a board:

```sh
cd corkboard
cargo run -- --listen 127.0.0.1:9780 --db corkboard.sqlite
```

See [Self-Hosting a Corkboard](Self-Hosting-Corkboard).

## Desktop app — Satchel

```sh
cd satchel
cargo tauri dev          # hot-reload dev loop (Vite on 127.0.0.1:5173)
```

Production bundle:

```sh
cd satchel/ui && npm install && npm run build   # → ui/dist
cd ..        && cargo tauri build               # full bundle
#            or cargo build                       (plain executable, bundling off)
```

### Building another brand

The app, its UI and `pact-cli` read one environment variable, `SATCHEL_BRAND` — the name of a folder under `brands/` (default `satchel`). For any brand other than `satchel`, write the Tauri config overlay first and pass it to the bundler:

```sh
export SATCHEL_BRAND=<name>
node brands/tauri-config.mjs <name>     # writes satchel/tauri.brand.conf.json
cd satchel && cargo tauri build --config tauri.brand.conf.json
```

Without `SATCHEL_BRAND` everything builds as Satchel and no overlay is needed. `pactd` carries no brand and is the same binary for every face. The release workflow builds one brand per run (workflow input `brand`, or the repository variable `SATCHEL_BRAND`). See [`brands/README.md`](https://github.com/PoC-Consortium/satchel/blob/master/brands/README.md) and [Adding Coins and Brands](Adding-Coins-and-Brands).

> **Warning — `ui/dist` embedding gotcha.** Tauri embeds `ui/dist` into the Rust binary at **compile time**. `cargo tauri build` re-runs the frontend build for you, but a plain `cargo build` / `cargo run` does **not** — it will ship a stale (or missing) UI unless you run `npm run build` first. Use `cargo tauri dev`, which serves Vite directly.

> **Note — sidecar staging.** The Tauri config lists `pactd` and `pact-cli` as `externalBin` sidecars, so a dev/build run refuses to start unless `satchel/binaries/<name>-<host-triple>.exe` exist. The playground (`python -m play`) stages these by copying fresh debug binaries.

> **Note — install locations (Windows).** Satchel stores its config and seed under **`%LOCALAPPDATA%`** (machine-bound — the seed must not roam). The per-user installer also appends the install dir to your user **PATH**, so `pact-cli`/`pactd` run from any terminal — open a **new** terminal after installing for the change to take effect.

## One-shot regtest playground

```sh
cd pact/harness
python -m play                                 # regtest nodes + Corkboard +
                                               # headless counterparties, then Satchel
python -m play --board nostr                   # same, but over a local Nostr relay
python -m play --board nostr --btcx nodeless   # Nostr + nodeless: Alice's wallets on
                                               # the Pact seed via local electrs (LTC
                                               # as her one local-node coin)
```

One flag-composed entrypoint brings up the whole stack and blocks on the Satchel window — close it and everything is torn down automatically (`python -m play --down` force-tears a stale run; teardown is PID/port-only).

## See also

- [Running pactd](Running-pactd) · [Self-Hosting a Corkboard](Self-Hosting-Corkboard) · [Satchel User Guide](Satchel-User-Guide) · [Adding Coins and Brands](Adding-Coins-and-Brands)
