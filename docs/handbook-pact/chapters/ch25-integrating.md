# Building Your Own Front-End

Satchel is the reference desktop client, but it has no privileged access: it is
just one consumer of `pactd`'s JSON-RPC API. Anything Satchel does, your own
front-end — a CLI, a TUI, a web dashboard, a bot — can do, by speaking the same
JSON-RPC over loopback and authenticating with the cookie. This chapter is the
orientation for that; per-method detail lives in the API chapters ("API: Node,
Seed, Merchants, Coins", "API: v1 HTLC Swaps", "API: v2 Adaptor Swaps", "API:
Board, Private Offers & Fees").

## The integration contract

`pactd` is to the swap engine what `bitcoind` is to Bitcoin: a long-running
daemon you drive entirely over RPC. To integrate:

1. **Speak JSON-RPC 2.0 over loopback.** `POST /` with
   `{ "jsonrpc": "2.0", "id", "method", "params" }`. The listen address is
   `127.0.0.1:9737` by default and is enforced to be loopback. Params accept a
   positional array or a named object.
2. **Authenticate with the cookie.** `pactd` writes `<datadir>/.cookie` holding
   `__cookie__:<hex>` each run; pass it as HTTP Basic credentials. A `pact.conf`
   with `rpcuser`/`rpcpassword` is an alternative. `GET /health` is the only
   unauthenticated route. See "JSON-RPC Conventions" for the full handshake.
3. **Drive the same methods** Satchel does. There is no second, private surface.

> **Warning** — Never expose the `pactd` port directly to a network. It binds
> loopback only; if you need remote access, front it with your own authenticated,
> encrypted tunnel.

## A recommended app flow

A front-end typically walks this sequence. Each step maps to one or more RPC
methods; consult the API chapters for params and return shapes.

1. **Probe the daemon.** `getinfo` and `walletstatus` — is there a seed, is it
   encrypted, is it locked, what coins are configured, what network.
2. **Bring up the seed.** If no seed: `createseed` (or `generateseed` →
   `importseed` for a preview-then-confirm flow). If encrypted and locked:
   `unlock` with the passphrase (or set `PACT_PASSPHRASE` at boot).
3. **Select a merchant** if running nested mode (`--merchants`): `listmerchants`,
   then `createmerchant` / `loadmerchant`. All swap/board calls target the active
   merchant.
4. **Configure and check coins.** `listcoins` (live status, tip height, genesis,
   capabilities, `official`, `fingerprint`), `validatecoin` before saving a
   backend, `listpairs` to learn which pairs and protocols are available. Label
   coins with `official: false` — they come from a user pack nobody but the
   user has vouched for.
5. **Browse a board.** `boardlistoffers` (a single board per call — an HTTP URL
   or `"nostr"`), or build your own ladder from the returned offer envelopes.
6. **Post or take.** `boardpostoffer` to advertise; `boardtake` to take an offer;
   or `makeprivateoffer` / `takeoffer` for off-market slips.
7. **Poll and render.** Call `tick` on an interval to advance the scheduler and
   drain coordination mail, then `listswaps` / `listadaptorswaps` /
   `listpendingtakes` / `listmyoffers` to render state, and `swapprogress`
   for live confirmation counts. Treat a swap as finished only when its
   record carries `settled: true`: a `completed` or `refunded` record that is
   not yet settled still has a transaction the engine is getting confirmed,
   and it can still change if that transaction loses a race.

## What the front-end owns vs what `pactd` owns

The division of responsibility is strict and worth internalizing:

| The front-end owns | `pactd` owns |
|---|---|
| Presentation: order-book ladder, swap cards, balances, forms. | The seed and all keys; they never leave the daemon. |
| Input validation for UX (amounts, pair selection). | Funding, redeeming, and **refunds** — the on-chain transactions. |
| When to call `tick` / how often to poll. | The scheduler that auto-funds, auto-redeems, and auto-refunds on the clock. |
| Choosing which board to browse. | Sealing, signing, and the noticeboard fan-out. |
| Storing UI preferences. | Swap state, timelock enforcement, fee bumping. |

In short: your front-end is a *view and a controller*. It never holds key
material and never has to implement swap safety — the engine enforces timelocks
and refunds whether or not any UI is attached.

## Adding a coin

A coin is a *coin pack*: a folder `coins/<coin_id>/` with a `coin.toml` and an
icon. There are two ways to add one, and neither needs engine code as long as
the chain is Bitcoin-Core-compatible and fits a mechanism the engine already
has (CLTV; P2WSH or P2SH HTLCs; a `bitcoin`, `pocx` or `auxpow` header
layout):

- **Ship it.** Add the folder, list its id in `coins/index.toml`, rebuild.
  The coin is official in the engine of every client built from that tree.
  A desktop client *shows* it by default only if its brand's `coins` list
  names it or the brand has no list: Satchel's list is `btcx`, `btc`, `ltc`,
  so the shipped `doge` and `pep` are hidden there by default, and a new coin
  needs adding to `brands/satchel/brand.json` to appear in Satchel from the
  start. A user can show every shipped coin anyway with the expert option
  "Show all coins" (Settings, Coins tab), so the list is a default, not a
  lock.
- **Drop it in.** Put the folder into the directory passed with `--coins-dir`
  (Satchel: the `coins` folder next to `satchel.json`) and restart. The coin
  loads as unofficial and can be traded only with someone who added the same
  pack, because both sides' coin fingerprints must match.

Get `capabilities`, `locktime_skew_secs` and `genesis_hash` right — the first
two are safety claims the engine cannot verify. The pack format is described
in the chapter "Coins, Pairs & Capabilities"; the authoritative reference is
`coins/README.md`, and the wiki page *Adding-Coins-and-Brands* walks through
it step by step.

## Building a branded client

If you want Satchel under your own name rather than a new front-end, you do
not fork the engine: you add a *brand profile*, a folder `brands/<name>/`
(`brand.json`, `logo.svg`, optional `icons/`, optional `wording/`), and build with
`SATCHEL_BRAND=<name>`. A brand sets the product name, window title, app
identifier (which is also the data folder), installer descriptions, the
managed engine's RPC port per network, the update repository, the user agent,
theme colours and, optionally, which shipped coins the face shows by default
(its users can still show the rest with "Show all coins"). A brand may also
reword the interface: `wording/<language>.json` is a flat map from a text key
(a dotted path in `satchel/ui/src/i18n/en.ts`) to the brand's text, and the
UI build rejects an unknown language, an unknown key or a placeholder the
standard text does not have.

A brand cannot change relays, board ids, wire epochs or coin parameters, and
`pactd` is built without any brand, so every branded client trades on the
same network with the same coin definitions as every other. Two brands can
be installed side by side when their identifiers and ports differ.
`brands/demo` ("Demo Swap") is a sample brand that CI builds and tests. See
`brands/README.md` and the wiki page *Adding-Coins-and-Brands*.

> **Note** — A front-end of your own that talks to a `pactd` you launch
> yourself needs none of this: brands concern the bundled desktop app and
> the default port and data folder `pact-cli` looks in.

## Threading and polling

- **`pactd` self-ticks.** With `--tick-secs` (default 30) the daemon runs its own
  scheduler loop; safety does not depend on your UI polling. A swap will refund
  on time even if your front-end is closed, as long as the daemon is running.
- **Poll `tick` for responsiveness.** Calling `tick` from your UI on a short
  interval makes state advance promptly (e.g. picking up a take, redeeming a
  newly confirmed leg) rather than waiting for the next self-tick. `tick` returns
  `{ events: [ … ] }` you can surface as activity.
- **Do not overlap your own polls.** RPC calls and the scheduler pass share
  one engine lock, so a call can wait while a tick talks to a slow chain
  backend. Wait for a poll to return before sending the next one instead of
  firing on a fixed timer.
- **One active merchant at a time.** RPC calls operate on the active merchant; do
  not assume concurrency across merchants within one process.

## Error handling

Errors come back as a JSON-RPC `error` object, never an HTTP error status for
business failures:

```json
{ "jsonrpc": "2.0", "id": 1,
  "error": { "code": -1, "message": "no active merchant — create or load one first" } }
```

`code` is `-32601` for an unknown method (with a *did-you-mean* suggestion)
and `-1` for everything else; the human-readable cause is in `message`. Common
ones to handle: `unknown method '<m>' — did you mean '<nearest>'? (see 'help')`,
`missing param '<name>'`, and
`no active merchant — create or load one first` (prompt the user to create or
load a merchant). Treat the presence of an `error` key — not the HTTP status — as
the failure signal.

> **Tip** — For the exhaustive list of methods, their parameters, and return
> shapes, work from the API chapters. This chapter only sketches the flow; those
> are the contract.
