# Fees, Fee-Bumping & Auto-Refund

Atomic swaps are fee-sensitive in a way ordinary payments are not: a redeem
that fails to confirm before a timelock matures can cost a party its funds (see
the chapter "Timelocks & Action Deadlines"). Pact therefore treats fee-bumping
and auto-refund as first-class, scheduler-driven mechanisms. This chapter
covers how v1 and v2 bump stuck spends — including the important v2 asymmetry
where one path can be bumped and one cannot — the funding-bump nurse, and how
the engine fires the timelock refund automatically and safely.

All the numeric fee parameters in this chapter are a **single configurable
policy** (`FeeBumpPolicy`, `crate::fee_policy`) rather than scattered constants.
See "Configurable fee policy" at the end of this chapter.

## The unified fee-bump strategy (market-tracking)

Every local fee-bump in Pact — the v1 redeem and refund, and the v2 single-key
refund — shares **one** strategy (`maybe_bump` and `adaptor_bump_refund`,
`engine.rs`). It is market-**tracking**: a bump never adds a blind percentage
per tick, it follows the live estimate and is gated on block height and
mempool state, so a spend can never ratchet its fee far above a quiet
market.

**Two value-capped targets — funding vs. claim** (`FeeBumpPolicy::target_feerate`
and `::claim_feerate`, `fee_policy.rs`). They differ only in the ceiling:

```text
funding: target = min(market, value_at_risk × FEE_CAP_PCT / vsize, max_feerate_sat_vb).max(1)
claim:   target = min(market, value_at_risk × FEE_CAP_PCT / vsize).max(1)
```

- `market` is the backend's live feerate estimate, so the bump **never bids
  above what the network is charging**.
- `value_at_risk × FEE_CAP_PCT / vsize` is the **value-at-risk cap**: with
  `FEE_CAP_PCT = 100` (a hardcoded constant, `fee_policy.rs`, *not* a knob)
  the absolute fee can never exceed the amount being claimed. This is Eclair's
  rule — "it wouldn't make sense to pay more in fees than the amount we're
  trying to claim on-chain."
- **The `max_feerate_sat_vb` ceiling (default 500) applies to FUNDING only.** A
  redeem or refund that fails to confirm before its timelock loses the whole leg,
  so near a deadline paying the real going rate — even above 500 sat/vB during a
  genuine mainnet spike — is value-justified insurance, bounded only by the value
  cap (`claim_feerate`). Funding is a pre-commitment spend with no counterparty-
  refund race, so it keeps the flat ceiling. The estimator's own sanity clamp was
  correspondingly raised to 10 000 sat/vB (an overflow guard, **not** the fee
  cap) so a real spike shows through to the claim path.
- The result is floored at 1 sat/vB. The nurses carry feerates in sat/kvB,
  the estimator's native unit, so a fractional market such as 1.4 sat/vB is
  not rounded down to 1 on the way.

**Two floors under the market term.** A feerate the *estimator* produced is
never taken below 1 sat/vB or the coin's own minimum (`min_feerate_sat_kvb`
from the coin pack), whichever is higher. A feerate a *user* names
explicitly (an ordinary wallet send or bump) is held only to the coin's
minimum, which may be fractional — 0.1 sat/vB on Bitcoin and BTCX (Litecoin:
10 sat/vB; Dogecoin and Pepecoin: 1000 base units per vB). Swap
spends always take the estimator path.

Around that target, the loop applies three gates:

- **Block-driven cadence** (`last_action_height` on the swap record). The loop
  acts **at most once per block**; if the tip has not advanced since the last
  action it does nothing — a back-off when the chain is quiet.
  One deliberate exception: a **redeem** inside the final 90 minutes before its
  confirm-by deadline re-arms **every tick** (`REDEEM_FINAL_BAND_SECS = 5400`)
  — per-block cadence bumps at the first tick of a block
  interval and then goes deaf for the rest of it, which on an hour-long block
  is exactly the wrong moment to be deaf. The gates below still bound the
  cost: a flat market stays a no-op at any cadence. Refunds are always
  once-per-block.
- **BIP125 Rule-4 gate.** A replacement is broadcast only when `target` clears
  the current feerate by the node's **incremental-relay fee** (`getmempoolinfo`
  → `incremental_relay_feerate`). If the market has not risen —
  or we are already paying enough — there is nothing relayable to do, so the
  loop emits no replacement. When a bump *is* warranted, the replacement's
  **absolute** fee is also floored at `old_fee + incremental_relay_feerate ×
  vsize`: because `old_feerate` is a truncated `old_fee / vsize`, a target built
  purely from the feerate can otherwise land just below the node's absolute Rule-4
  minimum and be rejected (`-26`, "insufficient fee, rejecting replacement").
  Flooring the absolute fee guarantees that a bump the engine decides to make is
  one the node will accept.
- **Evicted-only rebroadcast** (`reanchor_if_evicted`). When no bump is
  warranted, the engine re-broadcasts the *same* transaction (same txid —
  invisible to the wallet) **only if it actually fell out of the mempool**. In
  steady state the tx is present, so this is a silent no-op.

A dust guard still applies: a target whose `new_fee` would push the swept output
below that output type's real dust threshold (`dust_threshold`, `swap.rs` —
Core's `minimal_non_dust`, line-for-line: **294** sat P2WPKH, **330** P2TR/P2WSH,
**546** legacy P2PKH) is treated as "no bump" and falls through to the
evicted-only rebroadcast path rather than dusting the output. The flat
`DUST_LIMIT_SAT = 546` is stricter than the network for SegWit outputs, so it
is used only as the conservative floor on the v2 CPFP child value, where
skipping a near-dust fee-bump child never strands funds. On a chain whose pack sets a flat
`dust_floor_sat` (Dogecoin, Pepecoin: 1,000,000 base units) the v1 redeem and
refund use the larger of the two as their minimum output.

**Deadline-aware redeem escalation.** The market-tracking baseline keeps fees
cheap when there is time, but a pure market follower never reacts to the *clock*:
in a flat market a marginal redeem can sit unconfirmed into its timelock and lose
the leg. So the **redeem** nurse (v1 RBF and v2 CPFP alike) is deadline-aware —
as the redeem's confirm-by deadline nears it escalates the estimator's
`(conf_target, estimate mode)`, keyed off absolute time-to-deadline thresholds
(`redeem_conf_target`):

```text
remaining > 6 h           → (funding conf-target, economical)   [= 3 on Bitcoin]
6 h ≥ remaining > 3 h     → (3, conservative)
3 h ≥ remaining > 90 min  → (2, conservative)
remaining ≤ 90 min        → (1, conservative)
```

The relaxed baseline is **not** a flat `estimatesmartfee(6)`: it is the coin's
wall-clock-normalized ~30-min **funding class** (`funding_conf_target`, = 3 on
Bitcoin — see "The funding-bump nurse" below), because a claim is the leg a
human is actively waiting on. The same funding-class rate also prices the v1
**initial** redeem builds (both legs) and the v2 negotiated cooperative-redeem
feerate — the signing-time commitment that can never be re-signed. The final
`conf_target = 1` band arms a full **90 minutes** out (a single block can take
an hour, so the §7.4 margin becomes a reserve, not the primary buffer), and
inside it the bump **cadence** escalates too: once-per-block becomes every tick
(`REDEEM_FINAL_BAND_SECS`, the cadence exception above). Deadlines: the
initiator's leg-B redeem → `T2` (less the chain's lock-time skew); the
participant's leg-A redeem → `T1 − redeem-a margin`. These are what the
escalation counts down to, not cutoffs: a participant whose claim is still
unconfirmed at `T1` stays in the final band and keeps bidding while the
output is unspent. Escalation only raises the *market* term — the value-at-risk
cap still bounds the absolute fee, so it is insurance, never overpay. Refunds
keep the cheap flat-6 baseline and the once-per-block cadence — we are the only
spender, no counterparty race, so escalation buys nothing. Regtest is exempt
(test-feerate override).

## v1 fee-bumping (RBF)

In v1 **both** the redeem and the refund are RBF-bumpable. Both spends signal
RBF (`nSequence = 0xFFFFFFFD`), and because the v1 keys sign deterministically
(ECDSA), the engine can re-sign a higher-fee replacement unilaterally
(`maybe_bump`). Both follow the **unified market-tracking strategy** above:
`target_feerate` toward the live market, at most once per block (every tick for
a redeem inside the final 90-min band), only when the target clears the BIP125
Rule-4 floor, otherwise a silent evicted-only rebroadcast.

**Durable before broadcast.** A claim or refund, in both protocols, is
written to disk — signed transaction and new state — *before* it is
broadcast, and a broadcast that did not land is retried from those bytes on
the next tick. A crash between signing and sending therefore never loses a
reveal that may already be on the wire. A broadcast rejected because the
input is already spent is not retried blindly: the record steps back to a
non-terminal state and chain reconciliation decides who settled.

**RBF-race safety (`nurse_settlement`).** Every replacement creates a race:
the *pre-bump* version can win the block while the record tracks the
replacement. The settlement arms therefore nurse through a wrapper with two
protections, in order:

1. **Adopt the winner** (`adopt_settlement_winner` → `settlement-pointer-heal`).
   When the HTLC outpoint is spent by a *different* tx that is provably our own
   settlement — it pays the recorded destination, or (redeems only) its witness
   reveals the swap preimage — `final_*` is re-pointed at the mined winner and
   the confirmation watch converges on the version the chain picked. The
   settlement twin of `funding-pointer-resync`. A preimage-revealing spend of a
   *refund* leg is never adopted: that is the counterparty's redeem winning a
   §7.4 window race, which only reconciliation may judge.
2. **A spent input is a question, never an error.** A rebroadcast or bump
   rejected `-25 bad-txns-inputs-missingorspent` (or a mempool conflict) means
   some other version settled the HTLC: the arm emits `settlement-conflict` and
   re-arms the chain reconciliation, whose terminal matrix decides who
   settled. It is never surfaced as a tick error that would stop the arm.

**Losing a race is recorded, not hidden.** Reconciliation also runs for
`Completed` and `Refunded` records that are not yet settled (below): it adopts
the transaction that actually won, clears a claim of ours that lost, and
records the loss. Two cases follow from that:

- An **initiator in `redeemed_b`** (reveal broadcast, not yet final) still
  checks her own leg-A refund on every tick, including when nursing the
  reveal fails or chain B is unreachable. If her reveal loses to Bob's
  leg-B refund, she refunds leg A at `T1` like anyone else; a reveal that
  became final in the same tick prevents the refund. The published reveal
  stays on record either way.
- A **participant whose leg-A claim loses** to the initiator's refund ends
  with the loss recorded, not with a claim that looks pending forever.

**The settled latch.** The settlement watch has an end. Once a
Completed/Refunded record's settlement tx is buried to the leg's own depth
policy (`n_a`/`n_b` — the depth the swap already trusted against reorgs for
its locks), the tick persists `settled = true`, emits one `settled` event (or
a `reconciled` event when reconciliation was what booked it), and never
queries the chain for that record again: no nurse arm, no `swapprogress`
line (v1 and v2 alike). Finality uses the *minimum* confirmation count over
the answering chain views (`tx_confirmations_min`); on mainnet, when no node
of your own answers, two public servers must agree before a record is
settled. A terminal record therefore costs nothing per tick, however long a
merchant's history grows. Records written before the field existed load as
unsettled and latch on their first tick.

## v2 fee-bumping: a split design

v2 is asymmetric, and the asymmetry is load-bearing (spec v2 §8):

| v2 spend | Bumpable? | Why |
|---|---|---|
| Single-key CLTV refund | **Yes**, RBF | single-key, deterministic re-sign |
| Cooperative MuSig2 key-path redeem | **No** | fee sealed into the pre-signed adaptor sighash |

### The refund is RBF-bumpable

The v2 single-key refund (`adaptor_bump_refund`) bumps exactly
like v1: the same **unified market-tracking strategy** (block-driven cadence,
value-capped `target_feerate`, BIP125 Rule-4 gate, evicted-only rebroadcast),
with a deterministic single-key Schnorr re-sign and an RBF sequence. No
interactive ceremony is needed because the refund tapleaf is single-signature
(see the chapter "v2 Taproot/MuSig2 Adaptor Swaps").

### The cooperative redeem is NOT bumpable

The cooperative key-path redeem's fee is fixed at signing time: the fee is part
of the sighash the MuSig2 adaptor session signed, and re-signing would require
re-running the interactive ceremony. The engine cannot raise it after the fact.
Two mitigations make this safe in practice.

**(a) Commit the fee at init.** The adaptor redeem feerate is fixed *before*
signing (`adaptor_redeem_feerate`):

```text
adaptor_redeem_feerate = live market estimate at the funding conf-target
                         (the ~30-min class; 3 on Bitcoin)
                         clamped to [MIN_REDEEM_FEERATE = 1, MAX_REDEEM_FEERATE = 500] sat/vB
                         fallback 20 sat/vB if no backend is reachable
```

The redeem commits at the **funding-class market rate, with no over-provision** — the
CPFP child below is what lifts it if the market climbs while it's pending.
Regtest is not special-cased: it has no fee history, so the estimate lands
on its ≈1 sat/vB floor (`MIN_REDEEM_FEERATE`) like any other quiet chain. Note
the clamp here is the **protocol** bound `MAX_REDEEM_FEERATE` (the value is
negotiated into the init message and validated by the counterparty), *not* the
local `max_feerate_sat_vb` bump ceiling.

The participant checks the committed rate from his side too. An `init` whose
`redeem_feerate_a` (the fee of the leg-A redeem *he* will have to get
confirmed) lies outside `1..=500` sat/vB, or below about three quarters of
his own current estimate for that chain, is refused before anything is
signed ("initiator redeem fee is below our local claim policy"). A current
estimate cannot guarantee relay hours later, which is what the child is for.

**(b) The CPFP redeem-bump child (v2+).** Because the committed redeem is priced
at market (not padded), the CPFP child is the **primary** accelerator, not just a
fallback: if the market rises while the redeem is pending, the claimer drags it
through with a child-pays-for-parent transaction (`adaptor_cpfp_bump`):

- The child spends the redeem's **own vout 0** — the claimer's wallet-owned
  sweep output — so it is self-funded and needs no extra inputs.
- The child signals RBF, so the *child* itself can be bumped further.
- Child vsize is `CPFP_CHILD_VSIZE = 150`.
- It emits `adaptor-cpfp` / `adaptor-rebroadcast` events.
- The child's package target is **deadline-aware** (see "Deadline-aware redeem
  escalation" above): as `T2` (initiator) or `T1 − margin` (participant) nears it
  escalates `conf_target` through the 6 h / 3 h / 90 min bands — re-arming every
  tick inside the final band — and it is bounded by the sweep output's value — if that
  output is too small to fund the child to the target, the shortfall is logged
  rather than silently under-bumped.

**Package submission where the node supports it.** On a Core-RPC backend the
parent and its signed child are handed to the node together
(`submitpackage`), so a parent the mempool would reject on its own — its
committed fee has fallen below the node's admission floor — can still be
relayed with its child. A node without that RPC gets the two transactions
one after the other, and so does the nodeless (Electrum) wallet: there the
parent must be relayable by itself, and a child can only speed it up. When
the parent was rejected, the child is priced above the parent's own rate and
the node's current mempool minimum even if the estimator is stale. Exercised
by `test_adaptor_redeem_cpfp` (and `..._ltc`, on litecoind).

> **Note** — The cooperative redeem is not RBF-bumpable, so it commits at the
> market rate up front and relies on a CPFP child to drag the parent through if
> conditions tighten before the deadline. The single-key refund path is always
> bumpable, so the *funder* is never stuck. See the chapter "Network Support,
> Reorgs & Safety".

## The funding-bump nurse

The redeem and refund spend an existing HTLC output, so their fees come *out of
that output*. The **funding/lock** is different: it is the only wallet-funded
action in a swap — if the market rises above the rate the lock went out at,
it can sit unconfirmed. The funding nurse handles that. It runs each scheduler tick while our own funding is **unconfirmed** and we
are still before that leg's fund-margin deadline, and chases the current market:

```text
target = min(market, max_feerate_sat_vb, funding.reservation_mult × old_feerate)
```

where `old_feerate = fee / vsize` of the broadcast funding (recomputed live, not
persisted). The `reservation_mult × old_feerate` bound keeps the bump within the
balance the pre-flight funds gate (`ensure_can_fund`) set aside as headroom.

**The `market` estimate is a per-coin ~30-min target, not a blind 6 blocks.**
Everywhere funding picks a feerate — the initial broadcast, this nurse, and the
funds-gate headroom — it uses `estimatesmartfee(conf_target)` where `conf_target`
is derived from the coin's block spacing (`funding_conf_target_for`, `chain.rs`):

```text
funding conf_target = clamp(1800 / target_spacing_secs, 1, 6)
```

so a lock targets confirmation within roughly half an hour on any chain rather
than a fixed 6-block target, which is a full **hour** on Bitcoin's 10-min blocks.
Bitcoin (600 s) → **3**; Litecoin (150 s) → 12 clamped back to the standard
**6** (6 blocks ≈ 15 min is already inside the budget); BTCX (120 s) → **6**. The
30-min cap only ever pulls the target *faster* on slow chains — it never prices a
fast chain below the `estimatesmartfee(6)` baseline, and it needs no
per-coin config (block spacing is already in the coin pack). The redeem's relaxed
baseline reuses this same funding class (see "Deadline-aware redeem escalation"
above); refunds keep their flat 6.

The rate a funding goes out at is also bounded (`funding_fee`): by the
per-chain fee ceiling, and — once a swap is agreed — by a budget relative to
the leg (the feerate in sat/kvB never exceeds half the leg amount in sat,
nor falls below the chain's minimum), so a fee spike after the handshake lowers the chosen rate instead
of producing a new refusal that would strand the counterparty. The economics
are checked earlier, where saying no is free: posting or taking an offer is
refused off regtest when a leg is smaller than its dust base plus a redeem
at three times the current rate ("leg too small for current settlement fee
reserve"), or when the current funding rate already exceeds that budget.

This is **liveness, not safety**: a funding that can't keep up simply stalls and
the timelock refund returns the coin — never a loss. The two protocols bump
differently, and the asymmetry mirrors the redeem/refund split:

| | v1 funding | v2 funding |
|---|---|---|
| **Mechanism** | RBF (`bumpfee`) | CPFP-via-change |
| **Broadcast** | explicitly BIP125-replaceable (the nurse's RBF is accepted) | **non-replaceable** — no BIP125 signal (Core `{"replaceable": false}`, bdk `ENABLE_LOCKTIME_NO_RBF`), so an external wallet won't even offer a bump |
| **Why** | the only outpoint-dependent downstream tx is the **single-key** refund — re-sign it locally against the new outpoint | the outpoint feeds the **2-of-2 MuSig2** adaptor sigs already exchanged; RBF would invalidate them, so spend the change output instead and keep the outpoint fixed |

- **v1 (`maybe_bump_funding_v1`).** RBF via the wallet, then re-locate the HTLC
  output **on the wallet's own copy of the replacement** (`wallet_tx`, a purely
  local read — the RBF keeps the lock byte-identical but its *index* can move,
  and a chain server may not have indexed a seconds-old tx yet), rebuild + re-sign the single-key
  CLTV refund against the new outpoint, and persist pointer + refund in one
  atomic put. Safe for the counterparty: they detect the lock by
  **scriptPubKey, not txid** (`find_funding` → `scantxoutset`), so an RBF that
  keeps the HTLC output identical is invisible to them — and the nurse runs only
  while the funding is unconfirmed, before they have waited out the
  confirmations. The funding is broadcast explicitly BIP125-replaceable so
  `bumpfee` is accepted. A crash mid-bump — or bookkeeping that still failed —
  self-heals on the next tick: the drive arms re-adopt a stale pointer from
  chain truth (`maybe_resync_funding_v1` → `funding-pointer-resync`: the record
  names a dead outpoint while the derivable HTLC script has a live one; the
  refund is re-signed in the same put). The refund path repeats the same
  check at `T1`/`T2`, so a refund is never aimed at a dead outpoint.
- **v2 (`maybe_bump_funding_v2`).** A CPFP child spends the funding's
  wallet-owned **change** output, leaving the funding outpoint — and therefore
  the exchanged adaptor sigs and the refund — untouched. The v2 funding is
  broadcast **without** the BIP125 signal: nothing may ever RBF it (its txid
  is committed into the pre-signed MuSig2 redeems), and the non-signal keeps
  external wallets from even offering a replacement. A funding with no change
  output (exact-UTXO) cannot be CPFP'd → it stalls → refund (acceptable).

A recoverable `bumpfee`/sign failure (e.g. insufficient funds — the funds gate
is a soft pre-flight, not a lock — or a not-replaceable tx) is a graceful
skip event for that tick, never a crash: the funding stalls and refunds.

**Fundings spend confirmed coins only.** Wallet coin selection is
confirmation-blind by default, so a second swap's funding could chain on the
first funding's *unconfirmed change* — and the nurse's RBF of that parent
would then orphan the child funding permanently (gone from every mempool,
nothing on chain to re-adopt). Three rules make that shape unrepresentable:

- **Confirmed-only selection.** A v1 funding goes out via
  `wallet_send_confirmed` — Core's `send` with `options.minconf = 1`, the
  nodeless wallet with every unconfirmed UTXO marked unspendable. v2 follows
  the same rule on **both** legs through `wallet_build_funding`, which builds
  a non-replaceable transaction from confirmed coins only (Core
  `fundrawtransaction` with `minconf = 1`, the nodeless wallet's
  confirmed-only selection): leg A is built, **persisted, then broadcast** —
  a retry re-sends the same bytes instead of building a second funding — and
  leg B is built and held until the swap is `signed` and leg A is deep. The
  v2 funding txid is committed into the pre-signed MuSig2 redeems, so an
  orphaned v2 funding would invalidate the whole signed bundle. A v2 funding
  short on confirmed coins queues like v1 (`funding-queued`) and the
  scheduler's `adaptor_retry_funding` arm retries it each tick, relaying
  `funding_ready` once it lands. Core forks older than 25.0 (Litecoin Core
  0.21) reject the `minconf` option outright (`-3 Unexpected key minconf`);
  both paths then fall back to selecting confirmed inputs themselves
  (`listunspent 1`, largest first, with a fee allowance) and hand them to
  `send` / `fundrawtransaction` with `add_inputs: false` — same rule, same
  queue on a shortfall. Ordinary sends and sweeps
  deliberately keep the wallet's normal selection — spending one's own unconfirmed change
  is normal wallet behavior; only *fundings* must never sit on a replaceable
  parent.
- **Queued, not failed** (`funding-queued`). When confirmed coins are short
  but the wallet's total spendable — own pending change included — covers the
  amount, the funding is queued behind a confirmation (typed `FundingQueued`):
  the auto-fund retry arms narrate it each tick, and the C8 pre-funding
  stale-abort retries the fund and keeps waiting while the §7.4 fund window
  (initiator: T1 − fund-margin; participant: T2 − fund-margin) is open. The
  cost is about one block of latency against a fund window measured in hours;
  past the window the handshake aborts cleanly, nothing locked.
- **Descendant belt** (`funding-bump-skipped-descendants`). Both wallet
  backends refuse to RBF-replace a tx whose outputs are spent by other wallet
  txs (Core's own `bumpfee` rule; the nodeless wallet enforces it too),
  and the nurse reports that refusal distinctly. With confirmed-only funding
  no *swap* funding can be such a child — this protects the one chained shape
  still allowed: an ordinary send the user chained on a funding's change.

**Never pay twice.** A v1 funding is a wallet send whose result can be lost
(a crash, a timed-out RPC). The engine therefore writes a durable attempt
marker before the send and the txid immediately after it. A retry first
looks for the earlier payment — the recorded txid, the wallet's own history,
the chain — and adopts it. If the first attempt's outcome cannot be
established, the engine **refuses to send again**: an unknown outcome never
authorises a second payment, and the pre-funding timeout and a manual
`abort` both respect a pending marker. Only a definite pre-send rejection
(bad argument, locked wallet) clears it. A funding blocked this way needs
the operator to look at the wallet; it is the deliberate price of never
double-funding.

> **Note** — The nurse is the **only** legitimate bumper of a live swap's
> funding. The wallet-level `bumpfee` RPC (chapter "API: Node, Seed,
> Merchants, Coins") refuses a txid that funds a live swap — v1 HTLC and v2
> funding txids alike — with `<txid> funds live swap <id> — the swap engine
> manages its fee (see get/setfeepolicy), bumpfee must not replace it`. A
> hand-RBF of a v2 funding would change its txid and invalidate the
> pre-signed MuSig2 redeems; v1 fundings are re-bumped under the swap's own
> `FeeBumpPolicy`. Satchel likewise hides its Bump action on those rows.

## Auto-refund

The refund is the safety net: if a counterparty disappears after a leg is
funded, the funder gets its coin back once the leg's timelock matures. It is
scheduler-driven and clock-based — the operator does nothing.

### v1 auto-refund

The v1 refund is **signed and persisted at funding time** (`refund_tx_hex` on
the record). The fully-signed refund transaction exists on disk the instant a leg is funded,
ready to broadcast even across a daemon restart.

It fires from `try_refund_due`, which broadcasts only when **both**
conditions hold:

```text
tip_median_time_min() ≥ locktime      (the least-advanced answering view's MTP has reached T)
AND the HTLC output is still unspent
```

`tip_median_time_min` is the lowest MTP among the views of *that leg's chain*
that answer (your node, Electrum servers). It is conservative — the refund
is only sent once even the laggiest answering view would accept its locktime
— but it does not wait for views that are down: one answering view is
enough, since a refund sent too early is simply rejected by consensus and
retried. The other chain plays no part: an outage of chain B never holds
back a due leg-A refund.

Several safety details:

- **M7 guard.** `refund()` refuses to broadcast a refund that would *race a
  counterparty redeem*. If the counterparty has already redeemed (or could),
  the engine does not fire a refund that the chain would reject or that could
  double-spend the wrong way.
- **`-27` is success.** A node returning `-27` ("transaction already in block
  chain" / already known) is treated as success, not an error — the refund (or
  an equivalent) is already on chain.
- **Armed until N-deep.** The refund stays armed until the redeem is confirmed
  `N` blocks deep (spec §9.5), so a shallow reorg that un-confirms a redeem
  re-arms the refund.

### v2 auto-refund

The v2 refund is **not** pre-signed at funding. It is re-derived from the seed
on each call (`adaptor_refund`): a single-key,
deterministic, unattended-safe Schnorr spend over the CLTV tapleaf. Readiness
is the same MTP test:

```text
tip_median_time_min() ≥ leg.locktime
```

Re-deriving from the seed (rather than persisting a signed tx) is possible
because the refund key is a deterministic seed branch and the refund path needs
no MuSig2 nonce — so a daemon that has lost its session state can still
refund. If the recorded funding outpoint is gone but the leg's output exists
at another outpoint with the exact value (the funding was replaced), the
refund is built against that one; the cooperative redeem never is. This is
the design asymmetry to remember: **v1 pre-signs the refund; v2 re-derives it.**

> **Note** — Both versions refund off the chain clock (MTP), never off local
> wall-clock alone. A timelock is "mature" only when the chain's median time
> past actually reaches it.

## Confirmation depth as the reorg-finality knob

How many confirmations the engine waits for before treating a leg as final is
the per-coin reorg-finality knob (`default_confirmations`):

| Chain class | Default confirmations |
|---|---|
| Regtest | 1 |
| Fast chain (< 5-min block spacing; BTCX ≈ 120s) | 10 |
| Slow chain (≥ 5-min spacing; BTC ≈ 600s) | 6 |
| Pack sets `default_confirmations` (mainnet/testnet; DOGE, PEP: 20) | the pack's value |

Override per coin via `Engine.coin_confirmations` (`satchel.json` →
`--coin-confs`). On mainnet and testnet the value is clamped into the
`[2, default]` band — the default is also the maximum (spec §7.3);
regtest floors at 1, uncapped. Within the band,
deeper confirmations mean stronger reorg
protection at the cost of a slower swap; this is the dial an operator turns to
trade finality against speed. See the chapter "Network Support, Reorgs &
Safety".

## Configurable fee policy

The numeric fee parameters are one struct, `FeeBumpPolicy` (`crate::fee_policy`),
owned per-merchant by pactd's store and surfaced as typed RPC:

- `getfeepolicy` / `setfeepolicy` — read and update over JSON-RPC (each field a
  plain typed param, no JSON blob), callable from the CLI like any other method.
  A change is validated, applied to the live engine, and persisted, so it
  survives a restart with no Satchel involved.
- **Satchel → Settings → Fees** edits the **active merchant's** policy over the
  same RPC (applied live, no relaunch). It exposes two knobs
  (`max_feerate_sat_vb`, `reservation_mult`); every fee is
  market-derived, so there is no minimum-fee floor to show.

Changes take effect on the **next** bump; swaps already funded keep the
gate reservation they were funded under (fixed at funding time).

| Field | Default | Meaning |
|---|---|---|
| `max_feerate_sat_vb` | 500 sat/vB | ceiling for **funding** bumps only (redeem/refund are bounded by the value-at-risk cap instead, so they can exceed it near a deadline); settable `1..=500`. Per chain the effective ceiling is never below ten times the coin's minimum feerate (`chain_ceiling_sat_kvb`), so a coin whose floor is already 1000 per vB (`doge`, `pep`) is not clamped to a Bitcoin-scaled number. The estimator's own sanity clamp is a separate 10 000 sat/vB overflow guard. |
| `funding.reservation_mult` | 3× | funds-gate headroom + funding-nurse bound (`× old_feerate`) |

> **Note** — The `FeeBumpPolicy` struct still carries four fields no fee path
> reads: `min_fee_sat`, `redeem.committed_mult`, `redeem.step_pct` and
> `refund.step_pct`. They exist only so that a stored policy which sets them
> still deserializes; they are **not** exposed by `getfeepolicy` /
> `setfeepolicy` or the Satchel Fees page, and setting them has no effect.

Other fee-related constants remain fixed (not policy):

| Constant | Value | Meaning |
|---|---|---|
| `FEE_CAP_PCT` | 100% | value-at-risk cap in `target_feerate`: a bump's fee never exceeds the amount being claimed (Eclair's rule). Hardcoded (`fee_policy.rs`), not a knob |
| `dust_threshold(script)` | 294 / 330 / 546 sat | per-output-type dust floor for a swept output (Core's `minimal_non_dust`: P2WPKH / P2TR+P2WSH / legacy P2PKH) |
| `DUST_LIMIT_SAT` | 546 sat | conservative fallback when the destination script is unknown; the spend/bump gates use `dust_threshold` instead, so this survives only as the v2 CPFP child-value floor |
| `MIN_LEG_VALUE_SAT` | 3430 sat | minimum for either leg, enforced at offer post and take (330-sat segwit dust + 155 vB × 20 sat/vB planning feerate); already-created swaps are exempt so they can still refund. Generalised per chain by `min_leg_value_sat`: `max(330, dust_floor_sat) + redeem vsize × max(20, 2 × the chain's minimum feerate)` — 1,654,000 base units for a `doge` or `pep` leg |
| `REDEEM_FINAL_BAND_SECS` | 5400 s | the final redeem escalation band (90 min): `conf_target = 1` plus per-tick bump cadence |
| `MAX_REDEEM_FEERATE` | 500 sat/vB | **protocol** bound on the negotiated redeem feerate (distinct from `max_feerate_sat_vb`) |
| `CPFP_CHILD_VSIZE` | 150 vB | the CPFP redeem/funding-bump child |
| `FUNDING_VSIZE_EST` | 250 vB | sizing estimate for the funds-gate reservation |

The unified RBF strategy (v1 redeem/refund, v2 refund) and the v2
commit-at-market-plus-CPFP strategy are two answers to the same question — *how do
I make sure a time-critical spend confirms?* — chosen because an RBF-able spend
can re-sign freely toward the market, while v2's cooperative redeem cannot and
must commit its fee up front.
