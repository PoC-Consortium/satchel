# pep-regtest – Machbarkeits-Test PEP ↔ LTC

Spielt Atomic Swaps zwischen Pepecoin (P2SH, Legacy-Signatur) und Litecoin (P2WSH) auf zwei privaten regtest-Ketten durch. Gleiches HTLC-Skript wie Satchels pact-htlc-v1 (inkl. `OP_SIZE 32`).

Ergebnis 18.12.2026: 15/15 Prüfungen bestanden.

## Voraussetzungen
- Pepecoin Core 1.1.0 (github.com/pepecoinppc/pepecoin) und Litecoin Core 0.21.4, jeweils aus dem Quellcode gebaut, Wallet nicht nötig (`--disable-wallet`). Beide Quellordner liegen nebeneinander in `$NODES` (`$NODES/pepecoin`, `$NODES/litecoin`).
- Python 3 mit `coincurve` und `base58` (`pip install coincurve base58`).

## Aufruf
```
NODES=/pfad/zu/den/quellen ./run.sh
```
Datenordner standardmäßig `/tmp/pep-regtest` (änderbar mit `DATADIR`). Er wird bei jedem Lauf gelöscht.

## Hinweise
- Litecoin-regtest: MWEB wird mit `-vbparams=mweb:4000000000:4000000001` ausgeschaltet, sonst scheitert `generatetoaddress` ohne Wallet.
- Die Zeit wird mit `setmocktime` vorgespult, um Fristen ablaufen zu lassen.
- Nicht abgedeckt: echte Netzwerke, Dogecoin, Bitcoin, LTC-Rückerstattung, Malleability-Angriff, RBF.
