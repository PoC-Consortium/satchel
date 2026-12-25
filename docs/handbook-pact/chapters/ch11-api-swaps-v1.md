# API: v1 HTLC Swaps

This chapter documents the **v1 (HTLC)** swap RPCs. These drive a classic
hashlock/timelock atomic swap between two coins. The cross-chain mechanics —
why two timelocks, what each transaction does — are covered in the protocol
chapters; here we document the RPC surface only. For shared conventions see the
chapter "JSON-RPC Conventions". For v2 (Taproot/MuSig2 adaptor) swaps see the
chapter "API: v2 Adaptor Swaps".

> **Note** — *v1 (HTLC) and v2 (Taproot/MuSig2 adaptor) swaps are reviewed
> and live on mainnet.*

## Swap state machine

A v1 swap is a `SwapRecord` whose `state` advances through this enum
(snake_case in JSON):

```text
created → accepted → funded_a → funded_b → redeemed_b → completed
```

| State | Meaning |
|---|---|
| `created` | Offer created by the initiator; no on-chain action yet. |
| `accepted` | Counterparty accepted; both sides committed to terms. |
| `funded_a` | The first HTLC leg is funded on-chain. |
| `funded_b` | The second HTLC leg is funded on-chain. |
| `redeemed_b` | The B-side HTLC has been redeemed (secret revealed). |
| `completed` | Both legs settled; swap finished successfully. |

Terminal failure states:

| State | Meaning |
|---|---|
| `refunded` | A funded leg timed out and was refunded. |
| `aborted` | Swap cancelled before our HTLC funded. |

Two record flags qualify a terminal state. `settled` becomes `true` once the
settlement transaction of a `completed` or `refunded` swap is buried to the
leg's own confirmation depth; until then the scheduler keeps re-broadcasting
and fee-bumping it, and from then on it never queries the chain for that
record again (see "The Swap Lifecycle"). `settlement_loss` marks the rare
`refunded` record where both legs are spent but neither by us: our claim leg
was refunded and our funded leg redeemed by the counterparty.

## The `coin:amount` convention

`give` and `get` are strings of the form `coin:amount`, where `coin` is a
registry coin id and `amount` is a decimal in whole coin units — for example
`"btcx:1.0"` and `"btc:0.5"`. `t1`/`t2` are the two refund timelocks as
**absolute UNIX timestamps** in seconds (the initiator's leg A and the
participant's leg B respectively), compared against each chain's
median-time-past. `t2` must be earlier than `t1`. Off regtest the engine also
requires `t2` at least 3 hours away, `t1 - t2` at least 4 hours and `t1` at
most 48 hours away, each widened by the lock-time skew of a chain without
BIP113 (see "Timelocks & Action Deadlines"). The board and private-offer
methods take offsets in seconds (`t1_secs` / `t2_secs`) instead; they become
timestamps when the offer is taken.

## Read methods

| Method | Params | Returns | Mutates |
|---|---|---|---|
| `listswaps` | — | `[SwapRecord]` | no |
| `getswap` | `swap_id` | one `SwapRecord` | no |
| `listpendingtakes` | — | `[{ offer_id, from, body, created_at, last_error }]` | no |
| `swapprogress` | — | `[SwapProgress]` (below) | no |
| `listmyoffers` | — | `[{ offer_id, offer, state, created, valid_for, current_expiry, final_expiry, now }]` | no |

- `listswaps` — every v1 swap record for the active merchant. Each entry
  carries `source` — `"local"` (driven by this machine: own scope, or taken
  over) or `"foreign"` (another machine's swap on the same seed, followed
  read-only) — and `machine_label`, the short one-way label of the record's
  originating machine (for foreign swaps, which machine owns it). Both are
  computed server-side; the raw derive scope is never exposed.
- `getswap` — a single v1 record by `swap_id`, as stored (without the
  `source` / `machine_label` stamps).
- `listpendingtakes` — the takes **this side has sent** that the maker has not
  yet answered with an `init` (no `SwapRecord` exists yet — the UI's
  "initiating" pre-swaps). `offer_id` equals the eventual `swap_id`; `from` is
  the maker's identity; `body` is the signed offer body; `created_at` drives
  the 15-minute take timeout; `last_error` is why the maker's `init` last
  failed to process (`null` when none was seen).
- `swapprogress` — live per-swap progress for a UI, covering v1 and v2 swaps
  and followed ones. It is rebuilt on every scheduler tick and served from
  memory, so polling it costs no chain query; a settled swap drops out of it.
  Each entry: `swap_id`; `watching` — the current wait, one of
  `awaiting_lock`, `awaiting_claim` (waiting on the counterparty),
  `their_lock`, `our_lock` (a lock burying toward its depth), `funding` (our
  own funding pending or retrying) or `settlement` (our claim or refund
  burying); `coin` (display symbol of the watched leg); `confs` / `needed`
  (`0` in the awaiting phases); optional `blocks_elapsed` (awaiting and
  funding phases), `feerate_sat_vb` (settlement phase), `last_action` /
  `last_detail` (the latest scheduler event for the swap); and `updated_at`
  (UNIX seconds). Secret-free.
- `listmyoffers` — the maker's own offers (the My-offers view; also what feeds
  Satchel's boot-time revive dialog). `state` is the lifecycle state — `live`,
  `taken`, `revoked`, `expired`, or `revoked_on_open` (retired by the boot
  sweep and awaiting revive-or-dismiss; see the offer-lifecycle note in "API:
  Board, Private Offers & Fees"). `current_expiry`
  is the rolling expiry (last refresh + relay TTL, capped at `final_expiry`);
  `final_expiry` is the maker-set hard expiry (`created + valid_for`); `now` is
  the server timestamp for client-side countdown rendering.

## Lifecycle methods

| Method | Params | Returns | Mutates | Purpose |
|---|---|---|---|---|
| `offer` | `give`, `get`, `t1`, `t2` | `{ record, envelope }` | yes | Start a swap as initiator. |
| `acceptoffer` | `envelope` | `{ record, envelope }` | yes | Accept a received offer envelope. |
| `recv` | `envelope` | `{ record }` | yes | Ingest a counterparty reply envelope. |
| `fund` | `swap_id` | `{ record, envelope }` | yes (broadcasts) | Broadcast our HTLC funding tx. |
| `redeem` | `swap_id` | `{ record }` | yes (broadcasts) | Redeem the counterparty HTLC (reveals secret). |
| `refund` | `swap_id` | `{ record }` | yes (broadcasts) | Reclaim our funded HTLC after timeout. |
| `abort` | `swap_id`, `reason?` | `{ record }` or `{ cancelled_pending_take }` | yes | Cancel an unfunded swap, a v2 adaptor swap, or an unanswered pending take. |
| `takeover` | `swap_id` | `{ taken_over, swap_id, refund_only }` | yes | Adopt another machine's swap (same seed). |
| `tick` | — | `{ events:[…] }` | yes | Advance the scheduler one pass. |

- `offer` — initiates a swap with the given terms and returns the signed
  `envelope` to hand to the counterparty.
- `acceptoffer` — accepts a counterparty's offer `envelope`, returning a reply
  `envelope`.
- `recv` — ingests a counterparty envelope (e.g. an acceptance reply).
- `fund` — the manual lock, for a daemon started with `--manual-fund` and for
  recovery; `fund`, `redeem` and `refund` refuse a swap with a token leg, which
  drives itself. Builds and broadcasts our HTLC funding transaction, then **relays the
  `funded` envelope to the counterparty** (via the engine's notify path), so a
  manually or hand-recovered swap notifies the maker exactly like the automatic
  auto-fund path does. A swap funding spends **confirmed coins only**. If the
  confirmed balance is short but the total including your own unconfirmed
  change would cover it, the call fails with a "funding queued" wait rather
  than a plain insufficient-funds error; with the scheduler running, the
  auto-fund arm reports `funding-queued` and retries each tick until the
  change confirms.
- `redeem` — spends the counterparty's funded HTLC, revealing the preimage.
- `refund` — reclaims our own funded HTLC once its timelock has expired.
- `abort` — cancels the given `swap_id`; `reason` defaults to `"user aborted"`.
  **One method covers every in-flight card the UI shows**: it looks up `swap_id`
  as a v1 record first, then a v2 (Taproot) adaptor record, and — if neither
  exists — treats it as an *offer id* for a still-unanswered pending take
  (`listpendingtakes`) and cancels that instead, returning
  `{ cancelled_pending_take: <offer_id> }` rather than a record. A cancelled
  pending take best-effort notifies the maker with an `abort` envelope keyed by
  the offer id, so the maker's served-offer marker resolves it even though no
  `SwapRecord` ever existed on that side.
- `takeover` — starts driving a *followed* swap on this machine: another
  machine's swap on the same seed, or this machine's own after a
  scope-rotating re-import. Only call it once that machine is confirmed
  stopped — two live drivers can double-fund a swap. Dispatch covers v1 and v2
  ids alike. `refund_only` surfaces the adoption verdict: always `false` for
  v1 (no pinned payout destination); `true` for a v2 whose pinned
  cooperative-redeem payout wallet is not on this machine — **or whose
  ownership probe is inconclusive** (fail-closed) — meaning the swap is
  adopted but will ride to its timelock refund unless the owning wallet is
  attached. The gate re-probes per tick, so a later successful probe
  re-enables cooperative completion without another takeover. See "One seed
  on more than one machine" in the chapter "Seeds, Wallets & Merchants" and
  the takeover bullet in "Network Support, Reorgs & Safety".
- `tick` — runs one scheduler pass (board sync + engine tick) and returns the
  resulting `events`, each `{ swap_id, action, detail }` (`action` is a short
  tag such as `auto-fund`, `funding-queued`, `settled` or `error`). It also
  kicks a Nostr relay pass and the followed-swap import in the background
  without waiting for them. With `--tick-secs 0` this call is the only thing
  that advances swaps.

> **Warning** — `abort` is **refused once our HTLC has funded** (v1: `cannot
> abort: our HTLC is funded — use refund after the timelock instead`) or once
> our leg is funded (v2: `cannot abort: our leg is funded — use the
> timelocked refund instead`), and while a funding broadcast's outcome is
> still unknown (`funding outcome pending; cannot abort`). After funding, the only safe exits are `redeem` (if
> you can claim the counterparty's leg) or `refund` (after your timelock
> expires). Aborting a funded swap is not an option because the coins are
> already committed on-chain.

> **Note** — A v2 handshake that stalls before either leg is funded — stuck at
> `created` or `accepted` — also **self-aborts after 15
> minutes** (`PRE_FUNDING_TIMEOUT_SECS`) without any `abort` call or relay
> message: both sides' schedulers independently time out their own copy of the
> stalled handshake. `signed` is excluded from this auto-timeout, since funding
> may already be in flight by then. See the chapter "API: v2 Adaptor Swaps".
> A v1 swap stuck in `created` or `accepted` with nothing funded auto-aborts
> at the same 15-minute timeout (tick event `abort-timeout`). One case keeps
> waiting past it: an initiator whose funding is *queued* behind its own
> unconfirmed change is retried each tick for as long as the leg-A fund
> window is open.

> **Note** — **Every inbound relay handler is idempotent on re-delivery.**
> Relay delivery is at-least-once, and a re-sent message mints a fresh
> gift-wrap (fresh event id), so event-id dedup cannot collapse it. A repeat
> `take` for an offer already served to the same taker is therefore a no-op,
> surfaced as a `"take-duplicate"` tick event — **not** answered with an
> `abort` (an abort keyed to the offer id would delete the taker's still-live
> pending take and kill the handshake).
> The same invariant holds across the rest of the inbound set
> (`accept`/`funded`/`redeemed`/nonces/partial-sigs/`funding`/`abort`); a
> replayed v1 `funded` in particular never regresses `FundedB → FundedA` or
> re-arms auto-fund.

> **Note** — The `funded` envelope `fund` relays is an *accelerator*, not a
> requirement. Even if the relay message never reaches the maker, the swap still
> completes via chain-watching: both sides detect each other's legs on-chain and
> drive to redemption regardless. The relayed `funded` / `redeemed` messages only
> shave latency off that chain-watched path.

## Diagnostics

| Method | Params | Returns | Mutates |
|---|---|---|---|
| `dumpswap` | `swap_id` | `{ swap_id, pactd_version, record, log }` | no |

- `dumpswap` — returns a developer-shareable diagnostics bundle for one swap:
  its current `record` (the v1 `SwapRecord`, or the v2 `AdaptorSwapRecord` if the
  id is a v2 swap) plus `log`, the array of `pactd` log lines that mention that
  `swap_id` (the scheduler tags every event with `swap=<id>`). `pactd_version` is
  the engine's crate version. The dispatch tries the v1 store first, then the v2
  adaptor store, and — if `swap_id` matches neither — falls back to a pending
  take by offer id, so an "initiating" pre-swap that never became a `SwapRecord`
  can still be dumped for support.

> **Note** — `dumpswap` is **secret-safe by construction**. The record is passed
> through `scrub_secrets`, which redacts the v1 preimage and any secret-named
> field; the v2 adaptor record stores no secret (`t` is never persisted); and
> seeds, passphrases, and MuSig2 nonces never appear in a record or in the log.
> The bundle is safe to paste into a bug report. It backs Satchel's per-swap
> **Dump logs** button.
