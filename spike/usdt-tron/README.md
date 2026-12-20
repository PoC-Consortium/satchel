# USDT-TRON — Phase 0 spike (THROWAWAY)

This is the de-risking spike called for in
[`docs/design/usdt-tron.md`](../../docs/design/usdt-tron.md) §7/§8 (Phase 0).
**It is not production code and must not be merged into the engine.** Its only
job is to prove — before anyone commits to the contract audit (P1) or the engine
seam refactor (P2) — that the atomic-swap mechanism actually works across a
Bitcoin HTLC leg and a TVM contract leg.

## What it proves (and it passes)

Run on a local EVM (`ganache`), a faithful stand-in for TRON's TVM for the parts
that matter here: the **SHA-256 precompile at `0x02`**, contract storage, and
TRC-20 `transfer`/`transferFrom` call semantics.

1. **Hashlock equivalence — the critical fact.** The contract's `sha256Of(s)`
   equals the Bitcoin side's `H` **byte-for-byte**, using the *real* vector from
   [`spec/vectors/htlc_v1.json`](../../spec/vectors/htlc_v1.json)
   (`s = 38d731…0569`, `H = 78445f…5991`). So a hashlock minted by Satchel's
   existing Bitcoin HTLC is spendable on the TVM leg with the same secret.
2. **The preimage encoding trap is closed.** The preimage is typed `bytes32` and
   hashed with `sha256(abi.encodePacked(preimage))` — exactly 32 bytes, no ABI
   padding. A dynamic `bytes` preimage would be padded and would **not** match
   Bitcoin's `OP_SHA256`; that is the single most dangerous mistake on this leg.
3. **Full HTLC lifecycle:**
   - happy path (TRON as chain B: funder locks USDT, receiver reveals `s` and
     claims; the `Claimed` event republishes `s` for the counterparty);
   - wrong preimage reverts;
   - refund blocked before the timelock, allowed after;
   - a claimed/refunded entry is terminal (no double-settle);
   - a duplicate live swap (same commitment) is rejected (anchor uniqueness).

```
cd spike/usdt-tron
npm install
npm test        # -> ALL CHECKS PASSED (12 assertions)
```

(The `µWS ... not compatible` line from ganache is a harmless native-module
warning; it falls back to a JS implementation.)

## Local-EVM vs real TVM — parity caveats (for P1/P3)

The mechanism is chain-neutral, but a real TRON build differs in ways this spike
deliberately does not model:

- **No `PUSH0` on the TVM.** The spike compiles with `evmVersion: "istanbul"` to
  avoid `PUSH0`; a real TRON build must target a TVM-compatible version (the
  `tron-solc` fork / TronBox), not stock `shanghai`.
- **Energy + bandwidth, not gas.** Fees are paid in TRX and metered as
  energy/bandwidth; this spike runs with gasPrice 0. The TRX funds-trap and its
  gate (design §4) are a real-wallet concern, out of scope here.
- **Address format.** TRON uses `0x41 ‖ keccak256(pub)[12:]` base58check; the
  EVM harness uses `0x…` addresses. Derivation/encoding is a P3 item.
- **Finality.** The spike's "confirmed" is instamine; TRON finality is the
  solidified-block rule (~19 blocks, design §2.3).

## What is NOT yet proven — the remaining P0 step (blocker)

A live **claim/refund on the Nile testnet** against a real `java-tron` node and
the real SHA-256 precompile. That needs network access, a funded Nile account
(testnet TRX from the faucet), and a TRON key — see the owner decision noted in
the session. The offline proof above covers the mechanism; Nile covers the
real-node/energy integration.

## Files

- `contracts/PactHtlcTrc20.sol` — the immutable singleton HTLC (the P1 audit
  target, in draft form).
- `contracts/MockUsdt.sol` — a 6-decimal USDT-like TRC-20 for the harness.
- `test/htlc.spec.mjs` — compile (`solc`) + run (`ganache`/`ethers`) + assert.
