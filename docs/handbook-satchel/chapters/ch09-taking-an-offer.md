# Taking an Offer & How a Swap Runs

This chapter follows what happens from the moment you take an offer to the moment
the swap completes. The good news is short: once you confirm, the engine does the
work. You don't have to babysit it.

## Taking an offer from the Corkboard

On the Corkboard, open the price level you want, find the offer, and click
**Take offer**. Satchel shows a **confirmation dialog** before committing
anything. It lays out:

- **You give** and **You receive** — the exact amounts, from your side. If
  you've set a **Cashrate** (the header chip — see the Corkboard chapter), both
  rows also show their muted **~Cash** equivalents in your own money.
- **Counterparty** — who you'd be trading with.
- **The protocol** — **Standard (HTLC)** or **Private (Taproot)**.
- **Safety refund** — the auto-refund deadlines (`t2h / t1h`). The maker chose
  these when posting; as the taker you accept them as offered.
- **Offer age** — how long ago the offer was posted.
- **A network-cost preview** — the on-chain fees you'll pay, as one **"Fees in
  total"** line; **Show details** opens the per-transaction breakdown (see the
  chapter *"Making an Offer"*).

Crucially, it also reassures you about order of operations: *the maker locks their
coins first — you never send first.* You can still cancel before you fund your own
side, and if anything stalls the engine auto-refunds you after the safety
timelock.

Just like posting an offer, the dialog runs a **funds check** first: it confirms
your wallet can cover the **amount plus the funding fee** for your side, and if it
can't, it shows a "Not enough … (amount + funding fee)" alert and blocks the take
until you can.

It also runs the same **wallet-lock check** posting does, on the coin you'd be
**giving** — the side you fund. This matters only when that coin runs on your
own node: if the node's wallet is encrypted and locked, the take is refused up
front, asking you to unlock it first with `walletpassphrase`. (A coin on
Electrum servers has no node wallet to lock.)
And the same **minimum size** rule from posting applies here too: a take is
refused if either side of the trade is below its coin's floor — 3,430 of the
smallest units for BTCX, BTC and LTC — too small to claim or refund safely
once network fees are paid.
The side you fund must also clear the fee-dependent floor described in
*"Making an Offer"* (about 2,000 times the going fee rate).

> **Warning** — A locked wallet can read its balance but can't sign your funding
> transaction, so taking with it locked would strand the swap at funding. Unlock
> the give-coin's wallet before you take, and keep it unlocked until the swap
> completes.

![The take-offer confirmation dialog.](images/processed/ch09-take-confirm.png){width=65%}

If the offer was posted by someone you've marked **Blocked** in your contacts, the
dialog also shows a warning — **"You blocked this counterparty"** — and asks you to
confirm a second time. In this direction blocking is a reminder, not a barrier:
nothing stops *you* from taking their offer, and an atomic swap protects you
regardless of who you trade with. (The reverse is enforced: a blocked
counterparty who tries to take one of *your* offers is silently ignored.) See
the chapter *"Contacts"*.

Read it over and confirm. The swap is now under way.

## How the swap runs, in plain language

A swap is an *atomic* trade: either both sides happen, or neither does. There's no
moment where one person has both coins. Here's the sequence, without the
cryptography:

1. **The maker funds first.** The party who posted the offer locks their coins on
   their chain before you lock anything. You are never the one exposed first.
2. **Your side is funded automatically.** When the swap reaches the point where it
   needs *your* coins, Satchel funds your side for you — you don't have to click
   anything. This is how every swap works — there is nothing to configure.
3. **The engine watches both chains.** Satchel's engine monitors the blockchains
   for both coins, waiting for each funding to confirm to a safe depth. How
   long that takes depends on the coin and on how quickly its blocks arrive.
4. **The funds are released atomically.** Once both sides are locked, the engine
   completes the exchange so that each of you can only claim your coin in a way
   that simultaneously lets the other claim theirs. Neither side can run off with
   both.
5. **If anything stalls, you're auto-refunded.** If a counterparty disappears or a
   chain gets stuck, the engine waits for the safety timelock and then
   automatically pulls your locked funds back to you. You don't have to do
   anything to get a refund — it's built in.

> **Note** — The whole flow is automatic: after you take an offer you won't touch
> a button at all — funding, redeeming, and (if needed) refunding all happen on
> their own. The only manual control in the active-swaps dock is **cancel**, to
> back out *before* you've funded; once your funds are committed the engine sees
> the swap through — see the chapter on tracking your swaps.

## You don't have to babysit it — but keep the app running

You don't need to sit and watch a swap. But the **engine must keep running** until
the swap finishes, because it's the engine that redeems or refunds at the right
moment. Those moments are governed by on-chain timelocks with real deadlines.

If you try to close Satchel while a swap is live, it offers to **Keep running** —
this leaves the engine working quietly in the background (even with the window
closed) so the swap finishes on its own. This is the recommended choice. You can
reopen Satchel any time to check progress.

> **Warning** — Force-quitting in the middle of a swap stops the engine and can
> lose funds, because nothing is left running to redeem or refund before the
> deadline. Always choose **Keep running** when prompted. The exit dialog is
> covered in the chapter on tracking your swaps.

## Where to go next

- To watch a swap progress and act on it if needed, see the chapter **Tracking
  Your Swaps**.
- For the reassurance of *why* this is safe — what atomic means, what the
  timelocks guarantee — see the safety chapter.

If you're curious about the cryptographic machinery (HTLCs, adaptor signatures,
the actual scripts), that's all in the companion **Pact** handbook. You don't need
any of it to trade safely.
