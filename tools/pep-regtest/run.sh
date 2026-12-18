#!/bin/sh
# Startet zwei frische regtest-Ketten (Pepecoin + Litecoin) und führt den
# Swap-Test aus. Erwartet die Node-Programme hier:
#   PEPECOIND  (Standard: tools/pep-regtest/bin/pepecoind)
#   LITECOIND  (Standard: tools/pep-regtest/bin/litecoind)
# Die Datenordner liegen in DATADIR (Standard: /tmp/pep-regtest) und werden
# bei jedem Lauf neu angelegt.
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
PEPECOIND=${PEPECOIND:-$HERE/bin/pepecoind}
LITECOIND=${LITECOIND:-$HERE/bin/litecoind}
D=${DATADIR:-/tmp/pep-regtest}

stop_nodes() {
    for f in "$D/pepdata/regtest/pepecoind.pid" "$D/ltcdata/regtest/litecoind.pid"; do
        [ -f "$f" ] && kill "$(cat "$f")" 2>/dev/null || true
    done
    sleep 3
}
stop_nodes
rm -rf "$D/pepdata" "$D/ltcdata"
mkdir -p "$D/pepdata" "$D/ltcdata"
trap stop_nodes EXIT

"$PEPECOIND" -regtest -daemon -datadir="$D/pepdata" -txindex=1 -rpcuser=t -rpcpassword=t \
    -rpcport=18601 -port=18602 -listen=0
# MWEB ausschalten: sonst scheitert generatetoaddress ohne Wallet.
"$LITECOIND" -regtest -daemon -datadir="$D/ltcdata" -txindex=1 -rpcuser=t -rpcpassword=t \
    -rpcport=18701 -port=18702 -listen=0 -vbparams=mweb:4000000000:4000000001
sleep 8

python3 -I "$HERE/swap_test.py" http://t:t@127.0.0.1:18601 http://t:t@127.0.0.1:18701

# Paket 2: echte libswap-Transaktionen (Rust) gegen die Nodes, wenn das
# Hilfsprogramm gebaut ist (cargo build -p libswap --example htlc-spend).
HTLC_SPEND=${HTLC_SPEND:-$HERE/../../pact/target/debug/examples/htlc-spend}
if [ -x "$HTLC_SPEND" ]; then
    python3 -I "$HERE/rust_htlc_check.py" "$HTLC_SPEND" \
        http://t:t@127.0.0.1:18601 http://t:t@127.0.0.1:18701
else
    echo "Hinweis: $HTLC_SPEND fehlt - Rust-Prüfung übersprungen" >&2
    [ -z "${REQUIRE_RUST_CHECK:-}" ] || exit 1
fi
