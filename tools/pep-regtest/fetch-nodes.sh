#!/usr/bin/env bash
# Besorgt die Node-Programme für den PEP-regtest-Test (Linux x86_64, CI):
#   bin/pepecoind  aus dem Quellcode gebaut (feste Commit-Version)
#   bin/litecoind  offizielles Release, per SHA-256 geprüft
# pep.yml cached bin/ mit dem Hash dieser Datei als Schlüssel. Wer eine
# Version ändert, ändert damit den Schlüssel und löst einen Neubau aus.
#
# Build-Abhängigkeiten (installiert pep.yml): build-essential libtool
# autotools-dev automake pkg-config bsdmainutils libssl-dev libevent-dev
# libboost-{system,filesystem,chrono,program-options,thread}-dev libdb++-dev
set -euo pipefail

# ---- feste Versionen -------------------------------------------------------
PEPECOIN_REPO=https://github.com/pepecoinppc/pepecoin
PEPECOIN_REV=4fb5a0cd930c0df82c88292e973a7b7cfa06c4e8   # v1.1.0 (master, 16.12.2024)
LITECOIN_VER=0.21.5.8
LITECOIN_SHA256=43200c9f9d65ebc126ea5833ca9429e144c4b3273da6bb9f4e89fd7450ab1be9
# ---------------------------------------------------------------------------

HERE=$(cd "$(dirname "$0")" && pwd)
BIN="$HERE/bin"
WORK=$(mktemp -d)
mkdir -p "$BIN"

if [[ ! -x "$BIN/pepecoind" ]]; then
    echo "== Pepecoin Core $PEPECOIN_REV (Quellcode)"
    git init -q "$WORK/pepecoin"
    git -C "$WORK/pepecoin" fetch -q --depth 1 "$PEPECOIN_REPO" "$PEPECOIN_REV"
    git -C "$WORK/pepecoin" checkout -q FETCH_HEAD
    (
        cd "$WORK/pepecoin"
        ./autogen.sh
        ./configure --disable-wallet --without-gui --disable-tests --disable-bench \
            --without-miniupnpc CXXFLAGS="-O1 -std=c++14 -Wno-deprecated-declarations"
        make -j"$(nproc)" -C src pepecoind
    )
    install -m 755 "$WORK/pepecoin/src/pepecoind" "$BIN/pepecoind"
fi

if [[ ! -x "$BIN/litecoind" ]]; then
    echo "== Litecoin Core $LITECOIN_VER (offizielles Release)"
    curl -fsSL -o "$WORK/litecoin.tar.gz" \
        "https://github.com/litecoin-project/litecoin/releases/download/v$LITECOIN_VER/litecoin-$LITECOIN_VER-x86_64-linux-gnu.tar.gz"
    echo "$LITECOIN_SHA256  $WORK/litecoin.tar.gz" | sha256sum -c -
    tar -xzf "$WORK/litecoin.tar.gz" -C "$WORK" "litecoin-$LITECOIN_VER/bin/litecoind"
    install -m 755 "$WORK/litecoin-$LITECOIN_VER/bin/litecoind" "$BIN/litecoind"
fi

rm -rf "$WORK"
ls -l "$BIN"
