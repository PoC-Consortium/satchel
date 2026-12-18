# CLAUDE.md – pep-dex

Anleitung für Claude. pep-dex ist ein Fork von PoC-Consortium/satchel (MIT) mit dem Ziel, Atomic Swaps für Pepecoin (PEP) anzubieten: PEP↔BTC, PEP↔LTC, PEP↔DOGE.

## Arbeitsweise
- Mit dem Betreiber (David) Deutsch sprechen, einfach und Schritt für Schritt. Er ist kein Entwickler.
- Wichtige Entscheidungen fragen, nicht selbst treffen.
- Code verantwortlich pflegen: gründlich, Probleme von sich aus melden.
- Nie etwas als „fertig“ melden, ohne es gebaut und getestet zu haben.
- Commit-Nachrichten ohne „Co-Authored-By: Claude“-Zeile.

## Grundsätze (nicht verhandelbar)
- Nicht verwahrend: Kein Server, kein Dienst, keine Komfortfunktion darf je Coins oder Schlüssel halten.
- Das HTLC-Skript bleibt pact-htlc-v1 inkl. `OP_SIZE 32`. Keine eigenen Abkürzungen im Skript.
- PEP und DOGE haben kein SegWit: Swaps auf diesen Ketten laufen über klassisches P2SH. Ausgaben werden über das Outpoint verfolgt, nie über die TxID der ausgebenden Transaktion (Malleability).
- Vor echtem Geld: externe Sicherheitsprüfung und rechtliche Prüfung.

## Plan und Stand
Siehe `docs/PEP-PLAN.md` (Details je Paket) und `docs/RELEASE-CHECKLIST.md` (was bis zur Produktionsreife noch fehlt).

## Bauen und testen
- Rust-Engine: `cd pact && cargo test -p libswap --lib` (Stand 18.12.2026: 199 Tests grün).
- btcx-Crates: `cd vendor/btcx && cargo test --workspace` (Stand 18.12.2026: 36 Tests grün). Upstream-Updates aus PoC-Consortium/btcx von Hand übernehmen.
- Tests mit echten Nodes: `tools/pep-regtest/` (siehe README dort). `cargo build -p libswap --example htlc-spend` vorher bauen, dann prüft `run.sh` auch die echten libswap-Transaktionen.
- Testbauten: Actions → „PEP-DEX Build“ → Run workflow (`pep-build.yml`), Installer unter „Artifacts“. Releases nur per Versions-Tag (`release.yml`) – Entscheidung von David.
- App-Identität: Kennung `io.github.avivv7.pepdex`, Ports 9767/9768/9769, Update-Quelle Avivv7/pep-dex. Nicht auf Upstream-Werte zurücksetzen (Kollision mit Original-Satchel).
- GitHub Actions: `ci.yml` (Upstream-Satchel-CI) und `pep.yml` (btcx-Tests, PEP↔LTC-regtest-Swap mit echten libswap-Transaktionen, End-to-End-Swap durch pactd mit ElectrumX). Nach jedem Push die Ergebnisse prüfen.
- Upstream-Updates von PoC-Consortium/satchel regelmäßig übernehmen (merge), Konflikte sorgfältig lösen.
