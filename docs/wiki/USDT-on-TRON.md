# USDT on TRON

Satchel can swap **USDT on TRON** (the TRC-20 token) against Bitcoin and Bitcoin-PoCX, as trustlessly as it swaps two Bitcoin chains.

> **Testnet only for now.** USDT is offered on testnet (TRON's Nile network, test USDT without value). It is not offered on mainnet until the swap contract has passed an independent audit and is deployed there.

For the full details see the handbooks: **Satchel**, chapter *USDT on TRON* <https://github.com/PoC-Consortium/satchel/tree/master/docs/handbook-satchel>, and **Pact**, chapter *Account Coins: USDT on TRON* <https://github.com/PoC-Consortium/satchel/tree/master/docs/handbook-pact>.

## What is different from a Bitcoin coin

- **One account, one address.** Your USDT wallet is a single TRON address on your Pact seed. It never changes.
- **Fees are paid in TRX.** Every TRON transaction, including one that moves USDT, is paid for in TRX from the same address. To trade USDT the address needs some TRX too.
- **No node, no Electrum.** USDT is reached through *network addresses*: public web addresses of TRON nodes. Satchel suggests a list; you can add your own.
- **A swap contract instead of a script.** During a swap the USDT sits in a contract on TRON that pays the other trader on proof, or you after the timelock.
- **Standard (HTLC) swaps only.** The private Taproot swap type needs two Bitcoin-style chains.

## Setting it up

1. **Settings → Coins → Tether USD (TRON)**. Keep the suggested network addresses or enter your own, one per line.
2. **Check address**, then **Save**. Each address is checked: right network, token and swap contract present.
3. On **Wallets**, press **Receive** on the USDT card and send USDT and some TRX to the address shown.

Satchel uses up to three addresses at a time and keeps the rest as backups. What a swap depends on is asked of all active addresses, and Satchel acts only when they agree. The **Network** page shows the state of each.

## Fees

| You are | You pay in TRX for | About (test network) |
|---|---|---|
| selling USDT | locking it; taking it back if the swap is refunded | 15 TRX |
| buying USDT | collecting it | 6 to 8 TRX |

Satchel will not start a swap unless the address holds enough TRX to finish it and to get out of it again. The review step says so when TRX is missing.

## Wallet

The USDT card shows the USDT balance and the TRX held for fees. **Send** sends USDT, **Send TRX** sends TRX, **Activity** lists transfers, swap steps and what each cost.

## For operators and developers

`pactd` needs the cargo feature `account-coins`:

```sh
cargo build -p pactd -p pact-cli --features pactd/account-coins
pactd --network testnet --coin usdt-tron=https://nile.trongrid.io,https://api.nileex.io,https://nile.tronstack.io
```

`listcoins`, `validatecoin`, `serverstatus`, `sendtoaddress`, `sendgas`, `listtransactions`, `estimateswapfees` and `estimatesendfee` answer for the coin. See the Pact handbook for the fields, the contract and the endpoint rules.
