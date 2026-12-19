#!/usr/bin/env python3
"""Dogecoin-family conformance scenarios: Pepecoin and Dogecoin on regtest.

These chains have no SegWit, so a swap leg on them is a P2SH-wrapped HTLC
funded from a BIP-44 P2PKH wallet, signed with the legacy sighash, at their
own fee and dust floors (spec/protocol.md §14). pactd reaches them through
the nodeless (Electrum) wallet only; each scenario runs a real node plus a
real ElectrumX (framework/dogefam.py).

The matrix, per coin:
  * maker swap   — the legacy chain is leg A (funded by the maker)
  * taker swap   — the legacy chain is leg B (funded by the taker; the maker
                   reveals the secret in a scriptSig there)
  * refund       — the counterparty never funds; the leg comes back by itself
  * malleation   — the funding transaction confirms under a DIFFERENT txid
                   (third-party signature malleation, possible on every
                   pre-SegWit chain); the swap must still settle

Run:  python tests/dogefam.py [--filter SUBSTR] [--keep] [--no-build]
Needs bin/pepecoind + bin/dogecoind and ElectrumX (`pip install e-x`).
"""

import os
import sys
import time

sys.path.insert(0, os.path.normpath(
    os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")))

from framework.clock import chain_time  # noqa: E402
from framework.daemon import Party  # noqa: E402
from framework.dogefam import (  # noqa: E402
    START_HEIGHT, ElectrumXServer, LegacyNode, malleate_legacy_tx, user_packs_dir,
)
from framework.services import Corkboard  # noqa: E402
from framework.testbase import PactTestFramework, run_scenarios  # noqa: E402
from framework.util import handshake_done  # noqa: E402

COIN = 100_000_000
GIVE = "100.0"                 # of the legacy coin
GIVE_SAT = 100 * COIN
BTC = "0.001"
BTCX = "50.0"
# Everything a party can lose to fees on a legacy leg: fund 226 vB + claim
# 327 vB at 1000 base units per vB is 0.00553 coin; allow 0.02.
FEE_SLACK = 2_000_000
T1_SECS, T2_SECS = 4 * 3600, 2 * 3600


class Stack:
    """One legacy chain next to the harness's btcx/btc nodes."""

    def __init__(self, h, coin):
        self.h = h
        self.coin = coin
        self.node = LegacyNode(coin, h.workdir)
        self.electrum = ElectrumXServer(h.workdir, self.node)
        self.board = Corkboard(h.workdir)
        self.packs = user_packs_dir(h.workdir, [coin])

    def start(self):
        self.node.start()
        # Same mock clock as the other chains, then past BIP65 activation.
        self.node.set_mocktime(max(chain_time(self.h.pocx), chain_time(self.h.btc)))
        self.node.mine_to(START_HEIGHT)
        self.electrum.start()
        self.electrum.wait_synced()
        self.board.start()
        print(f"[dogefam] {self.coin} node at height {self.node.rpc('getblockcount')}, "
              "ElectrumX synced")

    def stop(self):
        self.board.stop()
        self.electrum.stop()
        self.node.stop()

    def party(self, name, pocx_wallet, btc_wallet, auto_fund=True):
        return Party(name, self.h, self.h.workdir, pocx_wallet, btc_wallet,
                     board_url=self.board.url, auto_fund=auto_fund,
                     coins_dir=self.packs,
                     extra_coins=[(self.coin, self.electrum.url)]).start()

    def mine(self, blocks=1):
        self.node.generate(blocks)
        self.electrum.wait_synced()

    def mine_all(self):
        self.h.pocx.generate(1, "alice_btcx")
        self.h.btc.generate(1, "bob_btc")
        self.mine()

    def advance_time(self, seconds):
        """Jump every chain's clock and mine so each MTP follows."""
        target = self.h.advance_time(seconds)
        self.node.set_mocktime(target)
        self.mine(12)

    def balance(self, party):
        return party.rpc("getbalance", self.coin)["balance_sat"]

    def wait_balance(self, party, cond, what, timeout=60):
        """The nodeless balance is a cache refreshed by the sync worker."""
        deadline = time.time() + timeout
        while True:
            bal = self.balance(party)
            if cond(bal):
                return bal
            assert time.time() < deadline, f"{party.name}: {what} (balance {bal})"
            time.sleep(0.5)

    def fund(self, party, coins=500):
        addr = party.rpc("getnewaddress", self.coin)["address"]
        assert addr[0] in "mn", f"expected a regtest P2PKH address: {addr}"
        self.node.rpc("sendtoaddress", addr, coins)
        self.mine()
        bal = self.wait_balance(party, lambda b: b > 0, "wallet not funded")
        assert bal == coins * COIN, f"{party.name}: funded {bal}, expected {coins * COIN}"
        print(f"[dogefam] {party.name}: {self.coin} wallet funded with {bal}")
        return bal

    def output_type(self, txid, vout):
        tx = self.node.rpc("getrawtransaction", txid, True)
        return tx["vout"][vout]["scriptPubKey"]["type"]


def swaps_of(party):
    return party.rpc("listswaps")


def tick_all(*parties):
    for party in parties:
        for ev in party.rpc("tick")["events"]:
            print(f"[dogefam]   {party.name}: {ev['action']} {ev['detail'][:90]}")


def drive(stack, a, b, done, rounds=40, label="swap"):
    """Tick both parties and mine every chain until `done()`."""
    for round_no in range(rounds):
        tick_all(a, b)
        if done():
            print(f"[dogefam] {label}: done after {round_no + 1} rounds")
            return
        if handshake_done(a, b):
            stack.mine_all()
    raise AssertionError(f"{label} did not finish: a={swaps_of(a)}, b={swaps_of(b)}")


def both_completed(a, b):
    def done():
        sa, sb = swaps_of(a), swaps_of(b)
        return bool(sa and sb and sa[0]["state"] == "completed"
                    and sb[0]["state"] == "completed")
    return done


def test_maker_swap(stack):
    """Alice gives the legacy coin (leg A, P2SH) for BTC. Bob claims it into
    his own nodeless P2PKH wallet."""
    coin, h = stack.coin, stack.h
    alice = stack.party(f"{coin}-alice-m", "alice_btcx", "alice_btc")
    bob = stack.party(f"{coin}-bob-m", "bob_btcx", "bob_btc")
    try:
        before = stack.fund(alice)
        alice_btc_before = h.btc.rpc("getbalance", wallet="alice_btc")

        est = alice.rpc("estimateswapfees", coin, "btc")
        give = est["give"]
        assert give["legs"][0]["vbytes"] == 226, give          # legacy 1-in-2-out
        assert give["fee_rate_sat_per_vb"] >= 1000, give       # the chain's floor

        offer_id = alice.rpc("boardpostoffer", f"{coin}:{GIVE}", f"btc:{BTC}",
                             T1_SECS, T2_SECS, "pact-htlc-v1")["offer_id"]
        bob.rpc("boardtake", offer_id)
        drive(stack, alice, bob, both_completed(alice, bob), label=f"{coin} maker swap")

        rec = alice.rpc("getswap", swaps_of(alice)[0]["swap_id"])
        kind = stack.output_type(rec["htlc_a_txid"], rec["htlc_a_vout"])
        assert kind == "scripthash", f"leg A must be a P2SH output, got {kind}"

        spent = before - stack.wait_balance(alice, lambda b: b < before, "no spend seen")
        assert GIVE_SAT <= spent < GIVE_SAT + FEE_SLACK, f"alice spent {spent}"
        got = stack.wait_balance(bob, lambda b: b > 0, "bob's claim not seen")
        assert GIVE_SAT - FEE_SLACK < got <= GIVE_SAT, f"bob received {got}"
        gained = h.btc.rpc("getbalance", wallet="alice_btc") - alice_btc_before
        assert 0.00099 < gained <= 0.001, f"alice received {gained} BTC"
        print(f"[dogefam] {coin} maker swap OK (P2SH leg A, both wallets settled)")
    finally:
        alice.stop()
        bob.stop()


def test_taker_swap(stack):
    """Alice gives BTCX for the legacy coin: the legacy chain is leg B, funded
    by Bob from his P2PKH wallet. Alice's claim reveals the secret inside a
    scriptSig there, and Bob must read it from that scriptSig."""
    coin = stack.coin
    alice = stack.party(f"{coin}-alice-t", "alice_btcx", "alice_btc")
    bob = stack.party(f"{coin}-bob-t", "bob_btcx", "bob_btc")
    try:
        before = stack.fund(bob)
        offer_id = alice.rpc("boardpostoffer", f"btcx:{BTCX}", f"{coin}:{GIVE}",
                             T1_SECS, T2_SECS, "pact-htlc-v1")["offer_id"]
        bob.rpc("boardtake", offer_id)
        drive(stack, alice, bob, both_completed(alice, bob), label=f"{coin} taker swap")

        rec = bob.rpc("getswap", swaps_of(bob)[0]["swap_id"])
        kind = stack.output_type(rec["htlc_b_txid"], rec["htlc_b_vout"])
        assert kind == "scripthash", f"leg B must be a P2SH output, got {kind}"

        spent = before - stack.wait_balance(bob, lambda b: b < before, "no spend seen")
        assert GIVE_SAT <= spent < GIVE_SAT + FEE_SLACK, f"bob spent {spent}"
        got = stack.wait_balance(alice, lambda b: b > 0, "alice's claim not seen")
        assert GIVE_SAT - FEE_SLACK < got <= GIVE_SAT, f"alice received {got}"
        print(f"[dogefam] {coin} taker swap OK (P2SH leg B, secret read from scriptSig)")
    finally:
        alice.stop()
        bob.stop()


def test_refund(stack):
    """Bob never funds his leg. After the timelock Alice's daemon takes her
    legacy-chain leg back on its own."""
    coin = stack.coin
    alice = stack.party(f"{coin}-alice-r", "alice_btcx", "alice_btc")
    bob = stack.party(f"{coin}-bob-r", "bob_btcx", "bob_btc", auto_fund=False)
    try:
        before = stack.fund(alice)
        offer_id = alice.rpc("boardpostoffer", f"{coin}:{GIVE}", f"btc:{BTC}",
                             T1_SECS, T2_SECS, "pact-htlc-v1")["offer_id"]
        bob.rpc("boardtake", offer_id)

        def leg_a_locked():
            sa = swaps_of(alice)
            return bool(sa and stack.balance(alice) <= before - GIVE_SAT)
        drive(stack, alice, bob, leg_a_locked, label=f"{coin} leg A lock")
        sid = swaps_of(alice)[0]["swap_id"]
        stack.mine_all()

        # Past T1 on every chain, without ticking in between.
        stack.advance_time(5 * 3600)

        def refunded():
            return alice.rpc("getswap", sid)["state"] == "refunded"
        drive(stack, alice, bob, refunded, rounds=15, label=f"{coin} refund")
        stack.mine_all()

        after = stack.wait_balance(alice, lambda b: b > before - FEE_SLACK,
                                   "refund not back in the wallet")
        assert before - FEE_SLACK < after < before, f"{before} -> {after}"
        print(f"[dogefam] {coin} refund OK ({before - after} paid in fees)")
    finally:
        alice.stop()
        bob.stop()


def test_malleated_funding(stack):
    """Alice's leg-A funding transaction is malleated before it confirms: the
    same coins, the same outputs, another txid. Her record points at a txid
    that will never confirm. Both parties must find the lock by its script
    and settle on the real outpoint — no funds stranded, nothing paid twice."""
    coin, node = stack.coin, stack.node
    alice = stack.party(f"{coin}-alice-x", "alice_btcx", "alice_btc")
    bob = stack.party(f"{coin}-bob-x", "bob_btcx", "bob_btc")
    try:
        before = stack.fund(alice)
        offer_id = alice.rpc("boardpostoffer", f"{coin}:{GIVE}", f"btc:{BTC}",
                             T1_SECS, T2_SECS, "pact-htlc-v1")["offer_id"]
        bob.rpc("boardtake", offer_id)

        # Handshake and leg-A broadcast, but NO block yet.
        original = None
        for _ in range(20):
            tick_all(alice, bob)
            sa = swaps_of(alice)
            if sa:
                rec = alice.rpc("getswap", sa[0]["swap_id"])
                if rec.get("htlc_a_txid") and rec["htlc_a_txid"] in node.rpc("getrawmempool"):
                    original = rec["htlc_a_txid"]
                    break
            time.sleep(0.3)
        assert original, f"leg A never reached the mempool: {swaps_of(alice)}"
        sid = swaps_of(alice)[0]["swap_id"]

        raw = node.rpc("getrawtransaction", original)
        twin_hex, twin = malleate_legacy_tx(raw)
        assert twin != original

        # Drop the original from the only mempool there is, then get the twin
        # mined in its place. Alice is offline meanwhile (her wallet would
        # re-announce the original) and comes back to a chain that confirmed
        # a transaction she never signed in that form.
        alice.stop()
        node.restart_with_empty_mempool()
        assert node.rpc("getrawmempool") == [], node.rpc("getrawmempool")
        # Relay policy refuses a high-S signature; consensus does not. A
        # miner can include the twin, so the test mines it directly.
        try:
            node.rpc("sendrawtransaction", twin_hex)
        except Exception as exc:  # noqa: BLE001 — the refusal is the point
            assert "S value" in str(exc) or "non-mandatory" in str(exc), exc
        else:
            raise AssertionError("the node relayed a high-S transaction")
        node.mine_block_with([twin_hex])
        stack.electrum.wait_synced()
        assert node.rpc("getrawtransaction", twin, True)["confirmations"] == 1
        print(f"[dogefam] funding malleated: {original[:16]}… confirmed as {twin[:16]}…")
        alice.start()

        drive(stack, alice, bob, both_completed(alice, bob), rounds=60,
              label=f"{coin} malleated-funding swap")

        for party in (alice, bob):
            rec = party.rpc("getswap", sid)
            assert rec["htlc_a_txid"] == twin, (
                f"{party.name} still points at {rec['htlc_a_txid']}, not the "
                f"confirmed funding {twin}")
        # The original never confirmed and its inputs are spent by the twin.
        assert original not in node.rpc("getrawmempool")
        spent = before - stack.wait_balance(alice, lambda b: b < before, "no spend seen")
        assert GIVE_SAT <= spent < GIVE_SAT + FEE_SLACK, f"alice spent {spent} (double pay?)"
        got = stack.wait_balance(bob, lambda b: b > 0, "bob's claim not seen")
        assert GIVE_SAT - FEE_SLACK < got <= GIVE_SAT, f"bob received {got}"
        print(f"[dogefam] {coin} malleated-funding swap OK (settled on the real outpoint)")
    finally:
        alice.stop()
        bob.stop()


class _Scenario(PactTestFramework):
    coin = None
    scenario = None

    def run_test(self):
        stack = Stack(self.h, self.coin)
        try:
            stack.start()
            type(self).scenario(stack)
        finally:
            stack.stop()


def _make(coin, fn):
    name = coin.capitalize() + "".join(w.capitalize() for w in fn.__name__[5:].split("_"))
    return type(name, (_Scenario,), {"coin": coin, "scenario": staticmethod(fn)})


SCENARIOS = [
    _make(coin, fn)
    for coin in ("pep", "doge")
    for fn in (test_maker_swap, test_taker_swap, test_refund, test_malleated_funding)
]

if __name__ == "__main__":
    run_scenarios(SCENARIOS)
