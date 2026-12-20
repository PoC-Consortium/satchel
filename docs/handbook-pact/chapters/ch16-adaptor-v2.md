# v2 Taproot/MuSig2 Adaptor Swaps

The v2 protocol (`pact-htlc-v2`) settles the same trade as v1 but commits to
each leg as a *Taproot* (P2TR) output instead of a hash-locked P2WSH script.
The cooperative redeem is a single 64-byte Schnorr signature produced by a
2-of-2 MuSig2 key-path spend — on chain it is indistinguishable from an
ordinary single-key payment. There is no preimage and no shared hash linking
the two legs; instead a MuSig2 *adaptor signature* under a common point `T`
binds them, and broadcasting one redeem reveals the scalar `t` that unlocks the
other. The refund path is a single-key CLTV tapleaf — no MuSig2, no interactive
nonce — so it is safe to run unattended.

Roles are unchanged from v1 (`adaptor_swap.rs`): Alice funds leg A (refund
`T1`), Bob funds leg B (refund `T2 < T1`), Alice holds the adaptor secret `t`.

Both chains MUST support Taproot. PoCX has Taproot active from genesis; Bitcoin
since block 709632. In registry terms a pair can run v2 only if both coins
declare the `taproot` capability (`protocols_for`, `ensure_adaptor_supported`).
Of the shipped coins that is `btcx`, `btc` and `ltc`; a pair that includes
`doge` or `pep` is v1-only, and forcing `pact-htlc-v2` on it is rejected at
offer time. v2 is never the default where v1 is possible: a maker opts in by
naming the protocol when posting.

The v2 `init` body carries the sender's coin fingerprints (`fp_a` / `fp_b`)
exactly like the v1 one, and the receiver aborts on a mismatch (see "Wire
Format (pact-proto)").

## Keys and secrets

v2 reuses the v1 paths but adds a refund-key branch and a new adaptor secret
(`PactSeed` in `keys.rs`, spec v2 §3). The paths below are the initiator's
counter-based ones; the participant's swap and refund keys are anchored to
the adaptor point `T` instead (`.../a'/b'/c'/d'`, see "The recovery contract"
below):

| Material | Path | v2 type & use |
|---|---|---|
| *Swap key* | `m/7228'/1'/coin(c)'/scope_hi'/scope_lo'/i'` | secp256k1, used as a **BIP340 x-only key and MuSig2 signer** (was ECDSA in v1) |
| *Refund key* | `m/7228'/3'/coin(c)'/scope_hi'/scope_lo'/i'` | secp256k1 x-only; sole signer of the single-key CLTV refund tapleaf — a **new, separate** branch |
| *Adaptor secret source* | `m/7228'/2'/scope_hi'/scope_lo'/i'` | feeds the adaptor tagged hash (was the v1 preimage source) |

`scope_hi` / `scope_lo` are the install's derive scope, exactly as in v1
(see "v1 HTLC Swaps"); scope `0` is the legacy marker and omits both levels.

The swap key is the *same private key* as v1, encoded x-only instead of
compressed (`swap_xonly_pubkey`). The refund key being a distinct branch (`3'`) is
deliberate: it keeps the refund tapleaf single-signature and independent of the
MuSig2 aggregate, so the unattended refund path never needs an interactive
ceremony.

The adaptor secret and the swap id are deterministic (`adaptor_secret`,
`adaptor_point`, `swap_id_v2` in `keys.rs`; spec v2 §3.1):

```text
k  = privkey at m/7228'/2'/scope_hi'/scope_lo'/i'           (32 bytes)
t  = TaggedHash("pact/adaptor/secret/v2", k)  mod n         (a valid secp256k1 scalar, ≠ 0)
T  = t·G                                                    (the adaptor point, shared in init)
swap_id = hex( TaggedHash("pact/swapid/v2", T)[0..8] )      (16 hex chars)
```

`t` is the v2 analog of v1's preimage `s`: Alice-only, seed-re-derivable, never
disclosed off-chain. The point `T` is public and is what binds the two redeem
signatures together.

## The Taproot output

Each leg is one P2TR output (`TaprootLeg`, `taproot.rs`; spec v2 §4). Its two spend
paths are:

- **Key path** = the 2-of-2 MuSig2 aggregate of both parties' swap keys — the
  cooperative redeem.
- **Script path** = a single tapleaf holding a single-key CLTV refund script.

The internal key `P` is the MuSig2 aggregate, with a **fixed key order
`[funder, counterparty]`** (`leg_a` / `leg_b`, `adaptor_swap.rs`). The single
refund tapleaf is (`TaprootLeg::refund_script`):

```text
<T> OP_CLTV OP_DROP <funder_refund_xonly> OP_CHECKSIG
```

encoded as a TapScript leaf (leaf version `0xc0`). The output key is `P`
tweaked by the leaf's merkle root (`TaprootLeg::spend_info`), and the address
is bech32m.

The leg assignments mirror v1 (`AdaptorSwapParams::leg_a` / `leg_b`):

| Leg | MuSig2 internal key order | refund tapleaf key | `T` |
|---|---|---|---|
| **A** (Alice funds) | `[alice_swap_a, bob_swap_a]` | `alice_refund_a` | `t1` |
| **B** (Bob funds) | `[bob_swap_b, alice_swap_b]` | `bob_refund_b` | `t2` |

> **Note** — Because the key path is a 2-of-2 MuSig2 spend, a successful v2
> redeem is on-chain indistinguishable from any other single-key Taproot
> payment. There is no hash, no script, and nothing linking leg A to leg B
> visible to a chain observer. Privacy is a side effect of the construction,
> not a bolt-on.

## Cooperative redeem (key path)

The happy-path redeem spends via the key path (`build_keypath_redeem`). It is a
version-2, 1-in / 1-out transaction with `nLockTime = 0` (no timelock on the
happy path) and a **non-replaceable sequence** — `0xFFFFFFFE`
(`Sequence::ENABLE_LOCKTIME_NO_RBF`). That is honest signalling: the redeem's
fee is sealed into the adaptor signature, so nothing can ever RBF it (a stuck
redeem is CPFP'd), and the non-signal keeps external wallets from even
offering a bump. It sweeps `value − fee` to the
claimer's **fresh wallet sweep address** — `alice_sweep_b` / `bob_sweep_a`,
exchanged in `init`/`accept`. The engine refuses to fund or broadcast a leg
unless both sweep addresses are present and its own payout address belongs to
a wallet on this machine. The witness is a **single 64-byte aggregate Schnorr
signature** (`SIGHASH_DEFAULT`), attached by `attach_keypath_signature`:

```text
witness = [ 64-byte aggregate Schnorr sig ]
```

Worst-case vsize: `KEYPATH_REDEEM_VSIZE = 111`.

> **Warning** — The cooperative key-path redeem is **NOT RBF-bumpable**: its
> fee is sealed into the pre-signed adaptor sighash and cannot be re-signed
> unilaterally — which is why it is also broadcast without the BIP125 signal.
> It commits at the live market rate at init and is dragged through by a CPFP
> child that spends the redeem's own
> sweep output if the market rises. See the chapter "Fees, Fee-Bumping &
> Auto-Refund".

> **Warning** — The redeem's sequence value is **protocol, not policy**: it
> sits inside the shared MuSig2 sighash, so both parties must build the
> byte-identical transaction (the unit test
> `keypath_redeem_sighash_and_taproot_tweak_plumbing` pins it as a protocol
> constant). Any change to a co-signed transaction template is therefore a
> breaking change between releases, and such changes are gated **up-front by
> wire epochs**: every offer, take, init and accept carries its protocol's
> wire-compatibility epoch (`wire`; absent parses as 1), and a mismatch is
> refused with an explicit "incompatible release (protocol wire version)"
> reason before any key material is exchanged. Offers from an incompatible release never
> reach the board view at all: they are dropped at board ingest and listing,
> not badged. The current epochs are **v1 = 2, v2 = 3**
> (`libswap::wire_epoch`); a future amendment bumps the epoch and gates the
> same way. (An epoch is *not* the family number in the wire-id string: the
> "v2"/"v3" Satchel shows next to "Standard (HTLC)"/"Private (Taproot)" are
> these epochs — see `spec/README.md` § Naming & versioning.) An in-flight
> v2 swap that already exchanged partial signatures can only be finished by
> a build that constructs the same transactions, so **settle or abort live
> v2 swaps before upgrading across an epoch change**.

## Refund (script path)

The refund spends via the script path (`build_refund_tx`, `taproot.rs`): a single-key
Schnorr signature over the CLTV tapleaf, with `nLockTime = T` (valid only once
MTP ≥ T). Unlike the redeem, the refund **keeps the RBF-signalling sequence**
(`0xFFFFFFFD`, `HTLC_SPEND_SEQUENCE`): it is single-signer, so the funder can
always rebuild it locally at a higher fee — and CLTV needs a non-final
sequence anyway. The witness reveals the leaf and its control block:

```text
witness = [ sig, refund_script, control_block ]
```

This path uses **no MuSig2 and no interactive nonce** — it is a plain BIP340
single-signature spend, signed deterministically from the refund key. That is what makes the refund **unattended-safe**: a
daemon recovering from a crash, with no live nonce state at all, can still
refund from the seed alone.

Worst-case vsize: `SCRIPTPATH_REFUND_VSIZE = 140`. As in v1,
the engine refuses any spend whose output would fall below the destination's
per-output-type dust threshold (`dust_threshold` — Core's `minimal_non_dust`:
294 sat P2WPKH, 330 P2TR/P2WSH, 546 legacy P2PKH; checked in `spend_skeleton`).

## The adaptor mechanism

The binding between the two legs is built before **Bob** commits any funds
(spec v2 §6 and §7, `adaptor_engine.rs`). In order:

1. After `accept`, Alice funds leg A. She may do so before any adaptor
   signature exists: leg A can only be claimed with `t`, which only she can
   reveal, and her single-key refund path is constructible from the start.
2. Bob **builds** his leg-B funding transaction without broadcasting it, so
   both funding outpoints are known.
3. The parties run a MuSig2 **adaptor** session over the **leg-B** redeem
   transaction under the point `T`, producing adaptor signature `σ_B`, and a
   second session over the **leg-A** redeem under the **same** `T`, producing
   `σ_A`.
4. **Both adaptor signatures are verified against `T`.** This is the `Signed`
   state in the lifecycle: reaching it guarantees that the cooperative
   redeems work and that Alice's broadcast will reveal `t`.
5. Bob broadcasts leg B only once he holds the verified `σ_A` **and** leg A
   is confirmed to his own depth `N_A` on chain. The engine never broadcasts
   leg B earlier, not even on the manual RPC path.
6. Alice (who knows `t`) **adapts** `σ_B` into a valid signature and
   broadcasts the leg-B redeem, once leg B is `N_B` deep. The completed
   on-chain 64-byte signature now encodes `t`.
7. Bob **extracts `t`** by subtracting his adaptor contribution from the
   broadcast signature, adapts `σ_A`, and claims leg A. As in v1 there is no
   clock cutoff on this claim: once `t` is public he keeps attempting it
   while leg A is unspent, and a deadline that is near or past is a reason to
   pay more, not to give up.

Funding outpoints used by a signing session are immutable. If a funding is
replaced on chain, the replacement can serve a unilateral refund, but it
never silently takes the place of the outpoint the adaptor signatures commit
to, and a consumed nonce session is never reopened.

The symmetry to v1 is exact: instead of a preimage `s` published in a witness,
the secret `t` is published *inside* the aggregate signature. Bob's daemon
recovers it from chain B the same way it would scan for a v1 preimage.

> **Note** — The funding transactions themselves are broadcast **without**
> the BIP125 signal (non-replaceable): each funding txid is committed into
> the pre-signed redeems, so nothing may ever RBF a v2 funding — replacing it
> would invalidate the exchanged adaptor signatures. A stuck funding is
> CPFP'd via its change output instead (v1 fundings and ordinary wallet sends
> keep signalling). See the chapter "Fees, Fee-Bumping & Auto-Refund".

## Per-side confirmation depth

Confirmation depth is **per-side-owned** in both protocols (spec §7.3): each side derives its own `N_A`/`N_B` from its
own per-coin config, clamped into the `[2, default_confirmations]` band (see
the chapters "Coins, Pairs & Capabilities" and "Network Support, Reorgs &
Safety").
Nobody adopts the counterparty's values.

What the handshake carries is **advisory**: the `n_a`/`n_b` fields of the
v1 and v2 `init` and `accept` bodies are display-only. Each side stores the
counterparty's depths (`their_n_a`/`their_n_b`) for exactly one purpose —
rendering a precise "waiting for them" confirmation counter (their lock at,
say, 3 of the 5 *they* require, instead of guessing with local defaults).
Safety gates — auto-redeem, completion, refund arming — consult only the
side's **own** values.

An advisory value outside the `[2, default]` band is **rejected fast** at the
handshake: it foretells a liveness stall (a counterparty that will wait far
longer, or far less, than the amended spec allows), so the handshake fails
with a clear reason instead of stranding a funded swap later. More generally,
deterministic handshake-processing failures (validation or parse errors) are
not retried: they fail fast, log the actual cause, drop the pending take, and
send a reasoned abort so *both* sides see why; the pending-take timeout
message carries the last processing error.

## Nonce safety

MuSig2 is catastrophically broken by nonce reuse — repeating a secret nonce
across two different messages leaks the private key. Pact makes reuse
structurally impossible (`spec v2 §3.2`):

- **Fresh from a CSPRNG.** Secret nonces are generated per BIP327 from the
  operating system's randomness, **never derived from the seed**. (The
  long-term keys and `t` are seed-derived; nonces are not.)
- **Write-ahead persisted.** A nonce is written to disk *before* it is used.
- **A monotonic state machine.** Each `(swap, leg)` nonce slot advances
  `none → committed → revealed → consumed` (the `nonce_sessions` store).
  Overwriting an already-used slot is **refused**, so the same nonce can never
  sign two messages.
- **Single-writer state.** Nonce session state belongs to one data
  directory and is not carried in rescue snapshots. Never clone a live data
  directory onto a second machine that signs concurrently.
- **Lost state falls back to refund.** If nonce state is lost (e.g. a crash
  before a session completes), the engine does **not** improvise a fresh nonce
  to finish the cooperative redeem — it lets the leg time out and takes the
  single-key timelock refund instead. Refund never needs a nonce, so this path
  is always available.

> **Warning** — The cardinal rule: a lost or ambiguous nonce state always
> resolves to the timelock refund, never to nonce reuse. Correctness is
> preserved at the cost of falling back from the cooperative path to the
> refund path.

## The recovery contract

The two roles reconstruct their long-term keys differently, mirroring how they
index them (spec v1 §4.2, inherited by v2 §3): **Alice** (initiator) always
reconstructs every long-term key and the adaptor secret `t` from the seed plus
her derive scope and local swap index `i` (spec v2 §9). **Bob** (participant)
has no counter to fall back on — his swap and refund keys are instead
*anchored* to the adaptor point `T`, so the seed plus `T` alone re-derives
them, with no session state needed either. Therefore:

- Either party can **always refund** via the single-key tapleaf using only the
  seed (plus, for Alice, her scope and index; for Bob, the anchor `T` he
  learned at `init`) — no live session state required.
- Alice can **always re-derive `t`** from seed, scope and index. The seed
  alone does not determine a nonzero scope: it comes from `machine.json`, the
  swap record or the relay snapshot.
- A machine rebuilt from the seed alone (no local record at all) still
  reconstructs both parties' long-term keys correctly once it has the anchor —
  which is what makes the encrypted relay-snapshot rescue (chapter "Seeds,
  Wallets & Merchants") possible: the snapshot supplies the anchor and any
  session-specific data (assembled adaptor signatures) that isn't derivable,
  and the seed supplies everything else.

The only thing that cannot be reconstructed from the seed is a *consumed*
MuSig2 nonce — and that is by design, because reusing one would be the unsafe
act. Losing nonce state costs you the cooperative path, not your funds.

## Taproot tweak parity

The MuSig2 key aggregation applies the BIP341 taproot tweak via
`KeyAggContext::with_taproot_tweak`, so the signing session produces a
signature that verifies under the **tweaked output key**, with the parity
handling that BIP340 x-only keys require. The engine's tests confirm a
key-path signature attached this way verifies under the output key
(`keypath_redeem_sighash_and_taproot_tweak_plumbing`, `taproot.rs`), proving the tweak plumbing the aggregate signature
plugs into is correct.

## vsize reference

| Constant | Value (vB) | Transaction |
|---|---|---|
| `KEYPATH_REDEEM_VSIZE` | 111 | cooperative key-path redeem |
| `SCRIPTPATH_REFUND_VSIZE` | 140 | single-key CLTV script-path refund |
| `CPFP_CHILD_VSIZE` | 150 | the CPFP redeem-bump child (see "Fees, Fee-Bumping & Auto-Refund") |

The key-path redeem is the smaller spend precisely because its witness is a
single signature with no script or control block to reveal.
