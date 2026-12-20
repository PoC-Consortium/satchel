# Coin packs

A coin is a folder:

```
coins/<coin_id>/
  coin.toml   the coin's definition
  icon.svg    its icon (svg, png, jpg or webp)
```

`index.toml` lists the packs that ship with every build, in display order.
They are embedded into the engine and the app at compile time (the
`coin-packs` crate), so every client of a release holds identical definitions.

## What a pack holds

```toml
pack_version = 1
coin_id = "ltc"                 # must equal the folder name; lowercase letters/digits
display_name = "Litecoin"
symbol = "LTC"
decimals = 8
bip32_coin_type = 2             # SLIP-44
target_spacing_secs = 150
icon = "icon.svg"
capabilities = { cltv = true, segwit_v0 = true, taproot = true }

[mainnet]                       # also [testnet], [regtest]; at least one
min_feerate_sat_vb = 10         # optional, default 0.1
consensus  = { genesis_hash = "…", bech32_hrp = "ltc", header_format = "bitcoin", magic = "fbc0b6db", default_p2p_port = 9333, p2pkh_prefix = 48, p2sh_prefix = 5, wif_prefix = 176 }
connection = { rpc_host = "127.0.0.1", rpc_port = 9332, auth_method = "cookie", datadir = "%NODEDIR%/Litecoin", cookie_subpath = ".cookie", wallet = "", electrum = ["ssl://…:50002"] }
```

Optional per-network fields for chains that differ from Bitcoin:

```toml
[mainnet]
dust_floor_sat = 1000000        # flat dust floor in base units (default 0: per-script rule only)
locktime_skew_secs = 7200       # chain without BIP113: refunds can confirm this early (default 0)
default_confirmations = 60      # default confirmation depth (default: by block spacing)
```

`header_format` is `"bitcoin"` (default), `"pocx"` or `"auxpow"` (merged-mined
chains whose Electrum headers carry a proof after the 80-byte base).

The Electrum (nodeless) wallet follows the capabilities: Taproot chains get a
BIP-86 wallet, SegWit-only chains BIP-84, chains with neither a BIP-44 P2PKH
wallet.

A chain without SegWit (`segwit_v0 = false`, `taproot = false`) leaves out
`bech32_hrp` and must give `p2pkh_prefix` and `p2sh_prefix`; its HTLCs are
wrapped as P2SH (spec §14).

- The engine reads the chain facts: the top-level fields, `capabilities`,
  `min_feerate_sat_vb`, the optional fields above and `consensus`.
  `genesis_hash` is required, and so is `bech32_hrp` on a SegWit chain; the
  other `consensus` fields matter for Electrum backends and base58 addresses.
- The app reads `connection` (defaults that pre-fill the coin setup form) and
  the icon.
- `capabilities` decide which swap protocols a pair can use. They are claims
  about the chain's consensus rules — get them wrong and swaps on that coin
  are unsafe.

## Shipping a new coin

1. Add `coins/<coin_id>/coin.toml` and an icon.
2. Add the id to `shipped` in `index.toml`.
3. Build. The pack tests (`coin-packs`, `pact-coins`, the app) check that it
   parses.

A coin that needs more than a Bitcoin-Core-compatible chain offers (a
different header layout, a different HTLC wrapping) also needs engine support
for that mechanism.

Shipping a pack makes the coin available to the engine of every build,
whatever the brand. Whether an app *shows* it by default is decided by each
brand's `coins` list (see [`brands/README.md`](../brands/README.md)): a brand
without a list shows every shipped coin, a brand with one shows only the ids
it names. Satchel's list is `btcx`, `btc`, `ltc`, so `doge` and `pep` ship in
its engine but are not shown in the Satchel app by default, and a new coin
appears there by default only once its id is added to
`brands/satchel/brand.json` as well. A user can show all shipped coins anyway
with the expert option "Show all coins" in Settings (Coins tab).

`btcx` and `btc` are additionally defined in code, because the engine names
them; a test holds their packs to the same values.

## Electrum-only coins

A pack whose `connection` tables carry no `rpc_*` defaults (only `electrum`)
is reached through Electrum servers only, and an app that shows the coin
offers no "own node" option for it. `doge` and `pep` are such coins: their nodes are Bitcoin Core
0.14 forks whose RPC lacks what the node-wallet connection needs.

## The coin fingerprint

Every coin has a fingerprint: a short digest of the facts two traders must
agree on — genesis hash, decimals, the three capabilities and
`locktime_skew_secs` (per network). Offers and swap handshakes carry it, and
a client refuses an offer or a swap whose fingerprint differs from its own.
Changing one of those fields in a pack therefore cuts that coin off from
everyone still on the old pack; fees, dust, confirmations, address prefixes,
names and servers can change freely. `pact-cli listcoins` shows it. The exact
formula is in `spec/protocol.md` §15.

## Adding a coin without a new build ("unofficial" packs)

Drop a pack folder into the `coins` folder next to the app's `satchel.json`
(hand-run engine: `pactd --coins-dir <folder>`) and restart the app. The coin
is loaded and labelled **Unofficial**: nobody but you has vouched for its
definition, and you can only trade it with someone who added the same pack.
A pack can never replace a shipped coin, and a pack that does not parse is
skipped without affecting the others.

Before any funds move the engine checks a coin's `genesis_hash` against the
connected backend, so a pack pointing at the wrong chain fails the connection
check rather than a swap. That check does not vouch for the other values in
the pack.
