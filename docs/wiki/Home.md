# Satchel

**Trustless, peer-to-peer trading for cryptocurrencies via atomic swaps.** No exchange, no custody, no fees, no matching engine — just a protocol, some relays, and a desktop app. **Pact** is the swap engine; **Satchel** is the desktop app; **Corkboard** and **Nostr** are the transports that carry offers. Keys never leave your machine, the chain enforces the deal, and whatever is hosted sees only signed offers and encrypted blobs. The engine ships five coin packs — **BTCX** (Bitcoin-PoCX), **BTC**, **LTC**, **DOGE** and **PEP** (Pepecoin); the Satchel app shows **BTCX, BTC and LTC** by default, and any two of them make a tradeable pair; Dogecoin and Pepecoin are hidden until you switch on **Show all coins** under **Settings → Coins → Expert options**.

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

> **Status** — live. v1 (hash-locked HTLC) and v2 (Taproot/MuSig2 adaptor) are **reviewed and running on mainnet**. As with any self-custody software, you alone hold your keys — keep your recovery phrase safe.
>
> *These docs were verified against commit `ffe1b0a`.*

> **Upgrading** — from v1.0.x to v1.1.0 there is no flag day: the wire epochs are unchanged (v1 = 2, v2 = 3), swaps in flight carry on, and both versions trade BTCX, BTC and LTC with each other. Every offer and handshake message carries its protocol's **wire epoch**, and incompatible peers are refused up-front — an offer from a release with a different epoch is not shown on the board at all, and a mixed-version take or handshake is rejected with a clear reason — so nothing fails mid-swap. The single `coins.toml` of earlier releases is gone: a coin you had added there (or through `pactd --coins-file`) has to be added again as a coin pack (see [Adding Coins and Brands](Adding-Coins-and-Brands)).

> **New in v1.1.0** — a feature release on the **unchanged wire** (epochs still v1 = 2, v2 = 3). The engine gains **Dogecoin and Pepecoin** as shipped coin packs alongside BTCX, BTC and LTC: both connect through Electrum servers only and swap as v1 HTLCs wrapped in P2SH (no SegWit, so no v2). The Satchel app keeps showing BTCX, BTC and LTC by default; the two new coins appear once you switch on **Show all coins** under **Settings → Coins → Expert options** (off by default; they are less tested there, so start with small amounts), in brands that list them, and in a hand-run `pactd`. Coins are now **coin packs** (one folder per coin; your own pack loads as an **Unofficial** coin), and offers and handshakes carry a **coin fingerprint** so two clients with differing definitions of a coin refuse each other before funds move. The app can be built under another **brand** — a different face on the same network, with its own default choice of which shipped coins to show and, if it wants, its own interface wording per language. In Satchel: a **Connect all via Electrum** button in coin setup, a QR code on receive, one fee total line, and plain-language errors. v1.0.1 and v1.1.0 trade BTCX/BTC/LTC with each other; DOGE and PEP need v1.1.0 or later on both sides.

## Start here

| You want to… | Go to |
|---|---|
| Understand what this is and how the pieces fit | [Architecture](Architecture) · [How Atomic Swaps Work](How-Atomic-Swaps-Work) |
| Know what's safe and what's trusted | [Security Model](Security-Model) |
| Install Satchel and make your first swap | [Getting Started](Getting-Started) · [Satchel User Guide](Satchel-User-Guide) |
| Connect coins | [Configuring Coins](Configuring-Coins) |
| Add a coin pack or build your own brand | [Adding Coins and Brands](Adding-Coins-and-Brands) |
| Trade off-market with a friend | [Private Offers](Private-Offers) |
| Run the engine and drive it yourself | [Running pactd](Running-pactd) · [pact-cli](pact-cli) · [JSON-RPC API](JSON-RPC-API) |
| Host your own board | [Self-Hosting a Corkboard](Self-Hosting-Corkboard) |
| Build from source | [Building from Source](Building-from-Source) |
| Look up a term or a common question | [Glossary](Glossary) · [FAQ](FAQ) |

**The deep docs** (everything the wiki only summarizes):

- **Users → the Satchel User Handbook:** <https://github.com/PoC-Consortium/satchel/tree/master/docs/handbook-satchel>
- **Developers / integrators / operators → the Pact Developer Handbook:** <https://github.com/PoC-Consortium/satchel/tree/master/docs/handbook-pact>

The naming theme is the village market square: a **pact** is the trustless deal, posted on the **corkboard**, settled into your **satchel**. Deliberately no "exchange" / "DEX" branding.
