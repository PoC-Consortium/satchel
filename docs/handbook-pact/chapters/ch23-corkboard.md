# Corkboard (self-hostable board)

*Corkboard* is the HTTP noticeboard: a single `axum` + SQLite binary that anyone
can run. It is deliberately dumb. It stores and serves signed offer envelopes and
blind relay blobs, and does nothing else — it never matches orders, never
executes a trade, never holds keys or funds, charges no fees, and has no
accounts. Humans pick offers; the swap happens entirely between the two `pactd`
instances. Running multiple independent operators is the goal (a Bisq-style
model), which is why two parties need only one board in common (see "The
Noticeboard Abstraction").

The source is `corkboard/src/main.rs`.

## Running it

```sh
corkboard --listen 127.0.0.1:9780 --db corkboard.sqlite
```

| Flag | Default | Meaning |
|---|---|---|
| `--listen` | `127.0.0.1:9780` | Bind address. |
| `--db` | `corkboard.sqlite` | SQLite database path (created if absent). |

The database is created on first run. The process serves until interrupted
(graceful shutdown on Ctrl-C).

## HTTP API

All write endpoints require a valid BIP340 envelope signature
(`pact_proto::envelope::verify`), so listings cannot be forged. The board never
talks to any chain — proof-of-funds verification is the *client's* job.

| Method | Path | Request | Response |
|---|---|---|---|
| `GET` | `/health` | — | `"ok"` |
| `POST` | `/v1/offers` | Envelope (`type=offer`) | `{ "offer_id": <swap_id> }` |
| `GET` | `/v1/offers` | query `give`, `get`, `network` (all optional) | `{ "offers": [Envelope…] }` |
| `POST` | `/v1/offers/revoke` | Envelope (`type=revoke`) | `{ "revoked": <bool> }` |
| `POST` | `/v1/relay` | Envelope (`type=relay_post`, body `{ "to": <x-only hex 32B>, "blob": <string>, "created": <unix secs> }`) | `{ "id": <i64> }` |
| `POST` | `/v1/relay/poll` | Envelope (`type=relay_poll`, `body.since_id`) | `{ "messages": [ { "id": <i64>, "blob": <string> }… ] }` |

Notes on each:

- **`POST /v1/offers`** takes the offer's lifetime from the **signed** body,
  never from the time of receipt: `created` is required (and may be at most
  five minutes in the future), the offer expires at `created + ttl_secs`
  (24h when `ttl_secs` is omitted, capped at seven days), and an offer that
  has already expired is rejected. Re-posting the byte-identical envelope is
  an accepted no-op that does not renew anything; the same `offer_id` with
  different content or another identity is refused ("conflicting offer
  identity"), and so is a re-post of an offer that was revoked ("offer
  revoked").
- **`GET /v1/offers`** returns only unrevoked, unexpired offers, newest first,
  `LIMIT 500`. The `give`/`get`/`network` query params filter on the offer
  body's `give_asset`/`get_asset`/`network`, before the limit is applied.
- **`POST /v1/offers/revoke`** flips `revoked` only on the signer's *own* offer
  (matched on `offer_id` **and** `identity`); `revoked` reports whether a row
  changed. The revoked row is kept as a tombstone until the offer's signed
  expiry, so a replayed publication cannot bring the offer back.
- **`POST /v1/relay`** is the **blind deposit**. It must be a signed
  `relay_post` envelope; `body.created` may be at most five minutes in the
  future and at most one day old. It stores `{ to, blob }` together with the
  signer's identity and returns the row id. Depositing the same blob for the
  same recipient again returns the existing id. The board never inspects the
  blob.
- **`POST /v1/relay/poll`** is signed; it returns only the caller's own mail with
  `id > since_id`, `LIMIT 100`.

## Storage model

Two tables (`open_db`), shown here in their current shape:

```sql
CREATE TABLE offers (
    offer_id  TEXT PRIMARY KEY,
    identity  TEXT NOT NULL,
    envelope  TEXT NOT NULL,
    created   INTEGER NOT NULL,
    expires   INTEGER NOT NULL,
    revoked   INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE relay (
    id        INTEGER PRIMARY KEY AUTOINCREMENT,
    recipient TEXT NOT NULL,
    blob      TEXT NOT NULL,
    created   INTEGER NOT NULL,
    sender    TEXT NOT NULL DEFAULT ''
);
```

The `relay.id` autoincrement is the cursor returned by `relay_poll`; the engine
persists the highest id it has seen. `sender` is the identity that signed the
deposit. A database written by an older Corkboard is migrated on start: the
`sender` column is added, and every stored offer's `created`/`expires` are
recomputed from its signed body (offers that no longer validate are deleted).

Rows do not live forever. Before each write the board prunes offers past
their expiry and relay messages older than **seven days**. The relay is a
mailbox for a swap in progress, not an archive.

## Limits and errors

| Constant | Value | Effect |
|---|---|---|
| `MAX_BLOB_BYTES` | 64 KiB | Relay blobs larger than this are rejected. The relay is for coordination envelopes, not file transfer. |
| `DEFAULT_OFFER_TTL_SECS` | 24h | Offer TTL when the body omits `ttl_secs`. |
| `MAX_OFFER_TTL_SECS` | 7 days | `ttl_secs` is clamped to a week — offers are not archives. |
| Clock tolerance | 5 minutes | How far in the future a signed `created` (offer or relay deposit) may lie. |
| Relay deposit freshness | 1 day | A `relay_post` older than this is rejected. |
| Relay retention | 7 days | Stored relay messages older than this are pruned. |
| Offer quota | 4096 total, 128 per identity | Further offers are rejected ("offer storage quota exceeded"). Revoked rows count until they expire. |
| Relay quota | 8192 total, 256 per recipient, 256 per sender | Further deposits are rejected ("relay storage quota exceeded"). |

All errors are returned as **HTTP 400** with a body of
`{ "error": <message> }`. Examples: a `to` that is not a 32-byte x-only pubkey, a
blob over 64 KiB, an envelope whose `type` does not match the endpoint, a
stale or future-dated `created`, or a full quota.

The quotas bound what one identity can make the board *store*. They are not
rate limiting: an operator exposing a board to the internet should still put
it behind a reverse proxy that limits requests.

## Blind relay

The relay is content-blind. A blob arrives pre-sealed (`PACTSEALED1:` — ephemeral
ECDH + ChaCha20-Poly1305, sealed in the client) and the board stores and forwards
the ciphertext verbatim. The operator can see *that* recipient X has mail, how
big it is, and which identity key deposited it (deposits are signed), never
*what* it says. If that link between two identities matters to you, use the
Nostr transport, where each message is published under a one-time key.
Sealing is covered in "Wire Format (pact-proto)".

## Reset hygiene

If a board's SQLite file is wiped or replaced, a returning client's saved cursor
could be *ahead* of every message on the fresh board, silently swallowing all new
mail. `relay_poll` guards against this: if the caller's `since_id` exceeds the
maximum id the board still holds for that recipient, it serves from `0`. Ids are
`AUTOINCREMENT` (never reused), so re-serving can only hand the caller mail it
has not seen or has already processed (handlers are idempotent). The poll is
signed, so this only ever re-serves the caller's own mail.

## Auth model

- **Writes to offers** (`/v1/offers`, `/v1/offers/revoke`) require a valid BIP340
  envelope signature. Revocation additionally checks the offer's `identity`
  matches the signer.
- **`/v1/relay` deposit is signed, but open to any identity.** Anyone holding
  a key may drop a sealed blob addressed to a pubkey — this is how a
  counterparty who has never met you reaches your mailbox. The signature does
  not restrict *who* may write; it gives the board a sender to apply quotas
  to and a signed timestamp to reject stale deposits by. Confidentiality
  comes from the seal, not from access control.
- **`/v1/relay/poll` is signed**, proving the caller owns the recipient identity,
  so strangers cannot drain someone else's mailbox.
- `GET /health` and `GET /v1/offers` are unauthenticated reads.

## Self-hosting walkthrough

1. **Build and run** the board (it is its own Cargo workspace, so from the
   repository root):

   ```sh
   cargo run --manifest-path corkboard/Cargo.toml -- \
         --listen 127.0.0.1:9780 --db corkboard.sqlite
   ```

2. **Verify** it is up:

   ```sh
   curl -s http://127.0.0.1:9780/health   # -> ok
   ```

3. **Point `pactd` at it** with `--board-url` (comma-separate to use several):

   ```sh
   pactd --data-dir ~/.pact --board-url http://127.0.0.1:9780 \
         --coin btcx=… --coin btc=…
   ```

   In Satchel, add the URL under **Settings → Network → Corkboards** instead.

4. From there, posting an offer fans out to this board (and any others
   configured), and the two `pactd`s coordinate the swap through its blind relay.

> **Warning** — Board and clients must match. A current `pactd` signs its
> relay deposits (`relay_post`), which an older Corkboard does not understand,
> and a current Corkboard rejects the unsigned deposits of an older client.
> Upgrade a self-hosted board together with the clients that use it.

> **Tip** — To expose a board beyond loopback, bind it to a routable address with
> `--listen` and front it with your own TLS terminator. The board itself is plain
> HTTP and does no transport encryption; the *payloads* it relays are already
> end-to-end sealed.
