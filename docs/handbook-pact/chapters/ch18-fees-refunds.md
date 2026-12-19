# Fees, Fee-Bumping & Auto-Refund

Atomic swaps are fee-sensitive in a way ordinary payments are not: a redeem
that fails to confirm before a timelock matures can cost a party its funds (see
the chapter "Timelocks & Action Deadlines"). Pact therefore treats fee-bumping
and auto-refund as first-class, scheduler-driven mechanisms. This chapter
covers how v1 and v2 bump stuck spends — including the important v2 asymmetry
where one path can be bumped and one cannot — the funding-bump nurse, and how
the engine fires the timelock refund automatically and safely.

All the numeric fee parameters in this chapter are a **single configurable
policy** (`FeeBumpPolicy`, `crate::fee_policy`) rather than scattered constants;
the defaults below reproduce the historical behaviour. See "Configurable fee
policy" at the end of this chapter.

## The unified fee-bump strategy (market-tracking)

Every local fee-bump in Pact — the v1 redeem and refund, and the v2 single-key
refund — shares **one** strategy (`maybe_bump`, `engine.rs:3360`;
`adaptor_bump_refund`, `engine.rs:2339`; unified 2026-06-25). It replaces an
earlier market-**blind** escalator that simply added `step_pct` percent per tick
until it hit the ceiling. That escalator caused a real incident: a live mainnet
redeem ratcheted **159 → 358 sat/vB** into a roughly **1 sat/vB** market — a
"redeem fee storm" — because nothing tied the bump to what the market actually
was. The unified strategy fixes that by tracking the live estimate and gating on
block height and mempool state.

**Two value-capped targets — funding vs. claim** (`FeeBumpPolicy::target_feerate`
and `::claim_feerate`, `fee_policy.rs`). They differ only in the ceiling:

```text
funding: target = min(market, value_at_risk × FEE_CAP_PCT / vsize, max_feerate_sat_vb).max(1)
claim:   target = min(market, value_at_risk × FEE_CAP_PCT / vsize).max(1)
```

- `market` is the backend's live feerate estimate, so the bump **never bids
  above what the network is charging** — the storm is impossible by
  construction.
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
- The result is floored at 1 sat/vB.

Around that target, the loop applies three gates:

- **Block-driven cadence** (`last_action_height`, `store.rs:87`). The loop acts
  **at most once per block**; if the tip has not advanced since the last action
  it does nothing. This replaces the old 30-second scheduler tick that produced
  the per-tick churn behind the storm — a back-off when the chain is quiet.
  One deliberate exception: a **redeem** inside the final 90 minutes before its
  confirm-by deadline re-arms **every tick** (`REDEEM_FINAL_BAND_SECS = 5400`,
  `engine.rs:544`) — per-block cadence bumps at the first tick of a block
  interval and then goes deaf for the rest of it, which on an hour-long block
  is exactly the wrong moment to be deaf. The gates below still bound the
  cost: a flat market stays a no-op at any cadence. Refunds are always
  once-per-block.
- **BIP125 Rule-4 gate.** A replacement is broadcast only when `target` clears
  the current feerate by the node's **incremental-relay fee** (`getmempoolinfo`
  → `incremental_relay_feerate`, `chain.rs:389`). If the market has not risen —
  or we are already paying enough — there is nothing relayable to do, so the
  loop emits no replacement. When a bump *is* warranted, the replacement's
  **absolute** fee is also floored at `old_fee + incremental_relay_feerate ×
  vsize`: because `old_feerate` is a truncated `old_fee / vsize`, a target built
  purely from the feerate can otherwise land just below the node's absolute Rule-4
  minimum and be rejected (`-26`, "insufficient fee, rejecting replacement").
  Flooring the absolute fee guarantees that a bump the engine decides to make is
  one the node will accept.
- **Evicted-only rebroadcast** (`reanchor_if_evicted`, `engine.rs:3457`). When
  no bump is warranted, the engine re-broadcasts the *same* transaction (same
  txid — invisible to the wallet) **only if it actually fell out of the
  mempool**. In steady state the tx is present, so this is a silent no-op — the
  per-tick rebroadcast the old escalator emitted is gone.

A dust guard still applies: a target whose `new_fee` would push the swept output
below that output type's real dust threshold (`dust_threshold`, `swap.rs:34` —
Core's `minimal_non_dust`, line-for-line: **294** sat P2WPKH, **330** P2TR/P2WSH,
**546** legacy P2PKH) is treated as "no bump" and falls through to the
evicted-only rebroadcast path rather than dusting the output. The old flat
`DUST_LIMIT_SAT = 546` (`swap.rs:25`) was *stricter than the network* — it
rejected small sweeps the network would happily relay — and survives only as
the conservative floor on the v2 CPFP child value, where skipping a near-dust
fee-bump child never strands funds.

**Deadline-aware redeem escalation.** The market-tracking baseline keeps fees
cheap when there is time, but a pure market follower never reacts to the *clock*:
in a flat market a marginal redeem can sit unconfirmed into its timelock and lose
the leg. So the **redeem** nurse (v1 RBF and v2 CPFP alike) is deadline-aware —
as the redeem's confirm-by deadline nears it escalates the estimator's
`(conf_target, estimate mode)`, keyed off absolute time-to-deadline thresholds
(`redeem_conf_target`, `engine.rs:527`):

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
(`REDEEM_FINAL_BAND_SECS`, the cadence exception above). Field motivation: a
2026-07-21 mainnet claim priced at the old flat 6-block economical rate missed
four slow blocks and settled 73 minutes after the reveal. Deadlines: the
initiator's leg-B redeem → `T2`; the participant's leg-A redeem → `T1 −
redeem-a margin`. Escalation only raises the *market* term — the value-at-risk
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
Rule-4 floor, otherwise a silent evicted-only rebroadcast
(`max_feerate_sat_vb = 500` by default).

**RBF-race safety (`nurse_settlement`, post-mortem 2026-08-10).** Every
replacement creates a race: the *pre-bump* version can win the block while the
record tracks the replacement. The settlement arms therefore nurse through a
wrapper with two protections, in order:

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
   re-arms the chain reconciliation (#201), whose terminal matrix decides who
   settled. Before this rule the `-25` propagated as a tick **error** that
   aborted the arm each tick — reconcile was never even requested, and the
   field record wedged in `redeemed_b` for hours while the redeemed coins sat
   confirmed in the wallet.

**The settled latch (field diagnosis 2026-08-28).** The settlement watch has an
end. Once a Completed/Refunded record's settlement tx is buried to the leg's
own depth policy (`n_a`/`n_b` — the depth the swap already trusted against
reorgs for its locks), the tick persists `settled = true`, emits one `settled`
event, and never queries the chain for that record again: no nurse arm, no
`swapprogress` line (the initiator's `completed` at `n_b` is the same latch,
v1 and v2 alike). Before it, every terminal record cost two chain round-trips
per tick forever — a merchant with ~160 finished swaps and *zero* live ones
was issuing ~120 Electrum calls per pass, and because the scheduler pass holds
the engine lock, every RPC (the take-offer dialog's `getbalance` +
`estimateswapfees` included) queued behind it for 30–45 s. Records written
before the field existed load as unsettled and latch on their first tick.

## v2 fee-bumping: a split design

v2 is asymmetric, and the asymmetry is load-bearing (spec v2 §8):

| v2 spend | Bumpable? | Why |
|---|---|---|
| Single-key CLTV refund | **Yes**, RBF | single-key, deterministic re-sign |
| Cooperative MuSig2 key-path redeem | **No** | fee sealed into the pre-signed adaptor sighash |

### The refund is RBF-bumpable

The v2 single-key refund (`adaptor_bump_refund`, `engine.rs:2339`) bumps exactly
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
signing (`engine.rs`, `adaptor_redeem_feerate`):

```text
adaptor_redeem_feerate = live market estimate at the funding conf-target
                         (the ~30-min class; 3 on Bitcoin)
                         clamped to [MIN_REDEEM_FEERATE = 1, MAX_REDEEM_FEERATE = 500] sat/vB
                         fallback 20 sat/vB if no backend is reachable
```

The redeem commits at the **funding-class market rate, with no over-provision** — the
CPFP child below is what lifts it if the market climbs while it's pending, so
padding the committed fee up front is no longer needed (there was an
over-provision multiplier before this — 2× at one point, and 3× before CPFP
existed — but it has been removed). There is no
longer a regtest special-case: regtest has no fee history, so the estimate lands
on its ≈1 sat/vB floor (`MIN_REDEEM_FEERATE`) like any other quiet chain. Note
the clamp here is the **protocol** bound `MAX_REDEEM_FEERATE` (the value is
negotiated into the init message and validated by the counterparty), *not* the
local `max_feerate_sat_vb` bump ceiling.

**(b) The CPFP redeem-bump child (v2+).** Because the committed redeem is priced
at market (not padded), the CPFP child is the **primary** accelerator, not just a
fallback: if the market rises while the redeem is pending, the claimer drags it
through with a child-pays-for-parent transaction (`adaptor_cpfp_bump`,
`engine.rs:1942-1985`):

- The child spends the redeem's **own vout 0** — the claimer's wallet-owned
  sweep output — so it is self-funded and needs no extra inputs.
- The child signals RBF, so the *child* itself can be bumped further.
- Child vsize is `CPFP_CHILD_VSIZE = 150` (`engine.rs`).
- It emits `adaptor-cpfp` / `adaptor-rebroadcast` events.
- The child's package target is **deadline-aware** (see "Deadline-aware redeem
  escalation" above): as `T2` (initiator) or `T1 − margin` (participant) nears it
  escalates `conf_target` through the 6 h / 3 h / 90 min bands — re-arming every
  tick inside the final band — and it is bounded by the sweep output's value — if that
  output is too small to fund the child to the target, the shortfall is logged
  rather than silently under-bumped.

This is a **plain CPFP** (no `submitpackage` / package relay): the parent
redeem stays relayable on its own, so a normal CPFP child suffices to drag it
through. Proven by `test_adaptor_redeem_cpfp` (and `..._ltc`, the first v2 swap
on litecoind).

> **Note** — The cooperative redeem is not RBF-bumpable, so it commits at the
> market rate up front and relies on a CPFP child to drag the parent through if
> conditions tighten before the deadline. The single-key refund path is always
> bumpable, so the *funder* is never stuck. See the chapter "Network Support,
> Reorgs & Safety".

## The funding-bump nurse

The redeem and refund spend an existing HTLC output, so their fees come *out of
that output*. The **funding/lock** is different: it is the only wallet-funded
action in a swap, and it had no bump at all — if the market rose above the rate
the lock went out at, it could sit unconfirmed. The funding nurse closes that
gap. It runs each scheduler tick while our own funding is **unconfirmed** and we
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
is derived from the coin's block spacing (`funding_conf_target`, `chain.rs`):

```text
funding conf_target = clamp(1800 / target_spacing_secs, 1, 6)
```

so a lock targets confirmation within roughly half an hour on any chain rather
than a fixed 6-block target, which is a full **hour** on Bitcoin's 10-min blocks.
Bitcoin (600 s) → **3**; Litecoin (150 s) → 12 clamped back to the standard
**6** (6 blocks ≈ 15 min is already inside the budget); BTCX (120 s) → **6**. The
30-min cap only ever pulls the target *faster* on slow chains — it never prices a
fast chain below the historical `estimatesmartfee(6)` baseline, and it needs no
per-coin config (block spacing is already in the coin pack). The redeem's relaxed
baseline reuses this same funding class (see "Deadline-aware redeem escalation"
above); refunds keep their flat 6.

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
  and fetching the seconds-old tx back from a chain server raced the Electrum
  index in the field: "missing transaction"), rebuild + re-sign the single-key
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
  refund is re-signed in the same put). Before this arm existed the heal was
  T1-gated (the refund path), so a stranded pointer froze the progress dock —
  and, on a participant's own leg B, the reveal watch — for the whole pre-T1
  window.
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

**Fundings spend confirmed coins only (hard P2, post-mortem 2026-08-09).**
Wallet coin selection is confirmation-blind by default, so a second swap's
funding could chain on the first funding's *unconfirmed change* — and the
nurse's RBF of that parent then orphaned the child funding permanently (gone
from every mempool, nothing on chain to re-adopt, every engine exit closed).
Three rules make that shape unrepresentable instead of curable:

- **Confirmed-only selection.** Swap fundings go out via
  `wallet_send_confirmed` — Core's `send` with `options.minconf = 1`, the
  nodeless wallet with every unconfirmed UTXO marked unspendable. v2 follows
  the same rule on BOTH legs (since 2026-09-10; the security review of
  2026-09-09 found leg A still on the confirmation-blind send and Core leg B
  without `minconf`): leg A goes out via `wallet_send_confirmed`, the
  build-and-hold leg B (`wallet_build_funding`) selects confirmed coins only
  (Core `fundrawtransaction` with `minconf = 1`, bdk confirmed-only). The v2
  funding txid is committed into the pre-signed MuSig2 redeems, so an
  orphaned v2 funding would invalidate the whole signed bundle. A v2 funding
  short on confirmed coins queues like v1 (`funding-queued`) and the
  scheduler's `adaptor_retry_funding` arm retries it each tick, relaying
  `funding_ready` once it lands. Core forks older than 25.0 (Litecoin Core
  0.21) reject the `minconf` option outright (`-3 Unexpected key minconf`);
  both paths then fall back to selecting confirmed inputs themselves
  (`listunspent 1`, largest first, with a fee allowance) and hand them to
  `send` / `fundrawtransaction` with `add_inputs: false` — same rule, same
  queue on a shortfall. Ordinary sends and sweeps
  deliberately keep the old selection — spending one's own unconfirmed change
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
  txs (Core's own `bumpfee` rule; the nodeless wallet now enforces it too),
  and the nurse reports that refusal distinctly. With confirmed-only funding
  no *swap* funding can be such a child — this protects the one chained shape
  still allowed: an ordinary send the user chained on a funding's change.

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

The v1 refund is **signed and persisted at funding time** (`engine.rs:2250-2266`).
The fully-signed refund transaction exists on disk the instant a leg is funded,
ready to broadcast even across a daemon restart.

It fires from `try_refund_due` (`engine.rs:2877-2908`), which broadcasts only
when **both** conditions hold:

```text
tip_median_time_min() ≥ locktime      (the least-advanced backend's MTP has reached T)
AND the HTLC output is still unspent
```

Using the **least-advanced** backend's MTP (`tip_median_time_min`) is
conservative: the engine waits until *every* watched chain agrees the timelock
has matured before refunding.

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
on each call (`adaptor_refund`, `engine.rs:1599-1660`): a single-key,
deterministic, unattended-safe Schnorr spend over the CLTV tapleaf. Readiness
is the same MTP test:

```text
tip_median_time_min() ≥ leg.locktime
```

Re-deriving from the seed (rather than persisting a signed tx) is possible
because the refund key is a deterministic seed branch and the refund path needs
no MuSig2 nonce — so even a daemon with an empty state DB can refund. This is
the design asymmetry to remember: **v1 pre-signs the refund; v2 re-derives it.**

> **Note** — Both versions refund off the chain clock (MTP), never off local
> wall-clock alone. A timelock is "mature" only when the watched chains' median
> time past actually reaches it.

## Confirmation depth as the reorg-finality knob

How many confirmations the engine waits for before treating a leg as final is
the per-coin reorg-finality knob (`default_confirmations`,
`engine.rs:388-394`):

| Chain class | Default confirmations |
|---|---|
| Regtest | 1 |
| Fast chain (< 5-min block spacing; BTCX ≈ 120s) | 10 |
| Slow chain (≥ 5-min spacing; BTC ≈ 600s) | 6 |

Override per coin via `Engine.coin_confirmations` (`satchel.json` →
`--coin-confs`). On mainnet and testnet the value is clamped into the
`[2, default]` band — the heuristic default is also the maximum (spec §7.3 as
amended for the rc12 recut); regtest floors at 1, uncapped. Within the band,
deeper confirmations mean stronger reorg
protection at the cost of a slower swap; this is the dial an operator turns to
trade finality against speed. See the chapter "Network Gating, Reorgs &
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
  market-derived, so there is no minimum-fee floor to show. The retired
  `step_pct` knob was removed from this page when the bump strategy was unified.

Changes take effect on the **next** bump; swaps already funded keep the
gate reservation they were funded under (fixed at funding time).

| Field | Default | Meaning |
|---|---|---|
| `max_feerate_sat_vb` | 500 sat/vB | ceiling for **funding** bumps only (redeem/refund are bounded by the value-at-risk cap instead, so they can exceed it near a deadline); settable `1..=500`. The estimator's own sanity clamp is a separate 10 000 sat/vB overflow guard. |
| `funding.reservation_mult` | 3× | funds-gate headroom + funding-nurse bound (`× old_feerate`) |

> **Note** — `min_fee_sat` (the old 1000-sat floor), `redeem.committed_mult` (the
> former v2 redeem over-provision multiplier, removed in #116), and
> `redeem.step_pct` / `refund.step_pct` (default 50) are **retired**. The floor
> and the per-tick
> percentage step both drove the old market-blind escalator that the unified
> market-tracking strategy replaced. They survive in the `FeeBumpPolicy` struct
> only for serde back-compat (an old stored policy that still sets them
> deserializes cleanly) and are **not** exposed by `getfeepolicy` /
> `setfeepolicy` or the Satchel Fees page. Setting them has no effect on bump
> behaviour.

Other fee-related constants remain fixed (not policy):

| Constant | Value | Meaning |
|---|---|---|
| `FEE_CAP_PCT` | 100% | value-at-risk cap in `target_feerate`: a bump's fee never exceeds the amount being claimed (Eclair's rule). Hardcoded (`fee_policy.rs:28`), not a knob |
| `dust_threshold(script)` | 294 / 330 / 546 sat | per-output-type dust floor for a swept output (Core's `minimal_non_dust`: P2WPKH / P2TR+P2WSH / legacy P2PKH) |
| `DUST_LIMIT_SAT` | 546 sat | conservative fallback when the destination script is unknown; the spend/bump gates use `dust_threshold` instead, so this survives only as the v2 CPFP child-value floor |
| `MIN_LEG_VALUE_SAT` | 3430 sat | minimum for either leg, enforced at offer post and take (330-sat segwit dust + 155 vB × 20 sat/vB planning feerate); already-created swaps are exempt so they can still refund |
| `REDEEM_FINAL_BAND_SECS` | 5400 s | the final redeem escalation band (90 min): `conf_target = 1` plus per-tick bump cadence |
| `MAX_REDEEM_FEERATE` | 500 sat/vB | **protocol** bound on the negotiated redeem feerate (distinct from `max_feerate_sat_vb`) |
| `CPFP_CHILD_VSIZE` | 150 vB | the CPFP redeem/funding-bump child |
| `FUNDING_VSIZE_EST` | 250 vB | sizing estimate for the funds-gate reservation |

The unified RBF strategy (v1 redeem/refund, v2 refund) and the v2
commit-at-market-plus-CPFP strategy are two answers to the same question — *how do
I make sure a time-critical spend confirms?* — chosen because an RBF-able spend
can re-sign freely toward the market, while v2's cooperative redeem cannot and
must commit its fee up front.
