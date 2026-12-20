# API: Board, Private Offers & Fees

This chapter documents the board (Corkboard / Nostr) RPCs, the private
("trade-with-a-friend") offer RPCs, and the fee-estimation method. For shared
conventions see the chapter "JSON-RPC Conventions"; for the swap lifecycle
those offers feed into, see "API: v1 HTLC Swaps" and "API: v2 Adaptor Swaps".

## Board (Corkboard / Nostr)

An offer posted to the board fans out to every configured transport (HTTP
Corkboard URLs and/or Nostr relays). Reads are per-board: a `board` selector
chooses one transport rather than merging.

| Method | Params | Returns | Mutates |
|---|---|---|---|
| `boardlistoffers` | `board?` | `{ offers }` | no |
| `boardstatus` | — | `{ relays:[…] }` | no |
| `setblocklist` | `ids` | `{ blocked }` | yes |
| `getblocklist` | — | `{ blocked }` | no |
| `boardpostoffer` | `give`, `get`, `t1_secs`, `t2_secs`, `protocol?`, `ttl_secs?` | `{ offer_id }` | yes |
| `boardtake` | `offer_id` | `{ taken }` | yes |
| `boardrevoke` | `offer_id` | `{ revoked }` | yes |
| `offerdismiss` | `offer_id` | `{ dismissed }` | yes |
| `revokeoffersforcoin` | `coin_id` | `{ revoked }` | yes |

- `boardlistoffers` — lists offers from one board. The optional `board` is an
  HTTP Corkboard URL **or** the literal `"nostr"`; omitted, it defaults to the
  first configured board (`board '<name>' not configured` / `no boards
  configured` otherwise). Offers this merchant has itself withdrawn are left
  out even if a board still serves them. The listing is **hard-filtered for
  compatibility**:
  an offer whose protocol name this build does not speak, or whose signed
  `wire` epoch differs from what this build speaks for that protocol (an old
  or newer release still on the air), is dropped here — and at Nostr ingest,
  so it never even enters the local offer cache. Such postings are invisible,
  not badged. The same filter drops an offer whose **coin fingerprint**
  (`give_fp` / `get_fp` in the signed body) differs from this build's own
  definition of that coin, and one that carries no fingerprint for a coin
  other than `btcx`, `btc` or `ltc` (see the fingerprint note below).
- `setblocklist` — replaces the merchant's counterparty **blocklist** with
  `ids`, a JSON array of x-only hex identity keys (full-list semantics; ids
  normalize to lowercase, malformed entries are dropped). The engine's take
  arm drops a take from a blocked id **silently** — no reject envelope, the
  offer stays live, and the local `take-blocked` tick event (visible in the
  daemon log) is the only trace. Persisted per merchant, so it holds across
  restarts and with the app closed; Satchel mirrors its contact book's
  blocked standing here on every change.
- `getblocklist` — the stored blocklist, as `{ blocked: [ids] }`.
- `boardstatus` — relay connectivity for the header indicator and the
  Network monitor: one entry per configured Nostr relay,
  `{ url, connected, status, latency_ms, connected_since, attempts, success,
  bytes_sent, bytes_received }`. Empty when the Nostr transport is not
  configured. Needs no active merchant.
- `boardpostoffer` — posts a listing. `give`/`get` are `coin:amount` strings;
  `t1_secs`/`t2_secs` are the two timelocks **in seconds**. `protocol` (param
  4) optionally forces `"pact-htlc-v1"` or `"pact-htlc-v2"`; omitted, the
  engine picks the default for the pair (v1 HTLC wherever both coins have
  CLTV). Forcing v2 on a pair whose two coins do not both have Taproot —
  any pair with `doge` or `pep` — is rejected. The posted body carries this
  build's fingerprints of both coins. `ttl_secs` (param 5) sets the listing
  validity; omitted, it is 24 hours. The offer is published to the relays at
  once rather than on the next tick (as are takes and revocations).
- `boardtake` — takes a posted offer by `offer_id`.
- `boardrevoke` — revokes one of your own posted offers. A withdrawal is
  **terminal** — the offer never returns, and this holds from any machine on
  the same seed.
- `offerdismiss` — settles a boot-retired offer (state `revoked_on_open`, see
  the offer-lifecycle note below) as a plain terminal `revoked` instead of
  reviving it. **Strict on state**: any offer not in `revoked_on_open` is
  refused with its actual state named, so a mistargeted id can never retire a
  live offer. The board de-list already happened at revoke-on-open — this is a
  local state flip only.
- `revokeoffersforcoin` — withdraws **every** live offer whose pair involves
  `coin_id`, across all boards. Satchel calls this before removing or
  reconfiguring a coin, while `pactd` still has it configured, so the offers are
  cleanly de-listed rather than orphaned (#97); the terminal `revoked` also
  keeps them out of the relaunch's revive dialog.

> **Note** — **Offer lifecycle (revoke-on-open).** A posted offer's registry
> row advances `live` → `taken` | `revoked` | `expired` | `revoked_on_open`.
> On **open**, the engine sweeps the ledger instead of guessing what happened
> while it was down (clean close, crash, or a withdrawal from another machine
> it never saw): a `live` row past its own validity (`created + valid_for`)
> becomes terminal `expired`; a `live` row still within validity becomes
> `revoked_on_open` — firmly de-listed from every board with a signed
> revocation and *parked* for the UI's revive dialog. Revival is a **fresh**
> `boardpostoffer` with the same terms — a new id and full validity, which by
> construction also outruns any stale viewer-side deletion tombstone —
> followed by `offerdismiss` on the old row; plain dismissal settles it as
> `revoked` without re-posting. On a clean **close**, live offers are
> courtesy-de-listed from the boards with local rows untouched; the deletion's
> own relay echo is inert on the next boot *by state* (the withdraw-reconcile
> flips only `live` rows, and revoke-on-open has already moved them). The
> sweep fails closed while the seed is locked (it could not sign the
> revocations) and retries each tick until unlock. Finally, a **take is
> honored only on a `live` row** — a take against a parked, revoked, expired,
> or taken offer is permanently refused with the state named, so retirement
> binds even against a taker holding the maker's valid signature.

> **Note** — **Cumulative funds gate.** `boardpostoffer` rejects an offer the
> core wallet could not fund — and "fund" means the **sum** of the give-leg
> amounts across **all** your still-live offers in that coin, not just this one
> offer, plus per-offer funding-fee headroom (`Engine::ensure_can_fund_new_offer`
> → `committed_give_for_coin`). Because each offer is funded only when *taken*,
> advertising several offers whose give-legs together exceed your balance would
> let two of them be taken and only one funded; the gate stops that at post
> time. It is a best-effort pre-flight — in-flight takes are not subtracted and
> balances are not netted across coins. On failure the maker sees:
>
> ```text
> insufficient {coin_id} balance to advertise this offer: have {balance} sat,
> need ~{needed} sat ({amount} for this offer + {committed} already committed
> across {n_live} live offer(s) + ~funding-fee headroom). Withdraw or let some
> offers expire first.
> ```

> **Note** — **Minimum leg size.** `boardpostoffer` and `boardtake` both refuse
> a swap either of whose legs is below its chain's minimum
> (`min_leg_value_sat`, `ensure_leg_values_viable_on` in `swap.rs`). For
> `btcx`, `btc` and `ltc` that is `MIN_LEG_VALUE_SAT = 3430` sat: 330-sat
> segwit dust plus one worst-case redeem's fee (`REDEEM_TX_VSIZE = 155` vB ×
> the 20 sat/vB `OFFER_PLANNING_FEERATE`). The general rule
> (`min_leg_value_sat`) is
> `max(330, dust_floor_sat) + redeem_vsize × max(20, 2 × min feerate)`, with
> the redeem size of the leg's wrap, so a `doge` or `pep` leg needs at least
> 1,654,000 base units (0.01654 coin): the 0.01-coin dust floor plus a
> 327-byte P2SH redeem at 2000 per byte. A smaller leg could fund but then
> strand — too small to redeem *or* refund above dust once fees are paid near
> the deadline. The rejection names the leg, the chain's minimum and the
> coin:
>
> ```text
> {give|get} leg {amt} base units is below the {min} minimum for {coin_id} —
> too small to redeem or refund above dust once fees are paid near the
> deadline (spec §6.4)
> ```
>
> (A take is first checked against the flat 3430 floor, whose message reads
> `… is below the 3430-sat minimum — …`.)
>
> The floor is deliberately **not** enforced on the swap-processing path
> (`validate_structure`) — that would brick the refund of an already-created
> sub-minimum swap.

> **Note** — On Nostr the listing's expiry is **rolling**:
> `min(now + 1800s, created + ttl_secs)`. It is refreshed as the offer is
> republished, not pinned to `ttl_secs` from creation.

> **Note** — **Wire epochs:** the signed offer body and the `take`
> envelope both carry `wire` — the protocol family's wire-compatibility epoch.
> The current epochs are **v1 = 2, v2 = 3** (an absent field parses as 1).
> The taker
> refuses an offer whose `wire` differs from what its build speaks
> (`boardtake` errors up-front), and the maker refuses a mismatched take with
> a `take-rejected` reason ("incompatible release (protocol wire version) —
> please update Satchel") while the offer stays
> live. Handshake bodies (`init`/`accept`, both protocols) carry and validate
> the same field. Bump the epoch for any wire-breaking protocol amendment —
> mixed-epoch peers then gate cleanly instead of failing mid-handshake.

> **Note** — **Coin fingerprints (since v1.1.0, no epoch change):** the signed
> offer body carries optional `give_fp` / `get_fp`, and `init` bodies of both
> protocols carry optional `fp_a` / `fp_b` — the sender's fingerprint of each
> coin (spec §15). The wire epochs stay v1 = 2, v2 = 3; older peers ignore
> the extra fields. A v1.1.0 engine always sends them and checks what it
> receives: a mismatching offer is not listed and `boardtake` / `takeoffer`
> refuse it; a mismatching `init` is aborted with
> `coin "<id>" is defined differently by the other side (fingerprint …, ours
> …) — both must use the same coin pack`. A **missing** fingerprint is
> accepted only for `btcx`, `btc` and `ltc` held as shipped coins — the coins
> every earlier release defined identically — so a v1.0.x peer still trades
> those three. For any other coin, shipped or user pack, a missing
> fingerprint is refused (`the other side sent no fingerprint for coin "<id>"
> — it runs a release too old to trade this coin`). The exempt list is
> closed.

> **Warning** — **Stale takes are dropped.** The `take` envelope carries a
> signed `taken_at` timestamp, and the field is **required**: a `take`
> without one is treated as stale (its age saturates to "very old") and is
> silently dropped rather than served. The maker compares `taken_at` against
> its own `PRE_FUNDING_TIMEOUT_SECS` (15 minutes) **before** serving or
> revoking the offer: a take older than that — one that sat queued while the
> maker was unreachable, say — is dropped with no reply (the taker's own
> pending take pruned itself at the same timeout, so nothing is listening),
> and the offer stays live for the next taker. A future `taken_at` (clock skew) saturates to age zero rather
> than being rejected, so ordinary clock drift within the window is tolerated.

## Private (off-market) offers

A private offer is built and signed locally but **never posted to a board**. It
travels to a counterparty as a *slip* string (paste it into your own chat).
The methods mirror the board ones, but no board is touched.

| Method | Params | Returns | Mutates |
|---|---|---|---|
| `makeprivateoffer` | `give`, `get`, `t1_secs`, `t2_secs`, `protocol?`, `ttl_secs?` | `{ slip }` | yes |
| `takeoffer` | `slip` | `{ taken }` | yes |
| `listprivateoffers` | — | `{ offers }` | no |
| `cancelprivateoffer` | `offer_id` | `{ cancelled }` | yes |

- `makeprivateoffer` — builds and signs an offer, returning the `slip` string
  to hand to a friend. As with `boardpostoffer`, `protocol` is **param 4** and
  `ttl_secs` is **param 5** (both optional).
- `takeoffer` — takes a private offer from a pasted `slip`: decodes and
  verifies the signed offer, then relays a take to the maker.
- `listprivateoffers` — your own private offers, each
  `{ offer_id, give_asset, give_amount, get_asset, get_amount, t1_secs,
  t2_secs, created, expiry, expired }` (amounts in base units; `expiry` is
  `created + ttl`). A slip is valid for 24 hours unless `ttl_secs` says
  otherwise.
- `cancelprivateoffer` — cancels one by `offer_id`.

## Fees

| Method | Params | Returns | Mutates |
|---|---|---|---|
| `estimateswapfees` | `give_coin`, `get_coin` | fee preview (see below) | no |

`estimateswapfees` previews the on-chain fees for a prospective swap. It takes
**only** `give_coin` and `get_coin` (coin ids).

> **Note** — There are no `protocol` or `role` params: extra params are
> **not parsed** and have no effect. Legs are keyed solely off `give`/`get`
> (you fund what you give, redeem what you get), and the sizes are those of
> the v1 HTLC transactions.

The result shape:

```json
{
  "platform_fee_sat": 0,
  "give": {
    "coin_id": "btcx",
    "fee_rate_sat_per_vb": 5,
    "fee_rate_is_fallback": false,
    "legs": [
      { "name": "fund",   "vbytes": 0, "fee_sat": 0 },
      { "name": "refund", "vbytes": 0, "fee_sat": 0 }
    ]
  },
  "get": {
    "coin_id": "btc",
    "fee_rate_sat_per_vb": 5,
    "fee_rate_is_fallback": false,
    "legs": [
      { "name": "redeem", "vbytes": 0, "fee_sat": 0 }
    ]
  }
}
```

- `platform_fee_sat` is always `0` — the board takes nothing.
- The `give` side covers the `fund` and `refund` legs; the `get` side covers
  the `redeem` leg. Each leg reports `{ name, vbytes, fee_sat }`.
- `fee_rate_is_fallback` is true when a live fee estimate was unavailable
  (coin unconfigured or unreachable) and the built-in fallback rate was used:
  1 sat/vB, or the coin's own minimum feerate where that is higher. A live
  rate is floored at the coin's minimum the same way.
- `vbytes` are fixed planning sizes per transaction type; a coin whose HTLC
  is P2SH-wrapped (`doge`, `pep`) reports the larger legacy sizes.
- The two coins must differ and both be defined on the active network; the
  preview never fails merely because a node is down.
