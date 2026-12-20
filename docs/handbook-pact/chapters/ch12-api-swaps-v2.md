# API: v2 Adaptor Swaps

This chapter documents the **v2 (Taproot/MuSig2 adaptor)** swap RPCs. A v2
swap settles on the cooperative key-path (indistinguishable from an ordinary
Taproot spend) and uses a MuSig2 two-of-two with an adaptor signature instead
of an on-chain hashlock. The cryptographic rationale — why an adaptor, how the
MuSig2 nonce exchange binds the secret — is covered in the protocol chapter
"v2 Taproot/MuSig2 Adaptor Swaps". For shared RPC conventions see the chapter
"JSON-RPC Conventions"; for the simpler HTLC route see "API: v1 HTLC Swaps".

> **Note** — v2 adaptor swaps are **live on every network, including mainnet**.
> *v1 (HTLC) and v2 (Taproot/MuSig2 adaptor) swaps are reviewed and
> live on mainnet.*

## Swap state machine

A v2 swap is an `AdaptorSwapRecord` whose `state` advances through this enum
(snake_case in JSON):

```text
created → accepted → signed → redeemed_b → completed
```

| State | Meaning |
|---|---|
| `created` | Initiator created the adaptor swap; terms set. |
| `accepted` | Counterparty accepted the terms. |
| `signed` | Adaptor + partial signatures produced (`adaptor_assemble` moves the record straight from `accepted` to `signed`). |
| `redeemed_b` | The B-side has been redeemed (adaptor secret revealed). |
| `completed` | Both legs settled successfully. |

Terminal failure states: `refunded`, `aborted`. The record carries the same
`settled` and `settlement_loss` flags as a v1 record (see the chapter "API:
v1 HTLC Swaps").

The off-chain MuSig2 nonce and partial-signature round-trips all happen
*within* the `accepted → signed` transition, and funding and settlement both
run entirely *within* `signed` — they are sub-divided by the progress display
(`swapprogress`), never by state transitions.

## Handshake order

The methods below are **not** interchangeable — they must be driven in this
order to complete the MuSig2 / adaptor handshake:

```text
adaptorinit → adaptoraccept → adaptorrecv → adaptorfundingready
            → adaptornonces → adaptorsign → adaptorassemble
            → adaptorfund → adaptorredeem | adaptorrefund
```

`init`/`accept`/`recv` establish terms; `fundingready` registers the funding
outpoint; `nonces`/`sign`/`assemble` complete the MuSig2 adaptor exchange;
`fund` broadcasts; and the swap settles with `redeem` (cooperative path) or
`refund` (timeout path). See "v2 Taproot/MuSig2 Adaptor Swaps" for why each
step is required.

> **Note** — The cooperative key-path **redeem is NOT RBF-bumpable**; it commits
> at the live market rate, is broadcast non-replaceable, and is dragged through
> by a CPFP child. The single-key
> **refund IS bumpable**. Budget fees accordingly when settling near a
> deadline.

## Cancelling a v2 handshake

There is no separate `adaptorabort` RPC — v2 shares the `abort` method
documented in the chapter "API: v1 HTLC Swaps". Dispatch tries the v1 store
first, then falls back to the v2 adaptor store, so calling `abort` with a v2
`swap_id` cancels the adaptor record instead (internally `Engine::adaptor_abort`).
The same funding gate applies: **abort is refused once our own leg is funded**
(`funding_a_txid` for the initiator, `funding_b_txid` for the participant) —
past that point the timelocked refund is the only exit. An explicit abort is
also the one case that sends a best-effort `abort` envelope to the counterparty;
persisted MuSig2 nonce sessions are deliberately **kept**, since the store's
overwrite-refusal on an existing session is what guarantees an aborted swap can
never be signed again.

> **Note** — A handshake stalled in `created` or `accepted` — i.e. before
> either leg has funded — also **times out on
> its own after 15 minutes** (`PRE_FUNDING_TIMEOUT_SECS`, `engine.rs`), with no
> `abort` call and no relay message: each side's scheduler independently
> retires its own stalled copy of the handshake. `signed` is deliberately
> excluded from this auto-timeout, because by then a counterparty's funding may
> already be in flight.

## Read method

| Method | Params | Returns | Mutates |
|---|---|---|---|
| `listadaptorswaps` | — | `[AdaptorSwapRecord]` | no |

Entries carry the same `source` (`"local"` / `"foreign"`) and `machine_label`
fields as `listswaps` — a `"foreign"` record is another machine's swap on the
same seed, followed read-only until an explicit `takeover` (see the chapter
"API: v1 HTLC Swaps"). A v2 takeover's `refund_only` result flags an adoption
whose pinned cooperative-redeem payout wallet is not (provably) on this
machine — adopted, but riding to its timelock refund until the owning wallet
attaches.

## Handshake & lifecycle methods

`give`/`get` use the same `coin:amount` string convention as v1 (e.g.
`"btcx:1.0"`); `t1`/`t2` are the two refund timelocks as absolute UNIX
timestamps, with the same rules as v1. Both coins must have Taproot, so a
pair that includes `doge` or `pep` is refused.

| Method | Params | Returns | Mutates |
|---|---|---|---|
| `adaptorinit` | `give`, `get`, `t1`, `t2` | `{ record, envelope }` | yes |
| `adaptoraccept` | `envelope` | `{ record, envelope }` | yes |
| `adaptorrecv` | `envelope` | `{ record }` | yes |
| `adaptorfundingready` | `swap_id`, `txid`, `vout` | `{ envelope }` | yes |
| `adaptornonces` | `swap_id` | `{ envelope }` | yes |
| `adaptorsign` | `swap_id` | `{ envelope }` | yes |
| `adaptorassemble` | `swap_id` | `{ record }` | yes |
| `adaptorfund` | `swap_id` | `{ envelope }` | yes (broadcasts) |
| `adaptorredeem` | `swap_id` | `{ record }` | yes (broadcasts) |
| `adaptorrefund` | `swap_id` | `{ record }` | yes (broadcasts) |

- `adaptorinit` — initiate a v2 swap with the given terms; returns the offer
  `envelope`.
- `adaptoraccept` — counterparty accepts; returns a reply `envelope`.
- `adaptorrecv` — ingest a counterparty envelope into the local record.
- `adaptorfundingready` — register the funding outpoint (`txid`, `vout`) once
  the funding UTXO exists; returns an envelope for the counterparty.
- `adaptornonces` — produce and exchange the MuSig2 nonces.
- `adaptorsign` — produce the adaptor and partial signatures.
- `adaptorassemble` — assemble the partials into the final signature set.
- `adaptorfund` — broadcast our funding transaction. v2 fundings go out
  **non-replaceable** (no BIP125 signal): the funding txid is committed into
  the pre-signed redeems, so a fee bump is CPFP-via-change, never RBF (see
  the chapter "Fees, Fee-Bumping & Auto-Refund"). Both legs are funded from
  **confirmed coins only**; when confirmed coins are short but your own
  unconfirmed change would cover the amount, funding waits (tick event
  `funding-queued`) and the scheduler retries it each tick.
- `adaptorredeem` — settle on the cooperative key-path, revealing the adaptor
  secret. For the initiator this is the reveal, so the call enforces the
  leg-B gate itself, exactly as the scheduler does: leg B must be visible on
  chain, pay the negotiated script and amount, be `n_b` confirmations deep,
  and its payout address must belong to this machine's wallet. Otherwise it
  errors with `REFUSING to reveal t: …` and nothing is broadcast.
- `adaptorrefund` — reclaim our funded leg via the single-key timeout path.
