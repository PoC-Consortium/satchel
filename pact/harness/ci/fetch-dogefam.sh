#!/usr/bin/env bash
# Provision the Dogecoin-family nodes for the e2e suite (tests/dogefam.py),
# on Linux x86_64:
#
#   dogecoind   Dogecoin Core (official release download, sha256-pinned)
#   pepecoind   Pepecoin Core (official release download, sha256-pinned)
#
# Kept apart from fetch-binaries.sh on purpose: ci.yml caches each script's
# binaries under that script's own hash, so changing a pin here does not
# throw away the long source builds cached for the other one.
#
# The checksums are the ones each project publishes in its release's
# SHA256SUMS.asc.
#
# Windows devs: copy dogecoind.exe / pepecoind.exe from the same releases'
# win64 zips into pact/harness/bin (see pact/harness/README.md).
set -euo pipefail

# ---- pins ------------------------------------------------------------------
DOGECOIN_VER=1.14.9
DOGECOIN_SHA256=4f227117b411a7c98622c970986e27bcfc3f547a72bef65e7d9e82989175d4f8

PEPECOIN_VER=1.1.0
PEPECOIN_SHA256=9d7ef948e5726c9941cbc5307b4a0b725edc715bc10ed5515154485faecd710b
# ----------------------------------------------------------------------------

if [[ "$(uname -s)-$(uname -m)" != "Linux-x86_64" ]]; then
    echo "fetch-dogefam.sh only supports Linux x86_64 (CI)" >&2
    exit 1
fi

HARNESS_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN_DIR="${PACT_HARNESS_BIN:-$HARNESS_DIR/bin}"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
mkdir -p "$BIN_DIR"

fetch() { # url sha256 outfile
    curl -fsSL --retry 3 -o "$3" "$1"
    echo "$2  $3" | sha256sum -c -
}

have() { # bin/ name
    if [[ -x "$BIN_DIR/$1" ]]; then echo "== $1: already present, skipping"; return 0; fi
    return 1
}

have dogecoind || {
    echo "== Dogecoin Core $DOGECOIN_VER"
    fetch "https://github.com/dogecoin/dogecoin/releases/download/v$DOGECOIN_VER/dogecoin-$DOGECOIN_VER-x86_64-linux-gnu.tar.gz" \
          "$DOGECOIN_SHA256" "$WORK/dogecoin.tar.gz"
    tar -xzf "$WORK/dogecoin.tar.gz" -C "$WORK" "dogecoin-$DOGECOIN_VER/bin/dogecoind"
    install -m 755 "$WORK/dogecoin-$DOGECOIN_VER/bin/dogecoind" "$BIN_DIR/dogecoind"
}

have pepecoind || {
    echo "== Pepecoin Core $PEPECOIN_VER"
    fetch "https://github.com/pepecoinppc/pepecoin/releases/download/v$PEPECOIN_VER/pepecoin-$PEPECOIN_VER-x86_64-linux-gnu.tar.gz" \
          "$PEPECOIN_SHA256" "$WORK/pepecoin.tar.gz"
    tar -xzf "$WORK/pepecoin.tar.gz" -C "$WORK" "pepecoin-$PEPECOIN_VER/bin/pepecoind"
    install -m 755 "$WORK/pepecoin-$PEPECOIN_VER/bin/pepecoind" "$BIN_DIR/pepecoind"
}

ls -l "$BIN_DIR/dogecoind" "$BIN_DIR/pepecoind"
