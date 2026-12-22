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

Clocks: the BTC node runs on the harness mock clock, the TRON chain on the wall
clock (it has no mocktime). Timelocks are absolute and shared by both legs, so
every scenario places them after BOTH clocks.
"""

import os
import sys

sys.path.insert(0, os.path.normpath(
    os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")))

from framework.daemon import Party  # noqa: E402
from framework.testbase import PactTestFramework, run_scenarios  # noqa: E402
from framework.tron import COIN_ID, TronNode  # noqa: E402
from framework.util import msg, swap_id_from  # noqa: E402

USDT = "25"               # the USDT leg, whole tokens …
USDT_UNITS = 25_000_000   # … and in base units (6 decimals)
BTC = "0.001"
BTC_SAT = 100_000
FUNDED_BTC_WALLET = "bob_btc"     # the harness's funded BTC wallet
EMPTY_BTC_WALLET = "alice_btc"
START_TRX = 500                   # gas money for each party's TRON account


def tron_party(name, h, tron, btc_wallet):
    """A party with BTC and USDT-TRON attached. Its TRON account is funded with
    gas (TRX) only; USDT goes to whoever sells it."""
    pocx_wallet = "alice_btcx" if btc_wallet == FUNDED_BTC_WALLET else "bob_btcx"
    party = Party(name, h, h.workdir, pocx_wallet, btc_wallet,
                  extra_coins=[tron.coin()], extra_env=tron.env()).start()
    party.tron_address = party.rpc("getnewaddress", COIN_ID)["address"]
    tron.fund(party.tron_address, trx=START_TRX)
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
    """Tick every party, then let both chains move one block, until done()."""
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


class UsdtForBtc(PactTestFramework):
    def run_test(self):
        test_usdt_for_btc(self.h)


class BtcForUsdt(PactTestFramework):
    def run_test(self):
        test_btc_for_usdt(self.h)


SCENARIOS = [UsdtForBtc, BtcForUsdt]

if __name__ == "__main__":
    run_scenarios(SCENARIOS)
