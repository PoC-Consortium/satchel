# spike/tron-rs-sign — the WRITE/SIGN half of a TRON AccountLeg (Rust, live)

**THROWAWAY SPIKE.** Phase 0 of `docs/design/usdt-tron.md`. Not production code,
not wired into the engine, not a workspace member. It closes the last open
question on the TRON leg: _can the Rust side **build, sign and broadcast** real
TRON smart-contract transactions?_ The read half was proven in
`spike/tron-rs-probe`; the mechanism was proven cross-leg in `spike/usdt-tron`
(local EVM + live Nile, via TronWeb). This proves the write half **in Rust**.

## Status: PASSED on Nile

One `cargo run` builds + signs + broadcasts the **full HTLC lifecycle**, each
step a `TriggerSmartContract` tx this process signed, each confirmed `SUCCESS`:

```
mint             ok   (give the funder Mock-USDT)
approve          ok   (let the HTLC pull the escrow)
newSwap(claim)   ok   (lock 100 USDT under H = SHA256(s))
claim            ok   (reveal s; 100 USDT -> receiver)      CLAIM path
newSwap(refund)  ok   (lock again, short timelock)
refund           ok   (after block.timestamp >= timelock, funder recovers)  REFUND path
PASSED: Rust built, signed and broadcast the full HTLC lifecycle on Nile (claim + refund).
```

- `claim` moved **exactly** `AMOUNT` to the fixed receiver (asserted via
  `balanceOf`), publishing the **Bitcoin-side preimage `s`** on-chain.
- `refund` returned the escrow to the funder **net-zero** over lock+refund.
- The Rust-computed selectors on the LIVE contract match the canonical pins:
  `newSwap=a46c7311`, `claim=9daba885`, `refund=3257ef4a` (see
  `spike/swapleg-proposal`).

## How it works (and what the real AccountLeg inherits)

SDK choice (owner decision 2026-12-21, "RUST SDK vs. hand-rolled"):

- **`anychain-tron`** — a maintained, **sync, transport-free** Rust SDK — builds
  the `Transaction.raw` protobuf, encodes calldata (`abi::contract_function_call`)
  and derives the TRON address. No tokio / reqwest / gRPC, which matches
  Satchel's **synchronous** `ChainBackend` (`pact/libswap/src/chain.rs`:
  `fn broadcast(&self,..) -> Result<Txid>`). The async alternative (`heliosphere`)
  is cleaner in the abstract but would drag a tokio runtime into a sync tick
  engine — a `block_on` footgun or a full async rewrite of the backend trait.
- **`libsecp256k1`** signs the digest explicitly: `sig = sign(SHA256(raw_data))`
  → 64-byte `r‖s` + 1-byte recovery id. Explicit signing is a virtue on a funds
  path (auditable, no magic), and it's the same secp256k1 lib `anychain-tron`
  itself uses.
- **sync `ureq` HTTP** fetches the TAPoS ref-block, broadcasts the signed bytes
  (`/wallet/broadcasthex`) and reads balances/receipts — the exact pattern
  proven in `spike/tron-rs-probe`.

The **txid is knowable a priori** (`= SHA256(raw_data)`), so after broadcast we
re-poll `gettransactioninfobyid` for that id and assert the node mined the
**exact bytes we signed**.

## Two parity bugs this spike caught (carry into the real adapter)

1. **Dirty `address` ABI word.** `anychain-tron`'s `From<&TronAddress> for Param`
   (via `to_token`) leaves the TRON `0x41` prefix byte inside the 32-byte word.
   Solidity's external-call decoder validates that `address` arguments have zero
   high bits and **reverts immediately** ("REVERT opcode executed", ~249 energy)
   on a dirty one. The fix (`param_addr`) strips the `0x41` and builds a clean
   20-byte `H160`. The real `AccountLeg` MUST own this encoding detail.
2. **Signing-digest timestamp race.** `anychain-tron` fills a zero `timestamp`
   with "now" at serialize time. If you hash a freshly-serialized raw and then
   let the signed tx re-serialize, the two differ and the signature is invalid.
   Fix: pin `timestamp` explicitly, then hash the tx's own unsigned `to_bytes()`
   (which is exactly the `raw_data` protobuf) so digest == embedded raw.

## Run it

Needs the funded throwaway Nile account + deployed contracts from
`spike/usdt-tron` (gitignored `.nile-key.json` / `.nile-state.json`; NOT in git,
NOT derived from any real Pact seed). From this directory:

```
cargo run
```

Each contract call burns a little Nile TRX for energy (the funder had ~818 TRX;
a full run spends well under 1 TRX). The run mints its own USDT and uses a fresh
ephemeral receiver each time, so re-runs never collide with a prior swap entry.
