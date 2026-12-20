# Timelocks & Action Deadlines

Every Pact swap is held together by two absolute Unix-time locktimes, `T1` and
`T2`. They are the only thing standing between an atomic swap and a one-sided
loss: if a deadline slips, the chain may let a counterparty redeem a leg the
other party expected to refund. This chapter sets out the structural rule that
orders the locktimes, the per-network minimums that bound their duration, and
the §7.4 *action-deadline margins* that build in safety slack — and explains
why those margins exist.

## The structural rule: `T2 < T1`

The participant's refund locktime must always be **earlier** than the
initiator's:

```text
T2  <  T1
```

This is checked on every network for both protocol versions
(`SwapParams::validate_structure` for v1, `AdaptorSwapParams::validate_structure`
for v2). The reasoning, from
the lifecycle (see the chapter "The Swap Lifecycle"):

- Alice reveals the secret when she redeems leg B; that publishes it so Bob can
  redeem leg A.
- Bob must have a window to redeem leg A *after* Alice reveals, and *before*
  Alice can refund leg A. So Alice's refund (`T1`) must come last.
- Bob's own funds on leg B must be refundable (`T2`) before that, so he is
  never left exposed if Alice simply walks away after funding.

If `T2 ≥ T1`, the safety ordering collapses and the swap is unsafe. The engine
refuses to construct or accept such a swap.

## Network-profile minimums

Beyond the ordering, mainnet and testnet enforce duration minimums so the
windows are wide enough for real confirmation times and operator slack
(`validate_profile` and `check_timelock_profile`, `engine.rs`). **Regtest is exempt** so tests can
use tight timelocks.

| Rule | Mainnet / Testnet | Meaning |
|---|---|---|
| `T2 ≥ now + 3h` | yes | Bob's leg must give at least 3h before its refund |
| `T1 − T2 ≥ 4h` | yes | at least a 4h gap between the two refund deadlines |
| `T1 ≤ now + 48h` | yes | the whole swap must conclude within 48h |
| `2 ≤ N_A ≤ default` | yes | leg A's confirmation depth sits in the `[2, default]` band |
| `2 ≤ N_B ≤ default` | yes | leg B's confirmation depth sits in the `[2, default]` band |

The `4h` gap (`T1 − T2`) is the core safety window: it is the time Bob has to
redeem leg A after Alice reveals the secret, before Alice's refund could
race him.

The confirmation-depth rows are spec §7.3 (`confirmation_bounds`):
both legs floor at `N ≥ 2` (1-block reorgs and stale blocks are routine on
both chains, while depth-2 reorgs are rare even on a 2-minute-spacing chain —
so 0/1-conf trading is disallowed, but two consenting users may trade at 2),
and both cap at the chain's `default_confirmations` value, which is
the *maximum* as well as the default (regtest keeps its floor of 1, uncapped).
Crucially, the depths are **per-side-owned**: each side derives its own
`N_A`/`N_B` from its own per-coin config, and the values the counterparty
sends in the handshake are advisory — used only to display their progress —
never adopted into this side's safety gates. See the chapter "Network Support,
Reorgs & Safety".

## The §7.4 action-deadline margins

The profile minimums shape the *timelocks*. The §7.4 *action margins* shape the
*deadlines by which the engine must act* — they pull each action earlier than
its raw locktime so that a transaction broadcast late, or a daemon recovering
from downtime, still has slack to confirm before the chain turns against it
(`action_margins`, `engine.rs`).

| Network | (fund, reveal, redeem_A) |
|---|---|
| Mainnet | (3h, 2h, 1h) |
| Testnet | (3h, 2h, 1h) |
| Regtest | (0, 0, 0) |

Each margin belongs to a specific action:

| Margin | Action | Rule |
|---|---|---|
| `fund` = 3h | Bob funds leg B | hard gate: no later than `T2 − 3h` |
| `reveal` = 2h | Alice redeems leg B (revealing the secret for the first time) | hard gate: no later than `T2 − 2h` |
| `redeem_A` = 1h | Bob redeems leg A | target: confirmed by `T1 − 1h`; **not** a cutoff |

The first two are gates. Bob does not fund leg B after `T2 − 3h`, which
leaves an hour for it to confirm before Alice's reveal cutoff; Alice does not
reveal the secret for the first time after `T2 − 2h`, and if leg B has not
reached her depth by then she stops trying and waits for her `T1` refund.
The fund gate has a twin for the maker: a leg-A funding that is still waiting
for confirmed coins is given up at `T1 − 3h`.

The third is different. Once the secret is public, Bob's claim of leg A has
**no clock cutoff**: he keeps attempting it while the leg-A output is
unspent, including after `T1 − 1h` and after `T1`. Those times raise the
urgency (they are what his fee escalation counts down to), but they do not
forbid recovery; if Alice's refund competes, the chain settles the race. The
same holds for a claim whose broadcast was already made: a redeem that was
signed and persisted is retried, never abandoned because a deadline passed.

The engine decides whether a gated action is still safe to start with one
formula (`action_safe`):

```text
action_safe(clock, margin, deadline)  =  clock + margin < deadline
```

If the current clock plus the margin already reaches the deadline, the action
is **not** safe — the engine will not start a funding or a first reveal it
cannot expect to finish in time, and instead steers toward refund.

### The deadline clock

What "now" means depends on the network (`deadline_clock`):

```text
deadline_clock = max(local_time, MTP)      off regtest
deadline_clock = MTP                        on regtest
```

Off regtest, the engine takes the **later** of local wall-clock time and the
chain's median-time-past (MTP) — being conservative, it never assumes the chain
clock is ahead of where it actually is. On regtest it uses pure MTP so
`setmocktime`-driven tests are deterministic.

## Why the margins exist: the reveal-too-late race

The margins are not padding for slow blocks; they close a specific attack
window — the *reveal-too-late race*. Walk it through without margins:

1. Alice waits until the very last moment before `T2` to redeem leg B and
   reveal the secret.
2. Her redeem confirms just barely before `T2`.
3. Bob now has the secret — but only a sliver of time before `T1` to get his
   leg-A redeem confirmed.
4. If Bob's redeem does not confirm in that sliver (a fee spike, a slow block,
   a brief outage), `T1` passes and **Alice can refund leg A** — taking back
   the coin Bob just paid her for. Bob has lost his leg-B coin to Alice's
   redeem *and* his claim on leg A. One-sided total loss.

The margins defuse this. By requiring Alice to reveal no later than `T2 − 2h`,
with `T1 − T2 ≥ 4h`, Bob is guaranteed a window of at least six hours between
Alice's enforced reveal deadline and `T1` to get leg A confirmed, even under
adverse conditions, and his fee escalation aims to be done an hour before
`T1`. The engine will not let Alice's daemon reveal so late that Bob is
squeezed. Should Bob still be unconfirmed at `T1`, he does not stop: he keeps
bidding for the output until someone's spend confirms.

> **Warning** — The margins assume both daemons are *running* through the swap.
> A daemon down across its reveal or redeem deadline cannot act; the margins
> give a recovering daemon slack, but they are not a substitute for keeping
> `pactd` up for the life of a funded swap.

## Chains without BIP113: the lock-time skew

Everything above assumes BIP113: a refund with locktime `T` cannot confirm
before the chain's median time passes `T`. A chain that never activated
BIP113 (Dogecoin, Pepecoin) compares the locktime with the including block's
own timestamp, which a miner may set up to two hours ahead of real time. A
refund on such a chain can confirm up to two hours **before** `T`, so each of
its timelocks is effectively that much earlier.

A coin states this as `locktime_skew_secs` in its pack: `7200` for `doge` and
`pep`, `0` for the BIP113 chains. Writing `S_A` and `S_B` for the skew of
chain A and chain B, the engine applies spec §14.2 (`check_timelock_profile`,
`min_timelock_gap`, `action_margins_for`, `refund_skew` in `engine.rs`):

| Rule | BIP113 chains | With skew |
|---|---|---|
| Lead to `T2` | `T2 ≥ now + 3h` | `T2 ≥ now + 3h + S_B` |
| Gap | `T1 − T2 ≥ 4h` | `T1 − T2 ≥ 4h + S_A` |
| Bob funds leg B | by `T2 − 3h` | by `T2 − 3h − S_B` |
| Alice reveals on leg B | by `T2 − 2h` | by `T2 − 2h − S_B` |
| Bob redeems leg A (target, no cutoff) | confirmed by `T1 − 1h` | confirmed by `T1 − 1h − S_A` |

Chain B's skew does not shrink the gap: the secret can be revealed as late
as about `T2` (an honest Bob refunds leg B only once its median time passes
`T2`), while Alice's leg-A refund can confirm from `T1 − S_A`. Alice's
deadline for *confirming* her leg-B claim moves to `T2 − S_B`, and her redeem
fee escalation counts down to that. The `T1 ≤ now + 48h` cap is unchanged,
and regtest stays exempt.

Both the maker (when posting) and the taker (when accepting) enforce the
widened profile, so neither can hand the other a swap whose windows are
shorter than they look. The skew is part of the coin fingerprint: two peers
that disagree about it refuse each other before any funds move.

With a two-hour skew the **Short** preset below (`T2 = 6h`, `T1 = 12h`) still
passes in either direction — its 6h gap is exactly the `4h + 2h` minimum
when the skewed chain is leg A — but it leaves no extra slack there.

## Offer-offset validation at post time

The same constraints are checked when an offer is **posted**, on the offsets
(`t2_secs`, `t1_secs`) the maker advertises, so a malformed offer never reaches
the board (`validate_offer_offsets_skewed`, `engine.rs`):

```text
T2 < T1
t2_secs   ≥ 3h  (+ S_B)
t1_secs − t2_secs ≥ 4h  (+ S_A)
```

Regtest is exempt here too. Validating at post time means a taker who accepts a
listed offer can trust its timelocks are already sane.

## Recommended values: the UI presets

Satchel's offer form ships three timelock presets, all with `T1 = 2 × T2`
(`TERMS` in `OfferForm.tsx`). These are the recommended values for real swaps:

| Preset | `T2` | `T1` | Notes |
|---|---|---|---|
| Short | 6h | 12h | fastest turnaround; least slack |
| **Medium (default)** | 12h | 24h | the recommended balance |
| Long | 18h | 36h | most slack; for slow or congested conditions |

All three satisfy the profile minimums (`T2 ≥ 3h`, `T1 − T2 ≥ 4h`,
`T1 ≤ 48h`) with comfortable headroom. **Medium** is the default and the right
choice unless you have a specific reason to widen or tighten the windows.

> **Tip** — Wider timelocks cost nothing but time-to-refund-if-things-go-wrong.
> If you expect fee volatility or intermittent connectivity, prefer **Long**.
> For a quick swap between two responsive, well-funded daemons, **Short** is
> fine. **Medium** is the safe default.
