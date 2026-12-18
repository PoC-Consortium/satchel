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
Siehe `docs/PEP-PLAN.md`.

## Bauen und testen
- Rust-Engine: `cd pact && cargo test -p libswap --lib` (Stand 18.12.2026: 197 Tests grün, inkl. P2SH und PEP-Gebühren).
- btcx-Crates: `cd vendor/btcx && cargo test --workspace` (Stand 18.12.2026: 36 Tests grün). Upstream-Updates aus PoC-Consortium/btcx von Hand übernehmen.
- Tests mit echten Nodes: `tools/pep-regtest/` (siehe README dort). `cargo build -p libswap --example htlc-spend` vorher bauen, dann prüft `run.sh` auch die echten libswap-Transaktionen.
- GitHub Actions: `ci.yml` (Upstream-Satchel-CI, unverändert) und `pep.yml` (btcx-Tests + PEP↔LTC-regtest-Swap). Nach jedem Push die Ergebnisse prüfen.
- Upstream-Updates von PoC-Consortium/satchel regelmäßig übernehmen (merge), Konflikte sorgfältig lösen.
