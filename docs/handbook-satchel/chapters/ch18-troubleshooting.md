# Troubleshooting

Things occasionally don't go to plan — a node is down, an address has a typo, a
swap seems stuck. This chapter walks through the situations you're most likely to
meet and how to put them right. Work top to bottom; each entry is independent, so
jump to the one that matches what you're seeing.

> **Tip** — The header at the top of the window is your dashboard. The
> engine-reachability dot, the Nostr relay dot, the per-coin health glyphs, and the
> live swap count all tell you at a glance what's healthy and what isn't. Hover any
> of them for a tooltip.

## Reading an error message

For the most common problems Satchel puts the cause in a plain sentence first
and keeps the technical message after it in brackets. The sentences you may
see:

- **"Not enough coins for this (fees included)."** — the wallet can't cover the
  amount plus the network fee. Lower the amount or top the wallet up.
- **"No connection to the server. Check your internet and try again in a
  moment."** — a node or Electrum server didn't answer. Check your connection
  and the coin's status in **Settings → Coins**.
- **"Satchel is still starting. Please wait a moment and try again."** — the
  engine isn't reachable yet. See the next section if it doesn't clear.
- **"The password is not correct."** — the passphrase you typed doesn't match.
- **"This address is not valid for this coin."** — check the address for a
  typo, and that it belongs to the coin you're sending.
- **"The amount is too small."** — the amount is below what the network will
  carry, or (for an offer or a take) below the minimum swap size at current
  fees; raise it. The chapter *"Making an Offer"* explains the minimums.

Anything else is shown as the technical message alone.

> **Tip** — When you ask for help or report a bug, copy the **whole** message,
> brackets included. The part in brackets is what a developer needs.

## "Engine not running" or disconnected

If Satchel shows a disconnected state — the engine indicator is red, and screens
can't load data — the app can't reach its swap engine. The usual causes:

1. **A node is down.** For a coin you connected to your own node, the engine
   talks to that node. If it isn't running, start it and give it a moment to
   come up.
2. **The wrong RPC credentials.** If a node is running but the engine can't log in
   to it, the connection details are off. Open **Settings → Coins**, edit the coin,
   and re-check the host, port, and authentication (cookie file path, or
   username/password). See the chapter *"Setting Up Your Coins"*.
3. **The engine was stopped or crashed.** If the engine Satchel launched died
   and came back, Satchel **reconnects to it automatically** the next time a
   screen asks for data — you don't need to restart the app, just give it a
   moment (or click into any page) and the dot turns green again. If it stays
   red, closing and reopening Satchel relaunches the engine cleanly.

> **Note** — Satchel needs the engine to be reachable before it can show balances,
> offers, or swaps. Fixing the engine connection usually fixes several symptoms at
> once.

## Satchel won't start — "another network's engine is on this port"

This one only concerns people who use Satchel on **more than one network** —
say the practice network as well as mainnet. Each network has its own engine,
and each engine needs its **own port** to listen on. An engine can still be
alive in the background after you chose **Keep running**, so when Satchel
starts for one network and finds **another network's engine already on the
port** it was told to use, it **refuses to start** and shows a clear error
rather than quietly latching onto the wrong engine (which could have it trading
on a network you didn't mean).

This is a deliberate safety stop. To clear it, give each network its own port —
or shut the other engine down:

1. **Use a distinct port per network.** In the `satchel.json` settings file for the
   one that won't start, set its **`listen`** port to the value for its network:
   **9739** for regtest, **9738** for testnet, **9737** for mainnet. With each
   network on its own port, they stop colliding.
2. **Or stop the other engine** that's already holding the port, if you didn't
   mean to leave it running.
3. Relaunch Satchel.

> **Note** — Out of the box each network already uses its own port, so this
> only appears if a `listen` value was changed by hand. The chapter *"Settings"*
> shows where `satchel.json` lives for each network.

## Starting Satchel again just brings the old window forward

That is intended. Satchel runs one copy at a time: starting it while it is
already running shows the existing window rather than opening a second one. If
you meant to switch networks, quit the running Satchel first.

## A coin shows a connection error

In **Settings → Coins**, each coin carries a status pill. **Connection error**
(rather than **Connected**) means Satchel reached the engine but the engine can't
talk to that particular coin's node or Electrum servers.

For a coin on **Electrum servers**,
open **Network** in the left navigation and look at that coin's tab: it shows
which servers are healthy. One server being down is harmless; if all are down,
check your internet connection, then open the coin's **Edit connection** and
press **Validate servers**.

For a coin on **your own node**:

1. Confirm the node itself is running and has finished starting up.
2. Open the coin's **Edit connection**, check the host, port, and authentication,
   then press **Validate node**.
3. A green "Genesis matched" verdict means it's good — press **Save**. A rejection
   means the details point at the wrong node or network; correct them and validate
   again.

The chapter *"Setting Up Your Coins"* covers the validation flow and what each
field means in detail.

## "Fewer than 2 coins connected"

Satchel needs at least **two live coins** before you can trade — after all, a swap
is an exchange between two of them. There's no wall keeping you out: you land in
the app whatever your coin count, and can browse freely. What's gated is the
money-moving actions, **per action** — **Post an offer** and **Create slip** show
a soft "Set up two coins to trade" prompt, and a board offer's **Take** button
stays disabled until both of its coins are live. If an action is out of reach,
one or both of your coins isn't fully connected.

- The per-coin health glyphs in the header tell you how many are live. Pick a coin
  that isn't connected and complete its setup.
- A coin counts as *live* only when it's both configured **and** showing
  **Connected**. A coin with a **Connection error** doesn't count — fix it as
  above.

Once two coins are green, those actions unlock.

## No offers on the Corkboard

If the **Corkboard** screen is empty, it's usually one of these:

- **No board or relay configured.** If you see "No Corkboard connected," open
  **Settings → Network** and make sure you have at least one Nostr relay or one
  Corkboard. A fresh install ships with six Nostr relays, so this is rare unless
  you cleared the list.
- **You're browsing the wrong board.** The board selector at the top switches
  between your noticeboards. If your counterparty posted on a specific Corkboard,
  select that board.
- **The wrong pair, or coins you haven't connected.** The Corkboard filters to the
  trading pair you've selected, and only shows pairs whose coins you've set up. Try
  another pair, or connect more coins in **Settings → Coins** to see their offers.
- **The maker's release doesn't match yours.** Offers posted by a release that
  speaks a different protocol version are left off your board entirely, as are
  offers whose coin is defined differently from yours. Versions 1.0.1 and 1.1.0
  match each other; if you expected to see someone's
  offer and don't, check that you are both up to date.
- **It's just quiet.** Sometimes nobody's posted recently. Consider posting your
  own offer — see the chapter on posting offers.

## A relay shows amber or red

The Nostr relay dot in the header turns **amber** when none of your relays are
reachable, and the **Settings → Network** list can flag individual ones. Usually:

- **A typo in the address.** Relay addresses must start with `wss://`. Re-check the
  one you added.
- **That relay is temporarily down.** Public relays come and go. If you have
  several configured (the default has six), the others keep you running — one amber
  relay isn't a problem. If *all* are amber, check your internet connection.
- Press **Save & reconnect** after any change to retry the connections.

## A swap looks stuck

A swap that seems frozen is usually just *waiting* — for blockchain confirmations,
or for the other side to take their step. Swaps are not instant.

1. **Keep Satchel (and any nodes you use) running.** This is the single most
   important thing. The engine needs to be awake to broadcast the next step — including the
   refund — at the right time.
2. **Let it run its course.** Check the **Swaps** screen; each row shows a plain-
   language narration of where it is. If the other side has gone quiet, the engine
   is already watching the *timelock* on your behalf.
3. **Trust the refund.** If the swap can't complete, the timelock guarantees your
   locked funds come back to you automatically once its deadline passes. You don't
   need to do anything except keep the app running. See the chapter *"Backup, Seeds
   & Safety"*.

> **Warning** — Do **not** close Satchel to "reset" a stuck swap. The engine has to
> be running to finish or refund it. If you must shut down, choose **Keep running**
> on the quit dialog so the engine continues in the background.

## A swap is stuck at funding / my wallet was locked

If a swap's progress line reads **"Locking your {coin} — unlock wallet if
stalled"** with a **+N blocks** count that keeps climbing — or posting or taking an
offer was refused with a message that the wallet is locked — the cause is almost
always the same: the node's coin wallet is **encrypted and locked**. (This
applies only to a coin connected to your own node; an Electrum coin has no node
wallet to lock.) A locked
wallet can still read its balance, but it can't sign the funding transaction, so
your side of the swap can't lock.

To fix it:

1. **Unlock the node wallet.** Run `walletpassphrase` on the coin's node, and keep
   it unlocked until the swap completes.
2. **Let the swap self-heal.** The engine retries the fund automatically on
   every pass — for both Standard (HTLC) and Private (Taproot) swaps — so once
   the wallet is open the swap funds itself within moments. There is nothing to
   press (the swap card has no fund button), and the retry is safe to repeat;
   it won't double-fund.

> **Note** — A swap completes purely by **chain-watching** even if relay messages
> are missed: once your funding is on chain, the engine settles it from what it sees
> on the blockchain. The unlock is the only thing it needs from you.

There is one other, harmless reason a lock can take a little while to go out:
a swap's lock is only ever paid from **confirmed** coins. If the coins it needs
are still unconfirmed — for example the change from another swap's lock, or
from a payment you just made — the engine waits for them to confirm and then
sends the lock by itself. That is usually a matter of one block and needs
nothing from you.

## I can't take an offer

If the **Take offer** button is disabled, or a take fails, the offer isn't
available to you right now. Common reasons:

- **It's your own offer.** You can't take an offer you posted — you can only
  **Withdraw** it.
- **A leg is down.** If one of the two coins involved isn't connected, the take is
  blocked until you fix that coin (**Settings → Coins**).
- **The maker blocked you.** A maker who has blocked you in their contacts
  never answers your take. You get no refusal — the take just sits as
  "initiating" and clears itself after about 15 minutes, with nothing lost.
- **The two of you don't agree on the coin.** Satchel compares each coin's
  basic facts with the other trader's before a trade. An offer whose coin is
  defined differently from yours is left off your board, and a trade that
  starts with a mismatch is stopped before any funds move. With the built-in
  coins this means one side is on a different release; with an **Unofficial**
  coin it means you two don't have the same pack.
- **It expired.** Offers have a "valid for" window. An expired offer can't be
  taken; refresh the board and look for a current one.
- **It was already taken or withdrawn.** Someone else may have taken it first, or
  the maker pulled it. The offer's state chip tells you which.
- **Your take arrived too late.** If the maker's Satchel was unreachable for a
  while (their computer was asleep, offline, or its engine restarting) and your
  take sat waiting for more than about 15 minutes, the maker's engine treats it
  as abandoned and quietly drops it rather than serving a handshake nobody is
  watching anymore — the offer stays live rather than being burned on a dead
  take. If your own "initiating" card seems to have vanished without turning
  into a swap, this is almost always why: just try the offer again (or a fresh
  one) once you can see the maker is back online.

## Windows SmartScreen warning

The first time you run Satchel on Windows, **SmartScreen** may show a blue
"Windows protected your PC" box. This appears for new applications that aren't yet
widely recognised by Microsoft — it isn't a sign anything is wrong with the
download.

To proceed, click **More info**, then **Run anyway**.

> **Tip** — Only do this for a copy of Satchel you downloaded from the official
> project repository. If in doubt about where your download came from, stop and
> verify the source first — see the chapter *"Where to Get Help"* for the official
> links.

## Getting diagnostics for a developer

If a swap misbehaves and you want a developer to look into it, you don't have to go
hunting through log files. Open the swap — either its row on the **Swaps** page
(expand it) or its card in the active-swaps dock — and press **Dump logs**. This
copies a diagnostics bundle for that one swap to your clipboard: the swap's record
plus the engine log lines about it. Paste it straight into your bug report.

> **Tip** — The bundle is **secret-free**: it never contains your seed, recovery
> phrase, swap preimage, or nonces, so it's safe to share. See *"Tracking Your
> Swaps"* for more on the **Dump logs** button.

## Still stuck?

If none of the above fixes it, the chapter *"Where to Get Help"* lists the project
repository and community channels, and explains how to file a useful bug report —
including which logs to attach (and how to be sure they contain **no** seed or
passphrase).
