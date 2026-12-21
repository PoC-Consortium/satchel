# account-leg — the account-chain interop layer (real, staged)

The family-generic **`AccountLeg`** that lets Satchel's v1 atomic-swap engine
settle a leg on an account chain (TRON/TVM today; EVM shares the ABI). It turns
the mechanism proven live on Nile (`spike/tron-rs-sign`, `spike/tron-rs-probe`,
`spike/usdt-tron`) into trait-shaped, verifying, testable code.

**Status: staged, not wired.** This is a standalone crate — deliberately NOT a
member of the `pact` workspace — so it can mature as real code without touching
the hardened UTXO build. P2 (engine wiring) brings it in behind the account
`kind`; see `docs/design/usdt-tron.md` §3.2 and the Extensibility model.

## Layering

```text
engine  ↔  SwapLeg  ↔  AccountSwapLeg<A>  ↔  AccountLeg (A)  ↔  chain
   (UTXO leg implements SwapLeg directly)     tvm/tron | evm | …
```

- `SwapLeg` — what the state machine drives (UTXO and account legs both satisfy it).
- `AccountLeg` — the interop layer, one compiled-in impl per chain **family**.
- `AccountSwapLeg<A>` — adapts any `AccountLeg` to `SwapLeg`, written once.
- `abi` — the HTLC contract ABI, **identical across every family** (EVM reuses it
  unchanged); only transport/signing/gas differ.

## What is proven

- **8 offline unit tests** pin the pure core to the canonical vectors: the
  selectors (`a46c7311`/`9daba885`/`3257ef4a`/`095ea7b3`/`70a08231`), `swap_id`,
  the exact `newSwap` calldata broadcast in the live run, the `locks(bytes32)`
  decoder, and the **clean-address regression** (the `0x41`-prefix dirty-word bug
  from `spike/tron-rs-sign`, now unrepresentable).
- **2 live Nile integration tests** (`tests/live_nile.rs`, `#[ignore]`) drive the
  real **trait methods** end to end against the deployed contracts:
  - `claim_path_through_the_trait`: `preflight_gas` → `fund` (approve+newSwap) →
    `read_lock` (Some + finality) → `claim` (moves exactly `AMOUNT`) →
    `read_revealed_preimage` (**equals the Bitcoin-side `s`**).
  - `refund_path_through_the_trait`: `fund` → wait past `block.timestamp` →
    `refund` (funder net-zero) → `settlement_final`.

```
cargo test -p account-leg                                   # offline, 8/8
cargo test -p account-leg --test live_nile -- --ignored --nocapture   # live Nile
```

(The live tests read the gitignored throwaway key/state from `spike/usdt-tron`;
NOT in git, NOT derived from any real Pact seed. Each run mints its own USDT and
uses a fresh ephemeral receiver, so re-runs never collide.)

## Design notes carried from the spike

- **SDK choice** (owner decision: "RUST SDK vs. hand-rolled"): `anychain-tron`, a
  maintained **sync, transport-free** SDK, for the protobuf `raw_data` + address;
  `libsecp256k1` signs `SHA256(raw_data)` explicitly; sync `ureq` does
  ref-block / broadcast / reads. This matches Satchel's synchronous
  `ChainBackend`; the async-first `heliosphere` would drag tokio into a sync
  tick engine.
- **Finality = the solid block.** `read_lock` reports `Final` only when the lock
  is visible in solidified state (`/walletsolidity/...`); otherwise `Pending`.
- **Reads are hints.** `read_lock` re-derives the commitment id and re-checks
  every agreed term (amount, timelock, funder, receiver) before reporting a lock
  present, and fails closed on any mismatch (`spec/protocol.md` §10).
- **The revealed secret is actionable immediately.** `read_revealed_preimage`
  reads the `Claimed` event unconfirmed and re-verifies `sha256(s)==hashlock`;
  once we hold `s` we can claim our own leg even if the TRON claim later reorgs.
- **Gas is a fail-closed gate.** `preflight_gas` requires energy (or a
  conservative TRX fallback) to cover BOTH a claim and a refund, so the leg is
  never a funds-trap (`protocol-tron.md` §6).

## Not done here (P2, gated)

Engine wiring — registry/resolver for account coins, routing `Engine::backend`
and `tick_one_inner` through `SwapLeg` — is the hardened-code step and is out of
scope for this crate. The signing key is supplied by the caller (`with_key`);
the engine wires it from the wallet/seed (SLIP-44 195).
