#!/usr/bin/env python3
"""Multi-machine takeover coverage the rescue/follow suites don't reach: the
#173 payout-gate REFUND-ONLY branch (every other e2e shares the node wallet, so
`wallet_owns_address` is always true and the branch never runs).

Scenario — owner dies mid-v2-swap, backup shares the SEED but NOT the owner's
btc node wallet:

  1. Maker (owner) posts a v2 offer; taker takes; both legs fund; the maker is
     held at `Signed` (btc=3 conf gate) — its snapshot carries the assembled
     adaptor sigs.
  2. The owner's pactd is killed.
  3. A backup pactd on the SAME seed but a DIFFERENT btc wallet (so it does NOT
     own the cooperative-redeem sweep `sweep_b`) auto-imports the swap as
     FOLLOWED and takes it over.
     - Pre-fix, `takeover` HARD-BAILED here ("payout pays a wallet this machine
       does not control"), stranding the funded leg with nobody to reclaim it.
     - Post-fix it ADOPTS refund-only.
  4. Even with leg B buried deep enough to cooperatively redeem, the backup
     NEVER reveals t / redeems to the foreign wallet; past T1 it reclaims its
     own leg A (refund → a fresh address it owns), on the ORIGINAL funding.

Run:  python tests/takeover.py [--filter SUBSTR] [--keep] [--no-build]
"""

import os
import sys
import time

sys.path.insert(0, os.path.normpath(
    os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")))
# Sibling test module for the shared electrs/relay scaffold + tiny helpers.
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from framework.daemon import Party  # noqa: E402
from framework.services import NostrRelay  # noqa: E402
from framework.testbase import run_scenarios  # noqa: E402
from framework.util import GET_BTC, GIVE_POCX, handshake_done  # noqa: E402
from follow import (  # noqa: E402  (shared scaffold, verbatim helpers)
    _FollowScenario,
    mine_and_sync,
    multi_urls,
    swap_of,
    tick_all,
)


def scenario_refund_only_takeover_v2(h, ep, eb):
    """The #173 payout-gate refund-only branch, end to end (see module docstring)."""
    relay = NostrRelay(h.workdir)
    # The backup's btc PRIMARY wallet is a fresh one that never saw the owner's
    # sweep_b — so `wallet_owns_address(sweep_b)` is false and the gate trips.
    # (Its pocx wallet IS shared, so it can still reclaim leg A.)
    h.btc.create_wallet("alice_btc2")
    owner_bx, owner_bt = multi_urls(h, ep, eb, "alice_btcx", "alice_btc")
    backup_bx, backup_bt = multi_urls(h, ep, eb, "alice_btcx", "alice_btc2")
    taker_bx, taker_bt = multi_urls(h, ep, eb, "bob_btcx", "bob_btc")

    # btc=3 holds the maker at Signed for a few blocks (1-conf regtest otherwise
    # races Signed → redeemed_b → completed within a round, closing the window).
    # Owner: auto_init off so we mint the seed explicitly and can re-import the
    # SAME mnemonic into the backup. Taker keeps its own auto-created seed.
    maker = Party("tomk", h, h.workdir, "alice_btcx", "alice_btc",
                  nostr_relays=relay.ws_url, auto_fund=True, auto_init=False,
                  coin_confs={"btc": 3}, pocx_url=owner_bx, btc_url=owner_bt)
    taker = Party("totk", h, h.workdir, "bob_btcx", "bob_btc",
                  nostr_relays=relay.ws_url, auto_fund=True, auto_init=True,
                  pocx_url=taker_bx, btc_url=taker_bt)
    backup = None
    try:
        relay.start()
        maker.start()
        taker.start()
        # Fresh seed on the owner; the backup imports the SAME mnemonic.
        mnemonic = maker.setup_seed()

        offer_id = maker.rpc(
            "boardpostoffer", f"btcx:{GIVE_POCX}", f"btc:{GET_BTC}",
            4 * 3600, 2 * 3600, "pact-htlc-v2")["offer_id"]
        for _ in range(25):
            maker.rpc("tick")
            taker.rpc("tick")
            if any(o["swap_id"] == offer_id
                   for o in taker.rpc("boardlistoffers")["offers"]):
                break
        else:
            raise AssertionError("v2 offer never propagated to the taker")
        taker.rpc("boardtake", offer_id)

        # Drive until the maker is Signed with BOTH legs on the wire — break the
        # instant leg B is broadcast (still shallow), before the maker reveals t.
        def leg_b_on_wire():
            # Chain probe (mempool included), not the transiently-observable
            # funding_b_broadcast flag — see the rescue suite's committed_leg_b.
            t = swap_of(taker)
            return (t is not None and t.get("funding_b_txid") is not None
                    and h.btc.rpc("gettxout", t["funding_b_txid"],
                                  t.get("funding_b_vout") or 0) is not None)

        def signed_committed():
            m = swap_of(maker)
            return (m is not None
                    and m.get("state") in ("signed", "funded_a", "funded_b")
                    and m.get("funding_a_txid")
                    and leg_b_on_wire())

        sid = None
        for _ in range(60):
            tick_all("drive", maker, taker)
            if signed_committed():
                sid = swap_of(maker)["swap_id"]
                break
            # Mining stops the moment leg B hits the wire: the maker's Signed
            # assembly is relay-message-driven and on a slow box can lag past
            # leg B's 3rd conf — the same tick then assembles AND redeems, and
            # the Signed window is never observable. With B held at 0-conf the
            # window opens deterministically; the burial resumes below.
            if handshake_done(maker, taker) and not leg_b_on_wire():
                mine_and_sync(h, ep, eb)
        assert sid, "maker never reached Signed with both legs committed"
        pre = swap_of(maker, sid)
        pre_a = pre.get("funding_a_txid")
        pre_a_vout = pre.get("funding_a_vout")
        assert pre_a is not None, f"maker has no leg-A funding pre-kill: {pre}"

        # Give the Signed snapshot (assembled adaptor sigs) time to reach the relay.
        for _ in range(2):
            maker.rpc("tick")
            time.sleep(1)
        print(f"[takeover-e2e] maker Signed (leg A {pre_a[:16]}) — killing the owner")
        # Hard kill (machine fallout): no graceful outbox drain.
        maker.proc.kill()
        maker.proc.wait(timeout=15)

        # Backup: SAME seed, FOREIGN btc primary wallet (no sweep_b custody).
        backup = Party("tobk", h, h.workdir, "alice_btcx", "alice_btc2",
                       nostr_relays=relay.ws_url, auto_fund=True, auto_init=False,
                       coin_confs={"btc": 3},
                       pocx_url=backup_bx, btc_url=backup_bt)
        backup.start()
        backup.setup_seed(mnemonic=mnemonic)

        rec = None
        for _ in range(30):
            tick_all("import", backup)
            rec = swap_of(backup, sid)
            if rec is not None:
                break
            time.sleep(0.5)
        assert rec is not None, "foreign v2 snapshot never auto-imported (#163)"
        assert rec.get("source") == "foreign", f"import must be read-only: {rec}"

        # HEADLINE (Fix): takeover must ADOPT, not bail on the foreign payout.
        backup.rpc("takeover", sid)
        rec = swap_of(backup, sid)
        assert rec.get("source") == "local", \
            f"refund-only takeover did not adopt (payout-gate bail?): {rec}"
        print(f"[takeover-e2e] takeover adopted {sid[:16]} refund-only (foreign sweep)")

        # Bury leg B deep enough that a payout-OWNING machine would redeem — the
        # backup must still refuse (never reveal t to a wallet it can't spend).
        mine_and_sync(h, ep, eb, n=4)
        for _ in range(6):
            tick_all("no-redeem", backup, taker)
            mine_and_sync(h, ep, eb)
        assert swap_of(backup, sid).get("final_txid_b") is None, \
            "backup revealed t / cooperatively redeemed to a wallet it does not own"

        # Ride to the leg-A refund: jump past T1 and drive both sides to terminal.
        h.advance_time(5 * 3600)
        done = False
        for _ in range(40):
            tick_all("refund", backup, taker)
            mine_and_sync(h, ep, eb)
            v = swap_of(backup, sid)
            spent = h.pocx.rpc("gettxout", pre_a, pre_a_vout) is None
            if v is not None and v["state"] in ("aborted", "refunded") and spent:
                done = True
                break
        assert done, f"backup never reclaimed leg A after T1: {swap_of(backup, sid)}"
        # Reclaimed the ORIGINAL funding (no double-fund) and never redeemed.
        post = swap_of(backup, sid)
        assert post.get("funding_a_txid") in (pre_a, None), \
            f"backup re-funded leg A (double-fund!): {pre_a} -> {post.get('funding_a_txid')}"
        assert post.get("final_txid_b") is None, \
            "backup cooperatively redeemed on the refund path"
        print("[takeover-e2e] refund-only takeover OK: adopted, rode to leg-A "
              "refund on the original funding, never redeemed to a foreign wallet")
    finally:
        for p in (maker, taker, backup):
            if p is not None:
                try:
                    p.stop()
                except Exception:  # noqa: BLE001
                    pass
        relay.stop()


def scenario_hot_standby_takeover_v1(h, ep, eb):
    """A warm STANDBY on the owner's seed, running the WHOLE time the owner
    drives — the emergency shape (a second machine already up, not a fresh
    boot). While the owner is alive the standby holds the swap as FOLLOWED
    (read-only) and must NEVER commit funds for it (§2 / the #164 double-fund
    hole: both machines share the identity mailbox, so the standby also
    receives the handshake messages). When the owner is hard-killed mid-swap
    the standby takes over and completes on the ORIGINAL funding."""
    relay = NostrRelay(h.workdir)
    owner_bx, owner_bt = multi_urls(h, ep, eb, "alice_btcx", "alice_btc")
    taker_bx, taker_bt = multi_urls(h, ep, eb, "bob_btcx", "bob_btc")
    maker = Party("hsmk", h, h.workdir, "alice_btcx", "alice_btc",
                  nostr_relays=relay.ws_url, auto_fund=True, auto_init=False,
                  pocx_url=owner_bx, btc_url=owner_bt)
    taker = Party("hstk", h, h.workdir, "bob_btcx", "bob_btc",
                  nostr_relays=relay.ws_url, auto_fund=True, auto_init=True,
                  pocx_url=taker_bx, btc_url=taker_bt)
    # Same seed + same node wallets as the owner, own data dir (own scope).
    standby = Party("hssb", h, h.workdir, "alice_btcx", "alice_btc",
                    nostr_relays=relay.ws_url, auto_fund=True, auto_init=False,
                    pocx_url=owner_bx, btc_url=owner_bt)
    try:
        relay.start()
        maker.start()
        taker.start()
        standby.start()
        mnemonic = maker.setup_seed()
        standby.setup_seed(mnemonic=mnemonic)  # the SAME seed → same identity

        offer_id = maker.rpc(
            "boardpostoffer", f"btcx:{GIVE_POCX}", f"btc:{GET_BTC}",
            4 * 3600, 2 * 3600, "pact-htlc-v1")["offer_id"]
        for _ in range(25):
            maker.rpc("tick")
            taker.rpc("tick")
            standby.rpc("tick")
            if any(o["swap_id"] == offer_id
                   for o in taker.rpc("boardlistoffers")["offers"]):
                break
        else:
            raise AssertionError("v1 offer never propagated to the taker")
        taker.rpc("boardtake", offer_id)

        def both_funded():
            m, t = swap_of(maker), swap_of(taker)
            return (m is not None and m.get("htlc_a_txid")
                    and t is not None and t.get("htlc_b_txid"))

        standby_events = []
        sid = None
        for _ in range(60):
            tick_all("drive", maker, taker)
            standby_events += tick_all("standby", standby)
            if both_funded():
                sid = (swap_of(maker) or swap_of(taker))["swap_id"]
                break
            if handshake_done(maker, taker):
                mine_and_sync(h, ep, eb)
        assert sid, "swap never reached both-legs-funded"
        pre_a = swap_of(maker, sid)["htlc_a_txid"]

        # While the owner drove, the standby must have FOLLOWED read-only and
        # never committed funds (the §2 ownership + #164 double-fund guards).
        # The standby learns of the swap only through the shared mailbox, and
        # the relay may hand it the taker's `accept` before the record-creating
        # message (it keeps its cursor and retries on later ticks) — when the
        # owner and taker fund both legs within a few rounds, the standby has
        # not caught up yet. Give it its own bounded ticks before judging; the
        # owner is NOT ticked here, so nothing about the live swap advances.
        for _ in range(40):
            if swap_of(standby, sid) is not None:
                break
            standby_events += tick_all("standby", standby)
            time.sleep(0.5)
        srec = swap_of(standby, sid)
        assert srec is not None and srec.get("source") == "foreign", \
            f"standby must hold the live swap as FOLLOWED, not drive it: {srec}"
        for bad in ("auto-fund", "funded-a", "funded-b", "adaptor-fund-b"):
            assert bad not in standby_events, \
                f"standby committed funds while merely following: {standby_events}"

        for _ in range(2):
            maker.rpc("tick")
            time.sleep(1)
        print(f"[takeover-e2e] both legs funded (A {pre_a[:16]}); standby followed "
              "read-only — hard-killing the owner")
        maker.proc.kill()
        maker.proc.wait(timeout=15)

        # The standby takes over (owner provably dead) and finishes with the taker.
        standby.rpc("takeover", sid)
        assert swap_of(standby, sid).get("source") == "local", \
            "takeover did not adopt on the standby"
        done = False
        for _ in range(40):
            tick_all("finish", standby, taker)
            s, t = swap_of(standby, sid), swap_of(taker, sid)
            if s and t and s["state"] == "completed" and t["state"] == "completed":
                done = True
                break
            mine_and_sync(h, ep, eb)
        assert done, (f"standby takeover never completed: "
                      f"standby={swap_of(standby, sid)} taker={swap_of(taker, sid)}")
        assert swap_of(standby, sid)["htlc_a_txid"] == pre_a, \
            "takeover re-funded leg A (double-fund!)"
        print("[takeover-e2e] hot-standby OK: followed live, took over a killed "
              "owner, completed on the original funding")
    finally:
        for p in (maker, taker, standby):
            if p is not None:
                try:
                    p.stop()
                except Exception:  # noqa: BLE001
                    pass
        relay.stop()


def _relay_handshake(h, maker, taker, protocol, observers=()):
    """Post a v1/v2 offer, propagate it over the relay, take it. Returns the
    offer_id. Observers are ticked along so they see the mailbox live."""
    offer_id = maker.rpc(
        "boardpostoffer", f"btcx:{GIVE_POCX}", f"btc:{GET_BTC}",
        4 * 3600, 2 * 3600, protocol)["offer_id"]
    for _ in range(25):
        maker.rpc("tick")
        taker.rpc("tick")
        for o in observers:
            o.rpc("tick")
        if any(o["swap_id"] == offer_id
               for o in taker.rpc("boardlistoffers")["offers"]):
            break
    else:
        raise AssertionError(f"{protocol} offer never propagated to the taker")
    taker.rpc("boardtake", offer_id)
    return offer_id


def _await_follow(standby, sid, tag, rounds=30, others=()):
    """Tick the standby until it holds `sid` as a FOLLOWED (read-only) record.
    `others` are ticked along — needed while the owner is still alive and its
    snapshot may not have reached the relay yet (v1 snapshots exactly once, in
    the owner's accept-processing tick)."""
    for _ in range(rounds):
        tick_all(tag, standby, *others)
        rec = swap_of(standby, sid)
        if rec is not None:
            assert rec.get("source") == "foreign", \
                f"standby must follow read-only, not drive: {rec}"
            return rec
        time.sleep(0.5)
    raise AssertionError(f"standby never followed swap {sid}")


def _kill(party):
    party.proc.kill()
    party.proc.wait(timeout=15)


def scenario_taker_hot_standby_v1(h, ep, eb):
    """The TAKER-side twin of scenario_hot_standby_takeover_v1: every existing
    takeover cell adopts the MAKER role, but a taker standby inherits the other
    half of the protocol (leg-B custody, the leg-A redeem after the reveal).
    Both legs fund, the taker is hard-killed, its warm standby takes over and
    completes on the ORIGINAL leg-B funding."""
    relay = NostrRelay(h.workdir)
    maker_bx, maker_bt = multi_urls(h, ep, eb, "alice_btcx", "alice_btc")
    taker_bx, taker_bt = multi_urls(h, ep, eb, "bob_btcx", "bob_btc")
    maker = Party("thmk", h, h.workdir, "alice_btcx", "alice_btc",
                  nostr_relays=relay.ws_url, auto_fund=True, auto_init=True,
                  pocx_url=maker_bx, btc_url=maker_bt)
    taker = Party("thtk", h, h.workdir, "bob_btcx", "bob_btc",
                  nostr_relays=relay.ws_url, auto_fund=True, auto_init=False,
                  pocx_url=taker_bx, btc_url=taker_bt)
    standby = Party("thsb", h, h.workdir, "bob_btcx", "bob_btc",
                    nostr_relays=relay.ws_url, auto_fund=True, auto_init=False,
                    pocx_url=taker_bx, btc_url=taker_bt)
    try:
        relay.start()
        maker.start()
        taker.start()
        standby.start()
        mnemonic = taker.setup_seed()
        standby.setup_seed(mnemonic=mnemonic)

        _relay_handshake(h, maker, taker, "pact-htlc-v1", observers=(standby,))

        def both_funded():
            m, t = swap_of(maker), swap_of(taker)
            return (m is not None and m.get("htlc_a_txid")
                    and t is not None and t.get("htlc_b_txid"))

        standby_events = []
        sid = None
        for _ in range(60):
            tick_all("drive", maker, taker)
            standby_events += tick_all("standby", standby)
            if both_funded():
                sid = swap_of(taker)["swap_id"]
                break
            if handshake_done(maker, taker):
                mine_and_sync(h, ep, eb)
        assert sid, "swap never reached both-legs-funded"
        pre_b = swap_of(taker, sid)["htlc_b_txid"]
        for bad in ("auto-fund", "funded-a", "funded-b", "adaptor-fund-b"):
            assert bad not in standby_events, \
                f"taker standby committed funds while following: {standby_events}"

        for _ in range(2):
            taker.rpc("tick")
            time.sleep(1)
        print(f"[takeover-e2e] both funded (B {pre_b[:16]}) — hard-killing the taker")
        _kill(taker)

        _await_follow(standby, sid, "import")
        standby.rpc("takeover", sid)
        assert swap_of(standby, sid).get("source") == "local", \
            "takeover did not adopt on the taker standby"
        done = False
        for _ in range(40):
            tick_all("finish", standby, maker)
            s, m = swap_of(standby, sid), swap_of(maker, sid)
            if s and m and s["state"] == "completed" and m["state"] == "completed":
                done = True
                break
            mine_and_sync(h, ep, eb)
        assert done, (f"taker-standby takeover never completed: "
                      f"standby={swap_of(standby, sid)} maker={swap_of(maker, sid)}")
        assert swap_of(standby, sid)["htlc_b_txid"] == pre_b, \
            "taker standby re-funded leg B (double-fund!)"
        print("[takeover-e2e] taker hot-standby OK: took over a killed taker, "
              "completed on the original leg-B funding")
    finally:
        for p in (maker, taker, standby):
            try:
                p.stop()
            except Exception:  # noqa: BLE001
                pass
        relay.stop()


def scenario_taker_committed_takeover_v2(h, ep, eb):
    """v2 TAKER adopted mid-flight: the taker dies right after committing leg B
    (its adaptor accept + funding are on the wire, nothing settled). The
    standby must finish the participant side — wait out the maker's reveal and
    claim leg A — WITHOUT re-funding leg B. The maker's btc=3 conf gate holds
    it at Signed so the kill lands inside the committed window."""
    relay = NostrRelay(h.workdir)
    maker_bx, maker_bt = multi_urls(h, ep, eb, "alice_btcx", "alice_btc")
    taker_bx, taker_bt = multi_urls(h, ep, eb, "bob_btcx", "bob_btc")
    maker = Party("tcmk", h, h.workdir, "alice_btcx", "alice_btc",
                  nostr_relays=relay.ws_url, auto_fund=True, auto_init=True,
                  coin_confs={"btc": 3}, pocx_url=maker_bx, btc_url=maker_bt)
    taker = Party("tctk", h, h.workdir, "bob_btcx", "bob_btc",
                  nostr_relays=relay.ws_url, auto_fund=True, auto_init=False,
                  pocx_url=taker_bx, btc_url=taker_bt)
    standby = Party("tcsb", h, h.workdir, "bob_btcx", "bob_btc",
                    nostr_relays=relay.ws_url, auto_fund=True, auto_init=False,
                    pocx_url=taker_bx, btc_url=taker_bt)
    try:
        relay.start()
        maker.start()
        taker.start()
        standby.start()
        mnemonic = taker.setup_seed()
        standby.setup_seed(mnemonic=mnemonic)

        _relay_handshake(h, maker, taker, "pact-htlc-v2", observers=(standby,))

        def taker_committed():
            # Chain probe, not the transient funding_b_broadcast flag (same
            # rationale as the rescue suite's committed_leg_b).
            t = swap_of(taker)
            if t is None or not t.get("funding_b_txid"):
                return False
            return h.btc.rpc("gettxout", t["funding_b_txid"],
                             t.get("funding_b_vout") or 0) is not None

        sid = None
        for _ in range(60):
            tick_all("drive", maker, taker)
            tick_all("standby", standby)
            if taker_committed():
                sid = swap_of(taker)["swap_id"]
                break
            if handshake_done(maker, taker):
                mine_and_sync(h, ep, eb)
        assert sid, "taker never committed leg B"
        pre_b = swap_of(taker, sid)["funding_b_txid"]

        # Deflake (artifact gate): the kill used to race the taker's OWN
        # outbox — its partial_sigs to the maker and its Signed snapshot to
        # the relay. A taker killed before those flushed strands the maker at
        # `accepted` and leaves the follower material-less, so the cell failed
        # without testing anything real. Hold the kill until BOTH artifacts
        # provably landed: the maker assembled (partials delivered) and the
        # standby's followed record carries the adaptor material (snapshot
        # delivered + refreshed). The taker stays ALIVE but is never ticked
        # again, and nothing is mined — leg B stays shallow under the maker's
        # btc=3 gate, so the committed window this cell exists to test stays
        # open. What publishes the taker's last messages is the outbox flush
        # its FINAL `tick` RPC spawns after the engine pass (pactd runs
        # `--tick-secs 0` here: no background relay pass exists, so without
        # that post-pass flush they were stranded whenever the tick's
        # pre-pass relay round won the engine lock — the long-standing
        # "relay artifacts never landed" flake). Time-bounded (not
        # tick-bounded): that flush is asynchronous.
        settled = False
        for _ in range(60):
            tick_all("settle", maker)
            tick_all("standby", standby)
            m = swap_of(maker, sid)
            s = swap_of(standby, sid)
            if (m is not None
                    and m["state"] in ("signed", "redeemed_b", "completed")
                    and s is not None and s.get("adaptor_sig_a")):
                settled = True
                break
            time.sleep(0.5)
        assert settled, (f"relay artifacts never landed: maker={swap_of(maker, sid)} "
                         f"standby={swap_of(standby, sid)}")
        print(f"[takeover-e2e] taker committed leg B ({pre_b[:16]}) — killing it")
        _kill(taker)

        _await_follow(standby, sid, "import")
        standby.rpc("takeover", sid)
        assert swap_of(standby, sid).get("source") == "local", \
            "takeover did not adopt on the v2 taker standby"
        done = False
        for _ in range(40):
            tick_all("finish", standby, maker)
            s, m = swap_of(standby, sid), swap_of(maker, sid)
            if s and m and s["state"] == "completed" and m["state"] == "completed":
                done = True
                break
            mine_and_sync(h, ep, eb)
        assert done, (f"v2 taker takeover never completed: "
                      f"standby={swap_of(standby, sid)} maker={swap_of(maker, sid)}")
        assert swap_of(standby, sid)["funding_b_txid"] == pre_b, \
            "v2 taker standby re-funded leg B (double-fund!)"
        print("[takeover-e2e] v2 taker-committed takeover OK: adopted, completed "
              "on the original leg-B funding")
    finally:
        for p in (maker, taker, standby):
            try:
                p.stop()
            except Exception:  # noqa: BLE001
                pass
        relay.stop()


def scenario_prefund_takeover_aborts_blind(h, ep, eb):
    """The fire-and-forget promise of the takeover dialog's pre-funding note,
    UNPROVABLE branch: takeover of a swap with nothing locked, on a standby
    whose backend cannot positively prove the leg unfunded (Core-RPC only, no
    electrs view). The #191 F3 belt must block any funding broadcast and the
    (test-shrunk) pre-funding timeout must end the swap in a CLEAN abort that
    also reaches the counterparty. Nothing may hit the chain."""
    relay = NostrRelay(h.workdir)
    maker = Party("pbmk", h, h.workdir, "alice_btcx", "alice_btc",
                  nostr_relays=relay.ws_url, auto_fund=False, auto_init=False)
    taker = Party("pbtk", h, h.workdir, "bob_btcx", "bob_btc",
                  nostr_relays=relay.ws_url, auto_fund=True, auto_init=True)
    # Core-only URLs (the Party default) — the blind-backup shape. The tiny
    # pre-funding window makes the clean abort observable within the test.
    standby = Party("pbsb", h, h.workdir, "alice_btcx", "alice_btc",
                    nostr_relays=relay.ws_url, auto_fund=True, auto_init=False,
                    extra_env={"PACT_TEST_PREFUNDING_TIMEOUT_SECS": "5"})
    try:
        relay.start()
        maker.start()
        taker.start()
        standby.start()
        mnemonic = maker.setup_seed()
        standby.setup_seed(mnemonic=mnemonic)

        _relay_handshake(h, maker, taker, "pact-htlc-v1", observers=(standby,))

        # Handshake to accepted/accepted — NO mining, nothing funds (maker
        # auto_fund=False holds the swap pre-funding indefinitely). Wait for
        # the maker to PROCESS the accept ("accepted"): that tick publishes
        # its one v1 snapshot, the standby's only follow source pre-funding.
        sid = None
        for _ in range(40):
            tick_all("drive", maker, taker)
            tick_all("standby", standby)
            m, t = swap_of(maker), swap_of(taker)
            if m and t and m["state"] == "accepted":
                sid = m["swap_id"]
                break
        assert sid, "pre-funding handshake never established on both sides"
        rec = swap_of(maker, sid)
        assert not rec.get("htlc_a_txid") and not rec.get("htlc_b_txid"), \
            f"scenario must hold PRE-funding, but a leg funded: {rec}"

        _await_follow(standby, sid, "import", others=(maker, taker))
        print(f"[takeover-e2e] pre-funding swap {sid[:16]} followed — killing the maker")
        _kill(maker)

        standby.rpc("takeover", sid)
        assert swap_of(standby, sid).get("source") == "local", \
            "pre-funding takeover did not adopt"

        # Fire and forget: no funding may appear (belt), and within the shrunk
        # window the standby must abort CLEANLY and notify the taker.
        aborted = False
        for _ in range(40):
            tick_all("abort", standby, taker)
            s, t = swap_of(standby, sid), swap_of(taker, sid)
            s_dead = s is None or s["state"] == "aborted"
            t_dead = t is None or t["state"] == "aborted"
            if s_dead and t_dead:
                aborted = True
                break
            time.sleep(0.5)
        assert aborted, (f"pre-funding takeover did not end in a clean abort: "
                         f"standby={swap_of(standby, sid)} taker={swap_of(taker, sid)}")
        final = swap_of(standby, sid)
        assert final is None or not final.get("htlc_a_txid"), \
            f"blind standby broadcast a funding for an adopted pre-funding swap: {final}"
        print("[takeover-e2e] blind pre-funding takeover OK: belt blocked funding, "
              "clean abort reached both sides")
    finally:
        for p in (maker, taker, standby):
            try:
                p.stop()
            except Exception:  # noqa: BLE001
                pass
        relay.stop()


def scenario_prefund_takeover_funds_provable(h, ep, eb):
    """The fire-and-forget promise, PROVABLE branch: the same pre-funding
    takeover on a standby WITH an electrs chain view. The F3 belt's positive
    `Unfunded` proof must let the adopted swap fund automatically and run to
    completion — the "continues only if this wallet can verify" half of the
    dialog copy."""
    relay = NostrRelay(h.workdir)
    maker_bx, maker_bt = multi_urls(h, ep, eb, "alice_btcx", "alice_btc")
    taker_bx, taker_bt = multi_urls(h, ep, eb, "bob_btcx", "bob_btc")
    maker = Party("ppmk", h, h.workdir, "alice_btcx", "alice_btc",
                  nostr_relays=relay.ws_url, auto_fund=False, auto_init=False,
                  pocx_url=maker_bx, btc_url=maker_bt)
    taker = Party("pptk", h, h.workdir, "bob_btcx", "bob_btc",
                  nostr_relays=relay.ws_url, auto_fund=True, auto_init=True,
                  pocx_url=taker_bx, btc_url=taker_bt)
    standby = Party("ppsb", h, h.workdir, "alice_btcx", "alice_btc",
                    nostr_relays=relay.ws_url, auto_fund=True, auto_init=False,
                    pocx_url=maker_bx, btc_url=maker_bt)
    try:
        relay.start()
        maker.start()
        taker.start()
        standby.start()
        mnemonic = maker.setup_seed()
        standby.setup_seed(mnemonic=mnemonic)

        _relay_handshake(h, maker, taker, "pact-htlc-v1", observers=(standby,))

        sid = None
        for _ in range(40):
            tick_all("drive", maker, taker)
            tick_all("standby", standby)
            m, t = swap_of(maker), swap_of(taker)
            if m and t and m["state"] == "accepted":
                sid = m["swap_id"]
                break
        assert sid, "pre-funding handshake never established on both sides"
        assert not swap_of(maker, sid).get("htlc_a_txid"), \
            "scenario must hold PRE-funding"

        _await_follow(standby, sid, "import", others=(maker, taker))
        print(f"[takeover-e2e] pre-funding swap {sid[:16]} followed — killing the maker")
        _kill(maker)

        standby.rpc("takeover", sid)
        assert swap_of(standby, sid).get("source") == "local", \
            "pre-funding takeover did not adopt"

        # The belt's positive Unfunded proof (electrs view) lets auto-fund
        # proceed; the swap must then complete normally with the taker.
        done = False
        for _ in range(40):
            tick_all("finish", standby, taker)
            s, t = swap_of(standby, sid), swap_of(taker, sid)
            if s and t and s["state"] == "completed" and t["state"] == "completed":
                done = True
                break
            mine_and_sync(h, ep, eb)
        assert done, (f"provable pre-funding takeover never completed: "
                      f"standby={swap_of(standby, sid)} taker={swap_of(taker, sid)}")
        assert swap_of(standby, sid).get("htlc_a_txid"), \
            "completed without a leg-A funding pointer on the standby?"
        print("[takeover-e2e] provable pre-funding takeover OK: belt proved "
              "unfunded, standby funded and completed the swap")
    finally:
        for p in (maker, taker, standby):
            try:
                p.stop()
            except Exception:  # noqa: BLE001
                pass
        relay.stop()


def scenario_taker_post_reveal_takeover_v1(h, ep, eb):
    """Takeover in the REDEEM phase: the maker has redeemed leg B (the secret
    is public on chain) and the taker dies before claiming leg A. The standby
    adopts and must finish leg A from the chain-visible reveal — the takeover
    twin of the rescue suite's post_reveal cells."""
    relay = NostrRelay(h.workdir)
    maker_bx, maker_bt = multi_urls(h, ep, eb, "alice_btcx", "alice_btc")
    taker_bx, taker_bt = multi_urls(h, ep, eb, "bob_btcx", "bob_btc")
    maker = Party("prmk", h, h.workdir, "alice_btcx", "alice_btc",
                  nostr_relays=relay.ws_url, auto_fund=True, auto_init=True,
                  pocx_url=maker_bx, btc_url=maker_bt)
    taker = Party("prtk", h, h.workdir, "bob_btcx", "bob_btc",
                  nostr_relays=relay.ws_url, auto_fund=True, auto_init=False,
                  pocx_url=taker_bx, btc_url=taker_bt)
    standby = Party("prsb", h, h.workdir, "bob_btcx", "bob_btc",
                    nostr_relays=relay.ws_url, auto_fund=True, auto_init=False,
                    pocx_url=taker_bx, btc_url=taker_bt)
    try:
        relay.start()
        maker.start()
        taker.start()
        standby.start()
        mnemonic = taker.setup_seed()
        standby.setup_seed(mnemonic=mnemonic)

        _relay_handshake(h, maker, taker, "pact-htlc-v1", observers=(standby,))

        def taker_committed():
            # Chain probe: the taker's leg-B HTLC is on the wire.
            t = swap_of(taker)
            if t is None or not t.get("htlc_b_txid"):
                return False
            return h.btc.rpc("gettxout", t["htlc_b_txid"],
                             t.get("htlc_b_vout") or 0) is not None

        # Phase 1: drive BOTH sides until the taker's leg B is on the wire.
        sid = None
        for _ in range(60):
            tick_all("drive", maker, taker)
            tick_all("standby", standby)
            if taker_committed():
                sid = swap_of(taker)["swap_id"]
                break
            if handshake_done(maker, taker):
                mine_and_sync(h, ep, eb)
        assert sid, "taker never funded leg B"
        pre_b = swap_of(taker, sid)["htlc_b_txid"]

        # Phase 2: the taker is WEDGED (no more ticks — a hung machine) while
        # the maker buries leg B and reveals the preimage. A ticking taker
        # claims leg A the moment the reveal is visible — the race that used
        # to close the post-reveal window this cell exists to test (and, with
        # the follower's depth-verified purge, deletes the settled record
        # before the ratchet assert below can see it).
        revealed = False
        for _ in range(60):
            tick_all("reveal", maker)
            tick_all("standby", standby)
            m = swap_of(maker, sid)
            if m is not None and m["state"] in ("redeemed_b", "completed"):
                revealed = True
                break
            mine_and_sync(h, ep, eb)
        assert revealed, f"maker never revealed: {swap_of(maker, sid)}"
        print(f"[takeover-e2e] reveal is public ({sid[:16]}) — killing the taker "
              "before its leg-A claim")
        _kill(taker)

        _await_follow(standby, sid, "import")
        # Deterministically exercise the FOLLOW-RATCHET shape (state-matrix
        # audit V1-1): tick the follower until its chain watcher persists the
        # maker's reveal as `redeemed_b` on the taker record — the state a
        # takeover then inherits. Takeover fast-forward cannot remap it (its
        # conclusive target FundedB ranks BELOW RedeemedB), so pre-fix the
        # adopted record was undrivable AND unclaimable from here; the
        # FundedB|RedeemedB claim arm must finish it.
        ratcheted = False
        for _ in range(40):
            tick_all("ratchet", standby)
            s = swap_of(standby, sid)
            if s is not None and s["state"] == "redeemed_b":
                ratcheted = True
                break
            mine_and_sync(h, ep, eb)
        assert ratcheted, \
            f"follower never ratcheted to redeemed_b: {swap_of(standby, sid)}"
        standby.rpc("takeover", sid)
        assert swap_of(standby, sid).get("source") == "local", \
            "post-reveal takeover did not adopt"
        done = False
        for _ in range(40):
            tick_all("finish", standby, maker)
            s, m = swap_of(standby, sid), swap_of(maker, sid)
            if s and m and s["state"] == "completed" and m["state"] == "completed":
                done = True
                break
            mine_and_sync(h, ep, eb)
        assert done, (f"post-reveal takeover never completed: "
                      f"standby={swap_of(standby, sid)} maker={swap_of(maker, sid)}")
        post = swap_of(standby, sid)
        assert post["htlc_b_txid"] == pre_b, \
            "post-reveal standby re-funded leg B (double-fund!)"
        # The leg-A HTLC outpoint must be SPENT — the standby's claim, made
        # from the chain-visible secret alone.
        assert h.pocx.rpc("gettxout", post["htlc_a_txid"],
                          post.get("htlc_a_vout") or 0) is None, \
            f"leg-A HTLC still unspent — the standby never claimed it: {post}"
        print("[takeover-e2e] post-reveal taker takeover OK: adopted, claimed "
              "leg A from the chain-visible secret")
    finally:
        for p in (maker, taker, standby):
            try:
                p.stop()
            except Exception:  # noqa: BLE001
                pass
        relay.stop()


def scenario_taker_post_reveal_takeover_v2(h, ep, eb):
    """v2 twin of the post-reveal takeover: the maker's key-path redeem of
    leg B (revealing t) is on chain and the taker dies before claiming leg A.
    The follower ratchets the imported record to redeemed_b off the leg-B
    spend — a state a DRIVEN participant never writes (its claim goes
    signed → completed atomically) — so the takeover lands in the
    (participant, redeemed_b) drive arm (#211 follow-up), which must extract
    t from the chain and claim leg A without re-funding anything."""
    relay = NostrRelay(h.workdir)
    maker_bx, maker_bt = multi_urls(h, ep, eb, "alice_btcx", "alice_btc")
    taker_bx, taker_bt = multi_urls(h, ep, eb, "bob_btcx", "bob_btc")
    maker = Party("pvmk", h, h.workdir, "alice_btcx", "alice_btc",
                  nostr_relays=relay.ws_url, auto_fund=True, auto_init=True,
                  pocx_url=maker_bx, btc_url=maker_bt)
    taker = Party("pvtk", h, h.workdir, "bob_btcx", "bob_btc",
                  nostr_relays=relay.ws_url, auto_fund=True, auto_init=False,
                  pocx_url=taker_bx, btc_url=taker_bt)
    standby = Party("pvsb", h, h.workdir, "bob_btcx", "bob_btc",
                    nostr_relays=relay.ws_url, auto_fund=True, auto_init=False,
                    pocx_url=taker_bx, btc_url=taker_bt)
    try:
        relay.start()
        maker.start()
        taker.start()
        standby.start()
        mnemonic = taker.setup_seed()
        standby.setup_seed(mnemonic=mnemonic)

        _relay_handshake(h, maker, taker, "pact-htlc-v2", observers=(standby,))

        def taker_committed():
            # Chain probe, not the transient funding_b_broadcast flag (same
            # rationale as the rescue suite's committed_leg_b).
            t = swap_of(taker)
            if t is None or not t.get("funding_b_txid"):
                return False
            return h.btc.rpc("gettxout", t["funding_b_txid"],
                             t.get("funding_b_vout") or 0) is not None

        # Phase 1: drive BOTH sides until the taker's leg B is on the wire.
        sid = None
        for _ in range(60):
            tick_all("drive", maker, taker)
            tick_all("standby", standby)
            if taker_committed():
                sid = swap_of(taker)["swap_id"]
                break
            if handshake_done(maker, taker):
                mine_and_sync(h, ep, eb)
        assert sid, "taker never committed leg B"
        pre_b = swap_of(taker, sid)["funding_b_txid"]

        # Deflake (artifact gate, twin of the committed cell): before wedging,
        # wait until the taker's partial_sigs reached the maker (state signed)
        # and its Signed snapshot reached the standby (adaptor material
        # present) — published by the post-pass outbox flush of the taker's
        # final `tick` RPC, no further ticks needed. NO mining here keeps leg
        # B shallow so the maker cannot reveal while we wait. Time-bounded,
        # not tick-bounded (see the committed cell).
        settled = False
        for _ in range(60):
            tick_all("settle", maker)
            tick_all("standby", standby)
            m = swap_of(maker, sid)
            s = swap_of(standby, sid)
            if (m is not None
                    and m["state"] in ("signed", "redeemed_b", "completed")
                    and s is not None and s.get("adaptor_sig_a")):
                settled = True
                break
            time.sleep(0.5)
        assert settled, (f"relay artifacts never landed: maker={swap_of(maker, sid)} "
                         f"standby={swap_of(standby, sid)}")

        # Phase 2: the taker is WEDGED (no more ticks — a hung machine) while
        # the maker buries leg B and reveals t. A ticking v2 taker claims
        # leg A off the mempool reveal instantly (no depth gate), so wedging
        # it is what leaves the post-reveal window open for the kill.
        revealed = False
        for _ in range(60):
            tick_all("reveal", maker)
            tick_all("standby", standby)
            m = swap_of(maker, sid)
            if m is not None and m["state"] in ("redeemed_b", "completed"):
                revealed = True
                break
            mine_and_sync(h, ep, eb)
        assert revealed, f"maker never revealed: {swap_of(maker, sid)}"
        print(f"[takeover-e2e] v2 reveal is public ({sid[:16]}) — killing the "
              "taker before its leg-A claim")
        _kill(taker)

        _await_follow(standby, sid, "import")
        standby.rpc("takeover", sid)
        assert swap_of(standby, sid).get("source") == "local", \
            "v2 post-reveal takeover did not adopt"
        done = False
        for _ in range(40):
            tick_all("finish", standby, maker)
            s, m = swap_of(standby, sid), swap_of(maker, sid)
            if s and m and s["state"] == "completed" and m["state"] == "completed":
                done = True
                break
            mine_and_sync(h, ep, eb)
        assert done, (f"v2 post-reveal takeover never completed: "
                      f"standby={swap_of(standby, sid)} maker={swap_of(maker, sid)}")
        post = swap_of(standby, sid)
        assert post["funding_b_txid"] == pre_b, \
            "v2 post-reveal standby re-funded leg B (double-fund!)"
        # The leg-A funding outpoint must be SPENT — the standby's claim,
        # made from the chain-visible reveal alone.
        assert h.pocx.rpc("gettxout", post["funding_a_txid"],
                          post.get("funding_a_vout") or 0) is None, \
            f"leg-A funding still unspent — the standby never claimed it: {post}"
        print("[takeover-e2e] v2 post-reveal taker takeover OK: adopted at "
              "redeemed_b, claimed leg A from the chain-visible reveal")
    finally:
        for p in (maker, taker, standby):
            try:
                p.stop()
            except Exception:  # noqa: BLE001
                pass
        relay.stop()


def scenario_owner_returns_after_takeover_v1(h, ep, eb):
    """#201 headline: on resume, a DRIVEN swap must derive its true status
    from chain BEFORE driving. The owner dies at both-legs-funded, its warm
    standby takes over and COMPLETES the swap, then the owner's pactd
    restarts on its ORIGINAL datadir. Pre-fix the returned owner lingered at
    funded_a/funded_b forever (its FundedA/FundedB arms can't tell
    reorged-out from already-redeemed-by-our-standby) and past T1 armed a
    refund against the spent leg. Post-fix the resume reconcile maps the
    stale record to `completed` with ZERO broadcasts and no re-fund."""
    relay = NostrRelay(h.workdir)
    owner_bx, owner_bt = multi_urls(h, ep, eb, "alice_btcx", "alice_btc")
    taker_bx, taker_bt = multi_urls(h, ep, eb, "bob_btcx", "bob_btc")
    maker = Party("ormk", h, h.workdir, "alice_btcx", "alice_btc",
                  nostr_relays=relay.ws_url, auto_fund=True, auto_init=False,
                  pocx_url=owner_bx, btc_url=owner_bt)
    taker = Party("ortk", h, h.workdir, "bob_btcx", "bob_btc",
                  nostr_relays=relay.ws_url, auto_fund=True, auto_init=True,
                  pocx_url=taker_bx, btc_url=taker_bt)
    # Same seed + same node wallets as the owner, own data dir (own scope).
    standby = Party("orsb", h, h.workdir, "alice_btcx", "alice_btc",
                    nostr_relays=relay.ws_url, auto_fund=True, auto_init=False,
                    pocx_url=owner_bx, btc_url=owner_bt)
    try:
        relay.start()
        maker.start()
        taker.start()
        standby.start()
        mnemonic = maker.setup_seed()
        standby.setup_seed(mnemonic=mnemonic)

        _relay_handshake(h, maker, taker, "pact-htlc-v1", observers=(standby,))

        def both_funded():
            m, t = swap_of(maker), swap_of(taker)
            return (m is not None and m.get("htlc_a_txid")
                    and t is not None and t.get("htlc_b_txid"))

        sid = None
        for _ in range(60):
            tick_all("drive", maker, taker)
            tick_all("standby", standby)
            if both_funded():
                sid = swap_of(maker)["swap_id"]
                break
            if handshake_done(maker, taker):
                mine_and_sync(h, ep, eb)
        assert sid, "swap never reached both-legs-funded"
        pre_a = swap_of(maker, sid)["htlc_a_txid"]
        for _ in range(2):
            maker.rpc("tick")
            time.sleep(1)
        print(f"[takeover-e2e] both funded (A {pre_a[:16]}) — hard-killing the owner")
        _kill(maker)

        # The standby takes over and finishes the swap with the taker.
        standby.rpc("takeover", sid)
        done = False
        for _ in range(40):
            tick_all("finish", standby, taker)
            s, t = swap_of(standby, sid), swap_of(taker, sid)
            if s and t and s["state"] == "completed" and t["state"] == "completed":
                done = True
                break
            mine_and_sync(h, ep, eb)
        assert done, (f"standby takeover never completed: "
                      f"standby={swap_of(standby, sid)} taker={swap_of(taker, sid)}")
        standby_final = swap_of(standby, sid).get("final_txid")
        assert standby_final, "standby completed without a final_txid?"
        # Bury the settlement spends past the owner's confirmation targets so
        # the returning owner's depth-gated reconcile can conclude promptly.
        mine_and_sync(h, ep, eb, n=2)

        # HEADLINE: the owner's pactd RETURNS on its original datadir.
        print(f"[takeover-e2e] swap {sid[:16]} completed by the standby — "
              "restarting the owner's pactd on its old datadir")
        maker.stop()  # release the killed process's log handle (Windows)
        maker.start()
        owner_events = []
        reconciled = False
        for _ in range(20):
            owner_events += tick_all("owner-return", maker)
            rec = swap_of(maker, sid)
            if rec is not None and rec["state"] == "completed":
                reconciled = True
                break
            mine_and_sync(h, ep, eb)
        assert reconciled, (f"returned owner never reconciled its stale record "
                            f"to completed: {swap_of(maker, sid)}")
        assert "reconciled" in owner_events, \
            f"terminal must come from the reconcile pass, got: {owner_events}"
        # Zero broadcasts, no re-fund: the reconcile writes STATUS only.
        for bad in ("auto-fund", "auto-redeem", "auto-refund",
                    "funded-a", "funded-b"):
            assert bad not in owner_events, \
                f"returned owner broadcast on a settled swap: {owner_events}"
        post = swap_of(maker, sid)
        assert post["htlc_a_txid"] == pre_a, \
            f"returned owner re-funded leg A: {pre_a} -> {post['htlc_a_txid']}"
        assert post.get("final_txid") == standby_final, \
            (f"owner must adopt the standby's redeem as its settlement: "
             f"{post.get('final_txid')} != {standby_final}")
        print("[takeover-e2e] owner-returns v1 OK: stale record reconciled to "
              "completed from chain truth, zero broadcasts, no re-fund")
    finally:
        for p in (maker, taker, standby):
            try:
                p.stop()
            except Exception:  # noqa: BLE001
                pass
        relay.stop()


def scenario_owner_returns_after_takeover_v2(h, ep, eb):
    """v2 twin of the #201 owner-returns cell: the maker is held at `Signed`
    (btc=3 conf gate) with both legs committed, hard-killed, and its standby
    (same seed AND same wallets, so the cooperative-redeem payout is owned)
    takes over and completes by revealing t. The returned owner must
    reconcile its stale `signed` record to `completed` — zero broadcasts, no
    reveal, no re-fund."""
    relay = NostrRelay(h.workdir)
    owner_bx, owner_bt = multi_urls(h, ep, eb, "alice_btcx", "alice_btc")
    taker_bx, taker_bt = multi_urls(h, ep, eb, "bob_btcx", "bob_btc")
    maker = Party("o2mk", h, h.workdir, "alice_btcx", "alice_btc",
                  nostr_relays=relay.ws_url, auto_fund=True, auto_init=False,
                  coin_confs={"btc": 3}, pocx_url=owner_bx, btc_url=owner_bt)
    taker = Party("o2tk", h, h.workdir, "bob_btcx", "bob_btc",
                  nostr_relays=relay.ws_url, auto_fund=True, auto_init=True,
                  pocx_url=taker_bx, btc_url=taker_bt)
    standby = Party("o2sb", h, h.workdir, "alice_btcx", "alice_btc",
                    nostr_relays=relay.ws_url, auto_fund=True, auto_init=False,
                    coin_confs={"btc": 3}, pocx_url=owner_bx, btc_url=owner_bt)
    try:
        relay.start()
        maker.start()
        taker.start()
        standby.start()
        mnemonic = maker.setup_seed()
        standby.setup_seed(mnemonic=mnemonic)

        _relay_handshake(h, maker, taker, "pact-htlc-v2", observers=(standby,))

        # Drive until the maker is Signed with BOTH legs on the wire (the same
        # window trick as scenario_refund_only_takeover_v2: mining stops while
        # leg B is shallow so the Signed window stays observable).
        def leg_b_on_wire():
            t = swap_of(taker)
            return (t is not None and t.get("funding_b_txid") is not None
                    and h.btc.rpc("gettxout", t["funding_b_txid"],
                                  t.get("funding_b_vout") or 0) is not None)

        def signed_committed():
            m = swap_of(maker)
            return (m is not None
                    and m.get("state") in ("signed", "funded_a", "funded_b")
                    and m.get("funding_a_txid")
                    and leg_b_on_wire())

        sid = None
        for _ in range(60):
            tick_all("drive", maker, taker)
            tick_all("standby", standby)
            if signed_committed():
                sid = swap_of(maker)["swap_id"]
                break
            if handshake_done(maker, taker) and not leg_b_on_wire():
                mine_and_sync(h, ep, eb)
        assert sid, "maker never reached Signed with both legs committed"
        pre_a = swap_of(maker, sid)["funding_a_txid"]
        # Artifact gate (twin of the committed-taker cell): hold the kill until
        # the maker's Signed snapshot provably reached the standby — its
        # followed record carries the assembled adaptor material. A fixed
        # two-tick grace lost this race on a fast runner (standby adopted a
        # material-less record and looped on "no adaptor sig for leg B").
        # Time-bounded; nothing is mined, so the Signed window stays open.
        landed = False
        for _ in range(60):
            maker.rpc("tick")
            tick_all("standby", standby)
            s = swap_of(standby, sid)
            if s is not None and s.get("adaptor_sig_a"):
                landed = True
                break
            time.sleep(0.5)
        assert landed, (f"maker's Signed snapshot never reached the standby: "
                        f"standby={swap_of(standby, sid)}")
        print(f"[takeover-e2e] maker Signed (leg A {pre_a[:16]}) — killing the owner")
        _kill(maker)

        _await_follow(standby, sid, "import")
        standby.rpc("takeover", sid)
        assert swap_of(standby, sid).get("source") == "local", \
            "takeover did not adopt on the v2 standby"
        done = False
        for _ in range(40):
            tick_all("finish", standby, taker)
            s, t = swap_of(standby, sid), swap_of(taker, sid)
            if s and t and s["state"] == "completed" and t["state"] == "completed":
                done = True
                break
            mine_and_sync(h, ep, eb)
        assert done, (f"v2 standby takeover never completed: "
                      f"standby={swap_of(standby, sid)} taker={swap_of(taker, sid)}")
        standby_final_b = swap_of(standby, sid).get("final_txid_b")
        assert standby_final_b, "standby completed without a final_txid_b?"
        mine_and_sync(h, ep, eb, n=3)

        # HEADLINE: the owner returns on its original datadir.
        print(f"[takeover-e2e] v2 swap {sid[:16]} completed by the standby — "
              "restarting the owner's pactd on its old datadir")
        maker.stop()  # release the killed process's log handle (Windows)
        maker.start()
        owner_events = []
        reconciled = False
        for _ in range(20):
            owner_events += tick_all("owner-return", maker)
            rec = swap_of(maker, sid)
            if rec is not None and rec["state"] == "completed":
                reconciled = True
                break
            mine_and_sync(h, ep, eb)
        assert reconciled, (f"returned v2 owner never reconciled its stale "
                            f"record to completed: {swap_of(maker, sid)}")
        assert "reconciled" in owner_events, \
            f"terminal must come from the reconcile pass, got: {owner_events}"
        for bad in ("adaptor-fund-b", "adaptor-redeem-b", "adaptor-redeem-a",
                    "adaptor-refund-a", "adaptor-refund-b", "adaptor-build-b"):
            assert bad not in owner_events, \
                f"returned v2 owner acted on a settled swap: {owner_events}"
        post = swap_of(maker, sid)
        assert post["funding_a_txid"] == pre_a, \
            f"returned owner re-funded leg A: {pre_a} -> {post['funding_a_txid']}"
        assert post.get("final_txid_b") == standby_final_b, \
            (f"owner must adopt the standby's reveal as its settlement: "
             f"{post.get('final_txid_b')} != {standby_final_b}")
        print("[takeover-e2e] owner-returns v2 OK: stale record reconciled to "
              "completed from chain truth, zero broadcasts, no re-fund")
    finally:
        for p in (maker, taker, standby):
            try:
                p.stop()
            except Exception:  # noqa: BLE001
                pass
        relay.stop()


def _takeover_after_counterparty_refund(h, ep, eb, dead, protocol="pact-htlc-v1"):
    """One leg already REFUNDED by the counterparty, ours still locked, and
    only then the takeover. `dead` is the side whose machine fell out with
    both legs funded: "maker" (its leg A stays locked while the taker reclaims
    leg B after T2) or "taker" (its leg B stays locked while the maker, back
    after T1, reclaims leg A).

    The standby FOLLOWS the whole time, and a followed record shows `refunded`
    as soon as EITHER leg is refunded. The takeover must still resume from the
    chain — our own leg is locked and past its timelock — and reclaim it on
    the original funding. An adopted record left at the display's `refunded`
    has no refund of its own to watch and would never broadcast one."""
    relay = NostrRelay(h.workdir)
    maker_bx, maker_bt = multi_urls(h, ep, eb, "alice_btcx", "alice_btc")
    taker_bx, taker_bt = multi_urls(h, ep, eb, "bob_btcx", "bob_btc")
    dead_is_maker = dead == "maker"
    v2 = protocol == "pact-htlc-v2"
    tag = ("rm" if dead_is_maker else "rt") + ("2" if v2 else "")
    ptr = "funding" if v2 else "htlc"  # the records' funding-pointer prefix
    maker = Party(f"{tag}mk", h, h.workdir, "alice_btcx", "alice_btc",
                  nostr_relays=relay.ws_url, auto_fund=True,
                  auto_init=not dead_is_maker,
                  pocx_url=maker_bx, btc_url=maker_bt)
    taker = Party(f"{tag}tk", h, h.workdir, "bob_btcx", "bob_btc",
                  nostr_relays=relay.ws_url, auto_fund=True,
                  auto_init=dead_is_maker,
                  pocx_url=taker_bx, btc_url=taker_bt)
    if dead_is_maker:
        standby = Party(f"{tag}sb", h, h.workdir, "alice_btcx", "alice_btc",
                        nostr_relays=relay.ws_url, auto_fund=True, auto_init=False,
                        pocx_url=maker_bx, btc_url=maker_bt)
        victim, survivor = maker, taker
    else:
        standby = Party(f"{tag}sb", h, h.workdir, "bob_btcx", "bob_btc",
                        nostr_relays=relay.ws_url, auto_fund=True, auto_init=False,
                        pocx_url=taker_bx, btc_url=taker_bt)
        victim, survivor = taker, maker
    # Our own leg (the one the standby must reclaim) and the counterparty's.
    own_leg, own_node = ("a", h.pocx) if dead_is_maker else ("b", h.btc)
    try:
        relay.start()
        maker.start()
        taker.start()
        standby.start()
        mnemonic = victim.setup_seed()
        standby.setup_seed(mnemonic=mnemonic)

        _relay_handshake(h, maker, taker, protocol, observers=(standby,))

        def leg_b_on_wire():
            t = swap_of(taker)
            return (t is not None and t.get(f"{ptr}_b_txid") is not None
                    and h.btc.rpc("gettxout", t[f"{ptr}_b_txid"],
                                  t.get(f"{ptr}_b_vout") or 0) is not None)

        def both_funded():
            m = swap_of(maker)
            return m is not None and m.get(f"{ptr}_a_txid") and leg_b_on_wire()

        sid = None
        for _ in range(60):
            tick_all("drive", maker, taker)
            tick_all("standby", standby)
            if both_funded():
                sid = swap_of(victim)["swap_id"]
                break
            # Mining stops once leg B is on the wire: held at 0-conf, the maker
            # cannot claim it, so nothing is revealed before the kill.
            if handshake_done(maker, taker) and not leg_b_on_wire():
                mine_and_sync(h, ep, eb)
        assert sid, "swap never reached both-legs-funded"
        pre = swap_of(victim, sid)
        own_txid = pre[f"{ptr}_{own_leg}_txid"]
        own_vout = pre[f"{ptr}_{own_leg}_vout"]
        # Leg B is still unmined: the maker has revealed nothing. Both the
        # victim and (for a dead taker) the maker now go dark.
        _await_follow(standby, sid, "import", others=(victim,))
        print(f"[takeover-e2e] both legs funded — hard-killing the {dead} "
              f"(own leg {own_leg.upper()} {own_txid[:16]})")
        _kill(victim)

        # The counterparty reclaims ITS leg: the taker after T2 (2h), the maker
        # after T1 (4h; it was away, so it never revealed). Nobody drives ours.
        h.advance_time((3 if dead_is_maker else 5) * 3600)
        mine_and_sync(h, ep, eb)
        reclaimed = False
        for _ in range(40):
            tick_all("counterparty-refund", survivor)
            mine_and_sync(h, ep, eb)
            c = swap_of(survivor, sid)
            if c is not None and c["state"] == "refunded":
                reclaimed = True
                break
        assert reclaimed, f"counterparty never refunded: {swap_of(survivor, sid)}"
        mine_and_sync(h, ep, eb, n=3)
        assert own_node.rpc("gettxout", own_txid, own_vout) is not None, \
            "our leg must still be locked — nobody was driving it"

        # The follower's display reaches `refunded` off the counterparty's leg.
        shown = None
        for _ in range(30):
            tick_all("follow", standby)
            shown = swap_of(standby, sid)
            if shown is not None and shown["state"] == "refunded":
                break
            time.sleep(0.5)
        assert shown is not None and shown["state"] == "refunded" \
            and shown.get("source") == "foreign", \
            f"follower should show refunded while still following: {shown}"

        standby.rpc("takeover", sid)
        assert swap_of(standby, sid).get("source") == "local", "takeover did not adopt"

        # Past our own timelock too (T1 for the maker's leg A).
        h.advance_time(2 * 3600)
        events = []
        done = False
        for _ in range(40):
            events += tick_all("reclaim", standby)
            mine_and_sync(h, ep, eb)
            s = swap_of(standby, sid)
            spent = own_node.rpc("gettxout", own_txid, own_vout) is None
            if (spent and s is not None and s["state"] == "refunded"
                    and s.get(f"final_txid_{own_leg}" if v2 else "final_txid")):
                done = True
                break
        assert done, (f"standby never reclaimed its own leg {own_leg.upper()} after "
                      f"the takeover: {swap_of(standby, sid)} events={events[-12:]}")
        assert swap_of(standby, sid)[f"{ptr}_{own_leg}_txid"] == own_txid, \
            "standby re-funded its leg (double-fund!)"
        print(f"[takeover-e2e] takeover after the counterparty's refund OK ({dead} "
              f"side, {protocol}): own leg {own_leg.upper()} reclaimed on the original funding")
    finally:
        for p in (maker, taker, standby):
            try:
                p.stop()
            except Exception:  # noqa: BLE001
                pass
        relay.stop()


def scenario_maker_takeover_after_taker_refund_v1(h, ep, eb):
    _takeover_after_counterparty_refund(h, ep, eb, "maker")


def scenario_taker_takeover_after_maker_refund_v1(h, ep, eb):
    _takeover_after_counterparty_refund(h, ep, eb, "taker")


def scenario_maker_takeover_after_taker_refund_v2(h, ep, eb):
    _takeover_after_counterparty_refund(h, ep, eb, "maker", "pact-htlc-v2")


def scenario_taker_takeover_after_maker_refund_v2(h, ep, eb):
    _takeover_after_counterparty_refund(h, ep, eb, "taker", "pact-htlc-v2")


class RefundOnlyTakeoverV2(_FollowScenario):
    scenario = staticmethod(scenario_refund_only_takeover_v2)


class HotStandbyTakeoverV1(_FollowScenario):
    scenario = staticmethod(scenario_hot_standby_takeover_v1)


class TakerHotStandbyV1(_FollowScenario):
    scenario = staticmethod(scenario_taker_hot_standby_v1)


class TakerCommittedTakeoverV2(_FollowScenario):
    scenario = staticmethod(scenario_taker_committed_takeover_v2)


class PrefundTakeoverAbortsBlind(_FollowScenario):
    scenario = staticmethod(scenario_prefund_takeover_aborts_blind)


class PrefundTakeoverFundsProvable(_FollowScenario):
    scenario = staticmethod(scenario_prefund_takeover_funds_provable)


class TakerPostRevealTakeoverV1(_FollowScenario):
    scenario = staticmethod(scenario_taker_post_reveal_takeover_v1)


class TakerPostRevealTakeoverV2(_FollowScenario):
    scenario = staticmethod(scenario_taker_post_reveal_takeover_v2)


class OwnerReturnsAfterTakeoverV1(_FollowScenario):
    scenario = staticmethod(scenario_owner_returns_after_takeover_v1)


class OwnerReturnsAfterTakeoverV2(_FollowScenario):
    scenario = staticmethod(scenario_owner_returns_after_takeover_v2)


class MakerTakeoverAfterTakerRefundV1(_FollowScenario):
    scenario = staticmethod(scenario_maker_takeover_after_taker_refund_v1)


class TakerTakeoverAfterMakerRefundV1(_FollowScenario):
    scenario = staticmethod(scenario_taker_takeover_after_maker_refund_v1)


class MakerTakeoverAfterTakerRefundV2(_FollowScenario):
    scenario = staticmethod(scenario_maker_takeover_after_taker_refund_v2)


class TakerTakeoverAfterMakerRefundV2(_FollowScenario):
    scenario = staticmethod(scenario_taker_takeover_after_maker_refund_v2)


SCENARIOS = [
    RefundOnlyTakeoverV2,
    HotStandbyTakeoverV1,
    TakerHotStandbyV1,
    TakerCommittedTakeoverV2,
    PrefundTakeoverAbortsBlind,
    PrefundTakeoverFundsProvable,
    TakerPostRevealTakeoverV1,
    TakerPostRevealTakeoverV2,
    OwnerReturnsAfterTakeoverV1,
    OwnerReturnsAfterTakeoverV2,
    MakerTakeoverAfterTakerRefundV1,
    TakerTakeoverAfterMakerRefundV1,
    MakerTakeoverAfterTakerRefundV2,
    TakerTakeoverAfterMakerRefundV2,
]


if __name__ == "__main__":
    run_scenarios(SCENARIOS)
