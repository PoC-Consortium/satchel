# Coins, Pairs & Capabilities

Pact trades between *coins*. A coin is a Bitcoin-Core-compatible chain the engine
knows how to verify, derive keys for, and build swap outputs on. Trading *pairs*
are not curated — they are **derived** from what each pair of coins can do. This
chapter covers the shipped coins, adding coins as data, attaching backends with
`--coin`, setting confirmation depths, and how capabilities turn into pairs.

## Shipped coins

Five coins ship inside the engine, fully trusted:

| Id | Coin | Capabilities | Swap protocols | Backends |
|---|---|---|---|---|
| `btcx` | Bitcoin PoCX | `cltv`, `segwit_v0`, `taproot` | v1 HTLC, v2 adaptor | own node or Electrum |
| `btc` | Bitcoin | `cltv`, `segwit_v0`, `taproot` | v1 HTLC, v2 adaptor | own node or Electrum |
| `ltc` | Litecoin | `cltv`, `segwit_v0`, `taproot` | v1 HTLC, v2 adaptor | own node or Electrum |
| `doge` | Dogecoin | `cltv` only | v1 HTLC (P2SH-wrapped) | Electrum only |
| `pep` | Pepecoin | `cltv` only | v1 HTLC (P2SH-wrapped) | Electrum only |

Any two of them form a pair (ten pairs). Their definitions are compiled into
the binary and cannot be redirected by a stray file. `btcx` and `btc` are
additionally defined in Rust (`pact-coins`, `registry.rs` / `params.rs`)
because the engine and its tests name them; a test holds their packs to the
same values. Every other shipped coin exists only as its pack.

The engine ships five coin packs. Which of them a desktop client shows by
default is a build-time choice of its brand (the `coins` list in
`brands/<name>/brand.json`; no list means all of them). The Satchel brand
lists `btcx`, `btc` and `ltc`, so by default `doge` and `pep` are absent from
its coin setup, wallets, pair list and noticeboard — three coins, three
pairs. The list is a default, not a lock: in an app whose brand hides coins,
the Coins tab of the settings carries an "Expert options" card with a switch
"Show all coins" (off by default; stored as `all_coins` with the UI
preferences in `satchel.json`). Switched on, every shipped coin appears in
coin setup, the first-run dialog, wallets, the pair list and the noticeboard
without a restart; switched off, they are hidden again, and a hidden coin
that was connected stays configured in the engine. Nothing in this chapter
depends on that: `pactd` carries no brand, and a hand-run `pactd` /
`pact-cli` knows all five coins and all ten pairs.

`doge` and `pep` arrived with v1.1.0. A v1.0.x peer does not know them, so
both sides of a swap that involves one need v1.1.0 or later (see "The coin
fingerprint" below).

## Coin packs

Every coin is described by a **coin pack**: a folder `coins/<coin_id>/`
holding a `coin.toml` and an icon. The packs listed in `coins/index.toml` ship
with the build — they are embedded in `pactd` (and in Satchel), so every
client of a release holds identical definitions. Today that is `btcx`, `btc`,
`ltc`, `doge` and `pep`, in that display order. The embedding is done by the
`coin-packs` crate (its `build.rs` reads `coins/index.toml` and fails the
build if a listed pack is missing, misnamed or not `pack_version = 1`); the
engine's reader and validator is `pact-coins` (`pact/coins/src/pack.rs`).
There is no single `coins.toml` any more, and nothing is looked up next to
the executable.

Any other Bitcoin-Core-compatible chain can be added **as data**, with no
recompile: put a pack folder into a directory and pass it with `--coins-dir`
(Satchel passes the `coins` folder next to its `satchel.json`). Such a coin is
loaded as **unofficial** — `listcoins` reports `official: false` and Satchel
labels it — because only the person who dropped the pack vouches for it. Each
pack stands alone: a malformed one is logged and skipped, and a pack whose id
collides with a shipped coin is ignored (so a stray folder can never redirect
`btc` or `btcx`). A pack whose `coin_id` differs from its folder name is
rejected the same way. The daemon never refuses to boot over a pack; it logs
one line per loaded (`UNOFFICIAL coin pack`), ignored and rejected folder.

An unofficial coin is tradable only with a counterparty who dropped in the
same pack: its fingerprint (below) has to match on both sides, and unlike the
three oldest shipped coins it is never accepted without one.

Only the **chain facts** are read by the engine — enough to verify genesis,
build and parse addresses, and derive keys. A minimal pack looks like:

```toml
pack_version   = 1
coin_id        = "ltc"        # must equal the folder name
display_name   = "Litecoin"
symbol         = "LTC"
decimals       = 8
bip32_coin_type = 2
target_spacing_secs = 150

[capabilities]
cltv      = true
segwit_v0 = true
taproot   = true

[mainnet.consensus]
genesis_hash = "12a765e31ffd4059bada1e25190f6e98c99d9714d334efa41a195a7e7e04bfe2"
bech32_hrp   = "ltc"

[regtest.consensus]
genesis_hash = "530827f38f93b43ed12af0b3ad25a288dc02ed74d6d7857862df51fc56c416f9"
bech32_hrp   = "rltc"
```

> **Note** — The values in a pack are trusted by whoever ships or drops it,
> but the chain identity is not taken on faith at runtime: before any funds
> move, the engine validates each coin's `genesis_hash` against the live node
> (`getblockhash 0`). A wrong genesis hash fails the chain check, not a swap.
> The `capabilities` are different: they are claims about the chain's
> consensus rules that the engine cannot verify, which is why a pack that did
> not ship with the build is labelled unofficial.
> A per-network table may also carry a `connection` sub-table with RPC and
> Electrum defaults; that is the app's concern and is ignored by the engine.
> The authoritative field list is `coins/README.md`.

### Pack fields the engine reads

Top level (all required except `icon`): `pack_version` (must be `1`),
`coin_id` (lowercase ASCII letters and digits, equal to the folder name),
`display_name`, `symbol`, `decimals`, `bip32_coin_type` (SLIP-44 where one
exists), `target_spacing_secs`, `capabilities = { cltv, segwit_v0, taproot }`.
At least one of `[mainnet]`, `[testnet]`, `[regtest]` must be present; a coin
is simply absent on a network it does not define.

Per network:

| Field | Default | Meaning |
|---|---|---|
| `consensus.genesis_hash` | required | 32-byte hex, display order. Checked against the live backend before funds move. |
| `consensus.bech32_hrp` | required on a SegWit/Taproot chain | Address HRP. Left out on a chain with neither `segwit_v0` nor `taproot`; such a chain is base58-only. |
| `consensus.p2pkh_prefix`, `p2sh_prefix`, `wif_prefix` | `0` | base58 version bytes. On a chain without an HRP the first two must differ. |
| `consensus.header_format` | `"bitcoin"` | Block-header layout, used only over Electrum: `"bitcoin"` (80 bytes), `"pocx"` (286 bytes) or `"auxpow"` (80-byte base followed by a merged-mining proof, Dogecoin family). Any other layout needs engine code. |
| `consensus.magic`, `default_p2p_port` | unset | Kept for future use; not consulted at runtime. |
| `min_feerate_sat_vb` | `0.1` | Minimum feerate, decimal sat/vB (see "Per-coin minimum feerate"). |
| `dust_floor_sat` | `0` | Flat dust floor in base units on top of the per-script dust rule. `0` means the per-script rule alone. |
| `locktime_skew_secs` | `0` | For a chain without BIP113: how many seconds before its lock-time a refund can confirm. Widens the timelock margins (see "Timelocks & Action Deadlines"). Values above one day are rejected. |
| `default_confirmations` | by block spacing | Default (and maximum) confirmation depth on this network (see "Confirmation depth" below). |

The Dogecoin-family packs show every optional field in use:

```toml
capabilities = { cltv = true, segwit_v0 = false, taproot = false }

[mainnet]
min_feerate_sat_vb = 1000        # 0.01 coin per kB
dust_floor_sat = 1000000         # 0.01 coin per output
locktime_skew_secs = 7200        # no BIP113
default_confirmations = 20       # one-minute blocks
consensus  = { header_format = "auxpow", p2pkh_prefix = 30, p2sh_prefix = 22, wif_prefix = 158, genesis_hash = "1a91…" }
connection = { electrum = ["ssl://…:50002"] }
```

> **Warning** — `capabilities` and `locktime_skew_secs` are safety-relevant
> claims about a chain's consensus rules. Declaring `segwit_v0` on a chain
> without SegWit, or leaving the skew at `0` on a chain that never activated
> BIP113, produces swaps that are unsafe on that coin. Check them against the
> chain's node sources before shipping or dropping in a pack.

### Electrum-only coins

A pack whose `connection` tables carry no `rpc_*` defaults, only `electrum`,
describes a coin that is reached through Electrum servers alone. `doge` and
`pep` are such coins: their nodes are Bitcoin Core 0.14 forks (one wallet per
node, no `/wallet/<name>` routes) whose RPC lacks what the node-wallet backend
needs. The desktop app reports this to its UI as
`defaults.node_supported = false` and, in a brand that shows the coin, offers
no "own node" option for it (the Satchel brand shows neither of the two). For a hand-run `pactd` the rule
is simply: give such a coin Electrum URLs only.

### The coin fingerprint

Coins are data, so two clients can hold different definitions of the same
coin id. They would then build different scripts, count amounts differently
or apply different timelock margins. The *coin fingerprint* makes them refuse
each other before any funds move. It is the first 16 bytes, hex, of the
SHA-256 of this ASCII string (spec §15, `ChainDef::fingerprint`):

```text
pact-coin-fingerprint-v1|<coin_id>|<network>|<genesis_hash>|decimals=<n>|cltv=<b>|segwit_v0=<b>|taproot=<b>|locktime_skew_secs=<n>
```

So it covers the coin id, the network, the genesis hash, the decimals, the
three capabilities and the lock-time skew. Fees, dust, confirmation depth,
address prefixes, names and servers are local policy and can change freely.
Changing a covered field cuts that coin off from everyone still on the old
pack; the shipped coins' mainnet fingerprints are pinned by a test
(`shipped_fingerprints_are_pinned`) for that reason.

`listcoins` reports each coin's fingerprint for the active network. On the
wire it travels inside signed bodies: `give_fp` / `get_fp` in an offer,
`fp_a` / `fp_b` in a v1 or v2 `init`. A mismatching offer is dropped from the
listing and cannot be taken; a mismatching `init` is aborted. A *missing*
fingerprint is accepted only for `btcx`, `btc` and `ltc` held as shipped
coins, which keeps v1.0.x peers compatible on those three; that list is
closed. See "Wire Format (pact-proto)".

### Nodeless (Electrum-only) coins

A coin whose backend list has **no `http://` primary** runs **nodeless**
(epic #58): the first `tcp://`/`ssl://` URL becomes a bdk wallet on the Pact
seed, synced over the same raw Electrum calls the chain-data backends use; any
further URLs join as independent chain views. The wallet type follows the
coin's capabilities (`wallet_kind`, `engine.rs`): a Taproot chain gets a
BIP-86 wallet (`m/86'/<bip32_coin_type>'/0'`; `btcx`, `btc`, `ltc`), a chain
with SegWit but no Taproot a BIP-84 wallet, and a chain with neither a BIP-44
P2PKH wallet with base58 addresses (`doge`, `pep`). Every wallet operation
the swap engine needs — confirmed-only funding, the v2 two-phase build, CPFP,
RBF bump — is served by that wallet, and the
`listtransactions` RPC exposes its activity feed. Rules and guarantees:

- **Mainnet requires ≥ 2 Electrum servers** — a single lying or withholding
  server must never be the only view of the chain while funds move (spec §10).
- View independence assumes authenticated connections. `ssl://` validates
  public CA certificates by hostname and validity, including normal renewals.
  Self-signed servers use trust on first use: an attacker present at first
  contact is not excluded. After verifying a changed self-signed server out
  of band, inspect/reset its pin with `pact-cli call tlspin ssl://host:port
  inspect` (or `forget`), then restart pactd. A deliberate CA-to-self-signed
  migration also requires `forget` after out-of-band verification. `tcp://` is plaintext and does
  not protect against a network attacker controlling multiple views.
- Every server passes a **capability handshake** before use:
  `server.version` (protocol 1.4+), `server.features` cross-checks
  (`genesis_hash` must match; **pruned servers are refused** — a restored
  seed's history scan would be silently incomplete), and a deep check that
  fetches header 0 and hashes it locally (which also validates PoCX's 286-byte
  headers against that server; on an `auxpow` chain the hash is taken over the
  80-byte base header and the merged-mining proof after it is skipped).
- **Address handout is capped** (`MAX_UNUSED_AHEAD = 20`, in the `btcx`
  workspace's `chain-wallet` crate):
  `getnewaddress` reveals fresh external addresses only while fewer than 20
  revealed-but-unused ones are outstanding; past the cap it recycles the
  oldest unused address instead. The restore scan's `STOP_GAP = 25`
  (`chain-electrum`) therefore
  always covers the real address gap by construction — a wallet restored from
  the seed alone finds every coin, with no deep-rescan affordance needed.
- A locked or absent seed degrades to **chain-reads-only** and surfaces as
  `wallet_locked` — exactly like an encrypted, locked Core wallet.
- Default server lists ship per coin in its coin pack
  (`connection.electrum = [...]`) and pre-fill Satchel's setup form.
- An Electrum-FIRST list must be Electrum-only; with a Core-RPC primary,
  Electrum URLs remain plain chain-data views as before.

### Multiple Electrum servers & failover

A nodeless coin's Electrum list is not a fixed primary-plus-spares — the engine
runs it as an **active set** (issue #98). At any moment only a few servers are
*active*: one **wallet home** (the bdk wallet and its sync worker are pinned to
it) plus a couple of **views** (independent read-only cross-checks). The rest
sit as cold **standbys**, holding no socket until they are promoted. This is
what lets the list grow to a dozen servers without adding latency — only the
active few are ever dialed.

Health is **passive**: a server's state (`healthy` / `down` / `untested`) is
derived from whether real requests to it succeed. Nothing probes on a schedule,
and opening the Network monitor (`serverstatus`) never dials. A server that
fails trips a backoff (`retry_in_secs`) and is skipped *instantly* by later
requests — no stalling on its connect timeout — then half-opens for a retry
once the window expires.

Failover is automatic and role-aware:

- A **view** that goes down is benched and a healthy standby is promoted in its
  place.
- If the **wallet home** goes down, the home is re-elected onto a healthy,
  already-verified *view* — a warm socket, so the wallet migrates with a sync
  gap of seconds, never onto a cold or unverified server. A home that is dead
  from the start is skipped the same way at boot.

The governing principle is **tolerate absence, never tolerate disagreement**.
An unreachable server is simply skipped and the others cover, so *more servers
make a coin more robust, not more fragile*. But when servers that **do** answer
disagree about an on-chain fact, the read fails closed rather than trust either
(spec §10). On **mainnet**, a nodeless coin's money-critical reads — confirming
a counterparty's funding, finality depth, the deadline clocks — require **two
agreeing responders**, so running on a single reachable server is a *degraded*
state: balances still display, but a swap will not start or advance until a
second view returns. A coin is only fully **offline** when *no* configured
server answers. (On test networks the quorum relaxes to one, so a single server
both displays and trades.)

Watch it live per coin with `serverstatus`, or Satchel's Network screen; the
`servers_total` / `servers_healthy` / `servers_down` / `wallet_server_state`
fields on `listcoins` summarize the same registry.

### Per-coin minimum feerate

pactd derives its funding and spend feerate from the backend's fee estimate
(the node's `estimatesmartfee`, or the Electrum server's estimate for a
nodeless coin), falling back to `1 sat/vB` (Bitcoin's floor) on a quiet or
fresh chain. Some
chains bake a higher wallet floor: litecoind's `-mintxfee` defaults to ~10
sat/vB, and because that floor is exposed by **no RPC**, the engine cannot
discover it at runtime — a spend below it is simply rejected (`-6`, "lower than
the minimum fee rate setting"), so swaps on that coin can't fund at all.

Carry the floor as data instead. Each per-network table of a pack takes an
optional **`min_feerate_sat_vb`** (decimal sat/vB, e.g. `0.1`; default `0.1`,
Core 30's relay floor); the engine floors every feerate at it, so a coin's
own floor always wins:

```toml
[mainnet]
min_feerate_sat_vb = 10   # litecoind's wallet floor; optional, defaults to 0.1
consensus = { genesis_hash = "12a7…", bech32_hrp = "ltc", … }
```

The shipped `ltc` pack sets `min_feerate_sat_vb = 10` on mainnet, testnet, and
regtest; `btc` and `btcx` floor at **0.1 sat/vB** (Core 30+ relays it); `doge`
and `pep` set `1000` (0.01 coin per kB, the recommended fee of those nodes)
together with a flat `dust_floor_sat = 1000000` (0.01 coin per output). Two floors apply, deliberately distinct: **estimator/preset-driven**
rates (market estimates, target fallbacks) never go below **1 sat/vB** — the
miner-revenue floor — while an **explicitly user-chosen** rate (the send form's
Custom field) respects only the coin floor, so `0.1` survives to the wire.
Internally feerates are integer **sat/kvB** (`min_feerate_sat_kvb`, 100 = 0.1
sat/vB); the decimal form exists only at human-facing edges like this file.

### The `%NODEDIR%` datadir token

A `connection` sub-table's `datadir` value may use a `%NODEDIR%/<Name>` token.
Satchel expands it to the node's **real per-OS default data directory** for a
Bitcoin-Core-family node named `<Name>`, which is where that node writes its
`.cookie`:

| OS | `%NODEDIR%/<Name>` resolves to |
|---|---|
| Windows | `%LOCALAPPDATA%\<Name>` |
| macOS | `~/Library/Application Support/<Name>` |
| Linux | `~/.<name>` (lowercased) |

This is why the shipped packs use `%NODEDIR%/Bitcoin-PoCX`, `%NODEDIR%/Bitcoin`,
and `%NODEDIR%/Litecoin`: each resolves to the correct cookie path on every OS
without per-platform editing. The `datadir` field also understands `~`,
`%LOCALAPPDATA%`, and `%APPDATA%`; anything else is left literal.

## Attaching backends with `--coin`

A coin in the registry is *configured* by attaching a chain backend with
`--coin id=url[,url]`:

- The **first URL is the wallet-qualified Core-RPC primary** — the
  bitcoind-style RPC, including the wallet path, that actually funds and
  broadcasts swap transactions. For example:
  `--coin btcx=http://user:pass@127.0.0.1:9332/wallet/swap`.
- Any **additional URLs may be Electrum** backends (`tcp://` or `ssl://`), used
  for light chain queries.
- A list with **no** `http://` URL at all runs the coin **nodeless** — see
  "Nodeless (Electrum-only) coins" above.

The coin id must already be in the registry (shipped, or added as a coin pack);
the flag is repeatable, once per coin, and the last `--coin` for a given id
wins. This is the single, uniform way every coin is wired — there is no
per-coin special-casing.

## Confirmation depth with `--coin-confs`

Each coin has a *confirmation depth* `N` — how many confirmations a funding or
redeem needs before the engine treats it as final. This gates auto-redeem and
swap completion in both v1 and v2, and it is your reorg-safety knob. Override it
per coin with `--coin-confs id=N`; coins you don't override use a default
heuristic based on the network and the chain's block spacing:

| Chain profile | Default `N` |
|---|---|
| Regtest (any coin) | `1` |
| Fast chain — block spacing under 5 minutes (e.g. BTCX, 120 s) | `10` |
| Slow chain — block spacing 5 minutes or more (e.g. BTC, 600 s) | `6` |
| Pack sets `default_confirmations` (mainnet/testnet; `doge`, `pep`: 20) | the pack's value |

A pack's `default_confirmations` replaces the spacing heuristic on mainnet
and testnet; regtest stays at `1` whatever the pack says. Dogecoin and
Pepecoin use it because one-minute blocks on small or merge-mined chains need
more than the fast-chain `10`.

The default is also the **maximum** (spec §7.3):
on mainnet and testnet the accepted range is **`2` up to the chain's default**,
and the engine *clamps* values outside it — below `2` is raised to `2`, above
the default is lowered to the default. On regtest the floor is `1` and there
is no cap. The floor exists because 1-block reorgs and stale blocks are
routine, so 0/1-conf trading is disallowed; the cap exists because a
fat-fingered depth (say, 100) would stall every swap on that coin for hours.

> **Note** — The fast-chain default is deliberately higher than the slow-chain
> one: a faster chain produces more blocks in the same wall-clock reorg window,
> so it needs more confirmations to reach comparable finality. Your depth is
> **yours alone**: it gates only your own side's actions, and is exchanged with
> the counterparty purely so their UI can show your progress precisely — they
> never adopt it, and you never adopt theirs.

## Capabilities and how pairs are derived

Each coin declares three capabilities: `cltv` (OP_CHECKLOCKTIMEVERIFY,
i.e. usable timelocks), `segwit_v0` (P2WSH outputs), and `taproot` (P2TR /
v1 segwit outputs). These capabilities determine which *protocols* a pair of
coins can use, and therefore which pairs are tradable at all — the engine
**derives** the pair list, it never curates one:

- A pair where both coins have `cltv` can run the **v1 HTLC** protocol.
  `segwit_v0` does not gate it; it decides how each leg's HTLC is wrapped:
  P2WSH on a chain with SegWit v0, classic P2SH on a chain without
  (`htlc_wrap`, see "v1 HTLC Swaps").
- A pair where both coins have `taproot` can run the **v2 adaptor** protocol.

This is `protocols_for` in `libswap`'s `registry.rs`. When both protocols are
possible, the engine's default (`select_protocol`) **prefers HTLC**; the v2
adaptor protocol is the default only for Taproot pairs that lack an HTLC
option, and can otherwise be asked for explicitly when posting an offer. The
shipped BTCX ↔ BTC pair therefore defaults to HTLC. (Note that v2 adaptor swaps
are enabled on every network, including mainnet.)

Among the shipped coins: the three pairs within `btcx` / `btc` / `ltc` report
`["htlc", "adaptor"]`; the seven pairs that include `doge` or `pep` report
`["htlc"]` only, because neither chain has Taproot. A v2 offer on such a pair
is refused.

## Inspecting coins and pairs

Three RPC methods report the live state of your coin and pair configuration —
covered in full in the API part of this handbook, but worth knowing here:

- `listcoins` — every registry coin with its capabilities, whether it is
  `official` (shipped) or a user pack, its `fingerprint`, whether it is
  `configured`, a live `status` probe, tip height, genesis hash, bech32 HRP, its
  effective and default confirmation depth, and — for nodeless coins — the
  Electrum fleet summary (`servers_total` / `servers_healthy` / `servers_down` /
  `wallet_server_state`).
- `listpairs` — every derivable pair with its protocol list (`htlc` / `adaptor`),
  whether both legs are configured, and whether it is currently available.
- `validatecoin` — a genesis check of a *proposed* backend for a coin, without
  touching the engine's live configuration; use it to confirm a node before you
  attach it.
- `serverstatus` — per-server Electrum health for one nodeless coin (roles,
  state, latency, backoff), a passive in-memory read that never dials. Backs the
  Network monitor and the failover model described above.

*See the chapter on coins-and-pairs RPCs for the full field lists and return
shapes.*

### Default TLS views

The shipped mainnet server lists (`connection.electrum` in each pack; read the
pack for the current entries) are verified through the production TLS,
protocol-version, and genesis checks (`cargo run -p libswap --example
electrum_probe -- <coin> --all`, or `-- --all` for every pack).
Hostname and validity are validated strictly, including for self-signed TOFU;
X.509 v1, CA-only leaf certificates, and CN-only certificates without SANs are
not supported, and a server that fails these checks is not shipped as a
default. A server list you configured yourself is never rewritten: remove
incompatible entries or ask their operators to renew compliant certificates.

Endpoint count is not independent-operator count: several entries of one list
can belong to the same operator (the LTC and DOGE lists each carry two
cipig.net endpoints, for example), and the PEP list is the mainnet minimum of
two. Availability is a point-in-time observation. Add independently operated,
validated views where available; a failed view quorum stops progress safely.
