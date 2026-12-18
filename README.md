# PEP-DEX

**Swap Pepecoin (PEP) directly with other people — no exchange, no account, no middleman.**

PEP-DEX is a free desktop app for trustless atomic swaps between **Pepecoin** and
**Bitcoin (BTC)**, **Litecoin (LTC)** and **Dogecoin (DOGE)**. Two people trade
coin for coin; the blockchains enforce the deal, so neither side can cheat and
nobody in between ever holds your coins — not even PEP-DEX.

> **Status: test phase.** PEP-DEX is new. Only use amounts you can afford to
> lose until an external security review and the first official release are
> done.

## Supported pairs

| Pair | How it is secured |
|------|-------------------|
| PEP ↔ LTC | Hash-time-locked contract (HTLC) on both chains |
| PEP ↔ BTC | Hash-time-locked contract (HTLC) on both chains |
| PEP ↔ DOGE | Hash-time-locked contract (HTLC) on both chains |

Pepecoin and Dogecoin have no SegWit, so their side of a swap uses classic
P2SH scripts. Both are merge-mined (AuxPoW); PEP-DEX understands their block
headers natively.

## Download

Test builds for **macOS (Apple Silicon and Intel)**, **Windows** and **Linux**
are built automatically by GitHub Actions:

1. Open [Actions → PEP-DEX Build](../../actions/workflows/pep-build.yml) and pick the newest green run.
2. Scroll down to **Artifacts** and download the file for your computer.
3. Unzip it and install.

The builds are not code-signed yet:

- **macOS:** on first start, open *System Settings → Privacy & Security* and click **Open Anyway**.
- **Windows:** in the blue SmartScreen box click **More info → Run anyway**.

Every build comes with a `SHA256SUMS` file and a GitHub build-provenance attestation.

## How a swap works

1. **Find an offer.** Choose what you give and what you want; PEP-DEX shows the
   best offers from the marketplace. Take one, or post your own.
2. **Both sides lock their coins** in a time-locked contract on their own chain.
   Only the agreed partner can claim it.
3. **The swap completes.** Claiming one side reveals the secret that unlocks
   the other — it happens completely or not at all.
4. **Safety net.** If anything goes wrong, each side gets its coins back
   automatically once the safety time has passed.

A swap usually takes 1–2 hours, because every step waits for blockchain
confirmations (Pepecoin and Dogecoin: 20 confirmations, about 20 minutes).

## What you should know

- **Non-custodial.** Your keys are created and stored on your computer. No
  server, service or feature of PEP-DEX ever holds coins or keys.
- **Your 12 words are the master key.** Write them on paper and never share
  them. With them you can restore your PEP-DEX wallet on another computer.
- **No node needed.** PEP-DEX connects to public community Electrum servers;
  every server is checked against the coin's genesis block first. You can add
  your own servers or node in the coin settings.
- **No fees from PEP-DEX.** You only pay the normal network fees of the two
  blockchains, shown before every swap.
- **Public offers** travel over Nostr relays as signed messages; private offers
  can be handed to a friend as a code.
- **Keep it light.** The built-in wallet is meant for coins you want to swap.
  Keep savings in your own wallet.

## Architecture

```
  Your computer                                Internet (untrusted)
  ┌──────────────────────────────┐            ┌─────────────────────────┐
  │  PEP-DEX app (window)        │  signed    │  Nostr relays           │
  │        │ local JSON-RPC      │  offers +  │  (offer marketplace)    │
  │        ▼                     │  sealed    │                         │
  │  pactd (swap engine)  ───────┼──messages─►│                         │
  │   keys, swaps, refunds       │            ├─────────────────────────┤
  │        │                     │            │  Electrum servers       │
  │        └─────────────────────┼───────────►│  (PEP, LTC, BTC, DOGE)  │
  └──────────────────────────────┘            └─────────────────────────┘
```

- **pactd** — the swap engine. Holds the keys, builds and watches the swap
  transactions, and refunds automatically if a counterparty walks away.
- **PEP-DEX app** — the desktop window (Tauri + React). It only displays what
  the engine reports; it never contains swap logic.
- **Relays and Electrum servers** only see signed offers, encrypted messages and
  public blockchain data. They cannot move or block your coins.

## For developers

Build instructions, tests and the regtest test setup with real Pepecoin and
Litecoin nodes are in [docs/BUILDING.md](docs/BUILDING.md). Project plan and
status: [docs/PEP-PLAN.md](docs/PEP-PLAN.md) and
[docs/RELEASE-CHECKLIST.md](docs/RELEASE-CHECKLIST.md).

## Community

PEP-DEX is a community project for the Pepecoin ecosystem. It is not the
official Pepecoin website ([pepecoin.com](https://pepecoin.com)) and has no
affiliation with Matt Furie.

## License

MIT — see [LICENSE](LICENSE).
