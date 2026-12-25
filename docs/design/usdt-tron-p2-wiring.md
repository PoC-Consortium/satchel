# P2 — wiring the account leg into the engine (staged plan)

Companion to `usdt-tron.md` (§3.2). This is the **hardened-code step**: routing
account-chain coins (USDT-TRON first) through the v1 swap engine. It is the
dominant-risk work, so it is staged into small, independently-testable
increments, and **everything account-related is behind a cargo feature** so the
default shipping build is byte-for-byte unchanged.

The adapter it wires to is `account-leg/` (the `AccountLeg`/`SwapLeg` traits +
`TvmLeg`, proven live on Nile through its trait methods).

## The one structural fact that shapes everything

The engine holds **no backend objects**. `Engine.coins: BTreeMap<coin_id, urls>`
(`engine.rs:43`) and `Engine::backend(&chain) -> Result<MultiBackend>`
(`engine.rs:1116`) builds a `MultiBackend` **on demand**, via
`chain_params(&chain)` (`engine.rs:120`) → `registry::lookup(coin_id, network)`,
which returns a UTXO `&'static ChainParams`. **An account coin has no
`ChainParams`, so `backend()` cannot be entered for it.**

⇒ `Engine::backend` + `chain_params` is the **single choke point**. Guarding it
protects the ~60 downstream `self.backend(...)` callers at once. The display /
status / fee / balance loops that are *meant* to show the account coin each need
their own account-aware branch (they must not error).

## Feature gate

- New cargo feature `account-coins` on `pact-libswap` (and surfaced by `pactd` /
  `satchel`). Off by default.
- `pact-libswap` gains an **optional** path dependency on `account-leg` behind
  that feature. Default build: `account-leg` (and its `anychain-tron` tree) is
  **not compiled**.
- All account engine code is `#[cfg(feature = "account-coins")]`. CI builds and
  tests **both** `--no-default-features`/default and `--features account-coins`.
- Rationale: the external contract audit (P1) is still open; the SDK tree is new
  to the product. The gate keeps the shipping default identical until the
  account path is complete and audited, exactly the staging the owner agreed to.

## Increments (ordered; each builds + tests green before the next)

### Increment 1 — account-coin registry + protocol gating (pact-coins only; NO engine edits) ✅ first
- Add an **account-coin catalog** + `is_account_coin(coin_id) -> bool` and
  `account_lookup(coin_id, network) -> Option<&AccountParams>` in
  `pact/coins/src/account.rs` (mirrors the `ChainDef` registry pattern; seeded
  with `usdt-tron` mainnet + nile from the pack schema).
- Add an **account-aware protocol decision**: account coins resolve to
  `vec![Protocol::Htlc]` only (never `Adaptor`), without overloading the UTXO
  `Capabilities{cltv,segwit_v0,taproot}` flags. A thin `protocols_for_coin` /
  `select_protocol_for` that short-circuits on `is_account_coin`.
- Pure, additive, fully unit-tested. Touches no engine, no tick loop, no new
  dependency. **Lowest risk; it is the foundation the engine guards consult.**

### Increment 2 — the choke-point guard (engine.rs, feature-gated, no behavior change)
- Behind `#[cfg(feature = "account-coins")]`, teach `chain_params` /
  `Engine::backend` (`engine.rs:120` / `:1116`) to recognize an account coin and
  route to an account path instead of the UTXO `MultiBackend`.
- Introduce an engine-held map of built `TvmLeg` adapters (keyed by coin_id),
  constructed from `Engine.coins[coin_id]` (the TRON grid URL) + the
  `AccountParams` (token/htlc contracts) + the seed-derived TRON key.
- At this increment the account path exists but the tick arms still return a
  typed "account leg: tick wiring pending" — so **no funds logic yet**, and the
  default (UTXO) build and behavior are provably unchanged.
- Add account-aware branches to the display/status loops so an account coin
  shows instead of erroring: `ensure_chains_live` (`:1335`),
  `coin_confirmations_view` (`:1550`), `configured_coins` (`:1368`, enumerates
  via `registry::all()` — must include account coins), `funding_fee` (`:1428`),
  wallet reads (`:1695`/`:1709`), pactd `listcoins`/`serverstatus`.

### Increment 3 — key derivation + wallet kind for TRON
- Account coins derive a secp256k1 key from the seed at SLIP-44 195
  (`AccountCoin.bip32_coin_type`, `account.rs:103`); bypass `wallet_kind_for`
  (`:12905`) / `nodeless_backend` entirely (no bdk/Electrum wallet).
- `TvmLeg::with_key(...)` gets this key. Balance/address display reads the token
  contract via the adapter, not a `ChainBackend`.

### Increment 4 — the tick arms (the real surgery; its own focused push, with the regtest harness)
Branch each v1 `tick_one_inner` arm (`engine.rs:9219`) on whether the leg's coin
is an account coin; account legs dispatch to the `SwapLeg` verb, UTXO legs keep
the identical existing path. Arm-by-arm mapping (from the dispatch map):
- `(Participant, Accepted)` fund leg B (`:9485` `self.fund`) → `SwapLeg::fund`
  (approve+newSwap). Funding detection `locate_funding` (`:9472`) →
  `SwapLeg::verify_funding`.
- `(Initiator, FundedA)` watch leg B to FundedB (`:9296`) → `verify_funding`;
  own-leg nurse/bump (`:9289`) → account no-op/resend.
- `(Initiator, FundedB)` auto-redeem leg B reveal (`:9245` `redeem`) →
  `SwapLeg::claim`; depth gate (`get_txout`/`tip_median_time`) → `Finality`.
- `(Participant, FundedB|RedeemedB)` **preimage watch** (`:9446`
  `find_spend_witness` + `:9452` `extract_preimage`) → `SwapLeg::watch_for_reveal`
  (the `Claimed` event); then claim leg A.
- Refund arms (`refund_after`, `try_refund_due`, `:9271`/`:9463`) →
  `SwapLeg::refund` once `block.timestamp >= timelock`.
- `RedeemedB`/`Completed`/`Refunded` burial latches (`tx_confirmations_min`,
  `nurse_settlement` `:9999`) → `SwapLeg::nurse` (solid-block finality).
- Crash recovery `recover_unrecorded_claim` (`:9074`, preimage at `:9106/:9115`)
  → account event re-scan. Invariant kept throughout: `sha256(s)==H`
  (`htlc.rs:243`).

### Increment 5 — compose / launch plumbing
- `satchel/src/compose.rs` (`:22`/`:138`) learns an account branch if the TRON
  connection string differs from the Core-RPC/Electrum shapes. The
  `--coin id=urls` → `coins_from_args` (`pactd/src/main.rs:611`) → `Engine.coins`
  path is reused (the "url" is the TRON grid endpoint list).

### Increment 6 — harness + e2e (needs a TRON node: java-tron private net / Docker)
- Deterministic cross-chain e2e (BTC-regtest ↔ TRON-private-net) in CI.

## Increment 4 — progress + the architecture decision (2026-12-21)

**Done (4a, 4b-1, 4b-2), all feature-gated, default build byte-identical:**
- 4a: record→`LegTerms` bridge (`account_leg_terms`) + `addr20_from_pubkey`
  (pinned to the private-key-1 address).
- 4b-1: `MockLeg` (in-memory contract HTLC) + a choreography test driving the
  account verb order (claim path + refund path) with no TRON node.
- 4b-2: `Engine::account_swap_leg(rec, leg) -> Box<dyn SwapLeg>` (keyed from
  the seed via `account::build_tvm_leg_for_record` — originally a role-aware
  per-swap key, since Increment 7 the one wallet account), + `is_account_leg` /
  `record_has_account_leg`. Additive; not yet called from the tick.

**Decision for 4b-3 — route-away, do NOT branch the existing arms.**
Reading `fund` (engine.rs:5161) and the arms confirmed the v1 tick is pervasively
UTXO-shaped: `swap_params`/`htlc_a/b`, `OutPoint`, `get_txout`,
`find_spend_witness`, and it reads `htlc_b_txid` **as a `bitcoin::Txid`**. An
account funding ref is `(contract, swap_id)`, not a txid/vout. Threading account
branches through the ~6 arms that touch an account leg would edit the hardened
path in many places and overload its fields.

Instead: at the top of `tick_one_inner`, after loading `rec`:
```rust
#[cfg(feature = "account-coins")]
if crate::account::record_has_account_leg(&rec) {
    return self.tick_account_swap(&rec); // dedicated v1 driver
}
// existing all-UTXO arms, UNTOUCHED
```
`tick_account_swap` drives a BTC(UTXO)↔USDT(account) v1 swap: the account leg via
`account_swap_leg` + `SwapLeg` verbs, the UTXO leg via the existing helpers
(`self.fund`/`redeem`/`refund`/`backend`). The existing arms are never edited, so
the battle-tested UTXO↔UTXO path cannot regress. Cost: a bounded, explicit
account-case choreography (one function, fully mock-testable).

**4b-3 steps (next focused push):**
1. ~~Store: add an `account_funding` field.~~ **Resolved — no schema change.**
   The account leg's `FundingRef::Contract { contract, id }` is a **pure function
   of the record + catalog**: `contract` = the catalog `htlc_contract` for the
   coin, `id` = `abi::swap_id` over the `LegTerms` projected from the record
   (`account_leg_terms`). So the funding ref is **recomputed**, never stored, and
   `SwapRecord` is untouched (zero blast radius across its ~16 literal sites, no
   migration). Transient account bookkeeping that does not fit the state machine
   (e.g. a broadcast-but-unconfirmed account claim) uses the existing `meta` KV
   store, exactly as `claim_pending:` / `funding_attempt:` already do.
2. Mock-injection seam: a `#[cfg(test)]` **thread-local** hook so
   `account_swap_leg` can yield a mock `SwapLeg`, letting a constructed test
   `Engine` drive `tick_account_swap` deterministically (no TRON node).
   Thread-local (not an `Engine` field) so the mock's interior mutability never
   has to be `Send + Sync` and `Engine: Send + Sync` is preserved.
3. Implement `tick_account_swap` arm by arm against the v1 state machine
   (Created/Accepted→fund; FundedA/B→verify_funding/claim; reveal watch via
   `watch_for_reveal`; refund after `block.timestamp>=T`+skew; nurse via
   solid-block finality), each covered by a mock-driven test.
4. The UTXO leg of the mixed swap **cannot** reuse the whole-swap helpers
   (`swap_params`/`fund`/`redeem`/`refund`) — they build an HTLC for BOTH legs
   and so require a `ChainParams` the account coin lacks. `tick_account_swap`
   drives the UTXO leg with **leg-local** primitives (a single-leg HTLC from the
   one chain's params, `backend`, `build_refund_tx`, `signed_htlc_spend`,
   `wallet_send_confirmed`, `get_txout`); only the account leg goes through
   `SwapLeg`. The hardened whole-swap helpers stay literally untouched.

**4b-3a done (committed `ce1bbe6`):** the route-away guard at the top of
`tick_one_inner` (feature-gated) + `tick_account_swap` as a typed hold proving
the engine→adapter dispatch seam + the thread-local mock-injection hook + a
routing test, no TRON node. Default byte-identical (201/201); feature 210/210.

**4b-3b done (committed `0670823`):** the first real arm — funding OUR leg when
it is the account leg. Alice funds leg A once Accepted, Bob funds leg B once
FundedA (mirroring the UTXO `fund()`'s (role,state) triggers and A→FundedA /
B→FundedB transition). `fund_account_leg` carries the §5 drive belt,
`verify_funding`-first idempotency (adopt, never double-fund; the TRON contract
also rejects a duplicate `newSwap`), and the fail-closed gas preflight. A
reusable **stateful shared mock** `SwapLeg` (persists across `account_swap_leg`
rebuilds) drives four tests. Default 201/201; feature 214/214.

**4b-3c done (committed `6364745`):** account-leg claim + completion (initiator).
`(Initiator, FundedB)` with leg B account: derive `s` from the seed, re-check
`sha256(s)==H`, `SwapLeg::claim` (revealing `s`), store `preimage`+claim txid in
the coin-agnostic `final_txid`, → `RedeemedB`; `(Initiator, RedeemedB)` →
`SwapLeg::nurse` solid-block finality → `Completed`+`settled`+tombstone.
Idempotency via `watch_for_reveal`-first adopt + the contract's own double-claim
rejection. Default 201/201; feature 216/216.

**4b-3d done (committed `143276f`):** participant reveal-watch + both parties'
timeout refunds + refund finality. `(Participant, FundedB)` with leg B account:
`watch_for_reveal` → extract `s` → `RedeemedB` (the leg-A redeem is 4b-3e); with
no reveal, fall through to the refund. `(Initiator, FundedA)` with leg A account:
the timeout fallback (the FundedA→FundedB verify is 4b-3f) refunds leg A at T1.
A shared `refund_account_leg` and a `(_, Refunded)` nurse arm (settled+tombstone);
a `meta` flag `account_refund:{id}` records WHICH leg was refunded so a mixed
swap's UTXO-leg refund (4b-3e) is left alone.
  - **Refund-gating decision (resolved):** `TvmLeg::refund` had no read-only
    timelock pre-check, so attempting every tick before `T` would burn energy on
    contract reverts. Rather than give the driver its own clock, the **leg is the
    single source of truth**: `refund` now reads the head-block clock
    (`now_block_time_secs`, a gas-free constant read) and returns the new typed
    `LegError::TooEarly { now, locktime }` before maturity; the driver treats
    `TooEarly` as a cheap HOLD. Defence in depth — the contract still enforces the
    same bound on-chain. The mock mirrors this exactly, so the hold→refund→nurse
    path is fully mock-drivable (4 tests). Default 201/201; feature 220/220.
    *Live re-prove of the new pre-check on Nile is pending a node session.*

**4b-3e — the UTXO leg of the mixed swap (leg-local orchestration).** The
largest and most delicate; staged into sub-increments.

> **Owner decision (2026-12-21), revising the earlier route-away framing:** the
> UTXO leg does NOT re-implement the funding/redeem/refund orchestration. The
> whole-swap `fund` / `redeem` / `refund` bodies turn out to be *already
> leg-local* — the only thing binding them to both legs is the `swap_params`
> call at the top (which the account leg's missing `ChainParams` breaks) and,
> for funding, the participant's cross-leg §7.4 + chain-A reorg pre-check. So we
> **reuse the hardened money-path by extraction**, not by duplication: lift each
> body into a shared leg-local helper that both the whole-swap entrypoint and
> the account driver call (the driver supplies the per-leg `Htlc` via
> `utxo_leg_htlc`, skipping `swap_params`). This keeps the F3 / adopt /
> `FundingQueued` / history-classification / confirmed-only belts in ONE place.
> Each extraction is behavior-preserving **by construction** — a verbatim move
> of the body, no logic change. NOTE on verification: libswap's unit suite
> exercises these money-path methods only on their error/guard paths and the
> state machine, NOT the broadcast happy path (it calls `fund` twice, both
> `unwrap_err`; never `redeem`/`refund`). So "default 201/201" confirms the
> extraction compiles and the guard/state tests still pass — it is NOT an
> end-to-end proof of the moved body. The authoritative behavioral check is the
> **e2e regtest harness** (CI on PR to master; also runnable locally). As of
> 4b-3e-2b it has NOT been run this session (no node), so the fund extractions
> rest on construction + review until that harness runs.

- **4b-3e-1 done (committed `c0b8dc7`):** `utxo_leg_htlc(rec, leg)` — the
  leg-local HTLC builder (byte-faithful to `SwapParams::htlc_a`/`htlc_b`), the
  base for everything below. Feature 221/221; default 201/201.
- **4b-3e-2a done (committed `f0a2d6b`):** extracted `fund`'s leg-local body
  into `fund_utxo_leg_body(rec, leg, chain, htlc, amount, swap)`; `fund` keeps
  `swap_params` + the role/state gate + the participant §7.4/reorg pre-check,
  then delegates. Verbatim move (behavior-preserving by construction); default
  201/201 and feature 221/221 green (guard/state coverage, not the broadcast
  body — see the verification note above). No account caller yet.
- **4b-3e-2b done (committed `ef6f6c0`):** `fund_utxo_leg_of_mixed` wires the
  driver's fund arm (`(Initiator,Accepted)|(Participant,FundedA)`, non-account
  leg) to `fund_utxo_leg_body` via `utxo_leg_htlc`. Also extracted
  `locate_funding_leg` (on the happy path, it too called `swap_params`); the
  public `locate_funding` delegates, its five other callers unchanged. The
  `self.fund` recursion in the Funded branch is never reached for a mixed swap
  (`classify_v1_legs` → `None` there). Default 201/201; feature 222/222 with a
  wiring test (routes to the shared body, not the account path/hold). Full fund
  execution is e2e-covered like the whole-swap path — no node-free backend-mock
  seam exists, so the unit test asserts the routing reaches `backend()`.
  *Deferred to 4b-3f:* the participant §7.4 fund-deadline + chain-A reorg
  re-verify (cross-leg; the sibling is the account leg); an adopted mixed swap
  fails closed in the F3 belt (`classify_v1_legs` is `None`) until that belt is
  made leg-aware — safe, and a fresh swap funds normally.
- **4b-3e-3a done (committed `4c616b3`):** initiator reveals `s` on a UTXO leg B.
  Extracted `redeem_utxo_leg_b_initiator_body(rec, htlc)` (verbatim; the §7.4
  reveal-deadline guard now lives in the shared body, so neither caller can skip
  it); `redeem_utxo_leg_b_of_mixed_initiator` wires `(Initiator, FundedB)` for a
  non-account leg B. Advances `FundedB → RedeemedB`. Default 201/201; feature
  223/223 with a routing test. (Verification caveat as above — e2e pending.)
- **4b-3e-3b done (committed `fb85b32`):** the leg-B-UTXO burial to `Completed`
  (extracted `bury_redeemed_leg_b_initiator`) + the participant leg-A UTXO redeem
  (extracted `redeem_utxo_leg_a_participant_body`). Default 201/201; feature
  225/225.
- **4b-3e-3c done (committed `e70f72a`):** the participant MIRROR path
  (account leg A / UTXO leg B — Alice sells USDT for BTC). `watch_utxo_leg_b_participant`
  (reveal extract or T2 refund) + `claim_account_leg_a_participant` (SwapLeg
  claim + finality). The mixed-swap settlement choreography is now complete in
  BOTH orientations. Feature 230/230.
- **4b-3e-4 done (committed `255c1b3`):** extracted `refund`'s leg-local body
  (`refund_utxo_leg_body`) + `bury_refunded_leg`; wired the UTXO-leg refund arms
  via `refund_utxo_leg_of_mixed`. Feature 227/227.

- **4b-3f — cross-leg glue + finality clocks (in progress).**
  - **4b-3f-1 done (committed `3a51524`):** the §7.4 reveal deadline on the
    ACCOUNT leg. PactHtlc `claim` has NO timelock upper bound (verified against
    `contracts/PactHtlcTrc20.sol`), so — exactly as the UTXO leg uses MTP — the
    engine must refuse a fresh account-leg reveal within `reveal_margin` (+ the
    family skew) of T2; an already-on-chain reveal is adopted regardless. Added
    `SwapLeg::now_secs()` (the account head-block clock) + the typed
    `RevealDeadlinePassed`; `tick_mixed_initiator_funded_b` reveals while safe
    and else falls back to the leg-A refund. Feature 232/232.
  - **4b-3f-2 done (committed `57e7673`):** the counterparty-funding VERIFY steps
    that advance a fresh mixed swap autonomously —
    `tick_mixed_participant_accepted` (→ FundedA) and
    `tick_mixed_initiator_funded_a` (→ FundedB, with the leg-B verify ISOLATED so
    a chain-B outage never suppresses the due leg-A refund, sec-review
    2026-09-09 #9). `try_refund_utxo_leg_of_mixed` gives the UTXO analogue of the
    gas-free account `TooEarly` quiet hold. Feature 235/235.
  - **4b-3f-3 — moved to the Increment 6 harness (finding, 2026-12-22).**
    Investigated carefully: every 4b-3f-3 item reads LIVE sibling-leg or clock
    state, so each is integration-shaped, not node-free unit-testable, and
    forcing it into the account driver either breaks the isolated node-free fund
    tests (the reorg guard reads the UTXO leg A, which unit tests have no backend
    for) or needs an unsafe "skip on read error" shortcut. The current behaviour
    is SAFE in every case — the participant's own refund is the backstop, and an
    ADOPTED mixed swap failing closed in `classify_v1_legs` is conservative, not
    dangerous (a FRESH swap funds and completes normally). So these land WITH the
    e2e harness, where a real reorg / deadline / takeover can actually exercise
    them:
    - chain-A reorg re-verify before the participant commits leg B (a decision
      comment marks the spot in the fund arm);
    - participant §7.4 fund-deadline abort (clean — nothing locked on Bob's side
      yet);
    - leg-aware `classify_v1_legs` (would need `LegClass` + its 5 adoption /
      reconcile callers to learn account-leg contract state — a large change to
      load-bearing safety code, deliberately not rushed);
    - the optional `funded` courtesy message (the swap_id is deterministic, so
      detection never depends on it).

**Status: the mixed-swap tick driver is functionally complete** — both
orientations, full lifecycle (fund → counterparty-verify/advance → §7.4-guarded
reveal → claim/complete → timeout refund → burial), all mock- and routing-tested
with the default build byte-identical. The money-path broadcast remains e2e-only
(see the verification caveat above). Remaining to ship: 4b-3f-3 hardening,
Increment 5 (compose/launch), Increment 6 (the e2e harness).

## Increment 6 — the e2e TRON node (CI-grade, decided 2026-12-22)
**Decision (owner):** use **`tronbox/tre`** (TRON Runtime Environment) as a
Docker container, run identically as a GitHub-Actions service/step and locally.
It is a single java-tron process with **P2P disabled**, producing blocks locally
from a built-in genesis witness — self-contained and about as deterministic as
java-tron gets — with pre-funded genesis accounts and the FullNode + Solidity
HTTP APIs, so the harness can deploy PactHtlc + a mock USDT TRC-20 and fund keys
at startup. 1:1 property: the same pinned image tag runs on `ubuntu-latest`
(Docker preinstalled) and on a dev box with Docker. Fallbacks:
`tronprotocol/tron-docker` `private_net` or java-tron `--net private`;
`tronprotocol/system-test` is the reference for the "wait for HTTP API, then
run" CI sequencing. Caveat: java-tron block production is not frozen-clock like
`bitcoind -regtest` mocktime, so TRON-leg timelock-maturity tests pace to real
block time (tre blocks are fast) — fine for e2e, just not instant.

**Scaffolded (`4e4384e`):** `.github/workflows/tron-e2e.yml` runs `tronbox/tre:dev`,
deploys the contracts via the spike's `nile.live.mjs`, and runs the account-leg
live trait tests against tre (`account-leg/tests/live_nile.rs`, now endpoint-
parameterized by env — Nile defaults unchanged). CI gap also fixed: the `engine`
job now clippy+tests `--features account-coins` and the `account-leg` crate (kept
out of the fmt job). The workflow is FIRST-RUN-PENDING — authored without a local
Docker run; the pre-funded-key source and image tag are the two bits to confirm
on the first CI run (marked in-file). Everything it drives on the Rust/spike side
is tested; only the Docker/tre orchestration is unproven until it runs. Remaining
for a full CROSS-CHAIN mixed-swap e2e (BTC-regtest ↔ tre, driving pactd with both
nodes): a TRON node wrapper in `pact/harness/framework/` + a mixed scenario — the
natural home for the deferred 4b-3f-3 reorg/deadline/classify hardening.

## Increment 7 — swap creation, the wallet account, cross-chain e2e (2026-12-22)

Writing the cross-chain e2e against a local `tronbox/tre` node surfaced two gaps
the mocked driver tests could not: no mixed swap could be *created*, and the
key model had no way to get funds onto the swap's TRON address.

**Key model (owner decision): one wallet account per seed.** The driver signed
an account leg with a per-swap key (counter-based for the initiator, anchored
for the participant), so each swap funded and received USDT on a fresh address
— and nothing moved USDT or TRX onto it or swept proceeds off it. Now a party
uses ONE account, the chain's standard `m/44'/195'/0'/0/0`
(`PactSeed::account_wallet_secret_key`): it funds every leg and receives every
claim. Its compressed pubkey rides in the account leg's handshake slot; the UTXO
leg keeps its per-swap keys. No wire or schema change. Same path on every
network, so the seed opens the same account in any TRON wallet. Cost: a user's
swaps are linkable on one address (normal on an account chain).

**Handshake.** `offer` / `accept` / the `accept` handler take an account leg
through the account catalog: `ensure_mixed_pair_supported` (exactly one account
leg, the other an HTLC-capable UTXO chain), the token fingerprint in `fp_a/fp_b`
(mandatory for an account leg), nominal depth 1, the catalog's lock-time skew,
and `ensure_legs_constructible` (the account lock needs two distinct accounts).
`wallet_address` / `wallet_balance(s)` answer for an account coin, and amounts
parse in the token's decimals. All behind `account-coins`.

**Regtest catalog.** A private chain's contracts are deployed per run, so
`PACT_REGTEST_ACCOUNT_DEPLOYMENTS` names a TOML file that adds the *regtest*
network of a built-in account coin (only regtest; mainnet/testnet stay
compiled in).

**Cross-chain e2e — green locally and in CI** (`pact/harness/tests/usdt_tron.py`,
`framework/tron.py`, the `tron-swaps` job in `tron-e2e.yml`). Bitcoin regtest ↔
tre, each party on its own pactd, scheduler-driven with no `funded` messages:
- `UsdtForBtc`, `BtcForUsdt` — a complete swap in each orientation;
- `RefundUsdtLegA` — both legs funded, no reveal, both refunds;
- `RefundUsdtLegB` — the same, plus the initiator waking after T2 and REFUSING
  to claim (the contract claim has no upper bound; only the engine's §7.4 guard
  stops it). The refusal is now a visible `reveal-refused` tick event;
- `LateFunderAborts` — the participant wakes after his fund deadline, locks
  nothing and aborts; the initiator reclaims leg A;
- `NoGasNoLock` — a party whose TRON account cannot pay for the claim does not
  lock its bitcoin.

tre has no mocktime and its clock is the wall clock, so the harness can run the
BTC node on the wall clock (`btc_wall_clock`) and the refund scenarios wait out
real ~1 minute timelocks. `tre_mine` (POST `/tre`) makes blocks on demand.

**4b-3f-3 hardening, done in this increment** (each with a unit test and, where
it reads live state, an e2e scenario):
- the participant's pre-funding checks in the tick's fund arm — the §7.4 fund
  deadline on leg B's own clock (past it: abort, nothing locked) and the leg-A
  re-verify against a reorg. A leg B already locked on-chain skips both and is
  adopted;
- `abort()` refuses while our account leg is funded. It only knew the UTXO
  funding pointer, which an account leg never sets, so a cancel would have
  stopped the refund watch with tokens in the contract. It now checks the state
  and the chain, failing closed if the chain cannot be read;
- a gas gate before funding the UTXO leg, for the party that will CLAIM the
  account leg.

**Still open:** see Increment 8.

## Increment 8 — the offer book, settled locks, the second machine (2026-12-22)

**The board path.** Posting and taking an offer (board and private slip) now
know account coins: leg values (an account leg only has to be non-zero — its
fees are gas), the pair rule (HTLC only, against an HTLC-capable UTXO chain),
the deployment fingerprint in the offer, and the board clock (an account
chain's head-block time). The funds gate for an account coin checks the token
balance — for a new offer, on top of what live offers already commit — and the
chain gate checks that the node answers and that the account holds the gas
reserve. Both sides of every swap pay gas on the account chain (fund + refund,
or claim), so the gas check gates posting and taking alike.
`listcoins` and `listpairs` list the account coins (`"kind": "account"`, with
the wallet account's address, token balance and gas balance). Two e2e
scenarios run a swap from a board offer over a live Nostr relay, one per
orientation.

**Found by the board e2e.**
- The `accept` handler tried to fund a mixed swap through the whole-swap
  `fund()` (which cannot build it), logged a retry, then failed permanently
  because the scheduler had funded in between. It now leaves a mixed swap to
  its driver.
- A mixed swap had no pre-funding timeout: a handshake that stalled before any
  funding stayed "active" for ever. It now aborts after the same window as an
  all-UTXO swap. Past the window nothing new is funded (a stale record may
  belong to a swap long over); a lock of ours already on chain is adopted, and
  the participant looks once more for leg A before giving up.

**A settled lock is not a funded lock.** The contract keeps a lock's entry for
ever, with `claimed` / `refunded` flags; `read_lock` reported any entry as
funded. Nothing reachable relied on it — the §7.4 deadlines close each window
before the other party can refund — but it was a fail-open read under the
checks that commit money (the participant's leg-A re-verify) and the secret
(the initiator's reveal). `verify_funding` now reports only an unsettled lock;
the new `lock_status` verb gives the whole history (absent, locked, claimed,
refunded, each with finality).

**The second machine.**
- Double-fund guard: the "was this leg already spent?" history check before
  funding is now leg-local (`classify_v1_utxo_leg`), so it also covers the UTXO
  leg of a mixed swap. An account leg cannot be funded twice (the contract
  refuses a second lock under the same terms).
- Follow: a followed mixed swap was never evaluated and stayed in the list for
  ever. `follow_mixed_one` observes the UTXO leg as a v1 leg and the account
  leg through `lock_status`, and feeds both into the same terminal decision as
  every followed swap (purge only on a fresh re-read, deep on our own leg).

- Takeover: `fast_forward_mixed` reads both legs fresh and
  `mixed_takeover_target` (a pure function, unit-tested as a matrix) decides
  where the driver resumes. It does not trust the follower's display state,
  which reads "refunded" as soon as either leg is refunded while our own leg
  may still be locked. A UTXO settlement already on chain is adopted as the
  final transaction; an account settlement is adopted by the claim and refund
  arms themselves (`lock_status`). If a leg cannot be read, or the UTXO leg
  is spent by a transaction this backend cannot show, the takeover is refused
  and nothing is written.
- e2e `SecondMachines`: the USDT buyer's machine is killed with both legs
  locked; its standby takes over, extracts the secret and claims on the
  original Bitcoin lock, while a standby of the seller follows and purges.

**The settlement nurse did not work for a mixed swap.** `maybe_bump` and
`adopt_settlement_winner` built the HTLC from the whole-swap parameters, which
a mixed swap does not have: an unconfirmed claim or refund of the UTXO leg
errored every tick and was never fee-bumped (regtest mines at once, so no
scenario saw it). Both now build the leg locally for a mixed swap
(`settlement_leg_htlc`; unchanged for an all-UTXO swap). Also added: the
participant's `Completed` arm (keep the UTXO claim confirming, then retire the
watch), the refund of leg A after a reveal that outlives T1, and completion of
an adopted account reveal that has no transaction id to nurse.

The funding nurses had the same dependency and were not called for a mixed
swap at all: its own UTXO funding was never fee-bumped while unconfirmed, nor
re-pointed after a replacement. `maybe_bump_funding_v1`,
`maybe_resync_funding_v1`, `repoint_funding_v1` and `locate_funding` now build
the leg the same way, and the mixed driver runs them where the whole-swap
arms do (initiator waiting on leg B, participant watching for the reveal) —
best effort there, so a nurse error never stops the watch or a due refund.

A takeover is no longer refused because the COUNTERPARTY's Bitcoin lock is
unreadable. A node without an address index cannot tell "never funded" from
"funded and spent" for a lock it holds no pointer to; refusing there left this
machine's own lock unwatched — and a participant's lock claimable by the
secret's holder after its refund was due. `fast_forward_mixed` now falls back
to a live read of that lock: found, it is a normal live leg; not found, the
swap resumes on our own lock alone (wait, or refund at the timelock — nothing
is claimable from a lock that is not live). Still refused: our OWN lock
unreadable, and "the counterparty claimed our lock" on a blind read (nothing
of ours is locked then). e2e `StandbyReclaimsUsdt`, on a plain node.

A machine that comes BACK after its standby moved the swap on now notices.
The all-Bitcoin reconcile-on-resume pass did not cover a swap with an account
leg: the returned owner sat at its old state for good (and would have tried to
refund a spent lock once its timelock passed). `reconcile_driven_mixed` runs
the takeover's own chain reading once per process start and writes the result
only when it is AHEAD of the record (`mixed_progress_rank`) — a record whose
own claim is still unconfirmed reads as "both legs locked" on chain and is left
alone. It broadcasts nothing; an unreadable chain is retried next tick.

**The second-machine matrix for a USDT swap** (`tests/usdt_tron.py`, all on a
plain Bitcoin node, the worst backend):

| The dead machine | Where the swap stood | The standby must | Scenario |
|---|---|---|---|
| taker, pays BTC | both legs locked | claim the USDT on the original lock | `SecondMachines` |
| maker, sells USDT / sells BTC | both legs locked, nothing revealed | reveal and complete; the returned owner sends nothing | `MakerStandbySellsUsdt`, `MakerStandbySellsBtc` |
| taker | maker has claimed (secret public) | read the secret off Bitcoin / off the contract and claim | `TakerStandbyClaimsUsdt`, `TakerStandbyClaimsBtc` |
| maker, sells USDT | handshake done, nothing locked | lock once and complete (the contract proves "never locked") | `PrefundingTakeoverSellsUsdt` |
| maker, sells BTC | handshake done, nothing locked | lock nothing: "never locked" is unprovable there, the takeover is refused | `PrefundingTakeoverSellsBtc` |
| maker, sells USDT | own USDT locked, taker gone | refund the USDT after T1 | `StandbyReclaimsUsdt` |
| taker, sells USDT | both locked, then the maker refunded its BTC | refund the USDT — watching standby (display reads "refunded") and late standby (never saw the BTC lock); the returned owner finds it refunded | `WatchingStandbyReclaimsUsdt`, `LateStandbyReclaimsUsdt` |

Because the catch-up pass runs on every start, `RestartsUsdtLegA` /
`RestartsUsdtLegB` restart BOTH machines after every step of a healthy swap —
including with a Bitcoin claim still unconfirmed — and require exactly one
lock and one claim per side.

The fee nurses of the Bitcoin leg have their scenarios too (`FeeBumpsUsdtLegA`,
`FeeBumpsUsdtLegB`): the lock and the claim of it are each replaced at a
higher fee while held out of a block, and the swap completes on the
replacements.

`WrongLocksIgnored`: locks under the swap's own hash, for the right receiver,
but a unit short or refundable early, do not make the secret's holder move —
the contract keys a lock by ALL its terms, so only the agreed one is ever seen.

**Seed-only rescue** (`Rescue*`, eight scenarios): a party's data directory
is destroyed mid-swap and a fresh install gets only the seed. It finds the
swap on the relay, shows it read-only (`rescuestatus` warns, nothing is
adopted, `restorefromrelay` does not adopt either), and after the explicit
takeover finishes on the original locks — maker and taker, with only the
maker's lock out, with both legs locked, and after the reveal, in both
directions. No engine change was needed: the rescued record goes through the
same takeover reading as a standby's. With Electrum-only parties the wallet
itself is rebuilt from the seed.

**On a public TRON test network** (`PACT_TRON_LIVE=1`, Nile by default;
Bitcoin stays on regtest). The harness then uses the contracts already
deployed there, pays TRX from one funded key only as far as an account is
short, keeps the parties' seeds between runs (gitignored), and waits for real
blocks. Three scenarios, run 2026-12-23, all passed:

| Scenario | Result | TRX paid in fees |
|---|---|---|
| `LiveUsdtForBtc` (USDT is leg A) | completed in 152 s | lock 15.6, claim 4.8 |
| `LiveBtcForUsdt` (USDT is leg B) | completed in 149 s | lock 15.9, claim 3.7 |
| `LiveRefundUsdt` (buyer never locks) | refunded 18 s after T1 | lock + refund 21.0 |

About a minute of each swap is solid-block finality of the USDT lock, and
another minute that of the claim. Not run on every pull request: it needs a
funded key and a public endpoint. The gas reserve the engine demands before a
swap (about 150 TRX) is several times what a swap cost here; whether to lower
it is a product decision for the UI work, and Nile's energy price is not
mainnet's.

**In the app.** The app's daemon is built with `account-coins` (CI app job,
release build, playground); the default `cargo build` is unchanged. What the
app adds on top of the daemon:

- *Coin setup*: an account coin takes a list of network addresses and nothing
  else (`funding_wallet = "account"` in `satchel.json`, the list passed to the
  daemon verbatim). "Check address" runs `validatecoin`: each endpoint must be
  reachable, serve the network the catalog names (chain id = the tail of the
  first block's id) and have both contracts. The catalog carries the default
  endpoint per network.
- *Wallet card*: the token balance in its own decimals, a second line for the
  fee coin (amber when it does not cover the reserve), Receive (one address),
  Send (the token) and Send TRX. Sends go through `sendtoaddress` /
  `sendgas`; a TRX send that would leave less than the reserve under a running
  swap is refused.
- *Offers and takes*: USDT is the quote of every pair it is in (BTC reads as
  its dollar price), only the Standard swap is offered, amounts are scaled by
  each coin's decimals everywhere, the fee preview prices the USDT side in
  TRX, and the review refuses a swap the fee coin cannot pay for.
- Mainnet: the coin is not in the catalog there, so the app does not show it.

Tests: `WalletSendsAndChecks` (e2e, local node) for the daemon side;
`satchel/ui/tests/usdt.spec.ts` (Playwright, simulated daemon) for the
screens.

**The other coin and the backend are switches** of the same suite:
`PACT_USDT_PAIR=btc|btcx` and `PACT_USDT_BACKEND=node|electrum` (Electrum-only
parties whose wallet comes from the seed — what Satchel ships with). All four
combinations pass. Two things differ by design:
- Against BTCX the six scenarios that wait out a real timelock do not run: the
  TRON chain lives on the wall clock, and the PoCX regtest node cannot (forging
  moves its clock ahead). The timelock code is the same for both coins.
- With an Electrum server a Bitcoin seller's pre-funding takeover completes:
  address history proves "never locked", which a plain node cannot.

The regtest fee-market hook (`_settestfeerate`) now reaches the Electrum and
seed-wallet estimators too, so the fee nurses are exercised there.

CI (`tron-e2e.yml`) runs in two tiers. A pull request runs the full suite
against Bitcoin on an own node in three parallel slices (`--shard I/N`), plus a
smoke set (`PACT_USDT_SET=smoke`) on each other combination. Nightly, and on
demand, the full suite runs on every combination.

**Still open:**
- A takeover is refused when our OWN Bitcoin lock cannot be shown (pruned node
  or another wallet), and when the counterparty claimed our lock but the
  Bitcoin leg reads blind. A pre-funding takeover by a Bitcoin seller on a
  plain node is refused the same way; nothing is locked there, and the taker's
  side times out by itself.
- DECIDED 2026-12-25: a mixed swap always locks by itself, like an adaptor
  swap, and the manual `fund` / `redeem` / `refund` RPCs refuse it by name
  (`ensure_manual_steps`). `--auto-fund` is gone: locking is pactd's default,
  and `--manual-fund` is a test switch for standard UTXO swaps only. Each side
  of a mixed swap now sends the `funded` courtesy note, as a hint: it never
  advances the swap, an account-leg note carries nothing to keep, a UTXO-leg
  note's pointer is kept only if the output checks out
  (`note_mixed_funded`). It does not make a swap faster: the lock still has to
  reach its depth or an irreversible block before anything moves.
- Sending USDT/TRX out of the wallet account, and the Satchel UI for all of it.
- Mainnet: deploy + audit `PactHtlcTrc20`, then add the mainnet catalog entry.

## Endpoints: a list, three active, agreement (2026-12-24)

A TRON endpoint is somebody else's node behind an HTTP address. The coin takes
a LIST of them and treats it as the Bitcoin side treats public Electrum
servers (#98-#102): absence is tolerated freely, disagreement never.
`account-leg/src/http.rs`, tests in `account-leg/tests/endpoints.rs`.

| | |
|---|---|
| Active set | up to 3 of the list carry traffic; the rest are standbys, not contacted until one of the three fails. Sticky: a recovered endpoint does not push its replacement out. |
| Health | learned from real traffic only. A failure (no connection, timeout, an HTTP error such as "too many requests") opens a backoff window, 5 s doubling to 5 min. |
| Network check | before an endpoint is asked anything else, it is asked for its first block; one that serves another network is set aside. |
| Reads a swap decision rests on | lock state (head and final), the chain clock, the final block, a transaction's receipt: put to every active endpoint. `quorum` must answer and ALL answers must be the same; two against one is still a disagreement and the read fails, to be retried on the next tick. Clock: within 60 s, the earliest wins. Final block: the lowest wins. Receipt: an endpoint that has not seen the transaction does not veto. |
| Quorum | 2 on mainnet (and coin setup refuses a list shorter than that), 1 on test networks: `account::account_quorum`. |
| Display reads | balances, energy, prices: the first endpoint that answers. |
| Broadcast | through every active endpoint; one acceptance is enough. |
| The revealed secret | read from contract state (`secrets(id)`), which every node serves. Self-verifying (`sha256(s) == hashlock`), so one endpoint is enough and no quorum applies; the active endpoints are asked at once, then the standbys, until one shows it. |
| Status | `serverstatus <coin>` and the Network page: per endpoint state, role (`view` = active, `standby`), latency, last error. `listcoins` carries the counts. |

Keyless endpoints that answered on 2026-12-24 (one request each):

| Network | Endpoint |
|---|---|
| Nile | `https://nile.trongrid.io` |
| Nile | `https://api.nileex.io` |
| Nile | `https://nile.tronstack.io` |
| Mainnet | `https://api.trongrid.io` (throttled without a key) |
| Mainnet | `https://api.tronstack.io` |
| Mainnet | `https://tron-rpc.publicnode.com` |
| Mainnet | `https://tron-mainnet.gateway.tatum.io` |

The three Nile ones are the testnet default. Ankr, Chainstack, GetBlock,
NOWNodes and dRPC wanted a key or do not speak this API. TronGrid and
TronStack may share an operator - not verified.

## Contract revision: the secret in storage, and USDT's `false` (2026-12-24)

Two changes to `PactHtlcTrc20`. Both belong in the audit scope. Deployed on
Nile twice:

| Token | Swap contract | Used by |
|---|---|---|
| `TXYZopYRdj2D9XRtbG411XZZ3kM5VkAeBf` - Nile's copy of the real USDT (same bytecode as mainnet; from the Nile faucet) | `TC2eukPTDe1w2SoRUPYYfabpxfmi7FgkVZ` | the testnet catalog, so the app on testnet; the live tests with `PACT_TRON_REAL_TOKEN=1 PACT_TRON_USDT=... PACT_TRON_HTLC=...` |
| `TSjf71MhKNBHCTR3gWSkR1SDbkLpvuoVhE` - the test token, which the harness can mint | `TKE6ajXpRfmqK6GsfmdcfMTr6Ys3qDdtHK` | the live tests by default |

Both pairs ran the three live scenarios (USDT for BTC, BTC for USDT, refund
after the timeout) on 2026-12-24 and passed. With the real token: lock
156,070 energy (about 15 TRX there), claim 56,755 or 71,755 (6 to 8 TRX),
refund 35,796.

**1. `claim` stores the secret.** `mapping(bytes32 => bytes32) public secrets`,
written once, after the hashlock and "not settled" checks and before the token
moves. Before this the secret was only in the `Claimed` event, and events are
kept by indexing services (TronGrid's `/v1/contracts/.../events`), not by plain
nodes: the read a USDT seller's Bitcoin claim depends on had one keyless
provider, and it only returned the latest 200 events. Contract state is served
by every node, so the endpoint list now covers this read too. Nothing new is
disclosed - the secret is already in the claim transaction - and nothing false
can be stored. The event is still emitted; Satchel no longer reads it.

**2. Token movement is judged by the escrow's own balance, not by the token's
return value.** The real USDT on TRON returns `false` from a `transfer` that
succeeded (`StandardTokenWithFees.transfer` has no `return` statement;
`transferFrom` does return `true`). Verified on 2026-12-24 against the
verified source and by simulated calls on mainnet
(`TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t`) and on Nile's copy
(`TXYZopYRdj2D9XRtbG411XZZ3kM5VkAeBf`, same bytecode): `transfer` of 1 unit
returned a zero word and emitted `Transfer`; `transferFrom` returned 1; a
transfer over the balance reverted. The previous contract required "no return
data, or `true`" - the usual safe-transfer rule, right for Ethereum's USDT and
wrong here: with real USDT a lock would have succeeded (`transferFrom`) and
then **neither claim nor refund could ever have paid out**. It went unnoticed
because the test token returned `true`.

Now: the call must not revert, and the escrow's `balanceOf` must have changed
by exactly the amount (in for a lock, out for a claim or refund). That holds
whatever the token returns, refuses a token that keeps a fee on the way in,
and does not depend on the token's "deprecated" switch. An entry whose
receiver is the escrow itself is refused at `newSwap` (its payout would not
move the balance). The test token (`MockUsdt`) now returns `false` from
`transfer` like the real one, so every claim and refund in the suite runs
through the defect. The live run with Nile's copy of the real contract is the
proof against the real code.

## The activity list, and the lock's transaction (2026-12-25)

**History.** `listtransactions <account coin>` lists what the wallet account
did. A TRON node keeps no per-account history; TronGrid-style endpoints do
(`/v1/accounts/<addr>/transactions` for the account's own transactions and
their fees, `.../transactions/trc20` for the token's transfers). The first
endpoint in the list that has these routes is used
(`TronHttp::account_history`); when none has, the answer is
`available: false` and the app says so. Rules:

- Display only. One endpoint's word is taken, so nothing reads this to decide
  anything; balances and swap state stay on the agreed reads.
- An endpoint without the routes is not at fault: the request bypasses the
  health bookkeeping, so asking for history can never take an endpoint out of
  the active set.
- Two lists are merged by transaction id (`history::rows`): the token row
  carries the amount, the own transaction carries the fee and, through the
  called method, the name (`swap_lock`, `swap_claim`, `swap_refund`,
  `approve`). A token movement the account made itself is also decoded from
  its own call data, so it has its amount where the index has no token list
  (the local `tre` node) or lags.
- Each list is its newest 50; rows older than where a full list ends are
  dropped, since the other list would tell half of the event there.

**The lock's transaction.** `fund` on an account leg returns the `newSwap`
transaction id (`FundingRef::Contract { tx }`), kept on the record as
`account_lock_txid` for the swap's on-chain detail. It is deliberately NOT put
into `htlc_*_txid`: a TRON id parses as a Bitcoin txid, and those pointers
mean "an output exists" to the UTXO code paths. An adopted lock (a crash
before the write, a takeover) and the counterparty's lock have none; the lock
is found by its terms either way.

**Playground.** `python -m play --tron` keeps Bitcoin on the wall clock
(`PacedMiner(wall_clock={"btc"})`): PoCX forging pushes the shared mock clock
hours ahead and TRON has no mock clock, so a mixed swap's timelocks landed
eleven hours out. BTCX is then out of step, so that mode carries the BTC/USDT
book only. A debug build of the app given `SATCHEL_DATA_DIR` skips the
single-instance guard, which the two-window mode needs.

## Non-negotiables (carried from protocol-tron.md / spec §10)
- Every chain read is a hint the engine re-verifies (`read_lock` re-checks all
  terms; `watch_for_reveal` re-checks `sha256(s)==H`).
- `T2 < T1`, same Unix-seconds unit on both legs; TRON `locktime_skew_secs`
  leeway for SR clock skew.
- Fail closed on the gas gate (enough TRX/energy for claim AND refund).
- No v2/adaptor on account legs (Taproot absent) — Htlc-only.
