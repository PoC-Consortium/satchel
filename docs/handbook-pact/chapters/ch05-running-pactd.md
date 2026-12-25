# Running pactd

`pactd` is the swap daemon — the long-lived process that exposes the `libswap`
engine over JSON-RPC 2.0, persists state in SQLite, and runs the scheduler that
auto-redeems, auto-refunds, and RBF-fee-bumps with no human present. This
chapter is the operator's reference: the full command line, every flag, RPC
authentication, and the scheduler model.

## Synopsis

`pactd` is a JSON-RPC 2.0 daemon served over **HTTP POST `/`** (plus an
unauthenticated `GET /health`), loopback-only:

```text
pactd [--data-dir <DIR>] [--coins-dir <DIR>] [--coin <id>=<url[,url]> ...]
      [--coin-config-file <FILE> [--delete-coin-config-file]]
      [--coin-confs <id>=<N> ...] [--listen <addr:port>] [--network <net>]
      [--board-url <url[,url]>] [--nostr-relay <wss://…[,…]>] [--manual-fund]
      [--tick-secs <s>] [--once] [--auto-init] [--merchants]
```

No flag is required. With no `--coin`, the daemon starts but cannot move funds
on any chain until a backend is attached.

## Flags

| Flag | Type | Default | Meaning |
|---|---|---|---|
| `--data-dir` | path | platform default | Data directory holding the seed, SQLite state, `.cookie`, and `pact.conf`. In `--merchants` mode this is the *parent* of `merchants/<id>/`. Defaults bitcoind-style to `%APPDATA%\Pact` (Windows), `~/Library/Application Support/Pact` (macOS), `~/.pact` (elsewhere), with mainnet at the root and `testnet`/`regtest` nested beneath — `pact-cli` autodiscovers the same location. |
| `--coins-dir` | path | none | A folder of user coin packs (`<DIR>/<coin_id>/coin.toml`) adding coins beyond the ones shipped with the build; loaded at startup as **unofficial** coins. A pack whose id collides with a shipped coin is ignored, and a bad pack is logged and skipped rather than refusing boot. Replaces the former `--coins-file`, which no longer exists. Satchel passes the `coins` folder next to its `satchel.json`. |
| `--coin` | repeatable `id=url[,url]` | none | Per-coin chain backend. An `http://` first URL is the wallet-qualified Core-RPC primary that funds swaps, and any further Electrum URLs (`tcp://` / `ssl://`) are light chain views. A list with **no** `http://` URL (Electrum-only) runs the coin **nodeless** — a bdk wallet on the Pact seed, with the first Electrum URL serving the wallet (see the chapter *Coins, Pairs & Capabilities*). The coin id must be in the registry; the last `--coin` for a given id wins. |
| `--coin-config-file` | path | none | A private file holding a JSON array of `--coin` argument strings (`["btc=http://user:pass@…", …]`), read in addition to any `--coin` flags. Keeps RPC credentials out of the process argument list; a launcher such as Satchel uses it. |
| `--delete-coin-config-file` | flag | false | Remove the `--coin-config-file` after it has been read successfully. |
| `--coin-confs` | repeatable `id=N` | network/spacing default | Per-coin confirmation depth (reorg finality). Clamped into the `[2, default]` band on mainnet/testnet — the default heuristic is also the maximum; regtest floors at 1. Gates auto-redeem and completion in v1 and v2. Omitted coins use the default (see the chapter *Coins, Pairs & Capabilities*). |
| `--listen` | `addr:port` | `127.0.0.1:9737` | JSON-RPC listen address. **Must be loopback** — this is enforced; a non-loopback address aborts boot. |
| `--network` | string | `regtest` | One of `regtest`, `testnet`, `mainnet`. |
| `--board-url` | string | none | Corkboard base URL(s), comma-separated (the HTTP transport). |
| `--nostr-relay` | string | none | Nostr relay `wss://…` URL(s), comma-separated. Runs **alongside** any `--board-url`; empty or absent disables it. |
| `--manual-fund` | flag | false | A test and command-line switch. Without it `pactd` locks our leg of every agreed swap by itself. With it, a standard (HTLC) swap between two Bitcoin-family coins waits for the `fund` command, which the end-to-end harness uses to step through a swap and break it between steps. Adaptor swaps and swaps with a token leg (USDT) always lock by themselves, whatever this says. Satchel never passes it. |
| `--tick-secs` | u64 | `30` | Scheduler interval in seconds; `0` disables the background loop entirely. |
| `--once` | flag | false | Run a single scheduler pass (`sync_board` + `tick`), print the resulting events as JSON, and exit. Exit code is `1` if any event has `action == "error"`. |
| `--auto-init` | flag | false | Create the seed + state on first run (flat layout). No-op if a seed already exists. If `PACT_PASSPHRASE` is set, the new seed is encrypted under it. |
| `--merchants` | flag | false | Use the nested `merchants/<id>/` layout with an in-process registry. Without it, the legacy **flat** layout (one seed in the data-dir root) is used. Ignored once a flat seed already exists. |

> **Note** — The default `--network` is `regtest`. For a real deployment you
> must set `--network mainnet` (or `testnet`) explicitly; the network selects the
> chain params, the timelock-margin profile, and the confirmation-depth
> defaults.

> **Warning** — `--listen` is loopback-enforced by design. Do not try to bind a
> routable address to share a daemon — it will refuse to start. The RPC has no
> remote-access model; see the chapter *Architecture & Trust Boundaries*.

> **Note** — Locking is automatic: once a swap is agreed, `pactd` locks our
> leg by itself. That is safe as a default because offers are one-shot: a taken
> offer cannot be re-taken, so a maker's exposure is bounded by the size of the
> offers they posted. What it can cost is time: a counterparty who then never
> locks leaves our coins waiting for the refund timelock. `--manual-fund` is not
> a way around that for users; it exists so tests can choose the moment of the
> lock, and it applies to standard swaps between Bitcoin-family coins only.

## The data-dir lock and machine identity

Two further artifacts live at the data-dir root from the first run:

- **`.lock`** — on startup `pactd` takes an **exclusive** advisory OS lock on
  `<data-dir>/.lock` (Bitcoin-Core-style) and refuses to start if another
  daemon already holds it. One data directory is one daemon, never two.
- **`machine.json`** — this install's random per-install **derive scope**,
  generated on first run. It partitions key derivation between machines
  sharing one seed, so a failover or standby install never derives the same
  swap secrets as another machine. See the chapter "Seeds, Wallets &
  Merchants" and `docs/design/MULTI_MACHINE_122.md`.

## Logging

`pactd` writes its `tracing` output to **both** stdout and a rolling daily file
at `<data-dir>/logs/pactd.log.<date>` (for example
`logs/pactd.log.2026-06-20`). The file exists because a managed daemon spawned
by Satchel has no stdout capture, so the file is the only record of what the
engine did.

- The scheduler tags every swap event (`tracing::info!(swap, action, detail)`),
  so swap narration is captured per swap. The `dumpswap` RPC extracts the lines
  for one `swap_id` from these files.
- Verbosity follows `RUST_LOG` (an `EnvFilter`); the default level is `INFO`.
- **No secrets are ever logged.** Seeds, passphrases, the v1 preimage, and
  MuSig2 nonces are never passed to `tracing`, so the log file is safe to share
  for diagnostics.

## RPC authentication

Authentication is HTTP Basic, modelled on `bitcoind`:

- **Cookie (always on).** On startup `pactd` writes `<data-dir>/.cookie`
  containing `__cookie__:<32-byte hex>`, regenerated per run, and removes it on
  clean shutdown. Local clients (the CLI, Satchel) read this file — this is the
  zero-config default.
- **`pact.conf` (optional).** A `<data-dir>/pact.conf` file of `key = value`
  lines (`#` for comments) may set `rpcuser` and `rpcpassword`; those credentials
  are accepted *alongside* the cookie.
- Both forms are expanded to `Basic <base64(user:pass)>` and compared in
  constant time. The `GET /health` endpoint is unauthenticated.

> **Note** — To open a *passphrase-encrypted* seed at boot without an
> interactive unlock, set the `PACT_PASSPHRASE` environment variable; the
> daemon uses it to decrypt the seed on startup. See the chapter *Seeds, Wallets & Merchants*.

The default RPC port is **9737**. (Coin peer-to-peer ports live in each coin's
chain params and are unrelated to the RPC port.)

## The scheduler tick model

`pactd` runs a background loop that fires every `--tick-secs` seconds (default
`30`). Each pass syncs the configured boards/relays (publishing the outbox,
pulling new offers and inbound sealed messages), imports other same-seed
machines' swaps as read-only *followed* records, and then runs the engine
`tick`, which advances every live swap's state machine — funding when due,
redeeming when the secret is available, fee-bumping a stuck transaction, and
broadcasting a refund when a timelock deadline passes. It finishes by
refreshing your own offers (rolling their relay expiry, retiring expired
ones). The first pass after a merchant becomes usable also runs the one-time
revoke-on-open sweep of your offers and the read-only rescue check (see the
chapters "API: Board, Private Offers & Fees" and "Seeds, Wallets &
Merchants"). This is the mechanism that makes swaps *unattended*:
once a swap is underway, the scheduler will redeem your winnings and refund your
losses without any further RPC calls.

Setting `--tick-secs 0` disables the loop; the engine then advances only when
you call `tick` (or run with `--once`). The offer refresh and the
revoke-on-open sweep belong to the background loop only. That is useful for tests and for
externally orchestrated setups, but for a normal deployment leave the scheduler
running — a disabled scheduler means **no auto-refund**, which can lose funds if
a counterparty disappears.

> **Warning** — Do not run a mainnet maker with `--tick-secs 0` and walk away.
> The auto-refund safety net only fires on scheduler ticks; with the loop off, a
> stalled swap will sit unrefunded until you manually tick it.

## Example invocations

A regtest daemon that auto-creates its seed and runs over a local Corkboard:

```sh
pactd --data-dir ./data \
      --network regtest \
      --auto-init \
      --coin btcx=http://user:pass@127.0.0.1:19443/wallet/swap \
      --coin btc=http://user:pass@127.0.0.1:18443/wallet/swap \
      --board-url http://127.0.0.1:9780
```

A more realistic mainnet-shaped daemon: nested merchant layout, an encrypted
seed opened from the environment, the default Nostr transport, and an explicit
per-coin confirmation override:

```sh
PACT_PASSPHRASE='…' pactd \
      --data-dir /var/lib/pact \
      --network mainnet \
      --merchants \
      --coin btcx=http://user:pass@127.0.0.1:9332/wallet/swap \
      --coin btc=http://user:pass@127.0.0.1:8332/wallet/swap \
      --coin-confs btc=6 --coin-confs btcx=10 \
      --nostr-relay wss://relay.example.com,wss://relay2.example.com \
      --tick-secs 30
```

Here `--merchants` puts each seed under `merchants/<id>/`, `PACT_PASSPHRASE`
unlocks the encrypted seed at boot, the two `--coin` flags attach
wallet-qualified Core-RPC backends that fund the swap legs, and `--coin-confs`
overrides the per-coin finality depth. The hosts, ports, credentials and
wallet names are placeholders: use your own nodes' RPC ports (each shipped
pack lists its coin's default as `connection.rpc_port`). Any coin can instead
be given Electrum URLs only (`--coin btc=ssl://host:50002,ssl://host2:50002`),
which is the only form `doge` and `pep` accept; on mainnet such a list needs
at least two servers. The defaults for coins, pairs, and
confirmation depth are explained in the next chapter.
