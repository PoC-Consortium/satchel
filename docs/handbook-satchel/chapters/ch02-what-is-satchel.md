# What Satchel Is

Satchel is a desktop app for **trading one cryptocurrency for another, directly
with another person**. There is no company in the middle. No one takes custody
of your coins, no one matches your trades, and there are no trading fees. You and
your counterparty swap directly, and the blockchain itself makes sure neither of
you can cheat.

This chapter explains, in plain language, what that means and how the pieces fit
together. You don't need any of it to start trading — but it helps to know what
is actually happening to your money.

## Trading without a middleman

On a normal exchange, you hand your coins to the exchange, it holds them, and it
arranges trades on your behalf. You are trusting that company not to lose your
funds, not to freeze your account, and not to disappear. Plenty have.

Satchel works differently. It uses an *atomic swap* — a way of trading two
coins so that the exchange happens **all at once or not at all**. Either both
sides get what they agreed to, or both sides keep what they started with. There
is no in-between where one person has paid and the other has run off. The word
*atomic* just means "indivisible": the trade cannot be left half-finished.

Because the blockchain enforces this, you never have to trust the other person —
and you never have to trust Satchel with your coins either. This is what we mean
by *trustless*: not "no one is trustworthy", but "you don't need to trust anyone
for your money to be safe".

What this gives you:

- **No custody.** Your coins stay under your control the entire time. Satchel
  never holds them.
- **No exchange, no account.** There is nothing to sign up for and no company
  that can freeze you out.
- **No fees.** Satchel takes nothing. You pay only the ordinary network fee that
  every blockchain charges to process a transaction — the same fee you'd pay
  sending coins to a friend.
- **No matching engine.** Nobody decides who trades with whom. You browse offers
  and pick the one you like.

## The village market

Satchel borrows its names from an old-fashioned village market square, because
the picture is a good one.

- A *pact* is the **deal** — the agreement to swap so much of one coin for so
  much of another. (Behind the scenes, "Pact" is also the name of the engine
  that carries out the deal; more on that below.)
- The *corkboard* is the **noticeboard** in the square where people pin up their
  offers for everyone to see. You browse it, and when you see a deal you like,
  you take it.
- Your *satchel* is your **bag** — where your trades settle and where you keep
  track of what you've done.

So in one sentence: a *pact* is posted on the *corkboard*, and settled into your
*satchel*. You will see all three words in the app, and now you know what each
one means.

## The three moving parts

Under the hood, Satchel has three pieces. The important thing to understand is a
single hard rule: **your coins and your keys never leave your own machine.**

![How the parts fit together: everything that touches your coins runs on your machine; the hosted side only carries signed notes.](images/processed/ch02-architecture.png){width=85%}

**On your machine** (and only here):

1. **Satchel** — the app you look at. It shows you offers, balances, and the
   progress of your swaps. It is the friendly face; it does not hold your keys.
2. **The engine** — the part that does the real work of a swap. It holds your
   keys, builds and watches the swap transactions, and — importantly —
   automatically gives you your money back if the other side walks away. (Its
   proper name is *Pact*; the app simply calls it "the engine".)
3. **Your coin connections** — how Satchel reaches each coin's network. For
   each coin you choose: either **your own node** (your own copy of that coin's
   network, whose wallet then funds your trades) or **Electrum servers** (no
   node at all; the wallet lives on your own recovery phrase and the servers
   only supply blockchain data). We cover this in the chapter *"Setting Up
   Your Coins"*.

**Hosted elsewhere** (and trusted with almost nothing):

4. A **transport** — either a **Nostr** relay or a **Corkboard** — that simply
   carries your offers and a few sealed coordination messages between you and
   your counterparty. That's all it does. It never touches your coins, never
   matches trades, never charges anything, and cannot read your private
   messages. It is a noticeboard and a postbox, nothing more.

> **Note** — This wall is the whole point. Everything that could touch your money
> runs on your computer. The hosted side sees only signed offers and sealed
> envelopes — never your coins, never your keys. We come back to it in the
> chapter *"Transports"*.

## What you can trade today

Satchel shows three coins by default:

- **BTCX** — Bitcoin-PoCX
- **BTC** — Bitcoin
- **LTC** — Litecoin

Any two of them form a trading pair, so there are three pairs in all:
**BTCX-BTC**, **BTCX-LTC** and **BTC-LTC**. Every pair can use either of the
two swap styles (the chapter *"Understanding Atomic Swaps"* explains them).

Two more coins, **Dogecoin** and **Pepecoin**, are part of Satchel but hidden
by default. You can switch them on under **Settings → Coins**, in the
**Expert options** card, with **Show all coins**; the chapter *"Setting Up
Your Coins"* explains what is different about them.

Further coins can be added without a new release, as a *coin pack* you place in
a folder yourself. Such a coin is labelled **Unofficial** in the app — see the
chapter *"Setting Up Your Coins"*.

> **Note** — Satchel is one face of an open swap network. Other apps, under a
> different name and look, can be built on the same engine; their users see the
> same offers for the coins you share and can trade with you as if they were
> using Satchel. Such an app may show a different set of coins from the
> start. This handbook describes Satchel itself.

## Setting expectations

Satchel is live and released. The underlying swap protocols (both the original
style and the newer, more private Taproot style) have been reviewed.
The design is careful and the safety guarantees are real — but it is software
handling real value, and you alone hold your keys.

> **Warning** — Treat your funds with care: above all, follow the safety rules in
> the chapter *"Staying Safe"* — write down your recovery phrase, and never share
> it. Your keys and recovery phrase are yours alone to protect.
