# Building and testing PEP-DEX

Everything is Rust (cargo); the desktop app's interface adds a Node/Vite layer.

> Some folder and crate names (`satchel/`, `pact/`, `corkboard/`, …) are kept
> from the upstream project PEP-DEX is forked from, so upstream updates can
> still be merged. Users never see these names.

## Prerequisites

- **Rust** (stable) and cargo
- **Node ≥ 24** and npm (for the app interface)
- **Tauri CLI 2** for app bundles: `cargo install tauri-cli --version "^2"`
- Linux only: `libgtk-3-dev libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev`
- For the regtest tests: Python 3

## Swap engine (pactd, libswap)

```sh
cd pact
cargo test -p libswap --lib        # engine unit tests
cargo test -p pactd                # daemon tests
```

Chain parameters, wallet and Electrum client (vendored btcx crates):

```sh
cd vendor/btcx
cargo test --workspace
```

## Desktop app

```sh
cd satchel/ui && npm install && npm run build   # interface → ui/dist
npx playwright test                              # interface tests
cd .. && cargo test                              # app shell tests
cargo tauri dev                                  # development window
cargo tauri build                                # installer for this OS
```

The app shell embeds `ui/dist` at compile time, so build the interface first.
`cargo test` in the app folder also needs the engine binaries next to it:

```sh
cd pact && cargo build -p pactd -p pact-cli
mkdir -p ../satchel/binaries
cp target/debug/pactd    ../satchel/binaries/pactd-<target-triple>
cp target/debug/pact-cli ../satchel/binaries/pact-cli-<target-triple>
```

## Coins

All supported coins, their chain parameters, default Electrum servers, icons
and confirmation depths are defined in `satchel/coins.toml`. A coin can be
switched off with `disabled_coins = [...]` at the top of that file.

## Tests with real nodes (regtest)

`tools/pep-regtest/` runs complete PEP ↔ LTC swaps against real `pepecoind` and
`litecoind` regtest nodes, including a full swap through `pactd` with ElectrumX
and an automatic-refund scenario. See [tools/pep-regtest/README.md](../tools/pep-regtest/README.md).

## Checking the public Electrum servers

```sh
cd pact
cargo run -p libswap --example electrum_probe -- pep --all          # TLS, protocol, genesis
cargo run -p libswap --example electrum_probe -- pep --history <address>   # wallet-sync calls
```

The same checks run on GitHub: *Actions → PEP Electrum Probe* (optionally with an
address for the wallet-sync diagnosis).

## GitHub Actions

| Workflow | What it does |
|----------|--------------|
| `ci.yml` | Engine, app shell, interface and end-to-end tests |
| `pep.yml` | Vendored crates, PEP ↔ LTC regtest swaps with the real swap code |
| `pep-probe.yml` | Checks the shipped Electrum servers |
| `pep-build.yml` | Test installers for macOS, Windows and Linux (manual start) |
| `release.yml` | Official release, only from a version tag |
