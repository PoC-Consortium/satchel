# Satchel

Trustless, peer-to-peer trading for cryptocurrencies via atomic swaps. No
exchanges, no custody, no fees, no matching engine — a protocol, relays, and a
desktop app. Keys never leave your machine; what's hosted sees only signed
offers and encrypted blobs.

Swap directly with a counterparty: the chain enforces the deal, so neither side
can cheat and no third party ever holds your coins. The engine ships five coin
packs — **BTCX** (Bitcoin-PoCX), **BTC**, **LTC**, **DOGE** and **PEP**
(Pepecoin); the Satchel app shows BTCX, BTC and LTC by default, tradeable in
any combination; Dogecoin and Pepecoin can be shown with the expert option
**Show all coins** (Settings → Coins).

Coins are data, not code: each is a **coin pack** under [`coins/`](coins/), and a
pack you add yourself loads as an unofficial coin. The app can be built under
another name and look as a **brand** under [`brands/`](brands/); a brand also
picks which shipped coins its app shows by default (users can show all of
them) and may reword the interface per language, and every brand trades on
the same network. See
[Adding Coins and Brands](docs/wiki/Adding-Coins-and-Brands.md).

- Handbooks: [docs/handbook-pact/](docs/handbook-pact/) (developers & integrators) and [docs/handbook-satchel/](docs/handbook-satchel/) (users)
- Plan: [docs/TRADING_ROADMAP.md](docs/TRADING_ROADMAP.md)
- Protocol spec: [spec/](spec/)

> **Status:** live. Both swap protocols — v1 (hash-locked HTLC) and v2
> (Taproot/MuSig2 adaptor) — are reviewed and running on mainnet. The maker
> chooses per offer: v1 ("Standard") is the default, and v2 ("Private") can be
> picked instead whenever both coins have Taproot (BTCX, BTC, LTC — every
> pair the Satchel app shows by default). Pairs that include Dogecoin or
> Pepecoin (no SegWit, no Taproot; hidden in Satchel by default) run v1 only,
> as P2SH-wrapped
> HTLCs.

## How it works

Three moving parts, with a hard wall between them:

```
  ┌─────────────────────────────┐         ┌──────────────────────────┐
  │  Your machine               │         │  Hosted (untrusted)      │
  │                             │         │                          │
  │  Satchel (desktop GUI)      │ signed  │  Nostr relays            │
  │      │ JSON-RPC (loopback)  │ offers  │   (default transport)    │
  │      ▼                      │   +     │                          │
  │  pactd (swap engine)────────┼────────►│  ...or a Corkboard       │
  │      │ owns BIP39 seed,     │ sealed  │   instance               │
  │      │ keys, refunds        │  blobs  │   (self-hostable)        │
  │      ▼                      │         │                          │
  │  Coin nodes or Electrum     │         └──────────────────────────┘
  └─────────────────────────────┘
```

1. **Pact** (the engine) runs locally, holds your keys, builds and watches the
   swap transactions, and auto-refunds if a counterparty walks away. It reaches
   each coin through your own node or through Electrum servers, your choice
   per coin (Dogecoin and Pepecoin: Electrum only).
2. A **transport** carries identity-signed offers and forwards encrypted
   coordination blobs. It never matches, executes, custodies, or charges, and
   operators see ciphertext only. Satchel speaks two, side by side:
   **Nostr relays** (the default — censorship-resistant, nothing to run) and
   **Corkboard** (a self-hostable noticeboard for communities that want their
   own).
3. **Satchel** (the desktop app) is the face — it renders the engine's RPC,
   manages seeds, and hosts the per-coin wallets: every coin card can send and
   receive, and Electrum-connected (nodeless) coins keep the wallet on the
   Pact seed — no node required.

Naming theme: the village market square. A **pact** is the trustless deal,
posted on the **corkboard**, settled into your **satchel**. Deliberately no
"exchange" / "DEX" branding.

## Components

| Folder | Name | What it is |
|--------|------|------------|
| [`spec/`](spec/) | — | Atomic-swap protocol spec (v1 HTLC + v2 adaptor) and deterministic test vectors, written so third parties can implement independently. |
| [`pact-proto/`](pact-proto/) | — | Wire format + crypto primitives: signed envelopes, canonical JSON, BIP340, recipient-sealed relay blobs (`PACTSEALED1`), private-offer slips. |
| [`pact-nostr/`](pact-nostr/) | — | Maps Pact envelopes ↔ Nostr events (public offer adverts kind `31510`, gift-wrapped relay messages kind `1059`). Pure mapping + crypto, no relay I/O. |
| [`pact/`](pact/) | **Pact** | The swap engine (Rust workspace): `libswap` (HTLC/adaptor logic + state machine), `pact-coins` (the coin registry), `pactd` (local JSON-RPC daemon, SQLite, auto-refund + RBF fee-bump scheduler), `pact-cli` (thin RPC client). |
| [`coins/`](coins/) | — | Coin packs: one folder per coin (`coin.toml` + icon). The shipped ones are embedded into engine and app at compile time by the [`coin-packs/`](coin-packs/) crate; which of them an app shows by default is its brand's choice. See [`coins/README.md`](coins/README.md). |
| [`brands/`](brands/) | — | Brand profiles: one folder per face of the app, picked at build time with `SATCHEL_BRAND` (default `satchel`), including the list of shipped coins it shows by default (Satchel: btcx, btc, ltc; users can show all) and optional interface wording per language. `pactd` carries no brand. See [`brands/README.md`](brands/README.md). |
| [`brand/`](brand/) | — | Small build-script crate that reads the selected brand's `brand.json` and hands it to the app and `pact-cli` as compile-time values; its tests validate every brand and keep the engine brand-free. |
| [`corkboard/`](corkboard/) | **Corkboard** | Self-hostable order board: a single axum + SQLite binary that stores signed offers and blind-relays encrypted blobs. The alternative transport to Nostr (Bisq-style, many operators). |
| [`satchel/`](satchel/) | **Satchel** | Desktop app (Tauri shell + React/Vite/TypeScript/MUI frontend). Bundles and supervises `pactd`; per-coin wallet cards with send/receive. Owns the GUI, never the swap logic. |
| [`crier/`](crier/) | — | Read-only Discord/Telegram bot that announces the public order book from the Nostr relays (`/book`, `/top`, `/status`). Holds no funds and no identity. See [`crier/README.md`](crier/README.md). |
| [`tools/`](tools/) | — | Dev tooling (`relay-prober` for Nostr relay eligibility). |
| [`docs/`](docs/) | — | The **Pact** and **Satchel** handbooks (Markdown → PDF), the GitHub **wiki** pages (staged for `satchel.wiki.git`), and the product roadmap. |

## Building

Everything is Rust (cargo); Satchel's frontend adds a Node/Vite layer.

### Prerequisites

- **Rust** (stable) + cargo.
- For Satchel: **Node ≥ 18 + npm** and the **Tauri CLI**
  (`cargo install tauri-cli --version "^2"`), plus a WebView2 runtime
  (ships with current Windows).
- For the end-to-end harness: **Python 3** and a `bitcoin-pocx` build for
  regtest.

### Engine — Pact

```sh
cd pact
cargo build && cargo test            # unit + protocol-vector tests (v1 + v2)
cd harness
python test_runner.py                # the full regtest e2e set
python tests/swap_v1.py              # BTCX↔BTC v1 scenarios only
python tests/swap_v2_adaptor.py      # v2 adaptor scenarios only
```

Run the daemon and drive it with the CLI:

```sh
cargo run -p pactd -- --coin btcx=<rpc-url> --coin btc=<rpc-or-electrum-url>
cargo run -p pact-cli -- getinfo
```

### Transport

The default transport is **Nostr** — no infrastructure to run; point Satchel at
relays and go. Communities that prefer their own noticeboard can self-host
**Corkboard**:

```sh
cd corkboard
cargo run -- --listen 127.0.0.1:9780 --db corkboard.sqlite
```

### Desktop app — Satchel

```sh
cd satchel
cargo tauri dev          # hot-reload dev loop (Vite on 127.0.0.1:5173)
```

For a production build:

```sh
cd satchel/ui && npm install && npm run build   # → ui/dist
cd ..        && cargo tauri build               # full bundle
#            or cargo build                       (plain executable, bundling off)
```

> `tauri::generate_context!()` embeds `ui/dist` at **compile time**, so a plain
> `cargo build`/`cargo run` needs `ui/dist` to exist first — run the frontend
> build, or use `cargo tauri dev` (which serves Vite directly). See
> [`satchel/README.md`](satchel/README.md) for build notes and a manual
> click-through.

To build another brand, set `SATCHEL_BRAND=<name>`, run
`node brands/tauri-config.mjs <name>` and pass
`--config tauri.brand.conf.json` to `cargo tauri build`
(see [`brands/README.md`](brands/README.md)).

### One-shot regtest playground

```sh
cd pact/harness
python -m play                                 # regtest nodes + Corkboard + headless
                                               # counterparties, then launches Satchel
python -m play --board nostr                   # same, but over a local Nostr relay
                                               # (no board)
python -m play --board nostr --btcx nodeless   # Nostr + nodeless: wallets on the Pact
                                               # seed via local electrs (LTC as the
                                               # one local-node coin)
```

One entrypoint builds and brings up the whole stack, then blocks on the Satchel
window — close it and everything is torn down automatically (`python -m play
--down` force-tears a stale run; teardown is PID/port-only).

## Technology

Rust across all components (Tauri for Satchel, whose frontend is React + Vite +
TypeScript + MUI). Core engine crates: `rust-bitcoin`, `rust-miniscript`,
`bdk`, `electrum-client`, `musig2` (v2 adaptor swaps).

## License

See [LICENSE](LICENSE).
