# Architecture

Satchel is a small stack of components with **one hard wall** between your machine and anything hosted. Everything that touches keys, seeds, and refunds runs locally; the transports only ever see signed offers and sealed ciphertext.

## Components

| Folder | Name | What it is |
|---|---|---|
| `spec/` | — | The atomic-swap protocol spec (v1 HTLC + v2 adaptor) and deterministic test vectors, written so third parties can implement independently. |
| `pact-proto/` | — | Wire format + crypto primitives: signed envelopes, canonical JSON, BIP340 signing, recipient-sealed relay blobs (`PACTSEALED1`), private-offer slips. |
| `pact-nostr/` | — | Pure mapping between Pact envelopes and Nostr events (public offers kind `31510`, gift-wrapped messages kind `1059`). No relay I/O of its own. |
| `pact/` | **Pact** | The swap engine (Rust workspace): `libswap` (HTLC/adaptor logic + state machine), `pact-coins` (`pact/coins`: the coin registry — definitions, capability flags, fingerprint, pack reader), `pactd` (local JSON-RPC daemon, SQLite, auto-refund + fee-bump scheduler), `pact-cli` (thin RPC client). |
| `coins/` | — | The **coin packs**: one folder per coin (`coin.toml` + icon); `index.toml` lists the shipped ones. |
| `coin-packs/` | — | Crate that embeds the shipped packs at compile time and loads user-dropped (unofficial) packs; used by both the engine and the app. |
| `brands/`, `brand/` | — | **Brand profiles**: one folder per face (`brand.json`, logo, icons, optional `wording/` with the brand's own interface texts) and the small crate that reads the selected one at build time. |
| `corkboard/` | **Corkboard** | Self-hostable order board: a single axum + SQLite binary that stores signed offers and blind-relays sealed blobs. The alternative transport to Nostr. |
| `crier/` | — | Read-only Discord/Telegram bot that announces the public order book from the Nostr relays. Holds no funds and no identity; not part of the swap path. |
| `satchel/` | **Satchel** | Desktop app (Tauri shell + React/Vite/TypeScript/MUI). Bundles and supervises `pactd`, manages seeds, offers per-coin wallet cards (balances, send/receive; activity for Electrum coins). Owns the GUI, never the swap logic. |

## The trust boundary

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

The wall is concrete, not aspirational:

- **Keys, the BIP39 seed, and refund transactions never leave `pactd`.** The engine derives all swap keys from the seed, signs everything locally, and broadcasts refunds itself.
- **Each coin is reached your way.** Per coin, `pactd` talks either to your own node (Core RPC; the node's wallet funds swaps) or to Electrum servers (the wallet then lives on the Pact seed, and on mainnet at least two servers cross-check each other). Dogecoin and Pepecoin are Electrum-only.
- **The transports are blind.** They carry identity-signed *offers* (intentionally public) and forward *sealed* coordination blobs. Operators see only ciphertext — there is no plaintext downgrade. A relay can withhold a message but cannot read or alter it, and cannot touch funds (timelocks protect those).
- **The RPC is loopback-only.** `pactd` refuses to bind to a non-loopback address; Satchel's webview never even sees the RPC cookie — it talks through a single in-process proxy.

## Coins and brands are data

- **A coin is a pack, not code.** The five shipped packs (btcx, btc, ltc, doge, pep) are compiled into `pactd` and Satchel, so every client of a release holds identical definitions (the Satchel app shows btcx, btc and ltc of them by default — see the next point). A pack folder a user drops in is loaded at startup as an **unofficial** coin and can never replace a shipped one. Each coin has a **fingerprint** that travels in offers and handshakes; clients whose definitions differ refuse each other.
- **A brand is a face, not a network.** The build picks one brand with `SATCHEL_BRAND` (default `satchel`): name, window title, app identifier (= data folder), engine RPC ports, update source, theme colours, optionally its own interface wording per language (`wording/<language>.json`), and optionally which shipped coins it shows by default — the Satchel brand lists btcx, btc and ltc, so Dogecoin and Pepecoin stay hidden there until the user switches on **Show all coins** (**Settings → Coins → Expert options**). A brand's coin list is a default, not a lock. A brand cannot change relays, board ids, wire epochs or coin parameters. **`pactd` is built without any brand** (the `brand` crate's test `the_swap_engine_carries_no_brand` keeps it that way), so every face trades on the same network with everyone else.

Details: [Configuring Coins](Configuring-Coins) · [Adding Coins and Brands](Adding-Coins-and-Brands).

For the full treatment, see the **Pact Developer Handbook**, chapter *Architecture & Trust Boundaries* — <https://github.com/PoC-Consortium/satchel/tree/master/docs/handbook-pact>. Related: [Security Model](Security-Model) · [Transports](Transports).
