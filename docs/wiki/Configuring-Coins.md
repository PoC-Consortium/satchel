# Configuring Coins

A *coin* in Pact is a chain the engine can swap on. The engine ships five coin packs — **btcx** (Bitcoin-PoCX), **btc** (Bitcoin), **ltc** (Litecoin), **doge** (Dogecoin) and **pep** (Pepecoin); the Satchel app shows BTCX, BTC and LTC by default; Dogecoin and Pepecoin appear once the user switches on **Show all coins** (**Settings → Coins → Expert options**), or in a brand that lists them (a hand-run `pactd` knows all five). More coins can be added without recompiling. To trade you connect each coin either to **your own node** (Core RPC) or to **Electrum servers** (nodeless: the wallet lives on the Pact seed; Dogecoin and Pepecoin connect this way only), and tradeable *pairs* are derived automatically from which coins are live and what they support.

For the full details see both handbooks: **Pact** <https://github.com/PoC-Consortium/satchel/tree/master/docs/handbook-pact> and **Satchel** <https://github.com/PoC-Consortium/satchel/tree/master/docs/handbook-satchel>.

## Coin packs

Every coin is a **coin pack**: a folder `coins/<coin_id>/` with a `coin.toml` and an icon. The five shipped packs are listed in `coins/index.toml` and embedded in both pactd and Satchel at compile time, so every client of a release holds identical definitions. Which of them an app shows *by default* is its brand's choice (`coins` in `brand.json`): Satchel lists `btcx`, `btc` and `ltc`, so **doge** and **pep** do not appear in its coin setup, first-run dialog, wallets, pair list or noticeboard until the user switches on **Show all coins** in the **Expert options** card at the bottom of **Settings → Coins**. The switch is off by default, takes effect without a restart and is stored as `all_coins` with the other UI preferences in `satchel.json`; switching it off hides the coins again, and a hidden coin that was connected stays configured in the engine. The card appears only in an app whose brand hides coins. A brand's list is therefore a default, not a lock.

To add another Bitcoin-Core-compatible coin without a new build, drop a pack folder into the `coins` folder next to Satchel's `satchel.json` (hand-run engine: `pactd --coins-dir <folder>`) and restart. The coin appears labelled **Unofficial**: only you vouch for its definition, and you can only trade it with someone who added the same pack. A pack whose id collides with a shipped coin is ignored (a pack can never replace a shipped coin), and a pack that does not parse is skipped without affecting the others. Before any funds move the engine checks the coin's `genesis_hash` against the connected backend, so a pack pointing at the wrong chain fails the connection check — but that check does not vouch for the other values in the pack.

A pack is read by both pactd (chain facts) and Satchel (connection defaults + icon). The format is described in [`coins/README.md`](https://github.com/PoC-Consortium/satchel/blob/master/coins/README.md); for a walkthrough see [Adding Coins and Brands](Adding-Coins-and-Brands).

> **Coin fingerprint** — every coin has a fingerprint: a short digest of what two traders must agree on — coin id, network, genesis hash, decimals, the three capabilities and `locktime_skew_secs`. Offers and swap handshakes carry it, and a client drops an offer or aborts a swap whose fingerprint differs from its own. Changing one of those fields in a pack therefore cuts the coin off from everyone on the old pack; fees, dust, confirmations, address prefixes, names and servers can change freely. `pact-cli listcoins` shows it; the formula is in `spec/protocol.md` §15.

> **Per-coin minimum feerate** — each `[<network>]` table takes an optional **`min_feerate_sat_vb`** (decimal sat/vB, e.g. `0.1`; default `0.1`). pactd floors every feerate at it, so chains with a higher wallet floor still fund. The bundled **ltc** ships `10` on all networks (litecoind's `-mintxfee`, exposed by no RPC); the built-in **btc**/**btcx** floor at `0.1` (Core 30+ relays it); **doge** and **pep** ship `1000` (0.01 coin per kB) plus a flat dust floor of 0.01 coin (`dust_floor_sat`). Estimator/preset-driven rates additionally never go below `1` sat/vB (the miner-revenue floor) — only an explicitly user-chosen Custom rate may price between the coin floor and `1`.

## Connecting a coin

### pactd flag form

Point each coin at a node backend with `--coin`:

```sh
pactd --coin btcx=http://__cookie__:<hex>@127.0.0.1:19443/wallet/alice \
      --coin btc=http://__cookie__:<hex>@127.0.0.1:19543/wallet/alice
```

With an `http://` first URL, that wallet-qualified Core-RPC primary funds swaps and extra comma-separated URLs may be Electrum (`tcp://`/`ssl://`) chain views. An **Electrum-only list** (no `http://`) flips the coin to **nodeless**: a bdk wallet on the Pact seed (BIP-86 on Taproot chains, BIP-84 on SegWit-only chains, BIP-44 P2PKH on chains with neither, such as Dogecoin and Pepecoin) serves all wallet operations over the first server, the rest are cross-checking chain views — **mainnet requires ≥ 2** — and every server passes a capability handshake (protocol 1.4+, genesis match, pruned servers refused). The coin id must exist in the registry; the last `--coin` for a given id wins. **doge** and **pep** take Electrum lists only: their nodes are Bitcoin Core 0.14 forks whose RPC lacks what the node-wallet connection needs.

### Multiple Electrum servers & failover

A nodeless coin's server list runs as an **active set**: one **wallet home** (the bdk wallet is pinned to it) plus a couple of **views** (independent read-only cross-checks) are active at a time, and any extras sit as cold **standbys** — so a list can grow to a dozen servers without adding latency. Health is **passive** (derived from real traffic; nothing probes on a schedule): a failed server trips a backoff and is skipped instantly rather than stalling on its timeout. Failover is automatic — a downed view is replaced by a standby, and a downed wallet home is re-elected onto a healthy, already-verified view. The rule is **tolerate absence, never tolerate disagreement**: an unreachable server is skipped and the others cover (more servers = *more* robust), but servers that answer and disagree about an on-chain fact fail the read closed. On **mainnet**, money-critical reads need **two agreeing servers**, so a coin on a single reachable server is *degraded* (balances show, swaps wait); a coin is only **offline** when nothing answers. Watch it per coin with `serverstatus` or Satchel's **Network** screen.

### Satchel coin-setup form

In Satchel, **Settings → Coins** starts with a **connection type** choice — *Your own node* or *Electrum* (a new coin defaults to Electrum). Satchel lists BTCX, BTC and LTC there by default; with **Show all coins** on (or in a brand that lists them) Dogecoin and Pepecoin appear too, and those two offer Electrum only. The first-run coin dialog adds a **Connect all via Electrum** button that validates every not-yet-connected coin the app shows against its shipped servers and then saves them in one go — it runs only when pressed. Electrum mode is a URL-per-line server list (pre-filled from the coin's shipped defaults); node mode is the structured RPC form: **RPC host/port**, **Cookie file** (auto-reads `.cookie`) or **User/password** auth, an optional **wallet name**, and a **Confirmations before final** field. The flow is **validate-genesis-then-save**: clicking **Validate node** runs `validatecoin` (a genesis-hash check) and **Save** stays disabled until it passes — nothing is persisted until the genesis matches. Editing a validated form invalidates it again.

Each configured coin's card wears a **connection-kind chip** — *RPC (local)*, *RPC (remote)*, *Electrum (local)*, or *Electrum (remote)* — so you can see at a glance how a coin is backed.

> **Switching a funded Electrum coin to node mode** — one wallet serves each coin, never both (the node's wallet on RPC, the pact-seed wallet on Electrum). If the coin's pact-seed wallet still holds funds when you save a switch to *Your own node*, Satchel warns first: the coins stay safe on your seed and reappear the moment you switch back to Electrum, but until then they won't show up or fund swaps — consider sending them somewhere first. (If the Electrum servers are already unreachable, the balance can't be read and the save proceeds without the warning.)

The data-dir / cookie path field understands `~`, `%LOCALAPPDATA%`, `%APPDATA%`, and the **`%NODEDIR%/<Name>`** token. `%NODEDIR%/<Name>` resolves to the node's real per-OS default data dir — Windows `%LOCALAPPDATA%\<Name>`, macOS `~/Library/Application Support/<Name>`, Linux `~/.<name>` — so cookie auth works out-of-the-box on every OS. The bundled templates use it (`%NODEDIR%/Bitcoin-PoCX`, `%NODEDIR%/Bitcoin`, `%NODEDIR%/Litecoin`), so the form is prefilled with the correct path.

## Confirmation depth

Each coin has a confirmation depth for reorg finality, which gates auto-redeem and swap completion. It is **per-side**: each party sets its own depth from its own config and it gates only that party's own actions and risk — nobody adopts the counterparty's value. The two sides exchange their chosen depths so each can show the other's confirmation counter precisely, but a value out of range is refused up-front rather than adopted. Set it per-coin with `--coin-confs <id>=<N>` (or the Satchel **Confirmations before final** field). Left blank, a default heuristic applies — which is also the **maximum**:

| Network / chain | Default confirmations (= maximum) |
|---|---|
| regtest | 1 |
| fast chain (blocks under 5 minutes) | 10 |
| slow chain | 6 |
| a pack with `default_confirmations` (doge, pep) | the pack's value: 20 |

On mainnet/testnet the allowed range is **2 up to the default** (spec §7.3): 0- and 1-confirmation trading is disallowed (a single stale block is routine on both chains), and there is no benefit to demanding more than the trustless default, so it is the ceiling. Values outside the band are **clamped** — below 2 rises to 2, above the default drops to the default. Regtest keeps a floor of 1 and no ceiling so the test suite can drive arbitrary depths.

## Capabilities and pairs

`listcoins` reports each coin's **capabilities** — **CLTV**, **SegWit v0**, and **Taproot**. Pairs are **derived, not curated**: `listpairs` walks live coins and reports which protocols a pair supports (v1 HTLC needs CLTV on both coins — the HTLC is a P2WSH output on a SegWit chain and the same script wrapped in P2SH on a chain without SegWit; v2 adaptor needs Taproot on both). A pair only shows as ready when both coins are configured and live. Any two of the five shipped coins pair up; a pair that includes **doge** or **pep** is v1 only.

> **Note** — in Satchel, browsing the board never requires coins: with **zero coins configured** the Corkboard shows every pair of the coins the app shows automatically (offers in a hidden coin are not listed until **Show all coins** is on). Trading is gated **per action** and server-side (`ensure_chains_live`) rather than at app entry — you need at least two coins with status `ok` to post an offer or create a slip, and both of a pair's coins live to take one. See [Satchel User Guide](Satchel-User-Guide).

## See also

- [Running pactd](Running-pactd) · [JSON-RPC API](JSON-RPC-API) · [Satchel User Guide](Satchel-User-Guide)
