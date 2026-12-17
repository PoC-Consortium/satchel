#!/bin/sh
# Startet beide Testchains frisch und führt den Swap-Test aus.
set -e
D=${DATADIR:-/tmp/pep-regtest}; E=${NODES:?Ordner mit pepecoin/ und litecoin/ Quellcode}
$E/pepecoin/src/pepecoin-cli -regtest -datadir=$D/pepdata -rpcuser=t -rpcpassword=t -rpcport=18601 stop 2>/dev/null || true
$E/litecoin/src/litecoin-cli -regtest -datadir=$D/ltcdata -rpcuser=t -rpcpassword=t -rpcport=18701 stop 2>/dev/null || true
sleep 4; rm -rf $D/pepdata $D/ltcdata; mkdir -p $D/pepdata $D/ltcdata
$E/pepecoin/src/pepecoind -regtest -daemon -datadir=$D/pepdata -txindex=1 -rpcuser=t -rpcpassword=t -rpcport=18601 -port=18602 -listen=0
$E/litecoin/src/litecoind -regtest -daemon -datadir=$D/ltcdata -txindex=1 -rpcuser=t -rpcpassword=t -rpcport=18701 -port=18702 -listen=0 -vbparams=mweb:4000000000:4000000001
sleep 8
python3 -I "$(dirname "$0")/swap_test.py" http://t:t@127.0.0.1:18601 http://t:t@127.0.0.1:18701
