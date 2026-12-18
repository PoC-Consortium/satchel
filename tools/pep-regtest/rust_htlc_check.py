#!/usr/bin/env python3
"""
Prüft die echten libswap-Transaktionen gegen echte Nodes (pep-dex, Paket 2).

Das Rust-Hilfsprogramm `htlc-spend` (pact/libswap/examples/htlc-spend.rs)
baut HTLC-Ausgaben und deren Einlösung/Rückerstattung mit genau dem Code,
den Satchel verwendet. Dieses Skript zahlt auf die Ausgaben ein und schickt
die Rust-Transaktionen an die Nodes:

- PEP: P2SH (neu, Pepecoin hat kein SegWit)
- LTC: P2WSH (Upstream-Verhalten, als Gegenprobe)

Aufruf: rust_htlc_check.py <htlc-spend> <pep_rpc_url> <ltc_rpc_url>
Erwartet laufende regtest-Nodes mit genug reifen Coinbases (run.sh startet
sie und führt vorher swap_test.py aus).
"""
import json
import os
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import swap_test as st  # noqa: E402  (gleiche RPC-/Ketten-Helfer)

HTLC_SPEND = sys.argv[1]


class RawTx:
    """Fertige Transaktion als Hex, im Format, das swap_test.expect_reject erwartet."""
    def __init__(self, built):
        self.built = built

    def hex(self):
        return self.built["tx"]


def rust(**req):
    out = subprocess.run([HTLC_SPEND, json.dumps(req)], check=True,
                         capture_output=True, text=True).stdout
    return json.loads(out)


def leg(chain, wrap, locktime, redeem_key, refund_key, secret):
    base = dict(wrap=wrap, hash_h=st.sha256(secret).hex(),
                redeem_key=redeem_key.secret.hex(), refund_key=refund_key.secret.hex(),
                locktime=locktime)
    spk = bytes.fromhex(rust(**base)["spk"])
    txid, n = chain.fund(spk, 10 * 10**8)
    chain.mine(1)
    return base, txid, n


def spend(chain, base, txid, n, mode, dest_key, preimage=None):
    req = dict(base, mode=mode, txid=txid, vout=n, value_sat=10 * 10**8,
               fee_sat=chain.fee, dest_spk=st.p2pkh_spk(dest_key.public_key.format()).hex())
    if preimage is not None:
        req["preimage"] = preimage.hex()
    return rust(**req)


def broadcast_ok(chain, built, name):
    try:
        sent = chain.rpc("sendrawtransaction", built["tx"])
        chain.mine(1)
        tx = chain.rpc("getrawtransaction", sent, True)
        st.check(name, tx.get("confirmations", 0) >= 1, "bestätigt")
    except st.RPCError as e:
        st.check(name, False, str(e)[:90])


def check_chain(chain, wrap, alice, bob):
    print(f"\n== Rust-libswap gegen {chain.name}-Node ({wrap.upper()})")
    secret = os.urandom(32)

    # Einlösen mit dem Geheimnis
    base, txid, n = leg(chain, wrap, chain.time_now() + 3600, bob, alice, secret)
    st.expect_reject(chain, RawTx(spend(chain, base, txid, n, "redeem", bob, os.urandom(32))),
                     f"{chain.name}: Einlösen mit falschem Geheimnis")
    broadcast_ok(chain, spend(chain, base, txid, n, "redeem", bob, secret),
                 f"{chain.name}: Einlösung (Rust) vom Node angenommen")

    # Rückerstattung erst nach Fristende
    base, txid, n = leg(chain, wrap, chain.time_now() + 3600, bob, alice, secret)
    refund = spend(chain, base, txid, n, "refund", alice)
    st.expect_reject(chain, RawTx(refund), f"{chain.name}: Rückerstattung vor Fristende")
    st.advance_time(chain, 2 * 3600)
    broadcast_ok(chain, refund, f"{chain.name}: Rückerstattung (Rust) nach Fristende angenommen")


def main():
    pep = st.Chain(st.RPC(sys.argv[2], "PEP"), "PEP", "PEP", fee=1_000_000, segwit=False,
                   miner_key=st.PrivateKey(st.sha256(b"pep-miner")))
    ltc = st.Chain(st.RPC(sys.argv[3], "LTC"), "LTC", "LTC", fee=10_000, segwit=True,
                   miner_key=st.PrivateKey(st.sha256(b"ltc-miner")))
    for c in (pep, ltc):
        c.next_cb = 50  # swap_test.py verbraucht die ersten Coinbases; LTC halbiert alle 150 Blöcke
    alice, bob = st.PrivateKey(st.sha256(b"alice")), st.PrivateKey(st.sha256(b"bob"))
    check_chain(pep, "p2sh", alice, bob)
    check_chain(ltc, "p2wsh", alice, bob)
    bad = [r for r in st.RESULTS if not r[1]]
    print(f"\nErgebnis: {len(st.RESULTS) - len(bad)} von {len(st.RESULTS)} Prüfungen bestanden")
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
