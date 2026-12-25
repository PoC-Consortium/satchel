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


# A PUBLIC test network instead of the local node (PACT_TRON_LIVE=1): the real
# fee model (energy, bandwidth), real block times and real finality. There is
# no admin API there — no instant blocks, no balance setting — so:
#   * the contracts are ones already deployed. Default: a test token this
#     harness can mint, and a swap contract pinned to it. The engine's
#     testnet catalog names the other pair - Nile's copy of the real USDT
#     and a swap contract pinned to that; see PACT_TRON_REAL_TOKEN below,
#   * TRX comes from ONE funded key (PACT_TRON_KEY_FILE, a JSON file with
#     "privateKey"; default the spike's gitignored .nile-key.json), paid out
#     only as far as an account is short,
#   * mine() just waits for the network's next block.
LIVE = os.environ.get("PACT_TRON_LIVE", "") not in ("", "0")
LIVE_URL = "https://nile.trongrid.io"
# What the daemons are given on the live network: the catalog's default list,
# three keyless endpoints of different operators. (The harness's own calls
# keep to the one above.)
LIVE_ENDPOINTS = [LIVE_URL, "https://api.nileex.io", "https://nile.tronstack.io"]
LIVE_CHAIN_ID = os.environ.get("PACT_TRON_CHAIN_ID", "0xcd8690dc")
LIVE_USDT = os.environ.get("PACT_TRON_USDT", "TSjf71MhKNBHCTR3gWSkR1SDbkLpvuoVhE")
LIVE_HTLC = os.environ.get("PACT_TRON_HTLC", "TKE6ajXpRfmqK6GsfmdcfMTr6Ys3qDdtHK")
# PACT_TRON_REAL_TOKEN=1: PACT_TRON_USDT names a token this harness cannot
# mint (the network's copy of the real USDT, with PACT_TRON_HTLC a contract
# pinned to it). The party that sells must already hold it - a faucet's job.
LIVE_REAL_TOKEN = os.environ.get("PACT_TRON_REAL_TOKEN", "") not in ("", "0")
LIVE_BLOCK_SECS = 3


class TronNode:
    def __init__(self, workdir, url=None):
        self.workdir = workdir
        self.live = LIVE
        self.real_token = LIVE and LIVE_REAL_TOKEN
        self.url = (url or os.environ.get("PACT_TRON_URL")
                    or (LIVE_URL if LIVE else DEFAULT_URL)).rstrip("/")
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
        if self._key is None and self.live:
            path = os.environ.get("PACT_TRON_KEY_FILE") or os.path.join(
                HELPER_DIR, ".nile-key.json")
            with open(path, encoding="utf-8") as fh:
                self._key = json.load(fh)["privateKey"]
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
        if self.live:
            short = int(trx * 1_000_000) - self.trx_sun(address)
            if short > 0:
                self._helper("sendtrx", address, short)
            return
        self._admin("tre_setAccountBalance", address, int(trx * 1_000_000))
        self.mine()

    def trx_sun(self, address):
        """An account's TRX balance in sun (0 for an account not yet on chain)."""
        return self._post("/wallet/getaccount",
                          {"address": address, "visible": True}).get("balance", 0)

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
        if self.live:
            self.usdt, self.htlc = LIVE_USDT, LIVE_HTLC
            self._write_deployments(LIVE_CHAIN_ID, skew=120)
            print(f"[tron] LIVE network at {self.url}; USDT {self.usdt}, HTLC {self.htlc}; "
                  f"funder holds {self.trx_sun(self._helper('address')['address']) / 1e6:.1f} TRX")
            return self
        # The deployer pays for two contract creations per scenario; on a
        # long-lived node its genesis balance would not last. Top it up.
        deployer = self._helper("address")["address"]
        self.set_trx(deployer, DEPLOYER_TRX)
        deployed = self._helper("deploy")
        self.usdt, self.htlc = deployed["usdt"], deployed["htlc"]
        self._write_deployments("tre-private", skew=0)
        print(f"[tron] node at {self.url}; USDT {self.usdt}, HTLC {self.htlc}")
        return self

    def _write_deployments(self, chain_id, skew):
        self.deployments_file = os.path.join(self.workdir, "tron-deployments.toml")
        with open(self.deployments_file, "w", encoding="utf-8") as fh:
            fh.write(
                f"[{COIN_ID}]\n"
                f'chain_id = "{chain_id}"\n'
                f'token_contract = "{self.usdt}"\n'
                f'htlc_contract = "{self.htlc}"\n'
                'finality_rule = "solid-block"\n'
                f"locktime_skew_secs = {skew}\n")

    # -- what a party's pactd needs ----------------------------------------

    def coin(self):
        """The `(coin_id, url)` entry for Pactd(extra_coins=[...])."""
        if self.live and not os.environ.get("PACT_TRON_URL"):
            return (COIN_ID, ",".join(LIVE_ENDPOINTS))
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
        """Produce blocks now (stamped with the wall clock). On a public
        network: wait for it to produce them."""
        if self.live:
            time.sleep(LIVE_BLOCK_SECS * blocks)
            return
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
        if usdt_units and not self.real_token:
            self._helper("mint", self.usdt, address, usdt_units)

    def foreign_lock(self, hashlock_hex, receiver, usdt_units, timelock):
        """Somebody else (the node's own test account) locks `usdt_units` under
        `hashlock_hex` for `receiver` — a lock that is NOT the one two parties
        agreed on, whatever its terms. Returns the lock transaction's id."""
        return self._helper("lock", self.usdt, self.htlc, hashlock_hex, receiver,
                            usdt_units, timelock)["txid"]
