# v1 HTLC Swaps

The v1 protocol (`pact-htlc-v1`) settles a trade with two *hash-timelock
contracts* (HTLCs), one per chain. A single SHA256 preimage `s` unlocks both:
the initiator reveals `s` to claim her leg, which publishes `s` on chain so the
participant can claim his. Each leg also has a timeout branch that refunds the
funder after an absolute Unix-time deadline. This chapter walks the protocol
end to end — key derivation, the witness script, funding, redeem, refund, and
preimage extraction — reproducing the exact byte-level constructions from
`libswap`.

Roles are fixed (see the chapter "The Swap Lifecycle"): *Alice* is the
`Initiator`, holds the preimage, locks chain A, and refunds at `T1`; *Bob* is
the `Participant`, locks chain B, and refunds at `T2 < T1`. The maker funds
first.

## Key derivation

All key material derives from one BIP39 seed via BIP32, under the Pact
*purpose* `7228'` (`7228` is "PACT" on a phone keypad, `PURPOSE` in
`keys.rs`). Every level is hardened.

| Material | Path | Type & use |
|---|---|---|
| *Identity key* | `m/7228'/0'/0'` | BIP340 x-only; signs handshake envelopes. **Never** appears in an HTLC. |
| *Swap key, initiator (Alice)* | `m/7228'/1'/coin(c)'/scope_hi'/scope_lo'/i'` | compressed secp256k1, ECDSA; the redeem/refund key, indexed by her local counter `i` under this install's derive scope (below). |
| *Swap key, participant (Bob), anchored* | `m/7228'/1'/coin(c)'/a'/b'/c'/d'` | Same key type; `a,b,c,d` are the first four masked-31-bit words of `TaggedHash("pact/swap-key-anchor/v1", H)` (spec §4.2) — no counter, re-derivable from the seed plus `H` alone (which sits in both on-chain HTLC scripts). |
| *Preimage source* | `m/7228'/2'/scope_hi'/scope_lo'/i'` | feeds the preimage tagged hash (initiator only). |

One swap key per chain per swap either way: on the chain where a party locks
funds it is their refund key, on the chain where they claim it is their redeem
key.

`scope_hi` / `scope_lo` are the two halves of the install's **derive scope**
(`DeriveScope`, `keys.rs`): a random 62-bit value created once per install
and kept in `machine.json`, injected as two hardened 31-bit levels
(`scope_hi = (scope >> 31) & 0x7fffffff`, `scope_lo = scope & 0x7fffffff`)
into every counter-based derivation. Two machines running the same seed
therefore derive different preimages and swap keys at the same counter `i`.
Scope `0` is the reserved legacy marker: it omits both levels and reproduces
the shorter paths `m/7228'/1'/coin(c)'/i'` and `m/7228'/2'/i'` that records
written before scopes existed were derived on. The anchored participant paths
carry no scope.

> **Warning** — The mnemonic alone does not determine a nonzero scope. To
> re-derive an initiator's secrets after losing the data directory you need
> the scope as well: `machine.json`, the swap record, or the encrypted relay
> snapshot that carries the record's `derive_scope` (see "Seeds, Wallets &
> Merchants"). The relay snapshot is a convenience, not a guaranteed backup.

> **Note** — The two roles index their keys differently because they learn the
> swap's identity at different times. Alice's counter `i` is the *root* of the
> swap's identity — `H` (and through it `swap_id`) derives from the preimage at
> index `i`, so it cannot itself be derived from the swap. Bob learns the
> public anchor `H` from the `init` message before deriving any key, so his
> keys need no counter — and two machines sharing one seed can never issue Bob
> the same key for two different swaps, since the anchor is swap-specific. This
> is also what makes Bob's participant-side rescue possible after a data-loss
> restore (see "Seeds, Wallets & Merchants"): his keys re-derive from the seed
> plus the on-chain script alone, with no local state needed.

The `coin(c)` index identifies the **asset** (`keys.rs`). For BTC it is
network-independent; for PoCX (BTCX) it is **network-aware** — mainnet uses the
registered per-asset value, while testnet and regtest use the shared SLIP-44
testnet coin type `1'` (parity with Bitcoin Core and Phoenix). The network
params already separate the keys, so a bespoke per-asset testnet coin type only
breaks portability:

| Asset | `coin(c)` |
|---|---|
| BTC | `0` (all networks) |
| PoCX (BTCX) | `0x504F4358` (ASCII `"POCX"`) on mainnet · `1` on testnet/regtest |
| Any other coin | its pack's `bip32_coin_type` on every network (LTC `2`, DOGE `3`, PEP `3434`) |

The preimage and the swap identifier are deterministic (`PactSeed::preimage`
in `keys.rs`; `hash_preimage` and `swap_id` in `pact-proto`), so both can be
re-derived from the seed, the scope and the index:

```text
s        = TaggedHash("pact/htlc/preimage/v1",
                      privkey at m/7228'/2'/scope_hi'/scope_lo'/i')         (32 bytes)
H        = SHA256(s)                                                        (the hashlock)
swap_id  = hex( TaggedHash("pact/swapid/v1", H)[0..8] )                     (16 hex chars)
```

Only Alice can derive `s` (she owns the seed, the scope and the index `i`); Bob only ever
learns `H` until Alice reveals `s` on chain.

> **Note** — The swap key is ECDSA in v1. The *same* derivation path is reused
> in v2 as a BIP340 x-only MuSig2 signer — same private key, different public
> encoding. See the chapter "v2 Taproot/MuSig2 Adaptor Swaps".

## The HTLC witness script

Each leg is an output committing to this script (`htlc.rs`) — P2WSH on a
chain with SegWit v0, P2SH on a chain without (see "Chains without SegWit:
the P2SH wrap" below). The script is identical on both chains and under both
wraps, byte for byte; only the keys and the locktime `T` differ per leg.

```text
OP_IF
    OP_SIZE 32 OP_EQUALVERIFY
    OP_SHA256 <H> OP_EQUALVERIFY
    OP_DUP OP_HASH160 <hash160(redeem_pubkey)>
OP_ELSE
    <T> OP_CHECKLOCKTIMEVERIFY OP_DROP
    OP_DUP OP_HASH160 <hash160(refund_pubkey)>
OP_ENDIF
OP_EQUALVERIFY
OP_CHECKSIG
```

- The **`OP_IF` (hash) branch** is the redeem path: present a 32-byte item
  whose SHA256 equals `H`, plus a signature from `redeem_pubkey`. The
  `OP_SIZE 32 OP_EQUALVERIFY` guard forbids the empty-push trick that would
  otherwise let `OP_SHA256` run on a zero-length item.
- The **`OP_ELSE` (timeout) branch** is the refund path: after the absolute
  locktime `T` matures (enforced by `OP_CHECKLOCKTIMEVERIFY` against BIP113
  median-time-past; on a chain without BIP113, against the block's own
  timestamp — see "Chains without BIP113" below), a signature from
  `refund_pubkey` spends it.

On a SegWit chain the scriptPubKey is the standard P2WSH wrapper (`htlc.rs`):

```text
OP_0 <SHA256(witness_script)>
```

The sections that follow (funding, redeem, refund, preimage extraction)
describe that P2WSH form first; the P2SH differences are collected in one
place afterwards.

### Per-leg keys and locktimes

The two legs assign the redeem/refund roles in mirror image
(`SwapParams::htlc_a` / `htlc_b`, `swap.rs`):

| Leg | `redeem_pubkey` | `refund_pubkey` | `T` |
|---|---|---|---|
| Chain **A** (Alice funds) | `bob_redeem_a` | `alice_refund_a` | `t1` |
| Chain **B** (Bob funds) | `alice_redeem_b` | `bob_refund_b` | `t2` |

On leg A, Bob redeems (with `s`) and Alice refunds at `T1`. On leg B, Alice
redeems (with `s`) and Bob refunds at `T2`. Both legs share the same hashlock
`H`.

> **Warning** — The locktime `T` MUST be a **Unix timestamp ≥ 500000000**;
> block-height locktimes are rejected at construction (`MIN_TIME_LOCKTIME`,
> `Htlc::new`, `htlc.rs`). HTLCs are time-locked, not height-locked, so a deadline
> means the same wall-clock instant on both chains regardless of their block
> cadence.

> **Warning** — A party MUST reconstruct the counterparty's witness script
> locally from the agreed `SwapParams` and **byte-compare** it before funding.
> Never trust an address or script handed to you over the wire — derive it.

## Funding

Funding is a wallet send to the leg's exact-amount P2WSH address (spec
§6.1), from the coin's wallet: the node wallet for a Core-RPC coin, the
seed-derived nodeless wallet for an Electrum coin. The wallet performs coin
selection and change as for any payment, with two swap-specific rules: a
funding spends **confirmed coins only**, and the engine records a durable
send attempt before the wallet send and the txid right after it, so a retry
after a crash or a lost reply looks for the first payment in wallet history
and on chain and refuses to send a second one while the first outcome is
unknown (see "Fees, Fee-Bumping & Auto-Refund").
The funder then sends a `funded(txid, vout)` message, and the receiver
**verifies the output on chain** (correct script, correct amount, sufficient
confirmations) rather than trusting the message. The engine can also discover
funding by watching the chain directly if the message is withheld.

The funding vsize used for fee previews is `FUND_TX_VSIZE = 160`
(`swap.rs`) — a 1-input / 2-output segwit send is a sensible mid-point; a
real wallet selecting more inputs may differ.

## Redeem

The redeem transaction spends the HTLC via the hash branch
(`build_redeem_tx`, `swap.rs`). It is a version-2, 1-in / 1-out transaction with
`nLockTime = 0` and an RBF-signalling input sequence. The witness stack is:

```text
[ sig‖0x01, redeem_pubkey (33), s (32), 0x01, witness_script ]
```

| Item | Bytes | Purpose |
|---|---|---|
| `sig‖0x01` | DER + `SIGHASH_ALL` byte | BIP143 signature over the spend |
| `redeem_pubkey` | 33 | the compressed redeem key, hashed in the script |
| `s` | 32 | the preimage; SHA256 must equal `H` |
| `0x01` | 1 | the `OP_IF` selector — a non-empty item takes the hash branch |
| `witness_script` | var | the full script, revealed for P2WSH |

Key parameters (`signed_htlc_spend`, `build_redeem_tx`):

- `nSequence = 0xFFFFFFFD` (`HTLC_SPEND_SEQUENCE`) — signals RBF
  so the redeem fee can be bumped (see the chapter "Fees, Fee-Bumping &
  Auto-Refund").
- `nLockTime = 0` — the hash branch has no timelock.
- Signature is BIP143 `SIGHASH_ALL`.
- Worst-case vsize for fee math: `REDEEM_TX_VSIZE = 155`.

The spend sweeps `htlc_value − fee` to the claimer's destination; the engine
refuses to build a spend whose output would fall below the destination's real
dust threshold (`dust_threshold`, `swap.rs` — Core's `minimal_non_dust` per
output type: 294 sat P2WPKH, 330 P2TR/P2WSH, 546 legacy P2PKH; guarded in
`signed_htlc_spend`). Matching Core exactly rather than a flat 546 means a small leg
the network would relay is never stranded by a stricter-than-network guard.

## Refund

The refund transaction spends the HTLC via the timeout branch
(`build_refund_tx`, `swap.rs`). The witness stack uses an **empty** item to select the
`OP_ELSE` branch:

```text
[ sig‖0x01, refund_pubkey (33), <empty>, witness_script ]
```

| Item | Bytes | Purpose |
|---|---|---|
| `sig‖0x01` | DER + `SIGHASH_ALL` byte | signature from the refund key |
| `refund_pubkey` | 33 | the compressed refund key |
| `<empty>` | 0 | the `OP_ELSE` selector — an empty item is false, taking the timeout branch |
| `witness_script` | var | the full script |

Parameters:

- `nLockTime = T` — set to the leg's absolute locktime, so the transaction is
  only valid once the chain's median-time-past reaches `T`. Broadcasting
  earlier is rejected by the node (not fatal; the engine retries).
- `nSequence = 0xFFFFFFFD` — RBF-signalling, so the refund is also bumpable.
- Worst-case vsize: `REFUND_TX_VSIZE = 146`.

> **Note** — The v1 refund is **signed and persisted at funding time**
> (`rec.refund_tx_hex`). The instant a party funds a leg, the fully-signed
> refund transaction already exists on disk, ready to broadcast the moment its
> timelock matures — even if the daemon has been restarted since. v2 differs:
> it re-derives the refund from the seed on each call. See the chapter "Fees,
> Fee-Bumping & Auto-Refund".

## Preimage extraction

When Alice redeems leg B, her witness publishes `s` on chain B. Bob's daemon
recovers it by scanning the spend's witness for a 32-byte item whose SHA256
equals the known `H` (`extract_preimage`, `htlc.rs`):

```rust
for item in witness_items {
    if item.len() == 32 && SHA256(item) == hash_h {
        return Some(item);   // this is s
    }
}
```

The candidate is **verified against `H`**, never taken positionally on faith —
backend data is untrusted, and a malicious node cannot feed Bob a bogus
preimage that passes the SHA256 check. Once Bob has `s`, he redeems leg A with
it. He aims to confirm before `T1 − 1h`, but there is no clock cutoff: while
the leg-A output is unspent he keeps trying, even past `T1`, and the chain
decides a race against Alice's refund (see "Timelocks & Action Deadlines").

## Chains without SegWit: the P2SH wrap

Dogecoin and Pepecoin never activated SegWit. A leg on such a chain follows
everything above with the changes of spec §14.1. Which wrap a leg uses is not
negotiated: it follows from the coin's `segwit_v0` capability (`htlc_wrap`,
`registry.rs`), both parties derive it from the same coin definition (the
coin fingerprint guarantees they hold the same one), and the usual
reconstruct-and-compare step makes any disagreement fail before funds move.
In a mixed pair each leg uses its own chain's wrap — for BTC ↔ DOGE the BTC
leg is P2WSH and the DOGE leg is P2SH.

- **Output.** `OP_HASH160 <HASH160(script)> OP_EQUAL`; the address is
  base58check with the chain's P2SH version byte.
- **Spend.** The same items as the witness stacks above, in the same order,
  as pushes in the **scriptSig**; the witness is empty. Pushes are minimal:
  the refund selector is `OP_0`, the redeem selector `OP_1`.
- **Signature.** `SIGHASH_ALL` under the **legacy** signature hash with the
  HTLC script as scriptCode (not BIP143).
- **Funding.** An ordinary send from the coin's wallet — for `doge` and `pep`
  the nodeless BIP-44 P2PKH wallet, since those coins are Electrum-only.
- **Preimage extraction must not trust the scriptSig's shape.** No signature
  covers the scriptSig, so the claimer or anyone relaying the claim can
  re-encode it (a different truthy selector, extra items). The engine
  therefore tests every pushed 32-byte item against `H`, and failing a clean
  parse every 32-byte window of the scriptSig. An Electrum backend reads the
  items from the full spending transaction, because a P2SH spend has an
  empty witness.
- **Classification.** A spend counts as a redeem or a refund only if its
  scriptSig parses as pushes and its signature verifies against the funding
  output under the legacy sighash with the key of the branch taken. A P2SH
  spend never authenticates against the P2WSH output of the same script, nor
  the reverse.
- **Malleability.** Legacy transactions are malleable: a third party can
  change the txid of an unconfirmed funding or spend without invalidating it.
  The engine locates HTLC outputs and their spends by script and outpoint as
  found on chain, never by a txid remembered from broadcast alone. The
  harness proves it (`test_malleated_funding`, see "Testing & the Regtest
  Harness").
- **Sizes.** No witness discount: see the vsize reference below.

### Chains without BIP113

Without BIP113, consensus compares `nLockTime` with the timestamp of the
including block, which a miner may set up to two hours ahead of real time. A
refund with locktime `T` can then confirm up to two hours before `T`. A coin
declares this as `locktime_skew_secs` in its pack (7200 for `doge` and `pep`,
0 for the others), and the engine widens every timelock margin measured
against that chain by the skew — see "Timelocks & Action Deadlines".

### Dust and fee floors

A chain may define a flat dust floor above the per-script rule and a minimum
feerate far above Bitcoin's (`doge`, `pep`: 0.01 coin per output and 0.01
coin per kB). Leg-viability checks, spend construction (the minimum output of
a redeem or refund is the larger of the per-script dust threshold and the
chain's `dust_floor_sat`) and the fee ceilings all use the chain's own values
(spec §14.3).

## Message flow

The end-to-end handshake (spec §8) is:

1. `init` — Alice proposes the swap (amounts, `H`, `T1`/`T2`, her pubkeys,
   and her fingerprints of both coins, `fp_a` / `fp_b`). Bob aborts if either
   differs from his own definition of that coin.
2. `accept` — Bob agrees and supplies his pubkeys. Both sides can now
   reconstruct both HTLCs (`SwapParams`, `swap.rs`).
3. `funded(A)` — Alice funds chain A and announces it; Bob verifies on chain.
4. `funded(B)` — Bob funds chain B and announces it; Alice verifies on chain.
5. `redeemed` — Alice redeems leg B (revealing `s`); the courtesy message tells
   Bob, but his daemon would find it by chain-watching anyway.
6. Bob extracts `s` and redeems leg A. The swap is `Completed`.

From step 3 onward the daemon's scheduler drives the swap automatically: it
funds, redeems, and (if a deadline passes with a leg unspent) refunds on a
clock. See the chapters "The Swap Lifecycle" and "Timelocks & Action
Deadlines".

## vsize reference

| Constant | Value (vB) | Transaction |
|---|---|---|
| `FUND_TX_VSIZE` | 160 | funding (preview estimate) |
| `REDEEM_TX_VSIZE` | 155 | hash-branch redeem |
| `REFUND_TX_VSIZE` | 146 | timeout-branch refund |
| `FUND_TX_VSIZE_LEGACY` | 226 | funding on a chain without SegWit (preview estimate) |
| `REDEEM_TX_VSIZE_P2SH` | 327 | hash-branch redeem of a P2SH HTLC |
| `REFUND_TX_VSIZE_P2SH` | 294 | timeout-branch refund of a P2SH HTLC |

These worst-case vsizes turn a feerate into an absolute fee before the witness
exists (`spend_fee_sat` = feerate × vsize). There is no absolute fee floor:
the feerate is market-derived and never below the chain's relay minimum. The
constant `MIN_SPEND_FEE_SAT` still exists in `swap.rs`, but only as the
default of a retired policy field; no fee path reads it.
