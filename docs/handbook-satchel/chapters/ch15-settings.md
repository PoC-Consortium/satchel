# Settings

Everything you can configure in Satchel lives behind the **Settings** gear, which
you'll find in the top-right header and again at the foot of the left-hand
navigation. Settings is organised into six tabs — **General**, **Coins**,
**Network**, **Fees**, **Notifications**, and **About** — and this chapter takes
them in turn.

![The Settings screen with its tabs.](images/processed/ch14-settings-tabs.png){width=85%}

Most of what's here you'll set once and forget. None of it touches your coins or
your recovery phrase — these are preferences and connection details, nothing
more.

## General

The **General** tab holds your look-and-feel preferences.

- **Theme** — choose **Light**, **Dark**, or **System**. **System** follows
  whatever your computer is set to (dark in the evening, light by day, if your OS
  does that). The change applies instantly and is remembered next time you open
  the app.
- **Language** — selects the app's display language. Satchel ships in **26
  languages**, each listed under its own native name; pick one and the app
  switches straight away. (There's also a globe picker in the header for changing
  language on the fly.)

> **Tip** — There's also a quick theme and language reach from the header, but the
> **General** tab is the canonical place to set them.

> **Note** — There's no "browse mode" to turn on: Satchel always lets you browse
> the **Corkboard** freely, whether or not you've connected any coins. Trading is
> gated per action instead — posting, taking, and funding need **two live coins**,
> and each nudges you to **Settings → Coins** when you reach for it.

## Coins

The **Coins** tab is where you tell Satchel how to reach each coin you trade —
through your own node or through Electrum servers. Because this is a
big topic with its own setup flow, it has a dedicated chapter.

> **Note** — See the chapter *"Setting Up Your Coins"* for the full walkthrough:
> adding a coin, entering its connection details, validating it, and reading the
> status pills and trading-pair list. The same screen appears both there and here
> under **Settings → Coins**.

In short: each coin shows a status pill — **Not set up**, **Connected**, or
**Connection error** — and a **Set up** or **Edit connection** button. Below the
coins, a **Trading pairs** list tells you which pairs are ready to trade.

### Expert options: Show all coins

At the bottom of the **Coins** tab sits an **Expert options** card with a
single switch, **Show all coins**. Its hint reads: *"Satchel hides some coins
the swap engine supports. Switch this on to set up and trade them too. They
are less tested here: start with small amounts."*

The switch is **off** by default, and Satchel then shows BTCX, BTC and LTC.
Switch it on and **Dogecoin** and **Pepecoin** appear as well: in coin setup,
in the first-run coin dialog, on the wallets page, in the pair list and on the
Corkboard, right away and without a restart. Switch it off and they are hidden
again; a coin you had connected stays set up in the engine. The choice is
saved with your other preferences.

What is different about these two coins is described in the chapter
*"Setting Up Your Coins"*, under *"Showing all coins: Dogecoin and
Pepecoin"*.

## Network

The **Network** tab controls your noticeboards — the places your offers are
posted and browsed. (For the bigger picture of how these work, see the chapter
*"Trading over Nostr & Corkboard"*.) It holds just two editable lists. (Which
network you're on — mainnet or a test network — is not a setting: it is fixed
when Satchel launches and shown by the stamp in the header.)

### Nostr relays

This is the list of *Nostr relays* — the public servers that carry your offers on
the open Nostr network. A fresh install arrives with six recommended relays
already in the list, so you normally don't need to touch this.

- To **add** a relay, type its address. A valid relay address starts with `wss://`
  (for example `wss://relay.damus.io`; plain `ws://` is accepted too). Satchel
  checks the format as you type.
- To **remove** one, delete it from the list.

> **Note** — If you clear the Nostr relays list completely, **Nostr is turned
> off**. That's a valid choice — for instance, if you only ever trade over a
> private Corkboard — but with an empty list your offers won't reach the open
> Nostr network at all.

> **Tip** — This is the place you **add and remove** relays, but to *watch* how
> they're doing — which are connected, their latency and uptime — open the
> top-level **Network** screen in the left navigation (its Nostr tab; described
> in the *Tour of the Interface* chapter). That screen is monitor-only.

### Corkboards

This is the list of *Corkboard* noticeboards — the self-hostable boards a
community might run. A fresh install has none; you add one only if you have its
address.

- To **add** a Corkboard, type its web address. A valid Corkboard address starts
  with `https://` (or `http://`). If the list is empty, the field reads **None
  configured** — which is perfectly fine.
- To **remove** one, delete it from the list.

### Saving your changes

Both lists are edited together. When you're happy, press **Save & reconnect**.
Satchel saves the new relay and Corkboard lists and reconnects to them right away —
you'll see the header's relay dot update to reflect what's now reachable.

> **Tip** — If a freshly added relay or board shows amber or red after saving,
> double-check the address for a typo. The chapter *"Troubleshooting"* has a short
> section on noticeboards that won't connect.

## Fees

The **Fees** tab holds one advanced, optional section — **Fee bumping** — that
sets the limits Satchel works within when it raises an on-chain fee to get a stuck
swap transaction confirmed. Satchel does the bumping automatically, tracking
the going fee market for you rather than stepping up by a fixed amount, so these
are just the guard-rails. **You don't need to touch this to trade.** The defaults
are sensible; they're safety-versus-cost trade-offs for the rare swap that needs a
nudge.

A couple of things to know before you change anything:

- The settings apply to your **active merchant**.
- New values affect **future** bumps only. A swap that's already funded keeps the
  policy it was funded under, so changing these won't disturb a trade in flight.

The two knobs are:

- **Max feerate (sat/vB)** — the ceiling on **funding** fee bumps, so a runaway
  fee market can never drain you. Redeem and refund bumps deliberately ignore it —
  near a timelock they pay whatever it takes (capped only by the value at stake),
  so a leg is never lost to a fee cap. Range 1–500; **default 500** (also the hard
  system maximum).
- **Funding bump reservation (×)** — applies to funding bumps only, and serves two
  roles: how much extra balance the funds check sets aside as headroom for a
  possible future bump, *and* the cap on that bump (this multiple of the funding's
  original feerate). Range 1–100; **default 3**.

Press **Save** to apply your changes — they take effect **live, with no restart** —
or **Reset to defaults** to put both back the way they came.

![The Fees tab: the fee-bumping knobs with Save and Reset to defaults.](images/processed/ch14-fees-tab.png){width=80%}

> **Note** — If you've never heard of fee bumping or RBF, that's fine — leave this
> tab alone. Satchel handles fees for you out of the box; these knobs exist only
> for people who want fine control over the cost of a stalled swap.

A word on how the automatic side behaves, since it shows up in the feerates on
your swap cards. A **claim** — the transaction that collects the coins you're
owed — is in a genuine race against the swap's deadline, so it's priced to
confirm at the same brisk pace as the swap's funding right from the start, and
the engine escalates it as the deadline nears: in roughly the last hour and a
half it re-checks the fee market on every pass and bumps whenever the market has
moved above what the transaction pays. A **refund** never gets that treatment,
on purpose — after the timelock, nobody else can spend those coins, so there's
no race and a refund can afford to wait for a cheap block.

## Notifications

Swaps take a while and run on their own — so the **Notifications** tab lets your
operating system tap you on the shoulder when one hits a milestone while Satchel
is in the background. **Nothing fires while you're looking at the window**: the
in-app activity log and swap cards already narrate everything, so notifications
only speak up when you're elsewhere.

![The Notifications tab: the master switch, the five event toggles, and the test button.](images/processed/ch14-notifications-tab.png){width=80%}

At the top sits **Enable notifications** — the master switch that turns every
notification below on or off. Under it, five per-event toggles, all **on** by
default:

- **Swap started** — someone took your offer, or a maker accepted your take.
- **Locks confirmed** — a leg's lock confirmed on-chain: yours, theirs, then
  both locked.
- **Swap completed** — the swap finished and the coins are settled in your
  wallet. (This fires only at the true end — the finalizing phase stays silent.)
- **Swap refunded or aborted** — a swap unwound: refunded after a stall, or
  cancelled.
- **Reorg warnings** — a chain reorganization touched a swap you're in and its
  confirmations are being re-checked.

The notification text is the same plain-language narration you see in the
activity log, so the story reads identically wherever you catch it.

A **Send a test notification** button lets you check the plumbing. If nothing
appears, the most common cause is the operating system itself blocking
notifications — allow Satchel in your system notification settings (and check Do
Not Disturb).

> **Tip** — Notifications pair naturally with the **tray icon** and the exit
> gate's **Keep running** option: close the window mid-swap, let the engine work
> in the background, and the milestones come to you. The tray icon (see the
> *Tour of the Interface* chapter) shows how many swaps are in flight, and its
> **Quit** goes through the same fund-safety gate as closing the window.

## About

The **About** tab is your reference corner.

- **Version** — the exact Satchel version you're running, with an **Up to date**
  badge or an update notice. If a newer release exists, Satchel tells you here (and
  with a small badge by the logo in the navigation); use **Check for updates** to
  look again.
- **Swap protocols** — the two swap types this build speaks, each with its
  message-format version. The numbers don't rank the protocols; they only have
  to match on both sides of a trade. An offer posted by a release that speaks a
  different version is simply not shown on your board.
- **This machine** — this install's short id, shown as **This machine ·
  M-xxxx**. It matters only if you run the same recovery phrase on more than
  one machine: each machine drives its own swaps, and this label is how the
  others refer to this one in the active-swaps dock. See *"One seed on more
  than one machine"* in the *Backup, Seeds & Safety* chapter.
- **Where your keys live** — a short trust note reminding you that your keys and
  recovery phrase stay on your own machine and are never sent to Satchel, to any
  noticeboard, or to anyone else.
- **Risk disclaimer** — the self-custody notice. Satchel is provided without
  warranty; you alone hold your keys and are responsible for safeguarding your
  recovery phrase and the funds you trade.

## Where your settings are stored

All of these preferences — your theme, language, coin connections, relay list,
Corkboard list, your contacts, and notification choices — are saved in a small
file named `satchel.json` on your own computer. Nothing is stored in the cloud
or on any server.

The file sits in Satchel's **data folder**, which is local to this machine:

| System | Data folder |
|---|---|
| **Windows** | `%LOCALAPPDATA%\org.pocx.satchel` |
| **Linux** | `~/.local/share/org.pocx.satchel` |
| **macOS** | `~/Library/Application Support/org.pocx.satchel` |

That is the folder for **mainnet**. On a test network everything lives one
level down, in a `testnet` or `regtest` subfolder, so the networks never mix.
Next to `satchel.json` in the same folder you'll find the engine's own data
(your merchants) and, if you add any, the `coins` folder for unofficial coin
packs (see *"Setting Up Your Coins"*).

> **Note** — `satchel.json` holds *settings only* — never your recovery phrase or
> any private key. Those are handled separately and far more carefully; the
> chapter *"Backup, Seeds & Safety"* explains exactly where they live. Fee-bumping
> limits are not in this file either: they belong to each merchant and are kept
> by the engine.
