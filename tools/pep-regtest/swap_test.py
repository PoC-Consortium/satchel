#!/usr/bin/env python3
"""
Machbarkeits-Test: Atomic Swap PEP <-> LTC auf regtest.

- PEP-Seite: klassisches P2SH (Pepecoin hat kein SegWit), Legacy-Signatur.
- LTC-Seite: P2WSH, so wie Satchel es heute schon macht.
- Beide Seiten nutzen das gleiche Skript wie Satchels pact-htlc-v1:

    OP_IF
        OP_SIZE 32 OP_EQUALVERIFY
        OP_SHA256 <H> OP_EQUALVERIFY
        OP_DUP OP_HASH160 <hash160(redeem_pubkey)>
    OP_ELSE
        <T> OP_CHECKLOCKTIMEVERIFY OP_DROP
        OP_DUP OP_HASH160 <hash160(refund_pubkey)>
    OP_ENDIF
    OP_EQUALVERIFY OP_CHECKSIG

Ausgänge werden über ihr Outpoint (txid:vout) verfolgt, nicht über die TxID
der ausgebenden Transaktion (wichtig, weil PEP-Transaktionen ohne SegWit
veränderbar sind).

Aufruf: swap_test.py <pep_rpc_url> <ltc_rpc_url>
"""
import base64
import hashlib
import json
import os
import struct
import sys
import time
import urllib.request

from coincurve import PrivateKey
import base58

# ---------------------------------------------------------------- RPC

class RPC:
    def __init__(self, url, name):
        self.url, self.name = url, name

    def __call__(self, method, *params):
        body = json.dumps({"jsonrpc": "1.0", "id": 1, "method": method,
                           "params": list(params)}).encode()
        req = urllib.request.Request(self.url, body, {"Content-Type": "application/json"})
        user = self.url.split("//")[1].split("@")[0]
        req.add_header("Authorization", "Basic " + base64.b64encode(user.encode()).decode())
        req.full_url = self.url.split("//")[0] + "//" + self.url.split("@")[1]
        try:
            with urllib.request.urlopen(req) as r:
                res = json.load(r)
        except urllib.error.HTTPError as e:
            res = json.load(e)
        if res.get("error"):
            raise RPCError(res["error"].get("message", str(res["error"])))
        return res["result"]


class RPCError(Exception):
    pass

# ---------------------------------------------------------------- Hilfen

def sha256(b): return hashlib.sha256(b).digest()
def dsha256(b): return sha256(sha256(b))
def hash160(b): return hashlib.new("ripemd160", sha256(b)).digest()

def varint(n):
    if n < 0xfd: return bytes([n])
    if n <= 0xffff: return b"\xfd" + struct.pack("<H", n)
    if n <= 0xffffffff: return b"\xfe" + struct.pack("<I", n)
    return b"\xff" + struct.pack("<Q", n)

def push(data: bytes) -> bytes:
    n = len(data)
    if n < 0x4c: return bytes([n]) + data
    if n <= 0xff: return b"\x4c" + bytes([n]) + data
    return b"\x4d" + struct.pack("<H", n) + data

def scriptnum(n: int) -> bytes:
    if n == 0: return b""
    out = bytearray()
    a = abs(n)
    while a:
        out.append(a & 0xff); a >>= 8
    if out[-1] & 0x80: out.append(0x80 if n < 0 else 0)
    elif n < 0: out[-1] |= 0x80
    return bytes(out)

OP_0, OP_1 = b"\x00", b"\x51"
OP_IF, OP_ELSE, OP_ENDIF = b"\x63", b"\x67", b"\x68"
OP_DROP, OP_DUP, OP_SIZE = b"\x75", b"\x76", b"\x82"
OP_EQUAL, OP_EQUALVERIFY = b"\x87", b"\x88"
OP_SHA256, OP_HASH160, OP_CHECKSIG = b"\xa8", b"\xa9", b"\xac"
OP_CLTV = b"\xb1"

def htlc_script(h, redeem_pub, refund_pub, locktime):
    return (OP_IF + OP_SIZE + push(bytes([32])) + OP_EQUALVERIFY +
            OP_SHA256 + push(h) + OP_EQUALVERIFY +
            OP_DUP + OP_HASH160 + push(hash160(redeem_pub)) +
            OP_ELSE + push(scriptnum(locktime)) + OP_CLTV + OP_DROP +
            OP_DUP + OP_HASH160 + push(hash160(refund_pub)) +
            OP_ENDIF + OP_EQUALVERIFY + OP_CHECKSIG)

def p2pkh_spk(pub): return OP_DUP + OP_HASH160 + push(hash160(pub)) + OP_EQUALVERIFY + OP_CHECKSIG
def p2sh_spk(script): return OP_HASH160 + push(hash160(script)) + OP_EQUAL
def p2wsh_spk(script): return OP_0 + push(sha256(script))

def p2pkh_addr(pub, prefix=111):
    return base58.b58encode_check(bytes([prefix]) + hash160(pub)).decode()

def parse_pushes(script: bytes):
    out, i = [], 0
    while i < len(script):
        op = script[i]; i += 1
        if 0 < op < 0x4c: n = op
        elif op == 0x4c: n = script[i]; i += 1
        elif op == 0x4d: n = struct.unpack("<H", script[i:i+2])[0]; i += 2
        elif op == 0: out.append(b""); continue
        else: out.append(bytes([op])); continue
        out.append(script[i:i+n]); i += n
    return out

# ---------------------------------------------------------------- Transaktionen

class Tx:
    def __init__(self, locktime=0):
        self.version, self.vin, self.vout, self.locktime = 1, [], [], locktime

    def add_in(self, txid, n, seq=0xffffffff):
        self.vin.append({"txid": txid, "n": n, "script": b"", "seq": seq, "wit": []})

    def add_out(self, value, spk):
        self.vout.append((value, spk))

    def ser(self, witness=True):
        has_wit = witness and any(i["wit"] for i in self.vin)
        b = struct.pack("<i", self.version)
        if has_wit: b += b"\x00\x01"
        b += varint(len(self.vin))
        for i in self.vin:
            b += bytes.fromhex(i["txid"])[::-1] + struct.pack("<I", i["n"])
            b += varint(len(i["script"])) + i["script"] + struct.pack("<I", i["seq"])
        b += varint(len(self.vout))
        for v, spk in self.vout:
            b += struct.pack("<q", v) + varint(len(spk)) + spk
        if has_wit:
            for i in self.vin:
                b += varint(len(i["wit"]))
                for w in i["wit"]: b += varint(len(w)) + w
        return b + struct.pack("<I", self.locktime)

    def hex(self): return self.ser().hex()
    def txid(self): return dsha256(self.ser(witness=False))[::-1].hex()

    def sighash_legacy(self, idx, script_code, ht=1):
        saved = [i["script"] for i in self.vin]
        for k, i in enumerate(self.vin): i["script"] = script_code if k == idx else b""
        b = self.ser(witness=False) + struct.pack("<I", ht)
        for k, i in enumerate(self.vin): i["script"] = saved[k]
        return dsha256(b)

    def sighash_bip143(self, idx, script_code, amount, ht=1):
        prevouts = b"".join(bytes.fromhex(i["txid"])[::-1] + struct.pack("<I", i["n"]) for i in self.vin)
        seqs = b"".join(struct.pack("<I", i["seq"]) for i in self.vin)
        outs = b"".join(struct.pack("<q", v) + varint(len(s)) + s for v, s in self.vout)
        i = self.vin[idx]
        b = (struct.pack("<i", self.version) + dsha256(prevouts) + dsha256(seqs) +
             bytes.fromhex(i["txid"])[::-1] + struct.pack("<I", i["n"]) +
             varint(len(script_code)) + script_code + struct.pack("<q", amount) +
             struct.pack("<I", i["seq"]) + dsha256(outs) + struct.pack("<I", self.locktime) +
             struct.pack("<I", ht))
        return dsha256(b)

def sign(key: PrivateKey, digest: bytes) -> bytes:
    return key.sign(digest, hasher=None) + b"\x01"  # DER, low-S, SIGHASH_ALL

# ---------------------------------------------------------------- Kette

class Chain:
    def __init__(self, rpc, name, unit, fee, segwit, miner_key):
        self.rpc, self.name, self.unit, self.fee, self.segwit = rpc, name, unit, fee, segwit
        self.miner = miner_key
        self.miner_pub = miner_key.public_key.format()
        self.miner_addr = p2pkh_addr(self.miner_pub)
        self.next_cb = 1

    def mine(self, n=1):
        return self.rpc("generatetoaddress", n, self.miner_addr)

    def coinbase_utxo(self):
        h = self.rpc("getblockhash", self.next_cb); self.next_cb += 1
        blk = self.rpc("getblock", h)
        txid = blk["tx"][0]
        tx = self.rpc("getrawtransaction", txid, True)
        for v in tx["vout"]:
            if v["scriptPubKey"]["hex"] == p2pkh_spk(self.miner_pub).hex():
                return txid, v["n"], round(v["value"] * 1e8)
        raise RuntimeError("Coinbase nicht gefunden")

    def fund(self, spk, amount):
        """Zahlt `amount` aus einer Miner-Coinbase an spk. Gibt Outpoint zurück."""
        txid, n, value = self.coinbase_utxo()
        tx = Tx()
        tx.add_in(txid, n)
        tx.add_out(amount, spk)
        tx.add_out(value - amount - self.fee, p2pkh_spk(self.miner_pub))
        code = p2pkh_spk(self.miner_pub)
        sig = sign(self.miner, tx.sighash_legacy(0, code))
        tx.vin[0]["script"] = push(sig) + push(self.miner_pub)
        sent = self.rpc("sendrawtransaction", tx.hex())
        return sent, 0

    def broadcast(self, tx):
        return self.rpc("sendrawtransaction", tx.hex())

    def time_now(self):
        return self.rpc("getblockchaininfo")["mediantime"]

    def find_spender(self, txid, n, since_height):
        """Sucht die Transaktion, die txid:n ausgibt (Mempool + Blöcke)."""
        def spends(tx):
            return any(i.get("txid") == txid and i.get("vout") == n for i in tx["vin"])
        for t in self.rpc("getrawmempool"):
            tx = self.rpc("getrawtransaction", t, True)
            if spends(tx): return tx
        for h in range(since_height, self.rpc("getblockcount") + 1):
            blk = self.rpc("getblock", self.rpc("getblockhash", h))
            for t in blk["tx"]:
                tx = self.rpc("getrawtransaction", t, True)
                if spends(tx): return tx
        return None


class Leg:
    """Ein HTLC auf einer Kette."""
    def __init__(self, chain, h, redeem_pub, refund_pub, locktime):
        self.chain, self.h, self.locktime = chain, h, locktime
        self.redeem_pub, self.refund_pub = redeem_pub, refund_pub
        self.script = htlc_script(h, redeem_pub, refund_pub, locktime)
        self.spk = p2wsh_spk(self.script) if chain.segwit else p2sh_spk(self.script)

    def lock(self, amount):
        self.amount = amount
        self.height0 = self.chain.rpc("getblockcount")
        self.txid, self.n = self.chain.fund(self.spk, amount)
        return self.txid

    def _spend_tx(self, dest_pub, locktime, seq):
        tx = Tx(locktime=locktime)
        tx.add_in(self.txid, self.n, seq)
        tx.add_out(self.amount - self.chain.fee, p2pkh_spk(dest_pub))
        return tx

    def _finish(self, tx, key, secret, branch):
        """secret: bytes oder None; branch: True = Einlösen, False = Rückerstattung."""
        pub = key.public_key.format()
        if self.chain.segwit:
            sig = sign(key, tx.sighash_bip143(0, self.script, self.amount))
            items = [sig, pub] + ([secret] if secret is not None else [])
            tx.vin[0]["wit"] = items + [b"\x01" if branch else b"", self.script]
        else:
            sig = sign(key, tx.sighash_legacy(0, self.script))
            s = push(sig) + push(pub)
            if secret is not None: s += push(secret)
            s += (OP_1 if branch else OP_0) + push(self.script)
            tx.vin[0]["script"] = s
        return tx

    def redeem_tx(self, key, secret):
        tx = self._spend_tx(key.public_key.format(), 0, 0xffffffff)
        return self._finish(tx, key, secret, True)

    def refund_tx(self, key):
        tx = self._spend_tx(key.public_key.format(), self.locktime, 0xfffffffe)
        return self._finish(tx, key, None, False)

# ---------------------------------------------------------------- Testablauf

RESULTS = []

def check(name, ok, detail=""):
    RESULTS.append((name, ok, detail))
    print(("  OK    " if ok else "  FEHLER") + "  " + name + (f"  ({detail})" if detail else ""))

def expect_reject(chain, tx, name):
    try:
        chain.broadcast(tx)
        check(name, False, "wurde angenommen, hätte abgelehnt werden müssen")
    except RPCError as e:
        check(name, True, "abgelehnt: " + str(e)[:70])

def extract_secret(chain, spender):
    vin = spender["vin"][0]
    if vin.get("txinwitness"):
        items = [bytes.fromhex(x) for x in vin["txinwitness"]]
    else:
        items = parse_pushes(bytes.fromhex(vin["scriptSig"]["hex"]))
    return items[2]

def advance_time(chain, seconds):
    t = chain.time_now() + seconds
    chain.rpc("setmocktime", t)
    chain.mine(15)  # damit die Median-Time-Past nachzieht


def scenario_swap(pep, ltc, alice, bob, initiator_chain):
    """initiator_chain = Kette, deren Coins der Initiator (Inhaber des Geheimnisses) gibt."""
    other = ltc if initiator_chain is pep else pep
    print(f"\n== Swap: Initiator gibt {initiator_chain.unit}, bekommt {other.unit}")
    secret = os.urandom(32); h = sha256(secret)
    now = max(pep.time_now(), ltc.time_now())
    T_long, T_short = now + 2 * 3600, now + 3600
    A, B = alice.public_key.format(), bob.public_key.format()

    # 1. Alice (Initiator) sperrt ihre Coins, Bob darf mit dem Geheimnis einlösen
    leg_a = Leg(initiator_chain, h, redeem_pub=B, refund_pub=A, locktime=T_long)
    leg_a.lock(10 * 10**8); initiator_chain.mine(1)
    check(f"Alice sperrt 10 {initiator_chain.unit} im HTLC ({'P2WSH' if initiator_chain.segwit else 'P2SH'})", True)

    # 2. Bob prüft und sperrt seine Coins, Alice darf einlösen
    leg_b = Leg(other, h, redeem_pub=A, refund_pub=B, locktime=T_short)
    leg_b.lock(5 * 10**8); other.mine(1)
    check(f"Bob sperrt 5 {other.unit} im HTLC ({'P2WSH' if other.segwit else 'P2SH'})", True)

    # 3. Alice löst bei Bob ein -> Geheimnis wird öffentlich
    other.broadcast(leg_b.redeem_tx(alice, secret)); other.mine(1)
    spender = other.find_spender(leg_b.txid, leg_b.n, leg_b.height0)
    check(f"Alice löst {other.unit} ein", spender is not None)

    # 4. Bob liest das Geheimnis von der Kette und löst seinerseits ein
    found = extract_secret(other, spender)
    check("Bob findet das Geheimnis auf der Kette", found == secret)
    initiator_chain.broadcast(leg_a.redeem_tx(bob, found)); initiator_chain.mine(1)
    sp2 = initiator_chain.find_spender(leg_a.txid, leg_a.n, leg_a.height0)
    check(f"Bob löst {initiator_chain.unit} ein, Swap abgeschlossen", sp2 is not None)


def scenario_refund(pep, alice, bob):
    print("\n== Rückerstattung und Angriffe auf der PEP-Seite (P2SH)")
    secret = os.urandom(32); h = sha256(secret)
    T = pep.time_now() + 3600
    A, B = alice.public_key.format(), bob.public_key.format()
    leg = Leg(pep, h, redeem_pub=B, refund_pub=A, locktime=T)
    leg.lock(7 * 10**8); pep.mine(1)

    expect_reject(pep, leg.redeem_tx(bob, os.urandom(32)), "Bob mit falschem Geheimnis")
    expect_reject(pep, leg.refund_tx(alice), "Alice will vor Fristende zurück")
    advance_time(pep, 2 * 3600)
    expect_reject(pep, leg.refund_tx(bob), "Bob will nach Fristende Alices Rückerstattung stehlen")
    pep.broadcast(leg.refund_tx(alice)); pep.mine(1)
    check("Alice bekommt ihre PEP nach Fristende zurück",
          pep.find_spender(leg.txid, leg.n, leg.height0) is not None)

    # OP_SIZE-Schutz: Geheimnis mit 33 Byte und passendem Hash
    long_secret = os.urandom(33)
    leg2 = Leg(pep, sha256(long_secret), redeem_pub=B, refund_pub=A, locktime=pep.time_now() + 3600)
    leg2.lock(3 * 10**8); pep.mine(1)
    expect_reject(pep, leg2.redeem_tx(bob, long_secret), "Geheimnis mit falscher Länge (33 Byte)")


def main():
    pep = Chain(RPC(sys.argv[1], "PEP"), "PEP", "PEP", fee=1_000_000, segwit=False,
                miner_key=PrivateKey(sha256(b"pep-miner")))
    ltc = Chain(RPC(sys.argv[2], "LTC"), "LTC", "LTC", fee=10_000, segwit=True,
                miner_key=PrivateKey(sha256(b"ltc-miner")))
    alice, bob = PrivateKey(sha256(b"alice")), PrivateKey(sha256(b"bob"))
    now = int(time.time())
    for c in (pep, ltc):
        c.rpc("setmocktime", now)
        need = 1500 - c.rpc("getblockcount")
        while need > 0:
            c.mine(min(need, 500)); need = 1500 - c.rpc("getblockcount")
        print(f"{c.name}: {c.rpc('getblockcount')} Blöcke")

    scenario_swap(pep, ltc, alice, bob, initiator_chain=pep)
    scenario_swap(pep, ltc, alice, bob, initiator_chain=ltc)
    scenario_refund(pep, alice, bob)

    bad = [r for r in RESULTS if not r[1]]
    print(f"\nErgebnis: {len(RESULTS) - len(bad)} von {len(RESULTS)} Prüfungen bestanden")
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
