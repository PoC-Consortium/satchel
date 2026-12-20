# FAQ

Short answers; follow the links for depth.

**Are there any fees?**
No platform fees — `platform_fee_sat` is hard-wired to 0. You pay only the on-chain mining fees for your own swap transactions.

**Who holds my coins during a swap?**
You do. The engine holds your seed and keys locally, signs everything itself, and auto-refunds via a timelock if the counterparty walks. No board, relay, or counterparty ever custodies your funds. See [Security Model](Security-Model).

**Can I just look at the board without setting up coins?**
Yes — with **zero coins configured** you land straight in the app and the Corkboard shows the whole live board (every pair of the coins Satchel shows, automatically). Posting, taking, and funding stay gated until you connect **two live coins**: the post/slip screens prompt you to set up two coins, and a **Take** button is disabled until both of that pair's coins are live. See [Configuring Coins](Configuring-Coins). Once you have coins connected, the Corkboard's **All pairs** toggle widens the view to every pair of the coins Satchel shows, including coins you haven't set up — view-only until you connect them.

**What languages does Satchel support?**
26 — switch any time from the globe-icon picker in the header, including during first-run onboarding.

**Do I have to bump fees on a stuck swap transaction?**
No. Fee-bumping is automatic market-tracking: the engine bumps stuck swap transactions toward the live market feerate, capped so you never pay more in fees than the amount being claimed. There is no manual step setting; the Fees page only holds the optional ceiling and reservation. See [Security Model](Security-Model).

**Do I need to run my own nodes?**
No — per coin you choose **your own node** (RPC; the node's wallet funds swaps) or **Electrum servers** (no node: chain data from the servers, the wallet on your Pact seed; mainnet requires ≥ 2 independent servers as cross-checking views). The **Connect all via Electrum** button in the first-run coin dialog sets up every coin Satchel shows (BTCX, BTC, LTC) on its shipped servers in one go. You still need **at least two coins live** before Satchel lets you trade. See [Configuring Coins](Configuring-Coins).

**Can I run the same seed on more than one machine?**
Yes, safely — it's built for **failover and recovery**, not trading from two machines at once. Each machine independently drives only the swaps it started; the others show those swaps read-only in the swaps dock under an **"Another machine"** group, tagged with that machine's short id (shown in **Settings → About → This machine**). A machine never touches another's in-flight swaps, and two machines can never reuse the same swap secrets — each install gets its own private key-derivation scope, so a swap on one machine can't be double-funded or stolen from another. If a machine dies, open its group and click **Take over** — after confirming it's really stopped — and this machine drives its swaps to completion or refund. Take-over never skips a swap: a Private/v2 swap whose payout wallet this machine doesn't control — or can't positively prove it controls — is adopted anyway, with a refund-only notice in the activity log, but **refund-only** — completing it would pay the other machine, so this machine rides it to its timelock refund, which pays an address it owns (all v1 swaps and seed-derived v2 swaps adopt fully). The check repeats on every scheduler pass, so attaching the owning wallet later re-enables normal completion without another take-over. Swaps with nothing locked yet are also safe to take over: the confirm dialog says so honestly — they continue only if this wallet can positively verify their funding is safe to send, and otherwise end in a clean abort about 15 minutes after take-over; no funds are at risk either way. The hand-off also works in reverse: a machine restarted after another same-seed machine settled its swaps reconciles each one against the chain before acting — once per start, with zero re-broadcasts — so a returning owner sees those swaps close out at their true final state instead of lingering or attempting a doomed refund. This holds even for a coin backed only by your own node (no address index): when the engine knows which output funded a leg, it scans full blocks to prove the leg was already spent — so a swap another machine settled never imports as a ghost row, a stuck taken-over swap heals itself on the next restart, and an "Another machine" row is cleared only once its settlement is confirmed at depth. Recovery works from the seed alone: reinstall, import your recovery phrase, and your in-flight swaps come back from the encrypted relay snapshots — a fresh install is a new machine, so they appear under "Another machine" (the old install's) and one **Take over** puts this machine in charge of them. Because both machines share one seed they share **one wallet balance** — running two active traders doesn't give you double the liquidity, and a standby machine may show a slightly stale balance until it rescans. Withdrawals and receives work on every machine at all times.

**Satchel says it can't unlock my seed anymore — what now?**
The no-passphrase seed is wrapped under a key in the OS keystore (Windows/macOS), and that key doesn't travel: if the data folder was moved to a new machine or the keychain was reset, the stored seed can't be decrypted. Satchel detects this at startup and opens a guided re-import — re-enter your recovery phrase and it's set up again on this machine. Funds and swaps are not affected; any of this machine's own in-flight swaps reappear under **"Another machine"** (recovered after re-import) and need one **Take over**. See [Security Model](Security-Model).

**What happens when two different releases meet?**
Every offer and handshake message carries its protocol's **wire epoch** (currently v1 = 2, v2 = 3). An offer posted by a release with a different epoch, or with a protocol this build does not speak, is not shown on your board at all; a mixed-version take or handshake is refused up-front with a clear reason. Nothing fails mid-swap, and a swap already past the handshake finishes on the version that made it.

**Can v1.0.1 and v1.1.0 trade with each other?**
Yes — Satchel shows **BTCX, BTC and LTC** in both versions, and v1.1.0 leaves the wire unchanged (epochs v1 = 2, v2 = 3), so the two trade every Satchel pair with each other. The v1.1.0 engine additionally ships Dogecoin and Pepecoin, which Satchel hides by default (see the next question); trading them needs v1.1.0 or later on both sides: v1.0.1 does not know those coins, and an offer or handshake without a coin fingerprint is accepted only for the three older coins.

**Why don't I see Dogecoin or Pepecoin in Satchel?**
Because Satchel hides them by default. The engine ships five coin packs, and which of them a face shows from the start is its brand's choice (the `coins` list in its `brand.json`); the Satchel brand lists only `btcx`, `btc` and `ltc`. Until you change that, the two hidden coins are absent from coin setup, the first-run dialog (including **Connect all via Electrum**), the wallets, the pair list and the Corkboard. To switch them on, open **Settings → Coins**, go to the **Expert options** card at the bottom and turn on **Show all coins**. No restart is needed, and switching it off hides them again (a coin you had connected stays configured in the engine). They are less tested in Satchel, so start with small amounts. Dropping in a pack named `doge` or `pep` is not the way: a user pack can never replace a shipped coin. See [Adding Coins and Brands](Adding-Coins-and-Brands).

**Why is there no own-node option for Dogecoin or Pepecoin?**
Their nodes are Bitcoin Core 0.14 forks whose RPC lacks what the node-wallet connection needs, so these two coins are reached through Electrum servers only and the wallet lives on the Pact seed (a BIP-44 wallet with base58 addresses). They have no SegWit or Taproot either, so their swaps are Standard (HTLC) only. In Satchel you meet this once **Show all coins** is on.

**I saw another app that looks like Satchel under a different name — is that a different network?**
No. The app can be built under another **brand**: its own name, colours, data folder, interface wording and default choice of which shipped coins to show (so another face may show Dogecoin or Pepecoin from the start, which Satchel hides by default). The swap engine inside is the same and carries no brand, and a brand cannot change relays, board ids, wire epochs or coin definitions — so every face trades on one network with all the others. Two faces can be installed side by side; each has its own seed, wallets and engine. See [Adding Coins and Brands](Adding-Coins-and-Brands).

**Does this run on mainnet?**
Yes. Both v1 (HTLC) and v2 (Taproot/MuSig2 adaptor) run on mainnet, reviewed. You alone hold your keys — safeguard your recovery phrase.

**Which coins are supported?**
Satchel shows three by default: **BTCX**, **BTC** and **LTC**, tradeable in any combination (three pairs). The engine ships five coin packs — those three plus **DOGE** and **PEP** (Pepecoin), which swap as classic HTLCs and connect through Electrum servers only; Satchel hides these two by default; switch on **Show all coins** under **Settings → Coins → Expert options** to set them up and trade them. More coins can be added as coin packs without recompiling — see [Configuring Coins](Configuring-Coins).

**What are the default ports?**
`pactd` JSON-RPC listens on **127.0.0.1:9737**; a Corkboard listens on **127.0.0.1:9780** by default. The RPC is loopback-only and refuses non-loopback addresses.

**Is my activity private?**
Coordination messages are sealed to the recipient (`PACTSEALED1`; gift-wrapped on Nostr), so boards and relays see only ciphertext. **Offers themselves are public and signed** by design. There is no plaintext downgrade. See [Transports](Transports).

**How do I add a coin?**
Drop a coin pack (a folder with a `coin.toml` and an icon) into the `coins` folder next to `satchel.json` and restart — no recompile. It loads as an **Unofficial** coin; Satchel reads the pack for connection defaults and the engine reads it for chain facts. You can only trade it with someone who added the same pack: the coin fingerprints must match. Walkthrough in [Adding Coins and Brands](Adding-Coins-and-Brands); reference in [Configuring Coins](Configuring-Coins).

**Where do my keys live?**
In the engine (`pactd`), on your machine only — derived from your BIP39 seed. Satchel stores no seed or passphrase. An encrypted seed is unlocked into engine memory per session. See [Security Model](Security-Model).

**What happens if my machine dies mid-swap?**
Your recovery phrase always restores your identity and keys. For an in-flight swap, `pactd` also backs up just enough state to your Nostr relays, encrypted to your own identity — so a fresh machine holding only your recovery phrase can rediscover it. Satchel only ever *warns* it found one; you explicitly confirm the restore, since two live machines driving one swap on the same seed could double-fund it. See [Security Model](Security-Model) and the Satchel handbook chapter "Backup, Seeds & Safety".

**Can I build my own front-end / integrate the engine?**
Yes — `pactd` is a plain JSON-RPC 2.0 daemon and Satchel is just one client of it. Drive it with [pact-cli](pact-cli) or any HTTP client; the full method surface is in the [JSON-RPC API](JSON-RPC-API) page and the **Pact Developer Handbook** (<https://github.com/PoC-Consortium/satchel/tree/master/docs/handbook-pact>).
