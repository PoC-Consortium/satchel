# Reference

A consolidated quick-reference for the whole handbook. Each entry points to the
chapter that covers it in full.

## Default ports & paths

| Item | Default | Notes |
|---|---|---|
| `pactd` JSON-RPC | `127.0.0.1:9737` | Loopback-enforced; `POST /`, `GET /health`. A desktop app that manages `pactd` passes `--listen` from its brand profile: the default Satchel brand uses 9737 (mainnet), 9738 (testnet), 9739 (regtest). |
| Corkboard | `127.0.0.1:9780` | `--listen`; HTTP API. |
| Nostr relays | none (engine) | Default 6 live in Satchel; `pactd --nostr-relay` empty. |

Per-merchant data directory (flat root, or `merchants/<id>/` nested):

| File | Contents |
|---|---|
| `pact.sqlite` | Swap/offer/nonce/Nostr state. |
| `seed.mnemonic` | The BIP39 seed, never in plaintext: `PACTSEEDv1:<salt>:<nonce>:<ciphertext>` with a passphrase; without one `PACTSEEDv2-keyring:<key_id>:<nonce>:<ciphertext>` (key in the OS keystore, Windows/macOS) or `PACTSEEDv2-obfs:<nonce>:<ciphertext>` (obfuscation only, elsewhere). A plaintext file from an old install is wrapped on first open. See "Seeds, Wallets & Merchants". |
| `.cookie` | Per-run RPC cookie `__cookie__:<hex>` (data-dir root only). |
| `.lock` | Exclusive daemon lock (data-dir root only); a second `pactd` on the same data dir refuses to start. |
| `machine.json` | Per-install derive scope for multi-machine seed partitioning (data-dir root only). Not derivable from the seed: back it up. |
| `pact.conf` | Optional `rpcuser` / `rpcpassword`. |
| `merchants.json` | Merchant manifest (parent data dir, nested mode). |
| `logs/pactd.log.<date>` | Rolling daily log (data-dir root); secret-free; `RUST_LOG`, default `INFO`. |

`pact.sqlite` tables: `swaps`, `meta` (counters / `relay_cursor` / private
offers / blocklist / revocation tombstones), `pending_takes`, `nonce_sessions`, `adaptor_swaps`, `nostr_outbox`,
`nostr_inbox`, `nostr_offer_cache`, `my_offers`.

Corkboard SQLite tables: `offers`, `relay`. See "Corkboard (self-hostable
board)".

## RPC method index

All methods are JSON-RPC over `POST /` — **70 public methods**, grouped by
area; see the named chapter for params and return shapes. The daemon prints
the same catalog live: `help` (by category, plain text) and `listmethods`
(a name array).

**Node / info** (*"API: Node, Seed, Merchants, Coins"*): `getinfo`,
`walletstatus`, `help`, `listmethods`, `stop`, `getfeepolicy`,
`setfeepolicy`.

**Seed-only rescue / multi-machine** (same chapter; full mechanics in "Seeds,
Wallets & Merchants"): `restorefromrelay` (adopt rescuable relay snapshots),
`rescuestatus` (read-only preview + the two-machines warning), `takeover`
(adopt another machine's swap after confirming that machine is stopped;
returns `refund_only` — true for a v2 whose payout wallet is not provably
on this machine).

**Seed lifecycle** (same chapter): `createseed`, `generateseed`, `importseed`,
`unlock`.

**Merchants** (same chapter): `createmerchant`, `listmerchants`, `loadmerchant`,
`renamemerchant`, `unloadmerchant`, `getmerchantinfo`.

**Coins / pairs** (same chapter): `listcoins`, `listpairs`, `validatecoin`,
`serverstatus`, `tlspin`.

**Wallet helpers** (same chapter): `getbalance`, `getnewaddress`,
`estimatesendfee`, `sendtoaddress`, `bumpfee`, `listtransactions`.

**Swaps — v1 HTLC** (*"API: v1 HTLC Swaps"*): `listswaps`, `getswap`,
`listpendingtakes`, `listmyoffers`, `offer`, `acceptoffer`, `recv`, `fund`,
`redeem`, `refund`, `abort`, `tick`.

**Swaps — v2 adaptor** (*"API: v2 Adaptor Swaps"*): `listadaptorswaps`,
`adaptorinit`, `adaptoraccept`, `adaptorrecv`, `adaptorfundingready`,
`adaptornonces`, `adaptorsign`, `adaptorassemble`, `adaptorfund`,
`adaptorredeem`, `adaptorrefund`.

**Board** (*"API: Board, Private Offers & Fees"*): `boardlistoffers`,
`boardstatus`, `setblocklist`, `getblocklist`, `boardpostoffer`, `boardtake`,
`boardrevoke`, `offerdismiss`, `revokeoffersforcoin`.

**Private offers** (same chapter, and "Private (Off-Market) Offers"):
`makeprivateoffer`, `takeoffer`, `listprivateoffers`, `cancelprivateoffer`.

**Fees** (same chapter): `estimateswapfees`.

**Diagnostics** (*"API: v1 HTLC Swaps"*): `dumpswap` (secret-free per-swap
record + log bundle; works for v1 and v2); `swapprogress` (live snapshot of every
active swap — confirmations and feerate; v1 and v2).

## pactd flags

`--data-dir`, `--coins-dir`, `--coin` (repeatable), `--coin-config-file`,
`--delete-coin-config-file`, `--coin-confs` (repeatable), `--listen`,
`--network`, `--board-url`, `--nostr-relay`, `--manual-fund`, `--tick-secs`,
`--once`, `--auto-init`, `--merchants`. `--coins-dir` replaced the former
`--coins-file`. See "Running pactd".

## Shipped coins

Five coin packs ship in the engine of every build, in `coins/index.toml`
order; any two form a pair (ten pairs). The Satchel app shows `btcx`, `btc`
and `ltc` by default (three pairs); `doge` and `pep` appear there once the
user switches on "Show all coins" (Settings, Coins tab, "Expert options"),
and in brands whose `coins` list names them. Electrum server lists live in each pack's
`connection.electrum` and are not repeated here.

| Id | Coin | SLIP-44 | Block spacing | HTLC wrap | v2 adaptor | Nodeless wallet | Default confirmations (mainnet) | Lock-time skew |
|---|---|---|---|---|---|---|---|---|
| `btcx` | Bitcoin PoCX | `0x504F4358` | 120 s | P2WSH | yes | BIP-86 | 10 | 0 |
| `btc` | Bitcoin | 0 | 600 s | P2WSH | yes | BIP-86 | 6 | 0 |
| `ltc` | Litecoin | 2 | 150 s | P2WSH | yes | BIP-86 | 10 | 0 |
| `doge` | Dogecoin | 3 | 60 s | P2SH | no | BIP-44 P2PKH | 20 | 7200 s |
| `pep` | Pepecoin | 3434 | 60 s | P2SH | no | BIP-44 P2PKH | 20 | 7200 s |

`doge` and `pep` are Electrum-only (no own-node backend), use `auxpow`
Electrum headers, a minimum feerate of 1000 base units per vB and a flat dust
floor of 1,000,000 base units. See "Coins, Pairs & Capabilities".

## Error format

Failures return a JSON-RPC `error` object (not an HTTP error status):

```json
{ "jsonrpc": "2.0", "id": 1, "error": { "code": -1, "message": "<reason>" } }
```

`code` is `-32601` for an unknown method (with a *did-you-mean* suggestion)
and `-1` for everything else. Common messages: `unknown method '<m>' — did
you mean '<nearest>'? (see 'help')`, `missing param '<name>'`,
`no active merchant — create or load one first`. See "JSON-RPC Conventions".

## BIP32 derivation paths

All keys derive from one BIP39 seed under purpose `7228'`. `coin(c)`: BTC = `0`
(all networks); PoCX = `0x504F4358` on mainnet, `1'` on testnet/regtest
(network-aware, for Bitcoin Core / Phoenix parity); any other coin uses its
pack's `bip32_coin_type`. `scope_hi'/scope_lo'` are the two hardened 31-bit
halves of the install's derive scope (`machine.json`); legacy records with
scope `0` omit both levels. See "v1 HTLC Swaps" and "v2 Taproot/MuSig2
Adaptor Swaps".

| Key | Path | Use |
|---|---|---|
| Identity | `m/7228'/0'/0'` | BIP340 x-only; signs envelopes; equals the Nostr npub. Never used in an HTLC. |
| Swap key, initiator (Alice) | `m/7228'/1'/coin(c)'/scope_hi'/scope_lo'/i'` | One compressed secp key per chain per swap (ECDSA in v1; reused as the MuSig2 x-only signer in v2), indexed by the local counter `i`. |
| Swap key, participant (Bob), anchored | `m/7228'/1'/coin(c)'/a'/b'/c'/d'` | Same key type; `a,b,c,d` are the first four masked-31-bit words of `TaggedHash("pact/swap-key-anchor/v1", anchor)` (`H` for v1, `T` for v2, spec §4.2) — no counter needed, re-derivable from the seed plus the anchor alone. |
| Preimage source | `m/7228'/2'/scope_hi'/scope_lo'/i'` | `s = TaggedHash("pact/htlc/preimage/v1", priv)`, `H = SHA256(s)` (v1, Alice-only). |
| Adaptor secret source | `m/7228'/2'/scope_hi'/scope_lo'/i'` | `t = TaggedHash("pact/adaptor/secret/v2", priv) mod n`, `T = t·G` (v2, Alice-only). |
| Refund key (v2), initiator | `m/7228'/3'/coin(c)'/scope_hi'/scope_lo'/i'` | x-only single-key CLTV tapleaf, independent of MuSig2. |
| Refund key (v2), participant, anchored | `m/7228'/3'/coin(c)'/a'/b'/c'/d'` | Same anchored derivation as the participant swap key, on branch `3'`. |

## Tagged-hash tags

`tagged_hash(tag, msg) = SHA256(SHA256(tag) || SHA256(tag) || msg)`.

| Tag | Used for |
|---|---|
| `pact/msg/v1` | Envelope signing digest. |
| `pact/swapid/v1` | v1 `swap_id` (over `H`). |
| `pact/swapid/v2` | v2 `swap_id` (over `T`). |
| `pact/htlc/preimage/v1` | v1 preimage `s`. |
| `pact/adaptor/secret/v2` | v2 adaptor secret `t`. |
| `pact/relay/ecdh/v1` | Sealed-blob symmetric key (ECDH → ChaCha20-Poly1305). |
| `pact/swap-key-anchor/v1` | Participant's anchored swap/refund key derivation (over `H` or `T`, §4.2). |
| `pact/rescue/dtag/v1` | Opaque per-swap `d`-tag for a rescue snapshot event (over the `swap_id`). |

## Spec & vectors file map

| File | Contents |
|---|---|
| `spec/protocol.md` | HTLC v1 (`pact-htlc-v1`): scripts, tx templates, key paths, preimage/timelock rules, the §8 message handshake; §14 chains without SegWit v0 or BIP113 (P2SH wrap, lock-time skew, dust and fee floors); §15 the coin fingerprint. |
| `spec/protocol-v2.md` | v2 (`pact-htlc-v2`): Taproot/MuSig2 adaptor swaps; specifies only what changes from v1. |
| `spec/vectors/htlc_v1.json` | v1 test vectors (pinned by `tests/vectors.rs`). |
| `spec/vectors/htlc_v2.json` | v2 test vectors (pinned by `tests/vectors_v2.rs`). |
| `coins/README.md` | The coin-pack format; `coins/index.toml` lists the shipped packs. |
| `brands/README.md` | Brand profiles: what a brand may and may not change, building and releasing one. |

## Glossary

- **HTLC** — Hash Time-Locked Contract; the v1 swap output: spendable by a hash
  preimage (redeem) or after a CLTV timelock (refund).
- **Adaptor signature** — a signature missing a secret scalar; completing it on
  one chain reveals that scalar, letting the counterparty complete the other.
  The basis of v2 swaps.
- **MuSig2** — a two-round Schnorr multisignature; the 2-of-2 aggregate that
  forms the v2 Taproot internal key.
- **Tapleaf** — a script leaf in a Taproot tree; v2 uses one, the single-key CLTV
  refund script.
- **CLTV** — `OP_CHECKLOCKTIMEVERIFY`; enforces an absolute locktime, used for
  the refund branch. Pact requires Unix-time locktimes (`≥ 500000000`).
- **MTP** — median time past; the 11-block median a node uses to evaluate
  time-based locktimes. Refund readiness is keyed on MTP.
- **RBF** — Replace-By-Fee; rebroadcasting a tx with a higher fee. v1 redeem and
  refund and the v2 single-key refund are RBF-bumpable.
- **CPFP** — Child-Pays-For-Parent; a child tx that bumps a stuck parent's
  effective fee. Used to accelerate the **unbumpable** v2 cooperative redeem.
- **Preimage** — the secret `s` whose hash `H = SHA256(s)` locks a v1 HTLC;
  revealing it on one chain unlocks the other.
- **Sweep address** — a fresh wallet-owned address a v2 cooperative redeem sweeps
  to (`alice_sweep_b` / `bob_sweep_a`).
- **Merchant** — one seed bound to one data directory; the engine's wallet
  analog. RPC calls target the active merchant.
- **Coin pack** — the folder `coins/<coin_id>/` (`coin.toml` + icon) that
  defines a coin. Shipped packs are embedded at compile time; a pack dropped
  into `--coins-dir` loads as an *unofficial* coin.
- **Coin fingerprint** — a 16-byte digest of a coin's id, network, genesis
  hash, decimals, capabilities and lock-time skew, carried in offers and
  `init` messages so that clients with differing coin definitions refuse
  each other.
- **Lock-time skew** — on a chain without BIP113, how far ahead of its
  locktime a refund can confirm (`locktime_skew_secs`; two hours for
  Dogecoin and Pepecoin). Widens the timelock margins.
- **Brand** — a build-time profile (`brands/<name>/`, `SATCHEL_BRAND`) that
  gives the desktop app another name, identifier, ports and theme,
  optionally its own interface wording per language
  (`wording/<language>.json`), and chooses which shipped coins it shows by
  default (the user can show all of them with "Show all coins"). The engine
  carries no brand.
- **Noticeboard** — the pluggable offer/relay transport behind the
  `Noticeboard` trait (Corkboard over HTTP, or Nostr).
- **Derive scope** — a random per-install value (`machine.json`) mixed into
  every initiator key derivation, so two machines on one seed never derive
  the same swap secrets. The seed alone does not reproduce it.
- **Wire epoch** — the compatibility number a protocol family carries in
  offers and handshakes (v1 = 2, v2 = 3). Equal epochs trade; anything else
  is refused up front and hidden from the board.
- **Settled** — a finished swap whose settlement transaction is buried to the
  leg's confirmation depth; the engine stops watching the chain for it.
- **Slip** — a private (off-market) offer serialized as `pactoffer1:<base64url>`;
  the same signed `offer` envelope, never posted to a board.
- **Rescue snapshot** — an encrypted-to-self Nostr event (kind `31512`) holding
  enough of an in-flight swap's state that a machine restored from the seed
  alone can adopt and finish it. Published at `accepted` (v1 and v2) and again
  at `signed` (v2 only); tombstoned on terminal states. See "Seeds, Wallets &
  Merchants".
- **`PRE_FUNDING_TIMEOUT_SECS`** — 15 minutes; the shared deadline for three
  self-healing behaviors: a v2 handshake stuck before either leg funds
  auto-aborts, a v1 swap stuck in `Created` with no accept auto-aborts, and a
  board `take` whose signed `taken_at` is older than this is silently dropped
  rather than served.
