#!/usr/bin/env python3
"""ElectrumX for a Dogecoin-family REGTEST chain (harness helper).

The nodeless (Electrum) wallet is the only way pactd reaches Dogecoin and
Pepecoin: their nodes are Bitcoin Core 0.14 forks whose RPC predates what the
node-wallet backend needs. electrs cannot index them, so the harness runs the
real ElectrumX server against the regtest node instead.

Two things ElectrumX does not bring along are defined here:

* the regtest coin classes (ElectrumX ships Dogecoin mainnet/testnet only and
  no Pepecoin at all);
* an in-memory storage engine, so the harness needs neither LevelDB nor
  RocksDB bindings (neither installs cleanly on Windows). A regtest index is
  a few hundred kilobytes and is rebuilt on every run anyway.

Run as:  python electrumx_regtest.py <pep|doge>
Configuration is ElectrumX's own environment (DAEMON_URL, SERVICES, ...).
This runs under the interpreter that has ElectrumX installed
(`pip install e-x`); see framework/dogefam.py.
"""
import bisect
import os
import sys

from electrumx.lib import tx as lib_tx
from electrumx.lib.coins import AuxPowMixin, Coin
from electrumx.server import storage as ex_storage
from electrumx.server.storage import Storage


class _RegtestBase(AuxPowMixin, Coin):
    NET = "regtest"
    P2PKH_VERBYTE = bytes.fromhex("6f")
    P2SH_VERBYTES = (bytes.fromhex("c4"),)
    WIF_BYTE = bytes.fromhex("ef")
    DESERIALIZER = lib_tx.DeserializerAuxPow
    TX_COUNT = 1
    TX_COUNT_HEIGHT = 1
    TX_PER_BLOCK = 1
    PEERS = []
    REORG_LIMIT = 100


class PepecoinRegtest(_RegtestBase):
    """Pepecoin Core 1.1.0 src/chainparams.cpp, CRegTestParams."""
    NAME = "Pepecoin"
    SHORTNAME = "PEPR"
    GENESIS_HASH = ("770975b0f98319520694563de107ff94"
                    "fd501c0d1c16f3a405868faf36b51c28")
    RPC_PORT = 18601


class DogecoinRegtest(_RegtestBase):
    """Dogecoin Core 1.14.9 src/chainparams.cpp, CRegTestParams."""
    NAME = "Dogecoin"
    SHORTNAME = "DOGR"
    GENESIS_HASH = ("3d2160a3b5dc4a9d62e7e66a295f7031"
                    "3ac808440ef7400d6c0772171ce973a5")
    RPC_PORT = 18801


COINS = {"pep": PepecoinRegtest, "doge": DogecoinRegtest}


class _Batch:
    def __init__(self, store):
        self.store = store
        self.ops = []

    def put(self, key, value):
        self.ops.append((bytes(key), bytes(value)))

    def delete(self, key):
        self.ops.append((bytes(key), None))

    def __enter__(self):
        return self

    def __exit__(self, exc_type, exc, tb):
        if exc_type is None:
            for key, value in self.ops:
                self.store.apply(key, value)
        return False


class _Store:
    """A sorted byte-key map: what ElectrumX needs from LevelDB."""

    def __init__(self):
        self.data = {}
        self.keys = []

    def apply(self, key, value):
        if value is None:
            if key in self.data:
                del self.data[key]
                del self.keys[bisect.bisect_left(self.keys, key)]
        else:
            if key not in self.data:
                bisect.insort(self.keys, key)
            self.data[key] = value


class _Iterator:
    """plyvel-compatible prefix iterator with seek()."""

    def __init__(self, store, prefix, reverse):
        self.store = store
        self.prefix = prefix
        self.reverse = reverse
        self.keys = [k for k in store.keys if k.startswith(prefix)]
        self.pos = len(self.keys) if reverse else 0

    def __iter__(self):
        return self

    def __next__(self):
        if self.reverse:
            if self.pos <= 0:
                raise StopIteration
            self.pos -= 1
            key = self.keys[self.pos]
        else:
            if self.pos >= len(self.keys):
                raise StopIteration
            key = self.keys[self.pos]
            self.pos += 1
        return key, self.store.data[key]

    def seek(self, key):
        # Forward: the next item is the first key >= `key`.
        # Reverse: the next item is the last key < `key`.
        self.pos = bisect.bisect_left(self.keys, key)


class MemoryDB(Storage):
    """In-process storage engine (DB_ENGINE=memorydb). ElectrumX closes and
    re-opens its databases by name when it switches from syncing to serving,
    so the stores live at module level."""

    _stores = {}

    def __init__(self, name, for_sync):
        self.is_new = name not in MemoryDB._stores
        self.for_sync = for_sync or self.is_new
        self.open(name, create=self.is_new)

    @classmethod
    def import_module(cls):
        pass

    def open(self, name, create):
        self.store = MemoryDB._stores.setdefault(name, _Store())

    def close(self):
        pass

    def get(self, key):
        return self.store.data.get(bytes(key))

    def put(self, key, value):
        self.store.apply(bytes(key), bytes(value))

    def write_batch(self):
        return _Batch(self.store)

    def iterator(self, prefix=b"", reverse=False):
        return _Iterator(self.store, bytes(prefix), reverse)


# ElectrumX finds its engines by scanning its own storage module.
ex_storage.MemoryDB = MemoryDB


def main():
    import asyncio
    import logging

    coin = COINS[sys.argv[1]]
    os.environ.setdefault("PEER_DISCOVERY", "off")
    os.environ.setdefault("PEER_ANNOUNCE", "")
    os.environ["DB_ENGINE"] = "memorydb"
    from electrumx import Controller, Env
    from electrumx.lib.util import CompactFormatter, make_logger

    handler = logging.StreamHandler(sys.stdout)
    handler.setFormatter(CompactFormatter("%(levelname)s:%(name)s:%(message)s"))
    logger = make_logger("electrumx", handler=handler, level="INFO")
    # The coin class is handed over directly (no COIN/NET lookup).
    env = Env(coin=coin)
    logger.setLevel(env.log_level)
    asyncio.run(Controller(env).run())
    return 0


if __name__ == "__main__":
    sys.exit(main())
