# Your Wallets

The **Wallets** page gives you a quick, at-a-glance balance for each coin you've
connected. Click **Wallets** in the left navigation to open it.

![The Wallets page: per-coin balances with Send and Receive.](images/processed/ch11-wallets.png){width=80%}

You'll see one card per configured coin, each with the coin's icon, name, symbol,
and a large balance figure. The balances come live from each coin's connection —
your own node, or the Electrum servers.

The headline figure counts **everything that's yours** — spendable funds plus any
money still confirming — so a deposit or a sweep on its way in never makes the
card read as an empty wallet. While something is in flight, a small
warning-coloured **"*amount* pending"** row appears under the figure and
disappears once the coins confirm (freshly mined coins maturing count as pending
too). Only the **spendable** part can actually be spent: the send form works
from that alone, so a send never trips over money that hasn't confirmed yet.

Each card also tells you **where that coin's wallet lives**:

- A coin connected to **your own node** (RPC) uses the node's wallet. If you've
  named one (in **Settings → Coins**), the card shows **"wallet · {name}"** —
  every RPC for that coin uses exactly that wallet. If you haven't, a small
  warning, **"default wallet (not scoped)"**, says the coin falls back to the
  node's default wallet. On a node with more than one wallet loaded, naming it
  removes any doubt about which balance you're looking at.
- A coin connected via **Electrum servers** shows **"pact seed wallet"**: there
  is no node — the wallet lives on your Pact seed (a standard branch of the
  same recovery phrase), and the servers only supply chain data. They never
  see your keys.

> A token wallet such as **USDT on TRON** looks different: one address, and
> fees paid in a second coin. See the chapter *USDT on TRON*.

## Send, Receive and Activity

Every card carries **Receive** (a fresh address each time — old ones keep
working, fresh is better for privacy) and **Send**. The Receive dialog shows the
address as a **QR code**, so a phone wallet can scan it, with the address in
text below and a wide **Copy address** button.

The send form takes the
recipient address and amount, then lets you pick the network fee — added on
top of the amount — as **Slow / Normal / Fast** presets priced from the live
fee market, or a **Custom** sat/vB rate. When the market has no estimates
(a quiet or brand-new chain), the presets grey out and the form falls back to
a custom rate at the coin's minimum. A custom rate may have up to three
decimals and can be at most 500 sat/vB. A **Review** step shows recipient,
amount, estimated fee and total before anything is broadcast — transactions
are irreversible, so check the address there. Any address of the coin's
network is accepted as a destination: bech32 / bech32m (`bc1q…`, `bc1p…`,
`pocx1…`) as well as legacy base58 (`1…` and `3…` on Bitcoin) — exchanges
still hand those out for deposits. An address from another network is
refused rather than paid. For a node-backed coin these drive the node's own
wallet; for an Electrum coin they drive your pact-seed wallet directly.

![The Send dialog: recipient, amount with the Max button, and the network-fee presets.](images/processed/ch11-send-dialog.png){width=70%}

To empty a wallet, click the **Max** button inside the amount field. It fills
in your full spendable balance and flips the send into a *sweep*: instead of
being added on top, **the network fee comes out of the amount**, so the wallet
ends the send genuinely empty. The confirm step is honest about the
arithmetic — the recipient gets roughly your balance minus the fee, and the
total equals your balance exactly. Typing in the amount field switches back to
a normal send.

> **Tip** — **Max** is the natural way to follow the hot-seed advice below:
> after a trade, sweep the proceeds to your own cold or main wallet in one go,
> with no dust left behind from fee guesswork.

Electrum coins add a third button, **Activity** — the wallet's transaction
history (direction, amount, fee, confirmations), including anything still
pending. A pending send you made carries a **Bump** action: every send is
broadcast replaceable (RBF), so if it's stuck you can re-price it to a higher
sat/vB rate and the replacement takes its place. Node-backed coins skip the
Activity dialog: your node's own software already keeps that history (and its
own fee-bump tooling), and the transactions that matter for trading — funding
and settlement — appear on the **Swaps** page with full on-chain detail either
way.

> **Note** — One pending row deliberately never offers **Bump**: a transaction
> that is **funding a live swap**. The engine manages swap fees itself —
> re-pricing a stuck funding safely on its own (see **Settings → Fees**) — and
> a hand bump there could break the swap's pre-signed settlement. Once the swap
> finishes, its transactions are ordinary history like any other.

> **Note** — A fine point on **Receive**: a pact-seed wallet hands out fresh
> addresses until **20** of them are sitting revealed-but-unused, then quietly
> re-offers the oldest unused one instead of minting more. That cap is what
> guarantees a wallet restored from your recovery phrase always finds *all* your
> funds — the restore scan never has a gap too wide to cross. In everyday use
> you'll never notice it; addresses you've actually received on don't count
> against it.

## The hot-seed warning

At the top of the page is a warning banner reminding you that a merchant's seed is
a **hot** spending seed, not a vault. It holds transit keys for in-flight swaps,
which means it has to be available and unencrypted enough for the engine to act
quickly.

> **Warning** — Don't park large balances in a merchant wallet. Sweep sizable
> proceeds to your own cold or main wallet after a trade. The merchant seed is hot
> by design — treat it as a working float, not savings.

## Loading and error states

The balance on each card updates independently, so one coin having trouble never
blocks the others:

- **`…`** — the balance is still loading.
- **`—`** — Satchel couldn't read this coin's balance. Hover the dash for a tooltip
  explaining the error; usually it means that coin's node isn't running or its
  Electrum servers can't be reached, so start the node or check **Settings →
  Coins** and the **Network** screen.

If you haven't connected a merchant yet, or haven't set up any coins, the page
shows a short prompt with a link to **Coins** in Settings rather than empty cards.
