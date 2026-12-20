# Network Support, Reorgs & Safety

This chapter states, precisely, where Pact's swap protocols stand on safety:
which versions run on which networks, how the engine picks a protocol, how
confirmation depth defends against reorgs, and the safety properties that hold
in every swap. Both swap protocols — v1 (HTLC) and v2 (Taproot/MuSig2 adaptor) —
are reviewed and live on mainnet. The point of this chapter is to make
the safety posture legible.

## Network support

Both protocols run on every network — regtest, testnet, and mainnet:

| Protocol | State |
|---|---|
| v1 (`pact-htlc-v1`) | Live on every network, including mainnet |
| v2 (`pact-htlc-v2`) | Live on every network, including mainnet |

In the code, `ADAPTOR_BUILT = true` and `ADAPTOR_MAINNET_ENABLED = true`
(both in `registry.rs`) together make `adaptor_allowed` return `true` on
every network; the test suite asserts mainnet is allowed. v1 has no network
restriction.

Which protocol a *pair* can run is a separate question, decided by the two
coins' capabilities (next sections): v1 needs CLTV on both chains, v2 needs
Taproot on both. Pairs that include Dogecoin or Pepecoin are v1-only.

> **Note** — Some older design docs still describe v2 as "refused on mainnet"
> or "not built". Those are out of date. Treat the registry constants
> (`ADAPTOR_BUILT`, `ADAPTOR_MAINNET_ENABLED`) as the source of truth.

## Network isolation: the foreign-pactd guard

`pactd` itself listens wherever `--listen` says (default `127.0.0.1:9737`).
The desktop app that manages it gives each network its own port, so a
mainnet and a regtest install never share a daemon. Those ports are not
fixed in the code: they come from the **brand profile** the app was built
with (`ports` in `brands/<name>/brand.json`). The default Satchel brand uses
**mainnet 9737, testnet 9738, regtest 9739**; another brand declares its
own, which is also what lets two brands run side by side.

Before the launcher adopts a `pactd` already listening on the configured
`listen` port, it confirms the daemon is genuinely *ours*: it reads the
data-dir `.cookie`, calls `getinfo`, and checks both that the cookie
authenticates **and** that `getinfo.network` matches the active network
(`probe_adoptable`, `satchel/src/main.rs`).

If something is healthy on the port but is **not** this install's engine — a
different network's daemon, or one whose cookie is unreadable — the launcher
**refuses to start** rather than silently latching onto the wrong daemon (which
would point every RPC at another network's chains) or starting with empty auth.
It fails loud with an actionable error, filled in with the brand's name and
ports. For the default Satchel brand it reads:

```text
configured listen <listen> is already serving a different engine (not this
<network> install) — another network's Satchel/pactd is using that port. Set a
distinct `listen` in satchel.json (regtest uses 9739, testnet 9738, mainnet
9737), or stop the other instance, then relaunch.
```

The usual trigger is a stale or copied `satchel.json` whose `listen` still
points at another network's port. The remedy is to give each network a distinct
`listen` (the brand's defaults already are) or stop the colliding instance.

## Multiple machines on one seed

Running one BIP39 seed on more than one machine (failover, standby, recovery)
is safe. There is no lease, heartbeat, or passive mode — every session is
active; safety comes from **partitioning**, not from electing an owner:

- **Derive scope.** Each install holds a random per-install derive scope
  (`machine.json` at the data-dir root), injected into every initiator
  (counter-based) derivation — two machines on one seed derive different
  secrets and swap ids at the same counter (see the chapters "v1 HTLC Swaps"
  and "Seeds, Wallets & Merchants"). The scope is not derivable from the
  seed, so it is part of what a backup must preserve.
- **Unique swap ids.** A new `init` whose swap id was ever used before — in
  either protocol's table, or by a swap since removed — is rejected, and a
  handshake only ever moves forward: an exact duplicate of a message already
  processed is a no-op, a conflicting one never overwrites an established
  commitment.
- **Take gate.** A maker serves a take only if this machine owns the offer;
  another machine on the same seed ignores it silently. Symmetrically, a
  maker's `init` arriving at a standby that holds no matching pending take is
  expected fan-out noise — the pending take lives only in the driving
  machine's DB — and is consumed quietly as an `"init-ignored"` tick event,
  not logged as a handshake failure.
- **Drive rule.** A record is driven only if its scope matches this machine
  (or it was explicitly adopted). Another machine's swap shows as **followed**
  — read-only chain monitoring, never broadcast; the engine funnels every
  broadcast through one belt that refuses followed records.
- **Takeover.** If a machine dies, another adopts its swaps behind one
  explicit confirm ("confirm that machine is stopped") — the `takeover` RPC or
  the dock's "Take over" button. Takeover never skips a swap. A v2 record
  whose pinned cooperative-redeem sweep address is not owned by this machine's
  wallet is adopted anyway as **refund-only**: a refund pays a
  fresh owned address and needs no sweep custody, so the payout check
  (`v2_owns_redeem_payout`, gating both `adaptor_redeem` call sites) refuses
  only the cooperative *completion* to the foreign wallet and rides the swap
  to its timelock refund. An **inconclusive** ownership probe counts as
  not-owned — the gate fails closed rather than paying a wallet it cannot
  prove is ours. The verdict is returned as the `takeover` response's
  `refund_only` field (always `false` for v1 — it pins no destination; an
  older v2 record without a sweep address pays a seed-derived address, so
  it too adopts with full redeem capability), and the gate re-probes per tick: attaching the
  owning wallet later re-enables completion without another takeover. A
  takeover also inherits whatever shape the follower's chain-derived ratchet
  reached — in particular the post-reveal `redeemed_b` shape drives in
  both protocols: the adopted participant claims leg A off the public
  reveal (v1 via the on-chain preimage, v2 via a dedicated
  `(participant, redeemed_b)` drive arm) instead of idling on a state no
  driven participant writes itself.
- **Reconcile before drive.** On every restart, a driven swap first derives
  its true status from chain before its drive arms act — the same
  classification and depth gate the follower uses (`reconcile_driven_v1`/`_v2`)
  — so a resumed driver never drives forward from
  persisted state alone. A swap already settled elsewhere (say, by a same-seed
  standby while the owner was down) is written to its true terminal state
  locally with **zero broadcasts**: chain pointers are adopted and the
  settling spend becomes the record's `final_tx` so the confirmation nurse
  converges on it. Cadence is once per driven swap per process start,
  re-armed by the drive arms whenever a tracked leg unexpectedly vanishes or
  a settlement broadcast is rejected as already spent (`request_reconcile`).
  A re-armed reconciliation also covers `Completed` and `Refunded` records
  that are not yet settled, so a claim or refund of ours that lost a race is
  corrected to what the chain shows; a record already latched `settled` is
  left alone. A terminal is written only when our settlement leg is
  spent deep at its own confirmation target — a shallow spend keeps the record
  driving, so a reorg cannot fake a completion. Each reconciliation surfaces
  as a `"reconciled"` tick event ("chain truth → {State}: …").
- **Chain truth without a script index.** On a Core-RPC-only coin (no
  Electrum view, no script→history index — `-txindex` is txid→tx only and
  would not help), a spend of a **known funding outpoint** is still
  conclusively classifiable: `ChainBackend::find_spend_tx` gates on
  `gettxout` (one cheap call while the output is live), then looks in the
  mempool (a direct spender lookup where the node offers one, otherwise a
  bounded scan), then full blocks at `getblock` verbosity 2 — full blocks carry
  witnesses, so no `-txindex` is needed. Classification
  (`classify_spent_by_scan`) reads redeem-vs-refund from the recovered
  witness and depth from the tip; the scan floor is the recorded funding
  height, or a floor derived from the swap's age in blocks plus a 144-block
  reorg margin when no height was ever recorded, and a per-outpoint
  watermark keeps retries incremental. Every consumer of leg classification
  gains this floor: the fund ghost check, the takeover fast-forward,
  reconcile-before-drive, and the follow evaluation and purge belts all
  reach a conclusive verdict on a node-only coin once the funding outpoint
  is known — followers purge on depth-verified spends instead of tip-drift
  or age-out alone. Only a leg whose outpoint was never learned still falls
  back to the age-out clock.
- **Upgrade path.** Pre-upgrade records carry the legacy scope. Terminal
  legacy records are auto-claimed as this machine's history on the first tick
  (they stay in the Swaps ledger); active legacy swaps appear under "Another
  machine" and need one Take-over confirm. Legacy records are never
  auto-purged.

> **Warning** — Concurrency is **safe, not coherent**: N machines on one seed
> share ONE wallet balance — N interchangeable drivers, not N× liquidity.
> Shared-wallet races (input-race errors, address reuse, a stale standby
> balance until a rescan) are documented in the design doc. Withdraw/receive
> is never gated. A takeover still asserts dead-is-dead at the moment it runs
> — but a machine that was taken over and later restarted reconciles each
> driven swap against chain before acting ("Reconcile before drive" above), so
> its settled swaps close out to their true terminal state instead of
> lingering active or arming a doomed refund against a spent leg.

The full design — the partitioning model, the followed-swap auto-purge at deep
terminal, the scope-rotation self-heal on re-import — is
`docs/design/MULTI_MACHINE_122.md`; the chain-truth reconstruction (leg
classification, backend capability tiers, the block-scan floor) is
`docs/design/STATE_RECONSTRUCTION.md`.

## Protocol selection prefers HTLC

When a pair could run either version, the engine **prefers v1 HTLC**
(`select_protocol`, and `board_offer_protocol` for board offers). It chooses
v2 adaptor by default only for Taproot pairs that lack an HTLC option:

- If both legs support CLTV (the v1 requirement), the engine selects
  **v1 HTLC**. SegWit v0 is not required: a leg on a chain without it is
  wrapped as P2SH instead of P2WSH.
- v2 adaptor needs Taproot on **both** legs. It is the default only where
  HTLC is not available, and otherwise opt-in: the maker names
  `pact-htlc-v2` when posting.

Every shipped pair therefore defaults to **v1 HTLC**. The three pairs among
BTCX, BTC and LTC can also run v2; the seven pairs that include DOGE or PEP
cannot, and a v2 offer on them is rejected. v2 is the more advanced
construction (better privacy, single-sig refund); the engine uses the older,
more-exercised path whenever it is available and v2 where it is asked for or
the only fit.

## Coin definitions must match: the fingerprint gate

Because coins are data (coin packs, including packs a user dropped in that
nobody else has reviewed), two clients can disagree about a coin. They would
build different scripts, count amounts differently or apply different
timelock margins. The **coin fingerprint** (spec §15) turns that into a
refusal before any funds move: offers and `init` messages carry the sender's
fingerprint of both coins inside the signed body, and the receiver compares
each with its own (`check_fingerprint`). A mismatching offer is not listed
and cannot be taken; a mismatching `init` is aborted as a permanent error. A
missing fingerprint is tolerated only for `btcx`, `btc` and `ltc` held as
shipped coins, because releases before v1.1.0 sent none and all of them
defined those three identically.

This gate checks agreement, not truth. Two parties using the same wrong pack
agree with each other. What protects against a pack that points at the wrong
chain is the genesis check against the live backend; what protects against
wrong `capabilities` or a wrong lock-time skew is only that shipped packs are
reviewed like code and user packs are labelled unofficial.

## Chains without SegWit or BIP113

Dogecoin and Pepecoin run v1 with two adjustments, both derived from the coin
definition and never negotiated (spec §14):

- **P2SH-wrapped HTLCs.** The script is unchanged; spends carry their items
  in the scriptSig and sign the legacy sighash. Two consequences the engine
  handles: the secret is extracted from a spend whatever shape its scriptSig
  takes, and outputs and spends are located by script and outpoint as found
  on chain, because a third party can change the txid of an unconfirmed
  legacy transaction. See "v1 HTLC Swaps".
- **Lock-time skew.** A refund can confirm up to two hours before its
  locktime, so every margin against a timelock on such a chain grows by two
  hours. See "Timelocks & Action Deadlines".

Both coins are Electrum-only, so on mainnet their money-critical reads always
go through the two-agreeing-servers rule described in "Coins, Pairs &
Capabilities".

## Confirmation depth and reorg protection

A blockchain reorganization can un-confirm a transaction the engine already
acted on. Pact's defense is to withhold finality until a leg is buried deep
enough that a reorg is implausible (`default_confirmations`):

| Chain class | Default `N` |
|---|---|
| Regtest | 1 |
| Fast chain (< 5-min spacing; BTCX ≈ 120s) | 10 |
| Slow chain (≥ 5-min spacing; BTC ≈ 600s) | 6 |
| Pack sets `default_confirmations` (mainnet/testnet; DOGE, PEP: 20) | the pack's value |

Two behaviors flow from this:

- **Auto-redeem / completion is withheld until N-deep.** The engine does not
  treat a swap as done — and keeps the refund armed — until the relevant spend
  is confirmed `N` blocks deep. A shallow reorg that un-confirms a redeem
  re-arms the refund rather than leaving a party exposed.
- **Reorg alert.** If a watched HTLC or leg output *vanishes* from the chain
  (a reorg dropped its funding or spend), the engine raises a reorg alert so
  the operator and the state machine can react rather than silently proceeding
  on a stale view.

Override `N` per coin via `Engine.coin_confirmations` (`satchel.json` →
`--coin-confs`). On mainnet and testnet the allowed band is **`[2, default]`**
— the default above is also the *maximum* — and the engine
clamps an out-of-band operator value into the band (`confirmations_for`):
below 2 raises to 2, above the default lowers to the default. Regtest keeps a
floor of 1 and no cap. Within the band, deeper is safer but slower.

> **Note** — This is spec §7.3. The floor of **2** applies to both legs:
> 1-block reorgs and stale blocks are routine on every chain, depth-2 reorgs
> are rare even on a 2-minute-spacing chain, so 0/1-conf trading is disallowed
> while two consenting users may trade at 2. The cap at
> `default_confirmations` keeps a fat-fingered depth from stalling a live swap
> for hours. Confirmation depth is **per-side-owned** in both protocols: each
> side derives its own `N_A`/`N_B` from its own per-coin config; the depths a
> counterparty advertises in the handshake are advisory display values, never
> adopted into safety gates (see the chapter "v2 Taproot/MuSig2 Adaptor
> Swaps" for the advisory exchange).

## The wallet-lock funding gate

Before committing a trade, the engine verifies that the funding coin's node
wallet is actually **unlocked** — a pre-flight check on the side that is about to
spend. If the wallet is **encrypted and locked**, the engine **refuses up front**
rather than accepting a trade it cannot fund: the taker's get-leg is refused at
**take**, and the maker's give-leg is refused at **post**, each with a message
telling the user to unlock the wallet (`walletpassphrase`) and keep it unlocked
until the swap completes.

The reason the balance check alone is not enough: a locked wallet still **reads**
its balance, so the funds gate passes, but it **cannot sign** the funding
transaction — `signrawtransactionwithwallet` returns RPC `-13`
("wallet must be unlocked"). Without this gate that failure surfaced only at
funding time, after the handshake, stranding the swap. The gate **fails open** on
a transient `getwalletinfo` error (node reachability is already covered by the
balance read), so a momentary RPC hiccup never blocks an otherwise-fundable
trade.

> **Note** — **Companion funding self-retry.** A fund that fails to broadcast
> *after the state has already advanced* — e.g. a wallet locked mid-swap — is
> re-attempted on each scheduler tick, in both protocols. The retry is
> idempotent: it first looks for the funding in the wallet and on chain and
> adopts it, so it never double-funds, and it self-heals the moment the
> wallet is unlocked again. v1 retries from the swap's funding arm; v2 has
> its own arm (`adaptor_retry_funding`) that re-attempts the leg and relays
> `funding_ready`, within the §7.4 fund window of that leg. A funding whose
> first attempt has an *unknown* outcome is the exception: it is not re-sent
> (see "Never pay twice" in "Fees, Fee-Bumping & Auto-Refund").

> **Note** — **Pre-funding timeout-abort.** A handshake stuck before funding
> self-aborts after `PRE_FUNDING_TIMEOUT_SECS` (15 minutes), silently and
> independently on each side's own clock: a v1 swap in `created` or
> `accepted` (including a `created` swap whose accept never arrives), and a
> v2 swap in `created` or `accepted` (`signed` is excluded, as funding may
> already be in flight by then). Nothing is locked on chain at that point,
> so the abort costs nothing. Two things hold it back: a funding that is
> merely *queued* for confirmed coins keeps waiting while its §7.4 fund
> window is open, and a pending funding attempt of unknown outcome blocks
> the abort altogether. See the chapters "API: v1 HTLC Swaps" and "API: v2
> Adaptor Swaps".

## Safety properties

Pact's crypto core — the v1 witness construction, the v2 Taproot output and
tapleaf, the key derivation paths, and the adaptor reveal — matches the specs
and the pinned test vectors. Two operational details are worth understanding:

- **v2's cooperative redeem is not RBF-bumpable.** Its fee is sealed into the
  pre-signed adaptor sighash, so it cannot be fee-bumped after the fact the way
  an ordinary RBF transaction can. The engine handles this two ways: the redeem
  commits at the live market rate at init (live estimate, clamped) plus a CPFP
  redeem-bump child that spends the redeem's
  own sweep output to lift the package feerate if the network gets busy. The
  single-key refund path is always bumpable, so the funder is never the stuck
  party. See the chapter "Fees, Fee-Bumping & Auto-Refund".
- **A lying chain server cannot fabricate a settlement.** Before a spend the
  engine found in history or in a block is classified as a redeem or a
  refund, its signature is verified against the funding output
  (`witness_authentic`, `reconstruct.rs`). A history provider can invent a
  transaction, but not a signature by a key the script names.
- **Malformed mail cannot wedge the engine.** A sealed blob that fails to
  parse or decrypt (a nonce of the wrong length, say) is an error for that
  one message; it cannot stop the mailbox, the scheduler or the RPC server.
- **Relay trust is liveness-only.** Pact never trusts a relay or a chain backend
  for *safety* — timelocks and on-chain enforcement protect funds regardless of
  what any relay says. A misbehaving or offline relay can only delay a swap (a
  liveness failure), never steal from it. The remedy for a dead relay is the
  timelock refund.

> **Tip** — The atomicity guarantees are real and chain-enforced. As with any
> self-custody software, keep `pactd` running for the life of any funded swap,
> and prefer the **Medium** or **Long** timelock presets for larger value (see
> the chapter "Timelocks & Action Deadlines").

## Summary

The safety model is: the chain enforces the deal, timelocks bound the worst
case, confirmation depth defends against reorgs, and relays are trusted only for
liveness. v2's cooperative redeem is non-bumpable by construction; it commits at
the market rate and is dragged through by a CPFP child. Both protocols are
reviewed and live on every network.
