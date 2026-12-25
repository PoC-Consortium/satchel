# JSON-RPC API

[pactd](Running-pactd) exposes the swap engine over **JSON-RPC 2.0** — 70 methods, grouped below by area with a one-line purpose each. This is an index; the daemon itself serves the authoritative catalog via the `help` method (`pact-cli help`). For full params, returns, and field shapes see the **Pact handbook API part**: <https://github.com/PoC-Consortium/satchel/tree/master/docs/handbook-pact>.

## Conventions

- **Transport:** HTTP `POST /` on `127.0.0.1:9737` (loopback only). `GET /health` is the unauthenticated liveness probe.
- **Auth:** HTTP Basic, `bitcoind`-style — the per-run cookie at `<data-dir>/.cookie`, or `rpcuser`/`rpcpassword` from an optional `pact.conf`.
- **Request:** `{ jsonrpc, id, method, params }`. `params` accept either a **positional array or a named object**.
- **Response:** `{ jsonrpc:"2.0", id, result }` on success, or `{ …, error:{ code, message } }` on failure. An unknown method returns the standard `-32601` code with a *did-you-mean* suggestion for near-miss names; every other error is `-1` today.
- **No platform fees:** `platform_fee_sat` is hard-wired `0` everywhere fees are reported.
- All swap/board/seed methods act on the **active merchant's engine**; with none loaded they error `"no active merchant — create or load one first"`. (`generateseed` is the one seed method exempt — it needs no merchant.)

## Node / info

| Method | Purpose |
|---|---|
| `getinfo` | Daemon name/version/protocol/network, identity, seed status, coin ids, `machine_label` (short one-way label of this install's derive scope, e.g. `M-7f3a`), and `needs_reimport` (seed wrap unreadable — re-import the recovery phrase, see [Security Model](Security-Model)). |
| `help` | Plain-text method catalog by category; `help <method>` explains one method. |
| `listmethods` | Machine-readable array of every method name. |
| `walletstatus` | `{ seed_exists, encrypted, locked, needs_reimport }`. |
| `getfeepolicy` | Active merchant's fee-bump policy `{ max_feerate_sat_vb, reservation_mult }`. |
| `setfeepolicy` | Update the fee-bump policy — positional, all optional `[max_feerate_sat_vb?, reservation_mult?]`; returns the updated policy; persisted per-merchant. The fee-bump itself is automatic market-tracking (no manual step knob). |
| `stop` | Trigger graceful shutdown. |

## Seed / wallet lifecycle

| Method | Purpose |
|---|---|
| `createseed` | Create + persist a seed; returns the mnemonic once (encrypted iff a passphrase is given). |
| `generateseed` | Generate a mnemonic preview **without** persisting it (onboarding). Stateless: needs no merchant and stores nothing — the wizard commits merchant + seed together only at its final step. |
| `importseed` | Import a mnemonic (optional passphrase); returns identity. |
| `unlock` | Unlock an encrypted seed by trial-decrypt; holds the passphrase in memory. |

## Rescue / takeover

A machine restored from the seed alone can rediscover in-flight swaps from encrypted-to-self relay snapshots; a machine sharing the seed with a stopped one can adopt its swaps. Adoption is always explicit — `pactd` only ever detects and warns on its own (boot/unlock/merchant-load). On restart the engine also reconciles each swap it drives against the chain before acting (once per process start, zero broadcasts) — a swap another same-seed machine already settled snaps straight to its true terminal state instead of lingering or arming a doomed refund.

| Method | Purpose |
|---|---|
| `restorefromrelay` | Adopt every rescuable relay snapshot not already held locally; `{ restored, seen }`. |
| `rescuestatus` | Read-only preview — how many *would* be adopted, plus a two-machines double-fund warning; `{ pending, seen, warning? }`. |
| `takeover` | Adopt a followed swap (another machine's on the same seed, or one recovered after re-import) so this machine drives it — only once that machine is stopped (`swap_id`). A v2 swap whose cooperative-redeem payout pays a wallet this machine doesn't control is adopted anyway, with a warning, but **refund-only**: completing it would pay the other machine, so the driver refuses the cooperative redeem and rides the swap to its timelock refund (which pays a fresh address this machine owns); v1 and seed-derived v2 adopt fully. The result reports the verdict: `{ taken_over, swap_id, refund_only }` — `refund_only` is always `false` for v1, and `true` for a v2 whose payout wallet this machine doesn't own *or can't prove it owns* (an inconclusive wallet probe fails closed). The gate re-probes every tick, so attaching the owning wallet later re-enables cooperative completion without a second takeover. |

## Merchants

| Method | Purpose |
|---|---|
| `createmerchant` | Allocate next `m<N>` and make it active (nested mode). Creating switches away from the current merchant, so it is refused under the same fund-safety gate as `loadmerchant`. |
| `listmerchants` | All merchants + which is active. |
| `loadmerchant` | Switch active merchant (refused if current has a live swap). |
| `renamemerchant` | Change a merchant's `label` (`id`, `label`); trimmed, non-empty. Label is the only mutable field, so it's safe even mid-swap. |
| `unloadmerchant` | Unload active merchant (same fund-safety gate). |
| `getmerchantinfo` | Metadata for one merchant (defaults to active). |

## Coins / pairs

| Method | Purpose |
|---|---|
| `listcoins` | All registry coins with capabilities, live status/tip, confirmation depths, `official` (`false` = loaded from a user-dropped coin pack, not shipped with this build), `fingerprint` (digest of the swap-relevant definition on this network — two clients can trade a coin only if theirs match), the backing `wallet` name, a `nodeless` boolean (`true` = Electrum-connected, wallet on the Pact seed), and — for nodeless coins — the Electrum fleet summary (`servers_total` / `servers_healthy` / `servers_down` / `wallet_server_state`). |
| `listpairs` | Derived (never curated) tradeable pairs with supported protocols — v1 where both coins have CLTV, v2 where both have Taproot (so pairs with `doge` or `pep` are v1 only). |
| `validatecoin` | Genesis-hash check of a proposed backend; engine config untouched. |
| `tlspin` | Inspect or reset the stored trust for a self-signed Electrum server (`ssl://host:port`, then `inspect` or `forget`) — see [Electrum TLS trust](#electrum-tls-trust) below. |
| `serverstatus` | Per-server Electrum health for one nodeless coin (`url`, `state`, `role` = wallet/view/standby, latency, backoff). A passive in-memory read — never dials or probes. Backs the Network monitor and the active-set failover (see [Configuring Coins](Configuring-Coins)). |

## Swaps — v1 HTLC

| Method | Purpose |
|---|---|
| `listswaps` | All v1 swap records; each carries `source` (`local` = driven here, `foreign` = another machine's, followed read-only), the `machine_label` of its owning machine, and `settled` (`true` once the settlement transaction is buried to the leg's confirmation depth — the engine then stops querying the chain for that record). |
| `getswap` | One swap record by id. |
| `listpendingtakes` | Takes awaiting maker initiation. |
| `listmyoffers` | My posted offers with expiry and lifecycle state — `live` / `taken` / `revoked` / `expired` / `revoked_on_open` (boot-retired, awaiting Satchel's revive dialog). |
| `offer` | Start a swap as initiator (`give`/`get` = `coin:amount`, `t1`/`t2`). |
| `acceptoffer` | Accept an offer envelope. |
| `recv` | Receive/ingest a counterparty envelope. |
| `fund` | For a daemon started with `--manual-fund`, and for recovery: fund our HTLC leg (broadcasts), then **relays the `funded` envelope to the counterparty** — so a manually-recovered swap notifies the maker just like the automatic auto-fund path. Swap fundings (v1 and v2) spend **confirmed coins only**: when the confirmed balance is short but coins still confirming would cover the amount, the funding is queued (`funding-queued` event) and retried on later ticks instead of failing. The swap still completes via chain-watching even without the `funded` message; relay envelopes are accelerators. |
| `redeem` | Redeem the counterparty leg (broadcasts). |
| `refund` | Refund our funded leg after timeout (broadcasts). |
| `abort` | Cancel before our leg is funded — routes to a v1 record, a v2 adaptor record, or a pending take (by offer id), whichever matches `swap_id`. |
| `tick` | Run one scheduler pass; returns events. |

## Swaps — v2 adaptor (Taproot/MuSig2)

v2 adaptor swaps are enabled on **all networks including mainnet** (reviewed). There is no separate `adaptorabort` — the shared `abort` method above cancels a v2 record too (refused once our leg is funded); a handshake stalled before either leg funds (`created`/`accepted`) also self-cancels after 15 minutes with no RPC call needed.

| Method | Purpose |
|---|---|
| `listadaptorswaps` | All v2 swap records; same `source` / `machine_label` / `settled` fields as `listswaps`. |
| `adaptorinit` | Start a v2 swap as initiator. |
| `adaptoraccept` | Accept a v2 offer. |
| `adaptorrecv` | Ingest a v2 envelope. |
| `adaptorfundingready` | Declare a funding output (`txid`,`vout`). |
| `adaptornonces` | Exchange MuSig2 nonces. |
| `adaptorsign` | Produce partial adaptor signatures. |
| `adaptorassemble` | Assemble the signed transactions. |
| `adaptorfund` | Broadcast our funding tx. |
| `adaptorredeem` | Redeem (broadcasts). |
| `adaptorrefund` | Refund after timeout (broadcasts). |

## Board (Corkboard / Nostr)

| Method | Purpose |
|---|---|
| `boardlistoffers` | Browse one board's offers (`board` = URL or `"nostr"`). Hard-filtered for compatibility: postings from a release speaking an unknown protocol or a different wire epoch never appear (also dropped at Nostr ingest), and neither does an offer whose coin fingerprint (`give_fp`/`get_fp`) differs from this engine's definition. |
| `boardstatus` | Per-relay connectivity. |
| `setblocklist` | Replace the counterparty blocklist (array of x-only hex ids). A blocked peer's takes on my offers are ignored **silently** — no reply, offer stays live; a `take-blocked` log entry is the only trace. |
| `getblocklist` | The stored blocklist. |
| `boardpostoffer` | Post an offer; fans out to all configured boards. Rejects an offer if either leg is below its chain's minimum — **3,430 sat** on btcx/btc/ltc (330-sat segwit dust + one redeem's fee at the 20 sat/vB planning rate); higher on chains with a flat dust floor and a high fee floor (doge, pep) — too small to redeem or refund above dust once fees are paid near the deadline. |
| `boardtake` | Take a posted offer. Two minimum-leg checks run: first a flat **3,430 sat** on both legs whatever the coin, then the same per-chain minimum `boardpostoffer` applies (which is the stricter one on doge and pep). The offer's coin fingerprints must match this engine's definitions. |
| `boardrevoke` | Revoke one of my offers — terminal, from any same-seed machine. |
| `offerdismiss` | Settle a boot-retired offer (`revoked_on_open`) as plain `revoked` instead of reviving it. Strict: any other state is refused, so a mistargeted id can't retire a live offer. |
| `revokeoffersforcoin` | Withdraw every live offer whose pair involves a coin (`coin_id`) — Satchel calls it before removing/reconfiguring a coin so its offers de-list cleanly. |

## Private (off-market) offers

| Method | Purpose |
|---|---|
| `makeprivateoffer` | Produce a signed `pactoffer1:` slip; never posted to a board. |
| `takeoffer` | Take a slip received over chat (per-chain minimum-leg check and coin-fingerprint check as for a board offer). |
| `listprivateoffers` | My outstanding private offers. |
| `cancelprivateoffer` | Cancel a private offer. |

## Fees / wallet

| Method | Purpose |
|---|---|
| `estimateswapfees` | Per-leg fee estimate (`platform_fee_sat:0`). Params: `give_coin`, `get_coin` only. |
| `estimatesendfee` | Fee preview for the wallet send form. Params: `chain`. Returns `{ min_sat_per_vb, fast, normal, slow }` — raw estimator answers as **decimal sat/vB at full sat/kvB resolution** (e.g. `1.08`) at 1/6/144-block targets, `null` where the estimator has no data. |
| `getbalance` | Balance for one chain: `balance_sat` (spendable — the only spend gate) plus display-only `pending_sat` and `immature_sat` (money still confirming / immature coinbase). |
| `getnewaddress` | Fresh HD address for one chain. |
| `sendtoaddress` | Send from one chain (broadcasts BIP125-replaceable). Params: `chain`, `address`, `amount`, optional `conf_target` (block target, default 6), optional `fee_rate` (explicit **decimal** sat/vB, e.g. `1.08`, above 0 and at most `500`, or ten times the coin's minimum where that is higher — wins over `conf_target`; carried internally at sat/kvB resolution, so the fraction is paid, not rounded away). The address may be bech32/bech32m or legacy base58 (P2PKH/P2SH) of that coin. `amount` may be the literal `"all"` to sweep the wallet — the fee then comes out of the swept amount. |
| `bumpfee` | RBF-bump an unconfirmed wallet send. Params: `chain`, `txid`, `fee_rate` (whole sat/vB — must beat what the tx pays now). Returns the replacement `txid`. Refuses a txid that funds a live swap — the engine manages those fees itself (see `get`/`setfeepolicy`). Satchel surfaces it for nodeless coins; a node-backed wallet is bumped with the node's own tooling. |
| `listtransactions` | Wallet activity of an Electrum-connected (nodeless) coin, newest first: `{ txid, direction, amount_sat, fee_sat?, vsize, confirmations, timestamp? }`. Node-backed coins refuse. |

## Diagnostics

| Method | Purpose |
|---|---|
| `dumpswap` | Secret-free per-swap bundle (`swap_id`): scrubbed record + the `pactd` log lines mentioning that swap. Works for v1, v2, and a pending take. Backs Satchel's **Dump logs** button. |
| `swapprogress` | Live snapshot of every active swap (confirmations + feerate, v1 and v2). Backs Satchel's active-swaps progress display. |

## See also

- [pact-cli](pact-cli) · [Running pactd](Running-pactd) · [Transports](Transports)

### Electrum TLS trust

`tlspin` accepts `["ssl://host:port", "inspect"]` or `["ssl://host:port", "forget"]` through the authenticated daemon RPC. Public CA certificates are validated by hostname and validity and can renew normally. Self-signed servers use trust on first use; first-contact interception is not excluded. Inspect and verify a changed self-signed certificate out of band before forgetting its pin, then restart pactd. A single-server fault assumption does not cover an attacker controlling all configured views.
