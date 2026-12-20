# Building from Source

Pact is a Rust workspace. Building the engine and running its tests needs only
the Rust toolchain; running the full end-to-end harness additionally needs
Python 3 and a regtest `bitcoin-pocx` build. This chapter covers building the
engine, running the test suites, building the Corkboard transport, and where the
binaries land.

## Prerequisites

- **Rust** (stable) with `cargo`. The whole engine — `libswap`, `pactd`, and
  `pact-cli` — builds with a standard stable toolchain; no nightly features are
  required.
- **Python 3**, for the end-to-end harness scripts under `pact/harness/`.
- A **`bitcoin-pocx` build** providing the regtest BTCX and BTC nodes the
  harness spins up. The harness drives real `bitcoind`-shaped nodes on regtest;
  it does not mock the chain. Individual suites need more: the Dogecoin-family
  suite needs `dogecoind`, `pepecoind` and ElectrumX (see the chapter "Testing
  & the Regtest Harness").

> **Note** — The desktop app **Satchel** adds a Node/npm + Tauri toolchain on
> top of this. That build is covered in the *Satchel User Handbook*; this
> handbook concerns the engine and its transports only.

## Building and testing the engine

From the `pact/` directory:

```sh
cd pact
cargo build          # build pact-coins, libswap, pactd, pact-cli
cargo test           # unit tests + protocol-vector tests (v1 + v2)
```

### What is fixed at compile time

- **The shipped coins.** The `coin-packs` crate (repository root, a path
  dependency of `pact-coins`) has a `build.rs` that reads `coins/index.toml`
  and embeds every listed `coins/<id>/coin.toml` and icon into the binary. To
  ship another coin, add its folder and its id to `index.toml` and rebuild;
  the pack tests in `coin-packs` and `pact-coins` check that it parses. Coins
  added at runtime with `--coins-dir` need no build but load as unofficial.
- **The brand, for `pact-cli` only.** `pact-cli` reads the brand profile
  selected by the `SATCHEL_BRAND` environment variable (default `satchel`,
  i.e. `brands/satchel/brand.json`) so it can find that app's managed daemon:
  the app identifier and the per-network RPC ports. `pactd` and `libswap`
  are brand-free and build identically whatever the variable says. Building
  the branded desktop app is described in `brands/README.md`.

`cargo test` runs the unit tests across the workspace and the deterministic
**protocol-vector** tests. Those vector tests
(`pact/libswap/tests/vectors.rs` for v1 and `vectors_v2.rs` for v2) pin the
on-chain construction against the JSON vectors in `spec/vectors/`
(`htlc_v1.json`, `htlc_v2.json`). If you change anything that touches script
construction, key derivation, or the adaptor mechanism, these are the tests that
must stay green.

## Running the end-to-end harness

The harness performs complete swaps on regtest against real nodes — the highest-fidelity
check that the engine works end to end. Continuing from `pact/`:

```sh
cd harness
python test_runner.py                    # every suite (the full e2e set)
python tests/swap_v1.py                  # BTCX↔BTC v1 (HTLC) scenarios only
python tests/swap_v2_adaptor.py          # v2 (Taproot/MuSig2 adaptor) scenarios
```

`tests/swap_v1.py` exercises the v1 flow: the manual two-CLI happy path, refund
(including premature- and late-reveal negatives), the daemon autopilot
(scheduler-driven auto-redeem and RBF fee-bump, and auto-refund on both sides),
chain-watched funding, balance validation, encrypted-seed create/import, coin
setup, and the Corkboard, Nostr-relay, and private-offer flows (the seed-only
rescue matrix sits beside it in `tests/swap_v1_rescue.py`).

`tests/swap_v2_adaptor.py` exercises the v2 flow: the happy path, the single-key
CLTV-tapleaf refund and its fee-bump, the CPFP redeem-bump (on BTC and on
litecoind), the reveal depth-gate, and the v2 Corkboard flow.

> **Tip** — All suites share `framework/node.py`'s `Harness`, which always
> brings up BTCX and BTC nodes and only adds an LTC node when constructed with
> `Harness(with_ltc=True)`. The harness uses `setmocktime` to advance median
> time on both chains, so timelock-dependent paths (refund, deadline gates) can
> be tested deterministically without waiting in real time. Each scenario gets
> a fresh stack, restored from a funded-datadir cache — see the chapter
> "Testing & the Regtest Harness".

## Building Corkboard

Corkboard is the self-hostable transport — a single `axum` + SQLite/Postgres
binary that stores signed offers and blind-relays sealed blobs. Build and run it
from its own directory:

```sh
cd corkboard
cargo build
cargo run -- --listen 127.0.0.1:9780 --db corkboard.sqlite
```

Its default listen address is `127.0.0.1:9780`. Corkboard is optional: the
default transport is **Nostr**, which needs no infrastructure — you simply point
`pactd` at relays. See the transports part of this handbook for how to wire each
one.

## Where the binaries land

`cargo build` produces unoptimised binaries under the workspace `target/debug/`
directory; `cargo build --release` produces optimised ones under
`target/release/`. From the `pact/` workspace you get `pactd` and `pact-cli`;
from `corkboard/` you get the `corkboard` binary. You can run any of them in
place with `cargo run -p <crate> -- <args>` without copying the binary out — for
example:

```sh
cargo run -p pactd -- --data-dir ./data --coin btcx=<rpc-url> --coin btc=<rpc-or-electrum-url>
cargo run -p pact-cli -- --data-dir ./data getinfo
```

Both default to `--network regtest`. Started like this on an empty directory,
the daemon runs in the flat layout with **no seed yet**: add `--auto-init`, or
call `createseed` / `importseed` once it is up.

The next chapter, *Running pactd*, covers the daemon's full command line, RPC
authentication, and the scheduler in detail.
