# PEP-DEX – Weg zur Produktionsreife

Stand: 18.12.2026. Diese Liste trennt, was technisch fertig und getestet ist, von dem, was nur der Betreiber (David) oder Dritte erledigen können. **Vor Abschluss von Teil B ist PEP-DEX nicht für echtes Geld freigegeben.**

## A. Technisch erledigt (gebaut und automatisch getestet)

| Bereich | Stand | Nachweis |
|---|---|---|
| HTLC als P2SH für Chains ohne SegWit (PEP, DOGE) | fertig | Unit-Tests, echte pepecoind-Annahme (`rust_htlc_check.py`) |
| Gebühren, Größen, Dust-Boden 0,01 (Pepecoin/Dogecoin-Regeln) | fertig | Unit-Tests, E2E |
| PEP und DOGE in `coins.toml` (mainnet/testnet/regtest) | fertig | `shipped_coins_toml_defines_pep_and_doge` |
| BIP-44-Wallet (P2PKH, „P…“/„D…“), Wechselgeld nie unter 0,01 | fertig | Wallet-Test, E2E |
| Electrum/ElectrumX mit AuxPoW-Chains | fertig | E2E mit echtem ElectrumX |
| 2-h-Zeitpuffer gegen frühe Rückerstattungen (kein BIP113) | fertig | Unit-Test |
| Bestätigungs-Voreinstellungen PEP 20 / DOGE 20 | fertig, von David entschieden 18.12.2026 (Merge-Mining) | Unit-Test |
| Malleability (Funding-TxID verändert) | durch Upstream-Selbstheilung abgedeckt (Review) | Upstream-E2E `FundingRbfPointerResync` |
| Kompletter Swap PEP↔LTC durch das Programm + automatische Rückerstattung | fertig | `tools/pep-regtest/e2e_swap.py`, CI |
| Sicherheits-Updates aller Abhängigkeiten | fertig (1 begründete Ausnahme) | `cargo audit`, `npm audit` in CI |
| Eigene App-Identität (Datenordner, Ports, Update-Quelle) | fertig | Code + Build |
| Installer Windows/Linux/macOS mit Prüfsummen + Attestation | fertig (Testbauten) | `pep-build.yml` |

Automatisch bei jeder Änderung: Upstream-CI (Engine, App, UI, E2E-Harness, Audits) und `pep.yml` (btcx-Tests, regtest-Swap mit echten libswap-Transaktionen, End-to-End-Swap durch pactd).

## B. Offen – braucht David oder Dritte

1. **Programmname** festlegen (Platzhalter „PEP-DEX“). Danach Oberflächentexte (26 Sprachen sagen noch „Satchel“) und Icons umbenennen.
2. **Electrum-Server** für PEP (und DOGE) bereitstellen → in `satchel/coins.toml` unter `electrum = [...]` eintragen, vorher mit `cargo run -p libswap --example electrum_probe -- pep --all` prüfen. Mindestens 2 unabhängige Server.
3. ~~**Bestätigungen**~~ erledigt: PEP 20 / DOGE 20 (David, 18.12.2026).
4. **Testnet-Erprobung** mit echten Nodes, echten Electrum-Servern und zwei echten Installationen: Swap PEP↔LTC, PEP↔BTC, PEP↔DOGE, jeweils Erfolg und Rückerstattung, auch mit geschlossenem Programm und Neustart. PEP-Testnet-Coins: Faucet klären oder selbst minen.
5. **Externe Sicherheitsprüfung** des Fork-Codes (Schwerpunkte: P2SH-Spend/Prüfung in `swap.rs`/`reconstruct.rs`, Dust-Logik in `wallet-btcx`, Zeitpuffer `action_margins_for`, Malleability).
6. **Rechtliche Prüfung** (MiCA, Geldwäsche-Regeln) für das Anbieten eines nicht verwahrenden Tauschprogramms.
7. **Erster Release**: Versions-Tag setzen (z. B. `v0.1.0-beta.1`) → `release.yml` erstellt einen Entwurf → prüfen → veröffentlichen. Anfangs als Beta mit Hinweis „nur kleine Beträge“.
8. Optional: Code-Signatur (Windows über SignPath Foundation, macOS Apple-Entwicklerkonto).

## C. Bekannte Einschränkungen

- PEP/DOGE nur im Electrum-Modus (ohne eigenen Node). Pepecoin/Dogecoin Core basieren auf Bitcoin 0.14 und kennen mehrere RPCs nicht, die Satchels Node-Modus braucht.
- v2-Swaps (Taproot/MuSig2) sind für PEP/DOGE nicht möglich (kein Taproot); es gibt nur das klassische HTLC.
- Bewusste Audit-Ausnahme RUSTSEC-2026-0459 (SQLite über BDK 2, nur lokal ausnutzbar) – bei BDK-Update erneut prüfen.
