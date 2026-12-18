#!/usr/bin/env python3
"""
ElectrumX für Pepecoin regtest (pep-dex Test-Hilfe).

ElectrumX bringt keine Pepecoin-Klasse mit. Pepecoin ist ein Dogecoin-Fork
ohne SegWit; hier wird eine minimale Coin-Klasse nach dem Muster von
ElectrumX' `Dogecoin` (AuxPowMixin: 80-Byte-Blockköpfe nach außen) definiert
und danach der normale ElectrumX-Server gestartet. Konfiguration wie bei
ElectrumX über Umgebungsvariablen (DAEMON_URL, DB_DIRECTORY, SERVICES ...);
die Coin-Klasse wird direkt übergeben.

Werte aus Pepecoin Core 1.1.0 chainparams.cpp (regtest).
"""
import os
import sys

from electrumx.lib import tx as lib_tx
from electrumx.lib.coins import AuxPowMixin, Coin


class PepecoinRegtest(AuxPowMixin, Coin):
    NAME = "Pepecoin"
    SHORTNAME = "PEPR"
    NET = "regtest"
    P2PKH_VERBYTE = bytes.fromhex("6f")
    P2SH_VERBYTES = (bytes.fromhex("c4"),)
    WIF_BYTE = bytes.fromhex("ef")
    GENESIS_HASH = ("770975b0f98319520694563de107ff94"
                    "fd501c0d1c16f3a405868faf36b51c28")
    DESERIALIZER = lib_tx.DeserializerAuxPow
    TX_COUNT = 1
    TX_COUNT_HEIGHT = 1
    TX_PER_BLOCK = 1
    RPC_PORT = 18601
    PEERS = []
    REORG_LIMIT = 100


def main():
    import asyncio
    import logging

    os.environ.setdefault("PEER_DISCOVERY", "off")
    os.environ.setdefault("PEER_ANNOUNCE", "")
    os.environ.setdefault("DB_ENGINE", "leveldb")
    from electrumx import Controller, Env
    from electrumx.lib.util import CompactFormatter, make_logger

    handler = logging.StreamHandler(sys.stdout)
    handler.setFormatter(CompactFormatter("%(levelname)s:%(name)s:%(message)s"))
    logger = make_logger("electrumx", handler=handler, level="INFO")
    # The coin class is handed over directly (no COIN/NET lookup).
    env = Env(coin=PepecoinRegtest)
    logger.setLevel(env.log_level)
    asyncio.run(Controller(env).run())
    return 0


if __name__ == "__main__":
    sys.exit(main())
