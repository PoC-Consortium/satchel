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

## Non-negotiables (carried from protocol-tron.md / spec §10)
- Every chain read is a hint the engine re-verifies (`read_lock` re-checks all
  terms; `watch_for_reveal` re-checks `sha256(s)==H`).
- `T2 < T1`, same Unix-seconds unit on both legs; TRON `locktime_skew_secs`
  leeway for SR clock skew.
- Fail closed on the gas gate (enough TRX/energy for claim AND refund).
- No v2/adaptor on account legs (Taproot absent) — Htlc-only.
