#!/usr/bin/env python3
"""v1 HTLC end-to-end scenarios on regtest — the former test_swap_e2e.py
monolith minus the rescue matrix (tests/swap_v1_rescue.py). Scenario bodies
are verbatim; each class wrapper runs one scenario on its own fresh cached
stack (framework/testbase.py, plan section 2.3).

Run:  python tests/swap_v1.py [--filter SUBSTR] [--keep] [--no-build]
"""

import json
import os
import sys
import time

sys.path.insert(0, os.path.normpath(
    os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")))

from framework import binaries  # noqa: E402
from framework.daemon import Party  # noqa: E402
from framework.services import Corkboard, NostrRelay  # noqa: E402
from framework.testbase import PactTestFramework, run_scenarios  # noqa: E402
from framework.util import (  # noqa: E402
    FEE_SLACK,
    GET_BTC,
    GIVE_POCX,
    assert_htlc_spent,
    balances,
    drive_until,
    expect_fail,
    handshake_and_fund,
    handshake_done,
    load_msg,
    msg,
    outpoint_from,
    regtest_timelocks,
    save_msg,
    swap_id_from,
    wait_until,
)


def test_complete_swap(h, late_refund=False, recovery=None):
    """Happy path, fully manual: the Phase 1 definition of done.
    Each party runs its own pactd; pact-cli drives it (bitcoin-cli style)."""
    alice = Party("alice", h, h.workdir, "alice_btcx", "alice_btc",
                  coin_confs={"btc": 3} if recovery == "shallow" else None).start()
    bob = Party("bob", h, h.workdir, "bob_btcx", "bob_btc").start()
    try:
        before = balances(h)

        sid, m_funded_a, m_funded_b = handshake_and_fund(h, alice, bob, "01")
        if recovery == "shallow":
            h.btc.generate(2, "bob_btc")
        alice.cli("recv", "--in", m_funded_b)
        alice.cli("redeem", "--swap", sid)          # reveals s on the BTC chain
        if recovery:
            from framework.settlement import settlement_case
            settlement_case(h, alice, bob, sid, False, recovery)
            return
        h.btc.generate(1, "bob_btc")
        if late_refund:
            import sqlite3
            h.advance_time(8 * 3600)
            alice.cli("refund", "--swap", sid)
            h.pocx.generate(1, "alice_btcx")
            expect_fail(bob, "already refunded leg A", "redeem", "--swap", sid)
            assert bob.rpc("listswaps")[0]["state"] != "completed"
            # Simulate the crash window after refund relay but before clearing its marker.
            with sqlite3.connect(os.path.join(alice.data_dir, "pact.sqlite")) as db:
                db.execute("INSERT OR REPLACE INTO meta(key,value) VALUES (?, 'refund')", (f"claim_pending:{sid}",))
            alice.tick()
            with sqlite3.connect(os.path.join(alice.data_dir, "pact.sqlite")) as db:
                assert db.execute("SELECT value FROM meta WHERE key=?", (f"claim_pending:{sid}",)).fetchone() is None
            for _ in range(2):
                assert not any(e["action"] == "claim-rebroadcast" for e in bob.tick())
            lost = bob.rpc("listswaps")[0]
            assert lost["state"] == "refunded", lost
            assert lost["settled"] and lost["settlement_loss"], lost
            assert all(lost.get(key) is None for key in ['final_txid', 'final_tx_hex']), lost
            print("[e2e] late losing claim stayed out of Completed; refund retry used chain A")
            return
        bob.cli("redeem", "--swap", sid)            # engine extracted s from chain B
        h.pocx.generate(1, "alice_btcx")

        assert_htlc_spent(h.pocx, m_funded_a, "chain-A")
        assert_htlc_spent(h.btc, m_funded_b, "chain-B")

        after = balances(h)
        assert after["bob_btcx"] >= float(GIVE_POCX) - FEE_SLACK, \
            f"Bob did not receive POCX: {after}"
        assert after["alice_btc"] >= float(GET_BTC) - FEE_SLACK, \
            f"Alice did not receive BTC: {after}"
        assert after["alice_btcx"] <= before["alice_btcx"] - float(GIVE_POCX) + 10 * 3, \
            f"Alice's POCX did not decrease plausibly: {after}"
        print("[e2e] complete-swap scenario OK")
    finally:
        alice.stop()
        bob.stop()


def test_refund(h):
    """Manual refund path + negative safety checks."""
    alice = Party("alice2", h, h.workdir, "alice_btcx", "alice_btc").start()
    bob = Party("bob2", h, h.workdir, "bob_btcx", "bob_btc").start()
    try:
        before = balances(h)

        sid, m_funded_a, m_funded_b = handshake_and_fund(h, alice, bob, "11")

        # Premature refunds must be rejected (MTP < T2 < T1).
        expect_fail(bob, "premature Bob refund", "refund", "--swap", sid)
        expect_fail(alice, "premature Alice refund", "refund", "--swap", sid)

        # Alice goes silent. Push both chains' MTP past T1 (> T2 too).
        h.advance_time(5 * 3600)

        # §7.4 reveal deadline: with MTP past T2, redeeming would risk both
        # legs — the engine must refuse even though the HTLC is still there.
        # (Alice never received funded_b, so first deliver it to set FundedB.)
        alice.cli("recv", "--in", m_funded_b)
        expect_fail(alice, "late Alice redeem past T2", "redeem", "--swap", sid)

        bob.cli("refund", "--swap", sid)     # valid once MTP >= T2
        h.btc.generate(1, "bob_btc")
        alice.cli("refund", "--swap", sid)   # valid once MTP >= T1
        h.pocx.generate(1, "alice_btcx")

        assert_htlc_spent(h.pocx, m_funded_a, "chain-A")
        assert_htlc_spent(h.btc, m_funded_b, "chain-B")

        after = balances(h)
        # Mining rewards accrue to alice_btcx/bob_btc, so check the *other*
        # side of each leg: nobody ended up with counterparty funds.
        assert after["bob_btcx"] <= before["bob_btcx"] + FEE_SLACK, \
            f"Bob must not gain POCX in refund scenario: {after}"
        assert after["alice_btc"] <= before["alice_btc"] + FEE_SLACK, \
            f"Alice must not gain BTC in refund scenario: {after}"
        print("[e2e] refund scenario OK")
    finally:
        alice.stop()
        bob.stop()


def test_daemon_autopilot_swap(h):
    """Alice runs entirely through pactd's JSON-RPC API (with duplicated
    backends to exercise the spec §10 multi-backend path); redeems on both
    sides happen via the scheduler, with an RBF fee-bump while Alice's
    redeem sits unconfirmed."""
    alice = Party("alice3", h, h.workdir, "alice_btcx", "alice_btc",
                  duplicate_backends=True).start()
    bob = Party("bob3", h, h.workdir, "bob_btcx", "bob_btc").start()
    try:
        before = balances(h)

        t2, t1 = regtest_timelocks(h)
        m_init = msg(h.workdir, "21_init.json")
        m_accept = msg(h.workdir, "22_accept.json")
        m_funded_a = msg(h.workdir, "23_funded_a.json")
        m_funded_b = msg(h.workdir, "24_funded_b.json")

        # Auth: a request with no/invalid cookie must be rejected (401).
        try:
            alice.rpc("listswaps", auth=False)
            raise AssertionError("API accepted a request without auth")
        except RuntimeError as exc:
            assert "401" in str(exc), f"expected 401, got: {exc}"
            print("[e2e] correctly rejected: JSON-RPC call without cookie")

        # Wallet RPCs: balance, fresh address, send (self-send).
        balance = alice.rpc("getbalance", "btcx")["balance_sat"]
        assert balance > 0, f"alice should have POCX: {balance}"
        addr = alice.rpc("getnewaddress", "btcx")["address"]
        assert addr.startswith("rpocx1"), f"unexpected address: {addr}"
        r = alice.rpc("sendtoaddress", "btcx", addr, "1.0")
        assert len(r["txid"]) == 64, f"send failed: {r}"
        # Wrong-chain address must be refused before money moves.
        btc_addr = alice.rpc("getnewaddress", "btc")["address"]
        try:
            alice.rpc("sendtoaddress", "btcx", btc_addr, "1.0")
            raise AssertionError("sent POCX to a BTC address")
        except RuntimeError:
            pass
        print("[e2e] wallet RPCs OK (balance/receive/send + chain guard)")

        r = alice.rpc("offer", f"btcx:{GIVE_POCX}", f"btc:{GET_BTC}", t1, t2)
        sid = r["record"]["swap_id"]
        save_msg(m_init, r["envelope"])

        bob.cli("accept", "--in", m_init, "--out", m_accept)
        alice.rpc("recv", load_msg(m_accept))

        r = alice.rpc("fund", sid)
        save_msg(m_funded_a, r["envelope"])
        h.pocx.generate(1, "alice_btcx")

        bob.cli("recv", "--in", m_funded_a)
        bob.cli("fund", "--swap", sid, "--out", m_funded_b)
        h.btc.generate(1, "bob_btc")
        alice.rpc("recv", load_msg(m_funded_b))

        # Alice's scheduler auto-redeems chain B.
        events = alice.tick()
        assert any(e["action"] == "auto-redeem" for e in events), f"no auto-redeem: {events}"

        # The redeem went out at the 1 sat/vB fallback; raise the market (regtest
        # has none) so the next scheduler pass sees it under-priced and RBF-bumps.
        alice.rpc("_settestfeerate", 10)

        # While the redeem sits unconfirmed, the next pass must RBF-bump it.
        events = alice.tick()
        assert any(e["action"] == "fee-bump" for e in events), f"no fee-bump: {events}"
        h.btc.generate(1, "bob_btc")

        # Bob's scheduler pass: detects s on chain B, redeems chain A.
        events = bob.tick()
        assert any(e["action"] == "auto-redeem" for e in events), f"no auto-redeem: {events}"
        h.pocx.generate(1, "alice_btcx")

        # Alice's next pass books the swap as completed.
        events = alice.tick()
        assert any(e["action"] == "completed" for e in events), f"no completed: {events}"
        state = alice.rpc("getswap", sid)["state"]
        assert state == "completed", f"alice state {state}"
        # Alice completed at n_b depth — that IS her settled latch.
        assert alice.rpc("getswap", sid)["settled"] is True

        # Settled latch (2026-08-28 scheduler-stall fix): Bob's chain-A redeem
        # is watched (nurse + progress line) only until it is n_a-deep; then the
        # tick reports settlement (nurse or reconcile), the flag persists, and the swap drops out
        # of swapprogress — no chain round-trip for it ever again.
        rec = bob.rpc("getswap", sid)
        assert rec["settled"] is False, rec
        h.pocx.generate(rec["n_a"], "alice_btcx")
        drive_until(bob, lambda evs: any(e["action"] in ("settled", "reconciled") for e in evs), tries=3)
        assert bob.rpc("getswap", sid)["settled"] is True
        events = bob.tick()
        assert not any(e["swap_id"] == sid for e in events), f"settled swap still ticking: {events}"
        assert all(p["swap_id"] != sid for p in bob.rpc("swapprogress")), \
            "settled swap still has a progress line"

        assert_htlc_spent(h.pocx, m_funded_a, "chain-A")
        assert_htlc_spent(h.btc, m_funded_b, "chain-B")
        after = balances(h)
        assert after["bob_btcx"] >= before["bob_btcx"] + float(GIVE_POCX) - FEE_SLACK
        assert after["alice_btc"] >= before["alice_btc"] + float(GET_BTC) - FEE_SLACK
        print("[e2e] daemon-autopilot swap scenario OK")
    finally:
        alice.stop()
        bob.stop()


def test_daemon_autopilot_refund(h):
    """Both parties go OFFLINE after funding; when their schedulers return after
    the timelocks, each reclaims its own leg — the roadmap's refund-UX
    requirement. NOTE: funding is chain-watched, so an *online* initiator would
    correctly COMPLETE the swap once it sees chain B funded (covered by the
    autopilot *swap* test). "Walking away" therefore means offline here: we do
    NOT tick through the completion window, only after the timelocks pass."""
    alice = Party("alice4", h, h.workdir, "alice_btcx", "alice_btc").start()
    bob = Party("bob4", h, h.workdir, "bob_btcx", "bob_btc").start()
    try:
        before = balances(h)

        sid, m_funded_a, m_funded_b = handshake_and_fund(h, alice, bob, "31")

        # Simulate both offline through the completion window: jump past the
        # timelocks WITHOUT ticking, then let each scheduler reclaim its leg.
        h.advance_time(5 * 3600)

        events = bob.tick()
        assert any(e["action"] == "auto-refund" for e in events), f"bob: {events}"
        events = alice.tick()
        assert any(e["action"] == "auto-refund" for e in events), f"alice: {events}"
        h.btc.generate(1, "bob_btc")
        h.pocx.generate(1, "alice_btcx")

        # Settled latch, refund twin: each side's refund is watched until it is
        # its leg's depth deep (bob: leg B / n_b, alice: leg A / n_a), then the
        # watch retires for good.
        for party, node, wallet, depth in ((bob, h.btc, "bob_btc", "n_b"),
                                           (alice, h.pocx, "alice_btcx", "n_a")):
            rec = party.rpc("getswap", sid)
            assert rec["state"] == "refunded", rec["state"]
            node.generate(rec[depth], wallet)
            drive_until(party, lambda evs: any(e["action"] in ("settled", "reconciled") for e in evs),
                        tries=3)
            assert party.rpc("getswap", sid)["settled"] is True
            assert all(p["swap_id"] != sid for p in party.rpc("swapprogress")), \
                f"{party.name}: settled refund still has a progress line"

        assert_htlc_spent(h.pocx, m_funded_a, "chain-A")
        assert_htlc_spent(h.btc, m_funded_b, "chain-B")
        after = balances(h)
        assert after["bob_btcx"] <= before["bob_btcx"] + FEE_SLACK
        assert after["alice_btc"] <= before["alice_btc"] + FEE_SLACK
        print("[e2e] daemon-autopilot refund scenario OK")
    finally:
        alice.stop()
        bob.stop()


def test_refund_survives_other_chain_outage(h):
    """Security review 2026-09-09 #9: the initiator's T1 refund of leg A needs
    ONLY chain A. With chain B's backend down, the tick used to error before
    reaching the refund (the redeem-side queries came first); now the redeem
    side is isolated and the due refund still fires."""
    alice = Party("alice-oc", h, h.workdir, "alice_btcx", "alice_btc").start()
    bob = Party("bob-oc", h, h.workdir, "bob_btcx", "bob_btc").start()
    try:
        sid, m_funded_a, _m_funded_b = handshake_and_fund(h, alice, bob, "oc")
        # Both offline through the completion window; the timelocks pass.
        h.advance_time(5 * 3600)
        # Chain B goes dark for good. Alice's leg lives on chain A.
        h.btc.stop()
        events = alice.tick()
        assert any(e["action"] == "auto-refund" for e in events), f"alice: {events}"
        assert alice.rpc("getswap", sid)["state"] == "refunded"
        h.pocx.generate(1, "alice_btcx")
        assert_htlc_spent(h.pocx, m_funded_a, "chain-A")
        print("[e2e] leg-A refund fired with chain B unreachable")
    finally:
        alice.stop()
        bob.stop()


def test_v1_swap_ltc_leg_b(h):
    """v1 swap with LITECOIND as leg B. Litecoin Core (0.21, a pre-25 fork)
    rejects the `minconf` option that hard-P2's confirmed-only `send` relies
    on ("Unexpected key minconf") — Bob's leg-B funding must fall back to
    picking confirmed inputs itself and the swap must complete. Before the
    fallback (2026-09-10) every v1 funding on LTC failed at this step.
    Requires Harness(with_ltc=True)."""
    assert h.ltc is not None, "this test needs Harness(with_ltc=True)"
    h.ltc.create_wallet("alice_ltc")
    h.ltc.create_wallet("bob_ltc")
    h.ltc.generate(110, "bob_ltc")  # >100 for coinbase maturity

    alice = Party("v1ltc-alice", h, h.workdir, "alice_btcx", "alice_btc",
                  extra_coins=[("ltc", h.ltc.rpc_url(wallet="alice_ltc"))]).start()
    bob = Party("v1ltc-bob", h, h.workdir, "bob_btcx", "bob_btc",
                extra_coins=[("ltc", h.ltc.rpc_url(wallet="bob_ltc"))]).start()
    try:
        t2, t1 = regtest_timelocks(h)
        m_init = msg(h.workdir, "ltc_init.json")
        m_accept = msg(h.workdir, "ltc_accept.json")
        m_funded_a = msg(h.workdir, "ltc_funded_a.json")
        m_funded_b = msg(h.workdir, "ltc_funded_b.json")
        alice.cli("offer", "--give", f"btcx:{GIVE_POCX}", "--get", "ltc:0.5",
                  "--t1", str(t1), "--t2", str(t2), "--out", m_init)
        sid = swap_id_from(m_init)
        bob.cli("accept", "--in", m_init, "--out", m_accept)
        alice.cli("recv", "--in", m_accept)
        alice.cli("fund", "--swap", sid, "--out", m_funded_a)
        h.pocx.generate(1, "alice_btcx")
        bob.cli("recv", "--in", m_funded_a)
        # litecoind: `send` rejects minconf → the confirmed-input fallback.
        bob.cli("fund", "--swap", sid, "--out", m_funded_b)
        h.ltc.generate(1, "bob_ltc")
        alice.cli("recv", "--in", m_funded_b)

        alice.cli("redeem", "--swap", sid)          # reveals s on LTC
        h.ltc.generate(1, "bob_ltc")
        bob.cli("redeem", "--swap", sid)            # extracts s, claims PoCX
        h.pocx.generate(1, "alice_btcx")
        assert_htlc_spent(h.pocx, m_funded_a, "chain-A")
        assert_htlc_spent(h.ltc, m_funded_b, "chain-B (LTC)")
        print("[e2e] v1 swap with LTC leg B OK (confirmed-input fallback on litecoind)")
    finally:
        alice.stop()
        bob.stop()


def test_coin_fingerprint_mismatch(h):
    """Two clients that define a coin differently must refuse each other
    BEFORE any funds move. Alice and Bob both add the user coin `ltcu` (the
    LTC node under another id); Bob's pack declares a lock-time skew Alice's
    does not, so their fingerprints differ and Bob rejects Alice's init.
    Carol holds Alice's exact pack and accepts the same init.
    Handshake only — no funds move. Requires Harness(with_ltc=True)."""
    assert h.ltc is not None, "this test needs Harness(with_ltc=True)"
    h.ltc.create_wallet("alice_ltc")
    h.ltc.create_wallet("bob_ltc")
    ltc_pack = open(os.path.join(binaries.REPO_DIR, "coins", "ltc", "coin.toml"),
                    encoding="utf-8").read().replace('coin_id = "ltc"', 'coin_id = "ltcu"')
    assert "[regtest]" in ltc_pack

    def packs_dir(name, body):
        root = os.path.join(h.workdir, f"fp-coins-{name}")
        os.makedirs(os.path.join(root, "ltcu"))
        with open(os.path.join(root, "ltcu", "coin.toml"), "w", encoding="utf-8") as f:
            f.write(body)
        return root

    same = packs_dir("same", ltc_pack)
    skewed = packs_dir("skewed", ltc_pack.replace(
        "[regtest]", "[regtest]\nlocktime_skew_secs = 7200"))
    alice = Party("fp-alice", h, h.workdir, "alice_btcx", "alice_btc", coins_dir=same,
                  extra_coins=[("ltcu", h.ltc.rpc_url(wallet="alice_ltc"))]).start()
    bob = Party("fp-bob", h, h.workdir, "bob_btcx", "bob_btc", coins_dir=skewed,
                extra_coins=[("ltcu", h.ltc.rpc_url(wallet="bob_ltc"))]).start()
    carol = Party("fp-carol", h, h.workdir, "bob_btcx", "bob_btc", coins_dir=same,
                  extra_coins=[("ltcu", h.ltc.rpc_url(wallet="bob_ltc"))]).start()
    try:
        fp = lambda p: {c["id"]: c for c in p.rpc("listcoins")["coins"]}["ltcu"]["fingerprint"]
        assert fp(alice) == fp(carol) != fp(bob), (fp(alice), fp(bob), fp(carol))

        t2, t1 = regtest_timelocks(h)
        m_init = msg(h.workdir, "fp_init.json")
        alice.cli("offer", "--give", f"btcx:{GIVE_POCX}", "--get", "ltcu:0.5",
                  "--t1", str(t1), "--t2", str(t2), "--out", m_init)
        try:
            bob.cli("accept", "--in", m_init, "--out", msg(h.workdir, "fp_accept_bob.json"))
            raise AssertionError("accept succeeded across differing coin definitions")
        except RuntimeError as exc:
            assert "defined differently" in str(exc), exc
            print("[e2e] correctly rejected: coin fingerprint mismatch")
        carol.cli("accept", "--in", m_init, "--out", msg(h.workdir, "fp_accept_carol.json"))
        print("[e2e] matching coin fingerprint accepted")
    finally:
        alice.stop()
        bob.stop()
        carol.stop()


def test_chain_watched_funding(h):
    """The `funded` relay messages never arrive after the handshake, yet the
    swap completes — driven entirely by chain-watched funding detection in
    tick(): each leg is discovered on-chain by its derivable HTLC script. This
    is the robustness guarantee: no single post-init message is load-bearing."""
    alice = Party("alicecw", h, h.workdir, "alice_btcx", "alice_btc").start()  # initiator
    bob = Party("bobcw", h, h.workdir, "bob_btcx", "bob_btc").start()          # participant
    try:
        before = balances(h)
        t2, t1 = regtest_timelocks(h)
        m_init = msg(h.workdir, "cw_init.json")
        m_accept = msg(h.workdir, "cw_accept.json")
        # funded_* envelopes are written but NEVER delivered to the counterparty.
        m_dump_a = msg(h.workdir, "cw_funded_a.json")
        m_dump_b = msg(h.workdir, "cw_funded_b.json")

        # Handshake (init/accept) only.
        alice.cli("offer", "--give", f"btcx:{GIVE_POCX}", "--get", f"btc:{GET_BTC}",
                  "--t1", str(t1), "--t2", str(t2), "--out", m_init)
        sid = swap_id_from(m_init)
        bob.cli("accept", "--in", m_init, "--out", m_accept)
        alice.cli("recv", "--in", m_accept)

        # Alice funds chain A; her funded_a message is NEVER given to Bob.
        alice.cli("fund", "--swap", sid, "--out", m_dump_a)
        h.pocx.generate(1, "alice_btcx")

        # Bob discovers chain A by its script (no message) → FundedA, then funds
        # chain B; his funded_b message is NEVER given to Alice.
        drive_until(bob, lambda evs: any(e["action"] == "funded-a" for e in evs))
        bob.cli("fund", "--swap", sid, "--out", m_dump_b)
        h.btc.generate(1, "bob_btc")

        # Alice discovers chain B by its script and auto-redeems (revealing s);
        # she may tick once for funded-b then again for the redeem.
        drive_until(alice, lambda evs: any(e["action"] == "auto-redeem" for e in evs))
        h.btc.generate(1, "bob_btc")  # confirm Alice's chain-B redeem (reveal)

        # Bob extracts the preimage from chain B and redeems chain A.
        drive_until(bob, lambda evs: any(e["action"] == "auto-redeem" for e in evs))
        h.pocx.generate(1, "alice_btcx")

        # Completed (not refunded): both HTLCs spent and Bob received POCX.
        assert_htlc_spent(h.pocx, m_dump_a, "chain-A")
        assert_htlc_spent(h.btc, m_dump_b, "chain-B")
        after = balances(h)
        assert after["bob_btcx"] >= before["bob_btcx"] + float(GIVE_POCX) - FEE_SLACK, \
            f"bob did not receive POCX: {before} -> {after}"
        print("[e2e] chain-watched funding (no funded messages) scenario OK")
    finally:
        alice.stop()
        bob.stop()


def test_funding_fee_bump_v1(h):
    """The funding-bump nurse (v1, RBF). A funding/lock that goes out UNDER the
    market is RBF-bumped by the scheduler while it is still unconfirmed — the one
    swap tx that previously had no bump at all. The swap then completes through
    chain-watched detection, which proves three things at once:

      1. the nurse actually replaces the under-priced funding (a new txid);
      2. the rebuilt+re-signed refund and the updated outpoint are correct
         (the swap still runs to completion afterwards); and
      3. the RBF is invisible to the counterparty, who detects the lock by
         scriptPubKey, not txid (Bob is never given the funded_a message — he
         discovers the BUMPED funding by its script).

    Setup: regtest has no fee market (estimatesmartfee returns nothing → pactd's
    1 sat/vB fallback) and settxfee is gone in Core v31, so we inject the gap via
    the regtest-only `_settestfeerate` hook — fund at the 1 sat/vB fallback, then
    raise the market so the nurse sees broadcast(1) < market and RBF-bumps."""
    alice = Party("alicefb", h, h.workdir, "alice_btcx", "alice_btc").start()  # initiator
    bob = Party("bobfb", h, h.workdir, "bob_btcx", "bob_btc").start()          # participant
    try:
        before = balances(h)
        t2, t1 = regtest_timelocks(h)
        m_init = msg(h.workdir, "fb_init.json")
        m_accept = msg(h.workdir, "fb_accept.json")
        # funded_a is written but NEVER delivered to Bob (chain-watched path).
        m_dump_a = msg(h.workdir, "fb_funded_a.json")
        m_dump_b = msg(h.workdir, "fb_funded_b.json")

        # Handshake only.
        alice.cli("offer", "--give", f"btcx:{GIVE_POCX}", "--get", f"btc:{GET_BTC}",
                  "--t1", str(t1), "--t2", str(t2), "--out", m_init)
        sid = swap_id_from(m_init)
        bob.cli("accept", "--in", m_init, "--out", m_accept)
        alice.cli("recv", "--in", m_accept)

        # Alice funds chain A cheap; do NOT mine — leave it unconfirmed so the
        # nurse can act.
        alice.cli("fund", "--swap", sid, "--out", m_dump_a)
        orig_txid, _ = outpoint_from(m_dump_a)

        # Funding went out at the 1 sat/vB fallback; now raise the market so the
        # nurse sees it as under-priced and RBF-bumps it.
        alice.rpc("_settestfeerate", 10)

        # The scheduler RBF-bumps the unconfirmed, under-priced funding.
        events = drive_until(
            alice, lambda evs: any(e["action"] == "funding-fee-bump" for e in evs))
        bump = next(e for e in events if e["action"] == "funding-fee-bump")
        print(f"[e2e] funding bumped: {bump['detail']}")

        # The stored funding pointer now references a NEW txid, and the original
        # is gone from the mempool (replaced by the higher-fee version).
        new_txid = alice.rpc("getswap", sid)["htlc_a_txid"]
        assert new_txid and new_txid != orig_txid, \
            f"funding txid did not change after bump: {orig_txid} -> {new_txid}"
        assert h.pocx.rpc("gettxout", orig_txid, 0, True) is None and \
            h.pocx.rpc("gettxout", orig_txid, 1, True) is None, \
            "original (replaced) funding is still in the mempool"
        print(f"[e2e] funding RBF: {orig_txid[:12]}… replaced by {new_txid[:12]}…")

        # Confirm the bumped funding, then complete via chain-watched detection:
        # Bob never received funded_a — he finds the BUMPED lock by its script,
        # which is exactly why the RBF is safe for him.
        h.pocx.generate(1, "alice_btcx")
        drive_until(bob, lambda evs: any(e["action"] == "funded-a" for e in evs))
        bob.cli("fund", "--swap", sid, "--out", m_dump_b)
        h.btc.generate(1, "bob_btc")
        drive_until(alice, lambda evs: any(e["action"] == "auto-redeem" for e in evs))
        h.btc.generate(1, "bob_btc")  # confirm Alice's reveal on chain B
        drive_until(bob, lambda evs: any(e["action"] == "auto-redeem" for e in evs))
        h.pocx.generate(1, "alice_btcx")

        # Bob got POCX (and Alice got BTC): the bumped funding completed cleanly.
        assert_htlc_spent(h.btc, m_dump_b, "chain-B")
        after = balances(h)
        assert after["bob_btcx"] >= before["bob_btcx"] + float(GIVE_POCX) - FEE_SLACK, \
            f"bob did not receive POCX after a bumped funding: {before} -> {after}"
        assert after["alice_btc"] >= before["alice_btc"] + float(GET_BTC) - FEE_SLACK, \
            f"alice did not receive BTC after a bumped funding: {before} -> {after}"
        print("[e2e] funding-fee-bump (v1 RBF) scenario OK")
    finally:
        alice.stop()
        bob.stop()


def test_funding_rbf_pointer_resync(h):
    """A funding RBF the ENGINE'S BOOKKEEPING never recorded — the 2026-08-05
    field case: the nurse bumped, then its post-broadcast vout lookup raced the
    Electrum index ("missing transaction") and the swap pointer was stranded on
    the dead pre-RBF txid. Progress froze at "your lock confirming 0/n" against
    a 24-deep replacement, the nurse went silent (a dead outpoint reads as
    "nothing to bump"), and nothing before the T1 refund path would ever heal
    the record.

    Simulated here by RBF-ing the funding in the NODE'S OWN WALLET, behind the
    engine's back (the engine-level `bumpfee` RPC refuses live-swap fundings,
    so a raw node-wallet bump is the only way to reproduce the miss — and it
    doubles as coverage for a user hand-bumping in Core). The drive arm must
    HEAL the pointer from chain truth (`funding-pointer-resync`): re-adopt the
    live outpoint by script, re-sign the refund against it, and the swap must
    then complete normally."""
    alice = Party("alicers", h, h.workdir, "alice_btcx", "alice_btc").start()  # initiator
    bob = Party("bobrs", h, h.workdir, "bob_btcx", "bob_btc").start()          # participant
    try:
        before = balances(h)
        t2, t1 = regtest_timelocks(h)
        m_init = msg(h.workdir, "rs_init.json")
        m_accept = msg(h.workdir, "rs_accept.json")
        # funded_a is written but NEVER delivered to Bob (chain-watched path).
        m_dump_a = msg(h.workdir, "rs_funded_a.json")
        m_dump_b = msg(h.workdir, "rs_funded_b.json")

        # Handshake only.
        alice.cli("offer", "--give", f"btcx:{GIVE_POCX}", "--get", f"btc:{GET_BTC}",
                  "--t1", str(t1), "--t2", str(t2), "--out", m_init)
        sid = swap_id_from(m_init)
        bob.cli("accept", "--in", m_init, "--out", m_accept)
        alice.cli("recv", "--in", m_accept)

        # Alice funds chain A; do NOT mine — leave it replaceable.
        alice.cli("fund", "--swap", sid, "--out", m_dump_a)
        orig_txid, _ = outpoint_from(m_dump_a)

        # The out-of-band RBF: bump in the node's own wallet, so the engine
        # never hears about the replacement — its record still names the
        # original txid (the exact post-"missing transaction" field state).
        bumped = h.pocx.rpc("bumpfee", orig_txid, {"fee_rate": 10},
                            wallet="alice_btcx")
        new_txid = bumped["txid"]
        assert new_txid != orig_txid, "node bumpfee did not replace the funding"
        assert alice.rpc("getswap", sid)["htlc_a_txid"] == orig_txid, \
            "precondition: the engine must still hold the STALE pre-RBF pointer"

        # Confirm the replacement; the next drive pass must heal the pointer
        # from chain truth (scantxoutset by the derivable HTLC script).
        h.pocx.generate(1, "alice_btcx")
        events = drive_until(
            alice,
            lambda evs: any(e["action"] == "funding-pointer-resync" for e in evs))
        heal = next(e for e in events if e["action"] == "funding-pointer-resync")
        print(f"[e2e] pointer healed: {heal['detail']}")

        rec = alice.rpc("getswap", sid)
        assert rec["htlc_a_txid"] == new_txid, \
            f"pointer not re-adopted: {rec['htlc_a_txid']} != {new_txid}"
        # The refund was re-signed against the LIVE outpoint (its input names
        # the replacement txid — little-endian in the raw tx).
        rev = bytes.fromhex(new_txid)[::-1].hex()
        assert rev in rec["refund_tx_hex"], \
            "refund still signed against the dead pre-RBF outpoint"

        # And the swap still completes: Bob never received funded_a — he finds
        # the bumped lock by its script, exactly why the RBF is safe for him.
        drive_until(bob, lambda evs: any(e["action"] == "funded-a" for e in evs))
        bob.cli("fund", "--swap", sid, "--out", m_dump_b)
        h.btc.generate(1, "bob_btc")
        drive_until(alice, lambda evs: any(e["action"] == "auto-redeem" for e in evs))
        h.btc.generate(1, "bob_btc")  # confirm Alice's reveal on chain B
        drive_until(bob, lambda evs: any(e["action"] == "auto-redeem" for e in evs))
        h.pocx.generate(1, "alice_btcx")

        assert_htlc_spent(h.btc, m_dump_b, "chain-B")
        after = balances(h)
        assert after["bob_btcx"] >= before["bob_btcx"] + float(GIVE_POCX) - FEE_SLACK, \
            f"bob did not receive POCX after the healed funding: {before} -> {after}"
        assert after["alice_btc"] >= before["alice_btc"] + float(GET_BTC) - FEE_SLACK, \
            f"alice did not receive BTC after the healed funding: {before} -> {after}"
        print("[e2e] funding-RBF pointer-resync scenario OK")
    finally:
        alice.stop()
        bob.stop()


def test_taker_display_follows_rbf(h):
    """The DISPLAY twin of the pointer-resync case, on the TAKER's side: Bob
    pins the maker's funding txid from the funded_a message, the maker then
    RBF-bumps that funding, and the replacement confirms. Bob's DRIVE arm was
    always immune (it re-locates by script every tick and only adopts at
    depth) — but his progress dock read confirmations of the pinned outpoint
    only, so it froze at "their lock confirming 0/n" against a buried
    replacement until depth-adoption caught up. `lock_confs` now falls back to
    a script-scan when the pointer is dead: the dock follows the replacement
    immediately. Asserted BEFORE Bob's first tick (tick_secs=0), so the
    depth-adoption cannot mask a broken fallback; the swap then completes."""
    alice = Party("alicetd", h, h.workdir, "alice_btcx", "alice_btc").start()  # initiator
    bob = Party("bobtd", h, h.workdir, "bob_btcx", "bob_btc").start()          # participant
    try:
        before = balances(h)
        t2, t1 = regtest_timelocks(h)
        m_init = msg(h.workdir, "td_init.json")
        m_accept = msg(h.workdir, "td_accept.json")
        m_funded_a = msg(h.workdir, "td_funded_a.json")
        m_funded_b = msg(h.workdir, "td_funded_b.json")

        # Handshake, then fund leg A and DELIVER funded_a to Bob so he pins
        # the ORIGINAL txid (unlike the chain-watched scenarios).
        alice.cli("offer", "--give", f"btcx:{GIVE_POCX}", "--get", f"btc:{GET_BTC}",
                  "--t1", str(t1), "--t2", str(t2), "--out", m_init)
        sid = swap_id_from(m_init)
        bob.cli("accept", "--in", m_init, "--out", m_accept)
        alice.cli("recv", "--in", m_accept)
        alice.cli("fund", "--swap", sid, "--out", m_funded_a)
        bob.cli("recv", "--in", m_funded_a)
        orig_txid, _ = outpoint_from(m_funded_a)

        # The maker RBFs the still-unconfirmed funding (out-of-band, so no
        # corrective message reaches Bob), and the REPLACEMENT confirms.
        bumped = h.pocx.rpc("bumpfee", orig_txid, {"fee_rate": 10},
                            wallet="alice_btcx")
        new_txid = bumped["txid"]
        assert new_txid != orig_txid, "node bumpfee did not replace the funding"
        h.pocx.generate(1, "alice_btcx")

        # BEFORE any Bob tick: his dock must not show a frozen
        # "their lock confirming 0/n" for a lock that is 1-deep under the
        # replacement — the script-scan fallback reads the true depth (which
        # here meets n_a=1, so the confirming line resolves entirely).
        prog = bob.rpc("swapprogress")
        stuck = [e for e in prog
                 if e["swap_id"] == sid
                 and e.get("watching") == "their_lock"
                 and e.get("confs") == 0]
        assert not stuck, f"dock stuck on the dead pre-RBF pointer: {stuck}"
        print("[e2e] taker dock follows the RBF replacement (no frozen 0/n)")

        # And the swap completes normally from here.
        drive_until(bob, lambda evs: any(e["action"] == "funded-a" for e in evs))
        bob.cli("fund", "--swap", sid, "--out", m_funded_b)
        h.btc.generate(1, "bob_btc")
        drive_until(alice, lambda evs: any(e["action"] == "auto-redeem" for e in evs))
        h.btc.generate(1, "bob_btc")
        drive_until(bob, lambda evs: any(e["action"] == "auto-redeem" for e in evs))
        h.pocx.generate(1, "alice_btcx")

        assert_htlc_spent(h.btc, m_funded_b, "chain-B")
        after = balances(h)
        assert after["bob_btcx"] >= before["bob_btcx"] + float(GIVE_POCX) - FEE_SLACK, \
            f"bob did not receive POCX: {before} -> {after}"
        assert after["alice_btc"] >= before["alice_btc"] + float(GET_BTC) - FEE_SLACK, \
            f"alice did not receive BTC: {before} -> {after}"
        print("[e2e] taker-display-follows-RBF scenario OK")
    finally:
        alice.stop()
        bob.stop()


def test_balance_validation(h):
    """An offer you can't fund is refused up front, at the point it would be
    advertised. `board post` runs the cumulative funds gate
    (engine.ensure_can_fund_new_offer) so an un-fundable offer never reaches the
    board / pollutes it. NOTE: the bare `offer` command is an offline envelope
    builder and is intentionally ungated (engine.offer, "works offline") — the
    funds gate lives only where money is actually committed: board-post, take and
    fund. So this drives `board post`, the same gated path Satchel's "Post an
    offer" uses (boardpostoffer). The other scenarios already prove a fundable
    offer is accepted, so this only checks rejection."""
    alice = Party("alicebal", h, h.workdir, "alice_btcx", "alice_btc").start()
    try:
        # alice_btcx holds ~100 POCX; advertising an offer to GIVE a million is
        # refused because the core wallet can't cover the leg we'd lock when taken.
        # The gate fires after the chains-live check but before any board is
        # contacted, so this needs no Corkboard. Default board-post timelocks
        # (12h/6h) satisfy validate_offer_offsets.
        err = expect_fail(alice, "over-balance offer",
                          "board", "post", "--give", "btcx:1000000.0", "--get", "btc:0.001")
        assert "insufficient" in err.lower(), f"expected insufficient-balance error, got: {err}"
        print("[e2e] balance-validation scenario OK")
    finally:
        alice.stop()


def test_create_import_then_swap(h):
    """Phase B: neither party is auto-initialized. Alice creates a brand-new
    seed and Bob imports a known mnemonic — both through the seed-lifecycle
    RPCs (createseed / importseed), the same path the Satchel wizard drives —
    and then they complete a normal manual swap. Proves a merchant set up via
    the wizard is fully functional."""
    # A fixed BIP39 test mnemonic for the import path (deterministic identity).
    BOB_MNEMONIC = ("legal winner thank year wave sausage worth useful legal "
                    "winner thank yellow")
    alice = Party("alice6", h, h.workdir, "alice_btcx", "alice_btc",
                  auto_init=False).start()
    bob = Party("bob6", h, h.workdir, "bob_btcx", "bob_btc",
                auto_init=False).start()
    try:
        before = balances(h)

        # First run: no seed yet, so getinfo reports no identity and the
        # wallet is in first-run state.
        assert alice.rpc("walletstatus")["seed_exists"] is False, "alice should start seedless"
        assert alice.rpc("getinfo")["identity"] is None, "no identity before seed creation"

        # Alice creates a fresh seed; Bob imports a known one (encrypted).
        created = alice.setup_seed()
        assert len(created.split()) == 12, f"unexpected mnemonic: {created!r}"
        bob.setup_seed(mnemonic=BOB_MNEMONIC, passphrase="bobpass")

        st_a = alice.rpc("walletstatus")
        assert st_a == {"seed_exists": True, "encrypted": False, "locked": False,
                        "needs_reimport": False}, st_a
        st_b = bob.rpc("walletstatus")
        assert st_b == {"seed_exists": True, "encrypted": True, "locked": False,
                        "needs_reimport": False}, st_b
        # Both now have a usable identity (Bob's is deterministic from import).
        assert alice.rpc("getinfo")["identity"], "alice has no identity after createseed"
        assert bob.rpc("getinfo")["identity"], "bob has no identity after importseed"

        # A normal manual swap on these wizard-provisioned merchants.
        sid, m_funded_a, m_funded_b = handshake_and_fund(h, alice, bob, "61")
        alice.cli("recv", "--in", m_funded_b)
        alice.cli("redeem", "--swap", sid)
        h.btc.generate(1, "bob_btc")
        bob.cli("redeem", "--swap", sid)
        h.pocx.generate(1, "alice_btcx")

        assert_htlc_spent(h.pocx, m_funded_a, "chain-A")
        assert_htlc_spent(h.btc, m_funded_b, "chain-B")
        after = balances(h)
        assert after["bob_btcx"] >= before["bob_btcx"] + float(GIVE_POCX) - FEE_SLACK, \
            f"Bob did not receive POCX: {after}"
        assert after["alice_btc"] >= before["alice_btc"] + float(GET_BTC) - FEE_SLACK, \
            f"Alice did not receive BTC: {after}"
        print("[e2e] create-import-then-swap scenario OK")
    finally:
        alice.stop()
        bob.stop()


def test_coin_setup(h):
    """Phase C: the coin-setup RPCs. listcoins reports the shipped registry +
    configured state + a live connection status; listpairs derives swap-pair
    availability from capabilities (not a curated list); validatecoin runs the
    genesis-hash check that gates saving a backend — accepting the right node
    and rejecting a cross-wired one."""
    alice = Party("alice7", h, h.workdir, "alice_btcx", "alice_btc").start()
    try:
        # listcoins: every shipped coin pack, all official; btcx + btc are
        # configured (the harness launches pactd with --coin btcx=.../--coin
        # btc=...) and connected to the right chain, ltc is merely offered.
        info = alice.rpc("listcoins")
        assert info["network"] == "regtest", info
        by_id = {c["id"]: c for c in info["coins"]}
        assert set(by_id) == {"btcx", "btc", "ltc", "doge", "pep"}, by_id
        assert all(c["official"] is True for c in by_id.values()), by_id
        assert by_id["ltc"]["configured"] is False, by_id["ltc"]
        assert by_id["ltc"]["status"] == "unconfigured", by_id["ltc"]
        for cid in ("btcx", "btc"):
            c = by_id[cid]
            assert c["configured"] is True, c
            assert c["status"] == "ok", c
            assert c["tip_height"] is not None, c
            assert c["capabilities"]["cltv"] and c["capabilities"]["segwit_v0"], c
        # The reported genesis is the regtest one the node actually serves.
        assert by_id["btcx"]["genesis_hash"] == h.pocx.rpc("getblockhash", 0)
        assert by_id["btc"]["genesis_hash"] == h.btc.rpc("getblockhash", 0)
        # getinfo now surfaces the configured coins too.
        assert set(alice.rpc("getinfo")["coins"]) == {"btcx", "btc"}
        print("[e2e] listcoins OK (configured + connected + genesis)")

        # listpairs: POCX<->BTC is available now (both configured) via HTLC.
        pairs = alice.rpc("listpairs")["pairs"]
        pair = next(p for p in pairs if {p["coin_a"], p["coin_b"]} == {"btcx", "btc"})
        assert pair["both_configured"] and pair["available"], pair
        assert "htlc" in pair["protocols"], pair
        assert pair["selectable"] == "htlc", pair
        print("[e2e] listpairs OK (POCX<->BTC available via HTLC)")

        # validatecoin: the genesis check that gates saving a backend.
        ok = alice.rpc("validatecoin", "btcx", alice.pocx_url)
        assert ok["ok"] and ok["genesis_hash"] == by_id["btcx"]["genesis_hash"], ok
        assert ok["tip_height"] is not None, ok
        # Cross-wire: point "btcx" at the BTC node — genesis mismatch, rejected.
        try:
            alice.rpc("validatecoin", "btcx", alice.btc_url)
            raise AssertionError("validatecoin accepted a wrong-chain backend")
        except RuntimeError as exc:
            assert "wrong chain" in str(exc).lower() or "genesis" in str(exc).lower(), exc
            print("[e2e] correctly rejected: btcx pointed at the BTC node")

    finally:
        alice.stop()

    # User coin packs: a folder dropped into --coins-dir becomes an UNOFFICIAL
    # coin; a broken pack is skipped; a pack named like a shipped coin can
    # never replace it.
    packs = os.path.join(h.workdir, "user-coins")
    ltc_pack = open(os.path.join(binaries.REPO_DIR, "coins", "ltc", "coin.toml"),
                    encoding="utf-8").read()
    user_packs = {
        "ltcu": ltc_pack.replace('coin_id = "ltc"', 'coin_id = "ltcu"'),
        "broken": "this is not a coin pack = [",
        "btc": ltc_pack.replace('coin_id = "ltc"', 'coin_id = "btc"'),
    }
    for folder, body in user_packs.items():
        os.makedirs(os.path.join(packs, folder))
        with open(os.path.join(packs, folder, "coin.toml"), "w", encoding="utf-8") as f:
            f.write(body)
    carol = Party("alice7-packs", h, h.workdir, "alice_btcx", "alice_btc",
                  coins_dir=packs).start()
    try:
        by_id = {c["id"]: c for c in carol.rpc("listcoins")["coins"]}
        assert set(by_id) == {"btcx", "btc", "ltc", "doge", "pep", "ltcu"}, by_id
        assert by_id["ltcu"]["official"] is False, by_id["ltcu"]
        assert by_id["ltcu"]["bech32_hrp"] == "rltc", by_id["ltcu"]
        # The shipped btc survived the impostor folder: still official, still
        # Bitcoin's regtest chain, still live.
        assert by_id["btc"]["official"] is True, by_id["btc"]
        assert by_id["btc"]["bech32_hrp"] == "bcrt", by_id["btc"]
        assert by_id["btc"]["status"] == "ok", by_id["btc"]
        # The unofficial coin joins pair resolution like any other.
        pairs = carol.rpc("listpairs")["pairs"]
        assert any({p["coin_a"], p["coin_b"]} == {"btc", "ltcu"} for p in pairs), pairs
        print("[e2e] user coin pack OK (unofficial; shipped ids protected)")

        print("[e2e] coin-setup scenario OK")
    finally:
        carol.stop()


def _drive_board_swap(h, maker, taker, want_completed):
    """Post an offer, take it, and drive both daemons until each has at least
    `want_completed` completed swaps. Used by the board-reset test to run two
    swaps in a row and confirm the second one (post-reset) lands."""
    offer_id = maker.rpc(
        "boardpostoffer", f"btcx:{GIVE_POCX}", f"btc:{GET_BTC}", 4 * 3600, 2 * 3600,
        "pact-htlc-v1")["offer_id"]
    taker.rpc("boardtake", offer_id)
    ca = cb = 0
    for _ in range(18):
        for party in (maker, taker):
            party.rpc("tick")
            h.pocx.generate(1, "alice_btcx")
            h.btc.generate(1, "bob_btc")
        ca = sum(1 for s in maker.rpc("listswaps") if s["state"] == "completed")
        cb = sum(1 for s in taker.rpc("listswaps") if s["state"] == "completed")
        if ca >= want_completed and cb >= want_completed:
            return
    raise AssertionError(
        f"board swap #{want_completed} did not complete: maker={ca}, taker={cb}")


def test_board_reset_recovery(h):
    """A board wiped/redeployed under running clients must not strand them: their
    relay cursors are now ahead of the fresh board's ids, but reset hygiene
    re-serves from the start. Run a swap (advances cursors), WIPE the board DB,
    then run a second swap with the same stale-cursor parties — it must complete.
    (Without the fix the second swap's relay traffic is silently dropped.)"""
    board = Corkboard(h.workdir)
    board.start()
    maker = Party("alicerst", h, h.workdir, "alice_btcx", "alice_btc",
                  board_url=board.url, auto_fund=True).start()
    taker = Party("bobrst", h, h.workdir, "bob_btcx", "bob_btc",
                  board_url=board.url, auto_fund=True).start()
    try:
        _drive_board_swap(h, maker, taker, want_completed=1)   # advances relay cursors
        board.reset()                                          # wipe board under the clients
        _drive_board_swap(h, maker, taker, want_completed=2)   # stale cursors must self-heal
        print("[e2e] board-reset recovery scenario OK")
    finally:
        maker.stop()
        taker.stop()
        board.stop()


def test_nostr_relay_swap(h):
    """Phase 2 over a LIVE Nostr relay: maker + taker share one local relay (no
    HTTP board) and complete a full board-driven swap through it — exercising
    the real relay publish/fetch round-trip the in-process nostr test can't
    cover. Offers + mail propagate asynchronously via pactd's relay service, so
    we poll for propagation and give the round-trips a beat between passes."""
    relay = NostrRelay(h.workdir)
    relay.start()
    maker = Party("alicenos", h, h.workdir, "alice_btcx", "alice_btc",
                  nostr_relays=relay.ws_url, auto_fund=True).start()
    taker = Party("bobnos", h, h.workdir, "bob_btcx", "bob_btc",
                  nostr_relays=relay.ws_url, auto_fund=True).start()
    try:
        offer_id = maker.rpc(
            "boardpostoffer", f"btcx:{GIVE_POCX}", f"btc:{GET_BTC}", 4 * 3600, 2 * 3600,
            "pact-htlc-v1")["offer_id"]
        # Each tick runs a full relay round-trip (publish our outbox + fetch),
        # awaited inside the RPC — so tick the maker (publishes the offer) and the
        # taker (fetches it) until the offer shows up in the taker's board.
        seen = False
        for _ in range(20):
            maker.rpc("tick")
            taker.rpc("tick")
            if any(o["swap_id"] == offer_id for o in taker.rpc("boardlistoffers")["offers"]):
                seen = True
                break
        assert seen, "offer never propagated over the nostr relay to the taker"
        taker.rpc("boardtake", offer_id)

        # Drive both daemons; each tick = a relay round-trip + the engine pass,
        # so the gift-wrapped take/init/funded mail flows over the live relay.
        ca = cb = 0
        for _ in range(30):
            for party in (maker, taker):
                party.rpc("tick")
                if handshake_done(maker, taker):
                    h.pocx.generate(1, "alice_btcx")
                    h.btc.generate(1, "bob_btc")
            ca = sum(1 for s in maker.rpc("listswaps") if s["state"] == "completed")
            cb = sum(1 for s in taker.rpc("listswaps") if s["state"] == "completed")
            if ca and cb:
                print("[e2e] nostr-relay swap scenario OK (live relay round-trip)")
                break
        else:
            raise AssertionError(f"nostr swap did not complete: maker={ca}, taker={cb}")
    finally:
        maker.stop()
        taker.stop()
        relay.stop()


def test_concurrent_drain_no_double_send(h):
    """Regression for #176 / #181: an RPC `flush_nostr` (fired straight after
    boardtake) and the scheduler-tick drain must not BOTH publish the same
    still-unsent outbox row — a fresh gift-wrap mints a fresh event id, so
    event-id dedup can't collapse it and the maker would receive the `take`
    TWICE. PACT_TEST_OUTBOX_DRAIN_DELAY_MS widens the read->mark-sent window so
    the race is deterministic (in a clean env it's ~µs and never fires); the
    atomic outbox claim (store `last_attempt`) must still yield exactly one
    delivered take. Asserts the swap completes AND the maker narrates zero
    duplicate/rejected takes. Reverting the claim to a plain pending-read makes
    this go red (2+ takes -> take-duplicate)."""
    relay = NostrRelay(h.workdir)
    relay.start()
    maker = Party("alicedrain", h, h.workdir, "alice_btcx", "alice_btc",
                  nostr_relays=relay.ws_url, auto_fund=True).start()
    # Delay ONLY the taker's outbox drains — the side that sends the `take`.
    taker = Party("bobdrain", h, h.workdir, "bob_btcx", "bob_btc",
                  nostr_relays=relay.ws_url, auto_fund=True,
                  extra_env={"PACT_TEST_OUTBOX_DRAIN_DELAY_MS": "800"}).start()
    counts = {}

    def tally(resp):
        for e in (resp or {}).get("events", []):
            counts[e.get("action", "")] = counts.get(e.get("action", ""), 0) + 1

    try:
        offer_id = maker.rpc(
            "boardpostoffer", f"btcx:{GIVE_POCX}", f"btc:{GET_BTC}", 4 * 3600, 2 * 3600,
            "pact-htlc-v1")["offer_id"]
        # tick starts Nostr work asynchronously. A fixed number of fast RPCs
        # can finish before the deliberately delayed (800 ms) fetch completes.
        def offer_seen():
            maker.rpc("tick")
            taker.rpc("tick")
            return any(o["swap_id"] == offer_id
                       for o in taker.rpc("boardlistoffers")["offers"])

        wait_until(offer_seen, timeout=30, poll=0.25,
                   what="offer propagation over the Nostr relay")
        # boardtake fires flush_nostr (pass A, still inside its 800ms delay); an
        # immediate tick is pass B — both would drain the same unsent `take`.
        taker.rpc("boardtake", offer_id)
        taker.rpc("tick")
        def completed():
            tally(maker.rpc("tick"))
            if handshake_done(maker, taker):
                h.pocx.generate(1, "alice_btcx")
                h.btc.generate(1, "bob_btc")
            taker.rpc("tick")
            ca = sum(1 for s in maker.rpc("listswaps") if s["state"] == "completed")
            cb = sum(1 for s in taker.rpc("listswaps") if s["state"] == "completed")
            return ca and cb

        wait_until(completed, timeout=60, poll=0.25,
                   what="concurrent-drain swap completion")
        dup = counts.get("take-duplicate", 0)
        rej = counts.get("take-rejected", 0)
        assert dup == 0 and rej == 0, \
            f"concurrent-drain double-send regressed: take-duplicate={dup} take-rejected={rej}"
        assert counts.get("take->init", 0) >= 1, "maker never processed the take"
        print("[e2e] concurrent-drain no-double-send OK (0 duplicate takes under 800ms delay)")
    finally:
        maker.stop()
        taker.stop()
        relay.stop()


def test_corkboard_swap(h):
    """Phase 2 end to end: maker posts a signed offer on the Corkboard,
    taker takes it, the whole handshake travels through the blind relay,
    and both legs auto-fund and auto-redeem to completion. Zero files
    exchanged, zero manual swap commands."""
    board = Corkboard(h.workdir)
    board.start()
    maker = Party("alice5", h, h.workdir, "alice_btcx", "alice_btc",
                  board_url=board.url, auto_fund=True).start()
    taker = Party("bob5", h, h.workdir, "bob_btcx", "bob_btc",
                  board_url=board.url, auto_fund=True).start()
    carol = Party("carol5", h, h.workdir, "bob_btcx", "alice_btc",
                  board_url=board.url).start()
    try:
        # Per-scenario stacks start alice_btc (carol's btc wallet) EMPTY; under
        # the old shared harness it held redeem proceeds from earlier
        # scenarios, which carol's competing take needs to pass the take-side
        # funds gate (it must reach the MAKER and be rejected there, not die
        # client-side on "insufficient btc"). Stake her explicitly.
        h.btc.rpc("sendtoaddress",
                  h.btc.rpc("getnewaddress", wallet="alice_btc"), 0.01,
                  wallet="bob_btc")
        h.btc.generate(1, "bob_btc")

        before = balances(h)

        # Withdraw flow: post an offer, withdraw it, it's gone instantly.
        withdrawn_id = maker.rpc(
            "boardpostoffer", f"btcx:{GIVE_POCX}", f"btc:{GET_BTC}", 4 * 3600, 2 * 3600,
            "pact-htlc-v1")["offer_id"]  # force v1 HTLC over the board (PoCX↔BTC defaults to v2)
        maker.rpc("boardrevoke", withdrawn_id)
        offers = taker.rpc("boardlistoffers")["offers"]
        assert not any(o["swap_id"] == withdrawn_id for o in offers), "withdrawn offer still listed"
        print("[e2e] offer withdraw OK")

        offer_id = maker.rpc(
            "boardpostoffer", f"btcx:{GIVE_POCX}", f"btc:{GET_BTC}", 4 * 3600, 2 * 3600,
            "pact-htlc-v1")["offer_id"]  # force v1 HTLC over the board (PoCX↔BTC defaults to v2)
        offers = taker.rpc("boardlistoffers")["offers"]
        listed = next((o for o in offers if o["swap_id"] == offer_id), None)
        assert listed is not None, f"offer not listed: {offers}"
        # Phase D: the Satchel offer cards render amounts, implied rate,
        # timelocks and a "posted Nm ago" freshness from the offer body — guard
        # that contract so a body-shape change can't silently break the display.
        b = listed["body"]
        assert b["give_asset"] == "btcx" and b["get_asset"] == "btc", b
        assert b["give_amount"] > 0 and b["get_amount"] > 0, b          # implied rate
        assert b["t1_secs"] == 4 * 3600 and b["t2_secs"] == 2 * 3600, b  # safety refunds
        assert b["created"] > 0, b                                      # age / freshness
        assert listed["from"], listed   # maker identity is carried on the offer
        taker.rpc("boardtake", offer_id)

        # A second taker grabs the same offer before the maker reacts —
        # the 20-minute-live-ad problem. The maker must serve exactly one
        # and explicitly reject the other.
        carol.cli("board", "take", "--offer", offer_id)

        events = maker.rpc("tick")["events"]
        actions = [e["action"] for e in events]
        assert "take->init" in actions, f"maker did not serve the first take: {events}"
        assert "take-rejected" in actions, f"maker did not reject the second take: {events}"
        offers = taker.rpc("boardlistoffers")["offers"]
        assert not any(o["swap_id"] == offer_id for o in offers), \
            "served offer still listed (auto-delist failed)"
        carol_events = json.loads(carol.cli("board", "sync"))["events"]
        assert any(e["action"] == "take-failed" for e in carol_events), \
            f"carol never learned her take was rejected: {carol_events}"
        print("[e2e] competing-take rejection + auto-delist OK")

        # Drive both daemons; mine after each pass so confirmations land.
        sid = None
        for round_no in range(12):
            for party in (maker, taker):
                events = party.rpc("tick")["events"]
                for ev in events:
                    print(f"[e2e]   board[{party.name}]: {ev['action']} {ev['detail'][:60]}")
                h.pocx.generate(1, "alice_btcx")
                h.btc.generate(1, "bob_btc")
            swaps_a = maker.rpc("listswaps")
            swaps_b = taker.rpc("listswaps")
            if swaps_a and swaps_b:
                sid = swaps_a[0]["swap_id"]
                states = (swaps_a[0]["state"], swaps_b[0]["state"])
                if states == ("completed", "completed"):
                    print(f"[e2e] board swap {sid} completed in {round_no + 1} rounds")
                    break
        else:
            raise AssertionError(
                f"board swap did not complete: a={swaps_a}, b={swaps_b}")

        # Privacy: every relay blob on the board must be sealed ciphertext,
        # not plaintext coordination JSON (inspect the board's own db).
        import sqlite3
        with sqlite3.connect(board.db) as conn:
            blobs = [row[0] for row in conn.execute("SELECT blob FROM relay")]
        assert blobs, "no relay traffic recorded?"
        for blob in blobs:
            assert blob.startswith("PACTSEALED1:"), f"plaintext blob on the board: {blob[:60]}"
            assert "funded" not in blob and "txid" not in blob, "coordination data leaked"
        print(f"[e2e] all {len(blobs)} relay blobs are sealed (E2E encrypted)")

        after = balances(h)
        assert after["bob_btcx"] >= before["bob_btcx"] + float(GIVE_POCX) - FEE_SLACK
        assert after["alice_btc"] >= before["alice_btc"] + float(GET_BTC) - FEE_SLACK
        print("[e2e] corkboard swap scenario OK")
    finally:
        maker.stop()
        taker.stop()
        carol.stop()
        board.stop()


def test_offer_revoke_on_open(h):
    """Offer restart lifecycle (revoke-on-open): after a pactd restart a
    previously-live offer is firmly retired — state `revoked_on_open` in the
    maker's ledger and de-listed from the board — because boot-time state is
    unknowable (clean close / crash / foreign withdrawal) and the engine never
    guesses and re-advertises possibly-stale terms. Revival is a FRESH
    `boardpostoffer` with the same terms under a NEW id (which also heals any
    stale viewer tombstones by construction); `offerdismiss` settles a retired
    row as plain `revoked` and refuses anything not in `revoked_on_open`."""
    board = Corkboard(h.workdir)
    board.start()
    # tick_secs=1: the retire pass runs on the background scheduler's first
    # tick after boot — which `--tick-secs 0` (tick-on-demand) daemons never
    # run, so this cell needs the real boot path.
    maker = Party("roo1", h, h.workdir, "alice_btcx", "alice_btc",
                  board_url=board.url, tick_secs=1).start()
    try:
        offer_id = maker.rpc(
            "boardpostoffer", f"btcx:{GIVE_POCX}", f"btc:{GET_BTC}",
            4 * 3600, 2 * 3600, "pact-htlc-v1")["offer_id"]
        assert any(o["swap_id"] == offer_id
                   for o in maker.rpc("boardlistoffers")["offers"]), \
            "offer not listed after post"

        # Plain restart, no withdraw: the next boot must retire the offer.
        maker.stop()
        maker.start()

        def boot_retired():
            rows = maker.rpc("listmyoffers")
            row = next((r for r in rows if r["offer_id"] == offer_id), None)
            return row is not None and row["state"] == "revoked_on_open"

        wait_until(boot_retired, timeout=30,
                   what="boot-retire (state revoked_on_open)")
        assert not any(o["swap_id"] == offer_id
                       for o in maker.rpc("boardlistoffers")["offers"]), \
            "boot-retired offer still listed on the board"
        print("[e2e] restart retired the live offer (revoked_on_open + de-listed)")

        # Revival = a FRESH post with the same terms: a NEW id, listed again.
        new_id = maker.rpc(
            "boardpostoffer", f"btcx:{GIVE_POCX}", f"btc:{GET_BTC}",
            4 * 3600, 2 * 3600, "pact-htlc-v1")["offer_id"]
        assert new_id != offer_id, "revival must mint a fresh offer id"
        assert any(o["swap_id"] == new_id
                   for o in maker.rpc("boardlistoffers")["offers"]), \
            "revived offer not listed"

        # Dismiss settles the retired row as a plain terminal `revoked`…
        maker.rpc("offerdismiss", offer_id)
        rows = maker.rpc("listmyoffers")
        assert next(r for r in rows
                    if r["offer_id"] == offer_id)["state"] == "revoked", rows
        # …and is strict: a second dismiss (now `revoked`) and a dismiss of the
        # LIVE revival are both refused — only `revoked_on_open` rows qualify.
        for bad in (offer_id, new_id):
            try:
                maker.rpc("offerdismiss", bad)
            except RuntimeError as exc:
                assert "revoked_on_open" in str(exc), exc
            else:
                raise AssertionError(f"offerdismiss must refuse {bad}")
        # The revival stays live through all of it.
        rows = maker.rpc("listmyoffers")
        assert next(r for r in rows
                    if r["offer_id"] == new_id)["state"] == "live", rows
        print("[e2e] revoke-on-open + revive-as-fresh-post + dismiss OK")
    finally:
        maker.stop()
        board.stop()


def test_private_offer_swap(h):
    """Private (off-market) offers, PRIVATE_OFFERS.md: the maker builds a
    signed offer with `makeprivateoffer` (NOT boardpostoffer) — it is NEVER
    listed on any board — and hands the returned `slip` string to the taker
    over an out-of-band channel (here, a Python variable). The taker calls
    `takeoffer <slip>`; the take travels through the SAME blind relay, both
    legs auto-fund and auto-redeem, and the swap completes — proving an
    off-market swap with zero board listing."""
    board = Corkboard(h.workdir)
    board.start()
    # Unique party names — data dirs are keyed by name and shared across the
    # suite's single Harness; "alice6"/"bob6" are taken (bob6 is encrypted) by
    # the create-import scenario, so reusing them brings up a locked seed.
    maker = Party("alicePO", h, h.workdir, "alice_btcx", "alice_btc",
                  board_url=board.url, auto_fund=True).start()
    taker = Party("bobPO", h, h.workdir, "bob_btcx", "bob_btc",
                  board_url=board.url, auto_fund=True).start()
    try:
        before = balances(h)

        # Maker creates a PRIVATE offer — returns a slip, posts NOTHING.
        slip = maker.rpc(
            "makeprivateoffer", f"btcx:{GIVE_POCX}", f"btc:{GET_BTC}",
            4 * 3600, 2 * 3600, "pact-htlc-v1")["slip"]  # force v1 (PoCX↔BTC defaults to v2)
        assert slip.startswith("pactoffer1:"), f"bad slip: {slip[:40]}"

        # It is tracked locally (for cancel) but NOT on the board.
        mine = maker.rpc("listprivateoffers")["offers"]
        assert len(mine) == 1 and mine[0]["give_asset"] == "btcx", mine
        private_id = mine[0]["offer_id"]
        offers = taker.rpc("boardlistoffers")["offers"]
        assert all(o["swap_id"] != private_id for o in offers), \
            "a private offer leaked onto the board"
        print("[e2e] private offer created off-board (slip handed over out of band)")

        # The friend pastes the slip and takes it — decode + verify happen in
        # pactd; the take relays straight to the maker's mailbox.
        taker.rpc("takeoffer", slip)

        # Drive both daemons to completion (same loop as the corkboard test).
        sid = None
        for round_no in range(12):
            for party in (maker, taker):
                events = party.rpc("tick")["events"]
                for ev in events:
                    print(f"[e2e]   board[{party.name}]: {ev['action']} {ev['detail'][:60]}")
                h.pocx.generate(1, "alice_btcx")
                h.btc.generate(1, "bob_btc")
            swaps_a = maker.rpc("listswaps")
            swaps_b = taker.rpc("listswaps")
            if swaps_a and swaps_b:
                sid = swaps_a[0]["swap_id"]
                states = (swaps_a[0]["state"], swaps_b[0]["state"])
                if states == ("completed", "completed"):
                    print(f"[e2e] private swap {sid} completed in {round_no + 1} rounds")
                    break
        else:
            raise AssertionError(
                f"private swap did not complete: a={swaps_a}, b={swaps_b}")

        # No board listing ever existed for this swap.
        offers = taker.rpc("boardlistoffers")["offers"]
        assert all(o["swap_id"] != sid for o in offers), "private swap appeared on the board"

        after = balances(h)
        assert after["bob_btcx"] >= before["bob_btcx"] + float(GIVE_POCX) - FEE_SLACK
        assert after["alice_btc"] >= before["alice_btc"] + float(GET_BTC) - FEE_SLACK
        print("[e2e] private-offer swap scenario OK")
    finally:
        maker.stop()
        taker.stop()
        board.stop()


def test_settlement_rbf_race_redeem(h):
    """2026-08-10 post-mortem: the redeem nurse RBF-bumps the unconfirmed
    settlement and records the replacement as final_txid — but the PRE-bump
    version wins the mining race (fast chain, replacement not at the miner).
    The record must re-adopt the mined winner (settlement-pointer-heal) and
    complete, instead of error-looping -25 forever in redeemed_b while the
    redeemed coins sit confirmed in the wallet."""
    alice = Party("alice_sr", h, h.workdir, "alice_btcx", "alice_btc").start()
    bob = Party("bob_sr", h, h.workdir, "bob_btcx", "bob_btc").start()
    try:
        before = balances(h)
        sid, m_funded_a, m_funded_b = handshake_and_fund(h, alice, bob, "71")
        alice.cli("recv", "--in", m_funded_b)

        # Scheduler reveals s on chain B; do NOT mine — the redeem must stay
        # unconfirmed so the nurse can act.
        events = alice.tick()
        assert any(e["action"] == "auto-redeem" for e in events), \
            f"no auto-redeem: {events}"
        rec = alice.rpc("getswap", sid)
        v1_txid, v1_hex = rec["final_txid"], rec["final_tx_hex"]

        # Manufacture the market rise the nurse reacts to → RBF replacement.
        alice.rpc("_settestfeerate", 10)
        events = alice.tick()
        assert any(e["action"] == "fee-bump" for e in events), \
            f"no fee-bump: {events}"
        v2_txid = alice.rpc("getswap", sid)["final_txid"]
        assert v2_txid != v1_txid, "nurse did not replace the redeem"

        # The chain picks the version the bookkeeping just abandoned: mine
        # the pre-bump redeem behind the engine's back (generateblock takes
        # raw txs — "the miner never saw the replacement").
        addr = h.btc.rpc("getnewaddress", wallet="bob_btc")
        h.btc.rpc("generateblock", addr, [v1_hex])
        assert v2_txid not in h.btc.rpc("getrawmempool"), \
            "replacement should have been evicted as conflicted"

        # FIX under test: the arm adopts the mined winner instead of
        # rebroadcasting dead hex (-25 tick-error loop, the field wedge).
        drive_until(
            alice,
            lambda evs: any(e["action"] == "settlement-pointer-heal"
                            for e in evs),
            tries=3)
        rec = alice.rpc("getswap", sid)
        assert rec["final_txid"] == v1_txid, \
            f"pointer not repointed to the winner: {rec['final_txid']}"

        # With the winner adopted the confirmation watch converges.
        drive_until(
            alice,
            lambda evs: any(e["action"] == "completed" for e in evs),
            tries=3)
        assert alice.rpc("getswap", sid)["state"] == "completed"

        # Bob extracts s from the WINNING redeem's witness and claims leg A.
        events = bob.tick()
        assert any(e["action"] == "auto-redeem" for e in events), \
            f"no auto-redeem: {events}"
        h.pocx.generate(1, "alice_btcx")
        assert_htlc_spent(h.pocx, m_funded_a, "chain-A")
        assert_htlc_spent(h.btc, m_funded_b, "chain-B")
        after = balances(h)
        assert after["bob_btcx"] >= before["bob_btcx"] + float(GIVE_POCX) - FEE_SLACK
        assert after["alice_btc"] >= before["alice_btc"] + float(GET_BTC) - FEE_SLACK
        print("[e2e] settlement RBF race (redeem) scenario OK")
    finally:
        alice.stop()
        bob.stop()


def test_settlement_rbf_race_refund(h):
    """Refund twin of the settlement RBF race: Bob's leg-B refund is
    nurse-bumped, the pre-bump version is mined behind the engine's back,
    and the pointer must heal onto the winner instead of wedging."""
    alice = Party("alice_srr", h, h.workdir, "alice_btcx", "alice_btc").start()
    bob = Party("bob_srr", h, h.workdir, "bob_btcx", "bob_btc").start()
    try:
        before = balances(h)
        sid, m_funded_a, m_funded_b = handshake_and_fund(h, alice, bob, "72")

        # Both offline through the completion window; timelocks pass.
        h.advance_time(5 * 3600)

        # Bob reclaims leg B; leave the refund unconfirmed.
        events = bob.tick()
        assert any(e["action"] == "auto-refund" for e in events), \
            f"no auto-refund: {events}"
        rec = bob.rpc("getswap", sid)
        v1_txid, v1_hex = rec["final_txid"], rec["final_tx_hex"]

        bob.rpc("_settestfeerate", 10)
        events = bob.tick()
        assert any(e["action"] == "fee-bump" for e in events), \
            f"no fee-bump: {events}"
        v2_txid = bob.rpc("getswap", sid)["final_txid"]
        assert v2_txid != v1_txid, "nurse did not replace the refund"

        addr = h.btc.rpc("getnewaddress", wallet="bob_btc")
        h.btc.rpc("generateblock", addr, [v1_hex])
        assert v2_txid not in h.btc.rpc("getrawmempool"), \
            "replacement should have been evicted as conflicted"

        drive_until(
            bob,
            lambda evs: any(e["action"] == "settlement-pointer-heal"
                            for e in evs),
            tries=3)
        rec = bob.rpc("getswap", sid)
        assert rec["final_txid"] == v1_txid, \
            f"pointer not repointed to the winner: {rec['final_txid']}"
        assert rec["state"] == "refunded", rec["state"]

        # Alice reclaims leg A as usual; nobody ends up with counterparty funds.
        events = alice.tick()
        assert any(e["action"] == "auto-refund" for e in events), \
            f"no auto-refund: {events}"
        h.pocx.generate(1, "alice_btcx")
        after = balances(h)
        assert after["bob_btcx"] <= before["bob_btcx"] + FEE_SLACK
        assert after["alice_btc"] <= before["alice_btc"] + FEE_SLACK
        print("[e2e] settlement RBF race (refund) scenario OK")
    finally:
        alice.stop()
        bob.stop()


def test_sibling_funding_queue_v1(h):
    """2026-08-09 post-mortem: two swaps funding from the same single-coin
    wallet. On the unfixed engine the second funding chained on the first's
    UNCONFIRMED change; the funding nurse then RBF-replaced the parent and
    permanently orphaned the child (swap wedged, every exit closed). Fixed:
    fundings spend confirmed coins only — the second funding QUEUES behind
    the first's confirmation (surviving the C8 pre-funding timeout), the
    nurse can bump the parent freely (no swap descendants can exist), and
    both swaps complete."""
    # A dedicated wallet holding 120 POCX in ONE coin: enough total for two
    # 50-POCX legs, but only one confirmed coin at a time.
    h.pocx.create_wallet("alice_solo_btcx")
    solo_addr = h.pocx.rpc("getnewaddress", wallet="alice_solo_btcx")
    h.pocx.rpc("sendtoaddress", solo_addr, 120.0, wallet="alice_btcx")
    h.pocx.generate(1, "alice_btcx")

    alice = Party("alice_sq", h, h.workdir, "alice_solo_btcx", "alice_btc",
                  auto_fund=True,
                  pocx_url=h.pocx.rpc_url(wallet="alice_solo_btcx"),
                  extra_env={"PACT_TEST_PREFUNDING_TIMEOUT_SECS": "10"}).start()
    bob = Party("bob_sq", h, h.workdir, "bob_btcx", "bob_btc",
                auto_fund=True).start()
    try:
        t2, t1 = regtest_timelocks(h)
        sids = []
        for i in (1, 2):
            m_init = msg(h.workdir, f"8{i}_init.json")
            m_accept = msg(h.workdir, f"8{i}_accept.json")
            alice.cli("offer", "--give", f"btcx:{GIVE_POCX}",
                      "--get", f"btc:{GET_BTC}",
                      "--t1", str(t1), "--t2", str(t2), "--out", m_init)
            sids.append(swap_id_from(m_init))
            bob.cli("accept", "--in", m_init, "--out", m_accept)
            alice.cli("recv", "--in", m_accept)

        # One tick funds ONE swap from the lone confirmed coin; the other
        # must QUEUE (confirmed coins short, own pending change covers it).
        # The unfixed engine instead chained the second funding on the
        # first's unconfirmed change — the orphaning hazard.
        events = alice.tick()
        funded = [e["swap_id"] for e in events if e["action"] == "auto-fund"]
        queued = [e["swap_id"] for e in events if e["action"] == "funding-queued"]
        assert len(funded) == 1 and len(queued) == 1, f"expected 1 fund + 1 queue: {events}"
        assert set(funded + queued) == set(sids), events
        second = queued[0]
        rec2 = alice.rpc("getswap", second)
        assert rec2["htlc_a_txid"] is None, rec2
        assert rec2["state"] == "accepted", rec2
        # Chain probe: exactly one funding in the mempool, nothing chained.
        pool = h.pocx.rpc("getrawmempool")
        assert len(pool) == 1, f"second funding must not chain: {pool}"

        # C8 survival: outlive the (shrunk) pre-funding timeout — a queued
        # funding is a wait, not a stale handshake to abort.
        time.sleep(12)
        events = alice.tick()
        assert any(e["action"] == "funding-queued" and e["swap_id"] == second
                   for e in events), f"queued swap aborted?: {events}"
        assert alice.rpc("getswap", second)["state"] == "accepted"

        # The nurse can act freely on the parent — descendants can't exist.
        alice.rpc("_settestfeerate", 10)
        events = alice.tick()
        assert any(e["action"] == "funding-fee-bump" for e in events), events
        alice.rpc("_settestfeerate", 0)

        # One confirmation frees the queue: the (bumped) funding confirms,
        # its change is spendable, the second swap funds.
        h.pocx.generate(1, "alice_btcx")
        drive_until(
            alice,
            lambda evs: any(e["action"] == "auto-fund" and e["swap_id"] == second
                            for e in evs),
            tries=3)
        assert alice.rpc("getswap", second)["htlc_a_txid"], "second funding missing"

        # Autopilot both swaps to completion: bob chain-watches leg A (no
        # relay is wired here), funds leg B, alice reveals, bob claims.
        for _ in range(12):
            alice.tick()
            bob.tick()
            h.pocx.generate(1, "alice_btcx")
            h.btc.generate(1, "bob_btc")
            states = [alice.rpc("getswap", s)["state"] for s in sids]
            if states == ["completed", "completed"]:
                break
        states = [alice.rpc("getswap", s)["state"] for s in sids]
        assert states == ["completed", "completed"], states
        print("[e2e] sibling funding queue scenario OK")
    finally:
        alice.stop()
        bob.stop()


def test_funding_bump_descendant_belt(h):
    """Belt for the 2026-08-09 shape that hard-P2 cannot forbid: an ORDINARY
    wallet send the user chains on a swap funding's unconfirmed change. The
    funding nurse must refuse the RBF (funding-bump-skipped-descendants)
    instead of orphaning the user's payment."""
    h.pocx.create_wallet("alice_desc_btcx")
    solo_addr = h.pocx.rpc("getnewaddress", wallet="alice_desc_btcx")
    h.pocx.rpc("sendtoaddress", solo_addr, 120.0, wallet="alice_btcx")
    h.pocx.generate(1, "alice_btcx")

    alice = Party("alice_db", h, h.workdir, "alice_desc_btcx", "alice_btc",
                  auto_fund=True,
                  pocx_url=h.pocx.rpc_url(wallet="alice_desc_btcx")).start()
    bob = Party("bob_db", h, h.workdir, "bob_btcx", "bob_btc",
                auto_fund=True).start()
    try:
        t2, t1 = regtest_timelocks(h)
        m_init = msg(h.workdir, "85_init.json")
        m_accept = msg(h.workdir, "85_accept.json")
        alice.cli("offer", "--give", f"btcx:{GIVE_POCX}",
                  "--get", f"btc:{GET_BTC}",
                  "--t1", str(t1), "--t2", str(t2), "--out", m_init)
        sid = swap_id_from(m_init)
        bob.cli("accept", "--in", m_init, "--out", m_accept)
        alice.cli("recv", "--in", m_accept)

        events = alice.tick()
        assert any(e["action"] == "auto-fund" for e in events), events
        fund_txid = alice.rpc("getswap", sid)["htlc_a_txid"]

        # The user chains an ordinary send on the funding's unconfirmed
        # change (the only coin left in this wallet) — allowed on purpose.
        self_addr = alice.rpc("getnewaddress", "btcx")["address"]
        child_txid = alice.rpc("sendtoaddress", "btcx", self_addr, "5.0")["txid"]
        entry = h.pocx.rpc("getmempoolentry", child_txid)
        assert fund_txid in entry["depends"], \
            f"child should ride on the funding: {entry}"

        # Market rises: the nurse must SKIP the bump (it would orphan the
        # child), with the dedicated event — and the child must survive.
        alice.rpc("_settestfeerate", 10)
        events = alice.tick()
        assert any(e["action"] == "funding-bump-skipped-descendants"
                   for e in events), events
        assert alice.rpc("getswap", sid)["htlc_a_txid"] == fund_txid
        assert child_txid in h.pocx.rpc("getrawmempool")
        alice.rpc("_settestfeerate", 0)

        # The swap still completes normally once the funding confirms.
        for _ in range(12):
            alice.tick()
            bob.tick()
            h.pocx.generate(1, "alice_btcx")
            h.btc.generate(1, "bob_btc")
            if alice.rpc("getswap", sid)["state"] == "completed":
                break
        assert alice.rpc("getswap", sid)["state"] == "completed"
        print("[e2e] funding-bump descendant belt scenario OK")
    finally:
        alice.stop()
        bob.stop()


class BroadcastRecoveryV1(PactTestFramework):
    """Recover a lost funding response and a pre-upgrade lost claim write."""
    def run_test(self):
        import sqlite3
        h = self.h
        alice = Party("wal-alice", h, h.workdir, "alice_btcx", "alice_btc").start()
        bob = Party("wal-bob", h, h.workdir, "bob_btcx", "bob_btc").start()
        def rewrite(sid, changes, pending=False):
            alice.stop()
            with sqlite3.connect(os.path.join(alice.data_dir, "pact.sqlite")) as db:
                row = json.loads(db.execute("SELECT record FROM swaps WHERE swap_id=?", (sid,)).fetchone()[0])
                row.update(changes)
                db.execute("UPDATE swaps SET record=? WHERE swap_id=?", (json.dumps(row), sid))
                db.execute("DELETE FROM meta WHERE key=?", (f"claim_pending:{sid}",))
                if pending:
                    db.execute("UPDATE meta SET value='pending' WHERE key=?", (f"funding_attempt:{sid}:a",))
            alice.start()
        try:
            t2, t1 = regtest_timelocks(h)
            init, accept, fa, fb = [msg(h.workdir, f"wal-{n}.json") for n in ["init", "accept", "fa", "fb"]]
            alice.cli("offer", "--give", f"btcx:{GIVE_POCX}", "--get", f"btc:{GET_BTC}",
                      "--t1", str(t1), "--t2", str(t2), "--out", init)
            sid = swap_id_from(init)
            bob.cli("accept", "--in", init, "--out", accept)
            alice.cli("recv", "--in", accept)
            alice.cli("fund", "--swap", sid, "--out", fa)
            original = load_msg(fa)["body"]["txid"]
            before = set(h.pocx.rpc("getrawmempool"))
            rewrite(sid, dict(state="accepted", htlc_a_txid=None, htlc_a_vout=None,
                             htlc_a_height=None, refund_tx_hex=None), pending=True)
            alice.cli("fund", "--swap", sid, "--out", fa)
            assert load_msg(fa)["body"]["txid"] == original
            assert set(h.pocx.rpc("getrawmempool")) == before, "ambiguous funding sent twice"
            h.pocx.generate(1, "alice_btcx")
            bob.cli("recv", "--in", fa)
            bob.cli("fund", "--swap", sid, "--out", fb)
            h.btc.generate(1, "bob_btc")
            alice.cli("recv", "--in", fb)
            alice.cli("redeem", "--swap", sid)
            rewrite(sid, dict(state="funded_b", final_txid=None, final_tx_hex=None, preimage=None, settled=False))
            events = alice.tick()
            assert any(e["action"] == "claim-recovered" for e in events), events
            rec = alice.rpc("listswaps")[0]
            assert rec["state"] == "redeemed_b" and rec["final_tx_hex"]
            h.advance_time(8 * 3600)
            bob.cli("redeem", "--swap", sid)
            h.pocx.generate(1, "alice_btcx")
            assert_htlc_spent(h.pocx, fa, "late-public-secret claim")
            print("[e2e] recovered ambiguous funding, lost claim write and late claim")
        finally:
            alice.stop()
            bob.stop()


class CompleteSwap(PactTestFramework):
    def run_test(self):
        test_complete_swap(self.h)


class Refund(PactTestFramework):
    def run_test(self):
        test_refund(self.h)


class DaemonAutopilotSwap(PactTestFramework):
    def run_test(self):
        test_daemon_autopilot_swap(self.h)


class DaemonAutopilotRefund(PactTestFramework):
    def run_test(self):
        test_daemon_autopilot_refund(self.h)


class ChainWatchedFunding(PactTestFramework):
    def run_test(self):
        test_chain_watched_funding(self.h)


class FundingFeeBumpV1(PactTestFramework):
    def run_test(self):
        test_funding_fee_bump_v1(self.h)


class FundingRbfPointerResync(PactTestFramework):
    def run_test(self):
        test_funding_rbf_pointer_resync(self.h)


class TakerDisplayFollowsRbf(PactTestFramework):
    def run_test(self):
        test_taker_display_follows_rbf(self.h)


class SettlementRbfRaceRedeem(PactTestFramework):
    def run_test(self):
        test_settlement_rbf_race_redeem(self.h)


class SettlementRbfRaceRefund(PactTestFramework):
    def run_test(self):
        test_settlement_rbf_race_refund(self.h)


class SiblingFundingQueueV1(PactTestFramework):
    def run_test(self):
        test_sibling_funding_queue_v1(self.h)


class RefundSurvivesOtherChainOutage(PactTestFramework):
    def run_test(self):
        test_refund_survives_other_chain_outage(self.h)


class V1SwapLtcLegB(PactTestFramework):
    with_ltc = True
    def run_test(self):
        test_v1_swap_ltc_leg_b(self.h)


class CoinFingerprintMismatch(PactTestFramework):
    with_ltc = True
    def run_test(self):
        test_coin_fingerprint_mismatch(self.h)


class FundingBumpDescendantBelt(PactTestFramework):
    def run_test(self):
        test_funding_bump_descendant_belt(self.h)


class BalanceValidation(PactTestFramework):
    def run_test(self):
        test_balance_validation(self.h)


class CreateImportThenSwap(PactTestFramework):
    def run_test(self):
        test_create_import_then_swap(self.h)


class CoinSetup(PactTestFramework):
    def run_test(self):
        test_coin_setup(self.h)


class CorkboardSwap(PactTestFramework):
    def run_test(self):
        test_corkboard_swap(self.h)


class OfferRevokeOnOpen(PactTestFramework):
    def run_test(self):
        test_offer_revoke_on_open(self.h)


class BoardResetRecovery(PactTestFramework):
    def run_test(self):
        test_board_reset_recovery(self.h)


class NostrRelaySwap(PactTestFramework):
    def run_test(self):
        test_nostr_relay_swap(self.h)


class ConcurrentDrainNoDoubleSend(PactTestFramework):
    def run_test(self):
        test_concurrent_drain_no_double_send(self.h)


class PrivateOfferSwap(PactTestFramework):
    def run_test(self):
        test_private_offer_swap(self.h)


class LateClaimAfterRefundV1(PactTestFramework):
    def run_test(self):
        test_complete_swap(self.h, late_refund=True)


class SettlementRecoveryParticipantConflictV1(PactTestFramework):
    def run_test(self):
        test_complete_swap(self.h, recovery="participant_conflict")


class SettlementRecoveryInitiatorConflictV1(PactTestFramework):
    def run_test(self):
        test_complete_swap(self.h, recovery="initiator_conflict")


class SettlementRecoveryEvictedRevealV1(PactTestFramework):
    def run_test(self):
        test_complete_swap(self.h, recovery="evicted")


class SettlementRecoveryRevealOutageV1(PactTestFramework):
    def run_test(self):
        test_complete_swap(self.h, recovery="outage")


class SettlementRecoveryFinalRevealV1(PactTestFramework):
    def run_test(self):
        test_complete_swap(self.h, recovery="final")


class SettlementRecoveryShallowRevealV1(PactTestFramework):
    def run_test(self):
        test_complete_swap(self.h, recovery="shallow")


class SettlementRecoveryLostRefundV1(PactTestFramework):
    def run_test(self):
        test_complete_swap(self.h, recovery="lost_refund")


SCENARIOS = [
    SettlementRecoveryParticipantConflictV1,
    SettlementRecoveryInitiatorConflictV1,
    SettlementRecoveryEvictedRevealV1,
    SettlementRecoveryRevealOutageV1,
    SettlementRecoveryFinalRevealV1,
    SettlementRecoveryShallowRevealV1,
    SettlementRecoveryLostRefundV1,
    LateClaimAfterRefundV1,
    BroadcastRecoveryV1,
    CompleteSwap,
    Refund,
    DaemonAutopilotSwap,
    DaemonAutopilotRefund,
    ChainWatchedFunding,
    FundingFeeBumpV1,
    FundingRbfPointerResync,
    TakerDisplayFollowsRbf,
    SettlementRbfRaceRedeem,
    SettlementRbfRaceRefund,
    SiblingFundingQueueV1,
    RefundSurvivesOtherChainOutage,
    V1SwapLtcLegB,
    CoinFingerprintMismatch,
    FundingBumpDescendantBelt,
    BalanceValidation,
    CreateImportThenSwap,
    CoinSetup,
    CorkboardSwap,
    OfferRevokeOnOpen,
    BoardResetRecovery,
    NostrRelaySwap,
    ConcurrentDrainNoDoubleSend,
    PrivateOfferSwap,
]


if __name__ == "__main__":
    run_scenarios(SCENARIOS)
