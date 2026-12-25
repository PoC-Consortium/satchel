# Account Coins: USDT on TRON

An *account coin* is a token on a contract chain. The first one is
`usdt-tron`, Tether's TRC-20 token on TRON. It swaps against the Bitcoin-family
coins with the v1 protocol: the Bitcoin-family leg is the P2WSH HTLC of the
chapter "v1 HTLC Swaps", and the token leg is an entry in a hash-timelock
*contract* on TRON. The hashlock (`SHA-256`), the two timelocks (`T2 < T1`)
and the roles are the same on both legs, so the atomicity argument of v1 holds
unchanged.

> **Status.** The code is behind the cargo feature `account-coins`. The
> catalog lists `usdt-tron` for **testnet** (TRON's Nile network) and regtest
> only. It is not listed for mainnet: the swap contract has to be audited and
> deployed there first. Satchel's own `pactd` is built with the feature; a
> plain `cargo build -p pactd` is not.

## Building with the feature

    cargo build -p pactd -p pact-cli --features pactd/account-coins

Without the feature the adapter crate (`account-leg`) and its dependencies are
not compiled, `listcoins` shows no account coin, and an offer or handshake
that names one is refused. CI builds and tests both ways.

## What an account coin is made of

| | UTXO coin | Account coin |
|---|---|---|
| Definition | coin pack (`coin.toml`, genesis hash, address prefixes) | built-in entry: chain id, token contract, swap contract, finality rule, lock-time skew |
| Backend | Core RPC or Electrum servers | a list of HTTP endpoints of the chain's nodes |
| Wallet | many addresses | **one account**, at `m/44'/195'/0'/0/0` on the Pact seed |
| Fees | in the coin itself, at a feerate | in the chain's own coin (TRX), metered as *energy* and *bandwidth* |
| A lock | a transaction output | an entry in the swap contract, found by its terms |
| "Confirmed" | a block depth | in a *solidified* (irreversible) block |

The fingerprint of an account coin binds the family, the chain id, the token
contract, the swap contract, the decimals, the finality rule and the lock-time
skew. Two clients that disagree on any of these drop each other's offers, as
with UTXO coins.

## The swap contract

`PactHtlcTrc20` (source in `spike/usdt-tron/contracts/`, with its test suite)
holds every lock of the token on a network. One deployment serves all swaps.

| Call | Who | Effect |
|---|---|---|
| `newSwap(hashlock, receiver, amount, timelock)` | funder, after `approve` | pulls `amount` tokens in and records the lock under `id` |
| `claim(hashlock, funder, receiver, amount, timelock, preimage)` | anyone | pays the **receiver** if `sha256(preimage) == hashlock`; stores the preimage in `secrets[id]` |
| `refund(hashlock, funder, receiver, amount, timelock)` | anyone | pays the **funder** once `block.timestamp >= timelock` |
| `locks(id)` / `secrets(id)` | read | the lock's state; the preimage once claimed |

`id` is a hash of the five terms, so a lock is *found by its terms*: there is
no outpoint to exchange, and a lock with different terms than agreed is simply
not there. The engine never trusts a `funded` message for an account leg; it
reads the contract.

Two properties of the contract are worth knowing:

- **The preimage is contract state.** The side that learns the secret from
  the token leg reads `secrets(id)`. Every node serves contract state, where
  event logs are kept only by indexing services. The answer is
  self-verifying (`sha256(s) == hashlock`), so one endpoint's word is enough.
- **A token movement is judged by the contract's own balance.** USDT on TRON
  returns `false` from a `transfer` that succeeded. The contract therefore
  requires that the call does not revert and that its `balanceOf` changed by
  exactly the amount. A token that keeps a fee on transfer is refused.

`claim` has no upper time bound on chain. The engine supplies it: it does not
reveal the secret once the reveal margin before `T2` has passed (see
"Timelocks & Safety Margins").

## Endpoints

    pactd --coin usdt-tron=https://a.example,https://b.example,https://c.example

The list is treated like a list of Electrum servers: absence is tolerated,
disagreement is not.

- **Active set.** Up to three endpoints carry the traffic; the rest are
  standbys that are not contacted until an active one fails. A failure opens a
  backoff window (5 s, doubling to 5 min).
- **Network check.** Before anything else an endpoint is asked for its first
  block; one that serves another network is set aside.
- **Reads a swap decision rests on** — lock state, the chain clock, the
  irreversible block, a transaction's receipt — go to every active endpoint.
  `quorum` of them must answer and all answers must be equal. Quorum is **2 on
  mainnet** and 1 on test networks; coin setup refuses a mainnet list shorter
  than that.
- **Broadcasts** go through every active endpoint; one acceptance is enough,
  since the transaction is signed.
- **Display reads** (balances, prices, history) take the first answer.

`validatecoin usdt-tron <urls>` checks each endpoint on its own: it answers,
it is on the catalog's network, and the token and swap contracts exist there.
`serverstatus usdt-tron` lists each endpoint with its state, its role (`view`
= active, `standby`), latency and last error.

## The wallet account and its fee coin

`getnewaddress usdt-tron` returns the one address, every time. `listcoins`
describes the coin and the account:

| Field | Meaning |
|---|---|
| `kind: "account"`, `family: "tron"` | marks an account coin |
| `token_contract`, `htlc_contract` | the token and the swap contract on this network |
| `default_endpoints` | the list coin setup offers |
| `address`, `balance` | the account, and its token balance in base units (a decimal string) |
| `gas_symbol`, `gas_decimals`, `gas_balance` | the fee coin and what the account holds of it |
| `gas_reserve`, `gas_ready` | what a swap asks the account to hold for fees, and whether it does |
| `servers_total` / `_healthy` / `_down` | the endpoint list at a glance |

Sending:

    pact-cli sendtoaddress usdt-tron <address> <amount|all>   # the token
    pact-cli sendgas       usdt-tron <address> <amount>       # the fee coin

There is no feerate to pass. `estimatesendfee usdt-tron` returns the expected
cost of both in the fee coin. `sendgas` refuses to take the account below the
reserve while a swap on the coin is still open.

History:

    pact-cli listtransactions usdt-tron

returns `{ kind: "account", available, transactions: [...] }`, newest first.
Each row has `txid`, `timestamp`, `what` (`received`, `sent`, `swap_lock`,
`swap_claim`, `swap_refund`, `swap_in`, `approve`, `call`), `native` (the
amount is in the fee coin), `amount`, `incoming`, `counterparty`,
`fee_native`, `confirmed` and `failed`. The data comes from an endpoint that
keeps an index of accounts (TronGrid's `/v1/accounts` routes); a plain node
has none, and `available` is then `false`. This read is for display: one
endpoint's word is taken, and nothing in the engine depends on it.

## How a mixed swap runs

The state machine and the messages are those of v1. What differs is how each
step on the token leg is carried out.

| Step | Token leg |
|---|---|
| Fund | Always automatic, as in an adaptor swap: `--manual-fund` and the manual `fund` / `redeem` / `refund` commands do not apply. `approve` then `newSwap`, both from the wallet account. Idempotent: the contract is read first, and a lock already there is adopted. The lock's transaction id is kept on the record as `account_lock_txid`; the `htlc_*` output pointers stay empty. |
| Announce | the `funded` note of v1 is sent for either leg. It is a hint: the receiver never advances on it, and for the token leg it carries nothing the receiver needs |
| Verify the other side's lock | read `locks(id)` for the agreed terms at quorum; rely on it once it is in an irreversible block |
| Claim | `claim(...)` with the preimage |
| Learn the secret | read `secrets(id)` |
| Refund | `refund(...)` once the chain clock is past the timelock |

Before a token leg is funded, and before a swap is accepted at all, the
engine checks that the account can pay for a claim **and** a refund (energy
on hand, or TRX to burn for it). A swap that could lock tokens and then not
afford its own way out is refused up front. `estimateswapfees` reports the
expected cost per side in the fee coin.

The chain clock of TRON is the block timestamp, taken from the endpoints at
quorum (they must agree within 60 s; the earliest counts). The coin's
`locktime_skew_secs` (120 on TRON) widens the timelock margins the same way a
UTXO chain's median-time lag does.

Follow, takeover and seed-only rescue work as for v1 swaps: the wallet account
is the same on every machine with the seed, and a lock is found by its terms,
so a second machine needs no address history to find or settle it.

## Testing

| What | Where |
|---|---|
| Contract | `spike/usdt-tron` (`npm test`): the contract against a local TVM, including tokens that misbehave |
| Adapter | `account-leg` (`cargo test`): encoding, the endpoint list against stand-in servers, history rows |
| Engine | `cargo test -p libswap --features account-coins`: the mixed driver against an in-memory leg |
| End to end | `pact/harness/tests/usdt_tron.py`: real swaps, refunds, board offers, takeovers and rescues against a local TRON node (`docker run -d --name tre -p 9090:9090 tronbox/tre:dev`); `PACT_TRON_LIVE=1` runs the live set on Nile |
| By hand | `python -m play --tron` in `pact/harness`: the app against bots, with a refund drill |
