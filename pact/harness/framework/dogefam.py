"""Dogecoin-family regtest stack: node + ElectrumX (harness helper).

Dogecoin Core and Pepecoin Core are Bitcoin Core 0.14 forks: one wallet per
node, no `createwallet`, no `/wallet/<name>` RPC routes — and none of the
RPCs pactd's node-wallet backend relies on. pactd therefore reaches these
chains through the nodeless (Electrum) wallet only, and the harness runs a
real ElectrumX against the regtest node (see electrumx_regtest.py).

The node's own wallet is just the miner and faucet.

Binaries (official releases, checksums in ci/fetch-binaries.sh):
    Dogecoin node   DOGECOIND   bin/dogecoind
    Pepecoin node   PEPECOIND   bin/pepecoind
ElectrumX runs under PACT_ELECTRUMX_PYTHON (default: this interpreter) and
needs `pip install e-x`.
"""

import json
import os
import shutil
import socket
import subprocess
import sys
import time

from framework.binaries import EXE, _find
from framework.node import Node

HERE = os.path.dirname(os.path.abspath(__file__))

# (node RPC port, ElectrumX port, regtest genesis) per coin. Ports sit next
# to the harness's other regtest ports and away from every mainnet default.
CHAINS = {
    "pep": {
        "rpc_port": 19653,
        "electrum_port": 19770,
        "genesis": "770975b0f98319520694563de107ff94fd501c0d1c16f3a405868faf36b51c28",
        "env": "PEPECOIND",
        "binary": "pepecoind",
    },
    "doge": {
        "rpc_port": 19663,
        "electrum_port": 19780,
        "genesis": "3d2160a3b5dc4a9d62e7e66a295f70313ac808440ef7400d6c0772171ce973a5",
        "env": "DOGECOIND",
        "binary": "dogecoind",
    },
}

# CHECKLOCKTIMEVERIFY (BIP65) only activates at this regtest height on both
# chains (CRegTestParams: BIP65Height = 1351). Below it an HTLC refund is
# spendable at once, so every scenario starts well above.
BIP65_REGTEST_HEIGHT = 1351
START_HEIGHT = 1500


def find_node(coin):
    c = CHAINS[coin]
    return _find(
        c["env"], [c["binary"]], [shutil.which(c["binary"])],
        f"{c['binary']} not found. Copy the official release daemon to "
        f"harness/bin/{c['binary']}{EXE} or set {c['env']}.")


def electrumx_python():
    """The interpreter that has ElectrumX installed, or None."""
    python = os.environ.get("PACT_ELECTRUMX_PYTHON") or sys.executable
    probe = subprocess.run([python, "-c", "import electrumx"],
                           capture_output=True, text=True)
    return python if probe.returncode == 0 else None


class LegacyNode(Node):
    """A Core-0.14-era regtest node: single wallet, mocktime re-applied on
    every (re)start, no persisted mempool (so a restart empties it)."""

    def __init__(self, coin, workdir):
        c = CHAINS[coin]
        super().__init__(coin, find_node(coin), os.path.join(workdir, coin),
                         c["rpc_port"], c["genesis"])
        self.coin = coin
        self.mocktime = None
        self._miner_addr = None

    def start(self, runtime_args=None):
        os.makedirs(self.datadir, exist_ok=True)
        args = [
            self.binary, "-regtest", f"-datadir={self.datadir}",
            "-listen=0", "-server=1", "-txindex=1", "-persistmempool=0",
            f"-rpcport={self.rpc_port}",
            f"-rpcuser={self.rpc_user}", f"-rpcpassword={self.rpc_pass}",
        ]
        if self.mocktime is not None:
            args.append(f"-mocktime={self.mocktime}")
        args += runtime_args or []
        self._errf = open(os.path.join(self.datadir, "stderr.log"), "a", encoding="utf-8")
        self.proc = subprocess.Popen(args, stdout=subprocess.DEVNULL, stderr=self._errf)
        self._wait_for_rpc()
        genesis = self.rpc("getblockhash", 0)
        if genesis != self.expected_genesis:
            raise RuntimeError(
                f"{self.name}: wrong chain! genesis {genesis}, expected "
                f"{self.expected_genesis}")

    def rpc(self, method, *params, wallet=None):
        # Single-wallet node: there is no /wallet/<name> route.
        return super().rpc(method, *params)

    def rpc_url(self, wallet=None):
        return super().rpc_url()

    def set_mocktime(self, unix_time):
        self.mocktime = int(unix_time)
        super().set_mocktime(unix_time)

    def miner_address(self):
        if self._miner_addr is None:
            self._miner_addr = self.rpc("getnewaddress")
        return self._miner_addr

    def generate(self, nblocks, wallet=None):
        return self.rpc("generatetoaddress", nblocks, self.miner_address())

    def mine_to(self, height):
        while self.rpc("getblockcount") < height:
            self.generate(min(500, height - self.rpc("getblockcount")))

    def tip_time(self):
        return self.rpc("getblock", self.rpc("getbestblockhash"))["time"]

    def mine_block_with(self, raw_txs):
        """Mine ONE block holding exactly `raw_txs` (hex), bypassing the
        mempool and its relay policy — what a miner can do and a relaying
        node cannot. Used to confirm transactions policy would not relay
        (e.g. a signature-malleated twin). Returns the block hash."""
        import hashlib

        def dsha(data):
            return hashlib.sha256(hashlib.sha256(data).digest()).digest()

        # No getblocktemplate: these nodes refuse it without peers. Regtest
        # never retargets, so the tip's own version and bits carry over; the
        # coinbase claims nothing (any amount up to the subsidy is valid).
        tip = self.rpc("getblock", self.rpc("getbestblockhash"))
        tpl = {
            "height": tip["height"] + 1,
            "version": tip["version"],
            "previousblockhash": tip["hash"],
            "bits": tip["bits"],
            "coinbasevalue": 0,
            "curtime": max(self.mocktime or 0, tip["mediantime"] + 1),
        }
        height = tpl["height"]
        height_push = height.to_bytes((height.bit_length() + 8) // 8, "little")
        script_sig = bytes([len(height_push)]) + height_push + b"\x01\x00"
        coinbase = (
            (1).to_bytes(4, "little") + b"\x01" + b"\x00" * 32 + b"\xff" * 4
            + bytes([len(script_sig)]) + script_sig + b"\xff" * 4
            + b"\x01" + tpl["coinbasevalue"].to_bytes(8, "little") + b"\x01\x51"
            + b"\x00" * 4)
        txs = [coinbase] + [bytes.fromhex(raw) for raw in raw_txs]
        layer = [dsha(tx) for tx in txs]
        while len(layer) > 1:
            if len(layer) % 2:
                layer.append(layer[-1])
            layer = [dsha(layer[i] + layer[i + 1]) for i in range(0, len(layer), 2)]
        bits = bytes.fromhex(tpl["bits"])
        target = int.from_bytes(bits[1:], "big") << (8 * (bits[0] - 3))
        head = (tpl["version"].to_bytes(4, "little")
                + bytes.fromhex(tpl["previousblockhash"])[::-1] + layer[0]
                + tpl["curtime"].to_bytes(4, "little") + bits[::-1])
        for nonce in range(1 << 32):
            header = head + nonce.to_bytes(4, "little")
            # Scrypt proof of work (N=1024, r=1, p=1), as on Litecoin.
            pow_hash = hashlib.scrypt(header, salt=header, n=1024, r=1, p=1, dklen=32)
            if int.from_bytes(pow_hash, "little") <= target:
                break
        block = header + _varint(len(txs)) + b"".join(txs)
        result = self.rpc("submitblock", block.hex())
        if result is not None:
            raise RuntimeError(f"{self.name}: submitblock rejected the block: {result}")
        return dsha(header)[::-1].hex()

    def restart_with_empty_mempool(self):
        """Stop and start again: with -persistmempool=0 the mempool is gone,
        the chain and the wallet stay."""
        self.stop()
        saved = os.path.join(self.datadir, "regtest", "mempool.dat")
        if os.path.exists(saved):
            os.remove(saved)
        self.start()


class ElectrumXServer:
    """ElectrumX over a LegacyNode (in-memory index, see electrumx_regtest.py)."""

    def __init__(self, workdir, node):
        self.node = node
        self.coin = node.coin
        self.port = CHAINS[self.coin]["electrum_port"]
        self.dir = os.path.join(workdir, f"electrumx-{self.coin}")
        self.proc = None
        self.logf = None

    @property
    def url(self):
        return f"tcp://127.0.0.1:{self.port}"

    def start(self):
        python = electrumx_python()
        if python is None:
            raise FileNotFoundError(
                "ElectrumX is not installed: `pip install e-x`, or point "
                "PACT_ELECTRUMX_PYTHON at an interpreter that has it.")
        os.makedirs(self.dir, exist_ok=True)
        env = dict(os.environ)
        env.update({
            "DAEMON_URL": f"http://{self.node.rpc_user}:{self.node.rpc_pass}"
                          f"@127.0.0.1:{self.node.rpc_port}/",
            "DB_DIRECTORY": self.dir,
            "SERVICES": f"tcp://127.0.0.1:{self.port}",
            "DAEMON_POLL_INTERVAL_BLOCKS": "300",
            "DAEMON_POLL_INTERVAL_MEMPOOL": "300",
            "COST_SOFT_LIMIT": "0",
            "COST_HARD_LIMIT": "0",
            "ALLOW_ROOT": "1",
        })
        self.logf = open(os.path.join(self.dir, "electrumx.log"), "w", encoding="utf-8")
        self.proc = subprocess.Popen(
            [python, os.path.join(HERE, "electrumx_regtest.py"), self.coin],
            stdout=self.logf, stderr=subprocess.STDOUT, env=env)

    def raw_call(self, method, params, timeout=5):
        """One Electrum call on a fresh connection (after the version
        handshake ElectrumX expects first)."""
        def recv_line(sock, buf):
            while b"\n" not in buf:
                chunk = sock.recv(65536)
                if not chunk:
                    raise OSError("ElectrumX closed the connection")
                buf += chunk
            line, _, rest = buf.partition(b"\n")
            return json.loads(line.decode()), rest

        with socket.create_connection(("127.0.0.1", self.port), timeout=timeout) as s:
            s.settimeout(timeout)
            calls = [("server.version", ["pact-harness", "1.4"]), (method, params)]
            for call_id, (name, args) in enumerate(calls):
                req = {"id": call_id, "jsonrpc": "2.0", "method": name, "params": args}
                s.sendall((json.dumps(req) + "\n").encode())
            buf = b""
            while True:
                resp, buf = recv_line(s, buf)
                if resp.get("id") == 1:
                    break
        if resp.get("error"):
            raise RuntimeError(f"electrum {method}: {resp['error']}")
        return resp["result"]

    def wait_synced(self, want_height=None, timeout=120):
        """Block until ElectrumX serves the node's tip (or `want_height`)."""
        deadline = time.time() + timeout
        last = None
        while time.time() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError(
                    f"ElectrumX exited early: {self.proc.returncode} "
                    f"(see {self.dir}/electrumx.log)")
            want = want_height
            try:
                if want is None:
                    want = self.node.rpc("getblockcount")
                last = self.raw_call("blockchain.headers.subscribe", []).get("height")
                if last is not None and last >= want:
                    return last
            except (OSError, RuntimeError, ValueError, KeyError):
                pass
            time.sleep(0.2)
        raise TimeoutError(
            f"ElectrumX did not reach height {want_height} (last seen: {last}; "
            f"see {self.dir}/electrumx.log)")

    def stop(self):
        if self.proc:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=15)
            except subprocess.TimeoutExpired:
                self.proc.kill()
            self.proc = None
        if self.logf:
            self.logf.close()
            self.logf = None


def user_packs_dir(workdir, coins):
    """A --coins-dir holding the repo's packs for `coins` (they are not
    shipped yet, so pactd loads them as user packs)."""
    from framework.binaries import REPO_DIR
    root = os.path.join(workdir, "dogefam-coins")
    for coin in coins:
        dst = os.path.join(root, coin)
        if not os.path.exists(dst):
            shutil.copytree(os.path.join(REPO_DIR, "coins", coin), dst)
    return root


# --- legacy transaction malleation -------------------------------------------
# A pre-SegWit transaction's id covers its signatures, and anyone can turn a
# valid ECDSA signature (r, s) into the equally valid (r, n - s). The result
# spends the same coins to the same outputs under a DIFFERENT txid.

_SECP256K1_N = 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEBAAEDCE6AF48A03BBFD25E8CD0364141


def _read_varint(raw, pos):
    first = raw[pos]
    if first < 0xfd:
        return first, pos + 1
    size = {0xfd: 2, 0xfe: 4, 0xff: 8}[first]
    return int.from_bytes(raw[pos + 1:pos + 1 + size], "little"), pos + 1 + size


def _varint(n):
    if n < 0xfd:
        return bytes([n])
    if n <= 0xffff:
        return b"\xfd" + n.to_bytes(2, "little")
    return b"\xfe" + n.to_bytes(4, "little")


def _der_int(value):
    raw = value.to_bytes(32, "big").lstrip(b"\x00") or b"\x00"
    if raw[0] & 0x80:
        raw = b"\x00" + raw
    return b"\x02" + bytes([len(raw)]) + raw


def _flip_s(push):
    """`push` = DER signature + sighash byte; return it with s -> n - s."""
    der, sighash = push[:-1], push[-1:]
    assert der[0] == 0x30 and der[2] == 0x02, "not a DER signature"
    r_len = der[3]
    r = int.from_bytes(der[4:4 + r_len], "big")
    assert der[4 + r_len] == 0x02
    s_len = der[5 + r_len]
    s = int.from_bytes(der[6 + r_len:6 + r_len + s_len], "big")
    body = _der_int(r) + _der_int(_SECP256K1_N - s)
    return b"\x30" + bytes([len(body)]) + body + sighash


def malleate_legacy_tx(raw_hex):
    """Flip the S value of the first signature in every input's scriptSig.
    Returns (malleated_hex, malleated_txid)."""
    import hashlib
    raw = bytes.fromhex(raw_hex)
    out = bytearray(raw[:4])
    pos = 4
    n_in, pos = _read_varint(raw, pos)
    out += _varint(n_in)
    for _ in range(n_in):
        out += raw[pos:pos + 36]
        pos += 36
        script_len, pos = _read_varint(raw, pos)
        script = raw[pos:pos + script_len]
        pos += script_len
        sig_len = script[0]
        assert 0 < sig_len <= 75, "scriptSig does not start with a direct push"
        flipped = _flip_s(script[1:1 + sig_len])
        new_script = bytes([len(flipped)]) + flipped + script[1 + sig_len:]
        out += _varint(len(new_script)) + new_script
        out += raw[pos:pos + 4]
        pos += 4
    out += raw[pos:]
    txid = hashlib.sha256(hashlib.sha256(bytes(out)).digest()).digest()[::-1].hex()
    return bytes(out).hex(), txid
