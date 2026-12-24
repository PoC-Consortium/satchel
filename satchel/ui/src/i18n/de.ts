// The German (Deutsch) string bundle. Mirrors en.ts key-for-key; only values are translated.
import type { Bundle } from "./en";

export const de: Bundle = {
  app: {
    name: "{app}",
  },
  // In-app update notifications (sidebar version badge + dialog).
  update: {
    title: "Update verfügbar",
    upToDate: "Du bist auf dem neuesten Stand",
    current: "Installiert",
    latest: "Neueste",
    notesTitle: "Versionshinweise",
    get: "Update holen",
    dismiss: "Verwerfen",
    close: "Schließen",
    badgeTooltip: "Update verfügbar — für Details klicken",
    versionTooltip: "Klicken, um nach Updates zu suchen",
  },
  // Risk disclaimer (first-run welcome + Settings → About).
  disclaimer: {
    title: "Selbstverwahrung — deine Schlüssel, deine Verantwortung",
    body: "{app} führt nicht-verwahrte Atomic Swaps durch: Nur du allein hältst deine Schlüssel, und das Seed eines Merchants hält während eines laufenden Swaps heiße Transit-Schlüssel. Die Swap-Protokolle (v1 HTLC und v2 Taproot/MuSig2) sind geprüft und live im MainNet. MIT-lizenziert und ohne Gewähr bereitgestellt — sichere deine Wiederherstellungsphrase und nutze es auf eigenes Risiko.",
  },
  nav: {
    public: "Öffentlich",
    corkboard: "Corkboard",
    postOffer: "Angebot einstellen",
    private: "Privat",
    privateCreate: "Slip erstellen",
    privateReceive: "Slip annehmen",
    privateSlips: "Meine Slips",
    swaps: "Swaps",
    relays: "Netzwerk",
    wallets: "Wallets",
    contacts: "Contacts",
    settings: "Einstellungen",
    coins: "Coins",
  },
  makeOffer: {
    title: "Angebot einstellen",
    intro:
      "Stelle ein signiertes Angebot auf das Corkboard. Nichts wird gesperrt — es ist nur eine Anzeige; du kannst es jederzeit zurückziehen, und ein Swap startet erst, wenn jemand es annimmt und beide Seiten finanzieren.",
    give: "Du gibst",
    want: "Du erhältst",
    // Canonical pair + direction: pick the pair, choose Sell/Buy the base, enter
    // the base amount and a quote-per-base price (invariant to direction).
    pair: "Paar",
    noPairs: "Keine handelbaren Paare — verbinde mindestens zwei Coins unter Einstellungen → Coins.",
    sell: "{sym} verkaufen",
    buy: "{sym} kaufen",
    amount: "Betrag",
    youGive: "Du gibst",
    youGet: "Du erhältst",
    price: "Preis",
    priceUnit: "{unit} pro {base}",
    pricePlaceholder: "Stückpreis",
    balance: "Guthaben: {amt} {sym}",
    balanceLoading: "Guthaben: …",
    tooManyDecimals: "{sym} hat höchstens {n} Nachkommastellen.",
    noCoins: "Keine Coins konfiguriert",
    legDown: "Einer dieser Coins ist nicht verbunden — prüfe ihn unter Einstellungen → Coins, bevor du einstellst.",
    // Swap-protocol pin (only offered when a pair+network supports more than
    // one). v2 label reuses coins.protoPrivate ("Private (Taproot)").
    protocol: "Swap-Typ",
    protoStandard: "Standard (HTLC)",
    // Titles for the review/confirm dialog shown before posting (see OfferForm).
    reviewOfferTitle: "Angebot prüfen",
    reviewSlipTitle: "Slip prüfen",
    term: "Sicherheits-Timelock",
    termShort: "Kurz",
    termMedium: "Mittel",
    termLong: "Lang",
    termHint: {
      short: "Kurz — Mittel werden am schnellsten automatisch erstattet, wenn der Handel stockt (~12 Std. / 6 Std.), mit dem kleinsten Sicherheitspuffer.",
      medium: "Mittel — ausgewogenes Erstattungsfenster (~24 Std. / 12 Std.).",
      long: "Lang (am sichersten) — größter Sicherheitspuffer; automatische Erstattung nach ~36 Std. / 18 Std., wenn der Handel stockt.",
    },
    validForTitle: "Gültig für",
    ttl1h: "1 Std.",
    ttl4h: "4 Std.",
    ttl8h: "8 Std.",
    ttl24h: "24 Std.",
    ttl1w: "1 Woche",
    ttlCustom: "Eigene",
    validFor: "Gültig für (Minuten)",
    validForMins: "{mins} Min.",
    validForHint:
      "Wie lange das Angebot gelistet bleibt. Solange du online bist, wird es automatisch frisch gehalten; danach läuft es ab. Das Schließen der App zieht es zurück.",
    note: "Angebot mit fester Größe — nichts wird gesperrt, bis jemand es annimmt. Beträge sind On-Chain; du zahlst die Netzwerkgebühren obendrauf, und das Corkboard berechnet nichts. Der Timelock ist das automatische Erstattungsfenster, falls ein Swap stockt.",
    post: "Angebot einstellen",
    makeSlip: "Slip erstellen",
    slipTitle: "Dein privater Angebots-Slip",
    slipExplainer:
      "Schicke das an deinen Freund. Er fügt es in {app} ein, um es anzunehmen. Nichts wird gesperrt; es läuft in {ttl} ab.",
    copy: "Kopieren",
    copied: "Kopiert",
    makeAnother: "Weiteres erstellen",
    myPrivateTitle: "Meine privaten Angebote",
    myPrivateEmpty: "Keine ausstehenden privaten Angebote.",
    privateExpires: "läuft ab {when}",
    privateExpired: "abgelaufen",
    cancel: "Abbrechen",
    cancelTip: "Diesen Slip nicht mehr einlösen — ein Freund, der ihn noch hält, kann ihn nicht mehr annehmen.",
  },
  takeSlip: {
    intro:
      "Ein Freund hat dir einen privaten Angebots-Slip geschickt (er beginnt mit pactoffer1:). Füge ihn hier ein, um ihn zu prüfen und anzunehmen — genau wie ein Angebot vom Board.",
    placeholder: "pactoffer1:…",
    take: "Prüfen & annehmen",
    invalid: "Das sieht nicht nach einem Slip aus — er sollte mit pactoffer1: beginnen.",
    previewLabel: "Dieser Slip bietet",
  },
  // PRIVATE nav group (off-market slips) — screen titles + intros. The form,
  // slip output, my-slips list and take flow reuse makeOffer.*/takeSlip.* copy.
  private: {
    createTitle: "Privates Angebot erstellen",
    createIntro:
      "Erstelle ein signiertes Angebot und übergib es einem Freund als Slip über deinen eigenen Chat. Nichts wird irgendwo gelistet — und nichts wird gesperrt, bis ihr beide finanziert.",
    slipsIntro:
      "Slips, die du erstellt hast. Jeder, der einen Slip hält, kann ihn annehmen, bis er abläuft; brich einen ab, um ihn vorher nicht mehr einzulösen.",
    slipsEmptyBody: "Erstelle ein privates Angebot, um einen Slip zu erhalten, den du einem Freund schicken kannst.",
    receiveTitle: "Privates Angebot annehmen",
    received: "Angenommen — verfolge es unter Swaps.",
  },
  // Shared take-confirmation dialog (board take + slip take).
  takeConfirm: {
    title: "Dieses Angebot annehmen?",
    confirm: "Angebot annehmen",
    counterparty: "Gegenpartei",
    youGive: "Du gibst",
    youReceive: "Du erhältst",
    safetyRefund: "Sicherheits-Erstattung",
    offerAge: "Alter des Angebots",
    makerFundsFirst:
      "Der Maker sperrt seine {sym} zuerst — du sendest nie zuerst. Du kannst weiterhin abbrechen, bevor du deine Seite finanzierst, und die Engine erstattet nach dem Sicherheits-Timelock automatisch, falls der Swap stockt.",
  },
  header: {
    activeMerchant: "Aktiver Merchant — klicken, um zu wechseln oder zu verwalten",
    manageMerchants: "Merchants verwalten…",
    noMerchant: "kein Merchant",
    openMenu: "Menü öffnen",
    collapseMenu: "Menü einklappen",
    settings: "Einstellungen",
    language: "Sprache",
    pactConnected: "Engine verbunden",
    pactUnreachable: "Engine nicht erreichbar",
    liveSwapsOne: "1 laufender Swap — zum Ansehen klicken",
    liveSwapsMany: "{count} laufende Swaps — zum Ansehen klicken",
    liveSwapsNone: "Keine laufenden Swaps",
    coinOk: "{name} — verbunden · {via} · Tip {tip}",
    coinUnconfigured: "{name} — nicht eingerichtet",
    viaNode: "Node-RPC",
    viaElectrum: "Electrum",
    viaEndpoint: "Netzwerk-Endpunkt",
    coinOkPlain: "{name} — verbunden · {via}",
    coinError: "{name} — {status} · {via}",
    relaysOk: "Nostr-Relays — {up}/{total} verbunden",
    relaysDown: "Nostr-Relays — keines von {total} verbunden",
  },
  network: {
    mainnet: "MainNet",
    testnet: "TestNet",
    regtest: "RegTest",
    signet: "Signet",
    notRealFunds: "Keine echten Mittel — dies ist das {network}-Netzwerk",
  },
  // Per-action coin-setup nudges (#119): browsing is always available, but
  // posting / taking / funding a swap need two connected coins for the pair.
  // These replace the old app-wide watch-only wall with soft, in-place prompts.
  setup: {
    tradeTitle: "Richte zwei Coins zum Handeln ein",
    tradeBody:
      "Einstellen, Annehmen und Finanzieren eines Swaps brauchen zwei verbundene Coins. Füge sie unter Einstellungen → Coins hinzu.",
    tradeCta: "Coins einrichten",
    takeNeedsCoins:
      "Du kannst dieses Angebot prüfen, aber zum Annehmen müssen beide Coins verbunden und live sein.",
  },
  merchants: {
    title: "Deine Merchants",
    intro:
      "Ein Merchant ist eine Handelsidentität — mit eigenem Seed und eigener Swap-Historie. Unter einem anderen Merchant zu handeln hält Kontexte unverknüpfbar (eine Wegwerf-Identität). Deine Haupt-Coins liegen in deiner eigenen Wallet, nicht hier.",
    // First-run welcome (empty merchant manager).
    welcomeTitle: "Willkommen bei {app}",
    welcomeIntro:
      "{app} handelt unter einem „Merchant“ — einer Handelsidentität mit eigenem Seed. Du hast noch keinen: erstelle einen neuen oder importiere eine vorhandene Wiederherstellungsphrase, um loszulegen.",
    importMerchant: "Merchant importieren",
    none: "Noch keine Merchants.",
    switch: "wechseln",
    newMerchant: "Neuer Merchant",
    thisMerchant: "dieser Merchant",
    nameLabel: "Merchant-Name",
    namePlaceholder: "z. B. Haupt",
    rename: "Umbenennen",
    introFirst:
      "Richte deine erste Handelsidentität (einen „Merchant“) ein. Sie hält nur heiße Transit-Schlüssel für laufende Swaps — deine Haupt-Coins bleiben in deiner eigenen Wallet.",
    introNew: "Ein neuer Merchant ist eine frische, separate Identität mit eigenem Seed und eigener Swap-Historie.",
    // UI-5 merchant selector (phoenix wallet-selector parity).
    createNew: "Neu erstellen",
    import: "Importieren",
    load: "Merchant laden",
    loaded: "geladen",
    locked: "gesperrt",
    lockedTip: "Verschlüsseltes Seed — entsperre es mit deiner Passphrase beim Laden.",
    close: "Schließen",
    idLabel: "Ordner",
    switching: "Merchant wird gewechselt…",
    switchingBody: "Die Engine wird gegen diesen Ordner neu gestartet.",
  },
  // Seed create/import (SeedForm) + counterparty + status.
  seed: {
    intro: "Erstelle ein brandneues Seed oder importiere eines, das du bereits hast.",
    createNew: "Neu erstellen",
    createDesc: "Generiere ein frisches Seed. Du sicherst die Wiederherstellungsphrase.",
    import: "Importieren",
    importDesc: "Aus einer vorhandenen 12-/24-Wort-Phrase wiederherstellen.",
    recoveryLabel: "Wiederherstellungsphrase",
    encrypt: "Verschlüsseln",
    encryptDesc:
      "Eine Passphrase schützt das Seed im Ruhezustand. Du gibst sie einmal pro Sitzung ein — {app} speichert sie nie. Hinweis: Die unbeaufsichtigte automatische Erstattung pausiert nach einem Neustart, bis du sie erneut eingibst.",
    noPassphrase: "Keine Passphrase (empfohlen)",
    noPassphraseDesc:
      "Die automatische Erstattung funktioniert über Neustarts hinweg ohne Eingabe — dies ist nur ein heißes Transit-Seed. Preis: Datei-/Host-Zugriff legt die Transit-Schlüssel und Identität dieses Merchants offen.",
    passphraseLabel: "Passphrase",
    passphrasePlaceholder: "Passphrase wählen",
    revealTitle: "Schreibe deine Wiederherstellungsphrase auf",
    revealBody:
      "Jeder mit diesen Wörtern kontrolliert die heißen Schlüssel dieses Merchants. {app} behält keine Kopie — bewahre sie offline auf. Als Nächstes bestätigst du ein paar Wörter.",
    ackLabel: "Ich habe meine Wiederherstellungsphrase aufgeschrieben.",
    // Multi-step onboarding (create/import -> secret -> confirm -> passphrase).
    chooseTitle: "{label} einrichten",
    enterTitle: "Importiere deine Wiederherstellungsphrase",
    enterBody:
      "Tippe jedes Wort — sie vervollständigen sich automatisch — oder füge die ganze Phrase ein. Wir prüfen sie, bevor du fortfährst.",
    reimportBanner:
      "Dieser Rechner kann den gespeicherten Seed nicht mehr entsperren — der Schlüssel im System-Schlüsselspeicher fehlt (der Datenordner wurde auf einen neuen Rechner verschoben oder der Schlüsselbund zurückgesetzt). Gib deine Wiederherstellungsphrase erneut ein, um ihn auf diesem Rechner neu einzurichten. Deine Guthaben und Swaps sind nicht betroffen.",
    wordCount: "{n} Wörter",
    wordCountHint:
      "12 Wörter reichen völlig — das ist eine heiße Transit-Wallet, kein Cold Storage. Wähle 24, wenn du die längere Phrase bevorzugst.",
    wordAria: "Wort {n}",
    checkIncomplete: "Gib alle {n} Wörter ein.",
    checkUnknown: "Einige Wörter sind nicht in der BIP39-Wortliste — prüfe die markierten.",
    checkBadChecksum: "Die Prüfsumme stimmt nicht — überprüfe deine Wörter und ihre Reihenfolge.",
    checkOk: "Die Wiederherstellungsphrase sieht gültig aus.",
    verifyTitle: "Bestätige dein Backup",
    verifyBody: "Tippe die Wörter an diesen Positionen ein, um zu bestätigen, dass du die Phrase aufgeschrieben hast.",
    verifyWord: "Wort #{n}",
    verifyMismatch: "Diese stimmen nicht mit deiner Phrase überein — prüfe dein Backup.",
    passphraseTitle: "Das Seed schützen",
    passphraseBody:
      "Verschlüssle das gespeicherte Seed optional mit einer Passphrase. Du kannst dies überspringen — siehe die Abwägung unten.",
  },
  counterparty: {
    you: "Das bist du",
    youShort: "du",
    unknown: "unbekannte Identität",
    // Short fingerprint fallback (identity.ts shortId) when no pubkey is known.
    unknownShort: "unbekannt",
  },
  contacts: {
    title: "Kontakte",
    subtitle: "Deine privaten Spitznamen für die Leute, mit denen du handelst.",
    privacyNote:
      "Kontakte werden nur auf diesem Gerät gespeichert und niemals geteilt, veröffentlicht oder an ein Relay gesendet. Ein Spitzname ist deine Bezeichnung — Identicon und Fingerabdruck bleiben die echte Identität.",
    searchPlaceholder: "Spitzname, Notiz oder Schlüssel suchen",
    empty: "Noch keine Kontakte. Klicke irgendwo auf das Identicon einer Gegenpartei, um einen hinzuzufügen.",
    emptyFiltered: "Keine Kontakte passen zu diesem Filter.",
    count: "{n} Kontakte",
    colWho: "Identität",
    colNick: "Spitzname",
    colNote: "Notizen",
    colStatus: "Status",
    colAdded: "Hinzugefügt",
    colActions: "",
    filterAll: "Alle",
    filterTrusted: "Vertraut",
    filterBlocked: "Blockiert",
    // Corkboard toggle: drop blocked makers' offers from the ladder.
    hideBlocked: "Blockierte Angebote ausblenden",
    statusTrusted: "Vertraut",
    statusNeutral: "Neutral",
    statusBlocked: "Blockiert",
    menuAdd: "Zu Kontakten hinzufügen…",
    menuEdit: "Kontakt bearbeiten…",
    menuMarkTrusted: "Als vertraut markieren",
    menuMarkNeutral: "Als neutral markieren",
    menuMarkBlocked: "Blockieren",
    menuCopyKey: "Öffentlichen Schlüssel kopieren",
    menuOpen: "In Kontakten öffnen",
    keyCopied: "Öffentlicher Schlüssel kopiert",
    editTitle: "Kontakt bearbeiten",
    addTitle: "Kontakt hinzufügen",
    nickLabel: "Spitzname",
    nickPlaceholder: "z. B. Alice vom Meetup",
    noteLabel: "Notizen",
    notePlaceholder: "Alles, woran du dich erinnern willst — wie du sie erreichst, vergangene Trades…",
    save: "Speichern",
    cancel: "Abbrechen",
    remove: "Kontakt entfernen",
    removeConfirmTitle: "Kontakt entfernen?",
    removeConfirmBody: "Dies löscht deinen lokalen Spitznamen und die Notizen für {who}. Es kann nicht rückgängig gemacht werden.",
    blockedWarning: "Du hast diese Gegenpartei blockiert",
    blockedWarningBody:
      "Du hast diese Person als blockiert markiert. Das Blockieren ist nur eine persönliche Erinnerung — es stoppt den Handel nicht. Fahre nur fort, wenn du es wirklich willst.",
  },
  status: {
    notConnectedTitle: "Nicht mit der Engine verbunden",
    disconnectedBody:
      "{app} kann die Engine nicht erreichen. Sie startet vielleicht noch, oder die Node-Verbindungen des aktiven Merchants sind unterbrochen. Versuche es erneut oder wechsle oben über den Selektor den Merchant.",
    openInSatchel: "Dies in {app} öffnen",
    noTauriBody:
      "Dies ist die Oberfläche von {app} — sie benötigt die Tauri-Brücke, um die Engine zu erreichen. Starte die Desktop-App (cargo tauri dev) statt eines Browsers.",
  },
  settings: {
    title: "Einstellungen",
    subtitle: "App-weite Einstellungen für diese Installation.",
    // UI-3 Settings tabs.
    tabGeneral: "Allgemein",
    tabCoins: "Coins",
    tabNetwork: "Netzwerk",
    tabAbout: "Über",
    appearance: "Erscheinungsbild",
    theme: "Design",
    themeDark: "Dunkel",
    themeLight: "Hell",
    themeSystem: "System",
    themeHint: "Wähle, wie {app} aussieht. System folgt deiner Betriebssystem-Einstellung.",
    language: "Sprache",
    languageHint: "Weitere Sprachen kommen hinzu, sobald Übersetzungen beigetragen werden.",
    network: "Netzwerk",
    boards: "Corkboards",
    boardsDesc:
      "Optionale selbst gehostete HTTP-Boards. Füge welche hinzu, denen du vertraust; lass es leer, um auf Nostr zu setzen.",
    boardsNone: "Keine konfiguriert",
    nostrRelays: "Nostr-Relays",
    nostrRelaysDesc:
      "Relays übertragen das Schwarze Brett über ein dezentrales Netzwerk — kein Betreiber kann deine Angebote lesen oder zusammenführen. Mit einem Standardsatz vorkonfiguriert; frei bearbeitbar.",
    nostrRelaysOff: "Aus — Nostr-Transport deaktiviert",
    addUrl: "Hinzufügen",
    removeUrl: "Entfernen",
    relayInvalid: "Gib eine ws:// oder wss:// Relay-URL ein",
    boardInvalid: "Gib eine http:// oder https:// Board-URL ein",
    netSave: "Speichern & neu verbinden",
    netSaving: "Speichern & neu verbinden…",
    netSaved: "Gespeichert",
    // Fees tab — fee-bump policy (per active merchant).
    tabFees: "Gebühren",
    fees: "Gebühren-Bumping",
    feesScope: "Diese Einstellungen gelten für den aktiven Merchant.",
    feesIntro:
      "Sicherheits-/Kosten-Abwägungen für Gebühren-Bumps, keine erforderliche Einrichtung. Neue Werte gelten für künftige Bumps; bereits finanzierte Swaps behalten die Richtlinie, unter der sie finanziert wurden.",
    feeMax: "Maximale Feerate (sat/vB)",
    feeMaxHint:
      "Obergrenze für Finanzierungs-Bumps (HTLC + adaptor); Standard 500, zugleich das harte Systemmaximum. Senke sie, um die Finanzierungskosten zu deckeln. Bumps beim Einlösen und Rückerstatten ignorieren sie — nahe einer Zeitsperre zahlen sie, was nötig ist, bis zum eingesetzten Wert, sodass niemals ein Leg an einer Gebührenobergrenze verloren geht.",
    feeReservation: "Reserve für Finanzierungs-Bump (×)",
    feeReservationHint:
      "Nur Finanzierungs-Bumps (HTLC + adaptor). Zugleich das Guthaben, das die Mittelprüfung als Bump-Puffer zurücklegt, und die Obergrenze eines Finanzierungs-Bumps (dieses Vielfache seiner ursprünglichen Feerate). Höher rettet größere Gebührenspitzen, bindet aber mehr Guthaben und lehnt mehr Swaps ab. Standard 3.",
    feeSave: "Speichern",
    feeSaving: "Speichern…",
    feeSaved: "Gespeichert",
    feeReset: "Auf Standard zurücksetzen",
    coins: "Coins & Nodes",
    coinsHint: "Verbinde jeden Coin über Electrum-Server oder deine eigene Node. Der Genesis-Block wird geprüft, bevor irgendetwas gespeichert wird.",
    expert: "Expertenoptionen",
    allCoins: "Alle Coins anzeigen",
    allCoinsHint:
      "{app} blendet einige Coins aus, die die Swap-Engine unterstützt. Schalte dies ein, um auch sie einzurichten und zu handeln. Sie sind hier weniger getestet: Beginne mit kleinen Beträgen.",
    about: "Über",
    version: "Version {version}",
    updateUpToDate: "Aktuell",
    checkUpdate: "Nach Updates suchen",
    protocols: "Swap-Protokolle",
    protocolsHint:
      "Was dieser Build spricht — die Zahlen sind die Nachrichtenformat-Version des jeweiligen Protokolls (keine Rangfolge der Protokolle). Angebote mit anderer Version lassen sich ansehen, aber nicht annehmen; beide Seiten eines Swaps müssen übereinstimmen.",
    machine: "Dieser Rechner",
    machineHint:
      "Die ID dieser Installation. Wenn du dasselbe Seed auf mehr als einem Rechner betreibst, steuert jeder seine eigenen Swaps — die anderen erscheinen schreibgeschützt als \"Anderer Rechner\" im Swap-Dock, und du kannst sie hier übernehmen, falls einer ausfällt. Der Mehr-Rechner-Betrieb dient dem Failover und der Wiederherstellung, nicht dem Handeln von zwei Rechnern gleichzeitig (sie teilen sich ein Guthaben).",
    trustModel: "Wo deine Schlüssel liegen",
    trustModelBody:
      "Geheimnisse liegen in der Engine, nie in {app}. Das Merchant-Seed liegt im Datenordner der Engine (verschlüsselt oder im Klartext — deine Wahl); {app} speichert weder Seed noch Passphrase. Das Seed ist von Natur aus heiß (nur Transit-Schlüssel) — überweise nennenswerte Erlöse auf deine eigene Cold-Wallet.",
  },
  coins: {
    intro:
      "Verbinde jeden Coin über öffentliche Electrum-Server (keine Node nötig; die Wallet lebt auf deinem Pact-Seed) oder, wenn der Coin es unterstützt, über deine eigene Node und deren Wallet. Diese Wallet finanziert deine Swap-Legs und empfängt die Erlöse. Bevor irgendetwas gespeichert wird, prüft {app} den Genesis-Block, damit Mittel nie an die falsche Chain gesendet werden können. Verbindungen werden über alle deine Merchants hinweg geteilt.",
    networkBadge: "Konfiguration für das {network}-Netzwerk",
    needMerchant:
      "Verbinde zuerst einen Merchant — die Coin-Einrichtung braucht eine laufende Engine. Nutze den Merchant-Selektor oben rechts.",
    pairsTitle: "Handelspaare",
    pairsHint:
      "Paare leiten sich daraus ab, was jeder Coin kann — es gibt keine feste Liste. Ein Paar öffnet sich, sobald beide seiner Coins verbunden sind.",
    noPairs: "Keine Paare verfügbar.",
    notSetUp: "Nicht eingerichtet",
    connectedTip: "Verbunden · Tip {tip}",
    connectedPlain: "Verbunden",
    connError: "Verbindungsfehler",
    setUp: "Einrichten",
    editConnection: "Verbindung bearbeiten",
    remove: "entfernen",
    disconnectTip: "Diesen Coin trennen",
    disconnectTitle: "{coin} trennen?",
    disconnectBody: "Swaps, die ihn brauchen, sind nicht verfügbar, bis du wieder verbindest.",
    ready: "Handelsbereit",
    connectMissing: "{coins} verbinden",
    notBuildable: "Noch nicht baubar",
    // Swap-protocol chips on a pair (pact-htlc-v1 HTLC vs pact-htlc-v2 adaptor).
    protoPrivate: "Privat (Taproot)",
    protoPrivateTip: "Privater Swap (Taproot/MuSig2-Adaptor) — sieht On-Chain wie eine gewöhnliche Zahlung aus",
    protoHtlcTip: "Klassischer HTLC-Swap",
    // Coin-setup backend choices (CoinSetup).
    // CoinSetup dialog.
    setupTitle: "{coin} verbinden",
    setupIntro:
      "Wähle, wie sich {app} mit {sym} verbindet. Nichts wird gespeichert, bis die Verbindung eine Genesis-Block-Prüfung besteht — deine Mittel berühren immer nur die echte {sym}-Chain.",
    confirmationsLabel: "Bestätigungen bis final",
    confirmationsHint:
      "Wie tief eine Finanzierung oder ein Redeem auf dieser Chain sein muss, bevor ein Swap darauf reagiert — der Reorg-Sicherheitspuffer. Erlaubter Bereich {min}–{max}; lass es leer für den empfohlenen Standard ({default}), der zugleich das Maximum ist.",
    confirmationsRange: "Die Bestätigungen müssen für diesen Coin zwischen {min} und {max} liegen.",
    validateNode: "Node validieren",
    checking: "Node wird geprüft…",
    genesisOk: "Genesis stimmt überein — dies ist die richtige Chain",
    genesisDetail: "Tip-Höhe {tip} · Genesis {hash}…",
    endpointOk: "Richtiges Netzwerk — der Token und der Swap-Vertrag sind vorhanden",
    endpointDetail: "Block {tip}",
    setupIntroAccount:
      "{sym} ist ein Token: Er wird über eine öffentliche Adresse seines Netzwerks erreicht, ohne dass eine Node oder eine Wallet eingerichtet werden muss. Deine {sym}-Wallet ist eine einzige Adresse auf deinem Pact-Seed. Netzwerkgebühren werden dort in {gas} bezahlt, deshalb braucht dieselbe Adresse auch etwas {gas}. Bevor etwas gespeichert wird, wird die Adresse geprüft: Sie muss das richtige Netzwerk bedienen und den Token kennen.",
    endpointUrlsLabel: "Netzwerkadresse (eine pro Zeile)",
    endpointUrlsHelp:
      "Beginnt mit https:// (oder http:// für deine eigene Node). Füge mehrere hinzu, die von verschiedenen Betreibern stammen: Bis zu drei teilen sich die Arbeit, die übrigen sind Backups, die einspringen, wenn eine ausfällt.",
    endpointNeedUrl: "Gib mindestens eine Netzwerkadresse ein (https://…).",
    endpointBadUrl: "Eine Netzwerkadresse muss mit http:// oder https:// beginnen — erhalten: {url}",
    validateEndpoint: "Adresse prüfen",
    capContract: "Token-Vertrag",
    capContractTip:
      "{sym} wird für die Dauer eines Swaps in einem Vertrag in seinem eigenen Netzwerk gesperrt. Es wird gegen Coins gehandelt, die ihre Seite mit einem Standard-Swap absichern können.",
    connEndpointLocal: "Endpunkt (lokal)",
    connEndpointRemote: "Endpunkt (öffentlich)",
    connEndpointTip:
      "Wird über die HTTP-Adresse des Netzwerks erreicht. Die Wallet ist eine einzige Adresse auf deinem Pact-Seed.",
    genesisBad: "Abgelehnt — wird nicht gespeichert",
    errorShort: "Fehler",
    // Structured connection form (CoinSetup v2).
    rpcHostLabel: "RPC-Host",
    rpcPortLabel: "RPC-Port",
    authMethodLabel: "Authentifizierung",
    authCookie: "Cookie-Datei",
    authCookieDesc: "Liest die .cookie der Node automatisch aus ihrem Datenverzeichnis (der Standard, kein Passwort gespeichert).",
    authUserPass: "Benutzer / Passwort",
    authUserPassDesc: "rpcuser / rpcpassword aus der Konfiguration deiner Node — nötig für eine entfernte Node.",
    rpcUserLabel: "RPC-Benutzername",
    rpcPasswordLabel: "RPC-Passwort",
    datadirLabel: "Datenverzeichnis der Node",
    cookiePathNote: "Das Cookie wird aus {path} unter diesem Verzeichnis gelesen.",
    walletLabel: "Wallet-Name (optional)",
    walletPlaceholder: "die Wallet deiner Node",
    needPort: "Gib zuerst den RPC-Port ein.",
    validateFirst: "Validiere die Node vor dem Speichern.",
    savingReconnecting: "Speichern & neu verbinden…",
    connected: "{coin} verbunden",
    // Nodeless (Electrum) connection mode (epic #58).
    modeLabel: "Verbindungstyp",
    modeNode: "Deine eigene Node",
    modeNodeDesc: "Core RPC — die Wallet der Node finanziert Swaps. Maximale Souveränität.",
    modeNodeless: "Electrum",
    modeNodelessDesc:
      "Keine Node nötig: Chain-Daten kommen von Electrum-Servern, und die Wallet lebt auf deinem Pact-Seed.",
    electrumUrlsLabel: "Electrum-Server",
    electrumUrlsHelp:
      "Einer pro Zeile: tcp://host:port oder ssl://host:port. Mainnet verlangt mindestens zwei unabhängige Server, die ihre Chain-Sicht gegenseitig abgleichen.",
    electrumNeedUrl: "Gib mindestens eine Electrum-Server-URL ein (tcp:// oder ssl://).",
    electrumBadUrl: "Electrum-URLs müssen mit tcp:// oder ssl:// beginnen — erhalten: {url}",
    validateServers: "Server validieren",
    connRpcLocal: "RPC (lokal)",
    connRpcRemote: "RPC (entfernt)",
    connElectrumLocal: "Electrum (lokal)",
    connElectrumRemote: "Electrum (entfernt)",
    connRpcTip:
      "Dieser Coin spricht per RPC mit einer Node im Bitcoin-Core-Stil; die Wallet der Node finanziert die Swaps.",
    connElectrumTip:
      "Dieser Coin verbindet sich mit Electrum-Servern — ganz ohne Node. Die Wallet lebt auf deinem Pact-Seed.",
    switchHidesTitle: "Das blendet deine Pact-Seed-Wallet aus",
    switchHidesBody:
      "Deine Pact-Seed-Wallet auf diesem Coin hält noch {balance} {sym}. Beim Wechsel zu einer Node-Verbindung wird sie ausgeblendet — die Coins bleiben sicher auf deinem Seed und tauchen sofort wieder auf, sobald du zurück zu Electrum wechselst, aber bis dahin werden sie weder angezeigt noch finanzieren sie Swaps. Überlege, sie vorher woandershin zu senden.",
    switchHidesConfirm: "Trotzdem wechseln",
    // Template picker (a coin pack the engine did not load).
    unsupportedByEngine: "Nicht unterstützt",
    unsupportedByEngineTip:
      "Die Engine hat das Paket dieses Coins nicht geladen, daher kann er nicht gehandelt werden. Starte {app} nach dem Hinzufügen eines Coin-Pakets neu; bleibt er nicht unterstützt, ist das Paket ungültig.",
    // A coin from a pack the user dropped in (not shipped with the build).
    unofficial: "Inoffiziell",
    unofficialTip:
      "Dieser Coin stammt aus einem Coin-Paket, das auf diesem Computer hinzugefügt wurde, nicht aus einem mit {app} ausgelieferten. Handle ihn nur, wenn du der Quelle des Pakets vertraust.",
  },
  errors: {
    funds: "Nicht genug Coins dafür (inklusive Gebühren).",
    network: "Keine Verbindung zum Server. Prüfe dein Internet und versuche es gleich noch einmal.",
    engine: "{app} startet noch. Bitte warte kurz und versuche es erneut.",
    passphrase: "Das Passwort stimmt nicht.",
    address: "Diese Adresse ist für diesen Coin nicht gültig.",
    tooSmall: "Der Betrag ist zu klein.",
  },
  coinWizard: {
    connectAll: "Alle über Electrum verbinden",
    connectAllHint: "Kein Node nötig: verbindet jeden Coin, für den es öffentliche Server gibt.",
    connectAllFailed: "Verbindung fehlgeschlagen: {coins}",
    title: "Verbinde deine Coins",
    intro:
      "Wähle mindestens zwei Coins und verbinde jeden über Electrum-Server (keine Node nötig) oder deine eigene Node. Ein Swap braucht zwei Chains, daher wird der Handel freigeschaltet, sobald zwei Coins verbunden und live sind. Du kannst Coins später in den Einstellungen hinzufügen oder ändern.",
    progress: "{count} von {min} Coins verbunden",
    continue: "Weiter",
    live: "Live",
    nodeDown: "Nicht verbunden",
  },
  wallets: {
    degraded: "beeinträchtigt",
    degradedWalletTip: "Der Wallet-Server ist nicht erreichbar — der Kontostand kann veraltet sein; Sendungen weichen auf Backup-Server aus.",
    degradedViewsTip: "{down} von {total} Electrum-Servern sind ausgefallen — Backup-Server übernehmen.",
    intro:
      "Dies sind deine eigenen Wallets, auf deinem Pact-Seed oder in deiner eigenen Node (die, die die Engine nutzt, um Swaps zu finanzieren und Erlöse zu empfangen) — deine Schlüssel, deine Maschine. {app} hält nie deine Coins.",
    hotSeedNudge:
      "Dies ist eine Ausgabe-Wallet auf einem heißen Seed, kein Tresor — überweise nennenswerte Guthaben auf deine eigene Cold-/Core-Wallet.",
    notConnected: "Nicht verbunden",
    notConnectedBody: "Verbinde zuerst einen Merchant — die Wallet-Ansicht braucht eine laufende Engine.",
    noCoins: "Noch keine Coins eingerichtet",
    noCoinsBody: "Verbinde einen Coin unter Einstellungen → Coins, und seine Wallet erscheint hier.",
    goToCoins: "Zu Coins",
    walletName: "Wallet · {wallet}",
    walletScopedHint: "Jeder RPC für diesen Coin ist auf diese Node-Wallet beschränkt.",
    walletDefault: "Standard-Wallet (nicht beschränkt)",
    walletDefaultHint:
      "Für diesen Coin ist keine Wallet gesetzt, daher nutzen RPCs die Standard-Wallet der Node. Setze eine unter Einstellungen → Coins, um jeden Aufruf auf eine bestimmte Wallet zu beschränken.",
    balanceLabel: "{symbol}-Guthaben",
    accountSeedHint:
      "Deine {sym}-Wallet ist eine einzige Adresse, die aus deinem Pact-Seed abgeleitet wird. Stellst du den Seed wieder her, ist auch sie wieder da.",
    gasLine: "{amt} {gas} für Gebühren",
    gasTip:
      "Netzwerkgebühren für {sym} werden in {gas} von derselben Adresse bezahlt. Für einen Swap soll die Adresse etwa {need} {gas} halten; tatsächlich kostet ein Swap weit weniger.",
    gasShortTip:
      "Nicht genug {gas}, um {sym} zu handeln: Für einen Swap soll die Adresse etwa {need} {gas} für die Netzwerkgebühren halten. Sende {gas} an die Adresse dieser Wallet (Empfangen).",
    sendGas: "{gas} senden",
    receiveIntroAccount:
      "Das ist deine einzige {sym}-Adresse. Sie ändert sich nicht. Die {gas}, mit denen die Netzwerkgebühren bezahlt werden, empfängst du auf derselben Adresse.",
    accountFee: "Geschätzte Netzwerkgebühr: ~{fee} {gas}, bezahlt aus den {gas} dieser Wallet.",
    accountNoGas:
      "Diese Wallet hält zu wenig {gas}, um eine {sym}-Überweisung zu bezahlen. Lade zuerst {gas} auf.",
    accountSending: "Wird gesendet — warte auf die Bestätigung durch das Netzwerk…",
    // ---- nodeless (pact-seed bdk) wallet: send / receive / activity --------
    pactSeed: "Pact-Seed-Wallet",
    pactSeedHint:
      "Dieser Coin läuft nodeless: seine Wallet lebt auf deinem Pact-Seed, synchronisiert über Electrum-Server — keine Node nötig. Senden, Empfangen und Verlauf sind direkt hier.",
    receive: "Empfangen",
    send: "Senden",
    activity: "Aktivität",
    copy: "Kopieren",
    copied: "Kopiert",
    close: "Schließen",
    refresh: "Aktualisieren",
    receiveTitle: "{sym} empfangen",
    receiveIntro:
      "Eine frische Adresse aus deiner Pact-Seed-Wallet. Coins, die hierher gesendet werden, erscheinen im Guthaben, sobald sie bestätigt sind.",
    receiveIntroRpc:
      "Eine frische Adresse aus der Wallet deiner Node. Coins, die hierher gesendet werden, erscheinen im Guthaben, sobald sie bestätigt sind.",
    qrAlt: "QR-Code der Adresse",
    copyAddress: "Adresse kopieren",
    receiveFreshNote:
      "Jedes Mal, wenn du diesen Dialog öffnest, bekommst du eine frische Adresse. Alte Adressen funktionieren weiter — frische sind nur besser für die Privatsphäre.",
    sendTitle: "{sym} senden",
    sendIntro: "Verfügbar: {balance} {sym}.",
    sendAddressLabel: "{sym}-Adresse des Empfängers",
    sendAmountLabel: "Betrag",
    sendMax: "Max",
    sendAllNote: "Es wird alles gesendet — die Netzwerkgebühr geht von diesem Betrag ab.",
    sendNeedAddress: "Gib die Empfängeradresse ein.",
    sendNeedAmount: "Gib einen Betrag ein.",
    sendNeedFee: "Wähle eine Gebührenrate.",
    sendOverBalance: "Mehr als das verfügbare Guthaben (inklusive der geschätzten Gebühr).",
    feeLabel: "Netzwerkgebühr — kommt zum Betrag dazu",
    fee_slow: "Langsam",
    fee_normal: "Normal",
    fee_fast: "Schnell",
    fee_custom: "Eigene",
    feeRate: "{rate} sat/vB",
    feeNoEstimate: "keine Daten",
    feeNoEstimatesNote:
      "Gerade keine Live-Gebührenschätzungen — der Gebührenmarkt ist womöglich leer. Setze eine eigene Rate.",
    feeCustomLabel: "Eigene Rate (sat/vB)",
    feeCustomMin: "Mindestens {min} sat/vB.",
    sendFeePreview: "Geschätzte Netzwerkgebühr: ~{fee} {sym} für eine typische Transaktion.",
    sendReview: "Prüfen",
    sendBack: "Zurück",
    sendConfirmTitle: "Senden bestätigen ({sym})",
    sendConfirmRecipient: "Empfänger",
    sendConfirmAmount: "Betrag",
    sendConfirmFee: "Netzwerkgebühr (geschätzt)",
    sendConfirmFeeValue: "~{fee} {sym} ({rate} sat/vB)",
    sendConfirmTotal: "Gesamt (ca.)",
    sendIrreversible:
      "Transaktionen sind unumkehrbar. Prüfe die Adresse doppelt — Coins an eine falsche Adresse sind verloren.",
    sendBroadcast: "Gesendet — {txid}… ist unterwegs ({sym}).",
    sendConfirm: "Senden",
    activityTitle: "{sym}-Aktivität",
    activityEmpty: "Noch nichts — empfange Coins oder schließe einen Swap ab, dann erscheint es hier.",
    activityWhen: "Wann",
    activityDirection: "Richtung",
    activityAmount: "Betrag ({sym})",
    activityFee: "Gebühr",
    activityConfs: "Bestät.",
    activityTxid: "Transaktion",
    activityPending: "ausstehend",
    activitySent: "Gesendet",
    activityReceived: "Empfangen",
    bump: "Anheben",
    bumpHint: "Zahle eine höhere Gebühr, damit diese ausstehende Transaktion schneller bestätigt wird (RBF).",
    bumpTitle: "Gebühr erhöhen ({sym})",
    bumpIntro:
      "Ersetze diese ausstehende Transaktion durch eine mit höherer Gebühr (RBF). Aktuell zahlt sie ~{rate} sat/vB.",
    bumpNeedHigher: "Wähle eine Rate über den aktuellen ~{rate} sat/vB.",
    bumpBroadcast: "Gebühr erhöht — Ersatz {txid}… ist unterwegs ({sym}).",
    bumpConfirm: "Gebühr erhöhen",
  },
  corkboard: {
    noBoardTitle: "Kein Corkboard verbunden",
    noBoardBody:
      "Ein Corkboard ist ein gemeinsames Schwarzes Brett, an das Maker Angebote pinnen. Es führt nie Trades zusammen und hält keine Coins — richte {app} auf eins, dem du vertraust, um zu stöbern und einzustellen.",
    noPairs: "Keine Paare verfügbar",
    board: "Corkboard",
    boardSettings: "In den Einstellungen konfigurieren",
    filterAll: "Alle",
    filterMine: "Meine",
    allPairs: "Alle Paare",
    wireMismatchTip:
      "Dieses Angebot stammt von einer inkompatiblen {app}-Version — einer von euch muss aktualisieren, bevor ihr handeln könnt.",
    allPairsTip:
      "Durchstöbere jedes Paar auf dem Board, auch mit Coins, die du nicht eingerichtet hast — diese Angebote kannst du nur ansehen, bis du den Coin verbindest.",
    noOffers: "Derzeit keine Angebote, die du annehmen kannst",
    noOffersBody:
      "Angebote erscheinen hier, sobald ein Maker eins für ein von dir eingerichtetes Paar einstellt. Du kannst auch eigene einstellen.",
    yourOffer: "dein Angebot",
    offerStaged: "wird eingestellt…",
    offerStagedTip:
      "Von diesem Gerät eingestellt und wartet auf Rückbestätigung von einem Relay. Es wirbt; es wird live, sobald ein Relay es zurückspielt.",
    take: "Angebot annehmen",
    legDown: "Ein Coin dieses Paares ist nicht verbunden — prüfe ihn unter Einstellungen → Coins, bevor du annimmst.",
    withdraw: "Zurückziehen",
    withdrawTip: "Sofort zurückziehen — ein Angebot sperrt nie Mittel",
    safetyRefund: "Sicherheits-Erstattung",
    safetyRefundTip:
      "Wenn der Swap stockt, erstatten beide Seiten automatisch — das Leg des Takers entsperrt sich zuerst, deins etwas später. Niemand bleibt stecken.",
    activeTitle: "Deine aktiven Swaps",
    states: {
      takenByUs: "von dir angenommen",
      revoked: "zurückgezogen",
      expired: "abgelaufen",
    },
    // Two-sided order-book view of the Corkboard. Bids = makers giving the
    // quote coin to get the base; asks = the reverse. The ladder is a way to
    // READ the board — it never matches or prioritises (load-bearing).
    book: {
      bids: "Gebote",
      asks: "Briefe",
      bidsHint: "wollen {base} · zahlen {quote}",
      asksHint: "verkaufen {base} · für {quote}",
      price: "Preis",
      size: "Größe",
      noBids: "Keine Gebote",
      noAsks: "Keine Briefe",
      spread: "Spread {pct}",
      spreadOneSided: "Einseitig",
      crossed: "gekreuzt",
      crossedTip: "Höchstes Gebot ≥ niedrigster Brief. Das Board führt nie automatisch zusammen, daher liegen diese sich überschneidenden Angebote einfach da — nimm eine der beiden Seiten an.",
      mid: "Mitte {price}",
      levelOffers: "{count} Angebot(e) zu diesem Preis — wähle eines zum Annehmen",
      depthTip: "Insgesamt {sym} im Angebot zu diesem Preis über {count} Anzeige(n).",
      selectLevel: "Wähle oben ein Preisniveau, um die Angebote dort zu sehen.",
      paneHeader: "{size} {base} @ {price} {unit}",
      denomTip: "Anzeigeeinheit für {coin}-Beträge",
      showMore: "{count} weitere anzeigen",
      showLess: "Top {count} anzeigen",
    },
  },
  relays: {
    title: "Netzwerk",
    tabNostr: "Nostr",
    endpointsSubtitle:
      "Netzwerkadressen für {coin}: Bis zu drei tragen den Verkehr, die übrigen sind Backups. Der Zustand wird nur aus echtem Verkehr beobachtet; ein Backup wird erst kontaktiert, wenn es gebraucht wird.",
    serversSubtitle: "Electrum-Server für {coin} — der Wallet-Server, die aktiven Views und kalte Backups. Der Zustand wird nur aus echtem Verkehr beobachtet; Standby-Server werden nie kontaktiert, bis sie befördert werden.",
    healthyCount: "{healthy} / {total} gesund",
    roleWallet: "Wallet",
    roleView: "View",
    roleStandby: "Standby",
    stateHealthy: "gesund",
    stateDown: "ausgefallen",
    stateUntested: "ungetestet",
    retryIn: "erneut in {secs}s",
    serverTip: "{requests} Anfragen · {failures} Fehler",
    serverErr: "letzter Fehler: {error}",
    noServers: "Für diesen Coin sind keine Electrum-Server konfiguriert.",
    subtitle: "Live-Konnektivität zu deinen Nostr-Relays — das Netzwerk, über das deine Angebote und Annahmen laufen. Füge Relays unter Einstellungen → Netzwerk hinzu oder entferne sie.",
    connectedCount: "{up} / {total} verbunden",
    refresh: "Aktualisieren",
    ms: "{ms} ms",
    up: "online",
    down: "offline",
    statsTip: "{success}/{attempts} erfolgreiche Verbindungen · ↓{down} ↑{up}",
    none: "Keine Relays konfiguriert",
    noneBody: "Füge unter Einstellungen → Netzwerk ein Nostr-Relay hinzu, um Angebote über das Netzwerk zu veröffentlichen und zu empfangen.",
    goToNetwork: "Zu den Einstellungen",
    notConnected: "Nicht verbunden",
    notConnectedBody: "Die Relay-Ansicht braucht eine laufende Engine — verbinde zuerst einen Merchant.",
  },
  swaps: {
    maker: "Maker",
    taker: "Taker",
    title: "Swaps",
    hint: "Dein vollständiges Verzeichnis — laufende Swaps oben, abgeschlossene Trades darunter. Du kannst auch von der Corkboard aus auf laufende Swaps einwirken.",
    activeTitle: "Laufend",
    historyTitle: "Historie",
    none: "Noch keine Swaps — nimm ein Angebot auf der Corkboard an.",
    // Active-swaps dock action buttons + the refund-time label.
    cancel: "abbrechen",
    dump: "Logs ausgeben",
    dumpHint: "Kopiere ein geheimnisfreies Diagnose-Paket (Status + Log-Zeilen) für diesen Swap, um es den Entwicklern zu schicken.",
    dumpCopied: "Diagnose kopiert — an die Entwickler schicken.",
    dumpFailed: "Das Diagnose-Paket konnte nicht kopiert werden.",
    refundAt: "Erstattung {when}",
    // Confirm dialogs for acting on a live swap (ActiveSwaps).
    cancelTitle: "Diesen Swap abbrechen?",
    cancelConfirm: "Swap abbrechen",
    cancelKeep: "Behalten",
    // Abort reason recorded on the swap when cancelled from Satchel.
    cancelReason: "in {app} abgebrochen",
    cancelBody:
      "Dies bricht den Swap ab, bevor du finanziert hast. Noch ist nichts von dir gesperrt, du verlierst also nichts — das Angebot wird nur nicht abgeschlossen.",
    foreignGroup: "Anderer Rechner · {machine}",
    takeover: "Übernehmen",
    takeoverHint:
      "Beginne hier, die Swaps dieses Rechners zu steuern. Tu das nur, wenn jener Rechner gestoppt ist.",
    takeoverTitle: "Swaps von {machine} übernehmen?",
    takeoverBody:
      "Nur wenn {machine} gestoppt ist. Dieser Rechner beginnt, alle seine laufenden Swaps zu steuern. Wenn zwei Rechner denselben Swap gleichzeitig steuern, können sie deine Gelder doppelt ausgeben und Geld verlieren.",
    takeoverPrefundNote:
      "Swaps, in denen noch nichts hinterlegt ist, laufen nur weiter, wenn diese Wallet sicherstellen kann, dass ihre Finanzierung gefahrlos gesendet werden kann; andernfalls enden sie wenige Minuten nach der Übernahme mit einem sauberen Abbruch. In beiden Fällen ist kein Geld in Gefahr.",
    takeoverConfirm: "Jener Rechner ist gestoppt — übernehmen",
    takeoverCancel: "Abbrechen",
    col: {
      swap: "Swap",
      role: "Rolle",
      state: "Status",
      amounts: "gibt → erhält",
      when: "wann",
      finalTx: "finale Tx",
    },
    // Expandable per-leg on-chain detail (the audit trail). We show both
    // funding txs + OUR settlement; never the counterparty's settlement or the
    // swap secret.
    audit: {
      toggle: "On-Chain-Details anzeigen",
      title: "On-Chain-Details",
      youLocked: "du hast gesperrt",
      theyLocked: "sie haben gesperrt",
      funding: "Finanzierung",
      contract: "Swap-Vertrag",
      received: "Empfangen",
      refunded: "Erstattet",
      pending: "noch nicht On-Chain",
      copy: "Transaktions-ID kopieren",
      copied: "Transaktions-ID kopiert",
    },
  },
  fees: {
    title: "Vorschau der Netzwerkkosten",
    estimated: "geschätzt",
    provisionalNote: "Dieser pactd-Build stellt noch keine Gebührenschätzung bereit.",
    summary: "Ein Swap besteht aus 2 On-Chain-Transaktionen, die du bezahlst: Finanzierung auf der Geben-Chain, Redeem auf der Erhalten-Chain.",
    fallbackTip: "Eine Node war nicht erreichbar, daher wurde eine konservative Standard-Feerate verwendet — betrachte diese als Schätzung.",
    ifItStalls: "(falls er stockt)",
    total: "Gebühren gesamt: ca. {give} + {get}",
    details: "Details anzeigen",
    hideDetails: "Details ausblenden",
    accountSide: "{sym} · bezahlt in {coin}",
  },
  funds: {
    checking: "Guthaben wird geprüft…",
    insufficient:
      "Nicht genug {sym}, um diesen Swap zu finanzieren — benötigt ~{need} {sym} (Betrag + Finanzierungsgebühr), Wallet hat {have} {sym}.",
    gasNote:
      "Netzwerkgebühren auf der {sym}-Seite werden in {gas} aus deiner Wallet bezahlt (sie hält {have} {gas}).",
    gasShort:
      "Nicht genug {gas}, um {sym} zu handeln: Für einen Swap soll deine Wallet etwa {need} {gas} für die Netzwerkgebühren halten, sie hält aber {have} {gas}. Sende zuerst {gas} an deine {sym}-Adresse.",
  },
  wizard: {
    back: "Zurück",
    continue: "Weiter",
  },
  // Revive-offers dialog (revoke-on-open): on restart the engine firmly
  // de-lists any offers left live; this dialog offers them back as fresh posts.
  revive: {
    title: "Angebote wieder einstellen?",
    intro: "Diese Angebote wurden beim Schließen der App vom Brett genommen. Die Preise können veraltet sein — beim Wiederbeleben werden sie zu denselben Konditionen als frische Angebote neu eingestellt; beim Verwerfen bleiben sie zurückgezogen.",
    timelocks: "Timelocks {t1} Std./{t2} Std.",
    reviveAll: "Alle wieder einstellen",
    revive: "Wieder einstellen",
    dismiss: "Verwerfen",
    close: "Schließen",
  },
  // UI-4 docked activity log.
  log: {
    takeoverRefundOnly: "Übernahme {id}: die Auszahlungs-Wallet ist nicht auf dieser Maschine — vorerst nur Rückerstattung; verbinde die besitzende Wallet, um den Swap abzuschließen",
    title: "Aktivität",
    empty: "— Aktivitätsprotokoll —",
    count: "{count} Zeilen",
    collapse: "Protokoll einklappen",
    expand: "Protokoll ausklappen",
    // Activity-log lines emitted by the frontend. `{err}` carries a raw engine
    // message (itself not translated — it comes from pactd over the wire).
    noTauri: "läuft nicht innerhalb von {app} — diese Oberfläche braucht die Tauri-Brücke",
    startupError: "Start: {err}",
    notConnected: "nicht verbunden: {err}",
    connected: "verbunden mit pactd {version}",
    listcoinsError: "listcoins: {err}",
    switchedMerchant: "zu Merchant {id} gewechselt",
    renamedMerchant: "Merchant umbenannt in {name}",
    renameMerchantError: "Merchant umbenennen: {err}",
    switchMerchantError: "Merchant wechseln: {err}",
    loadMerchantError: "Merchant laden: {err}",
    merchantCreated: "Merchant {id} erstellt",
    merchantReady: "Merchant bereit",
    actionOk: "{action} {id}: ok",
    actionError: "{action} {id}: {err}",
    diagCopied: "Diagnose für {id} kopiert ({count} Log-Zeilen) — an die Entwickler schicken",
    dumpError: "Dump {id}: {err}",
    coinDisconnected: "{coin} getrennt",
    removeCoinError: "Coin entfernen: {err}",
    tookOffer: "Angebot {id} angenommen — es erscheint nun unten in deinen aktiven Swaps",
    takeError: "Annahme: {err}",
    offerWithdrawn: "Angebot {id} zurückgezogen",
    withdrawError: "Zurückziehen: {err}",
    postedOffer: "Angebot {id} eingestellt — jederzeit zurückziehbar; nichts ist gesperrt",
    postOfferError: "Angebot einstellen: {err}",
    offerRevived: "Angebot {old} als frisches Angebot {id} neu eingestellt",
    reviveError: "Angebot {id} wieder einstellen: {err}",
    offerDismissed: "Angebot {id} verworfen — bleibt zurückgezogen",
    offerDismissedDeadPair: "Angebot {id} verworfen — sein Paar ist nicht mehr eingerichtet",
    dismissError: "Angebot {id} verwerfen: {err}",
    createdSlip: "einen privaten Angebots-Slip erstellt — schicke ihn deinem Freund",
    tookPrivateOffer: "privates Angebot {id} angenommen — es erscheint nun in deinen aktiven Swaps",
    cancelledPrivateOffer: "privates Angebot {id} abgebrochen",
    cancelError: "Abbruch: {err}",
    noticeboardUpdated: "Schwarzes Brett aktualisiert",
    feePolicyUpdated: "Gebührenrichtlinie aktualisiert",
  },
  // Relative-time + freshness prose from format.ts (rendered via the tr() mirror,
  // since those are pure non-component helpers). Unit letters stay inside the
  // template so a translation owns the whole phrase.
  format: {
    ageUnknown: "Alter unbekannt",
    justNow: "gerade eben",
    minutesAgo: "vor {n} Min.",
    hoursAgo: "vor {n} Std.",
    daysAgo: "vor {n} Tg.",
    expiryNow: "jetzt",
    expirySoon: "bald",
    inMinutes: "in ~{n} Min.",
    inHours: "in ~{n} Std.",
    inDays: "in ~{n} Tg.",
    posted: "eingestellt {age}",
    expires: "läuft ab {time}",
  },
  // Plain-language swap story per (role, state) — the honest "who is exposed
  // when" framing shown on every active swap. {a}/{b} are coin tickers; {t1}/{t2}
  // are local refund times. Rendered via tr() (narrate() is a pure helper).
  narrate: {
    locking: "Deine {coin} werden gesperrt — die Sperr-Transaktion geht gerade raus. Ab hier schützen dich die Timelocks; Abbrechen ist nicht mehr das Sicherheitsnetz.",
    awaitingOurLock: "Als Nächstes sperrt deine Seite {coin} — die Maschine, die diesen Swap steuert, sendet sie.",
    finalizing: "Du hast deine {got} beansprucht — finale Bestätigungen. Lass die App offen, bis es vergraben ist; deine {gave} bleiben bis dahin geschützt.",
    initiating:
      "Annahme gesendet — Warten darauf, dass der Maker den Swap startet. Noch ist nichts gesperrt; er bricht von selbst ab, wenn er nicht antwortet.",
    created: "Angebot gesendet — Warten darauf, dass die andere Seite zustimmt. Nichts ist festgelegt.",
    acceptedMaker: "Bedingungen vereinbart. Als Nächstes: sperre deine {a}. Bis du finanzierst, kannst du frei abbrechen.",
    acceptedTaker: "Bedingungen vereinbart. Die andere Seite sperrt ihre {a} zuerst — du sendest nie zuerst.",
    signedMaker:
      "Beide Seiten haben signiert und deine {a} sind gesperrt. Dein Daemon beansprucht die {b} automatisch, sobald die andere Seite sperrt und bestätigt. Falls etwas stockt, kommen deine {a} um {t1} zurück.",
    signedTaker:
      "Beide Seiten haben signiert. Sobald ihre {a} bestätigt sind, sperrt dein Daemon deine {b} und beansprucht dann automatisch die {a}. Sobald deine {b} gesperrt sind, kommen sie um {t2} zurück, falls etwas stockt.",
    fundedAMaker:
      "Deine {a} sind gesperrt. Warten darauf, dass die andere Seite ihre {b} sperrt. Falls sie es nie tut, kommen deine {a} automatisch um {t1} zurück.",
    fundedATaker:
      "Ihre {a} sind gesperrt und verifiziert. Als Nächstes: sperre deine {b}. Sicherheitsnetz: automatische Erstattung um {t2}, falls etwas stockt.",
    fundedBMaker: "Beide gesperrt. Dein Daemon beansprucht die {b}, sobald sie sicher bestätigt ist.",
    fundedBTaker: "Beide gesperrt. Dein Daemon beansprucht die {a}, sobald die andere Seite ihre {b} nimmt.",
    completed: "Swap abgeschlossen — die {coin} sind in deiner Wallet.",
    refunded: "Der Swap wurde nicht abgeschlossen, daher kamen deine {coin} automatisch zurück. Außer Gebühren nichts verloren.",
    aborted: "Abgebrochen, bevor Geld geflossen ist.",
  },
  progress: {
    awaitingLock: "Warten auf deren Sperre",
    awaitingOurLock: "Warten auf deine Sperre",
    awaitingClaim: "Warten auf deren Einlösung",
    theirLock: "Deren Sperre wird bestätigt",
    ourLock: "Deine Sperre wird bestätigt",
    securing: "Sichere deine {coin}",
    funding: "Sperre deine {coin} — Wallet entsperren, falls es hängt",
    blocks: "+{n} Blöcke",
    feeBumped: "Gebühr erhöht",
    reorg: "Reorg erkannt — wird erneut geprüft",
  },
  // Desktop notifications + tray (issue #55). Notification bodies reuse the
  // narrate.* story lines; these are the titles, the Settings toggles, and the
  // tray tooltip/menu labels (pushed to Rust, which owns no copy of its own).
  notify: {
    tab: "Benachrichtigungen",
    section: "Desktop-Benachrichtigungen",
    intro:
      "Swaps dauern eine Weile und laufen von allein — erhalte eine Betriebssystem-Benachrichtigung, wenn einer einen Meilenstein erreicht, während {app} im Hintergrund ist. Solange du auf das Fenster schaust, wird nichts ausgelöst.",
    master: "Benachrichtigungen aktivieren",
    masterHint: "Hauptschalter — schaltet jede Benachrichtigung unten ein oder aus.",
    evStarted: "Swap gestartet",
    evStartedHint: "Jemand hat dein Angebot angenommen, oder ein Maker hat deine Annahme akzeptiert.",
    evLocks: "Sperren bestätigt",
    evLocksHint: "Die Sperre eines Legs wurde on-chain bestätigt — deine, deren, dann beide gesperrt.",
    evCompleted: "Swap abgeschlossen",
    evCompletedHint: "Der Swap ist fertig und die Coins sind in deiner Wallet angekommen.",
    evFailed: "Swap erstattet oder abgebrochen",
    evFailedHint: "Ein Swap wurde rückabgewickelt — nach einem Stillstand erstattet oder abgebrochen.",
    evReorg: "Reorg-Warnungen",
    evReorgHint: "Eine Chain-Reorganisation hat einen deiner laufenden Swaps berührt — wird erneut geprüft.",
    test: "Testbenachrichtigung senden",
    testTitle: "{app}",
    testBody: "Benachrichtigungen funktionieren.",
    denied:
      "Das Betriebssystem blockiert Benachrichtigungen — erlaube {app} in den Benachrichtigungseinstellungen deines Systems.",
    testSent:
      "Ans Betriebssystem übergeben. Falls keine Benachrichtigung erschien: Bei Entwicklungs-Builds (nicht paketiert) wird sie oft unterdrückt — Windows zeigt Benachrichtigungen zuverlässig nur für installierte Apps. Das installierte {app} benachrichtigt normal; prüfe auch „Bitte nicht stören“ und die Benachrichtigungseinstellungen.",
    titleStarted: "Swap gestartet",
    titleLocks: "Swap-Update",
    titleCompleted: "Swap abgeschlossen",
    titleFailed: "Swap nicht abgeschlossen",
    titleReorg: "Reorg-Warnung",
    reorgBody: "{coin}: Chain-Reorganisation erkannt — Bestätigungen werden erneut geprüft.",
    trayNone: "{app} — keine laufenden Swaps",
    trayOne: "{app} — 1 laufender Swap",
    trayMany: "{app} — {count} laufende Swaps",
    trayOpen: "{app} öffnen",
    trayQuit: "Beenden",
  },
  exit: {
    // Exit-gate dialog (fund safety, C6). The engine manages alone, so "keep
    // running" detaches it (it keeps watching timelocks + servicing offers).
    liveTitle: "Ein Swap läuft",
    liveBodyOne:
      "1 Swap läuft gerade. Er wird durch On-Chain-Timelocks gesteuert — die Engine muss weiterlaufen, um vor der Frist zu redeemen oder zu erstatten.",
    liveBodyMany:
      "{count} Swaps laufen gerade. Sie werden durch On-Chain-Timelocks gesteuert — die Engine muss weiterlaufen, um vor der Frist zu redeemen oder zu erstatten.",
    keepRunningExplain:
      "Das Schließen des Fensters lässt die Engine im Hintergrund weiterlaufen, sodass sie den Swap headless abschließt. Du kannst {app} jederzeit wieder öffnen, um nachzusehen.",
    forceQuitWarn: "Ein erzwungenes Beenden jetzt stoppt die Engine und kann Mittel verlieren.",
    // {word} is the confirm word below; a translation may localize both together.
    typeToConfirm: "Um trotzdem zu erzwingen, tippe unten {word} ein.",
    confirmWord: "QUIT",
    keepRunning: "Weiterlaufen lassen, Fenster schließen",
    keepWithdraw: "Weiterlaufen lassen + Angebote zurückziehen",
    keepLeaveOffers: "Weiterlaufen lassen, Angebote stehen lassen",
    forceQuit: "Beenden erzwingen",
    offersTitle: "Du hast Angebote eingestellt",
    offersBodyOne:
      "1 Angebot von dir steht noch auf dem Corkboard. Angebote sperren nichts, aber wenn du es stehen lässt, können Gegenparteien es weiterhin annehmen, während {app} geschlossen ist — die Engine bedient die Annahme.",
    offersBodyMany:
      "{count} Angebote von dir stehen noch auf dem Corkboard. Angebote sperren nichts, aber wenn du sie stehen lässt, können Gegenparteien sie weiterhin annehmen, während {app} geschlossen ist — die Engine bedient die Annahmen.",
    withdrawExit: "Alle zurückziehen & beenden",
    handoffFailed:
      "Die Engine konnte nicht im Hintergrund weiterlaufen: {err}. {app} bleibt geöffnet und die Engine überwacht deine Swaps weiter — behebe das Problem und versuche es erneut.",
  },
  unlock: {
    title: "Merchant entsperren",
    body:
      "Das Seed dieses Merchants ist verschlüsselt. Gib seine Passphrase ein, um ihn für diese Sitzung zu entsperren — {app} hält sie nur im Speicher und vergisst sie beim Beenden.",
    switchMerchant: "Merchant wechseln",
    unlock: "Entsperren",
  },
  // Manual Cashrate (issue #56) — display-only "~Cash" equivalents derived from
  // user-entered per-coin anchors. Currency-NEUTRAL on purpose: the user thinks
  // in whatever money they think in (EUR, USD, RMB, …) and Satchel never names
  // it. Deliberately manual: BTCX is unlisted so no feed could price it, and
  // Satchel makes no external calls. The rate entry lives in the sidebar.
  fx: {
    cashrate: "Cashrate ({sym})",
    cashrateTip:
      "Was 1 {sym} in deinem eigenen Geld für dich wert ist — EUR, USD, RMB, worin auch immer du denkst. Jede ~Cash-Angabe leitet sich aus deinen Kursen ab, pro Coin gemerkt. Nur zur Anzeige — {app} ruft nie Preise ab.",
    cashrateNoContext:
      "Hier ausgegraut — der Kurs bindet sich an das Paar, das du gerade ansiehst. Öffne das Corkboard oder ein Angebotsformular, um den Kurs für dessen Quote-Coin zu setzen.",
    cashUnit: "~Cash",
    refTip:
      "Zu deiner eigenen Cashrate — deine Referenz, kein Marktpreis. Beide Legs eines Angebots sind zu seinem eigenen Preis gleich viel wert. Setze Kurse über den Chip im Header.",
  },
  common: {
    cancel: "Abbrechen",
    confirm: "Bestätigen",
    save: "Speichern",
    done: "Fertig",
    later: "Später",
    retry: "Verbindung erneut versuchen",
  },
  serverSync: {
    resetDefaults: "Auf Standard zurücksetzen",
    resetConfirm:
      "Die Electrum-Server dieses Coins durch die mitgelieferten Standards ersetzen? Alle Änderungen, die du an der Liste vorgenommen hast, werden verworfen.",
  },
};
