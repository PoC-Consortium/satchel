#!/usr/bin/env python3
"""USDT-on-TRON end-to-end: v1 swaps between a Bitcoin regtest node and a local
TRON private chain, each party running its own pactd — the account leg through
the real contract, the BTC leg through the real HTLC script.

Needs, beyond the usual harness binaries:
  * pactd built with the account leg:
      cargo build --manifest-path pact/Cargo.toml -p pactd -p pact-cli \
          --features pactd/account-coins
  * a running TRON node (framework/tron.py):
      docker run -d --name tre -p 9090:9090 tronbox/tre:dev
  * the deploy helper's deps:  (cd spike/usdt-tron && npm ci)

It is therefore NOT part of the default sweep (test_runner.py); run it directly:

  python tests/usdt_tron.py --no-build [--filter SUBSTR] [--keep]

Clocks: the TRON chain runs on the wall clock (it has no mocktime), so these
scenarios put the BTC node on the wall clock too (`btc_wall_clock`) — timelocks
are absolute and shared by both legs. A timelock therefore matures only by
really waiting: the refund scenarios use timelocks about a minute away.
"""

import os
import sys
import time

sys.path.insert(0, os.path.normpath(
    os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")))

from framework.daemon import Party  # noqa: E402
from framework.services import NostrRelay  # noqa: E402
from framework.testbase import PactTestFramework, run_scenarios  # noqa: E402
from framework.tron import COIN_ID, TronNode  # noqa: E402
from framework.util import msg, swap_id_from, wait_until  # noqa: E402

USDT = "25"               # the USDT leg, whole tokens …
USDT_UNITS = 25_000_000   # … and in base units (6 decimals)
BTC = "0.001"
BTC_SAT = 100_000
FUNDED_BTC_WALLET = "bob_btc"     # the harness's funded BTC wallet
EMPTY_BTC_WALLET = "alice_btc"
START_TRX = 500                   # gas money for each party's TRON account


def tron_party(name, h, tron, btc_wallet, trx=START_TRX, **kwargs):
    """A party with BTC and USDT-TRON attached. Its TRON account is funded with
    gas (TRX) only; USDT goes to whoever sells it."""
    pocx_wallet = "alice_btcx" if btc_wallet == FUNDED_BTC_WALLET else "bob_btcx"
    party = Party(name, h, h.workdir, pocx_wallet, btc_wallet,
                  extra_coins=[tron.coin()], extra_env=tron.env(), **kwargs).start()
    party.tron_address = party.rpc("getnewaddress", COIN_ID)["address"]
    if trx:
        tron.fund(party.tron_address, trx=trx)
    return party


def usdt_balance(party):
    return party.rpc("getbalance", COIN_ID)["balance_sat"]


def btc_balance_sat(h, wallet):
    return round(float(h.btc.rpc("getbalance", wallet=wallet)) * 1e8)


def state(party):
    return party.rpc("listswaps")[0]["state"]


def timelocks(h, tron, t2_in=2 * 3600, gap=2 * 3600):
    """(t2, t1) after both clocks: the BTC mock clock and the TRON wall clock."""
    now = max(int(h.btc.rpc("getblockchaininfo")["time"]), tron.now())
    return now + t2_in, now + t2_in + gap


def handshake(h, initiator, participant, give, get, t1, t2, prefix):
    m_init = msg(h.workdir, f"{prefix}_init.json")
    m_accept = msg(h.workdir, f"{prefix}_accept.json")
    initiator.cli("offer", "--give", give, "--get", get,
                  "--t1", str(t1), "--t2", str(t2), "--out", m_init)
    participant.cli("accept", "--in", m_init, "--out", m_accept)
    initiator.cli("recv", "--in", m_accept)
    return swap_id_from(m_init)


def drive(h, tron, parties, done, what, rounds=40):
    """Tick the given parties (a party left out is asleep), then let both chains
    move one block, until done()."""
    for _ in range(rounds):
        for party in parties:
            party.tick()
        h.btc.generate(1, FUNDED_BTC_WALLET)
        tron.mine()
        if done():
            return
    raise AssertionError(
        f"{what}: not reached after {rounds} rounds "
        f"({', '.join(f'{p.name}={state(p)}' for p in parties)})")


def wait_past(h, tron, unix_time):
    """Really wait until BOTH chains' clocks are past `unix_time`: the TRON
    block time, and Bitcoin's median time (12 blocks stamped at the wall clock
    carry the median there)."""
    tron.wait_until_time(unix_time)
    h.btc.set_mocktime(int(time.time()))
    h.btc.generate(12, FUNDED_BTC_WALLET)
    assert h.btc.median_time() > unix_time and tron.now() > unix_time


def test_usdt_for_btc(h):
    """USDT-TRON is leg A (the initiator sells USDT), BTC is leg B. The whole
    swap is driven by the scheduler alone — no `funded` messages are exchanged;
    each side finds the other's lock on its chain."""
    tron = TronNode(h.workdir).start()
    alice = tron_party("alice", h, tron, EMPTY_BTC_WALLET)   # sells USDT for BTC
    bob = tron_party("bob", h, tron, FUNDED_BTC_WALLET)      # sells BTC for USDT
    try:
        tron.fund(alice.tron_address, usdt_units=USDT_UNITS)
        assert usdt_balance(alice) == USDT_UNITS and usdt_balance(bob) == 0
        btc_before = btc_balance_sat(h, EMPTY_BTC_WALLET)

        t2, t1 = timelocks(h, tron)
        handshake(h, alice, bob, f"{COIN_ID}:{USDT}", f"btc:{BTC}", t1, t2, "ua")
        drive(h, tron, (alice, bob),
              lambda: state(alice) == "completed" and state(bob) == "completed",
              "USDT-for-BTC swap")

        assert usdt_balance(alice) == 0, usdt_balance(alice)
        assert usdt_balance(bob) == USDT_UNITS, usdt_balance(bob)
        gained = btc_balance_sat(h, EMPTY_BTC_WALLET) - btc_before
        assert BTC_SAT - 20_000 <= gained <= BTC_SAT, f"alice gained {gained} sat"
        print("[e2e] USDT-for-BTC swap OK")
    finally:
        alice.stop()
        bob.stop()


def test_btc_for_usdt(h):
    """The mirror: BTC is leg A (the initiator sells BTC), USDT-TRON is leg B —
    so the secret is revealed on the TRON contract and read back from there."""
    tron = TronNode(h.workdir).start()
    alice = tron_party("alice", h, tron, FUNDED_BTC_WALLET)  # sells BTC for USDT
    bob = tron_party("bob", h, tron, EMPTY_BTC_WALLET)       # sells USDT for BTC
    try:
        tron.fund(bob.tron_address, usdt_units=USDT_UNITS)
        btc_before = btc_balance_sat(h, EMPTY_BTC_WALLET)

        t2, t1 = timelocks(h, tron)
        handshake(h, alice, bob, f"btc:{BTC}", f"{COIN_ID}:{USDT}", t1, t2, "bu")
        drive(h, tron, (alice, bob),
              lambda: state(alice) == "completed" and state(bob) == "completed",
              "BTC-for-USDT swap")

        assert usdt_balance(alice) == USDT_UNITS, usdt_balance(alice)
        assert usdt_balance(bob) == 0, usdt_balance(bob)
        gained = btc_balance_sat(h, EMPTY_BTC_WALLET) - btc_before
        assert BTC_SAT - 20_000 <= gained <= BTC_SAT, f"bob gained {gained} sat"
        print("[e2e] BTC-for-USDT swap OK")
    finally:
        alice.stop()
        bob.stop()


def test_refunds_usdt_leg_b(h):
    """BTC is leg A, USDT-TRON is leg B. Both legs are funded, then Alice (who
    would reveal the secret by claiming the USDT) falls asleep past T2.

    The contract's claim has NO upper time bound, so nothing on-chain stops a
    late claim — only the engine does. A claim after T2 would reveal the secret
    while Bob can already take his USDT back, handing him both legs. So when
    Alice wakes up she must refuse to claim; Bob reclaims his USDT, and Alice
    her BTC once T1 passes."""
    tron = TronNode(h.workdir).start()
    alice = tron_party("alice", h, tron, FUNDED_BTC_WALLET)  # sells BTC for USDT
    bob = tron_party("bob", h, tron, EMPTY_BTC_WALLET)       # sells USDT for BTC
    try:
        tron.fund(bob.tron_address, usdt_units=USDT_UNITS)
        t2, t1 = timelocks(h, tron, t2_in=90, gap=60)
        handshake(h, alice, bob, f"btc:{BTC}", f"{COIN_ID}:{USDT}", t1, t2, "rb")
        # Bob funds last in a round, so Alice has not yet seen his lock.
        drive(h, tron, (alice, bob), lambda: state(bob) == "funded_b", "both legs funded")
        assert usdt_balance(bob) == 0, "Bob's USDT is locked in the contract"
        assert time.time() < t2, "setup overran T2 — the scenario proves nothing"

        wait_past(h, tron, t2)
        # Alice wakes up late: she sees the lock but must not reveal.
        refusals = 0
        for _ in range(4):
            events = alice.tick()
            assert not any("redeem" in e["action"] for e in events), events
            refusals += sum(e["action"] == "reveal-refused" for e in events)
        assert refusals, "Alice held back without saying why (no reveal-refused event)"
        assert state(alice) not in ("redeemed_b", "completed"), state(alice)
        assert usdt_balance(alice) == 0, "Alice claimed after the reveal deadline"

        drive(h, tron, (bob,),
              lambda: state(bob) == "refunded" and usdt_balance(bob) == USDT_UNITS,
              "Bob's USDT refund")
        wait_past(h, tron, t1)
        drive(h, tron, (alice,), lambda: state(alice) == "refunded", "Alice's BTC refund")
        assert usdt_balance(alice) == 0 and usdt_balance(bob) == USDT_UNITS
        print("[e2e] late-reveal refusal + both refunds (USDT leg B) OK")
    finally:
        alice.stop()
        bob.stop()


def test_refunds_usdt_leg_a(h):
    """USDT-TRON is leg A, BTC is leg B. Both legs are funded, then Alice never
    reveals. Bob reclaims his BTC after T2, Alice her USDT after T1 — the
    contract refund, on the TRON chain's own clock."""
    tron = TronNode(h.workdir).start()
    alice = tron_party("alice", h, tron, EMPTY_BTC_WALLET)   # sells USDT for BTC
    bob = tron_party("bob", h, tron, FUNDED_BTC_WALLET)      # sells BTC for USDT
    try:
        tron.fund(alice.tron_address, usdt_units=USDT_UNITS)
        t2, t1 = timelocks(h, tron, t2_in=90, gap=60)
        handshake(h, alice, bob, f"{COIN_ID}:{USDT}", f"btc:{BTC}", t1, t2, "ra")
        drive(h, tron, (alice, bob), lambda: state(bob) == "funded_b", "both legs funded")
        assert usdt_balance(alice) == 0, "Alice's USDT is locked in the contract"
        assert time.time() < t2, "setup overran T2 — the scenario proves nothing"

        wait_past(h, tron, t2)
        drive(h, tron, (bob,), lambda: state(bob) == "refunded", "Bob's BTC refund")
        assert usdt_balance(alice) == 0, "Alice's USDT refund is not due before T1"
        wait_past(h, tron, t1)
        drive(h, tron, (alice,),
              lambda: state(alice) == "refunded" and usdt_balance(alice) == USDT_UNITS,
              "Alice's USDT refund")
        assert usdt_balance(bob) == 0
        print("[e2e] both refunds (USDT leg A) OK")
    finally:
        alice.stop()
        bob.stop()


def board_swap(h, give, get, maker_btc, taker_btc, usdt_to, label):
    """A swap started the way the app starts one: the maker posts an offer to
    the board (a live Nostr relay), the taker takes it, and the handshake and
    every later step run from the two schedulers."""
    tron = TronNode(h.workdir).start()
    relay = NostrRelay(h.workdir)
    relay.start()
    maker = tron_party("maker", h, tron, maker_btc,
                       nostr_relays=relay.ws_url, auto_fund=True)
    taker = tron_party("taker", h, tron, taker_btc,
                       nostr_relays=relay.ws_url, auto_fund=True)
    try:
        seller = maker if usdt_to == "taker" else taker
        buyer = taker if usdt_to == "taker" else maker
        tron.fund(seller.tron_address, usdt_units=USDT_UNITS)
        # The coin and its pair are listed, as the app's screens need them.
        coin = next(c for c in maker.rpc("listcoins")["coins"] if c["id"] == COIN_ID)
        assert coin["kind"] == "account" and coin["status"] == "ok", coin
        assert coin["address"] == maker.tron_address, coin
        assert any({p["coin_a"], p["coin_b"]} == {"btc", COIN_ID} and p["available"]
                   for p in maker.rpc("listpairs")["pairs"])
        offer_id = maker.rpc("boardpostoffer", give, get, 4 * 3600, 2 * 3600,
                             "pact-htlc-v1")["offer_id"]

        def offer_seen():
            maker.rpc("tick")
            taker.rpc("tick")
            return any(o["swap_id"] == offer_id
                       for o in taker.rpc("boardlistoffers")["offers"])

        wait_until(offer_seen, timeout=60, poll=0.25,
                   what="offer propagation over the Nostr relay")
        taker.rpc("boardtake", offer_id)

        def completed():
            for party in (maker, taker):
                party.tick()
            h.btc.generate(1, FUNDED_BTC_WALLET)
            tron.mine()
            return all(any(s["state"] == "completed" for s in p.rpc("listswaps"))
                       for p in (maker, taker))

        wait_until(completed, timeout=180, poll=0.25, what=f"{label} completion")
        assert usdt_balance(seller) == 0, usdt_balance(seller)
        assert usdt_balance(buyer) == USDT_UNITS, usdt_balance(buyer)
        print(f"[e2e] {label} OK")
    finally:
        maker.stop()
        taker.stop()
        relay.stop()


def test_board_usdt_for_btc(h):
    """The maker offers USDT for BTC on the board (USDT-TRON is leg A)."""
    board_swap(h, f"{COIN_ID}:{USDT}", f"btc:{BTC}", EMPTY_BTC_WALLET,
               FUNDED_BTC_WALLET, "taker", "board swap, maker sells USDT")


def test_board_btc_for_usdt(h):
    """The maker offers BTC for USDT on the board (USDT-TRON is leg B)."""
    board_swap(h, f"btc:{BTC}", f"{COIN_ID}:{USDT}", FUNDED_BTC_WALLET,
               EMPTY_BTC_WALLET, "maker", "board swap, maker sells BTC")


def test_second_machines(h):
    """Second machines on the same seed. The USDT buyer's machine dies with
    both legs locked; its standby takes the swap over and completes it on the
    ORIGINAL Bitcoin lock, claiming the USDT. A standby of the seller only
    ever watches, and drops the swap from its list once it is over."""
    tron = TronNode(h.workdir).start()
    relay = NostrRelay(h.workdir)
    relay.start()

    def party(name, btc_wallet, mnemonic=None):
        pocx_wallet = "alice_btcx" if btc_wallet == FUNDED_BTC_WALLET else "bob_btcx"
        p = Party(name, h, h.workdir, pocx_wallet, btc_wallet,
                  extra_coins=[tron.coin()], extra_env=tron.env(),
                  nostr_relays=relay.ws_url, auto_fund=True,
                  auto_init=False).start()
        parties.append(p)
        p.mnemonic = p.setup_seed(mnemonic=mnemonic)
        p.tron_address = p.rpc("getnewaddress", COIN_ID)["address"]
        return p

    def swap_of(p, sid):
        return next((s for s in p.rpc("listswaps") if s["swap_id"] == sid), None)

    parties = []
    try:
        maker = party("maker", EMPTY_BTC_WALLET)     # sells USDT: leg A, initiator
        taker = party("taker", FUNDED_BTC_WALLET)    # pays BTC: leg B, participant
        taker_sb = party("takersb", FUNDED_BTC_WALLET, taker.mnemonic)
        maker_sb = party("makersb", EMPTY_BTC_WALLET, maker.mnemonic)
        # One seed, one account: the standby IS the same TRON wallet.
        assert taker_sb.tron_address == taker.tron_address
        assert maker_sb.tron_address == maker.tron_address
        tron.fund(maker.tron_address, usdt_units=USDT_UNITS, trx=START_TRX)
        tron.fund(taker.tron_address, trx=START_TRX)

        offer_id = maker.rpc("boardpostoffer", f"{COIN_ID}:{USDT}", f"btc:{BTC}",
                             4 * 3600, 2 * 3600, "pact-htlc-v1")["offer_id"]

        def offer_seen():
            for p in parties:
                p.rpc("tick")
            return any(o["swap_id"] == offer_id
                       for o in taker.rpc("boardlistoffers")["offers"])

        wait_until(offer_seen, timeout=60, poll=0.25, what="offer propagation")
        taker.rpc("boardtake", offer_id)

        # Drive until the taker has locked its BTC. No BTC block is mined, so
        # the maker cannot see leg B confirmed and reveal before the takeover.
        standby_events = []

        def taker_locked():
            maker.tick()
            taker.tick()
            for sb in (taker_sb, maker_sb):
                standby_events.extend(ev["action"] for ev in sb.tick())
            tron.mine()
            return any(s.get("htlc_b_txid") for s in taker.rpc("listswaps"))

        wait_until(taker_locked, timeout=120, poll=0.25, what="both legs locked")
        sid = taker.rpc("listswaps")[0]["swap_id"]
        pre_b = swap_of(taker, sid)["htlc_b_txid"]
        for bad in ("account-fund", "utxo-fund", "account-redeem", "utxo-redeem"):
            assert bad not in standby_events, f"a standby acted: {standby_events}"
        taker.rpc("tick")
        time.sleep(1)
        print(f"[e2e] both legs locked (B {pre_b[:16]}) - killing the taker")
        taker.proc.kill()
        taker.proc.wait(timeout=15)
        taker.proc = None

        def followed():
            taker_sb.tick()
            return swap_of(taker_sb, sid) is not None

        wait_until(followed, timeout=90, poll=0.5, what="the standby following the swap")
        assert swap_of(taker_sb, sid).get("source") == "foreign", swap_of(taker_sb, sid)
        taker_sb.rpc("takeover", sid)
        assert swap_of(taker_sb, sid).get("source") == "local", swap_of(taker_sb, sid)

        watched = []

        def completed():
            maker.tick()
            taker_sb.tick()
            maker_sb.tick()
            watched.append(swap_of(maker_sb, sid) is not None)
            h.btc.generate(1, FUNDED_BTC_WALLET)
            tron.mine()
            return all(s is not None and s["state"] == "completed"
                       for s in (swap_of(maker, sid), swap_of(taker_sb, sid)))

        wait_until(completed, timeout=180, poll=0.25, what="completion after takeover")
        assert swap_of(taker_sb, sid)["htlc_b_txid"] == pre_b, "leg B was funded twice"
        assert usdt_balance(maker) == 0, usdt_balance(maker)
        assert usdt_balance(taker_sb) == USDT_UNITS, usdt_balance(taker_sb)
        assert any(watched), "the seller's standby never followed the swap"

        def let_go():
            maker_sb.tick()
            h.btc.generate(1, FUNDED_BTC_WALLET)
            tron.mine()
            return swap_of(maker_sb, sid) is None

        wait_until(let_go, timeout=120, poll=0.5,
                   what="the seller's standby dropping the finished swap")
        print("[e2e] second machines OK: takeover completed on the original lock; "
              "the watching standby let go")
    finally:
        for p in parties:
            try:
                p.stop()
            except Exception:  # noqa: BLE001
                pass
        relay.stop()


def test_standby_reclaims_usdt(h):
    """The USDT seller's machine dies with its USDT locked and the buyer gone
    before locking any Bitcoin. The Bitcoin backend here is a plain node with
    no address index: it cannot tell "never funded" from "funded and spent"
    for the buyer's lock. The standby must take the swap over all the same —
    its own lock is readable on the contract — and reclaim the USDT after T1."""
    tron = TronNode(h.workdir).start()
    relay = NostrRelay(h.workdir)
    relay.start()

    def party(name, btc_wallet, mnemonic=None):
        pocx_wallet = "alice_btcx" if btc_wallet == FUNDED_BTC_WALLET else "bob_btcx"
        p = Party(name, h, h.workdir, pocx_wallet, btc_wallet,
                  extra_coins=[tron.coin()], extra_env=tron.env(),
                  nostr_relays=relay.ws_url, auto_fund=True,
                  auto_init=False).start()
        parties.append(p)
        p.mnemonic = p.setup_seed(mnemonic=mnemonic)
        p.tron_address = p.rpc("getnewaddress", COIN_ID)["address"]
        return p

    def swap_of(p, sid):
        return next((s for s in p.rpc("listswaps") if s["swap_id"] == sid), None)

    def kill(p):
        p.proc.kill()
        p.proc.wait(timeout=15)
        p.proc = None

    parties = []
    try:
        maker = party("maker", EMPTY_BTC_WALLET)     # sells USDT: leg A, initiator
        taker = party("taker", FUNDED_BTC_WALLET)    # would pay BTC: leg B
        standby = party("makersb", EMPTY_BTC_WALLET, maker.mnemonic)
        tron.fund(maker.tron_address, usdt_units=USDT_UNITS, trx=START_TRX)
        tron.fund(taker.tron_address, trx=START_TRX)

        t1_in, t2_in = 300, 180
        offer_id = maker.rpc("boardpostoffer", f"{COIN_ID}:{USDT}", f"btc:{BTC}",
                             t1_in, t2_in, "pact-htlc-v1")["offer_id"]

        def offer_seen():
            for p in parties:
                p.rpc("tick")
            return any(o["swap_id"] == offer_id
                       for o in taker.rpc("boardlistoffers")["offers"])

        wait_until(offer_seen, timeout=60, poll=0.25, what="offer propagation")
        taker.rpc("boardtake", offer_id)

        # The handshake completes, then the buyer disappears for good.
        def agreed():
            for p in parties:
                p.rpc("tick")
            m = maker.rpc("listswaps")
            return bool(m) and m[0]["state"] != "created"

        wait_until(agreed, timeout=60, poll=0.25, what="the handshake")
        sid = maker.rpc("listswaps")[0]["swap_id"]
        kill(taker)

        def usdt_locked():
            maker.tick()
            standby.tick()
            tron.mine()
            return usdt_balance(maker) == 0 and swap_of(standby, sid) is not None

        wait_until(usdt_locked, timeout=120, poll=0.25,
                   what="the seller's USDT lock, followed by the standby")
        t1 = swap_of(maker, sid)["t1"]
        assert swap_of(standby, sid).get("source") == "foreign", swap_of(standby, sid)
        maker.rpc("tick")
        time.sleep(1)
        print("[e2e] USDT locked, no Bitcoin lock - killing the seller")
        kill(maker)

        standby.rpc("takeover", sid)
        rec = swap_of(standby, sid)
        assert rec.get("source") == "local", rec
        assert rec["state"] == "funded_a", rec

        wait_past(h, tron, t1)

        def reclaimed():
            standby.tick()
            h.btc.generate(1, FUNDED_BTC_WALLET)
            tron.mine()
            return (swap_of(standby, sid)["state"] == "refunded"
                    and usdt_balance(standby) == USDT_UNITS)

        wait_until(reclaimed, timeout=180, poll=0.5, what="the standby's USDT refund")
        print("[e2e] standby took over without a readable Bitcoin lock and "
              "reclaimed the USDT")
    finally:
        for p in parties:
            try:
                p.stop()
            except Exception:  # noqa: BLE001
                pass
        relay.stop()


def test_late_funder_aborts(h):
    """BTC is leg A, USDT-TRON is leg B. Alice locks her bitcoin, then Bob falls
    asleep past T2 — the deadline for his own lock. When he wakes up he must not
    lock his USDT (Alice could no longer safely claim it): he aborts, having
    locked nothing, and Alice reclaims her bitcoin after T1."""
    tron = TronNode(h.workdir).start()
    alice = tron_party("alice", h, tron, FUNDED_BTC_WALLET)  # sells BTC for USDT
    bob = tron_party("bob", h, tron, EMPTY_BTC_WALLET)       # sells USDT for BTC
    try:
        tron.fund(bob.tron_address, usdt_units=USDT_UNITS)
        t2, t1 = timelocks(h, tron, t2_in=60, gap=60)
        handshake(h, alice, bob, f"btc:{BTC}", f"{COIN_ID}:{USDT}", t1, t2, "lf")
        drive(h, tron, (alice,), lambda: state(alice) == "funded_a", "Alice's BTC lock")
        assert time.time() < t2, "setup overran T2 — the scenario proves nothing"

        wait_past(h, tron, t2)
        drive(h, tron, (bob,), lambda: state(bob) == "aborted", "Bob's abort")
        assert usdt_balance(bob) == USDT_UNITS, "Bob locked USDT after the fund deadline"

        wait_past(h, tron, t1)
        drive(h, tron, (alice,), lambda: state(alice) == "refunded", "Alice's BTC refund")
        assert usdt_balance(alice) == 0 and usdt_balance(bob) == USDT_UNITS
        print("[e2e] late funder aborts, nothing locked; initiator refunds OK")
    finally:
        alice.stop()
        bob.stop()


def test_no_gas_no_lock(h):
    """BTC is leg A, USDT-TRON is leg B: Alice locks bitcoin first and claims
    the USDT later — which costs TRX. With no TRX on her TRON account she must
    not lock her bitcoin at all: the swap stays where it is, nothing is funded,
    and the tick says why."""
    tron = TronNode(h.workdir).start()
    alice = tron_party("alice", h, tron, FUNDED_BTC_WALLET, trx=0)  # no gas
    bob = tron_party("bob", h, tron, EMPTY_BTC_WALLET)
    try:
        tron.fund(bob.tron_address, usdt_units=USDT_UNITS)
        t2, t1 = timelocks(h, tron)
        handshake(h, alice, bob, f"btc:{BTC}", f"{COIN_ID}:{USDT}", t1, t2, "ng")
        said_why = False
        for _ in range(3):
            for ev in alice.tick():
                assert "fund" not in ev["action"], ev
                said_why |= "cannot pay to claim" in ev["detail"]
            bob.tick()
            h.btc.generate(1, FUNDED_BTC_WALLET)
            tron.mine()
        assert state(alice) == "accepted", state(alice)
        assert state(bob) == "accepted", state(bob)
        assert usdt_balance(bob) == USDT_UNITS, "Bob must not have locked anything"
        assert said_why, "Alice held back without saying why"
        print("[e2e] no gas for the claim -> nothing locked OK")
    finally:
        alice.stop()
        bob.stop()


class TronScenario(PactTestFramework):
    btc_wall_clock = True


class UsdtForBtc(TronScenario):
    def run_test(self):
        test_usdt_for_btc(self.h)


class BtcForUsdt(TronScenario):
    def run_test(self):
        test_btc_for_usdt(self.h)


class RefundUsdtLegB(TronScenario):
    def run_test(self):
        test_refunds_usdt_leg_b(self.h)


class RefundUsdtLegA(TronScenario):
    def run_test(self):
        test_refunds_usdt_leg_a(self.h)


class NoGasNoLock(TronScenario):
    def run_test(self):
        test_no_gas_no_lock(self.h)


class LateFunderAborts(TronScenario):
    def run_test(self):
        test_late_funder_aborts(self.h)


class BoardUsdtForBtc(TronScenario):
    def run_test(self):
        test_board_usdt_for_btc(self.h)


class BoardBtcForUsdt(TronScenario):
    def run_test(self):
        test_board_btc_for_usdt(self.h)


class StandbyReclaimsUsdt(TronScenario):
    def run_test(self):
        test_standby_reclaims_usdt(self.h)


class SecondMachines(TronScenario):
    def run_test(self):
        test_second_machines(self.h)


SCENARIOS = [UsdtForBtc, BtcForUsdt, BoardUsdtForBtc, BoardBtcForUsdt,
             SecondMachines, StandbyReclaimsUsdt, NoGasNoLock, LateFunderAborts, RefundUsdtLegB, RefundUsdtLegA]

if __name__ == "__main__":
    run_scenarios(SCENARIOS)
