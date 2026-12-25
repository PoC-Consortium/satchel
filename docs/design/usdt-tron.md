# Design: USDT on TRON (TRC-20 Tether) as a settlement asset

Status: **DRAFT — design only, no production code.** Branch `design/usdt-tron`.
Author: design session, 2026-12-20.

> This document designs support for trading **USDT-TRON** (TRC-20 Tether,
> contract `TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t`) against a Bitcoin-family
> counter-leg, while keeping Satchel's end-to-end atomic-swap guarantee. It
> states decisions as decisions with their trade-off, and flags open questions
> for the owner. It proposes **no** engine changes yet — it argues for an
> approach and sizes it.
>
> **Bottom line up front:** this is a **2.0-scale initiative**, not a 1.x coin
> pack. TRON breaks the engine's two load-bearing assumptions at once (UTXO
> model and native-coin settlement), it introduces new trusted on-chain code (a
> smart contract holding user funds), and it weakens the ≥2-independent-views
> safety assumption. The atomic-swap mechanism itself maps cleanly; the cost is
> almost entirely in the engine seam, the contract audit, and the gas model.

---

## 0. What Satchel assumes today (the baseline)

Everything the engine knows about a coin is UTXO-shaped:

- **Coin packs** (`pact/coins/src/pack.rs`, `registry.rs`) describe a chain by
  `genesis_hash`, address prefixes / `bech32_hrp`, `header_format`
  (`bitcoin|pocx|auxpow`), `magic`, and three capability flags: `cltv`,
  `segwit_v0`, `taproot`. A `ChainDef` is "a Bitcoin-derived chain".
- **The pair resolver** (`libswap/src/registry.rs::protocols_for`) is literally
  `cltv&&cltv → HTLC`, `taproot&&taproot → Adaptor`. "Capability" means
  "Bitcoin Script feature".
- **The swap protocol** (`spec/protocol.md`) is HTLC on two Bitcoin-derived
  UTXO chains: a P2WSH/P2SH witness script, version-2 transactions, `OutPoint`
  funding, CLTV refunds, preimage revealed in a spend's witness.
- **The chain seam** is the `ChainBackend` trait (`libswap/src/chain.rs`), whose
  every method speaks `OutPoint`, `ScriptBuf`, `Txid`, `bitcoin::Transaction`:
  `get_txout`, `find_funding(spk)`, `find_spend_witness`, `scantxoutset`,
  `wallet_send`, `wallet_bumpfee`, … It has three implementations: `CoreRpcBackend`
  (own node), `ElectrumBackend` (nodeless default), `BdkWalletBackend` (nodeless
  wallet), composed by `MultiBackend` for the ≥2-view quorum (spec §10).
- **Wallet types** (#297) are *descriptor* choices derived from capabilities:
  Taproot→BIP-86, SegWit v0→BIP-84, neither→BIP-44. All three are UTXO wallets.
- **Keys** (`spec/protocol.md` §4, `libswap/src/keys.rs`) derive from one BIP39
  seed under purpose `m/7228'`; swap keys are **secp256k1** (good — TRON uses
  the same curve), but the *address encoding and transaction signing* are
  Bitcoin's.

TRON satisfies **none** of the UTXO facts and **one** of the useful primitives
(secp256k1 keys, and a SHA-256 precompile — see §1). The doc below works out
exactly where the seams must move.

---

## 1. Atomic-swap mechanism

### 1.1 The portable primitive

The one mechanism that is *not* UTXO-specific is the **SHA-256 hashlock**:
`H = SHA256(s)`, where the 32-byte secret `s` is revealed the moment the
secret-holder claims. v1 already carries `H` identically on both legs
(`spec/protocol.md` §1, §5). TRON's TVM exposes the **SHA-256 precompile at
address `0x02`** (identical to the EVM), so a TVM contract can compute
`sha256(preimage) == H` **byte-for-byte compatibly with Bitcoin's `OP_SHA256`**.

> **Decision — hashlock stays SHA-256, never keccak256.** The TRON HTLC contract
> MUST hash the preimage with the SHA-256 precompile so the same `H` locks both
> legs. Using keccak256 (the EVM/TVM-idiomatic hash) would break cross-chain
> linkage and silently make swaps unsafe. The Bitcoin side's 32-byte preimage
> guard (`OP_SIZE 32 OP_EQUALVERIFY`) is matched by typing the preimage as
> `bytes32` in the contract.

### 1.2 v1 only — and what that constrains

v2 (Private / Taproot adaptor-MuSig2, `spec/protocol-v2.md`) requires **Taproot
on both legs**; the resolver (`protocols_for`) already encodes this. TRON has no
Taproot, no Schnorr-in-consensus, no MuSig2 output. There is also no benefit in
forcing an adaptor construction onto a smart-contract chain: the contract *is*
the conditional-spend primitive.

> **Decision — USDT-TRON pairs expose only the Standard (v1 / HTLC) protocol.**
> Any pair involving USDT-TRON advertises exactly `Protocol::Htlc`; it is never
> offered as Private/Adaptor. For the owner's visibility: this means USDT-TRON
> swaps inherit v1's free-option and privacy characteristics (the two legs share
> the same `H` on-chain and are publicly linkable), and the v1 §7.4 deadline
> machinery — not v2's — governs them.

### 1.3 Full flow, both directions

Roles are unchanged from `spec/protocol.md`: **Alice** (initiator) generates
`s`/`H` and always receives the **longer** timeout (`T1`); **Bob** (participant)
funds second with the shorter timeout (`T2 < T1`). "Chain A" = the chain Alice
locks on; "chain B" = the chain Bob locks on. The secret is revealed on the
chain Alice *claims* (chain B), and the counterparty extracts it there.

**Case 1 — TRON is chain B (Bob locks USDT; Alice holds BTC-family, wants USDT):**

1. Handshake (`init`/`accept`): agree amounts, `H`, `T1`/`T2`, Alice's BTC
   refund pubkey + her **TRON receiver address**, Bob's BTC redeem pubkey + his
   **TRON funder address**.
2. Alice funds the BTC HTLC (P2WSH), refundable to her at `T1`.
3. Bob verifies the BTC HTLC on-chain (`N_A` confs), then calls the TRON HTLC
   contract `newSwap(H, aliceReceiver, amount, T2)` (after `approve`),
   refundable to Bob at `T2`.
4. Alice verifies the TRON entry (right `H`, token, amount, receiver, timelock,
   `N_tron` confs), then calls `claim(H, s)` on TRON. **This publishes `s`** in
   the transaction's calldata and in a `Claimed(H, s)` event; USDT goes to
   Alice's receiver.
5. Bob reads `s` from the TRON claim (event or calldata — authoritative, like
   extracting it from a Bitcoin witness), then redeems the BTC HTLC.
6. Refund paths: Alice refunds BTC at `T1` if she never reveals; Bob refunds
   USDT at `T2` if Alice never claims.

**Case 2 — TRON is chain A (Alice locks USDT; Alice holds USDT, wants BTC):**

1. Alice funds the TRON HTLC `newSwap(H, bobReceiver, amount, T1)`.
2. Bob verifies it, funds the BTC HTLC (refund to Bob at `T2`).
3. Alice claims the BTC HTLC, **revealing `s` in the BTC witness**.
4. Bob extracts `s` from the BTC spend and calls `claim(H, s)` on TRON → USDT to
   Bob.
5. Refunds: Alice refunds USDT at `T1`; Bob refunds BTC at `T2`.

**Why it is safe for each side:** identical argument to v1 §7.1/§10. The
secret-holder (Alice) holds the longer timeout, so even if she reveals at the
last valid instant before `T2`, Bob keeps a guaranteed window
`δ = T1 − T2 ≥ 4h` to act on the leg the reveal unlocks. Nobody funds first
without a timelocked refund. The contract (§2) enforces the TRON leg's
claim/refund conditions with no trusted party. The §7.4 reveal/fund deadlines
(adjusted for TRON's timestamp skew, §2.4) still prevent the reveal-too-late
race.

> **Open question (owner):** v1's free-option mitigations are "short timelocks +
> small fixed offers + maker-funds-first". TRON finality (~1 min) is far faster
> than Bitcoin's, so the *binding* timelock is always the Bitcoin leg's — the
> account chain does not shorten the window. Confirm we keep the v1 24h/12h
> defaults for USDT-TRON pairs rather than inventing tighter ones.

---

## 2. The HTLC contract

### 2.1 Canonical singleton vs per-swap deployment

> **Decision — one canonical, audited singleton contract with per-swap entries
> keyed by a swap commitment, deployed once per (network).** Not per-swap
> deployment.

Rationale:

- **Cost.** Deploying a TVM contract per swap costs substantial energy (contract
  creation) and adds a confirmation round-trip before funding. A singleton costs
  one `newSwap` call per swap (a storage write + a `transferFrom`).
- **Audit surface.** One immutable contract is audited once; its address becomes
  part of the coin fingerprint (§5), so both clients verify they are using the
  *same* audited code before any funds move — the account-chain analogue of v1's
  "reconstruct the script locally and compare" rule (`spec/protocol.md` §5).
- **Trust.** The contract has **no owner, no admin, no upgrade proxy, no pause,
  no fee switch.** It is deployed once and is immutable. A client verifies the
  on-chain bytecode hash against the pinned value.

### 2.2 Interface (illustrative, not final)

```solidity
// SPDX-License-Identifier: MIT
// Immutable: no owner, no upgradeability, no admin functions.
contract PactHtlcTrc20 {
    struct Lock {
        address token;      // TRC-20 token (USDT)
        address funder;     // refund recipient
        address receiver;   // claim recipient (fixed at newSwap)
        uint256 amount;     // token base units (USDT: 6 decimals)
        uint64  timelock;   // absolute unix seconds; refund allowed when >=
        bool    claimed;
        bool    refunded;
    }
    // keyed by the swap commitment (see 2.3), NOT by H alone
    mapping(bytes32 => Lock) public locks;

    event Funded(bytes32 indexed id, bytes32 hashlock, address token,
                 address funder, address receiver, uint256 amount, uint64 timelock);
    event Claimed(bytes32 indexed id, bytes32 preimage);
    event Refunded(bytes32 indexed id);

    function newSwap(bytes32 hashlock, address token, address receiver,
                     uint256 amount, uint64 timelock) external {
        bytes32 id = keccak256(abi.encode(hashlock, token, msg.sender,
                                          receiver, amount, timelock));
        require(locks[id].amount == 0, "exists");
        require(amount > 0 && timelock > block.timestamp, "bad params");
        // pull funds; caller must have approved exactly `amount`
        require(IERC20(token).transferFrom(msg.sender, address(this), amount), "xfer");
        locks[id] = Lock(token, msg.sender, receiver, amount, timelock, false, false);
        emit Funded(id, hashlock, token, msg.sender, receiver, amount, timelock);
    }

    function claim(bytes32 hashlock, address token, address funder,
                   address receiver, uint256 amount, uint64 timelock,
                   bytes32 preimage) external {
        bytes32 id = keccak256(abi.encode(hashlock, token, funder,
                                          receiver, amount, timelock));
        Lock storage l = locks[id];
        require(l.amount != 0 && !l.claimed && !l.refunded, "state");
        require(sha256(abi.encode(preimage)) == hashlock, "preimage"); // SHA-256!
        l.claimed = true;
        require(IERC20(l.token).transfer(l.receiver, l.amount), "xfer");
        emit Claimed(id, preimage);              // publishes s for the counterparty
    }

    function refund(bytes32 hashlock, address token, address funder,
                    address receiver, uint256 amount, uint64 timelock) external {
        bytes32 id = keccak256(abi.encode(hashlock, token, funder,
                                          receiver, amount, timelock));
        Lock storage l = locks[id];
        require(l.amount != 0 && !l.claimed && !l.refunded, "state");
        require(block.timestamp >= l.timelock, "early");
        l.refunded = true;
        require(IERC20(l.token).transfer(l.funder, l.amount), "xfer");
        emit Refunded(id);
    }
}
```

> **Superseded in two points (2026-12-24)** - see `usdt-tron-p2-wiring.md`,
> "Contract revision". (1) `require(token.transfer(...))` must not be used: the
> real USDT on TRON returns `false` from a successful `transfer`, so this
> sketch could lock funds and never pay them out. The contract judges a
> transfer by its own balance instead. (2) `claim` also stores the secret in
> contract state (`secrets[id]`), which is where the counterparty reads it;
> events are not served by plain nodes.


Design notes that are **decisions**:

- **`sha256(abi.encode(preimage))`** must hash exactly the 32 preimage bytes to
  equal Bitcoin's `H`. The exact preimage encoding to the precompile is a
  must-get-right detail for the spike (§7): it must be the bare 32 bytes, not an
  ABI-padded word. (Illustrative code above is a placeholder; the spike pins it
  against a real Bitcoin `H`.)
- **Anyone may call `claim`/`refund`; funds always go to the fixed stored party.**
  This removes griefing over *who* submits the transaction and lets a watchtower
  or the counterparty push a claim. It does not change who *reveals* `s` — the
  secret-holder is the only party who has `s` until she claims.
- **Keying by the full commitment, not by `H`.** A receiver/amount/timelock are
  bound into the entry id, so a replayed or mismatched `H` cannot collide with
  or hijack another live entry. Receivers MUST reject a reused commitment (the
  `require(exists == 0)` guard), mirroring `spec/protocol.md`'s "swap anchors
  MUST be unique" rule.
- **The preimage is public the instant the claim enters the mempool**, exactly
  like a Bitcoin redeem witness. The `Claimed` event is a convenience; the
  authoritative source is the transaction calldata, which the counterparty's
  backend reads directly.

### 2.3 Reorg / irreversibility

TRON is DPoS with 27 Super Representatives, ~3 s blocks. A block is **irreversible
("solid")** once 2/3+1 SRs have built on it — in practice ~19 blocks (~57 s). TRON
exposes this directly: the `solidBlock` / `getnowblock` vs `getconfirmedtransaction`
distinction means a client can read *confirmed* (solidified) state rather than
counting raw confirmations.

> **Decision — the TRON leg's confirmation gate is "the transaction is in a
> solidified block" (plus a small cushion), not a raw block count.** This is the
> correct finality primitive for DPoS and is simpler and safer than mimicking
> Bitcoin's N-deep rule. It is expressed in the coin definition as a finality
> rule (§5), and the engine's `N_tron` maps to it.

### 2.4 Timelock-unit mismatch and §7.4 margins

- Bitcoin v1 uses **absolute Unix-time** `nLockTime`/CLTV evaluated against BIP113
  median-time-past (`spec/protocol.md` §7.2). TRON's `block.timestamp` is **also
  Unix seconds** (TVM Solidity semantics) — so the two legs already share the
  wall-clock unit, *better* aligned than Bitcoin↔Bitcoin.
- The hazard is that the SR producing a block sets `block.timestamp` with some
  leeway, so `refund` can become callable slightly before the real wall-clock
  `T` — structurally identical to a **chain without BIP113** (`spec/protocol.md`
  §14.2). Satchel already models exactly this with `locktime_skew_secs`.

> **Decision — TRON reuses the existing `locktime_skew_secs` margin machinery.**
> The TRON leg carries a conservative skew (proposed starting value **120 s**,
> covering SR timestamp leeway plus solidification lag; to be confirmed against
> java-tron's `maxTimeErrorMs`/block-timestamp rules in the spike). The §7.4
> deadlines then widen for the TRON leg exactly as they do for Dogecoin/Pepecoin
> today — no new deadline code, only a new value flowing through the same path
> (`SwapPolicy::locktime_skew_secs`, `registry::swap_policy`). This is the single
> cleanest reuse in the whole design.

---

## 3. Wallet backend and the engine seam

This is the hard part and the main cost.

### 3.1 Why TRON does not fit behind `ChainBackend`

`ChainBackend` (`libswap/src/chain.rs`, ~30 methods) is not a generic "chain"
interface — it is a **UTXO** interface. Its vocabulary is `OutPoint`, `ScriptBuf`,
`Txid`, `bitcoin::Transaction`, `scantxoutset`, `find_spend_witness`,
`wallet_bumpfee` (RBF), CPFP packages, `get_txout` (the UTXO set). None of these
have an account-chain meaning:

| `ChainBackend` concept | TRON account-chain reality |
|---|---|
| `find_funding(spk)` — a UTXO paying a script | a contract *storage entry* keyed by a swap id |
| `get_txout` — live UTXO value/script | contract state read: `locks[id]` |
| `find_spend_witness` — preimage in a spend's witness | preimage in the `claim` *calldata* / event |
| `wallet_send` of exact `amount` to a P2WSH address | `approve` + `newSwap` contract call |
| RBF (`wallet_bumpfee`) / CPFP child | no mempool-replacement model; TRX energy, not feerate |
| sweep proceeds in the redeem tx | TRC-20 `transfer` is a separate call; gas is separate TRX |

Forcing TRON behind `ChainBackend` would mean smuggling a fake `OutPoint`
(e.g. `txid = swap id`) through dozens of methods and no-op-ing half the trait —
fragile, and it pollutes the battle-tested UTXO path (the exact kind of
multi-year-hardened code the memory index documents: funding-RBF resync,
settlement-pointer races, orphaned funding, etc.).

> **Decision — introduce a new, narrow engine seam: a `SwapLeg` abstraction
> that both the UTXO stack and a TRON account stack implement; do NOT extend
> `ChainBackend`.** `ChainBackend` becomes the implementation detail of the
> UTXO `SwapLeg`, unchanged. The TRON `SwapLeg` is a parallel implementation.

### 3.2 Shape of the `SwapLeg` seam (sketch)

The seam is defined by **what the v1 state machine actually asks of a leg**, not
by UTXO mechanics. From the machine's point of view a leg must:

- `fund(h, counterparty_receiver, amount, locktime) -> LegFundingRef` — lock the
  asset so it is claimable with `s` and refundable after `locktime`.
- `verify_funding(ref, expected{h, amount, receiver, locktime}) -> Confs/Final` —
  confirm the counterparty's lock exists with the agreed terms and meets the
  finality gate.
- `claim(ref, s) -> tx` — reveal `s`, take the funds.
- `watch_for_reveal(ref) -> Option<s>` — read `s` from the counterparty's claim.
- `refund(ref) -> tx` — after the timelock.
- `bump(tx)` / `is_settled(tx)` — liveness: on UTXO this is RBF/CPFP; on TRON it
  is "resend with higher energy price / fee limit", abstracted as "ensure this
  action lands".

The UTXO implementation wraps the current `MultiBackend` + HTLC construction
with no behaviour change. The TRON implementation maps each call to
TronGrid/node JSON calls and TRON transaction building.

> **This refactor — lifting the existing v1 flow onto `SwapLeg` without changing
> its behaviour — is the dominant engineering risk and the bulk of the effort
> (see §8).** It is also valuable beyond TRON: it is the seam any future
> non-UTXO or L2 asset would need.

### 3.2.1 Engine seam inventory (where UTXO is baked into shared paths)

A code survey pins the exact boundaries the seam must move. These are the
shared (non-backend-specific) places that assume UTXO/Bitcoin and that a TRON
leg cannot satisfy — i.e. the work items of P2:

1. **The `ChainBackend` trait surface itself** (`libswap/src/chain.rs:202`):
   `broadcast(&Transaction)->Txid` (`:220`), `get_txout(OutPoint, ScriptBuf)`
   (`:226`), `find_funding(ScriptBuf)` (`:234`), `find_spend_witness ->
   Vec<Vec<u8>>` (`:243`), `find_spend_tx -> bitcoin::Transaction` (`:260`),
   `tip_median_time` (MTP, `:329`). No outpoints, scriptPubKeys, witnesses or
   MTP exist on an account chain.
2. **The state-machine tick bodies** (`engine.rs::tick_one_inner`, the
   `match (role, state)` at `engine.rs:9219`). These directly build
   `OutPoint`/`Txid`, call `.script_pubkey()`, and — the linchpin — read the
   preimage out of a **spend witness** (`backend_b.find_spend_witness(...)` →
   `extract_preimage(...)`, `engine.rs:9446`). The reveal mechanism is where the
   account model diverges most: on TRON the preimage comes from the `claim`
   calldata/event, not a witness. The `State`/`Role` enums themselves
   (`swap.rs:174`: `Created, Accepted, FundedA, FundedB, RedeemedB, Completed,
   Refunded, Aborted`) are chain-neutral and are kept; only the transition
   *bodies* move behind `SwapLeg`.
3. **HTLC construction and spends** (`swap.rs`: `SwapParams`, `htlc_a`/`htlc_b`,
   `build_redeem_tx`/`build_refund_tx`, BIP143/legacy sighash, P2WSH/P2SH). Fully
   script-based; replaced by contract calls on the TRON leg.
4. **Wallet-type / capability model** (`engine.rs::wallet_kind_for` ~`:12905`
   mapping `Capabilities{cltv,segwit_v0,taproot}` → `DescriptorKind`
   BIP-86/84/44). No capability expresses "account/contract chain" — this is why
   §5 chooses a new pack *kind*, not a flag.
5. **Backend dispatch and config plumbing.** `Engine::backend` (`engine.rs:1116`)
   and `MultiBackend::new` (`chain.rs:2116`) only understand `http://` / `tcp://`
   / `ssl://`; a TRON HTTP/gRPC endpoint has no slot. Backends are keyed by
   `coin_id` with network fixed per daemon instance (`engine.rs:43`), and the URL
   string is composed in `satchel/src/compose.rs`. Each needs an account-chain
   variant. **The dispatch point to generalize is `Engine::backend`** — that is
   where a `coin.kind` check routes to the UTXO or TRON `SwapLeg`.

**Reusable, not blockers:** the driver/follow partition
(`engine.rs::drives`/`broadcast_swap_tx`, keyed on `DeriveScope`, chain-shape
independent); the `MultiBackend` quorum *philosophy* (N-of-M, conservative
clocks) carried into the TRON leg's reader; and secp256k1 BIP32 keypair
derivation in `keys.rs` (TRON shares the curve — only address encoding and the
HTLC-key *roles* are Bitcoin-specific).

### 3.3 TRON wallet: keys, addresses, data

- **Keys.** TRON uses **secp256k1** — the same curve the Pact seed already
  derives (`keys.rs`). A TRON account key derives from the seed at SLIP-44 coin
  type **195** (`m/44'/195'/0'/0/i` for the on-chain wallet; the swap account
  can derive under the Pact tree `m/7228'/…/coin(195)'/…`). **Address encoding
  differs:** `0x41 ‖ keccak256(uncompressed_pubkey[1:])[12:]`, base58check — a
  new encoder, not Bitcoin's bech32/base58.
- **The per-swap redeem/refund-pubkey model partly dissolves.** On the UTXO leg
  each party contributes a per-swap redeem/refund *pubkey* that goes into the
  script (`spec/protocol.md` §4.2). On TRON the contract stores *account
  addresses* (`receiver`, `funder`); authorization to claim is the preimage, not
  a signature in the spend. So the handshake for a TRON leg carries a **TRON
  address**, not a per-swap secp256k1 pubkey. Keys are still seed-derived and
  recoverable; this is a message-body difference, flagged for the protocol
  addendum (§5).
- **Balance / history / state reads.** `balanceOf` for USDT, `locks[id]` for the
  HTLC entry, `triggerConstantContract` for reads, event/log scans for the
  reveal, `getconfirmedtransaction` for finality.
- **Building/signing/broadcasting.** TRON transactions are protobuf, signed over
  a reference block hash + expiration; fundamentally different from
  `bitcoin::Transaction`. New construction/signing code (candidate crate:
  a `chain-tron` sibling to `chain-electrum`/`chain-wallet`).

### 3.4 Nodeless-by-default story

The Electrum default gives Satchel a *nodeless* wallet plus a ≥2-independent-view
quorum from unrelated operators (`spec/protocol.md` §10, `MultiBackend`). TRON's
analogue is weaker:

- **Default: TronGrid** (the TRON Foundation's hosted HTTP API) — the pragmatic
  nodeless default, analogous to shipping public Electrum servers.
- **Optional: a self-hosted `java-tron` full node** (HTTP/gRPC) for users who
  want their own view, analogous to the Core-RPC primary.

> **Open question (owner) — the independent-views safety assumption is harder on
> TRON.** Spec §10 wants ≥2 *independent* backends on mainnet so one lying/
> withholding server cannot blind us. Public, independent TRON data providers are
> fewer and more correlated (TronGrid dominates; others often proxy it). We can
> require a second provider (e.g. a second public gateway or the user's own
> java-tron) and reuse `MultiBackend`'s quorum *idea* in the TRON `SwapLeg`, but
> the owner should accept that the independence guarantee is softer here than for
> Bitcoin/Electrum. Mitigation: a claim/refund is enforced by **contract
> consensus**, not by trusting a reader, so a lying reader can delay but not
> steal — the §10 argument still holds in substance; only the *liveness* edge
> (learning `s` before the deadline) is more exposed.

---

## 4. Fee / gas model

This is where account-chain + token semantics bite hardest, and where a naive
design creates a **funds trap**.

- TRC-20 moves (`approve`, `transferFrom`, `transfer` inside claim/refund) cost
  **energy + bandwidth**, paid in **TRX** — a *different asset* from the traded
  USDT. On Bitcoin the fee comes out of the HTLC value (`spec/protocol.md` §6.4);
  **on TRON you cannot take the fee out of the USDT leg** without a relayer
  design, which this document deliberately avoids (extra trusted component).
- **Both parties need TRX** to move USDT: the funder for `approve`+`newSwap`, the
  claimer for `claim`, and — critically — whoever must `refund`.

> **The trap, stated plainly:** a party who funds USDT into the contract but
> cannot afford the **energy to claim or to refund** has stranded funds. Unlike a
> Bitcoin swap, "a positive output" is not enough; you also need separate TRX to
> move it.

> **Decisions:**
> - **Energy by burning TRX (pay-as-you-go), not staking**, for v1. Staking
>   TRX-for-energy is cheaper at volume but adds a stake/unstake lifecycle and a
>   3-day unfreeze; burning is predictable and stateless. (Revisit for heavy
>   users later.)
> - **A hard TRX funds-gate before entering a USDT-TRON swap.** The engine refuses
>   to fund (or, as participant, to accept) unless the Pact-managed TRON account
>   holds enough TRX to cover **both** the claim and the refund at a conservative
>   energy price, with a reserve multiplier. This is the account-chain analogue of
>   the existing fee-reserve admission check and the MIN_LEG gate. A swap that
>   cannot pay for its own exit is never started.
> - **Surface TRX as a first-class prerequisite in the UI.** The coin-setup and
>   pre-swap screens show "USDT-TRON needs ~X TRX for network fees" with the
>   current balance, exactly as a hardware wallet shows "you need ETH for gas".
>   Hidden gas is the #1 user-trap in account-chain wallets.

> **Open question (owner):** who tops up TRX, and how? Options: (a) the user
> funds TRX manually (simplest, most honest); (b) Satchel offers to buy a little
> TRX — rejected, that's a custodial/▲on-ramp can of worms; (c) a sponsored-energy
> relayer — rejected for v1 (trusted component). Recommend (a) with a clear
> prerequisite UI.

---

## 5. Coin-pack fit and fingerprint

### 5.1 ChainDef does not describe a token

A `ChainDef`'s consensus facts (`genesis_hash`, `bech32_hrp`, address prefixes,
`header_format`, `magic`, `cltv/segwit_v0/taproot`) describe a Bitcoin-derived
chain. **None** apply to a TRC-20 token. The capability resolver
(`protocols_for`) keys off `cltv`/`taproot`, which are Script features TRON lacks.

> **Decision — a new pack *kind*, not a new flag on the existing ChainDef.**
> Introduce a tagged pack kind, e.g. `kind = "utxo"` (today's packs, default) vs
> `kind = "tron-trc20"`. The UTXO kind is byte-for-byte unchanged. The token kind
> carries token-shaped fields and resolves to `Protocol::Htlc` only. The pair
> resolver gains a rule: a `tron-trc20` leg supports the hashlock-HTLC protocol
> (the account-chain equivalent of `cltv`), never Adaptor.

### 5.2 Token pack fields (consensus-relevant)

```toml
pack_version = 1
kind = "tron-trc20"
coin_id = "usdt-tron"
display_name = "Tether USD (TRON)"
symbol = "USDT"
decimals = 6                      # NOT 8 — see 5.4
bip32_coin_type = 195             # SLIP-44 TRX

[mainnet]
default_confirmations = 1         # "1 solidified block" via the finality rule
locktime_skew_secs = 120          # SR timestamp leeway + solidification (to confirm)
consensus = {
  chain_id       = "<TRON mainnet genesis/chain id>",
  token_contract = "TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t",
  htlc_contract  = "<deployed PactHtlcTrc20 address>",
  finality_rule  = "solid-block",
  hash_algo      = "sha256",
}
connection = { trongrid = ["https://api.trongrid.io"] }

[testnet]  # Nile
consensus = { chain_id = "<Nile>", token_contract = "<Nile USDT>", htlc_contract = "<Nile>", ... }
```

### 5.3 Fingerprint for a token

The v1 fingerprint (`ChainDef::fingerprint`, `spec/protocol.md` §15) digests
*exactly what both sides must agree on*. For a token leg that set is **different**:

> **Decision — a token-fingerprint scheme (a new, parallel preimage), carried in
> the same offer/`init` fields (`give_fp`/`get_fp`, `fp_a`/`fp_b`).** Proposed
> preimage:
>
> ```
> pact-token-fingerprint-v1|tron|<network>|chainid=<id>|token=<contract>|
> decimals=<n>|htlc=<contract>|finality=<rule>|hash=sha256
> ```
>
> It binds the chain, the **token contract**, decimals, the **audited HTLC
> contract address**, the finality rule and the hash algorithm — the consensus-
> relevant facts for a token. Two clients using a different HTLC contract or a
> different token contract refuse each other before any funds move, exactly as
> the UTXO fingerprint does. The HTLC contract address being *in* the fingerprint
> is the account-chain replacement for v1's "reconstruct the script and compare"
> rule.

USDT-TRON is **not** in `PRE_FINGERPRINT_COINS` and never will be — the exemption
list is closed; a token leg MUST always carry a fingerprint.

### 5.4 Amount grammar — a concrete fix needed

`pact_coins::params::parse_coin_amount` hardcodes `* 100_000_000` (8 decimals).
**USDT has 6 decimals.** The shared amount grammar must honour each coin's
`decimals` field (already on `ChainDef`) instead of assuming 1e8. This is a small
but real change touching CLIs and daemon APIs, and it is a correctness
prerequisite — a mis-scaled amount is a silent loss. (The fingerprint already
covers `decimals`, so a mismatch between peers is caught; the *local* grammar is
what needs the fix.)

### 5.5 How it appears

- **`listcoins` / pairs:** `usdt-tron` appears like any coin, labelled with its
  symbol; pairs with it show only the Standard protocol. It would ship behind the
  **Show all coins** expert switch initially (not in Satchel's default
  `["btcx","btc","ltc"]` list), per `docs/wiki/Adding-Coins-and-Brands.md`.
- **Offers / handshake:** the `asset` is `usdt-tron`; the body carries a TRON
  address where a UTXO leg carries a per-swap pubkey (§3.3), plus the token
  fingerprint.
- **Unofficial-pack path:** because the pack kind is new, a user cannot simply
  "drop a folder" to add a *token* coin the way they can a UTXO coin — the engine
  needs the `tron-trc20` support compiled in. The pack-folder extensibility story
  (`Adding-Coins-and-Brands.md`) explicitly says account/smart-contract chains
  "need engine support first"; this is exactly that case.

---

## 6. Security

- **Trustlessness.** The only new trusted on-chain component is the HTLC
  contract. It is immutable, owner-less, upgrade-less, and its address is pinned
  in the fingerprint and verified on-chain (bytecode hash) before funding — the
  account-chain analogue of local script reconstruction. Readers (TronGrid/nodes)
  remain *untrusted*: they can delay but not steal, because claim/refund
  conditions are enforced by TRON consensus (spec §10 argument preserved).
- **Preimage / hash.** Must be SHA-256 (§1.1); the 32-byte guard is enforced by
  `bytes32`. The preimage becomes public on claim — identical exposure to a
  Bitcoin redeem. TRON transactions are account-based and signed by the sender;
  there is **no Bitcoin-style txid malleability** of the claim, but the design
  must still locate the lock by its commitment id and read the preimage from
  *whatever* transaction claimed it (a third party may submit the claim — §2.2),
  never by a remembered txid.
- **Gas-griefing.** `claim`/`refund` are straight-line (one storage write + one
  `transfer`), bounded gas; a griefer cannot inflate a counterparty's cost. The
  "anyone can call, funds go to the fixed party" design removes front-running
  value (a front-runner only pays gas to deliver funds to the rightful party).
  The real residual risk is **self-griefing via the gas trap** (§4), handled by
  the funds-gate.
- **Dust / min-leg.** USDT's min-leg is a *value* floor, not a dust-script rule:
  the USDT amount must dwarf the worst-case TRX gas to claim, so claiming is
  always economical. Define a `MIN_LEG_USDT` (e.g. a few USDT) analogous to
  `MIN_LEG_VALUE_SAT`.
- **Token quirks.** USDT on TRON is a standard TRC-20 with no fee-on-transfer and
  no pause that affects transfers in normal operation, but the design must not
  assume `transfer` returns `bool` cleanly for *all* tokens (USDT does); the
  contract checks the return and the token contract is pinned, so this is scoped
  to USDT only. **Decision — one token (USDT) only for v1; no generic TRC-20.**
- **External audit — a new risk class.** Satchel waived an external audit for the
  swap *crypto* (atomicity-only trust model, memory: swap-audit-findings). **That
  posture does not transfer to a Solidity/TVM contract that custodies user
  funds.** A contract bug = direct, irreversible theft. An external audit of the
  contract (and of the TRON tx construction/signing and the SHA-256 equivalence)
  is **mandatory** before mainnet. The audit scope is small (one short contract),
  which is the one piece of good news here.

---

## 7. Test strategy

- **Today:** the e2e harness runs real regtest UTXO nodes
  (`pact/harness/`, model scenario `dogefam.py` per
  `Adding-Coins-and-Brands.md`): a swap with the coin as maker leg, as taker leg,
  a refund, and a funding-under-changed-txid case.
- **TRON equivalent — decision: a local `java-tron` private net** (Docker
  `tron-quickstart` / FullNode in private-net mode), **plus** Nile testnet for a
  pre-mainnet soak. Nile alone is non-deterministic and shared; the private net
  gives repeatable CI.
- **Cross-chain e2e:** stand up `java-tron` private net + `bitcoind` regtest,
  deploy `PactHtlcTrc20`, and script the dogefam-style matrix **both directions**
  (USDT-TRON as chain A and as chain B), a **refund** on each leg, and a
  **finality/solid-block** case.
- **The time-control gap (flag).** The UTXO harness drives time with
  `setmocktime` on both nodes to make MTP-based refund tests deterministic
  (`spec/protocol.md` §7.5). **TRON has no `setmocktime` equivalent** — timelocks
  are real wall-clock against `block.timestamp`. Options: (a) short real
  timelocks (seconds) in tests with real waits; (b) a java-tron build/config with
  a tunable block timestamp. This is a genuine harness gap and a line item in the
  plan.
- **Spike (allowed throwaway).** Before any of the above: a standalone spike
  proving (1) a TVM `sha256(preimage) == H` accepts a preimage generated by the
  Bitcoin side for a real `H`, and (2) a full claim+refund on Nile. **Marked as a
  throwaway spike, kept out of the engine.**

---

## 8. Phased implementation plan, effort, and the 1.x-vs-2.0 call

> **Call: this is a 2.0-scale initiative.** It is not addable as a 1.x coin pack.
> It requires a new engine seam, a new wallet/transport stack, a new pack kind and
> fingerprint scheme, an audited smart contract (new trusted code), a new gas
> model, and new test infrastructure. Each is individually a release's worth of
> care; together they are a major version.

| Phase | Work | Rough effort |
|---|---|---|
| **P0 Spike** (throwaway) | SHA-256 preimage equivalence BTC↔TVM; claim/refund on Nile; pin the preimage encoding | ~1–2 wk |
| **P1 Contract** | Write `PactHtlcTrc20`; unit tests; **external audit**; deploy mainnet + Nile; pin addresses | ~3–5 wk + audit calendar time/$ |
| **P2 Engine seam** | Introduce `SwapLeg`; lift the existing v1 UTXO flow onto it with **zero behaviour change**; full regression | ~6–10 wk (dominant risk) |
| **P3 TRON backend + wallet** | `chain-tron` crate: key/address derivation, tx build/sign, TronGrid/node reads, event/preimage scan, finality; the TRON `SwapLeg`; the TRX funds-gate | ~6–8 wk |
| **P4 Pack kind + fingerprint + wire** | `kind="tron-trc20"` pack, token fingerprint, resolver rule, offer/handshake addendum, decimals-aware amount grammar, UI (TRX prereq, Show-all-coins) | ~3–4 wk |
| **P5 Harness + e2e** | java-tron private net in CI; both-direction + refund + finality scenarios; time-control workaround | ~3–4 wk |
| **P6 Mainnet trial** | Tiny real USDT↔BTC swaps, both directions, before announce | ~1 wk + soak |

Total order-of-magnitude: **several engineer-months plus external audit
calendar time and cost.** P2 and P3 dominate and partly serialize (P3 needs P2's
seam). A protocol addendum (`spec/protocol-tron.md`, or a §16 in `protocol.md`)
must be written alongside P4 so a third party can implement an interoperable
client — the project's standing bar for the wire protocol.

---

## Summary — three biggest risks and the one decision for the owner

**Three biggest risks:**

1. **The engine-seam refactor (P2).** `ChainBackend` is UTXO-shaped and the v1
   flow is multi-year-hardened against funding-RBF races, settlement-pointer
   races, orphaned fundings and more. Lifting it onto a `SwapLeg` abstraction so a
   non-UTXO leg can sit beside it — *without destabilizing that hardened path* —
   is the dominant risk and the bulk of the effort.
2. **New trusted on-chain code holding funds.** The HTLC contract is a risk class
   Satchel has never shipped. The "atomicity-only, external audit waived" posture
   does not transfer: a contract bug is direct, irreversible theft. The audit is
   mandatory and on the critical path.
3. **The TRX gas trap + weaker data independence.** Gas is a *separate asset* from
   the traded USDT, so a swap that cannot pay for its own claim/refund strands
   funds; the funds-gate must design this out. Simultaneously, TRON's data/
   finality layer offers fewer truly independent public views than Bitcoin's
   Electrum ecosystem, softening the spec §10 ≥2-views assumption (mitigated, not
   eliminated, by contract-enforced claim/refund).

**The one decision the owner most needs to make:**

> **Do we commit to a general account-chain leg seam (`SwapLeg`) + an audited
> on-chain HTLC contract — i.e. open Satchel to non-UTXO assets as a 2.0 line of
> work — or do we keep Satchel strictly UTXO-only and meet the "stablecoin
> settlement" demand another way?**
>
> Everything else in this document follows from that answer. The atomic-swap
> mechanism maps cleanly and safely; the question is purely whether the
> architectural generalization and the new trusted-contract risk are worth USDT
> settlement to the project.

---

## Extensibility model (decided 2026-12-20)

The seam is built **family-generic**, not TRON-specific, with adapters
**compiled-in** and designed to accommodate **TRON + the EVM family** from the
start. The reusable unit is the chain *family*, not the individual coin.

### The layering

```
engine (state machine)  ↔  SwapLeg  ↔  AccountSwapLeg<A>  ↔  AccountLeg (A)  ↔  chain
         (UTXO leg also implements SwapLeg directly)         EVM | TVM/TRON | …
```

- `SwapLeg` is what the state machine drives (UTXO and account legs both satisfy
  it). The UTXO leg implements it directly over the existing `ChainBackend`.
- `AccountLeg` is the **interop layer**: one small compiled-in adapter per chain
  *family* (its RPC, tx format, signing, address encoding, gas model).
  `AccountSwapLeg<A>` adapts any `AccountLeg` to `SwapLeg`, so the engine is
  family-agnostic.
- EVM and TVM/TRON families **share** the audited HTLC contract *source* and its
  ABI (calldata, `swapId`, event decode); they differ only in the per-family
  transport/signing/address/gas, which is exactly what each adapter provides.

### What it takes to add a coin (the tiers)

| Adding… | Needs | On the fly? |
|---|---|---|
| a **token on a supported chain** (USDC on TRON) | a pack (config) | ✅ yes |
| a **chain in a supported family** (Base, Polygon, BSC, Arbitrum — EVM) | a pack **+** deploy the already-audited HTLC contract there once and pin its address | ⚠️ one-time per-chain deploy, then config |
| a **new family** (Solana, NEAR, Cosmos…) | one new `AccountLeg` adapter in code; then its tokens/chains become the rows above | ❌ reviewed code PR |

So "add a coin on the fly" is **true for tokens and for new EVM chains** (the
~90% case) via packs; a brand-new family is a small, rare, reviewable code PR.

### Why adapters are compiled-in, not dynamically loaded

Packs are safe to load untrusted because they are **data** verified by a
fingerprint. An `AccountLeg` adapter is **code that signs and moves funds**; a
maliciously loaded adapter is direct theft, and no fingerprint can neuter it.
So adapters stay compiled-in (small, reviewed Rust modules). A sandboxed WASM
plugin model with **no key access** could be a later enhancement if third-party
families ever need to ship without a PR, but it is out of scope now.

### Pack schema implication

The account pack carries a `family` discriminator plus per-family params (chain
id, token contract, HTLC contract address, decimals, finality rule, gas params),
so tier-1/2 additions are config. The token fingerprint (§5.3) binds exactly the
consensus-relevant subset.

---

## Strategic recommendation (2026-12-20)

> This section is a recommendation with its reasoning and its honest costs, so
> the branch carries the *why*, not only the *how*. The owner has indicated the
> intent to pursue it; this records the case and the guard-rails.

**Recommendation: go Route A — commit to the account-chain seam — but commit to
the *seam*, staged and gated, not to TRON as a hardwire.**

### Why UTXO-only has a ceiling

Be honest about what UTXO-only Satchel is: a trustless DEX for a basket of
Bitcoin-family coins. Almost no one urgently needs to swap LTC↔DOGE trustlessly.
The real demand in cross-chain swapping is *"get me in and out of a dollar,
without a custodian and without KYC."* UTXO-only cannot express a dollar — and
that missing **unit of account** is the project's missing edge. UTXO-only
survives as a niche; it does not become something.

### Why this might *not* die — the demand thesis

The structural tailwinds are real and getting stronger:

- **The need for decentralised, non-KYC venues is growing, not shrinking.**
  Opening a bank account is now easier than opening a crypto exchange account:
  multi-page KYC dossiers, document uploads, address proofs, rejections. Each
  added hurdle pushes users toward self-custodial, permissionless tools. A swap
  that needs no account, no identity, and no deposit to a third party is on the
  right side of that trend.
- **New coins are tired of paying scammy third-tier exchanges.** A listing on a
  low-trust CEX costs real money, carries wash-trading and exit-scam risk, and
  still leaves the project dependent on a custodian. A trustless, bridge-less
  path to BTC (and to a dollar) that a project can *ship as its own branded
  client* is a genuinely better deal — and it plays directly to Satchel's
  "one swap network with many faces" (coin packs + brands) architecture.
- **Stablecoin rails are where the volume and the on/off-ramp pain actually
  are**, especially in remittance and emerging-market corridors where USDT-TRON
  dominates. A no-KYC BTC↔USDT swap is differentiated in a way BTC↔LTC never
  will be.

### Why the *seam* is the prize (not TRON specifically)

The account-chain seam is what lets whole new **chains** join the one network,
not merely new coins — every chain that plugs in is more liquidity on the same
book and one more project that can run a branded Satchel. That compounding is
the thing that takes the project to another level, and the seam is a durable
asset that later opens EVM / L2s / other stablecoins. TRON/USDT is the
highest-volume **beachhead**, not the destination. Build the seam asset-agnostic
so TRON is a plug-in; the strategic bet is "Satchel can speak account chains,"
which survives even if TRON proves to be the wrong *first* dollar.

### The costs we accept with eyes open

This recommendation does not pretend the costs are only engineering:

1. **It changes the trust story.** Satchel's pitch is "atomicity only, zero
   trusted components." An on-chain contract that custodies funds is a new risk
   class — a bug is direct, irreversible theft. The external audit (§6) is not a
   checkbox; it is a deliberate, disclosed departure. Own it, don't bury it.
2. **USDT carries issuer-freeze risk the UTXO legs never had.** Tether can freeze
   addresses — in principle a receiver or the HTLC contract balance — a
   censorship vector that does not exist for BTC/LTC. The "trustless" guarantee
   is only as strong as the *asset*; this must be disclosed to users plainly, and
   it is a standing reason to keep the seam asset-agnostic and eye more
   decentralised dollars over time.
3. **It does not fix the hard problem, which is liquidity and UX.** Both parties
   online, hour-scale timelocks, now gas on top. Atomic-swap projects have died
   of thin order books, not missing assets. Account chains add *reach*, not
   *traction*; traction is a separate fight (makers, always-on liquidity, the
   free-option cost on a volatile USDT↔BTC pair) and should not be assumed away.

### Staging (the guard-rail on the spend)

Do not greenlight the full 2.0 spend on day one. Gate it:

- **Fund P0 (the throwaway spike) now** — cheap (~1–2 wk), and it de-risks the one
  thing that must hold: SHA-256 preimage equivalence Bitcoin↔TVM and a real
  claim/refund on Nile. If the mechanism fails, the loss is two weeks.
- **Make the spike result + a credible demand signal the real go/no-go for
  P1–P2.** The contract audit (P1) and the engine-seam refactor (P2) are the
  expensive, serial commitments; start them only once the spike is green and the
  dollar-ramp demand is believed.
- **Design the seam asset-agnostic from the start**, so the commitment is to the
  capability, not to one token on one chain.

Net: this is the move that can make Satchel matter beyond its home ecosystem.
Take it — say the quiet parts (trusted contract, issuer freeze, liquidity) out
loud, and keep the big money behind the spike.

## Implementation status (2026-12-21)

The owner greenlit "the full thing" (family-generic, adapters compiled-in,
TRON + EVM reach) and adapter-first sequencing. Progress so far, all additive
and isolated from the hardened UTXO path:

- **P0 mechanism — PROVEN.** HTLC contract (`spike/usdt-tron`), first on local
  EVM, then **live on Nile** (3/3 on-chain: real SHA-256 precompile == the
  Bitcoin vector `H`, claim moves USDT, refund after a real `block.timestamp`
  timelock). The decimals grammar fix of §5.4 landed in `pact/coins`.
- **P3 read + write/sign — PROVEN in Rust, live.** `spike/tron-rs-probe` reads
  the live contract; `spike/tron-rs-sign` **builds, signs and broadcasts the
  full HTLC lifecycle** (mint→approve→newSwap→claim; newSwap→refund) from Rust
  on Nile, every tx SUCCESS. SDK: `anychain-tron` (sync, transport-free —
  matches the synchronous `ChainBackend`) + explicit `libsecp256k1` signing +
  sync `ureq` HTTP. Two parity bugs were caught and closed (dirty `address` ABI
  word; signing-digest timestamp race).
- **The account seam — REAL, STAGED, TESTED.** The `SwapLeg`/`AccountLeg`
  layering of §3.2 now exists as a real crate, `account-leg/` (standalone, NOT
  yet a `pact` workspace member). The shared HTLC `abi` serves every family;
  the **TVM `AccountLeg`** is implemented and proven live **through its trait
  methods** (`preflight_gas`/`fund`/`read_lock`/`claim`/`read_revealed_preimage`
  /`refund`/`settlement_final`): 8/8 offline vector tests + 2 live Nile
  integration tests green. `read_lock` re-verifies every agreed term and reports
  solid-block finality; `read_revealed_preimage` re-checks `sha256(s)==hashlock`.
- **Account-pack schema + token fingerprint — DONE** (`pact/coins/src/account.rs`,
  additive; §5.2/§5.3).

**Gated / remaining:**

- **P2 engine wiring (the hardened-code step).** Unify account coins into the
  registry/resolver, return Htlc-only for them, and route `Engine::backend` +
  `tick_one_inner` through `SwapLeg` without destabilizing the UTXO path
  (behind the account `kind`, incremental, with the regtest harness). This is
  the dominant-risk step and the owner's explicit go/no-go.
- **EVM family adapter** — additive, reuses `account-leg::abi` unchanged; an
  `EvmLeg` over `eth_*` + EIP-1559. Follows TRON.
- **External contract audit (P1)** — on the backlog, non-blocking per owner,
  required before mainnet funds.
