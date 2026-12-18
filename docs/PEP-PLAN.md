# pep-dex – Plan für Pepecoin-Swaps

Stand: 18.12.2026

## Ziel
Satchel um Pepecoin (PEP) und Dogecoin (DOGE) erweitern. Phase 1: PEP↔BTC, PEP↔LTC, PEP↔DOGE.
Verteilung als Desktop-Programm über GitHub Releases (anfangs ohne Code-Signatur, mit SHA-256-Prüfsummen und Build Attestation).

## Ausgangslage
Pepecoin Core 1.1.0 (Dogecoin-Fork):
- CLTV ja. SegWit nein. Taproot nein. CSV/BIP113 nicht als Konsensregel (Mempool nutzt aber Median-Time-Past).
- Adressen: P2PKH 56 („P…“), P2SH 22, WIF 158; regtest 111/196/239.
- Gebühren: empfohlen 0,01 PEP/kB, Dust 0,01 PEP. RBF standardmäßig an.
- Blöcke mit AuxPoW (Merged Mining, Chain-ID 63), 1 Minute.

Satchel:
- v1-HTLC (pact-htlc-v1) liegt immer in P2WSH. `registry::select_protocol` verlangt `cltv + segwit_v0` auf beiden Seiten.
- Coins kommen aus `params-btcx` (eingebaut: btcx, btc) und `satchel/coins.toml` (z. B. ltc). Fähigkeiten: `cltv`, `segwit_v0`, `taproot`.
- Wallet (`wallet-btcx`, BDK): nur BIP-84 `wpkh` und BIP-86 `tr`.
- `params-btcx`, `keys-btcx`, `electrum-btcx`, `wallet-btcx` liegen im externen Repo PoC-Consortium/btcx (per Git-Rev gepinnt).

## Machbarkeits-Test (erledigt 18.12.2026)
`tools/pep-regtest/`: PEP (P2SH) ↔ LTC (P2WSH) auf regtest, 15/15 Prüfungen bestanden (Swap in beide Richtungen, Rückerstattung, falsches Geheimnis, zu frühe Rückerstattung, Diebstahlversuch, OP_SIZE-Schutz).

## Arbeitspakete
1. ~~**btcx-Crates einbinden**~~ erledigt 18.12.2026 (Entscheidung David: ins Repo übernehmen). `vendor/btcx/` enthält params-btcx, keys-btcx, seedstore, wallet-btcx aus PoC-Consortium/btcx Rev 6907bac; electrum-btcx bleibt die bereits angepasste Kopie in `vendor/electrum-btcx/`. Eingebunden über `[patch]` in `pact/Cargo.toml`. Hinweis: Das btcx-Repo hat keine LICENSE-Datei, erklärt aber in Cargo.toml `license = "MIT"`.
2. **Neue Fähigkeit „HTLC über P2SH“:** Protokoll v1 bekommt eine zweite Verpackung pro Seite (`P2wsh` / `P2sh`). Skript identisch. Auswahl: `cltv` reicht; `segwit_v0` entscheidet nur die Verpackung.
3. **Signieren/Prüfen für Legacy:** `swap.rs`, `reconstruct.rs`: Legacy-Sighash, scriptSig statt Witness, Geheimnis aus scriptSig lesen.
4. **Malleability:** Alle Stellen prüfen, die TxIDs als Identität verwenden. PEP/DOGE nur über Outpoints verfolgen.
5. **Gebühren:** Doge-Stil (pro kB, Mindestgebühr, Dust 0,01). In `fee_policy.rs` pro Coin einstellbar.
6. **Wallet:** BIP-44 `pkh` als dritte Art im Wallet; Adressen mit PEP-/DOGE-Präfixen.
7. **Coins eintragen:** `pep` und `doge` in `coins.toml` (mainnet/testnet/regtest), Icons.
8. **Electrum:** AuxPoW-Header prüfen (ElectrumX liefert für AuxPoW-Coins meist 80-Byte-Header); Davids Electrum-Server eintragen.
9. **Zeitsperren/Bestätigungen:** mehr Puffer für PEP (kein BIP113 im Konsens), mehr Bestätigungen (kleine Chain).
10. **Tests:** regtest-Test als automatischer Test; DOGE ergänzen; Fehlerfälle; dann Testnet.
11. **Builds:** GitHub Actions für Windows/Mac/Linux, Prüfsummen, Attestation.
12. **Vor echtem Geld:** externe Prüfung, rechtliche Prüfung (MiCA).

## Abhängigkeiten und Sicherheits-Audits
Stand 18.12.2026: Alle Rust-Lockfiles und die UI ohne bekannte Schwachstellen (`cargo audit`, `npm audit`).
- Aktualisiert (innerhalb kompatibler Versionen): rustls, rustls-webpki, webpki-roots, quinn-proto/udp, tokio, serde_json, url, cookie, negentropy, ctutils, faster-hex, electrum-client u. a.; gelöschte (yanked) Versionen von serde, nostr, nostr-sdk, pin-project-lite ersetzt; UI per `npm audit fix` (package.json unverändert).
- Corkboard: rusqlite 0.40 -> 0.41 (gefixtes SQLite).
- **Bewusste Ausnahme** (`.cargo/audit.toml`): RUSTSEC-2026-0459 (SQLite in libsqlite3-sys 0.28) kommt über BDK 2 / rusqlite 0.31 und lässt sich erst mit einer neuen BDK-Version beheben. Nur lokal ausnutzbar. Erneut prüfen, sobald BDK 3/4 stabil ist.
- E2E-Harness: nostr-rs-relay wird mit festgelegtem Rust 1.90.0 gebaut (kompiliert mit aktuellem Rust nicht mehr).
- Noch offen (nur Warnungen, keine Schwachstellen): heapless 0.8 (unsound), chrono/unic/zvariant (unmaintained), glib 0.18 (unsound, über Tauri).

## Offen (Entscheidungen von David)
- Endgültiger Programmname (Repo heißt pep-dex).
- Zeitpunkt der Electrum-Server.
- Wer die rechtliche Prüfung macht.
