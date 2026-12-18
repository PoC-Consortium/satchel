#!/usr/bin/env python3
"""
End-to-End-Test pep-dex: ein kompletter PEP <-> LTC-Swap durch das echte
Programm (pactd), Paket 10.

Aufbau (alles regtest, alles lokal):
  - pepecoind (ohne Wallet) + ElectrumX für Pepecoin (electrumx_pep.py):
    Alice handelt PEP OHNE eigenen Node über ihre eingebaute Wallet
    (BIP-44, P2PKH) — so, wie Nutzer pep-dex später verwenden.
  - litecoind mit Wallet: die LTC-Seite beider Parteien läuft über den Node.
  - Corkboard als Schwarzes Brett.
  - Zwei pactd: Alice bietet PEP gegen LTC an, Bob nimmt an; beide mit
    Autopilot (auto-fund + Scheduler).

Szenarien:
  1. swap:   Angebot -> Annahme -> beide zahlen ein -> beide lösen ein.
             Geprüft: beide Seiten "completed", Alices PEP-Wallet um den
             Betrag gesunken, Bob hat LTC bezahlt und PEP erhalten (über
             Electrum sichtbar), PEP-HTLC war P2SH.
  2. refund: Bob zahlt nicht ein -> nach Fristablauf holt Alices Programm
             ihre PEP automatisch zurück.

Aufruf:
  e2e_swap.py --pepecoind P --litecoind L --pactd D --pact-cli C --corkboard K
Umgebung: ALLOW_ROOT=1 nötig, wenn als root (nur ElectrumX verlangt das).
"""
import argparse
import base64
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.normpath(os.path.join(HERE, "..", ".."))
sys.path.insert(0, HERE)
import swap_test as st  # noqa: E402  (RPC + Python-Signier-Helfer für die Miner-Coins)

PEP_RPC = 18611
LTC_RPC = 18711
EX_PORT = 50111
BOARD_PORT = 18790
PACTD_PORTS = iter(range(18740, 18760))

GIVE_PEP = "100.0"
GIVE_PEP_SAT = 100 * 10**8
GET_LTC = "0.5"
GET_LTC_SAT = 50_000_000

RESULTS = []


def check(name, ok, detail=""):
    RESULTS.append((name, ok))
    print(("  OK    " if ok else "  FEHLER") + "  " + name + (f"  ({detail})" if detail else ""),
          flush=True)
    return ok


# ---------------------------------------------------------------- Prozesse

class Proc:
    procs = []

    @classmethod
    def start(cls, name, cmd, log, env=None):
        f = open(log, "w")
        p = subprocess.Popen(cmd, stdout=f, stderr=subprocess.STDOUT,
                             env=dict(os.environ, **(env or {})))
        cls.procs.append((name, p, f))
        return p

    @classmethod
    def stop_all(cls):
        for _, p, f in reversed(cls.procs):
            if p.poll() is None:
                p.terminate()
                try:
                    p.wait(timeout=20)
                except subprocess.TimeoutExpired:
                    p.kill()
            f.close()
        cls.procs.clear()


def wait_port(port, what, timeout=60):
    deadline = time.time() + timeout
    while time.time() < deadline:
        with socket.socket() as s:
            if s.connect_ex(("127.0.0.1", port)) == 0:
                return
        time.sleep(0.3)
    raise TimeoutError(f"{what} nicht erreichbar auf :{port}")


def wait_until(pred, what, timeout=90, poll=0.5):
    deadline = time.time() + timeout
    while time.time() < deadline:
        v = pred()
        if v:
            return v
        time.sleep(poll)
    raise TimeoutError(f"Zeitüberschreitung: {what}")


class Node:
    def __init__(self, name, binary, datadir, port, extra):
        self.name, self.port = name, port
        os.makedirs(datadir, exist_ok=True)
        Proc.start(name, [binary, "-regtest", f"-datadir={datadir}", "-txindex=1",
                          "-server=1", "-listen=0", "-rpcuser=t", "-rpcpassword=t",
                          f"-rpcport={port}", "-printtoconsole=0"] + extra,
                   os.path.join(datadir, "stdout.log"))
        self.rpc = st.RPC(f"http://t:t@127.0.0.1:{port}", name)
        wait_until(self._up, f"{name}-RPC")

    def _up(self):
        try:
            self.rpc("getblockcount")
            return True
        except Exception:
            return False

    def url(self, wallet=None):
        return f"http://t:t@127.0.0.1:{self.port}" + (f"/wallet/{wallet}" if wallet else "")


class Pactd:
    def __init__(self, name, workdir, pactd, cli, coins, board_url):
        self.name, self.cli_bin = name, cli
        self.port = next(PACTD_PORTS)
        self.data_dir = os.path.join(workdir, f"pact-{name}")
        os.makedirs(self.data_dir, exist_ok=True)
        cmd = [pactd, "--data-dir", self.data_dir, "--network", "regtest",
               "--coins-file", os.path.join(REPO, "satchel", "coins.toml"),
               "--listen", f"127.0.0.1:{self.port}", "--tick-secs", "0",
               "--auto-init", "--auto-fund", "--board-url", board_url]
        for coin_id, url in coins:
            cmd += ["--coin", f"{coin_id}={url}"]
        Proc.start(name, cmd, os.path.join(self.data_dir, "pactd.log"),
                   env={"RUST_LOG": "pactd=debug,libswap=debug",
                        "PACT_DISABLE_KEYRING": "1"})
        cookie = os.path.join(self.data_dir, ".cookie")
        wait_until(lambda: os.path.exists(cookie), f"pactd {name} (.cookie)", timeout=60)
        wait_port(self.port, f"pactd {name}")
        self.cookie = open(cookie).read().strip()

    def rpc(self, method, *params, timeout=180):
        body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method,
                           "params": list(params)}).encode()
        req = urllib.request.Request(f"http://127.0.0.1:{self.port}/", body,
                                     {"Content-Type": "application/json",
                                      "Authorization": "Basic " + base64.b64encode(
                                          self.cookie.encode()).decode()})
        try:
            with urllib.request.urlopen(req, timeout=timeout) as r:
                data = json.load(r)
        except urllib.error.HTTPError as e:
            raise RuntimeError(f"{self.name} {method}: HTTP {e.code}: {e.read().decode()}")
        if data.get("error"):
            raise RuntimeError(f"{self.name} {method}: {data['error']}")
        return data["result"]

    def tick(self):
        evs = self.rpc("tick")["events"]
        for ev in evs:
            print(f"      {self.name}: {ev['action']} {ev.get('detail', '')[:90]}", flush=True)
        return evs


def electrum_tip():
    """Höhe, die ElectrumX meldet (-1, solange er noch nicht antwortet)."""
    try:
        s = socket.create_connection(("127.0.0.1", EX_PORT), timeout=10)
        f = s.makefile("rw")
        for i, (m, p) in enumerate((("server.version", ["pep-e2e", "1.4"]),
                                    ("blockchain.headers.subscribe", []))):
            f.write(json.dumps({"id": i, "method": m, "params": p}) + "\n")
            f.flush()
            res = json.loads(f.readline())
        s.close()
        return res.get("result", {}).get("height", -1)
    except (OSError, ValueError):
        return -1


def wait_electrum(pep):
    want = pep.rpc("getblockcount")
    wait_until(lambda: electrum_tip() >= want, f"ElectrumX auf Höhe {want}", timeout=120)


# ---------------------------------------------------------------- Ablauf

def setup(args, workdir):
    pep = Node("pep", args.pepecoind, os.path.join(workdir, "pep"), PEP_RPC, [])
    ltc = Node("ltc", args.litecoind, os.path.join(workdir, "ltc"), LTC_RPC,
               ["-vbparams=mweb:4000000000:4000000001", "-fallbackfee=0.0002"])
    now = int(time.time())
    for n in (pep, ltc):
        n.rpc("setmocktime", now)

    # PEP: Miner-Coins (Python-signiert), CLTV (BIP65) ab Höhe 1351 aktiv.
    chain = st.Chain(pep.rpc, "PEP", "PEP", fee=1_000_000, segwit=False,
                     miner_key=st.PrivateKey(st.sha256(b"e2e-pep-miner")))
    while pep.rpc("getblockcount") < 1500:
        chain.mine(500)
    # LTC: Wallets, Bob bekommt Coins.
    for w in ("alice_ltc", "bob_ltc"):
        ltc.rpc("createwallet", w)
    ltc_bob = st.RPC(ltc.url("bob_ltc"), "ltc-bob")
    ltc_bob("generatetoaddress", 120, ltc_bob("getnewaddress"))

    env = {"ALLOW_ROOT": os.environ.get("ALLOW_ROOT", ""),
           "DAEMON_URL": f"http://t:t@127.0.0.1:{PEP_RPC}/",
           "DB_DIRECTORY": os.path.join(workdir, "electrumx"),
           "SERVICES": f"tcp://127.0.0.1:{EX_PORT}",
           "DAEMON_POLL_INTERVAL_BLOCKS": "500",
           "DAEMON_POLL_INTERVAL_MEMPOOL": "500"}
    os.makedirs(env["DB_DIRECTORY"], exist_ok=True)
    Proc.start("electrumx", [sys.executable, "-I", os.path.join(HERE, "electrumx_pep.py")],
               os.path.join(workdir, "electrumx.log"), env=env)
    wait_port(EX_PORT, "ElectrumX")
    wait_electrum(pep)

    board_db = os.path.join(workdir, "corkboard.sqlite")
    Proc.start("corkboard", [args.corkboard, "--listen", f"127.0.0.1:{BOARD_PORT}",
                             "--db", board_db], os.path.join(workdir, "corkboard.log"))
    wait_port(BOARD_PORT, "Corkboard")
    return pep, ltc, chain


def parties(args, workdir, pep_ltc, tag):
    pep, ltc = pep_ltc
    board = f"http://127.0.0.1:{BOARD_PORT}"
    alice = Pactd(f"alice-{tag}", workdir, args.pactd, args.pact_cli,
                  [("pep", f"tcp://127.0.0.1:{EX_PORT}"), ("ltc", ltc.url("alice_ltc"))], board)
    bob = Pactd(f"bob-{tag}", workdir, args.pactd, args.pact_cli,
                [("pep", f"tcp://127.0.0.1:{EX_PORT}"), ("ltc", ltc.url("bob_ltc"))], board)
    return alice, bob


def fund_alice_pep(alice, chain, pep):
    addr = alice.rpc("getnewaddress", "pep")["address"]
    check("Alices PEP-Adresse ist klassisch (P2PKH, regtest m/n)", addr[0] in "mn", addr)
    spk = chain.rpc("validateaddress", addr)["scriptPubKey"]
    chain.fund(bytes.fromhex(spk), 500 * 10**8)
    chain.mine(1)
    wait_electrum(pep)
    bal = wait_until(lambda: alice.rpc("getbalance", "pep")["balance_sat"] or None,
                     "Alices PEP-Guthaben über Electrum", timeout=90)
    check("Alices Wallet sieht 500 PEP über ElectrumX", bal == 500 * 10**8, str(bal))
    return bal


def swaps(p):
    return p.rpc("listswaps")


def drive(alice, bob, pep, ltc, chain, done, rounds=40, mine=True):
    ltc_bob = st.RPC(ltc.url("bob_ltc"), "ltc-bob")
    for r in range(rounds):
        for p in (alice, bob):
            p.tick()
        if done():
            return r + 1
        if mine and swaps(alice) and swaps(bob):
            chain.mine(1)
            ltc_bob("generatetoaddress", 1, ltc_bob("getnewaddress"))
            wait_electrum(pep)
    return None


def scenario_swap(args, workdir, pep, ltc, chain):
    print("\n== Szenario 1: kompletter Swap PEP -> LTC über das Programm", flush=True)
    alice, bob = parties(args, workdir, (pep, ltc), "s1")
    bal0 = fund_alice_pep(alice, chain, pep)
    ltc_alice = st.RPC(ltc.url("alice_ltc"), "ltc-alice")
    ltc_alice_before = ltc_alice("getbalance")

    est = alice.rpc("estimateswapfees", "pep", "ltc")
    fund_vb = est["give"]["legs"][0]["vbytes"]
    check("Gebührenvorschau rechnet PEP mit P2SH-/Legacy-Größen und >= 1000 sat/vB",
          fund_vb == 226 and est["give"]["fee_rate_sat_per_vb"] >= 1000, json.dumps(est["give"]))

    offer = alice.rpc("boardpostoffer", f"pep:{GIVE_PEP}", f"ltc:{GET_LTC}",
                      4 * 3600, 2 * 3600, "pact-htlc-v1")["offer_id"]
    check("Alice veröffentlicht Angebot 100 PEP gegen 0,5 LTC", bool(offer), offer)
    bob.rpc("boardtake", offer)

    def both_completed():
        a, b = swaps(alice), swaps(bob)
        return a and b and a[0]["state"] == "completed" and b[0]["state"] == "completed"

    n = drive(alice, bob, pep, ltc, chain, both_completed)
    check("Beide Seiten melden 'completed'", n is not None, f"nach {n} Runden")
    rec = alice.rpc("getswap", swaps(alice)[0]["swap_id"])

    # PEP-HTLC war P2SH: Funding-Ausgabe prüfen
    txid, vout = rec.get("htlc_a_txid"), rec.get("htlc_a_vout")
    if txid is not None:
        out = pep.rpc("getrawtransaction", txid, True)["vout"][vout]
        check("PEP-Schließfach war klassisches P2SH", out["scriptPubKey"]["type"] == "scripthash",
              out["scriptPubKey"]["type"])
    wait_electrum(pep)
    bal1 = wait_until(lambda: alice.rpc("getbalance", "pep")["balance_sat"] < bal0 or None,
                      "Alices Guthaben aktualisiert", timeout=60) and \
        alice.rpc("getbalance", "pep")["balance_sat"]
    spent = bal0 - bal1
    check("Alices PEP-Wallet um ~100 PEP gesunken (Betrag + Gebühr)",
          GIVE_PEP_SAT <= spent < GIVE_PEP_SAT + 2_000_000, f"{spent} sat")
    got = ltc_alice("getbalance") - ltc_alice_before
    check("Alice hat ~0,5 LTC erhalten", 0.49 < got <= 0.5, f"{got} LTC")
    bob_pep = wait_until(lambda: bob.rpc("getbalance", "pep")["balance_sat"] or None,
                         "Bobs PEP über Electrum", timeout=90)
    check("Bob hat ~100 PEP in seiner Wallet (über ElectrumX)",
          GIVE_PEP_SAT - 2_000_000 < bob_pep <= GIVE_PEP_SAT, f"{bob_pep} sat")
    bob_addr = bob.rpc("getnewaddress", "pep")["address"]
    check("Bobs PEP-Adresse ist ebenfalls klassisch", bob_addr[0] in "mn", bob_addr)


def scenario_refund(args, workdir, pep, ltc, chain):
    print("\n== Szenario 2: Gegenseite zahlt nicht -> automatische Rückerstattung", flush=True)
    alice, bob = parties(args, workdir, (pep, ltc), "s2")
    bal0 = fund_alice_pep(alice, chain, pep)
    offer = alice.rpc("boardpostoffer", f"pep:{GIVE_PEP}", f"ltc:{GET_LTC}",
                      4 * 3600, 2 * 3600, "pact-htlc-v1")["offer_id"]
    bob.rpc("boardtake", offer)
    # Bob zahlt nicht: sein LTC-Wallet wird geleert, bevor er einzahlen könnte.
    ltc_bob = st.RPC(ltc.url("bob_ltc"), "ltc-bob")
    ltc_alice = st.RPC(ltc.url("alice_ltc"), "ltc-alice")
    ltc_bob("sendtoaddress", ltc_alice("getnewaddress"), ltc_bob("getbalance"), "", "", True)
    ltc_bob("generatetoaddress", 1, ltc_alice("getnewaddress"))

    def alice_funded():
        a = swaps(alice)
        return a and a[0].get("htlc_a_txid")

    n = drive(alice, bob, pep, ltc, chain, alice_funded, rounds=25)
    check("Alices PEP liegen im Schließfach", n is not None)
    sid = swaps(alice)[0]["swap_id"]
    # Zeit über T1 (4 h) vorspulen, auf beiden Ketten
    target = max(pep.rpc("getblockchaininfo")["mediantime"],
                 ltc.rpc("getblockchaininfo")["mediantime"]) + 5 * 3600
    for n_ in (pep, ltc):
        n_.rpc("setmocktime", target)
    chain.mine(15)
    ltc_alice("generatetoaddress", 15, ltc_alice("getnewaddress"))
    wait_electrum(pep)

    def refunded():
        a = swaps(alice)
        return a and a[0]["state"] == "refunded"

    n = drive(alice, bob, pep, ltc, chain, refunded, rounds=25)
    check("Alices Programm hat die PEP nach Fristende automatisch zurückgeholt",
          n is not None, alice.rpc("getswap", sid)["state"])
    chain.mine(2)
    wait_electrum(pep)
    bal1 = wait_until(lambda: (b := alice.rpc("getbalance", "pep")["balance_sat"]) > bal0 - 3_000_000
                      and b, "Guthaben nach Rückerstattung", timeout=90)
    check("Alices Guthaben ist (bis auf Gebühren) wieder da",
          bal0 - 3_000_000 < bal1 <= bal0, f"{bal0} -> {bal1}")


def main():
    ap = argparse.ArgumentParser()
    for a in ("pepecoind", "litecoind", "pactd", "pact-cli", "corkboard"):
        ap.add_argument(f"--{a}", required=True)
    ap.add_argument("--keep", action="store_true")
    args = ap.parse_args()
    workdir = tempfile.mkdtemp(prefix="pep-e2e-")
    print(f"Arbeitsordner: {workdir}", flush=True)
    ok = False
    try:
        pep, ltc, chain = setup(args, workdir)
        scenario_swap(args, workdir, pep, ltc, chain)
        scenario_refund(args, workdir, pep, ltc, chain)
        ok = all(r[1] for r in RESULTS)
    except Exception as e:  # noqa: BLE001
        import traceback
        traceback.print_exc()
        check(f"Abbruch: {e}", False)
    finally:
        Proc.stop_all()
        bad = [r for r in RESULTS if not r[1]]
        print(f"\nErgebnis: {len(RESULTS) - len(bad)} von {len(RESULTS)} Prüfungen bestanden",
              flush=True)
        if ok and not args.keep:
            shutil.rmtree(workdir, ignore_errors=True)
        else:
            print(f"Arbeitsordner behalten: {workdir}")
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
