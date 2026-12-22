# Pact Swap Protocol — TRON (TRC-20) leg binding

Status: **DRAFT (design/usdt-tron).** Companion to
[`protocol.md`](protocol.md) (v1). This document specifies how a swap *leg* on
**TRON**, settling a **TRC-20 token** (USDT,
`TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t`), is realized while the counter-leg stays a
Bitcoin-family **v1 HTLC** exactly as in `protocol.md`.

It is a **leg binding of v1**, not a new protocol family: a TRON leg carries the
same preimage/hashlock, the same `T1`/`T2` timelock rules, the same handshake,
and the same safety model. Only *how the leg locks funds* changes — a TVM smart
contract in place of a P2WSH/P2SH HTLC output. Everything not restated here is
inherited from `protocol.md` verbatim. RFC 2119 keywords apply.

> **v2 does not apply.** Protocol v2 (`protocol-v2.md`, Taproot/MuSig2 adaptor)
> requires Taproot on both legs; TRON has none. A pair involving a TRON leg MUST
> offer only the Standard (v1 / HTLC) protocol (`registry::protocols_for` must
> resolve such a pair to `Htlc` only).

---

## 1. What the TRON leg replaces

| v1 Bitcoin leg (`protocol.md`) | TRON leg (this document) |
|---|---|
| P2WSH/P2SH HTLC output, §5 | an entry in the canonical **`PactHtlcTrc20`** contract |
| fund = send exactly `amount` to the HTLC address | `approve` + `newSwap(...)` on the contract |
| redeem = spend via the hash branch, revealing `s` in the witness | `claim(..., s)`, revealing `s` in calldata + the `Claimed` event |
| refund = spend the timeout branch after `T` | `refund(...)` once `block.timestamp >= T` |
| preimage read from a spend's witness | preimage read from the `claim` transaction |

The locked asset is the TRC-20 token; **gas is paid separately in TRX** (§6).

## 2. The HTLC contract

A single **canonical, immutable** contract per network holds all per-swap
entries. It has no owner, admin, upgrade path, pause or fee. Its address is
pinned in the coin definition and is part of the coin fingerprint (§7); a client
MUST verify the deployed bytecode hash against the pinned value before trusting
a leg (the account-chain analogue of v1 §5's "reconstruct the script locally").

Interface (the reference implementation is `spike/usdt-tron/contracts`):

```
newSwap(bytes32 hashlock, address receiver, uint256 amount, uint64 timelock)
claim  (bytes32 hashlock, address funder, address receiver, uint256 amount,
        uint64 timelock, bytes32 preimage)
refund (bytes32 hashlock, address funder, address receiver, uint256 amount,
        uint64 timelock)
swapId (bytes32 hashlock, address funder, address receiver, uint256 amount,
        uint64 timelock) pure returns (bytes32)
```

- **Commitment id.** `id = keccak256(abi.encode(hashlock, funder, receiver,
  amount, timelock))`. Every swap parameter is bound in, so a replayed or
  mismatched hashlock can never collide with or hijack a live entry. A client
  MUST compute `id` locally and MUST reject a `newSwap` into an id that already
  holds a live entry (the TRON analogue of "swap anchors MUST be unique").
- **Hashlock.** `hashlock = SHA256(s)` where `s` is the **32-byte** preimage of
  `protocol.md` §4.3 — the *same* value as the Bitcoin leg's `H`. The contract
  MUST verify `sha256(abi.encodePacked(preimage)) == hashlock` with the SHA-256
  precompile over exactly the 32 preimage bytes. The preimage MUST be typed
  `bytes32`; a dynamic `bytes` preimage is ABI-padded and would NOT match
  Bitcoin's `OP_SHA256`. Using keccak256 instead of SHA-256 is forbidden.
- **Claim / refund authorization.** Anyone MAY submit `claim`/`refund`; funds go
  only to the fixed stored `receiver`/`funder`. Revealing `s` in `claim` is what
  the Bitcoin-side counterparty reads to unlock the other leg.
- **Settlement is terminal.** A claimed or refunded entry MUST NOT be claimed or
  refunded again.

## 3. Keys and identity

- A TRON account key is **secp256k1** — the same curve as the Pact seed
  (`protocol.md` §4).
- **One wallet account per seed.** A party uses a single TRON account for every
  swap: the chain's standard first address `m/44'/195'/0'/0/0` (SLIP-44 **195**,
  on every network). It funds every USDT leg the party locks and receives every
  claim. There is no per-swap TRON key: a fresh address per swap would have to
  be topped up with USDT and TRX before the swap and swept after it — two extra
  token transfers and an account activation each time. The account is seed-
  global, so every machine on the seed shares it.
- **Address.** `0x41 ‖ keccak256(uncompressed_pubkey[1:])[12:]`, base58check
  (`T…`). The 20-byte body is the identity the contract stores as `address`; the
  base58check form is display only. The two encodings are interconvertible
  (reference: `spike/usdt-tron/src/tron.mjs`).
- **Handshake carries the wallet account's pubkey.** On the Bitcoin leg each
  party contributes per-swap pubkeys that go into the script (`protocol.md`
  §4.2); on the TRON leg authorization is the preimage, and the contract stores
  account *addresses*. The `init`/`accept` bodies are unchanged: in the pubkey
  slot of a TRON leg a party puts the compressed pubkey of its wallet account,
  and the receiver derives the 20-byte address from it (above). Both parties'
  accounts on a leg MUST differ — a wallet cannot swap with itself.
- **Depth.** A TRON leg has no confirmation depth to negotiate; its `n` slot
  carries `1` and finality is the chain's rule (§4).
- **Amounts** are counted in the token's own base units (USDT: **6 decimals**),
  per the coin definition's `decimals` — never a hardcoded 1e8.

## 4. Timelocks, deadlines, finality

- Timelocks are **absolute Unix seconds**, compared on-chain against
  `block.timestamp` — the same wall-clock unit as the Bitcoin leg's CLTV. `T2 <
  T1` and all of `protocol.md` §7.1/§7.3/§7.4 apply unchanged.
- **Timestamp skew.** A Super Representative sets `block.timestamp` with bounded
  leeway, so `refund` can become callable slightly before real `T` — the same
  structure as a chain without BIP113 (`protocol.md` §14.2). The TRON leg
  therefore carries a `locktime_skew_secs` (see §7) and every §7.4 margin
  measured against a TRON timelock widens by it. Proposed value: **120 s** (to
  be confirmed against java-tron timestamp rules).
- **Finality / confirmation.** TRON is DPoS (~3 s blocks); a block is
  irreversible once **solidified** (2/3+1 SRs, ~19 blocks). The leg's
  confirmation gate is "the funding/claim transaction is in a **solidified
  block**", read via the confirmed-state API — not a raw Bitcoin-style N-deep
  count. After any reorg below solidity, a party MUST re-verify and re-apply all
  deadlines (`protocol.md` §10).

## 5. Procedures (TRON as leg X)

With roles and ordering exactly as `protocol.md` §9 (initiator funds first with
the longer timeout `T1`; participant funds second with `T2 < T1`):

1. **Fund (`newSwap`).** The funder `approve`s exactly `amount` to the contract,
   then calls `newSwap(hashlock, counterpartyAddr, amount, T)`. It MUST first
   pass the gas gate (§6). The funder communicates the `(contract, id)` pointer;
   the counterparty verifies on-chain (§8), never trusts the message.
2. **Verify.** The counterparty reconstructs `id` locally and checks the on-chain
   entry: token, `amount`, `receiver`, `timelock`, and solidified-block finality.
3. **Claim (`claim`).** The receiver submits `s`; the contract checks
   `SHA256(s)==hashlock` and pays `receiver`. `s` is now public.
4. **Extract + settle the other leg.** The counterparty reads `s` from the claim
   transaction (authoritative) — or from the `Claimed` event — and settles the
   Bitcoin leg per `protocol.md` §9.4.
5. **Refund (`refund`).** If unclaimed, the funder calls `refund` once
   `block.timestamp >= T` (accounting for skew). A refund MUST stay scheduled
   until the counterparty redeem is confirmed (`protocol.md` §9.5).

## 6. Gas (TRX) — a funding precondition

TRC-20 moves cost **energy + bandwidth**, paid in **TRX**, a *different asset*
from the escrowed token. Unlike the Bitcoin leg (fee out of the HTLC value), a
TRON leg's fee CANNOT come out of the token leg.

- A party MUST NOT `newSwap` (nor, as participant, accept a TRON leg) unless its
  TRON account holds enough TRX to pay for **both** the eventual `claim` and the
  `refund` at a conservative energy price, with a reserve. A leg that cannot pay
  for its own exit MUST NOT be entered (it would strand funds).
- The TRX requirement MUST be surfaced to the user as a prerequisite with the
  current balance. v1 funds energy by **burning TRX** (pay-as-you-go), not
  staking.

## 7. Coin definition and fingerprint

A TRON token is a **new pack kind** (`kind = "tron-trc20"`); the UTXO pack is
unchanged. The consensus-relevant facts differ from a UTXO chain's, so the
fingerprint uses a parallel preimage, carried in the same offer/`init` fields
(`give_fp`/`get_fp`, `fp_a`/`fp_b`):

```
pact-token-fingerprint-v1|tron|<network>|chainid=<id>|token=<contract>|
decimals=<n>|htlc=<contract>|finality=<rule>|hash=sha256
```

It binds the chain, the token contract, decimals, the **audited HTLC contract
address**, the finality rule and the hash algorithm. A receiver MUST compare it
and refuse on mismatch or absence (a token leg is never on the closed
`PRE_FINGERPRINT_COINS` exemption list). Local policy (gas price, servers,
display) is not part of it.

## 8. Verification rules (critical)

- Reconstruct `id` locally; never trust an id from a message.
- Verify the on-chain entry's token, amount, receiver and timelock against the
  agreed terms, and the HTLC **contract bytecode** against the pinned hash.
- Chain data (TronGrid / a node) is an untrusted hint, as in `protocol.md` §10:
  claim/refund conditions are enforced by TRON consensus, so a lying reader can
  delay but not steal. Independent reader diversity is weaker on TRON than on
  Bitcoin's Electrum ecosystem; a client SHOULD read through ≥2 independent
  endpoints where available and treat silence near a deadline as an emergency.
- Read `s` from whatever transaction claimed the entry (validated by
  `SHA256(s)==hashlock`), never by a remembered txid.

## 9. Out of scope / disclosed risks

- **v2 adaptor swaps** (N/A — no Taproot on TRON).
- **Issuer freeze.** USDT is centrally controllable; the issuer can in principle
  freeze a receiver or the contract balance — a censorship vector the UTXO legs
  do not have. This MUST be disclosed to users. It does not break atomicity
  (neither party can be made to lose funds to the other by a freeze), but it can
  strand a leg; treat it as a liveness/asset risk, not a safety-model change.
- **External audit** of `PactHtlcTrc20` is mandatory before mainnet
  (`docs/design/usdt-tron.md` §6).
