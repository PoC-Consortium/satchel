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
2. ~~**Neue Fähigkeit „HTLC über P2SH“**~~ erledigt 18.12.2026. `htlc::HtlcWrap` (P2wsh/P2sh) am `Htlc`; `registry::protocols_for` verlangt für HTLC nur noch `cltv` auf beiden Seiten, `registry::htlc_wrap` wählt die Verpackung aus `segwit_v0`; `SwapParams::htlc_a/htlc_b` setzen sie automatisch. Skript unverändert (inkl. `OP_SIZE 32`). `ChainParams::p2sh_address`/`p2pkh_address` neu (vendor/btcx/params-btcx).
3. ~~**Signieren/Prüfen für Legacy**~~ erledigt 18.12.2026. `swap.rs`: P2SH-Spends signieren den Legacy-Sighash und tragen dieselben Items als minimale Pushes im scriptSig (`htlc::script_sig_from_items`). `htlc::spend_items` liest Witness oder scriptSig in Witness-Form; alle v1-Stellen in reconstruct/engine/chain nutzen es (Geheimnis-Extraktion, Klassifizierung, Sonden, RBF-Ersatz). `reconstruct::witness_authentic` prüft P2SH mit denselben Regeln wie P2WSH (gemeinsames `v1_items_authentic`).
   Tests: 6 neue Unit-Tests (194 gesamt). Gegen echte Nodes: `tools/pep-regtest/rust_htlc_check.py` schickt mit `htlc-spend` (pact/libswap/examples) gebaute Einlösungen/Rückerstattungen an pepecoind (P2SH) und litecoind (P2WSH) – 8/8 bestanden, auch auf GitHub (`pep.yml`).
   **Noch offen aus diesem Bereich:** Größen-/Gebührenkonstanten (`REDEEM_TX_VSIZE` 155 / `REFUND_TX_VSIZE` 146 gelten für P2WSH; ein P2SH-Spend ist ca. 325 / 292 vB groß) und Dust-Regeln → Paket 5. Mit einer echten PEP-Coin im Engine-Ablauf erst testbar nach Paket 6/7.
4. **Malleability:** Alle Stellen prüfen, die TxIDs als Identität verwenden. PEP/DOGE nur über Outpoints verfolgen.
5. ~~**Gebühren, Größen, Dust**~~ erledigt 18.12.2026. Pepecoin-Regeln (aus dem Quellcode von Pepecoin Core 1.1.0): mindestens 0,01 PEP/kB, um gemint zu werden (`blockmintxfee`), Relay ab 0,001 PEP/kB, Ausgaben < 0,01 PEP kosten 0,01 PEP extra, < 0,001 PEP werden abgelehnt.
   - `ChainParams::dust_floor_sat` (coins.toml `dust_floor_sat`, pro Netz), `dust_for`, `fee_ceiling_sat_kvb` (Operator-Obergrenze, aber nie unter 10x Coin-Minimum).
   - P2SH-Größen `REDEEM_TX_VSIZE_P2SH` 327 / `REFUND_TX_VSIZE_P2SH` 294 (gemessen: 324–325 / 291–292), `Htlc::redeem_vsize/refund_vsize` an allen v1-Stellen der Engine; Dust-Boden in Spends und RBF; `min_leg_value_sat` / `ensure_leg_values_viable_on` pro Chain beim Anbieten und bei beiden Annahme-Wegen; Funding-Gebühr, Funding-Bump, Reserve und Gebührenvorschau pro Chain.
   - Für PEP in coins.toml einzutragen: `min_feerate_sat_vb = 1000`, `dust_floor_sat = 1000000` (Paket 7).
6. ~~**Wallet**~~ erledigt 18.12.2026. `DescriptorKind::Bip44` (`pkh(.../44'/coin'/0'/{0,1}/*)`) in keys-btcx; wallet-btcx zeigt P2PKH-Adressen über die Chain-Präfixe („P…“, „D…“) und baut nie Ausgaben unter `dust_floor_sat`: Wechselgeld darunter wird in die Gebühr gefaltet (`build_with_dust_floor`), Sweep und RBF-Bump prüfen den Boden. Die Engine wählt die Wallet-Art aus den Fähigkeiten (`wallet_kind_for`: Taproot → BIP-86 wie bisher, nur SegWit → BIP-84, weder noch → BIP-44).
7. ~~**Coins eintragen**~~ erledigt 18.12.2026. `pep` (SLIP-44 3434) und `doge` (SLIP-44 3) in `satchel/coins.toml` für mainnet/testnet/regtest, Werte aus Pepecoin Core 1.1.0 bzw. Dogecoin Core 1.14.9; `segwit_v0 = false`, leeres `bech32_hrp` (nur base58-Adressen), `min_feerate_sat_vb = 1000`, `dust_floor_sat = 1000000`. Icons: `pep.svg` = offizielles Pepecoin-„P“ aus dem Brand Kit, `ltc.svg`/`doge.svg` aus cryptocurrency-icons (CC0). Test `shipped_coins_toml_defines_pep_and_doge`. Electrum-Server noch leer (kommen von David).
   Hinweis Node-Modus: Pepecoin/Dogecoin Core basieren auf Bitcoin 0.14 und kennen u. a. `signrawtransactionwithwallet`, `getbalances`, `getaddressinfo`, `scantxoutset`, `gettxspendingprevout` nicht. Für PEP/DOGE ist daher der Electrum-Modus (ohne eigenen Node) der vorgesehene Weg; der Node-Modus ist für diese Coins nicht unterstützt.
8. ~~**Electrum / AuxPoW**~~ geprüft 18.12.2026. Satchel prüft Blockköpfe nur über Hash und Zeit (keine PoW-Nachrechnung), ElectrumX liefert für AuxPoW-Coins 80-Byte-Köpfe (`AuxPowMixin.TRUNCATED_HEADER_SIZE`). Mit einem echten ElectrumX (Pepecoin-Coin-Klasse in `tools/pep-regtest/electrumx_pep.py`) läuft Wallet-Sync, Guthaben, Einzahlung, Einlösung und Rückerstattung. Für Pepecoin gibt es Community-ElectrumX-Server (Docker „emgi2/pepecoin-electrum“); Davids Server kommen in `coins.toml` (`electrum = [...]`).
9. ~~**Zeitpuffer / Bestätigungen**~~ erledigt 18.12.2026.
   - **Sicherheitsfund:** Pepecoin/Dogecoin haben BIP113 nie aktiviert (Pepecoin Core `validation.cpp`: `nLockTimeCutoff = block.GetBlockTime()`), Blockzeit darf bis 2 h in der Zukunft liegen. Eine zeitgesperrte Rückerstattung kann daher mit Miner-Hilfe bis zu 2 h vor Fristende bestätigt werden. Ohne Anpassung könnte ein Betrüger die Einlösung des Partners kurz vor Fristende ausstechen.
   - Lösung: `ChainParams::locktime_skew_secs` (coins.toml, PEP/DOGE 7200). `action_margins_for(chain)` verbreitert alle Fristabstände (Einzahlen, Geheimnis aufdecken, Einlösen A) um den Skew der betroffenen Chain; `validate_offer_offsets_skewed` verlangt T2 ≥ 3 h + Skew(B) und T1 − T2 ≥ 4 h + max(0, Skew(A) − Skew(B)). Satchels Voreinstellung „kurz“ (12 h / 6 h) passt weiter für alle PEP/DOGE-Paare.
   - `ChainParams::default_confirmations` (coins.toml): PEP 20, DOGE 20 (statt generisch 10 bei 1-Minuten-Blöcken; David 18.12.2026, Merge-Mining).
   - Tests: `locktime_skew_widens_offer_rules_and_conf_default_overrides`, coins.toml-Test erweitert (199 Engine-Tests grün).
10. ~~**End-to-End**~~ erledigt 18.12.2026. `tools/pep-regtest/e2e_swap.py`: kompletter Swap PEP↔LTC durch `pactd` (Corkboard, Autopilot, PEP ohne Node über ElectrumX) und automatische Rückerstattung – 15/15, auch in CI (`pep.yml`, Job „PEP <-> LTC Swap durch pactd“).
4. **Malleability** – geprüft 18.12.2026: Eine veränderte Funding-TxID wirkt auf die Engine wie ein RBF-Ersatz; `maybe_resync_funding_v1` übernimmt das Schließfach über Adresse+Betrag neu und unterschreibt die Rückerstattung neu (Upstream-Szenario `FundingRbfPointerResync`). Ausgaben/Einlösungen werden über Outpoint/Script verfolgt (`classify_leg`, `find_spender`), nicht über TxIDs. Kein eigener Malleability-Angriffstest – Punkt für die externe Prüfung.
11. ~~**Builds**~~ eingerichtet 18.12.2026.
   - **Eigene Identität** (sonst Konflikte mit einem installierten Original-Satchel): App-Kennung `io.github.avivv7.pepdex` (eigener Datenordner), Name „PEP-DEX“ (Platzhalter bis zur Namensentscheidung), Version 0.1.0, Update-Prüfung gegen `Avivv7/pep-dex` statt PoC-Consortium/satchel (sonst würde ein Satchel ohne PEP als „Update“ angeboten), Engine-Ports 9767/9768/9769 statt 9737/9738/9739 (sonst hängt sich eine App an die Engine der anderen), eigener Standard-Datenordner der Engine (`~/.pep-dex`, `%APPDATA%\PEP-DEX`). `pep.svg`/`doge.svg` im Installer.
   - Erster Testbau 18.12.2026 erfolgreich: Windows (Setup.exe + MSI), Linux (AppImage/deb/rpm), macOS Apple Silicon und Intel (dmg).
   - `.github/workflows/pep-build.yml`: Testbauten auf Knopfdruck für Windows, Linux, macOS (Apple Silicon + Intel), Download unter „Artifacts“, mit SHA256SUMS und Build-Provenance-Attestation. Veröffentlicht nichts.
   - `release.yml` (Upstream) erstellt bei einem Versions-Tag einen Release-Entwurf mit PEP-DEX-Dateinamen – Tag setzen = Entscheidung von David.
   - Offen: Oberflächentexte sagen noch „Satchel“ (26 Sprachen); Umbenennung nach der Namensentscheidung.
12. **Vor echtem Geld:** externe Prüfung, rechtliche Prüfung (MiCA).

## Abhängigkeiten und Sicherheits-Audits
Stand 18.12.2026: Alle Rust-Lockfiles und die UI ohne bekannte Schwachstellen (`cargo audit`, `npm audit`).
- Aktualisiert (innerhalb kompatibler Versionen): rustls, rustls-webpki, webpki-roots, quinn-proto/udp, tokio, serde_json, url, cookie, negentropy, ctutils, faster-hex, electrum-client u. a.; gelöschte (yanked) Versionen von serde, nostr, nostr-sdk, pin-project-lite ersetzt; UI per `npm audit fix` (package.json unverändert).
- Corkboard: rusqlite 0.40 -> 0.41 (gefixtes SQLite).
- **Bewusste Ausnahme** (`.cargo/audit.toml`): RUSTSEC-2026-0459 (SQLite in libsqlite3-sys 0.28) kommt über BDK 2 / rusqlite 0.31 und lässt sich erst mit einer neuen BDK-Version beheben. Nur lokal ausnutzbar. Erneut prüfen, sobald BDK 3/4 stabil ist.
- E2E-Harness: nostr-rs-relay wird mit festgelegtem Rust 1.90.0 gebaut (kompiliert mit aktuellem Rust nicht mehr).
- Noch offen (nur Warnungen, keine Schwachstellen): heapless 0.8 (unsound), chrono/unic/zvariant (unmaintained), glib 0.18 (unsound, über Tauri).

## Offen (Entscheidungen von David)
- ~~Bestätigungs-Voreinstellung~~ erledigt: PEP 20 / DOGE 20.
- Endgültiger Programmname (Repo heißt pep-dex).
- Zeitpunkt der Electrum-Server.
- Wer die rechtliche Prüfung macht.

## 18.12.2026 – Aussehen und Coins
- Bitcoin PoCX ist vorerst aus: `disabled_coins = ["btcx"]` in `satchel/coins.toml` (wirkt auf Engine-Registry und Coin-Vorlagen; gespeicherte btcx-Verbindungen werden beim Start übersprungen). Zum Wiedereinschalten den Eintrag löschen. Das Test-Harness nutzt eine Kopie ohne diese Zeile (upstream-btcx-Tests bleiben).
- Alles Sichtbare heißt PEP-DEX: 26 Sprachdateien, Fenstertitel, Tray, Fehlermeldungen, Installer-Beschreibung. Einstellungsdatei heißt jetzt `pep-dex.json` (eine alte `satchel.json` wird einmalig übernommen).
- Hauptfarbe Pepecoin-Grün (#269B4D hell / #3fae66 dunkel) statt Satchel-Gold. Programm-Icon: Zauberer-Pepe (Bildrechte vor öffentlicher Verteilung klären).
- Coin-Symbole: PEP aus dem Pepecoin Brand Kit, LTC/DOGE aus cryptocurrency-icons (CC0).
- Fix: Die Oberfläche verlangte für HTLC noch SegWit – PEP/DOGE-Paare fehlten. Jetzt wie die Engine (nur CLTV), Test `pep-pairs.spec.ts`.
- MIT-Lizenz (PoC Consortium) bleibt im Repo und wird als `LICENSE` mit ausgeliefert – das verlangt die Lizenz.
- Intern heißen Ordner/Crates weiter `satchel`, `pact` usw. (für Upstream-Merges); für Nutzer unsichtbar.

## 18.12.2026 – Vereinfachungen für Einsteiger (Davids Punkte 1, 2, 4–7)
- Alltagswörter: Profil (statt Merchant), Marktplatz (statt Corkboard), privates Angebot / Angebots-Code (statt Slip), Mein Kurs (statt Cashrate) – Englisch und Deutsch sorgfältig, die übrigen 24 Sprachen per Ersetzung (Muttersprachler sollten gegenlesen). Technik-Schildchen (CLTV/SegWit/Taproot, Server-URL) auf der Coin-Karte ausgeblendet.
- Coins automatisch: Neuinstallation verbindet PEP, LTC, BTC, DOGE einmalig mit den Community-Servern (nicht auf regtest; ein entfernter Coin bleibt entfernt). Erst-Einrichtungsdialog nur noch, wenn weniger als zwei Coins verbunden sind.
- Wallet: große Knöpfe Empfangen/Senden, QR-Code beim Empfangen (Paket qrcode, MIT), „Adresse kopieren“.
- Tausch: „Schritt n von 4“ in Klartext mit Restzeit, Hinweis „Du musst nichts tun“, Erklärung „Computer aus?“ im Tooltip.
- Angebot: Gesamtbetrag statt Preis pro Coin (umschaltbar), Swap-Art/Zeitsperre/Gültigkeit unter „Erweiterte Einstellungen“.
- Kleinigkeiten: Sprache folgt beim ersten Start dem System, Aktivitätsprotokoll zugeklappt, Gebühren als eine Summe (Details aufklappbar), häufige Fehler in einfachen Worten (Technik in Klammern).
- Fix: AuxPoW-Blockköpfe (PEP/DOGE, Merge-Mining) – vorher erkannte die Wallet keine Zahlungen von echten Servern. Diagnose: `electrum_probe pep --history <Adresse>` bzw. Workflow „PEP Electrum Probe“ mit Adresse.
- Tests: `pep-simple.spec.ts` (QR, Gesamtbetrag, Schritte), `fresh_install_connects_shipped_coins_once`, `auxpow_headers_hash_their_80_byte_base`.
