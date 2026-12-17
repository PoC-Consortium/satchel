# pep-regtest – Machbarkeits-Test PEP ↔ LTC

Spielt Atomic Swaps zwischen Pepecoin (P2SH, Legacy-Signatur) und Litecoin (P2WSH) auf zwei privaten regtest-Ketten durch. Gleiches HTLC-Skript wie Satchels pact-htlc-v1 (inkl. `OP_SIZE 32`).

Ergebnis 18.12.2026: 15/15 Prüfungen bestanden.

## Automatisch auf GitHub
`.github/workflows/pep.yml` führt den Test bei jeder Änderung aus (Job „PEP <-> LTC Swap (regtest)“).

## Lokal ausführen
1. Node-Programme besorgen: `bash fetch-nodes.sh` (Linux x86_64; baut pepecoind aus dem Quellcode, lädt litecoind als offizielles Release mit SHA-256-Prüfung). Oder eigene Programme angeben: `PEPECOIND=/pfad/pepecoind LITECOIND=/pfad/litecoind`.
2. Python-Pakete: `pip install coincurve base58` (systemweit, weil der Test Python mit `-I` startet).
3. `sh run.sh`

Datenordner standardmäßig `/tmp/pep-regtest` (änderbar mit `DATADIR`). Er wird bei jedem Lauf neu angelegt.

## Hinweise
- Litecoin-regtest: MWEB wird mit `-vbparams=mweb:4000000000:4000000001` ausgeschaltet, sonst scheitert `generatetoaddress` ohne Wallet.
- Die Zeit wird mit `setmocktime` vorgespult, um Fristen ablaufen zu lassen.
- Nicht abgedeckt: echte Netzwerke, Dogecoin, Bitcoin, LTC-Rückerstattung, Malleability-Angriff, RBF.
