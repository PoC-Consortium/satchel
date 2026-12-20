# Setting Up Your Coins

A swap always involves **two** blockchains — you give one coin and receive
another. So before Satchel will let you *trade*, it needs **at least two coins
connected and live**. This chapter walks you through connecting them.

You don't have to set anything up just to look around, though. Satchel drops you
straight into the app after you unlock, and you can **browse the Corkboard** with
zero coins configured — the board shows every pair on offer. Coin setup is what
turns browsing into trading. Reach it any time from **Settings → Coins**.

> **Note** — *Live* means a coin is connected **and** its node (or its Electrum
> servers) is up and answering. Trading is gated **per action**, not by an app-wide wall: with fewer
> than two live coins the **Post an offer** and **Create slip** screens show a soft
> "Set up two coins to trade" prompt, and a board offer's **Take** button stays
> disabled until both of its coins are live. That's the safety gate: no trading
> until you genuinely have two working chains — but you can look around freely
> until then.

## The coins screen

Open **Settings → Coins** and you'll see a card for
each coin Satchel shows. Three coins are shown by default: **BTCX**
(Bitcoin-PoCX), **BTC** (Bitcoin) and **LTC** (Litecoin); two more can be
switched on (see *"Showing all coins: Dogecoin and Pepecoin"* below). Each
card shows:

- The coin's **icon, name, and symbol** — plus an **Unofficial** label if the
  coin comes from a pack you added yourself (see *"Adding a coin yourself"*
  below).
- A **status pill** — *Not set up*, *Connected* (with the chain's current block
  height, called the *tip*), or *Connection error*.
- Once configured, a **connection chip** — **RPC (local)**, **RPC (remote)**,
  **Electrum (local)**, or **Electrum (remote)** — telling you at a glance how
  this coin connects and whether that connection stays on this machine (*local*
  means every host is loopback). Hover it for a plain-language explanation; an
  Electrum coin's chip is tinted green like its pact-seed wallet label, and its
  summary line shows the first server plus how many more back it up.
- **Capability chips** — small tags showing what the coin can do (more on these
  below).
- A **Set up** button (or **Edit connection** if it's already configured), and a
  way to remove it.

To connect a coin, click **Set up** on its card.

Removing a coin from its card withdraws any offers of yours that involve it.
Satchel refuses to disconnect a coin while a swap of yours on that coin is
still in flight — including one whose claim or refund is still confirming —
because the engine needs that connection to finish or refund the swap. Let the
swap end first, then disconnect.

![The Coins screen, with one coin connected and one still to set up.](images/processed/ch05-coins-screen.png){width=85%}

## The quick way: Connect all via Electrum

The first-run coin dialog (titled **Connect your coins**) carries a button,
**Connect all via Electrum**, with the hint *"No node needed: connects every
coin that has public servers."* Press it and Satchel sets up every coin you
haven't configured yet, using the Electrum servers that ship with each coin.
The wallets for those coins live on your own recovery phrase.

Satchel checks every coin first — the same right-chain check described under
*"Validate before you save"* below — and then saves the ones that passed. If a
coin could not be reached, a **"Could not connect: ..."** line names it and
leaves it untouched; the others are still connected. You can set that coin up
by hand later, or simply try again.

> **Note** — Nothing connects on its own. Satchel contacts these servers only
> after you press the button (or set a coin up yourself). You can change any
> coin afterwards with **Edit connection**, for example to move Bitcoin over to
> your own node.

## Just want to look?

Maybe you're not ready to connect coins yet — you'd just like to see what's
trading before you commit. You don't have to do anything special: with no coins
configured, Satchel still opens on the **Corkboard** and shows you the whole live
board, every pair on offer. Browse all you like.

What you *can't* do until you connect coins is **post** a new offer, **take**
someone else's, or **fund** a swap — anything that moves money needs **two live
coins**. Those actions guide you back here rather than blocking the app: the
**Post an offer** and **Create slip** screens show a soft "Set up two coins to
trade" prompt, and a board offer's **Take** button stays disabled until both of
its coins are live. When you're ready to trade for real, connect two coins as
below.

## The connection form

The first choice in the form is the **connection type** — where this coin's
chain data and wallet should live. A **new** coin starts on **Electrum**, the
quick no-node default; the two choices are:

- **Electrum** *(the default)* — no node at all. Chain data comes from Electrum
  servers and the wallet lives on **your Pact seed** (the servers never see your
  keys). The form becomes a single list of server URLs, one per line
  (`tcp://host:port` or `ssl://host:port`), pre-filled with the defaults
  shipped for the coin. On **mainnet at least two independent servers** are
  required — they cross-check each other's view of the chain. *Validate
  servers* runs the same genesis check as for a node, plus a capability
  handshake (protocol version; pruned servers are refused). This is the
  quick path for a coin whose node you don't want to sync — say, Bitcoin,
  when you already run a BTCX node.
- **Your own node** — Core RPC. The node's wallet funds swaps; maximum
  sovereignty. The rest of this section describes its fields.

You can change a coin's connection type later — but one direction deserves a
heads-up. Satchel keeps **one wallet per coin, never mixed**: an Electrum coin's
funds live on your Pact seed, a node coin's funds live in the node's wallet. So
if you switch an Electrum coin **back to node mode** while its pact-seed wallet
still holds coins, Satchel warns you on **Save** — *"This hides your pact-seed
wallet"* — and asks you to confirm with **Switch anyway**.

> **Warning** — The warning is about *visibility*, not loss: the coins **stay
> safe on your seed** and reappear the moment you switch back to Electrum. But
> until then they won't show up in Wallets or fund swaps. The tidy move is to
> **send them somewhere first** — your node wallet, say — and switch after. (If
> the Electrum servers are already unreachable — often the very reason you're
> switching — Satchel can't read the balance and lets the switch through without
> the prompt.)

Choosing **Your own node** means telling Satchel **where your node is** and
**how to log in to it**. It's filled in with sensible defaults, so often
you'll only change a field or two.

The fields, in order:

- **RPC host** — the address of the machine running the node. The default is
  `127.0.0.1`, which means "this same computer". If your node runs on another
  machine, put its address here.

- **RPC port** — the port number the node listens on for RPC. Each coin and
  network has its own usual port; the form is pre-filled with the expected one,
  but check it matches your node's configuration.

- **Authentication** — how Satchel proves to your node that it's allowed to
  connect. Pick one of two cards:

  - **Cookie file** *(the default)* — your node writes a small `.cookie` file
    containing a one-time login, and Satchel reads it automatically. Nothing to
    type, nothing to store. When you choose this, a **Node data directory** field
    appears — point it at your node's data folder, and Satchel finds the cookie
    inside (it shows you the exact path it will read). It comes **prefilled with
    the right default for your operating system** — `%LOCALAPPDATA%\<Node>` on
    Windows, `~/Library/Application Support/<Node>` on macOS, `~/.<node>` on Linux
    — so the cookie path is correct out of the box. Change it only if your node
    keeps its data somewhere custom.

  - **User / password** — if your node is set up with a fixed `rpcuser` and
    `rpcpassword` (common for a node on another machine), choose this and enter
    the **RPC username** and **RPC password** from your node's config.

- **Wallet name** *(optional)* — if your node has more than one wallet loaded,
  name the one Satchel should use for this coin. Leave it blank to use the
  default.

- **Confirmations before final** *(optional)* — how many blocks deep a payment
  on this chain must be before Satchel treats it as settled. Leave it blank to
  use the recommended default for the coin. If you do set a number, the allowed
  range runs from **2** up to that recommended default — the default is also
  the maximum, and the form checks the range. Higher numbers within the range
  are a little safer against rare blockchain reshuffles, but make swaps slower.
  This setting is yours alone: your trading partner picks their own, and each
  side simply shows the other's choice while waiting. The field is there for
  Electrum coins too.

![The coin connection form, set to read login from the node's cookie file.](images/processed/ch05-coin-setup.png){width=80%}

> **Tip** — On the same machine, the **Cookie file** option is the easiest and
> most secure choice: there's no password to type or store, and the login rotates
> automatically. Reach for **User / password** mainly when connecting to a node
> elsewhere.

## Validate before you save

Here is the part that keeps you safe from a costly mistake: **Satchel checks it's
talking to the right blockchain before it saves anything.**

1. With the form filled in, click **Validate node** (for an Electrum coin the
   button reads **Validate servers**).
2. Satchel connects to the node or servers and reads the *genesis block* — the
   unique first block that identifies a chain. It compares that to the genesis it expects for
   this coin and network.
3. You'll see one of:
   - **Checking the node…** while it works.
   - **Genesis matched — this is the right chain**, along with the node's current
     **tip height** and the genesis hash. Success.
   - **Rejected — not saving**, if the genesis doesn't match — meaning the node is
     on the wrong network (or it's the wrong coin entirely).
4. The **Save** button only becomes available **after** validation passes. If you
   change any field afterward, you'll need to validate again.

![Validation succeeded: the node is on the correct chain, showing its tip height.](images/processed/ch05-validate.png){width=80%}

> **Warning** — This genesis check exists so your funds can **never** be sent into
> the wrong chain by a mis-typed port or a node running on the wrong network.
> Nothing is saved until the check passes — so if validation is rejected, **don't
> try to force it.** Fix the connection details (usually the port or the data
> directory) and validate again.

Click **Save**, and Satchel records the connection and reconnects the engine to
that coin. Repeat for your second coin.

## Capabilities and trading pairs

Two more things appear on the Coins screen once a coin is connected.

**Capability chips** — small tags like **CLTV**, **SegWit**, and **Taproot** —
describe technical features the coin supports. You don't need to understand them
to trade; they simply tell Satchel which kinds of swap it can build with that
coin. (If you're curious: *CLTV* enables the time-based safety refund, *SegWit*
and *Taproot* are transaction formats — Taproot powers the newer, more private
swap style.)

**Trading pairs** — below the coin cards, Satchel lists the pairs you can trade,
derived automatically from what your connected coins can do. There's no fixed
list. Each pair shows a readiness label:

- **Ready to trade** — both coins are connected and live. You're good to go.
- **Connect *(coin)*** — you still need to set up one of the two coins.
- **Not buildable yet** — the coins can't form a swap together (for example, one
  lacks a needed capability).

When the pair you want — say **BTCX ↔ BTC** — reads **Ready to trade**, you're
set. With the three default coins connected there are three pairs: BTCX ↔ BTC,
BTCX ↔ LTC and BTC ↔ LTC.

![The Trading pairs list showing BTCX and BTC ready to trade.](images/processed/ch05-pairs.png){width=80%}

## Showing all coins: Dogecoin and Pepecoin

Satchel shows three coins by default, but the swap engine inside it supports
two more: **Dogecoin** (DOGE) and **Pepecoin** (PEP). To see them, open
**Settings → Coins**, go to the **Expert options** card at the bottom and
switch on **Show all coins**. Both coins appear at once, without a restart:
as cards on this screen, in the first-run coin dialog, on the wallets page, in
the pair list and on the Corkboard. Switch the option off and they are hidden
again; a coin you had connected stays set up in the engine, it is just no
longer shown.

Once shown, you set the two coins up like any other. A few things are
different about them:

- **Electrum servers only.** There is no own-node option for them. The wallet
  lives on your recovery phrase, as for every Electrum coin.
- **Standard (HTLC) swaps only.** A pair that includes Dogecoin or Pepecoin
  cannot use the Private (Taproot) swap type.
- **About 20 confirmations.** Their blocks arrive about once a minute, so
  swaps wait for 20 confirmations by default, roughly 20 minutes.
- **A higher minimum swap size.** Each side of a swap in one of these coins
  must be at least **0.01654 coin** (1,654,000 base units: a dust floor of
  1,000,000 plus the fee for a 327 vB claim at 2,000 per vB).
- **Older-style addresses.** Dogecoin addresses start with **D**, Pepecoin
  addresses with **P**.
- **Version 1.1.0 or later on both sides.** Someone on an older version
  cannot trade these two coins with you.

> **Warning** — Dogecoin and Pepecoin are less tested in Satchel than the
> three default coins. Start with small amounts.

## Adding a coin yourself: unofficial coins

The coins above are built into Satchel. A coin that isn't among them can
be added without a new release, as a *coin pack*: a small folder holding the
coin's definition file and its icon, which you get from whoever supports that
coin.

1. Find the folder that holds Satchel's settings file, `satchel.json` (on
   Windows it is `%LOCALAPPDATA%\org.pocx.satchel`; the chapter *"Settings"*
   lists the folder for every system).
2. Inside it, open the folder named `coins` (create it if it isn't there) and
   copy the pack folder into it.
3. Restart Satchel.

The coin now appears under **Settings → Coins** with an **Unofficial** label,
and you set it up like any other coin. If a pack is faulty, Satchel skips that
one pack and loads the rest. A pack can never replace or alter one of the
built-in coins.

> **Warning** — *Unofficial* means nobody but you has vouched for that coin's
> definition. Satchel still checks that the coin's servers or node are on the
> chain the pack names, but it cannot check the pack's other values, and wrong
> values can make swaps on that coin unsafe. **Only add a pack if you trust
> where it came from.** You can trade an unofficial coin only with someone who
> added the very same pack.

## Your credentials stay local

A reasonable worry: you've just typed in node details, maybe a password. Where
does that go?

> **Note** — Your node credentials are **read and used locally, by the engine on
> your own machine — never shown back inside the app's window and never sent
> anywhere.** When you use a cookie file, Satchel reads it directly on your
> computer; the secret never even reaches the part of the app that draws the
> screen. Connections are shared across all your merchants, so you set each coin
> up once.

With two coins live and your pair reading **Ready to trade**, you're set: head to
the **Corkboard**, ready for your first trade — which is exactly where Part 2
begins.
