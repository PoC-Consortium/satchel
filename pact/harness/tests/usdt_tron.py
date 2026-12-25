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

  python tests/usdt_tron.py --no-build [--filter SUBSTR] [--shard I/N] [--keep]

Environment switches (see below): PACT_USDT_PAIR, PACT_USDT_BACKEND,
PACT_USDT_SET.

Clocks: the TRON chain runs on the wall clock (it has no mocktime), so these
scenarios put the BTC node on the wall clock too (`btc_wall_clock`) — timelocks
are absolute and shared by both legs. A timelock therefore matures only by
really waiting: the refund scenarios use timelocks minutes away.

What is covered: plain swaps in both directions (CLI and board), the refund
and hold paths, the fee nurses of the Bitcoin leg, and the second-machine
matrix (a standby following, taking over at every stage, and the dead machine
coming back) — every one on a plain Bitcoin node without an address index.
"""

import json
import os
import shutil
import sys
import time

sys.path.insert(0, os.path.normpath(
    os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")))

from framework.binaries import find_btc_electrs  # noqa: E402
from framework.daemon import Party  # noqa: E402
from framework.node import (  # noqa: E402
    BTC_ELECTRS_ELECTRUM_PORT, BTC_ELECTRS_MONITORING_PORT, ElectrsServer)
from framework.services import NostrRelay  # noqa: E402
from framework.testbase import PactTestFramework, run_scenarios  # noqa: E402
from framework.tron import COIN_ID, HELPER_DIR, LIVE, TronNode  # noqa: E402
from framework.util import msg, swap_id_from, wait_until  # noqa: E402

# Two switches pick what the USDT is swapped against and how the parties
# reach that chain. The defaults are the hardest shape for a second machine:
# Bitcoin on an own node without an address index.
#   PACT_USDT_PAIR     btc (default) | btcx
#   PACT_USDT_BACKEND  node (default) | electrum — Electrum-only parties, the
#                      wallet derived from the seed (what Satchel ships with)
PAIR = os.environ.get("PACT_USDT_PAIR", "btc")
BACKEND = os.environ.get("PACT_USDT_BACKEND", "node")
assert PAIR in ("btc", "btcx") and BACKEND in ("node", "electrum"), (PAIR, BACKEND)

USDT = "25"               # the USDT leg, whole tokens …
USDT_UNITS = 25_000_000   # … and in base units (6 decimals)
BTC = "0.001" if PAIR == "btc" else "1.0"     # the other leg ("Bitcoin" below,
BTC_SAT = round(float(BTC) * 1e8)             # whichever coin PAIR names)
OTHER = f"{PAIR}:{BTC}"
FUNDED_BTC_WALLET = "bob_btc"     # the harness's funded BTC wallet
EMPTY_BTC_WALLET = "alice_btc"
START_TRX = 500                   # gas money for each party's TRON account


class Rig:
    """The Bitcoin-style side of a scenario (`h.rig`): the node that mines the
    other leg, and how a party reaches that chain."""

    def __init__(self, h):
        self.h = h
        self.node = h.btc if PAIR == "btc" else h.pocx
        self.miner = FUNDED_BTC_WALLET if PAIR == "btc" else "alice_btcx"
        self.electrs = None
        self.receivers = []     # parties whose wallet starts empty

    def start(self):
        if BACKEND != "electrum":
            return
        if PAIR == "btc":
            self.electrs = ElectrsServer(
                self.h.workdir, self.node,
                electrum_port=BTC_ELECTRS_ELECTRUM_PORT,
                monitoring_port=BTC_ELECTRS_MONITORING_PORT,
                network="testnet", binary=find_btc_electrs(), name="btc-electrs")
        else:
            self.electrs = ElectrsServer(self.h.workdir, self.node)
        self.electrs.start()
        self.sync()

    def stop(self):
        if self.electrs is not None:
            self.electrs.stop()

    def sync(self):
        if self.electrs is not None:
            self.electrs.wait_synced(self.node.rpc("getblockcount"))

    def mine(self, blocks=1):
        self.node.generate(blocks, self.miner)
        self.sync()

    def party(self, name, btc_wallet, **kwargs):
        """A pactd on the wallets of `btc_wallet`'s owner, not yet started."""
        pocx_wallet = "alice_btcx" if btc_wallet == FUNDED_BTC_WALLET else "bob_btcx"
        if self.electrs is not None:
            kwargs["btc_url" if PAIR == "btc" else "pocx_url"] = self.electrs.url
        p = Party(name, self.h, self.h.workdir, pocx_wallet, btc_wallet, **kwargs)
        p.funded = btc_wallet == FUNDED_BTC_WALLET
        if not p.funded:
            self.receivers.append(p)
        return p

    def fund(self, party):
        """Electrum-only: a seller's seed wallet starts empty — pay into it
        from the node's funded wallet. (On a node the wallet IS the funded
        one.) Call once the party has its seed."""
        if self.electrs is None or not party.funded:
            return
        address = party.rpc("getnewaddress", PAIR)["address"]
        self.node.rpc("sendtoaddress", address, float(BTC) * 20, wallet=self.miner)
        self.mine()
        wait_until(lambda: party.rpc("getbalance", PAIR)["balance_sat"] > 0,
                   timeout=60, poll=0.5, what=f"{party.name}'s wallet funding")

    def receiver_balance(self):
        """What the party that starts with an empty wallet holds now — read
        through whichever of its machines is alive."""
        if self.electrs is None:
            wallet = EMPTY_BTC_WALLET if PAIR == "btc" else "bob_btcx"
            return round(float(self.node.rpc("getbalance", wallet=wallet)) * 1e8)
        live = next(p for p in self.receivers if p.proc is not None)
        return live.rpc("getbalance", PAIR)["balance_sat"]


def tron_party(name, h, tron, btc_wallet, trx=START_TRX, endpoints=None, **kwargs):
    """A party with BTC and USDT-TRON attached. Its TRON account is funded with
    gas (TRX) only; USDT goes to whoever sells it. `endpoints`: its own list
    of TRON endpoints instead of the one node."""
    coin = (COIN_ID, ",".join(endpoints)) if endpoints else tron.coin()
    party = h.rig.party(name, btc_wallet, extra_coins=[coin],
                        extra_env=tron.env(), **kwargs).start()
    h.rig.fund(party)
    party.tron_address = party.rpc("getnewaddress", COIN_ID)["address"]
    if trx:
        tron.fund(party.tron_address, trx=trx)
    return party


def usdt_balance(party):
    return party.rpc("getbalance", COIN_ID)["balance_sat"]


def btc_balance_sat(h, _wallet=None):
    """The balance of the party whose Bitcoin wallet starts empty."""
    return h.rig.receiver_balance()


def expect_gain(h, before, what, slack=20_000):
    """The empty-wallet party received the Bitcoin leg, less the claim's fee.
    An Electrum-only wallet learns of it at its own sync cadence."""
    def gained():
        return h.rig.receiver_balance() - before

    if BACKEND == "electrum":
        wait_until(lambda: gained() >= BTC_SAT - slack, timeout=90, poll=1,
                   what=f"{what}'s wallet showing the Bitcoin")
    assert BTC_SAT - slack <= gained() <= BTC_SAT, f"{what} gained {gained()} sat"


def state(party):
    return party.rpc("listswaps")[0]["state"]


def timelocks(h, tron, t2_in=2 * 3600, gap=2 * 3600):
    """(t2, t1) after both clocks: the BTC mock clock and the TRON wall clock."""
    now = max(int(h.rig.node.rpc("getblockchaininfo")["time"]), tron.now())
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
        h.rig.mine()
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
    h.rig.node.set_mocktime(int(time.time()))
    h.rig.mine(12)
    assert h.rig.node.median_time() > unix_time and tron.now() > unix_time


def test_usdt_for_btc(h):
    """USDT-TRON is leg A (the initiator sells USDT), BTC is leg B. The whole
    swap is driven by the scheduler alone. No board carries messages here, so
    the `funded` courtesy note never arrives: each side finds the other's lock
    on its chain."""
    tron = TronNode(h.workdir).start()
    alice = tron_party("alice", h, tron, EMPTY_BTC_WALLET)   # sells USDT for BTC
    bob = tron_party("bob", h, tron, FUNDED_BTC_WALLET)      # sells BTC for USDT
    try:
        tron.fund(alice.tron_address, usdt_units=USDT_UNITS)
        assert usdt_balance(alice) == USDT_UNITS and usdt_balance(bob) == 0
        btc_before = btc_balance_sat(h, EMPTY_BTC_WALLET)

        t2, t1 = timelocks(h, tron)
        handshake(h, alice, bob, f"{COIN_ID}:{USDT}", OTHER, t1, t2, "ua")
        drive(h, tron, (alice, bob),
              lambda: state(alice) == "completed" and state(bob) == "completed",
              "USDT-for-BTC swap")

        assert usdt_balance(alice) == 0, usdt_balance(alice)
        assert usdt_balance(bob) == USDT_UNITS, usdt_balance(bob)
        expect_gain(h, btc_before, "alice", slack=20_000)

        # What the app shows afterwards. The side that locked the USDT kept
        # the transaction of its lock; the other side never saw one.
        mine = next(r for r in alice.rpc("listswaps") if r["state"] == "completed")
        theirs = next(r for r in bob.rpc("listswaps") if r["state"] == "completed")
        lock_txid = mine["account_lock_txid"]
        assert len(lock_txid) == 64 and mine["htlc_a_txid"] is None, mine
        assert theirs["account_lock_txid"] is None, theirs
        # The manual steps are for swaps between two Bitcoin-family coins: a
        # swap with a token leg drives itself, and says so when asked.
        for step in ("fund", "redeem", "refund"):
            try:
                alice.rpc(step, mine["swap_id"])
            except Exception as exc:  # noqa: BLE001
                assert "token leg" in str(exc), (step, exc)
            else:
                raise AssertionError(f"manual {step} of a USDT swap was not refused")
        # The activity list names the steps and what each cost.
        tron.mine()
        sold = alice.rpc("listtransactions", COIN_ID)
        got = bob.rpc("listtransactions", COIN_ID)
        assert sold["available"] and got["available"], (sold, got)
        lock = next(t for t in sold["transactions"] if t["txid"] == lock_txid)
        assert lock["what"] == "swap_lock" and lock["fee_native"] is not None, lock
        assert (lock["amount"], lock["incoming"], lock["native"]) == (str(USDT_UNITS), False, False), lock
        assert any(t["what"] == "approve" for t in sold["transactions"]), sold
        claim = next(t for t in got["transactions"] if t["what"] == "swap_claim")
        assert (claim["amount"], claim["incoming"]) == (str(USDT_UNITS), True), claim
        assert claim["fee_native"] is not None, claim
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
        handshake(h, alice, bob, OTHER, f"{COIN_ID}:{USDT}", t1, t2, "bu")
        drive(h, tron, (alice, bob),
              lambda: state(alice) == "completed" and state(bob) == "completed",
              "BTC-for-USDT swap")

        assert usdt_balance(alice) == USDT_UNITS, usdt_balance(alice)
        assert usdt_balance(bob) == 0, usdt_balance(bob)
        expect_gain(h, btc_before, "bob", slack=20_000)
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
        handshake(h, alice, bob, OTHER, f"{COIN_ID}:{USDT}", t1, t2, "rb")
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
        handshake(h, alice, bob, f"{COIN_ID}:{USDT}", OTHER, t1, t2, "ra")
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
            h.rig.mine()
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
    board_swap(h, f"{COIN_ID}:{USDT}", OTHER, EMPTY_BTC_WALLET,
               FUNDED_BTC_WALLET, "taker", "board swap, maker sells USDT")


def test_board_btc_for_usdt(h):
    """The maker offers BTC for USDT on the board (USDT-TRON is leg B)."""
    board_swap(h, OTHER, f"{COIN_ID}:{USDT}", FUNDED_BTC_WALLET,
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
        p = h.rig.party(name, btc_wallet,
                        extra_coins=[tron.coin()], extra_env=tron.env(),
                        nostr_relays=relay.ws_url, auto_fund=True,
                        auto_init=False).start()
        parties.append(p)
        p.mnemonic = p.setup_seed(mnemonic=mnemonic)
        if mnemonic is None:
            h.rig.fund(p)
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

        offer_id = maker.rpc("boardpostoffer", f"{COIN_ID}:{USDT}", OTHER,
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
            h.rig.mine()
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
            h.rig.mine()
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
        p = h.rig.party(name, btc_wallet,
                        extra_coins=[tron.coin()], extra_env=tron.env(),
                        nostr_relays=relay.ws_url, auto_fund=True,
                        auto_init=False).start()
        parties.append(p)
        p.mnemonic = p.setup_seed(mnemonic=mnemonic)
        if mnemonic is None:
            h.rig.fund(p)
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
        offer_id = maker.rpc("boardpostoffer", f"{COIN_ID}:{USDT}", OTHER,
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
            h.rig.mine()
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


class Desk:
    """One scenario's stage for the second-machine cells: the TRON contracts,
    a Nostr relay, and parties that trade over the board. A standby is a party
    started on another party's seed (and the same Bitcoin node wallet)."""

    ACTIONS = ("account-fund", "utxo-fund", "account-redeem", "utxo-redeem",
               "account-refund", "utxo-refund")

    def __init__(self, h):
        self.h = h
        self.tron = TronNode(h.workdir).start()
        self.relay = NostrRelay(h.workdir)
        self.relay.start()
        self.parties = []

    def party(self, name, btc_wallet, mnemonic=None, usdt_units=0, trx=START_TRX):
        p = self.h.rig.party(name, btc_wallet,
                             extra_coins=[self.tron.coin()], extra_env=self.tron.env(),
                             nostr_relays=self.relay.ws_url, auto_fund=True,
                             auto_init=False).start()
        self.parties.append(p)
        p.mnemonic = p.setup_seed(mnemonic=mnemonic)
        if mnemonic is None:
            self.h.rig.fund(p)
        p.tron_address = p.rpc("getnewaddress", COIN_ID)["address"]
        if mnemonic is None:
            self.tron.fund(p.tron_address, usdt_units=usdt_units, trx=trx)
        return p

    def live(self):
        return [p for p in self.parties if p.proc is not None]

    def mine(self, btc=True):
        if btc:
            self.h.rig.mine()
        self.tron.mine()

    def open(self, maker, taker, give, get, t1_in=4 * 3600, t2_in=2 * 3600):
        """Post the maker's offer, let the taker take it, finish the handshake.
        Returns the swap id. Nothing is mined: no lock can confirm yet."""
        offer_id = maker.rpc("boardpostoffer", give, get, t1_in, t2_in,
                             "pact-htlc-v1")["offer_id"]

        def offer_seen():
            for p in self.live():
                p.rpc("tick")
            return any(o["swap_id"] == offer_id
                       for o in taker.rpc("boardlistoffers")["offers"])

        wait_until(offer_seen, timeout=60, poll=0.25, what="offer propagation")
        taker.rpc("boardtake", offer_id)

        def agreed():
            for p in (maker, taker):
                p.rpc("tick")
            m = maker.rpc("listswaps")
            return bool(m) and m[0]["state"] != "created"

        wait_until(agreed, timeout=60, poll=0.25, what="the handshake")
        return maker.rpc("listswaps")[0]["swap_id"]

    @staticmethod
    def swap(p, sid):
        return next((s for s in p.rpc("listswaps") if s["swap_id"] == sid), None)

    def lock_both(self, maker, taker, maker_locked, taker_locked, watchers=()):
        """Both legs locked, nothing revealed: the maker (who holds the secret)
        is ticked until its lock is out and then left alone; only the taker is
        ticked while it places its own lock. The maker never sees the taker's
        lock, so it cannot claim it."""
        def first():
            maker.tick()
            for w in watchers:
                w.tick()
            self.mine()
            return maker_locked()

        wait_until(first, timeout=120, poll=0.25, what="the maker's lock")
        maker.rpc("tick")   # flush its last messages; the taker has no lock yet

        def second():
            taker.tick()
            for w in watchers:
                w.tick()
            self.mine()
            return taker_locked()

        wait_until(second, timeout=120, poll=0.25, what="the taker's lock")
        taker.rpc("tick")
        time.sleep(1)

    def follow(self, standby, sid):
        def followed():
            standby.tick()
            return self.swap(standby, sid) is not None

        wait_until(followed, timeout=90, poll=0.5, what="the standby following the swap")
        rec = self.swap(standby, sid)
        assert rec.get("source") == "foreign", rec
        return rec

    def take_over(self, standby, sid):
        standby.rpc("takeover", sid)
        rec = self.swap(standby, sid)
        assert rec.get("source") == "local", rec
        return rec

    def run(self, parties, done, what, timeout=180, btc=True):
        """Tick the parties and move both chains until done(); returns every
        event action seen, per party name."""
        seen = {p.name: [] for p in parties}

        def step():
            for p in parties:
                seen[p.name].extend(ev["action"] for ev in p.tick())
            self.mine(btc=btc)
            return done()

        wait_until(step, timeout=timeout, poll=0.25, what=what)
        return seen

    @staticmethod
    def kill(p):
        p.proc.kill()
        p.proc.wait(timeout=15)
        p.proc = None

    def close(self):
        for p in self.parties:
            try:
                p.stop()
            except Exception:  # noqa: BLE001
                pass
        self.relay.stop()


def _usdt_pair(maker_sells_usdt):
    """(give, get, maker's BTC wallet, taker's BTC wallet) of a board offer."""
    if maker_sells_usdt:
        return f"{COIN_ID}:{USDT}", OTHER, EMPTY_BTC_WALLET, FUNDED_BTC_WALLET
    return OTHER, f"{COIN_ID}:{USDT}", FUNDED_BTC_WALLET, EMPTY_BTC_WALLET


def _lock_checks(desk, maker, taker, sid, maker_sells_usdt, seller_start):
    """The two "my lock is out" predicates. The USDT seller starts with
    `seller_start` units; exactly one lock's worth must have left."""
    def usdt_out(p):
        return usdt_balance(p) == seller_start - USDT_UNITS

    def btc_out(p, leg):
        return bool((desk.swap(p, sid) or {}).get(f"htlc_{leg}_txid"))

    if maker_sells_usdt:
        return (lambda: usdt_out(maker)), (lambda: btc_out(taker, "b"))
    return (lambda: btc_out(maker, "a")), (lambda: usdt_out(taker))


def maker_standby_completes(h, maker_sells_usdt):
    """The MAKER's machine (it holds the secret) dies with both legs locked
    and nothing revealed. Its standby takes the swap over, claims the taker's
    lock — which reveals the secret — and the swap completes on the ORIGINAL
    locks: nothing is locked twice. Then the dead machine comes back on its
    old data: it must find the swap finished and send nothing."""
    desk = Desk(h)
    give, get, maker_btc, taker_btc = _usdt_pair(maker_sells_usdt)
    # The USDT seller holds two locks' worth: a second lock would show.
    start = 2 * USDT_UNITS
    try:
        maker = desk.party("maker", maker_btc,
                           usdt_units=start if maker_sells_usdt else 0)
        taker = desk.party("taker", taker_btc,
                           usdt_units=0 if maker_sells_usdt else start)
        standby = desk.party("makersb", maker_btc, maker.mnemonic)
        # The maker dies: its standby is the same account.
        seller = standby if maker_sells_usdt else taker
        btc_before = btc_balance_sat(h, EMPTY_BTC_WALLET)

        sid = desk.open(maker, taker, give, get)
        maker_locked, taker_locked = _lock_checks(
            desk, maker, taker, sid, maker_sells_usdt, start)
        desk.lock_both(maker, taker, maker_locked, taker_locked, watchers=(standby,))
        desk.follow(standby, sid)
        pre_a = desk.swap(maker, sid).get("htlc_a_txid")
        print("[e2e] both legs locked, nothing revealed - killing the maker")
        desk.kill(maker)

        desk.take_over(standby, sid)
        seen = desk.run(
            (standby, taker),
            lambda: all((desk.swap(p, sid) or {}).get("state") == "completed"
                        for p in (standby, taker)),
            "completion after the maker's takeover")
        assert "account-fund" not in seen[standby.name] \
            and "utxo-fund" not in seen[standby.name], \
            f"the standby locked again: {seen[standby.name]}"
        assert desk.swap(standby, sid).get("htlc_a_txid") == pre_a, "leg A was funded twice"
        assert usdt_balance(seller) == start - USDT_UNITS, usdt_balance(seller)
        receiver = taker if maker_sells_usdt else standby
        assert usdt_balance(receiver) == USDT_UNITS, usdt_balance(receiver)
        expect_gain(h, btc_before, "the USDT seller", slack=20_000)

        # The owner returns on its old data directory.
        for _ in range(3):
            desk.mine()
        maker.stop()
        maker.start()
        back = []

        def owner_done():
            back.extend(ev["action"] for ev in maker.tick())
            desk.mine()
            return (desk.swap(maker, sid) or {}).get("state") == "completed"

        wait_until(owner_done, timeout=120, poll=0.25,
                   what="the returned owner finding the swap completed")
        for _ in range(3):
            back.extend(ev["action"] for ev in maker.tick())
            desk.mine()
        for bad in Desk.ACTIONS:
            assert bad not in back, f"the returned owner acted on a finished swap: {back}"
        assert usdt_balance(seller) == start - USDT_UNITS, usdt_balance(seller)
        print("[e2e] maker's standby completed the swap on the original locks; "
              "the returned owner sent nothing")
    finally:
        desk.close()


def taker_standby_claims_after_reveal(h, maker_sells_usdt):
    """The maker has claimed the taker's lock — the secret is public — and the
    TAKER's machine died before claiming its side. The standby takes over,
    reads the secret off the chain it was revealed on (the Bitcoin spend, or
    the TRON contract) and claims."""
    desk = Desk(h)
    give, get, maker_btc, taker_btc = _usdt_pair(maker_sells_usdt)
    start = USDT_UNITS
    try:
        maker = desk.party("maker", maker_btc,
                           usdt_units=start if maker_sells_usdt else 0)
        taker = desk.party("taker", taker_btc,
                           usdt_units=0 if maker_sells_usdt else start)
        standby = desk.party("takersb", taker_btc, taker.mnemonic)
        btc_before = btc_balance_sat(h, EMPTY_BTC_WALLET)

        sid = desk.open(maker, taker, give, get)
        maker_locked, taker_locked = _lock_checks(
            desk, maker, taker, sid, maker_sells_usdt, start)
        desk.lock_both(maker, taker, maker_locked, taker_locked, watchers=(standby,))
        desk.follow(standby, sid)
        pre_b = desk.swap(taker, sid).get("htlc_b_txid")
        print("[e2e] both legs locked - killing the taker; the maker claims")
        desk.kill(taker)

        watched = desk.run(
            (maker, standby),
            lambda: (desk.swap(maker, sid) or {}).get("state") == "completed",
            "the maker's claim")
        for bad in Desk.ACTIONS:
            assert bad not in watched[standby.name], \
                f"the standby acted while only watching: {watched[standby.name]}"
        assert desk.swap(standby, sid) is not None, \
            "the standby dropped a swap whose claim is still owed"

        desk.take_over(standby, sid)
        seen = desk.run(
            (standby,),
            lambda: (desk.swap(standby, sid) or {}).get("state") == "completed",
            "the standby's claim after the reveal")
        assert "account-fund" not in seen[standby.name] \
            and "utxo-fund" not in seen[standby.name], seen
        assert desk.swap(standby, sid).get("htlc_b_txid") == pre_b, "leg B was funded twice"
        if maker_sells_usdt:
            assert usdt_balance(standby) == USDT_UNITS, usdt_balance(standby)
            assert usdt_balance(maker) == 0, usdt_balance(maker)
        else:
            assert usdt_balance(maker) == USDT_UNITS, usdt_balance(maker)
            expect_gain(h, btc_before, "the standby", slack=20_000)
        print("[e2e] taker's standby claimed after the reveal "
              f"({'USDT from the contract' if maker_sells_usdt else 'the Bitcoin lock'})")
    finally:
        desk.close()


def standby_reclaims_usdt_after_btc_refund(h, hot):
    """The loss case a takeover must never produce. The USDT seller locks
    SECOND (Bitcoin is leg A, USDT leg B); its machine dies; the maker, who
    never claimed, takes its bitcoin back after T1. The seller's USDT is still
    in the contract and only a refund brings it home.

    `hot`: the standby watched the whole swap, and its display now reads
    "refunded" off the maker's leg. Cold: it starts only afterwards, on a
    plain Bitcoin node that cannot show what became of the maker's lock.
    Either way it must take over and refund the USDT."""
    desk = Desk(h)
    give, get, maker_btc, taker_btc = _usdt_pair(False)
    try:
        maker = desk.party("maker", maker_btc)
        taker = desk.party("taker", taker_btc, usdt_units=USDT_UNITS)
        standby = desk.party("takersb", taker_btc, taker.mnemonic) if hot else None
        watchers = (standby,) if hot else ()

        sid = desk.open(maker, taker, give, get, t1_in=300, t2_in=180)
        t1 = desk.swap(maker, sid)["t1"]
        maker_locked, taker_locked = _lock_checks(
            desk, maker, taker, sid, False, USDT_UNITS)
        desk.lock_both(maker, taker, maker_locked, taker_locked, watchers=watchers)
        assert time.time() < desk.swap(maker, sid)["t2"], "setup overran T2"
        if hot:
            desk.follow(standby, sid)
        print("[e2e] both legs locked - killing the USDT seller")
        desk.kill(taker)

        wait_past(h, desk.tron, t1)
        desk.run((maker,) + watchers,
                 lambda: desk.swap(maker, sid)["state"] == "refunded",
                 "the maker's Bitcoin refund")
        for _ in range(3):
            desk.mine()
        print("[e2e] the maker took its bitcoin back; the USDT is still locked")

        if hot:
            def shows_refunded():
                standby.tick()
                return (desk.swap(standby, sid) or {}).get("state") == "refunded"

            wait_until(shows_refunded, timeout=60, poll=0.5,
                       what="the watching standby showing the maker's refund")
            assert desk.swap(standby, sid).get("source") == "foreign"
        else:
            standby = desk.party("takersb", taker_btc, taker.mnemonic)
            desk.follow(standby, sid)
        assert usdt_balance(standby) == 0, "the USDT must still be locked"

        desk.take_over(standby, sid)
        desk.run((standby,),
                 lambda: (desk.swap(standby, sid)["state"] == "refunded"
                          and usdt_balance(standby) == USDT_UNITS),
                 "the standby's USDT refund")
        print(f"[e2e] {'watching' if hot else 'late'} standby reclaimed the USDT "
              "after the maker's Bitcoin refund")

        # The dead machine comes back on its old data: the swap is over, the
        # USDT is home, and there is nothing left for it to send.
        taker.stop()
        taker.start()
        back = desk.run((taker,),
                        lambda: desk.swap(taker, sid)["state"] == "refunded",
                        "the returned owner finding the swap refunded")[taker.name]
        for _ in range(3):
            back.extend(ev["action"] for ev in taker.tick())
            desk.mine()
        assert "account-fund" not in back and "account-redeem" not in back, back
        assert back.count("account-refund") <= 1, f"refund sent repeatedly: {back}"
        assert usdt_balance(taker) == USDT_UNITS, usdt_balance(taker)
        print(f"[e2e] the returned owner found the swap refunded ({back})")
    finally:
        desk.close()


def prefunding_takeover(h, maker_sells_usdt):
    """The maker's machine dies after the handshake with NOTHING locked (it
    had no TRX to pay for its part). Its standby — on an account with TRX —
    takes the swap over.

    Selling USDT, the maker's own lock lives on the contract, which says
    plainly that it was never made: the standby locks and the swap completes.
    Selling bitcoin on a plain node, "never locked" cannot be proven; the
    standby must not lock blind. Nothing is at stake, so either a refusal or
    a taken-over swap that never funds is right — a second lock is not."""
    desk = Desk(h)
    give, get, maker_btc, taker_btc = _usdt_pair(maker_sells_usdt)
    start = 2 * USDT_UNITS
    try:
        maker = desk.party("maker", maker_btc,
                           usdt_units=start if maker_sells_usdt else 0)
        taker = desk.party("taker", taker_btc,
                           usdt_units=0 if maker_sells_usdt else start)
        standby = desk.party("makersb", maker_btc, maker.mnemonic)
        offer_id = maker.rpc("boardpostoffer", give, get, 4 * 3600, 2 * 3600,
                             "pact-htlc-v1")["offer_id"]
        # The offer is out; now the maker's gas is gone.
        desk.tron.set_trx(maker.tron_address, 0)

        def offer_seen():
            for p in desk.live():
                p.rpc("tick")
            return any(o["swap_id"] == offer_id
                       for o in taker.rpc("boardlistoffers")["offers"])

        wait_until(offer_seen, timeout=60, poll=0.25, what="offer propagation")
        taker.rpc("boardtake", offer_id)

        acted = []

        def agreed():
            acted.extend(ev["action"] for ev in maker.tick())
            taker.tick()
            standby.tick()
            m = maker.rpc("listswaps")
            return bool(m) and m[0]["state"] == "accepted"

        wait_until(agreed, timeout=60, poll=0.25, what="the handshake")
        sid = maker.rpc("listswaps")[0]["swap_id"]
        for _ in range(3):
            acted.extend(ev["action"] for ev in maker.tick())
            standby.tick()
            desk.mine()
        assert "account-fund" not in acted and "utxo-fund" not in acted, acted
        assert desk.swap(maker, sid)["state"] == "accepted", desk.swap(maker, sid)
        desk.follow(standby, sid)
        print("[e2e] handshake done, nothing locked - killing the maker")
        desk.kill(maker)
        desk.tron.set_trx(maker.tron_address, START_TRX)

        # An Electrum server has the address history a plain node lacks: there
        # "never locked" is provable for a Bitcoin lock too.
        if maker_sells_usdt or BACKEND == "electrum":
            desk.take_over(standby, sid)
            desk.run((standby, taker),
                     lambda: all((desk.swap(p, sid) or {}).get("state") == "completed"
                                 for p in (standby, taker)),
                     "completion after the pre-funding takeover")
            seller, buyer = (standby, taker) if maker_sells_usdt else (taker, standby)
            assert usdt_balance(seller) == start - USDT_UNITS, usdt_balance(seller)
            assert usdt_balance(buyer) == USDT_UNITS, usdt_balance(buyer)
            print("[e2e] pre-funding takeover: the standby locked once "
                  "and the swap completed")
            return

        try:
            standby.rpc("takeover", sid)
            taken = True
        except Exception as e:  # noqa: BLE001
            taken = False
            print(f"[e2e] takeover refused: {e}")
        seen = []
        for _ in range(6):
            seen.extend(ev["action"] for ev in standby.tick())
            taker.tick()
            desk.mine()
        assert "utxo-fund" not in seen and "account-fund" not in seen, seen
        rec = desk.swap(standby, sid)
        assert rec is None or not rec.get("htlc_a_txid"), rec
        assert usdt_balance(taker) == start, "the taker locked against nothing"
        print(f"[e2e] pre-funding takeover on a plain node: "
              f"{'taken over, nothing locked' if taken else 'refused'}")
    finally:
        desk.close()


def fee_bumps(h, usdt_is_leg_a):
    """The Bitcoin leg of a USDT swap is nursed like any other: a lock, and
    later the claim of it, that went out under the market is replaced at a
    higher fee while it waits unconfirmed — and the swap still completes on
    the replacement. Regtest has no fee market, so the scenario raises it by
    hand (`_settestfeerate`) while each transaction is held out of a block."""
    tron = TronNode(h.workdir).start()
    # alice is the initiator (leg A), bob the participant (leg B).
    alice = tron_party("alice", h, tron,
                       EMPTY_BTC_WALLET if usdt_is_leg_a else FUNDED_BTC_WALLET)
    bob = tron_party("bob", h, tron,
                     FUNDED_BTC_WALLET if usdt_is_leg_a else EMPTY_BTC_WALLET)
    # Who locks the bitcoin, who claims it, and on which leg.
    funder, claimer, leg = (bob, alice, "b") if usdt_is_leg_a else (alice, bob, "a")
    try:
        tron.fund((alice if usdt_is_leg_a else bob).tron_address, usdt_units=USDT_UNITS)
        btc_before = btc_balance_sat(h, EMPTY_BTC_WALLET)
        t2, t1 = timelocks(h, tron)
        give, get = f"{COIN_ID}:{USDT}", OTHER
        if not usdt_is_leg_a:
            give, get = get, give
        handshake(h, alice, bob, give, get, t1, t2, "fb")

        def until(party, action, other, mine_btc, what):
            """Tick until `party` reports `action`; stop BEFORE anything is
            mined on Bitcoin, so that transaction stays unconfirmed."""
            for _ in range(40):
                if any(ev["action"] == action for ev in party.tick()):
                    return
                other.tick()
                tron.mine()
                if mine_btc:
                    h.rig.mine()
            raise AssertionError(f"{what}: no `{action}` from {party.name}")

        def pointer():
            return funder.rpc("listswaps")[0].get(f"htlc_{leg}_txid")

        # 1. The lock goes out cheap, the market rises, the lock is replaced.
        until(funder, "utxo-fund", claimer, False, "the Bitcoin lock")
        cheap = pointer()
        funder.rpc("_settestfeerate", 10)
        until(funder, "funding-fee-bump", claimer, False, "the lock's fee bump")
        assert pointer() and pointer() != cheap, \
            f"the lock was not replaced: {cheap} -> {pointer()}"
        print(f"[e2e] Bitcoin lock replaced: {cheap[:12]} -> {pointer()[:12]}")

        # 2. The same for the claim of that lock (which may be replaced again
        #    until a block takes it).
        claim = "utxo-auto-redeem" if claimer is alice else "utxo-redeem"
        until(claimer, claim, funder, True, "the Bitcoin claim")
        locked = pointer()
        claimer.rpc("_settestfeerate", 10)
        until(claimer, "fee-bump", funder, False, "the claim's fee bump")

        drive(h, tron, (alice, bob),
              lambda: state(alice) == "completed" and state(bob) == "completed",
              "completion after the fee bumps")
        assert pointer() == locked, "the lock moved again after it confirmed"
        seller = alice if usdt_is_leg_a else bob
        buyer = bob if usdt_is_leg_a else alice
        assert usdt_balance(seller) == 0 and usdt_balance(buyer) == USDT_UNITS
        expect_gain(h, btc_before, "the USDT seller", slack=30_000)
        print("[e2e] fee bumps on the Bitcoin lock and its claim OK "
              f"(USDT is leg {'A' if usdt_is_leg_a else 'B'})")
    finally:
        alice.stop()
        bob.stop()


def restarts_mid_swap(h, usdt_is_leg_a):
    """Both machines are restarted after EVERY step of the swap. On start a
    machine re-reads the chain before it drives (the same pass that lets a
    returning owner catch up with its standby); that pass must never pull a
    healthy swap back or make it act twice. In particular a Bitcoin claim that
    is still unconfirmed at the restart — the chain then still shows both legs
    locked — must not be sent again as a second, different claim."""
    tron = TronNode(h.workdir).start()
    alice = tron_party("alice", h, tron,
                       EMPTY_BTC_WALLET if usdt_is_leg_a else FUNDED_BTC_WALLET)
    bob = tron_party("bob", h, tron,
                     FUNDED_BTC_WALLET if usdt_is_leg_a else EMPTY_BTC_WALLET)
    seller, buyer = (alice, bob) if usdt_is_leg_a else (bob, alice)
    start = 2 * USDT_UNITS   # a second lock would show in the balance
    locks = ("utxo-fund", "account-fund")
    claims = ("utxo-auto-redeem", "utxo-redeem", "account-auto-redeem", "account-redeem")
    try:
        tron.fund(seller.tron_address, usdt_units=start)
        btc_before = btc_balance_sat(h, EMPTY_BTC_WALLET)
        t2, t1 = timelocks(h, tron)
        give, get = f"{COIN_ID}:{USDT}", OTHER
        if not usdt_is_leg_a:
            give, get = get, give
        handshake(h, alice, bob, give, get, t1, t2, "rs")

        seen = {alice.name: [], bob.name: []}
        restarts = 0
        for _ in range(40):
            fresh = []
            for p in (alice, bob):
                actions = [ev["action"] for ev in p.tick()]
                seen[p.name].extend(actions)
                fresh.extend(actions)
            tron.mine()
            # A Bitcoin claim just sent stays out of a block across the restart.
            held = any(a in ("utxo-auto-redeem", "utxo-redeem") for a in fresh)
            if not held:
                h.rig.mine()
            if not held and state(alice) == "completed" and state(bob) == "completed":
                break
            for p in (alice, bob):
                p.stop()
                p.start()
            restarts += 1
        else:
            raise AssertionError(
                f"no completion across restarts: alice={state(alice)} bob={state(bob)} {seen}")

        assert restarts >= 4, f"the swap finished before it was restarted enough ({restarts})"
        for name, actions in seen.items():
            assert sum(a in locks for a in actions) == 1, f"{name} locked more than once: {actions}"
            assert sum(a in claims for a in actions) == 1, \
                f"{name} claimed more than once: {actions}"
            assert not any("refund" in a for a in actions if a != "account-leg"), actions
        assert usdt_balance(seller) == start - USDT_UNITS, usdt_balance(seller)
        assert usdt_balance(buyer) == USDT_UNITS, usdt_balance(buyer)
        expect_gain(h, btc_before, "the USDT seller", slack=20_000)
        print(f"[e2e] swap completed across {restarts} restarts of both machines "
              f"(USDT is leg {'A' if usdt_is_leg_a else 'B'}): one lock, one claim each")
    finally:
        alice.stop()
        bob.stop()


def test_wrong_locks_are_ignored(h):
    """BTC is leg A, USDT-TRON leg B. Alice has locked her bitcoin and waits
    for Bob's USDT. Locks appear on the contract under the swap's own hash and
    for Alice — but not the agreed ones: one a single unit short, one for the
    full amount that its funder could take back two hours early. Claiming
    either would reveal the secret and cost Alice her bitcoin for less than
    was agreed (or for nothing). She must not move. When Bob's real lock
    arrives the swap completes as if the others were not there."""
    tron = TronNode(h.workdir).start()
    alice = tron_party("alice", h, tron, FUNDED_BTC_WALLET)  # sells BTC for USDT
    bob = tron_party("bob", h, tron, EMPTY_BTC_WALLET)       # sells USDT for BTC
    try:
        tron.fund(bob.tron_address, usdt_units=USDT_UNITS)
        t2, t1 = timelocks(h, tron, t2_in=4 * 3600)
        handshake(h, alice, bob, OTHER, f"{COIN_ID}:{USDT}", t1, t2, "wl")
        drive(h, tron, (alice,), lambda: state(alice) == "funded_a", "Alice's BTC lock")
        hashlock = alice.rpc("listswaps")[0]["hash_h"]

        tron.foreign_lock(hashlock, alice.tron_address, USDT_UNITS - 1, t2)
        tron.foreign_lock(hashlock, alice.tron_address, USDT_UNITS, t2 - 2 * 3600)
        for _ in range(5):
            events = alice.tick()
            assert not any("redeem" in e["action"] or e["action"] == "funded-b"
                           for e in events), f"Alice acted on a lock that is not Bob's: {events}"
            h.rig.mine()
            tron.mine()
        assert state(alice) == "funded_a", state(alice)
        assert usdt_balance(alice) == 0, usdt_balance(alice)

        drive(h, tron, (alice, bob),
              lambda: state(alice) == "completed" and state(bob) == "completed",
              "the swap on Bob's real lock")
        assert usdt_balance(alice) == USDT_UNITS, usdt_balance(alice)
        assert usdt_balance(bob) == 0, usdt_balance(bob)
        print("[e2e] locks with other terms ignored; swap completed on the agreed lock")
    finally:
        alice.stop()
        bob.stop()


def test_gates_refuse_unpayable_swaps(h):
    """A swap that this account could not pay for is never started — neither
    posted nor taken. Selling USDT needs the USDT; every swap on TRON needs
    TRX for the fees, whichever side we are on. The refusal says which."""
    desk = Desk(h)
    usdt_for_btc = (f"{COIN_ID}:{USDT}", OTHER)
    btc_for_usdt = (OTHER, f"{COIN_ID}:{USDT}")

    def refused(call, needle, what):
        try:
            call()
        except RuntimeError as e:
            assert needle in str(e), f"{what}: refused for another reason: {e}"
            print(f"[e2e] {what}: refused - {str(e)[:150]}")
            return
        raise AssertionError(f"{what}: was not refused")

    def post(p, pair):
        return p.rpc("boardpostoffer", pair[0], pair[1], 4 * 3600, 2 * 3600,
                     "pact-htlc-v1")["offer_id"]

    def seen_by(taker, offer_id):
        def seen():
            for p in desk.live():
                p.rpc("tick")
            return any(o["swap_id"] == offer_id
                       for o in taker.rpc("boardlistoffers")["offers"])

        wait_until(seen, timeout=60, poll=0.25, what="offer propagation")

    try:
        holder = desk.party("holder", EMPTY_BTC_WALLET, usdt_units=USDT_UNITS)
        no_usdt = desk.party("nousdt", FUNDED_BTC_WALLET)             # TRX only
        no_usdt2 = desk.party("nousdt2", EMPTY_BTC_WALLET)            # TRX only
        no_trx = desk.party("notrx", FUNDED_BTC_WALLET, trx=0)        # nothing on TRON

        refused(lambda: post(no_usdt, usdt_for_btc), "insufficient",
                "posting a USDT offer without the USDT")
        refused(lambda: post(no_trx, btc_for_usdt), "cannot pay the network fees",
                "posting an offer for USDT without TRX")

        sells_usdt = post(holder, usdt_for_btc)
        seen_by(no_trx, sells_usdt)
        refused(lambda: no_trx.rpc("boardtake", sells_usdt), "cannot pay the network fees",
                "taking a USDT offer without TRX")

        sells_btc = post(no_usdt, btc_for_usdt)
        seen_by(no_usdt2, sells_btc)
        refused(lambda: no_usdt2.rpc("boardtake", sells_btc), "insufficient",
                "taking an offer that asks for USDT without the USDT")

        for p in (no_usdt2, no_trx):
            p.tick()
            assert p.rpc("listswaps") == [], f"{p.name} holds a swap it refused"
        assert usdt_balance(holder) == USDT_UNITS
        print("[e2e] unpayable swaps refused at post and at take")
    finally:
        desk.close()


def rescue_from_seed(h, victim, stage, maker_sells_usdt):
    """Seed-only rescue: one party's machine is gone for good mid-swap — its
    data directory is DESTROYED — and a fresh install gets nothing but the
    seed. It must find the swap on the relay, show it without touching it,
    and only after the explicit takeover finish it on the ORIGINAL locks.

    `stage` is where the swap stood at the wipe:
      own_lock  the maker has locked, the taker not yet (maker only)
      locked    both legs locked, nothing revealed
      revealed  the maker has claimed; the taker's claim is still owed (taker only)
    """
    desk = Desk(h)
    give, get, maker_btc, taker_btc = _usdt_pair(maker_sells_usdt)
    start = 2 * USDT_UNITS      # a second USDT lock would show in the balance
    try:
        maker = desk.party("maker", maker_btc,
                           usdt_units=start if maker_sells_usdt else 0)
        taker = desk.party("taker", taker_btc,
                           usdt_units=0 if maker_sells_usdt else start)
        gone, gone_btc = (maker, maker_btc) if victim == "maker" else (taker, taker_btc)
        btc_before = btc_balance_sat(h, EMPTY_BTC_WALLET)

        sid = desk.open(maker, taker, give, get)
        maker_locked, taker_locked = _lock_checks(
            desk, maker, taker, sid, maker_sells_usdt, start)
        if stage == "own_lock":
            desk.run((maker,), maker_locked, "the maker's lock")
            maker.rpc("tick")
            time.sleep(1)
        else:
            desk.lock_both(maker, taker, maker_locked, taker_locked)
        own_leg = "a" if victim == "maker" else "b"
        pointer = (desk.swap(gone, sid) or {}).get(f"htlc_{own_leg}_txid")

        print(f"[e2e] {victim} at `{stage}` - destroying its data directory")
        gone.stop()
        for attempt in range(10):   # Windows releases the dead process's handles late
            try:
                shutil.rmtree(gone.data_dir)
                break
            except PermissionError:
                if attempt == 9:
                    raise
                time.sleep(0.5)
        if stage == "revealed":
            desk.run((maker,),
                     lambda: desk.swap(maker, sid)["state"] == "completed",
                     "the maker's claim")

        # A fresh install on the same seed.
        fresh = desk.party(gone.name, gone_btc, gone.mnemonic)
        assert fresh.data_dir == gone.data_dir and fresh.tron_address == gone.tron_address
        status = {}

        def offered():
            status.update(fresh.rpc("rescuestatus"))
            return status["pending"] > 0

        wait_until(offered, timeout=30, poll=0.5, what="the rescue being offered")
        assert status.get("warning"), f"a pending rescue must warn about two machines: {status}"
        rec = desk.follow(fresh, sid)       # shown, read-only
        assert fresh.rpc("restorefromrelay")["restored"] == 0
        assert desk.swap(fresh, sid).get("source") == "foreign", "a restore must not adopt"
        idle = [ev["action"] for ev in fresh.tick()]
        assert not any(a in Desk.ACTIONS for a in idle), f"acted before the takeover: {idle}"
        del rec

        desk.take_over(fresh, sid)
        other = taker if victim == "maker" else maker
        seen = desk.run(
            (fresh, other),
            lambda: all((desk.swap(p, sid) or {}).get("state") == "completed"
                        for p in (fresh, other)),
            "completion after the rescue")
        assert "account-fund" not in seen[fresh.name] \
            and "utxo-fund" not in seen[fresh.name], \
            f"the rescued machine locked again: {seen[fresh.name]}"
        if pointer:
            assert desk.swap(fresh, sid).get(f"htlc_{own_leg}_txid") == pointer, \
                "the rescued machine's own lock moved"
        live_maker = fresh if victim == "maker" else maker
        live_taker = fresh if victim == "taker" else taker
        seller, buyer = ((live_maker, live_taker) if maker_sells_usdt
                         else (live_taker, live_maker))
        assert usdt_balance(seller) == start - USDT_UNITS, usdt_balance(seller)
        assert usdt_balance(buyer) == USDT_UNITS, usdt_balance(buyer)
        expect_gain(h, btc_before, "the USDT seller")
        print(f"[e2e] rescued from the seed alone: {victim} at `{stage}`, "
              f"{'sells' if (victim == 'maker') == maker_sells_usdt else 'buys'} USDT")
    finally:
        desk.close()


# --- a public TRON test network (PACT_TRON_LIVE=1) --------------------------
# The same swaps against the real thing: energy and bandwidth fees, three-
# second blocks, about a minute to finality. The parties keep their seeds
# between runs (a gitignored file) so the TRX paid into their accounts is
# reused, and every check is on what CHANGED, not on absolute balances.
LIVE_PARTIES_FILE = os.path.join(HELPER_DIR, ".nile-parties.json")
# What each party's account is topped up to (PACT_TRON_LIVE_TRX: less, when the
# funded key is running low - a swap needs the 150 TRX reserve plus its fees).
LIVE_TRX = int(os.environ.get("PACT_TRON_LIVE_TRX", "300"))


def live_party(name, h, tron, btc_wallet, started):
    """`started` collects every daemon as soon as it runs, so a top-up that
    fails on the public network never leaves one behind."""
    seeds = {}
    if os.path.exists(LIVE_PARTIES_FILE):
        with open(LIVE_PARTIES_FILE, encoding="utf-8") as fh:
            seeds = json.load(fh)
    party = h.rig.party(name, btc_wallet, extra_coins=[tron.coin()],
                        extra_env=tron.env(), auto_init=False).start()
    started.append(party)
    mnemonic = party.setup_seed(mnemonic=seeds.get(name))
    if seeds.get(name) != mnemonic:
        seeds[name] = mnemonic
        with open(LIVE_PARTIES_FILE, "w", encoding="utf-8") as fh:
            json.dump(seeds, fh, indent=2)
    h.rig.fund(party)
    party.tron_address = party.rpc("getnewaddress", COIN_ID)["address"]
    tron.fund(party.tron_address, trx=LIVE_TRX)
    return party


def live_swap(h, usdt_is_leg_a):
    """One complete swap with the USDT leg on the public test network."""
    assert LIVE, "set PACT_TRON_LIVE=1 (and see framework/tron.py) to run this"
    tron = TronNode(h.workdir).start()
    started_parties = []
    try:
        alice = live_party("live-usdt-seller" if usdt_is_leg_a else "live-usdt-buyer", h, tron,
                           EMPTY_BTC_WALLET if usdt_is_leg_a else FUNDED_BTC_WALLET,
                           started_parties)
        bob = live_party("live-usdt-buyer" if usdt_is_leg_a else "live-usdt-seller", h, tron,
                         FUNDED_BTC_WALLET if usdt_is_leg_a else EMPTY_BTC_WALLET,
                         started_parties)
        seller, buyer = (alice, bob) if usdt_is_leg_a else (bob, alice)
        had = usdt_balance(seller)
        tron.fund(seller.tron_address, usdt_units=USDT_UNITS)
        # A token the harness cannot mint: the seller must hold it already.
        want = USDT_UNITS if tron.real_token else had + USDT_UNITS
        wait_until(lambda: usdt_balance(seller) >= want, timeout=180, poll=3,
                   what="the USDT to sell showing in the seller's wallet")
        usdt0 = {p.name: usdt_balance(p) for p in (seller, buyer)}
        trx0 = {p.name: tron.trx_sun(p.tron_address) for p in (seller, buyer)}
        btc_before = btc_balance_sat(h)

        t2, t1 = timelocks(h, tron)
        give, get = f"{COIN_ID}:{USDT}", OTHER
        if not usdt_is_leg_a:
            give, get = get, give
        handshake(h, alice, bob, give, get, t1, t2, "live")

        started = time.time()
        states = None
        while True:
            for p in (alice, bob):
                p.tick()
            h.rig.mine()
            tron.mine()
            now = (state(alice), state(bob))
            if now != states:
                states = now
                print(f"[live] +{time.time() - started:4.0f}s  alice={now[0]} bob={now[1]}")
            if now == ("completed", "completed"):
                break
            assert time.time() - started < 25 * 60, f"no completion in 25 minutes: {now}"

        took = time.time() - started
        assert usdt_balance(seller) == usdt0[seller.name] - USDT_UNITS, usdt_balance(seller)
        assert usdt_balance(buyer) == usdt0[buyer.name] + USDT_UNITS, usdt_balance(buyer)
        expect_gain(h, btc_before, "the USDT seller")
        spent = {p.name: (trx0[p.name] - tron.trx_sun(p.tron_address)) / 1e6
                 for p in (seller, buyer)}
        print(f"[live] swap completed in {took:.0f}s (USDT is leg "
              f"{'A' if usdt_is_leg_a else 'B'}). TRX paid in network fees: "
              f"seller (locks) {spent[seller.name]:.3f}, buyer (claims) {spent[buyer.name]:.3f}")
    finally:
        for party in started_parties:
            party.stop()


def live_refund(h):
    """The way out, on the public test network: the USDT seller locks, the
    buyer never does, and after the timelock — on the network's own clock,
    with real finality — the seller takes the USDT back from the contract."""
    assert LIVE, "set PACT_TRON_LIVE=1 (and see framework/tron.py) to run this"
    tron = TronNode(h.workdir).start()
    started_parties = []
    try:
        seller = live_party("live-usdt-seller", h, tron, EMPTY_BTC_WALLET, started_parties)
        buyer = live_party("live-usdt-buyer", h, tron, FUNDED_BTC_WALLET, started_parties)
        had = usdt_balance(seller)
        tron.fund(seller.tron_address, usdt_units=USDT_UNITS)
        # A token the harness cannot mint: the seller must hold it already.
        want = USDT_UNITS if tron.real_token else had + USDT_UNITS
        wait_until(lambda: usdt_balance(seller) >= want, timeout=180, poll=3,
                   what="the USDT to sell showing in the seller's wallet")
        usdt0 = usdt_balance(seller)
        trx0 = tron.trx_sun(seller.tron_address)

        t2, t1 = timelocks(h, tron, t2_in=300, gap=240)
        handshake(h, seller, buyer, f"{COIN_ID}:{USDT}", OTHER, t1, t2, "liverf")
        started = time.time()

        def locked():
            seller.tick()
            tron.mine()
            return usdt_balance(seller) == usdt0 - USDT_UNITS

        wait_until(locked, timeout=240, poll=1, what="the seller's USDT lock")
        print(f"[live] +{time.time() - started:4.0f}s  USDT locked; the buyer stays away; "
              f"waiting for T1 (in {t1 - time.time():.0f}s)")
        tron.wait_until_time(t1)

        def refunded():
            seller.tick()
            tron.mine()
            return state(seller) == "refunded" and usdt_balance(seller) == usdt0

        wait_until(refunded, timeout=600, poll=1, what="the seller's USDT refund")
        spent = (trx0 - tron.trx_sun(seller.tron_address)) / 1e6
        print(f"[live] refund completed {time.time() - t1:.0f}s after T1. "
              f"TRX paid in network fees for lock + refund: {spent:.3f}")
    finally:
        for party in started_parties:
            party.stop()


def test_wallet(h):
    """The wallet side of the coin, as the app uses it: an endpoint is checked
    before it is saved, the fee preview answers for a USDT pair, and both the
    USDT and the TRX leave the wallet account by a plain send."""
    tron = TronNode(h.workdir).start()
    # Alice's list starts with an address nothing listens on and ends with
    # another: everything below has to work around the first, and never needs
    # the last.
    dead_first, dead_last = "http://127.0.0.1:9", "http://127.0.0.1:19"
    alice = tron_party("alice", h, tron, EMPTY_BTC_WALLET,
                       endpoints=[dead_first, tron.url, dead_last])
    bob = tron_party("bob", h, tron, FUNDED_BTC_WALLET)
    try:
        # -- the endpoint list, as the Network page shows it -----------------
        # Health is learned from traffic: before any, nothing is known.
        cold = alice.rpc("serverstatus", COIN_ID)["servers"]
        assert all(s["state"] == "untested" for s in cold), cold
        entry = next(c for c in alice.rpc("listcoins")["coins"] if c["id"] == COIN_ID)
        assert entry["status"] == "ok" and entry["servers_total"] == 3, entry
        assert entry["servers_healthy"] == 1 and entry["servers_down"] >= 1, entry
        servers = {s["url"]: s for s in alice.rpc("serverstatus", COIN_ID)["servers"]}
        assert list(servers) == [dead_first, tron.url.rstrip("/"), dead_last], servers
        assert servers[dead_first]["state"] == "down", servers
        assert servers[dead_first]["role"] == "standby", servers
        assert servers[tron.url.rstrip("/")]["state"] == "healthy", servers
        assert servers[tron.url.rstrip("/")]["role"] == "view", servers
        # Reachable or not, the last one was never asked: the live one did.
        assert servers[dead_last]["requests"] <= 1, servers
        print(f"[e2e] endpoints: {[(s['url'], s['state'], s.get('role')) for s in servers.values()]}")

        # -- the endpoint check behind "Save" in coin setup -----------------
        ok = alice.rpc("validatecoin", COIN_ID, tron.url)
        assert ok["ok"] and ok["tip_height"] >= 0, ok
        for bad, why in (("http://127.0.0.1:9", "nothing listens there"),
                         ("ftp://example.invalid", "not an http address"),
                         ("", "no endpoint")):
            try:
                alice.rpc("validatecoin", COIN_ID, bad)
            except RuntimeError as e:
                print(f"[e2e] endpoint refused ({why}): {str(e)[:110]}")
            else:
                raise AssertionError(f"validatecoin accepted {bad!r} ({why})")

        # -- what the app shows on the wallet card --------------------------
        tron.fund(alice.tron_address, usdt_units=USDT_UNITS)
        entry = next(c for c in alice.rpc("listcoins")["coins"] if c["id"] == COIN_ID)
        assert entry["kind"] == "account" and entry["decimals"] == 6, entry
        assert entry["address"] == alice.tron_address, entry
        assert entry["gas_symbol"] == "TRX" and entry["gas_ready"] is True, entry
        assert entry["gas_balance"] >= entry["gas_reserve"] > 0, entry

        # -- the fee preview, both ways round --------------------------------
        fees = alice.rpc("estimateswapfees", COIN_ID, PAIR)
        assert fees["give"]["kind"] == "account" and fees["give"]["fee_coin"] == "TRX", fees
        assert [leg["name"] for leg in fees["give"]["legs"]] == ["fund", "refund"], fees
        assert all(leg["fee_native"] > 0 for leg in fees["give"]["legs"]), fees
        assert fees["get"]["legs"][0]["fee_sat"] > 0, fees
        fees = alice.rpc("estimateswapfees", PAIR, COIN_ID)
        assert fees["get"]["kind"] == "account", fees
        assert [leg["name"] for leg in fees["get"]["legs"]] == ["redeem"], fees
        assert fees["give"]["legs"][0]["fee_sat"] > 0, fees
        send_fees = alice.rpc("estimatesendfee", COIN_ID)
        assert send_fees["token_fee_native"] > send_fees["native_fee_native"] > 0, send_fees

        # -- sending USDT ----------------------------------------------------
        part = 2_500_000
        assert USDT_UNITS > part
        sent = alice.rpc("sendtoaddress", COIN_ID, bob.tron_address, "2.5")
        assert len(sent["txid"]) == 64, sent
        tron.mine()
        wait_until(lambda: usdt_balance(bob) == part, timeout=30, poll=1,
                   what="the USDT arriving")
        assert usdt_balance(alice) == USDT_UNITS - part
        alice.rpc("sendtoaddress", COIN_ID, bob.tron_address, "all")
        tron.mine()
        wait_until(lambda: usdt_balance(bob) == USDT_UNITS, timeout=30, poll=1,
                   what="the rest of the USDT arriving")
        assert usdt_balance(alice) == 0

        # -- sending TRX -----------------------------------------------------
        before = tron.trx_sun(bob.tron_address)
        alice.rpc("sendgas", COIN_ID, bob.tron_address, "12.5")
        tron.mine()
        wait_until(lambda: tron.trx_sun(bob.tron_address) == before + 12_500_000,
                   timeout=30, poll=1, what="the TRX arriving")

        # -- what a send refuses ---------------------------------------------
        def refused(what, needle, *call):
            try:
                alice.rpc(*call)
            except RuntimeError as e:
                assert needle in str(e), f"{what}: refused for another reason: {e}"
                print(f"[e2e] {what}: refused - {str(e)[:120]}")
            else:
                raise AssertionError(f"{what}: was not refused")

        refused("USDT the wallet does not hold", "nothing to send",
                "sendtoaddress", COIN_ID, bob.tron_address, "all")
        refused("a mistyped address", "not a valid address",
                "sendtoaddress", COIN_ID, bob.tron_address[:-4] + "abcd", "1")
        refused("a send to the wallet itself", "own address",
                "sendgas", COIN_ID, alice.tron_address, "1")
        refused("more TRX than the wallet holds", "not enough",
                "sendgas", COIN_ID, bob.tron_address, "100000")
        refused("TRX from a Bitcoin wallet", "sendtoaddress",
                "sendgas", PAIR, bob.tron_address, "1")
    finally:
        alice.stop()
        bob.stop()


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
        handshake(h, alice, bob, OTHER, f"{COIN_ID}:{USDT}", t1, t2, "lf")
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
        handshake(h, alice, bob, OTHER, f"{COIN_ID}:{USDT}", t1, t2, "ng")
        said_why = False
        for _ in range(3):
            for ev in alice.tick():
                assert "fund" not in ev["action"], ev
                said_why |= "cannot pay to claim" in ev["detail"]
            bob.tick()
            h.rig.mine()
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
    btc_rest = BACKEND == "electrum" and PAIR == "btc"
    pocx_rest = BACKEND == "electrum" and PAIR == "btcx"
    # A scenario that waits out a real timelock needs both chains on the wall
    # clock. The PoCX regtest node cannot be (forging moves its clock ahead),
    # so those scenarios run against Bitcoin only.
    waits_timelock = False

    def body(self):
        raise NotImplementedError

    def run_test(self):
        self.h.rig = Rig(self.h)
        try:
            self.h.rig.start()
            self.body()
        finally:
            self.h.rig.stop()


class UsdtForBtc(TronScenario):
    def body(self):
        test_usdt_for_btc(self.h)


class BtcForUsdt(TronScenario):
    def body(self):
        test_btc_for_usdt(self.h)


class RefundUsdtLegB(TronScenario):
    waits_timelock = True

    def body(self):
        test_refunds_usdt_leg_b(self.h)


class RefundUsdtLegA(TronScenario):
    waits_timelock = True

    def body(self):
        test_refunds_usdt_leg_a(self.h)


class NoGasNoLock(TronScenario):
    def body(self):
        test_no_gas_no_lock(self.h)


class LateFunderAborts(TronScenario):
    waits_timelock = True

    def body(self):
        test_late_funder_aborts(self.h)


class BoardUsdtForBtc(TronScenario):
    def body(self):
        test_board_usdt_for_btc(self.h)


class BoardBtcForUsdt(TronScenario):
    def body(self):
        test_board_btc_for_usdt(self.h)


class StandbyReclaimsUsdt(TronScenario):
    waits_timelock = True

    def body(self):
        test_standby_reclaims_usdt(self.h)


class SecondMachines(TronScenario):
    def body(self):
        test_second_machines(self.h)


class MakerStandbySellsUsdt(TronScenario):
    def body(self):
        maker_standby_completes(self.h, True)


class MakerStandbySellsBtc(TronScenario):
    def body(self):
        maker_standby_completes(self.h, False)


class TakerStandbyClaimsUsdt(TronScenario):
    def body(self):
        taker_standby_claims_after_reveal(self.h, True)


class TakerStandbyClaimsBtc(TronScenario):
    def body(self):
        taker_standby_claims_after_reveal(self.h, False)


class WatchingStandbyReclaimsUsdt(TronScenario):
    waits_timelock = True

    def body(self):
        standby_reclaims_usdt_after_btc_refund(self.h, True)


class LateStandbyReclaimsUsdt(TronScenario):
    waits_timelock = True

    def body(self):
        standby_reclaims_usdt_after_btc_refund(self.h, False)


class PrefundingTakeoverSellsUsdt(TronScenario):
    def body(self):
        prefunding_takeover(self.h, True)


class PrefundingTakeoverSellsBtc(TronScenario):
    def body(self):
        prefunding_takeover(self.h, False)


class FeeBumpsUsdtLegA(TronScenario):
    def body(self):
        fee_bumps(self.h, True)


class FeeBumpsUsdtLegB(TronScenario):
    def body(self):
        fee_bumps(self.h, False)


class RestartsUsdtLegA(TronScenario):
    def body(self):
        restarts_mid_swap(self.h, True)


class RestartsUsdtLegB(TronScenario):
    def body(self):
        restarts_mid_swap(self.h, False)


class WrongLocksIgnored(TronScenario):
    def body(self):
        test_wrong_locks_are_ignored(self.h)


class GatesRefuseUnpayableSwaps(TronScenario):
    def body(self):
        test_gates_refuse_unpayable_swaps(self.h)


class RescueMakerOwnLockSellsUsdt(TronScenario):
    def body(self):
        rescue_from_seed(self.h, "maker", "own_lock", True)


class RescueMakerOwnLockSellsBtc(TronScenario):
    def body(self):
        rescue_from_seed(self.h, "maker", "own_lock", False)


class RescueMakerLockedSellsUsdt(TronScenario):
    def body(self):
        rescue_from_seed(self.h, "maker", "locked", True)


class RescueMakerLockedSellsBtc(TronScenario):
    def body(self):
        rescue_from_seed(self.h, "maker", "locked", False)


class RescueTakerLockedPaysBtc(TronScenario):
    def body(self):
        rescue_from_seed(self.h, "taker", "locked", True)


class RescueTakerLockedPaysUsdt(TronScenario):
    def body(self):
        rescue_from_seed(self.h, "taker", "locked", False)


class RescueTakerRevealedClaimsUsdt(TronScenario):
    def body(self):
        rescue_from_seed(self.h, "taker", "revealed", True)


class RescueTakerRevealedClaimsBtc(TronScenario):
    def body(self):
        rescue_from_seed(self.h, "taker", "revealed", False)


class LiveUsdtForBtc(TronScenario):
    def body(self):
        live_swap(self.h, True)


class LiveBtcForUsdt(TronScenario):
    def body(self):
        live_swap(self.h, False)


class LiveRefundUsdt(TronScenario):
    def body(self):
        live_refund(self.h)


class WalletSendsAndChecks(TronScenario):
    def body(self):
        test_wallet(self.h)


SCENARIOS = [UsdtForBtc, BtcForUsdt, BoardUsdtForBtc, BoardBtcForUsdt,
             SecondMachines, MakerStandbySellsUsdt, MakerStandbySellsBtc,
             TakerStandbyClaimsUsdt, TakerStandbyClaimsBtc,
             PrefundingTakeoverSellsUsdt, PrefundingTakeoverSellsBtc,
             StandbyReclaimsUsdt, WatchingStandbyReclaimsUsdt, LateStandbyReclaimsUsdt,
             RescueMakerOwnLockSellsUsdt, RescueMakerOwnLockSellsBtc, RescueMakerLockedSellsUsdt, RescueMakerLockedSellsBtc,
             RescueTakerLockedPaysBtc, RescueTakerLockedPaysUsdt, RescueTakerRevealedClaimsUsdt, RescueTakerRevealedClaimsBtc,
             FeeBumpsUsdtLegA, FeeBumpsUsdtLegB, RestartsUsdtLegA, RestartsUsdtLegB,
             NoGasNoLock, GatesRefuseUnpayableSwaps, WrongLocksIgnored, LateFunderAborts, RefundUsdtLegB, RefundUsdtLegA,
             WalletSendsAndChecks]

# PACT_USDT_SET=smoke: one of each kind — a swap each way, the board, a
# takeover on each side, a rescue on each side, a refund. What a pull request runs on the variants
# whose full suite runs nightly.
SMOKE = [UsdtForBtc, BtcForUsdt, BoardBtcForUsdt, MakerStandbySellsBtc,
         TakerStandbyClaimsUsdt, PrefundingTakeoverSellsBtc, FeeBumpsUsdtLegA,
         RescueMakerLockedSellsBtc, RescueTakerRevealedClaimsUsdt, RefundUsdtLegB, WalletSendsAndChecks]
if os.environ.get("PACT_USDT_SET", "all") == "smoke":
    SCENARIOS = SMOKE
if PAIR == "btcx":
    SCENARIOS = [cls for cls in SCENARIOS if not cls.waits_timelock]
# A public network has none of the local node's shortcuts the scenarios above
# lean on (blocks on demand, balances set at will): there, only the live swaps.
if LIVE:
    SCENARIOS = [LiveUsdtForBtc, LiveBtcForUsdt, LiveRefundUsdt]

if __name__ == "__main__":
    print(f"[e2e] USDT-TRON against {PAIR}, {BACKEND} backend")
    run_scenarios(SCENARIOS)
