# The Noticeboard Abstraction

A *noticeboard* is where offers are advertised and coordination messages are
relayed. Pact treats the noticeboard as a pluggable transport behind a single
trait, so the swap engine does not care whether an offer travelled over an HTTP
Corkboard or a set of Nostr relays. Everything crossing the boundary is a
transport-agnostic, signed `Envelope` (see the chapter "Wire Format
(pact-proto)"); the relay carries only opaque, end-to-end-sealed blobs.

This chapter covers the trait itself, its two shipped implementations, and the
fan-out/browse model that lets two parties trade as long as they share *one*
board.

## The `Noticeboard` trait

The trait lives in `libswap` at `pact/libswap/src/board.rs`. It has five
required methods — there is no reputation, scoring, or accounts surface
anywhere on it — plus three with default implementations that only one of the
two transports overrides:

```rust
pub trait Noticeboard {
    fn post_offer(&self, offer: &Envelope) -> Result<String>;
    fn offers(&self) -> Result<Vec<Envelope>>;
    fn revoke(&self, revocation: &Envelope) -> Result<()>;
    fn relay_send_blob(&self, to: &str, blob: &str) -> Result<()>;
    fn relay_poll(&self, poll: &Envelope) -> Result<Vec<(i64, String)>>;

    // Defaulted:
    fn relay_send_authenticated(&self, envelope: &Envelope) -> Result<()>;
    fn publish_snapshot(&self, swap_id: &str, sealed_blob: &str, seq: u64) -> Result<()>;
    fn tombstone_snapshot(&self, swap_id: &str) -> Result<()>;
}
```

| Method | Purpose |
|---|---|
| `post_offer` | Publish a signed `offer` envelope. Returns the offer id (the envelope `swap_id`). |
| `offers` | List the board's currently active offers (signed `Envelope`s). |
| `revoke` | Withdraw one of our own offers via a signed `revoke` envelope. |
| `relay_send_blob` | Store-and-forward a pre-*sealed* blob to recipient `to` (an x-only identity pubkey, hex). The blob is opaque to the board. |
| `relay_poll` | Fetch our coordination mail. Takes a signed `relay_poll` envelope (proving we own the recipient identity); returns `(cursor, blob)` pairs. |
| `relay_send_authenticated` | What the engine actually calls to send mail: takes a signed `relay_post` envelope whose body is `{ to, blob, created }`. The default unwraps it and calls `relay_send_blob`; the HTTP Corkboard overrides it to post the signed envelope, because the Corkboard only accepts signed relay deposits. |
| `publish_snapshot` / `tombstone_snapshot` | Publish, and later delete, an encrypted-to-self rescue snapshot of a live swap. Nostr only; a no-op by default (the HTTP board has no rescue channel). |

> **Note** — The trait is deliberately **not** `Send + Sync`. Boards are built
> on demand and used synchronously inside a single engine call — no `await`, no
> thread hop. `NostrBoard` also borrows the engine's SQLite `Store`, whose
> connection is `!Sync`.

### Sealed relays, signed offers

The split between offers and relay is intentional:

- **Offers are public and signed.** Anyone may read them; the BIP340 signature
  proves the maker authored the terms, and listings cannot be forged.
- **Relay messages are sealed.** `relay_send_blob` only ever carries a
  `PACTSEALED1:` blob produced client-side. A board operator sees the recipient
  pubkey and ciphertext — never the message type or contents. There is no
  plaintext relay path. (Sealing is covered in "Wire Format (pact-proto)".)
  What an operator learns about the *sender* differs by transport: a Nostr
  relay sees only a one-time key, while an HTTP Corkboard requires each
  deposit to be signed and therefore sees the sender's identity key (see
  "Corkboard (self-hostable board)").

## The two implementations

### `BoardClient` — HTTP Corkboard

`BoardClient` (`board.rs`) speaks the Corkboard HTTP API over a base URL. Each
trait method maps to one HTTP call:

| Method | HTTP call |
|---|---|
| `post_offer` | `POST <base>/v1/offers` → `{ "offer_id": … }` |
| `offers` | `GET <base>/v1/offers` → `{ "offers": [ … ] }` |
| `revoke` | `POST <base>/v1/offers/revoke` |
| `relay_send_authenticated` | `POST <base>/v1/relay` with a signed `relay_post` envelope (body `{ "to", "blob", "created" }`) |
| `relay_poll` | `POST <base>/v1/relay/poll` → `{ "messages": [ … ] }` |

Here `cursor` is the Corkboard's own autoincrement row id. `BoardClient` still
has a `relay_send_blob` that posts a bare `{ "to", "blob" }`, but a current
Corkboard rejects it; the engine never uses that path. The full wire surface
is documented in the chapter "Corkboard (self-hostable board)".

### `NostrBoard` — local buffer over Nostr

`NostrBoard` (`pact/libswap/src/nostr_board.rs`) implements the same trait but
performs **no network I/O at all**. Every method reads or writes the engine's
`nostr_*` SQLite buffers:

- `post_offer` / `revoke` push a row onto `nostr_outbox`.
- `offers` reads the active rows of `nostr_offer_cache`.
- `relay_send_blob` queues a gift-wrap for the recipient on `nostr_outbox`.
- `relay_poll` reads `nostr_inbox` past the cursor.

A separate background service (`pactd/src/nostr_service.rs`) drains the outbox to
relays and fills the inbox/cache from subscriptions. Because the inbox uses a
local autoincrement id, `relay_poll` returns the *exact* `(i64, blob)` contract
the HTTP board does, so the engine's cursor/dispatch loop is shared unchanged.
The relay-to-event mapping is covered in "Nostr Transport (pact-nostr)".

## Fan-out vs browse

The engine wires every configured board into one list, via `boards()`
(`engine.rs`): one entry per comma-separated HTTP `--board-url`, plus a single
aggregate entry named `"nostr"` if any Nostr relay is configured. From there,
the two directions are asymmetric.

### POST fans out to **all** boards

When you post or relay, the engine seals once and loops over *every* configured
board. `relay_send_all` (`engine.rs`) is the canonical example:

```rust
fn relay_send_all(&self, to: &str, envelope: &Envelope) -> Result<()> {
    let blob = crate::board::seal_envelope(to, envelope)?;
    let relay = self.signed_envelope(
        "relay_post",
        &envelope.swap_id,
        json!({ "to": to, "blob": blob, "created": local_now() }),
    )?;
    let mut sent = false;
    for (_, board) in self.boards()? {
        if board.relay_send_authenticated(&relay).is_ok() {
            sent = true;
        }
    }
    // … succeeds if ANY board accepted, else returns the last error
}
```

The same one sealed blob goes to all boards, wrapped in one signed
`relay_post`; the call **succeeds if any single board accepts it**. Offer posting fans out the same way. This is best-effort
redundancy: a flaky or hostile board cannot block you as long as one path works.

### Browse selects **one** board

Browsing is per-board selection. `list_board_offers(sel)` (`engine.rs`, the
method behind the `boardlistoffers` RPC) picks the **one** board named `sel` (an
HTTP URL, or the literal `"nostr"`), defaulting to the first configured board if
`sel` is absent. It then filters out any offer you have locally revoked, and
every offer this build cannot trade (`offer_compatible`, `board.rs`): an
unknown protocol name, a `wire` epoch other than the one this build speaks
for that protocol, or a coin fingerprint (`give_fp` / `get_fp`) that differs
from this build's definition of a coin it knows — including a missing
fingerprint for any coin other than `btcx`, `btc` and `ltc`. The Nostr
ingest applies the same filter before an offer enters the local cache. An
offer in a coin this build does not know at all passes the filter and is
refused at take time with a clear message. A posting from an incompatible
release is therefore invisible, not shown with a warning. The UI browses one
board at a time; it does not merge listings across boards.

> **Note** — All Nostr relays collapse into a single logical board, keyed in the
> engine as `relay_cursor:nostr`. Whether you configure one relay or six, the
> browse view and the cursor treat them as one board. Adding relays adds
> redundancy, not separate listings.

## The key property: one board in common

Because posting fans out to every board while browsing reads one, two parties
need only **one board in common** to trade. The maker may post to a Corkboard
*and* a half-dozen Nostr relays; the taker only has to be watching one of them.
There is no global, canonical order book — just overlapping noticeboards, any
one of which is enough.

## The `relay_poll` cursor model

Coordination mail is pulled, not pushed. Each board exposes a **per-board
monotonic cursor**:

- The engine persists the highest cursor it has processed per board
  (`relay_cursor:<board>`), so a poll only ever returns *new* messages.
- For the HTTP Corkboard the cursor is the `relay` table's `AUTOINCREMENT` id;
  for Nostr it is the local `nostr_inbox` autoincrement id. Either way,
  `relay_poll` returns `Vec<(i64, String)>` of `(cursor, blob)`.
- The poll envelope is **signed** (type `relay_poll`, with `body.since_id`),
  proving the caller controls the recipient identity, so no one can read another
  party's mailbox.

## What a maker can refuse: the blocklist

The engine keeps a per-merchant list of blocked identity keys (`setblocklist`
/ `getblocklist`, see "API: Board, Private Offers & Fees"). It acts on
*incoming takes of your own offers*: a take from a blocked identity is
dropped silently — no reject is sent, so to the blocked party the maker
simply looks unresponsive, and the offer stays live for everyone else. The
only trace is a local `take-blocked` tick event. The check runs before the
duplicate, staleness and lifecycle guards, so none of their replies can leak
to a blocked sender. The list does not filter what you see on a board;
taking a blocked maker's offer remains the front-end's decision.

> **Tip** — A board reset (the SQLite file replaced) would leave a stale cursor
> *ahead* of every message on the fresh board. The Corkboard guards against this
> by serving from `0` whenever the polled cursor exceeds the maximum id it
> holds. See "Corkboard (self-hostable board)".
