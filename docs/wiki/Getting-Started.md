# Getting Started

Two fast paths: one for people who just want to trade, one for developers who want to run the engine. Pick yours.

> **Status** — live; v1 (HTLC) and v2 (Taproot/MuSig2 adaptor) are reviewed and running on mainnet. You alone hold your keys.

## For users (the desktop app)

1. **Download Satchel.** Grab the bundle for your OS from the [releases page](https://github.com/PoC-Consortium/satchel/releases) and launch it. Assets are named `Satchel-<version>-<OS>-<Arch>`: Windows ships an NSIS installer **`Satchel-<version>-Windows-x64-Setup.exe`** and an **`.msi`**, macOS a **`.dmg`** (Apple Silicon and Intel), and Linux **`.AppImage`**, **`.deb`**, and **`.rpm`** builds. The app bundles and supervises the swap engine for you — there is nothing else to install. The picker in the header offers **26 languages**.
2. **Create a merchant + seed.** On first run, Satchel walks you through creating a *merchant* (one trading identity = one seed = one data dir). Write down the recovery phrase, then choose **No passphrase** (simplest) or **Encrypt** (a passphrase you'll type each session). The merchant only comes into existence when you confirm the final step — cancelling the wizard earlier leaves nothing behind.
3. **Connect at least two coins.** Browsing the board works out of the box, but **trading needs two live coins** (e.g. BTCX and BTC). Satchel shows three coins by default: **BTCX, BTC and LTC**. The quickest way is the **Connect all via Electrum** button in the coin-setup dialog ("No node needed: connects every coin that has public servers."): it checks every not-yet-connected coin Satchel shows against its shipped servers, then saves them, with the wallets on your Pact seed. Nothing connects until you press it. Or set coins up one by one: choose **your own node** (point Satchel at its RPC) or **Electrum servers** (no node — the wallet lives on your Pact seed) and let it validate the connection. The engine also carries Dogecoin and Pepecoin, which Satchel hides by default: to set them up and trade them too, switch on **Show all coins** under **Settings → Coins → Expert options** (they are less tested in Satchel, so start with small amounts). See [Configuring Coins](Configuring-Coins).
   - *Just looking?* Skip coin setup — you land straight in the app and can read the whole board with zero coins configured. Posting, taking, and funding stay gated until two coins are live.
4. **Browse the Corkboard.** The board is a two-sided order-book ladder of open offers. Pick a price level, read the terms (amounts, safety timelocks, swap type).
5. **Take an offer.** Confirm the dialog and the engine drives the swap to completion, auto-refunding if the counterparty walks away. Follow progress on the **Swaps** page and the active-swaps dock.

Full walkthrough: the **Satchel User Handbook** — <https://github.com/PoC-Consortium/satchel/tree/master/docs/handbook-satchel>. See also [Satchel User Guide](Satchel-User-Guide), [Configuring Coins](Configuring-Coins), and [Private Offers](Private-Offers).

## For developers (the engine)

```sh
cd pact
cargo build && cargo test            # unit + protocol-vector tests (v1 + v2)

# run the daemon on regtest and drive it with the CLI
cargo run -p pactd -- --network regtest \
  --coin btcx=<rpc-url> --coin btc=<rpc-or-electrum-url>
cargo run -p pact-cli -- getinfo

# end-to-end on regtest
cd harness
python test_runner.py                # the full e2e set
python tests/swap_v1.py              # BTCX↔BTC v1 scenarios only
python tests/swap_v2_adaptor.py      # v2 adaptor scenarios only
python tests/dogefam.py              # Dogecoin/Pepecoin (P2SH) scenarios; needs
                                     # their nodes + ElectrumX, see harness/README.md
```

One-shot regtest playground (regtest nodes + headless counterparties + Satchel):

```sh
cd pact/harness
python -m play                                 # over a Corkboard
python -m play --board nostr                   # over a local Nostr relay
python -m play --board nostr --btcx nodeless   # Nostr + nodeless: wallets on the
                                               # Pact seed via local electrs (LTC
                                               # rides along as the one local-node coin)
```

One flag-composed entrypoint builds the whole stack, brings it up, and blocks on the Satchel window — close it and everything tears down (`python -m play --down` force-tears a stale run).

Details: [Running pactd](Running-pactd) · [pact-cli](pact-cli) · [JSON-RPC API](JSON-RPC-API) · [Building from Source](Building-from-Source). Deep reference is the **Pact Developer Handbook** — <https://github.com/PoC-Consortium/satchel/tree/master/docs/handbook-pact>.
