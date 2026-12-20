# Testing & the Regtest Harness

Pact is tested at two levels: fast in-process Rust tests (unit logic plus
spec-vector conformance), and a Python regtest harness that drives real `pactd`
daemons and real regtest nodes through complete swaps. This chapter inventories
both and shows how to run them.

## The cargo test suite

`cargo test` over the workspace runs the unit tests embedded in each crate
(canonical JSON, sign/verify, sealing, slip codec, the Noticeboard buffers, and
the swap state machines) plus the **protocol vector tests**. The vector tests pin
the wire/script construction against frozen fixtures so an accidental change to a
script, key path, or hash is caught immediately:

| Test file | Pins |
|---|---|
| `pact/libswap/tests/vectors.rs` | `spec/vectors/htlc_v1.json` (v1 HTLC). |
| `pact/libswap/tests/vectors_v2.rs` | `spec/vectors/htlc_v2.json` (v2 adaptor). |

Regenerate the vectors with
`cargo run -p libswap --example gen-vectors` and
`cargo run -p libswap --example gen-vectors-v2` (in `pact/`); the tests then
re-pin them.

```sh
cd pact
cargo test --workspace      # unit + vector tests
cargo clippy --workspace    # lints
```

`pact/` is one Cargo workspace (`coins`, `libswap`, `pactd`, `pact-cli`).
`pact-proto`, `pact-nostr`, `corkboard`, `crier`, `brand`, `coin-packs` and
`satchel` are workspaces of their own: test each with
`cargo test --manifest-path <dir>/Cargo.toml`.

## The Python harness

The harness lives in `pact/harness/`, is Python 3.10+ stdlib-only, and is
structured like Bitcoin Core's functional-test framework (design + history in
`docs/design/TEST_FRAMEWORK_PLAN.md`): an importable `framework/` package, asserting
suites under `tests/` (one scenario class per cell), and `test_runner.py` as
the single entry that runs them all. `framework/node.py`'s `Harness`:

- brings up a **Bitcoin PoCX (btcx)** regtest node and a **Bitcoin (btc)**
  regtest node — always; an optional **Litecoin (ltc)** node starts only with
  `Harness(with_ltc=True)`;
- funds one wallet per party per chain (e.g. `alice_btcx` funded /
  `bob_btcx` empty; `bob_btc` funded / `alice_btc` empty);
- keeps both chains on a **shared mock clock** (`setmocktime`) and exposes
  `advance_time()` to push median-time-past (MTP) forward — this is how
  CLTV/timelock and refund behaviour is driven deterministically;
- asserts genesis hashes at startup, so a mis-pointed daemon binary fails
  loudly instead of silently testing the wrong chain.

**Every scenario runs on its own fresh stack** in its own tmpdir (kept, with
the path printed, on failure). The funded datadirs come from an on-demand
cache under `pact/harness/cache/` — copied per scenario instead of re-mining
110 blocks per chain, invalidated automatically when the node binaries change
(`--rebuild-cache` forces it).

### v1 HTLC scenarios — `tests/swap_v1.py`

| Scenario | What it proves |
|---|---|
| `test_complete_swap` | Happy-path manual swap: two `pactd`s driven by `pact-cli` through the file handshake; Bob extracts the preimage from the chain (no courtesy message). HTLC outpoints spent on-chain, both parties received the other asset. |
| `test_refund` | Both fund, Alice goes silent, clocks pass T1, both refund. Negative checks: premature refunds and a late redeem past T2 are rejected (§7.4). |
| `test_daemon_autopilot_swap` | Alice drives everything over `pactd` JSON-RPC (cookie auth; an unauthenticated call is rejected 401); duplicated backends (multi-backend path); the scheduler auto-redeems and RBF-bumps Alice's unconfirmed redeem; books `completed` on confirmation. |
| `test_daemon_autopilot_refund` | Both parties walk away after funding; the `tick` scheduler alone reclaims both legs after the timelocks — and does nothing before them. |
| `test_v1_swap_ltc_leg_b` | v1 swap with litecoind as leg B: Litecoin Core (pre-25) rejects the `minconf` option hard-P2 relies on, so Bob's funding must fall back to the engine's own confirmed-input pre-selection and the swap completes. |
| `test_refund_survives_other_chain_outage` | With the timelocks passed and chain B's node stopped, Alice's tick still fires the T1 refund of leg A (the redeem-side chain-B queries are isolated from the refund; a chain-B error is reported only when no refund fired). |
| `test_chain_watched_funding` | `funded` messages are withheld; the swap still completes via on-chain funding discovery. |
| `test_funding_fee_bump_v1` | The v1 RBF funding nurse: funding is pinned under the fee fallback, then ticks bump it — asserts a `funding-fee-bump` event and that the funding txid is replaced; completes via chain-watched detection (the RBF replacement is invisible to the counterparty). |
| `test_funding_rbf_pointer_resync` | A funding RBF the engine's bookkeeping never recorded (simulated by a raw node-wallet `bumpfee` behind the engine's back): the drive arm heals the stale pointer from chain truth — asserts `funding-pointer-resync`, the re-adopted txid, a refund re-signed against the live outpoint, and normal completion. |
| `test_taker_display_follows_rbf` | The display twin on the taker's side: Bob pins the maker's funding txid from `funded_a`, the maker RBFs it, the replacement confirms — asserted **before Bob's first tick**, his progress dock must not freeze at "their lock confirming 0/n" (`lock_confs` falls back to a script-scan when the pointer is dead); the swap then completes. |
| `test_settlement_rbf_race_redeem` | The redeem nurse RBF-bumps, then the **pre-bump version** is mined behind the engine's back (`generateblock` with the raw hex). The arm must adopt the mined winner (`settlement-pointer-heal`, `final_txid` repointed) and complete, with no `-25` tick errors. Bob still extracts the preimage from the winning tx. |
| `test_settlement_rbf_race_refund` | The refund twin: Bob's leg-B refund is bumped, the pre-bump version wins the race, the pointer heals and the refund converges; Alice reclaims leg A normally. |
| `test_sibling_funding_queue_v1` | Two swaps off one single-coin wallet. One tick funds one swap and **queues** the other (`funding-queued` — confirmed coins short, own pending change covers it); the queue survives a shrunk C8 pre-funding timeout; the nurse bumps the parent freely (no swap descendants can exist); one confirmation frees the queue and both swaps complete. The second funding never chains on the first's unconfirmed change. |
| `test_sibling_funding_queue_v2` | v2 twin (listed here with its v1 sibling; it lives in `tests/swap_v2_adaptor.py`): two v2 swaps off one single-coin Core wallet. The first `adaptorfund` spends the lone confirmed coin; the second is refused as `funding queued` (never chained on the unconfirmed change — an RBF bump would orphan it together with the pre-signed MuSig2 redeems), the tick narrates `funding-queued` without aborting, and one confirmation lets the scheduler's retry arm fund leg A (`adaptor-fund`). |
| `test_funding_bump_descendant_belt` | The one chained shape hard-P2 still allows: an ordinary send the user chains on a funding's unconfirmed change. The nurse must refuse the RBF (`funding-bump-skipped-descendants`), the child survives in the mempool, and the swap completes. |
| `test_balance_validation` | Make-offer / take balance checks reject under-funded actions. |
| `test_create_import_then_swap` | Seedless start: Alice `createseed`, Bob `importseed` (encrypted) via the wizard's seed-lifecycle RPCs, then a normal swap. |
| `test_coin_setup` | `listcoins` / `listpairs` / `validatecoin`: configured + connected + genesis state, capability-derived pair availability, and the genesis-hash gate (accepts the right node, rejects a cross-wired one). Also user coin packs via `--coins-dir`: a dropped-in pack loads with `official: false`, and a folder named like a shipped coin cannot replace it. |
| `test_coin_fingerprint_mismatch` | Two daemons add the same user coin, but one pack declares a lock-time skew the other does not: their `listcoins` fingerprints differ and the `init` is rejected ("defined differently") before any funds move; a third daemon holding the identical pack accepts the same `init`. Handshake only. |
| `test_offer_revoke_on_open` | The offer restart lifecycle: after a `pactd` restart a previously live offer is retired (`revoked_on_open` in the maker's ledger, de-listed from the board) and never re-advertised by guesswork; reviving it is a fresh `boardpostoffer` under a new id; `offerdismiss` settles a retired row and refuses anything else. |
| `test_corkboard_swap` | Maker posts a signed offer, taker takes it, the whole handshake travels through the blind relay to completion. Covers offer withdraw, a competing second take (served-once + reject + auto-delist), and asserts every relay blob is sealed `PACTSEALED1:` ciphertext, never plaintext. |
| `test_board_reset_recovery` | A board reset / stale cursor is recovered (serve-from-0 hygiene). |
| `test_nostr_relay_swap` | A swap over a **live local Nostr relay**, offers and relay mail flowing over Nostr alone. |
| `test_concurrent_drain_no_double_send` | Two outbox drains racing (an RPC-triggered flush and the scheduler tick) publish a queued `take` exactly once: the atomic outbox claim prevents the duplicate a fresh gift-wrap would otherwise be. |
| `test_private_offer_swap` | Off-market: `makeprivateoffer` produces a `pactoffer1:` slip posted to no board; `takeoffer <slip>` relays the take and the swap auto-completes with no board listing. |

Three more groups in the same file are scenario classes without a `test_`
function of their own:

| Scenario class | What it proves |
|---|---|
| `BroadcastRecoveryV1` | A funding whose reply and state write were lost is found again and **not paid twice**; a claim whose state write was lost is authenticated and adopted from chain; the participant still claims after `T1`. |
| `LateClaimAfterRefundV1` | A participant claim attempted after the initiator already refunded: the rejected claim is cleared and the record converges on what the chain shows. |
| `SettlementRecovery…V1` (seven cells) | Races after acceptance, on isolated nodes: `ParticipantConflict` (an accepted claim loses later to a refund), `InitiatorConflict` (the first reveal loses to a refund), `EvictedReveal`, `RevealOutage` (chain B down with a send marker pending), `FinalReveal`, `ShallowReveal` (a due refund fires while the reveal is mined but below its depth) and `LostRefund` (an accepted initiator refund loses later). Each asserts the automatic re-broadcast or refund, the adopted winning transaction, the recorded loss and that a settled record stops being watched. |

The seed-only mid-swap **rescue matrix** ({maker,taker} × wipe-stage ×
{v1,v2} plus a refund variant) lives beside it in `tests/swap_v1_rescue.py`,
and the dormant-observer **state-reconstruction cells**
(`docs/design/STATE_RECONSTRUCTION.md`) in `tests/follow.py`. `tests/multimachine.py`
carries the automatable multi-machine checks (data-dir lock, distinct machine
scopes, derive-scope partition), and `tests/framework_selftest.py` is the fast
no-node preflight (port registry, allocator, binary resolver).

Two further suites cover machines and versions:

- `tests/takeover.py` — ten takeover cells: a same-seed standby adopting a
  dead owner's swap in v1 and v2, from the maker's and the taker's side,
  before funding (aborts when it cannot prove the leg unfunded, funds when
  it can), after the reveal, the **refund-only** adoption of a v2 swap whose
  payout wallet is not on the backup machine, and the owner coming back
  after a takeover.
- `tests/upgrade.py` — swaps started on an older released engine must finish
  on the current build: `UpgradeMidSwapV1` and `UpgradeMidSwapV2` stop both
  daemons mid-swap and relaunch the same data directories on the current
  build; `MixedVersionSwapV1` completes a v1 swap between an old maker and a
  current taker. The old engine is `pactd` built from the tag `v0.1.0-rc19`:
  the CI fetch script builds it, and locally the suite needs it as
  `pactd-rc19` in `pact/harness/bin/`.

### v2 adaptor scenarios — `tests/swap_v2_adaptor.py`

| Scenario | What it proves |
|---|---|
| `test_adaptor_swap` | Happy-path v2 over RPC: the full adaptor lifecycle (`adaptorinit` → `adaptoraccept` → `adaptorfund` → `adaptornonces` → `adaptorsign` → `adaptorassemble` → `adaptorredeem`), cooperative MuSig2 key-path redeem. |
| `test_adaptor_refund` | Single-key CLTV-tapleaf refund (script-path, no MuSig2, unattended-safe). |
| `test_adaptor_refund_feebump` | The single-key refund is RBF-bumpable (deterministic re-sign). |
| `test_adaptor_redeem_cpfp` | CPFP child bumps an unbumpable cooperative redeem on BTC (the key-path redeem fee is sealed; a self-funded child spends the redeem's own output). |
| `test_adaptor_redeem_cpfp_ltc` | The same CPFP redeem-bump on litecoind. |
| `test_adaptor_funding_cpfp` | The v2 CPFP-via-change funding nurse: drives to `Signed` with leg-A funding unconfirmed, then a tick emits `funding-cpfp-bump` — asserts the child spends the funding's change while the leg-A swap outpoint stays unchanged; the package is mined and the swap completes (adaptor sigs over the unchanged outpoint still redeem). |
| `test_adaptor_depth_gate` | The reveal/redeem gate fires at the configured `--coin-confs` confirmation depth. |
| `test_adaptor_direct_redeem_gate` | The direct `adaptorredeem` RPC enforces the scheduler's leg-B gate itself — refused (`REFUSING to reveal t`) while leg B sits at 0 confirmations, state stays `signed` and leg B unspent; accepted once it is `n_b` deep. |
| `test_adaptor_corkboard_swap` | A board-driven v2 swap. Offers default to v1 HTLC, so the maker opts in by passing `pact-htlc-v2` as the `protocol` param of `boardpostoffer`; the test asserts the listed body carries it. |
| `ConflictedLegAIntent` (class) | A leg-A funding that was built and persisted but not yet broadcast can be cancelled, and its inputs released, only after a **confirmed** conflicting spend; an unconfirmed or inconclusive conflict never authorises cancellation. |
| `LateClaimAfterRefundV2`, `SettlementRecovery…V2` (classes) | The v2 twins of the v1 late-claim and settlement-recovery cells above, seven recovery cells again. |

### Nodeless wallet scenarios — `tests/nodeless.py`

The nodeless (bdk + Electrum) wallet path has its own parity suite: real swaps
where one side's btcx wallet is the **nodeless bdk wallet over a live
electrs** — no Core-RPC URL at all. The stack adds one electrs instance
indexing the PoCX node (binary at `pact/harness/bin/electrs.exe`, gitignored;
`$PACT_ELECTRS_BIN` overrides).

| Scenario | What it proves |
|---|---|
| v1 HTLC swap, nodeless maker | Alice gives btcx from the bdk wallet: `wallet_send` funds leg A over Electrum broadcast; completion on both sides. |
| v2 adaptor swap, nodeless taker | Alice gives btcx as participant: the bdk two-phase leg-B funding (build at accept, broadcast only after leg A is deep); completion on both sides. |
| v2 cancel pre-broadcast | Leg B is BUILT in the bdk wallet but the maker's leg A never confirms; abort takes the commitment-semantics path and `wallet_cancel_funding` RELEASES the reserved inputs — balance restored. |
| v1 nodeless ↔ nodeless | Both parties' btcx wallets are bdk over the SAME electrs, different seeds. |
| Send to legacy addresses | The nodeless wallet pays a P2PKH and a P2SH (base58) address; both confirm with the expected output script. A mainnet address is refused on regtest with the version-byte reason, and junk input names both decoders. |

### Dogecoin-family scenarios — `tests/dogefam.py`

Conformance for chains without SegWit (spec §14): Pepecoin and Dogecoin on
regtest. A leg on these chains is a P2SH-wrapped HTLC funded from the
nodeless BIP-44 P2PKH wallet, signed with the legacy sighash, at the chain's
own fee and dust floors. `pactd` reaches them through Electrum only, so each
scenario runs a real node plus a real **ElectrumX** next to the usual btcx
and btc nodes (`framework/dogefam.py`, `framework/electrumx_regtest.py`).
Every scenario first mines past height 1351, where BIP65 activates on these
chains' regtest.

The same four scenarios run once per coin (`pep`, then `doge`), eight in all;
the scenario classes are named `PepMakerSwap`, `DogeRefund` and so on for
`--filter`:

| Scenario | What it proves |
|---|---|
| `test_maker_swap` | The legacy chain is leg A: the maker funds a P2SH HTLC from the P2PKH wallet, the taker claims it into his own nodeless wallet. |
| `test_taker_swap` | The legacy chain is leg B: the taker funds it and the maker reveals the secret in a scriptSig there. |
| `test_refund` | The counterparty never funds; the leg comes back by itself after its timelock. |
| `test_malleated_funding` | The funding transaction confirms under a **different txid** (third-party signature malleation, possible on every pre-SegWit chain). Both parties find the lock by its script and settle on the real outpoint — nothing stranded, nothing paid twice. |

What it needs beyond the base harness:

- `dogecoind` and `pepecoind` in `pact/harness/bin/` (or `$DOGECOIND` /
  `$PEPECOIND`). CI downloads the official, checksum-pinned releases with
  `pact/harness/ci/fetch-dogefam.sh` (Linux x86_64 only); on Windows copy the
  `.exe` files from the same releases into `bin/`.
- ElectrumX: `pip install e-x`. It runs under the interpreter named by
  `$PACT_ELECTRUMX_PYTHON` (default: the one running the harness); CI
  installs a pinned version into its own virtualenv.

## Running the suites

```sh
cd pact/harness

# everything: builds the workspace once, then every suite as a subprocess
python test_runner.py

# one suite / one scenario
python tests/swap_v1.py
python tests/swap_v2_adaptor.py --filter AdaptorDepthGate
python tests/dogefam.py --filter Pep        # the four Pepecoin scenarios

# fast sanity only (no nodes): port registry, allocator, binary resolver
python tests/framework_selftest.py

# infrastructure only (nodes start, mine, mocktime works)
python regtest_harness.py --smoke
```

`framework/binaries.py` resolves every binary from the shared (gitignored)
`pact/harness/bin/` dir with per-binary env overrides (`$POCX_BITCOIND`,
`$BTC_BITCOIND`, `$PACT_ELECTRS_BIN`, `$DOGECOIND`, `$PEPECOIND`, …) — copy your installed daemons in
once. PoCX regtest refuses rapid blocks unless mocktime is active, which is
why the harness always sets and advances mocktime on both chains.

Adding a scenario: subclass `PactTestFramework` in the matching `tests/*.py`
and append it to that file's `SCENARIOS`; a new file must also be added to
`TEST_LIST` in `test_runner.py` — the runner hard-errors on unlisted files, so
nothing can be silently skipped. The runner is sequential by design (the
stacks use fixed ports).

## The playground — `python -m play`

For a full local stack you can click through (rather than assert against),
there is one flag-composed entrypoint:

```sh
cd pact/harness
python -m play                                 # Corkboard book + Satchel "Alice"
python -m play --board nostr                   # relays-only (no Corkboard)
python -m play --btcx nodeless [--electrs 4]   # Alice's BTCX on the Pact seed
                                               #   over electrs (+failover fleet)
python -m play --board nostr --btcx nodeless   # the end-user vision stack
python -m play --satchel two-observer          # main + observer pair, one seed
python -m play --satchel none                  # headless (drive via pact-cli)
python -m play --satchel viewer [--persist]    # mainnet board viewer
python -m play --down                          # force-tear a stale run
```

`--keep` leaves the backdrop running after the Satchel window closes (until
Ctrl+C), `--no-build` skips the cargo builds, and `--relay-cmd` overrides
the command that launches the local Nostr relay.

Every regtest variant brings up the nodes, a two-sided Bob/Carol book (with an
LTC sub-book where LTC runs), paced per-coin mining with mainnet-like
confirmation depths, and — unless `--satchel none` — Satchel as a funded
"Alice". `--first-run` ships no coins so the onboarding/coin-setup path runs.
The driver blocks on the Satchel window and tears the whole stack down when
you close it; logs land in `<repo>/.playground/`.

> **Warning** — Teardown is **PID- and port-only**, never by process name. A live
> mainnet `pocx-bitcoind` must not be killed by a name-based sweep; the
> playground nodes run on dedicated ports the teardown targets explicitly.

## Continuous integration

`.github/workflows/ci.yml` runs on every pull request and on pushes to
`master`. Five jobs, all of which must pass:

| Job | What it runs |
|---|---|
| Format (rustfmt) | `cargo fmt --check` over every crate. |
| Engine (clippy + tests) | `cargo audit` over the lockfiles (a known vulnerability fails the job), clippy with warnings denied, then `cargo test --locked` for the `pact` workspace, `pact-nostr`, `corkboard`, `pact-proto`, `crier`, `brand` and `coin-packs`. |
| Satchel app (clippy + build + tests) | Builds the UI and the sidecars, clippy and tests for the desktop app, then builds and tests it again as the sample brand (`SATCHEL_BRAND=demo`). |
| E2E (regtest harness) | Fetches or builds the node binaries (`pact/harness/ci/fetch-binaries.sh`, `fetch-dogefam.sh`), installs ElectrumX, builds the workspace and runs `python3 test_runner.py --skip-build` — the whole harness, every suite in `TEST_LIST`. Failed scenarios' work directories are uploaded as an artifact. |
| UI (lint + build) | `npm ci`, `npm audit --audit-level=high`, ESLint (including the no-literal-string i18n guard), typecheck and build, and the Playwright browser regressions. |
