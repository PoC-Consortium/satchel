# Self-Hosting a Corkboard

**Corkboard** is the self-hostable alternative to Nostr (see [Transports](Transports)): a single axum + SQLite binary that stores signed offers and blind-relays encrypted blobs. No accounts, no fees, no custody, and it never matches trades. Communities run one when they want their own noticeboard.

For the full chapter see the **Pact handbook "Corkboard" chapter**: <https://github.com/PoC-Consortium/satchel/tree/master/docs/handbook-pact>.

## Build and run

```sh
cd corkboard
cargo run -- --listen 127.0.0.1:9780 --db corkboard.sqlite
```

`--listen` defaults to `127.0.0.1:9780` and `--db` to `corkboard.sqlite`. Bind a public address and put it behind TLS to let others reach it.

## HTTP endpoints at a glance

| Method | Path | Purpose |
|---|---|---|
| `GET` | `/health` | Liveness — returns `"ok"`. |
| `POST` | `/v1/offers` | Submit a signed offer envelope → `{ "offer_id": … }`. |
| `GET` | `/v1/offers` | List unexpired, unrevoked offers, newest first, at most 500 (filter by `give`/`get`/`network`). |
| `POST` | `/v1/offers/revoke` | Revoke your own offer (signed). |
| `POST` | `/v1/relay` | Deposit a sealed blob for a recipient, inside a signed `relay_post` envelope (content-blind store-and-forward). |
| `POST` | `/v1/relay/poll` | Fetch sealed blobs addressed to you (signed; up to 100 per poll). |

Every write and the poll require a valid BIP340 envelope signature — offers, revocations, relay deposits and polls alike. A relay deposit must carry a signed creation time no older than 24 hours. Max blob size 64 KiB. An offer's lifetime counts from its **signed** creation time (default 24h, capped at 7 days), so re-submitting the same offer never extends it, and a revoked offer stays revoked for its whole validity window.

Storage is capped so one client cannot fill the board: at most 4,096 offers in total and 128 per identity; at most 8,192 relay blobs in total, 256 per recipient and 256 per sender. Relay blobs are pruned after 7 days. Re-sending something already stored succeeds even at the cap.

## What it stores — and never sees

- **Stores:** signed public offers (id, identity, envelope, expiry) and blind relay blobs (recipient, sender identity, ciphertext).
- **Never sees:** your keys, your funds, or any plaintext coordination. Relay blobs are sealed client-side (`PACTSEALED1`); the operator only ever sees the sender's and the recipient's public keys and the ciphertext.

A malicious or flaky board can withhold or drop messages, but cannot steal — funds are protected by on-chain timelocks, not by trusting the board.

## Pointing clients at it

- **pactd:** `--board-url http://your-host:9780` (comma-separate multiple boards).
- **Satchel:** **Settings → Network** → add the URL under **Corkboards**, then **Save & reconnect**.

## See also

- [Transports](Transports) · [Running pactd](Running-pactd) · [Building from Source](Building-from-Source)
