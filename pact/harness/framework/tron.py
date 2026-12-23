"""TronNode — a local TRON private chain for the account-leg scenarios
(tests/usdt_tron.py).

The node is `tronbox/tre` (TRON Runtime Environment): one java-tron process
with P2P off, a built-in witness and pre-funded accounts, in Docker:

    docker run -d --name tre -p 9090:9090 tronbox/tre:dev

Its lifecycle belongs to the caller (the CI job, or the developer): this class
ATTACHES to a running node at PACT_TRON_URL (default http://127.0.0.1:9090)
and never starts or stops a container. Each scenario deploys its own fresh
PactHtlc + mock USDT, so scenarios stay isolated on one shared node.

How this chain differs from a bitcoind regtest node — it shapes the scenarios:

* The clock is the WALL clock. There is no mocktime: `block.timestamp` is real
  time, so a timelock on this leg matures only by really waiting. Refund
  scenarios use timelocks seconds away, not hours.
* Blocks are made ON DEMAND: a transaction produces its block at once, an idle
  chain produces none — and `block.timestamp` stands still meanwhile. `mine()`
  moves the chain (and its clock) forward.
* Finality is immediate: the solid block follows the head.

Deploying and funding go through a small Node.js helper that owns the Solidity
build (spike/usdt-tron/scripts/regtest.mjs — run `npm ci` in spike/usdt-tron
once). The key it signs with is one of the node's own pre-funded test accounts.
"""

import json
import os
import shutil
import subprocess
import time
import urllib.error
import urllib.request

from framework import binaries

DEFAULT_URL = "http://127.0.0.1:9090"
DEPLOYER_TRX = 20_000
COIN_ID = "usdt-tron"
# The env var pactd reads the private chain's contract addresses from
# (pact-coins `REGTEST_ACCOUNT_DEPLOYMENTS_ENV`).
DEPLOYMENTS_ENV = "PACT_REGTEST_ACCOUNT_DEPLOYMENTS"
HELPER_DIR = os.path.join(binaries.REPO_DIR, "spike", "usdt-tron")
HELPER = os.path.join(HELPER_DIR, "scripts", "regtest.mjs")


class TronNode:
    def __init__(self, workdir, url=None):
        self.workdir = workdir
        self.url = (url or os.environ.get("PACT_TRON_URL") or DEFAULT_URL).rstrip("/")
        self.usdt = None
        self.htlc = None
        self.deployments_file = None
        self._key = None

    # -- plumbing -----------------------------------------------------------

    def _post(self, path, body=None, timeout=30):
        req = urllib.request.Request(
            self.url + path, data=json.dumps(body or {}).encode(), method="POST")
        req.add_header("Content-Type", "application/json")
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return json.loads(resp.read())

    def _helper(self, *args):
        node = shutil.which("node")
        if not node:
            raise RuntimeError("Node.js not found on PATH (needed to deploy the TRON contracts)")
        if not os.path.isdir(os.path.join(HELPER_DIR, "node_modules")):
            raise RuntimeError(f"run `npm ci` in {HELPER_DIR} first (the TRON deploy helper's deps)")
        result = subprocess.run(
            [node, HELPER, args[0], self.url, self._funded_key(), *map(str, args[1:])],
            cwd=HELPER_DIR, capture_output=True, text=True, timeout=300)
        if result.returncode != 0:
            raise RuntimeError(
                f"regtest.mjs {args[0]} failed:\n{result.stdout.strip()}\n{result.stderr.strip()}")
        return json.loads(result.stdout.strip().splitlines()[-1])

    def _funded_key(self):
        if self._key is None:
            with urllib.request.urlopen(self.url + "/admin/accounts-json", timeout=30) as resp:
                self._key = json.loads(resp.read())["privateKeys"][0]
        return self._key

    def _admin(self, method, *params):
        """One call to the node's test-admin JSON-RPC (POST /tre)."""
        reply = self._post("/tre", {"jsonrpc": "2.0", "id": 1, "method": method,
                                    "params": list(params)})
        if reply.get("error"):
            raise RuntimeError(f"{method}: {reply['error']}")
        return reply.get("result")

    def set_trx(self, address, trx):
        """Set an account's TRX balance outright (creating the account). The
        node's own faucet: nothing is transferred, so no pre-funded account can
        run dry however long the node lives."""
        self._admin("tre_setAccountBalance", address, int(trx * 1_000_000))
        self.mine()

    # -- lifecycle ----------------------------------------------------------

    def start(self):
        """Wait for the node's HTTP API, then deploy this scenario's contracts
        and write the deployments file the parties' pactd reads."""
        deadline = time.time() + 120
        while True:
            try:
                self.head()
                break
            except (urllib.error.URLError, OSError, ValueError, KeyError) as e:
                if time.time() > deadline:
                    raise RuntimeError(
                        f"no TRON node at {self.url} ({e}). Start one with "
                        "`docker run -d --name tre -p 9090:9090 tronbox/tre:dev` "
                        "or point PACT_TRON_URL at it.") from e
                time.sleep(2)
        # The deployer pays for two contract creations per scenario; on a
        # long-lived node its genesis balance would not last. Top it up.
        deployer = self._helper("address")["address"]
        self.set_trx(deployer, DEPLOYER_TRX)
        deployed = self._helper("deploy")
        self.usdt, self.htlc = deployed["usdt"], deployed["htlc"]
        self.deployments_file = os.path.join(self.workdir, "tron-deployments.toml")
        with open(self.deployments_file, "w", encoding="utf-8") as fh:
            fh.write(
                f"[{COIN_ID}]\n"
                'chain_id = "tre-private"\n'
                f'token_contract = "{self.usdt}"\n'
                f'htlc_contract = "{self.htlc}"\n'
                'finality_rule = "solid-block"\n'
                "locktime_skew_secs = 0\n")
        print(f"[tron] node at {self.url}; USDT {self.usdt}, HTLC {self.htlc}")
        return self

    # -- what a party's pactd needs ----------------------------------------

    def coin(self):
        """The `(coin_id, url)` entry for Pactd(extra_coins=[...])."""
        return (COIN_ID, self.url)

    def env(self):
        """The process env for Pactd(extra_env=...)."""
        return {DEPLOYMENTS_ENV: self.deployments_file}

    # -- chain control ------------------------------------------------------

    def head(self):
        """(height, block time in seconds) of the head block."""
        raw = self._post("/wallet/getnowblock")["block_header"]["raw_data"]
        return raw.get("number", 0), raw["timestamp"] // 1000

    def now(self):
        return self.head()[1]

    def mine(self, blocks=1):
        """Produce blocks now (stamped with the wall clock)."""
        self._admin("tre_mine", {"blocks": blocks})

    def wait_until_time(self, unix_time, slack=1):
        """Really wait until the chain's clock has passed `unix_time`, mining
        so `block.timestamp` follows the wall clock."""
        while True:
            self.mine()
            now = self.now()
            if now >= unix_time + slack:
                return now
            time.sleep(min(2, max(0.2, unix_time + slack - now)))

    def fund(self, address, usdt_units=0, trx=0):
        """Give `address` `trx` TRX (its balance is SET to that) and mint it
        `usdt_units` mock USDT (base units, 6 decimals)."""
        if trx:
            self.set_trx(address, trx)
        if usdt_units:
            self._helper("mint", self.usdt, address, usdt_units)

    def foreign_lock(self, hashlock_hex, receiver, usdt_units, timelock):
        """Somebody else (the node's own test account) locks `usdt_units` under
        `hashlock_hex` for `receiver` — a lock that is NOT the one two parties
        agreed on, whatever its terms. Returns the lock transaction's id."""
        return self._helper("lock", self.usdt, self.htlc, hashlock_hex, receiver,
                            usdt_units, timelock)["txid"]
