# pep-regtest – Machbarkeits-Test PEP ↔ LTC

Spielt Atomic Swaps zwischen Pepecoin (P2SH, Legacy-Signatur) und Litecoin (P2WSH) auf zwei privaten regtest-Ketten durch. Gleiches HTLC-Skript wie Satchels pact-htlc-v1 (inkl. `OP_SIZE 32`).

Ergebnis 18.12.2026: 15/15 Prüfungen bestanden.

Zusätzlich (Paket 2): `rust_htlc_check.py` schickt Einlösungen und Rückerstattungen, die mit dem echten libswap-Code gebaut wurden (`pact/libswap/examples/htlc-spend.rs`), an beide Nodes – PEP als P2SH, LTC als P2WSH. Ergebnis 18.12.2026: 8/8. `run.sh` führt das aus, wenn `pact/target/debug/examples/htlc-spend` existiert (mit `REQUIRE_RUST_CHECK=1` ist es Pflicht).

## Automatisch auf GitHub
`.github/workflows/pep.yml` führt den Test bei jeder Änderung aus (Job „PEP <-> LTC Swap (regtest)“).

## Lokal ausführen
1. Node-Programme besorgen: `bash fetch-nodes.sh` (Linux x86_64; baut pepecoind aus dem Quellcode, lädt litecoind als offizielles Release mit SHA-256-Prüfung). Oder eigene Programme angeben: `PEPECOIND=/pfad/pepecoind LITECOIND=/pfad/litecoind`.
2. Python-Pakete: `pip install coincurve base58` (systemweit, weil der Test Python mit `-I` startet).
3. Optional: `cargo build --manifest-path ../../pact/Cargo.toml -p libswap --example htlc-spend`
4. `sh run.sh`

Datenordner standardmäßig `/tmp/pep-regtest` (änderbar mit `DATADIR`). Er wird bei jedem Lauf neu angelegt.

## Hinweise
- Litecoin-regtest: MWEB wird mit `-vbparams=mweb:4000000000:4000000001` ausgeschaltet, sonst scheitert `generatetoaddress` ohne Wallet.
- Die Zeit wird mit `setmocktime` vorgespult, um Fristen ablaufen zu lassen.
- Nicht abgedeckt: echte Netzwerke, Dogecoin, Bitcoin, LTC-Rückerstattung, Malleability-Angriff, RBF.

## End-to-End-Swap durch das Programm (Paket 10)
`e2e_swap.py` spielt komplette Swaps durch das echte Programm (`pactd`): Pepecoin-regtest mit **ElectrumX** (`electrumx_pep.py`, Alice ohne eigenen Node über die eingebaute BIP-44-Wallet), Litecoin-regtest mit Node-Wallet, Corkboard als Schwarzes Brett, zwei `pactd` mit Autopilot.

- Szenario 1: Angebot 100 PEP gegen 0,5 LTC → Annahme → beide zahlen automatisch ein → beide lösen ein. Geprüft: beide „completed“, PEP-Schließfach P2SH, Salden auf beiden Seiten, P2PKH-Adressen, Gebührenvorschau.
- Szenario 2: Gegenseite zahlt nicht → nach Fristablauf automatische Rückerstattung der PEP.

Ergebnis 18.12.2026: 15/15.

Voraussetzungen: pepecoind (ohne Wallet reicht), **litecoind mit Wallet**, `cargo build -p pactd -p pact-cli` (in `pact/`) und `cargo build` (in `corkboard/`), Python-Pakete `coincurve base58 e-x plyvel` (plus `libleveldb-dev`).

```
python3 -I e2e_swap.py --pepecoind bin/pepecoind --litecoind bin/litecoind \
  --pactd ../../pact/target/debug/pactd --pact-cli ../../pact/target/debug/pact-cli \
  --corkboard ../../corkboard/target/debug/corkboard
```
Als root zusätzlich `ALLOW_ROOT=1` (verlangt ElectrumX). Auf GitHub: Job „PEP <-> LTC Swap durch pactd“ in `pep.yml`.
