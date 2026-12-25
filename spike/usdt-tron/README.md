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

## Live run on the Nile testnet (real TVM)

`test/nile.live.mjs` runs the same lifecycle on the **Nile testnet** — a real
TRON node, the real SHA-256 precompile, real `block.timestamp`, real
solidification — closing the one item the local EVM can't cover. It needs no
Docker and no local node (public endpoint), only free testnet TRX.

```
node test/nile.live.mjs     # 1st run: prints a funder address + the faucet link
#   fund that address at https://nileex.io/join/getJoinPage (~1000 TRX)
node test/nile.live.mjs     # 2nd run: deploys token+HTLC, approve->newSwap->
                            #          claim(s) with the Bitcoin vector, refund
```

The throwaway testnet key and the deployed addresses are written to
`.nile-key.json` / `.nile-state.json` (both gitignored); the key is **not**
derived from any real Pact seed.

**Status: PASSED on Nile (3/3 on-chain checks).** A real run deployed the token
and HTLC and confirmed: (1) the real TVM SHA-256 precompile returns the Bitcoin
vector `H` from `s`; (2) `claim(s)` moved 100 USDT to the receiver; (3) `refund`
succeeded after a real 60s `block.timestamp` timelock. Reference deployment on
Nile (hex): HTLC `4169af206426b27f9e4d0654a3066fee7c85cc6b2e`, mock USDT
`41d3c0af0514176a0dee4d1a5a59b9376ea3f00128`. So the mechanism holds on a real
TRON node, not only the local EVM stand-in.

## TRON wallet/wire primitives (P3/P4 building blocks)

`src/tron.mjs` + `test/tron.spec.mjs` prove, offline, the pieces the engine
needs to speak TRON — validated against **TronWeb** (the canonical library) and
against the deployed contract:

- a TRON account is secp256k1 (the same curve the Pact seed derives); the module
  derives a `T…` address from a key and it matches TronWeb exactly;
- base58check `T…` ⟷ the 20-byte on-chain identity round-trips and matches
  TronWeb's `address.toHex`/`fromHex`. That 20-byte value **is** the `address`
  the HTLC contract stores — one identity, two encodings;
- the off-chain `swapId` equals the contract's on-chain `swapId()`;
- `newSwap`/`claim`/`refund` calldata is built with the standard Ethereum ABI,
  which the TVM uses verbatim (what `triggerSmartContract` carries).

## Files

- `contracts/PactHtlcTrc20.sol` — the immutable singleton HTLC (the P1 audit
  target, in draft form; nonReentrant, transfers judged by the escrow's own
  balance, the claimed secret kept in `secrets[id]`).
- `contracts/MockUsdt.sol` — a 6-decimal USDT-like TRC-20 for the harness.
- `contracts/WeirdTokens.sol` — no-return and false-return TRC-20 variants that
  exercise the token-movement checks. `MockUsdt` itself returns `false` from a
  successful `transfer`, as the real USDT on TRON does.
- `src/tron.mjs` — TRON key→address, base58⟷hex20, swapId, calldata.
- `test/htlc.spec.mjs` — mechanism + lifecycle (12 assertions).
- `test/edge.spec.mjs` — token variants + input guards.
- `test/tron.spec.mjs` — TRON primitives vs TronWeb + the contract (12 assertions).

`npm test` runs all three suites.
