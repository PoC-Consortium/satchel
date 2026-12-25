# USDT on TRON

Satchel can swap **USDT on the TRON network** (the TRC-20 token) against
Bitcoin and Bitcoin-PoCX. The swap is as trustless as one between two Bitcoin
chains: either both sides get what they agreed on, or both get their own coins
back.

> **Testnet only in this version.** USDT is offered when Satchel runs on
> testnet, where it uses TRON's Nile test network and test USDT with no value.
> It is not offered on mainnet: the swap contract has to pass an independent
> audit and be deployed there first.

This chapter covers what is different about USDT. Everything else — the
Corkboard, making and taking offers, tracking a swap — works as described in
the chapters before.

## What is different

A Bitcoin wallet is a set of coins, each with its own address. A TRON wallet
is **one account with one address**, and that account holds two things:

- **USDT**, the token you trade.
- **TRX**, TRON's own coin. Every transaction on TRON is paid for in TRX,
  including every transaction that moves USDT. An account with USDT and no
  TRX cannot move its USDT.

So to trade USDT you need both in the account: the USDT, and some TRX for the
fees. Satchel shows both and tells you when the TRX does not cover a swap.

During a swap your USDT is not sent to the other trader. It is locked in a
**swap contract** on TRON, which pays it to the other trader when they prove
the swap went through, or back to you after the safety timelock if it did not.
This is the same promise a Bitcoin swap makes, kept by a contract instead of a
Bitcoin script.

## Connecting USDT

Open **Settings → Coins** (or the coin dialog at first launch) and choose
**Tether USD (TRON)**. Instead of a node or Electrum servers, USDT asks for
**network addresses**: the web addresses of TRON nodes that Satchel reads the
chain from and sends transactions through.

The form comes filled in with public addresses that need no account. Press
**Check address**: Satchel asks each one whether it serves the right network
and whether the USDT token and the swap contract exist there. Then **Save**.

You can list several addresses, one per line. Satchel uses up to three at a
time and keeps the rest as backups:

- If one stops answering, a backup takes its place.
- Anything a swap decision depends on — is the other side's lock there, has
  it been paid out, what time is it on the chain — is asked of all active
  addresses, and Satchel acts only when their answers agree.

The **Network** page has a tab for USDT that lists each address with its state
(healthy, down, untested), whether it is in use or a backup, and its response
time.

Your keys never leave your machine. The addresses see the transactions you
send and the account you ask about, as any public node does.

## The USDT wallet

On the **Wallets** page the USDT card shows the USDT balance and, below it,
the TRX the account holds for fees, for example *"290 TRX for fees"*. The line
turns amber when the TRX would not cover a swap; hover over it to see how much
a swap asks for.

- **Receive** shows your one address, as text and as a QR code. It never
  changes. USDT and TRX are both received on it.
- **Send** sends USDT. There is no fee to choose: TRON sets it, and it is paid
  in TRX. The dialog shows the expected fee before you confirm.
- **Send TRX** sends TRX out of the account, for when you want to empty it.
  Satchel refuses to send TRX that a running swap still needs for its fees.
- **Activity** lists what the account has done: USDT and TRX received and
  sent, the steps of each swap (locked, received, refunded), and what each
  cost in TRX. Click a transaction id to copy it.

The Activity list is read from one of the network addresses and is there for
your information; balances and swaps do not depend on it. Not every TRON node
keeps such a history. If none of your addresses does, the dialog says so. The
addresses Satchel suggests include one that does.

The account is derived from your recovery phrase, like every other Satchel
wallet. Restoring the phrase restores the account. Other TRON wallets that
accept a recovery phrase find the same account under the standard TRON path.

## How much TRX you need

A swap costs TRX on the USDT side:

- **Selling USDT** you pay for locking it in the swap contract, about 15 TRX
  on the test network, and for taking it back if the swap is refunded.
- **Buying USDT** you pay for collecting it from the swap contract, about
  6 to 8 TRX.

Satchel shows the expected cost in the review step before you post or take an
offer. It also keeps a safety margin: it will not start a swap unless the
account holds enough TRX to finish it **and** to get out of it again. A swap
that could lock your USDT and then be unable to pay for its own refund is
refused before anything is locked. The review step tells you when this is the
reason and how much TRX is missing.

TRON prices its fees in a unit called *energy*, and an account can also obtain
energy by staking TRX instead of paying per transaction. Satchel works with
either; it does not stake for you.

## Following a USDT swap

A swap with USDT shows on the **Swaps** page like any other. Two things read
differently in **Show on-chain detail**:

- The USDT side shows the **swap contract** address instead of a funding
  transaction. Every USDT swap uses the same contract; yours is one entry in
  it.
- If you locked the USDT, the transaction that did so is shown next to it.

Swaps with USDT always use the **Standard (HTLC)** swap type. The private
Taproot type needs both sides to be Bitcoin-style chains.

## If something goes wrong

**"Not enough TRX"** when posting or taking an offer: send TRX to your USDT
address. The message says how much a swap asks for.

**A swap pauses for about a minute after a USDT lock**: TRON treats a transaction as final about a
minute after it is included. Satchel waits for that before it relies on a
lock, on either side.

**A network address is down**: Satchel switches to a backup by itself. If all
are down, nothing is lost: the swap waits, and continues when an address
answers again. Your timelocks are counted in hours for this reason. Add more
addresses in **Settings → Coins** if this happens often.

**The other trader disappears**: after the safety timelock Satchel takes your
USDT back out of the swap contract by itself, as it does with Bitcoin. Keep
Satchel running, or start it again before long; the refund needs the app and
some TRX in the account.

**You lost the machine mid-swap**: restore the recovery phrase on another
machine. The swap is found again and can be completed or refunded from there,
as for Bitcoin swaps (see *Tracking Your Swaps*).
