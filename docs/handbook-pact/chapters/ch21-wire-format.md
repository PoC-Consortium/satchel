# Wire Format (pact-proto)

Every message that crosses a noticeboard — offers, takes, and the swap
handshake — is a single, signed JSON object called an *Envelope*. The
`pact-proto` crate (`pact-proto/src/`) defines the envelope, its canonical
encoding, the BIP340 signing rule, the sealed-blob format used by the blind
relay, and the private-offer slip codec. The crate is deliberately
chain-agnostic: it knows nothing about HTLCs or Taproot. Typed message *bodies*
live in the engine (`libswap`), keeping `pact-proto` a pure wire layer.

## The `Envelope` struct

Defined in `pact-proto/src/envelope.rs`:

```rust
pub struct Envelope {
    pub v: u32,
    #[serde(rename = "type")]
    pub msg_type: String,
    pub swap_id: String,
    /// 32-byte x-only identity pubkey, hex.
    pub from: String,
    pub body: Value,
    /// 64-byte BIP340 signature, hex. Empty until signed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sig: String,
}
```

| Field | Wire name | Meaning |
|---|---|---|
| `v` | `v` | Envelope version (`u32`). |
| `msg_type` | `type` | Message type (serde-renamed to `type` on the wire). |
| `swap_id` | `swap_id` | The swap this message belongs to. |
| `from` | `from` | Sender identity: a 32-byte BIP340 x-only pubkey, hex. |
| `body` | `body` | Opaque JSON payload; shape depends on `type`. |
| `sig` | `sig` | 64-byte BIP340 Schnorr signature, hex. Omitted entirely when empty. |

> **Note** — On the wire the field is `type`, not `msg_type`. The Rust field is
> renamed because `type` is a reserved word. When you craft envelopes by hand,
> use `"type"`.

## Message types

The `type` value is one of:

`offer`, `take`, `revoke`, `relay_post`, `relay_poll`, `init`, `accept`,
`funded`, `redeemed`, `abort`

The first five are board/coordination messages; `init`/`accept`/`funded`/
`redeemed`/`abort` drive the v1 swap handshake itself (v2 adds
`funding_ready`, `nonces` and `partial_sigs`; see "API: v2 Adaptor Swaps"). `relay_post` is the signed wrapper a
client uses to deposit a sealed blob on an HTTP Corkboard: its body is
`{ "to", "blob", "created" }`, with `created` in Unix seconds. The *bodies* for these live
in the engine, not in `pact-proto`.

### `OfferBody`

The body of an `offer` envelope (`libswap` `board.rs`):

| Field | Type | Meaning |
|---|---|---|
| `protocol` | string | `pact-htlc-v1` or `pact-htlc-v2`. |
| `wire` | `u32` | Wire-compatibility epoch of `protocol` (currently v1 = 2, v2 = 3). Absent parses as 1. An offer whose epoch differs from the reader's is dropped from the board view and cannot be taken. |
| `network` | string | `regtest` / `testnet` / `mainnet`. |
| `give_asset` | string | Coin id the maker gives. |
| `give_amount` | `u64` | Amount, smallest units. |
| `get_asset` | string | Coin id the maker wants. |
| `get_amount` | `u64` | Amount, smallest units. |
| `t1_secs` | `u32` | T1 timelock as a **duration**, not an absolute time. |
| `t2_secs` | `u32` | T2 timelock duration (`t2_secs < t1_secs`). |
| `ttl_secs` | `u64?` | Offer lifetime; defaults to 24h when omitted. |
| `created` | `u64` | Unix creation time, **inside** the signed body, so expiry (`created + ttl_secs`) is verifiable from the envelope alone and cannot be renewed by re-posting the same envelope. |
| `give_fp` | string? | The maker's coin fingerprint of `give_asset` (32 hex characters). Left out of the JSON entirely when absent. |
| `get_fp` | string? | The maker's coin fingerprint of `get_asset`. Same rule. |

A `take` body echoes the maker's full signed offer back, with the taker's
clock and wire epoch:
`{ "offer": <full signed offer envelope>, "taken_at": <unix secs>, "wire": <u32> }`.
The maker can therefore rebuild the terms statelessly and cannot be tricked
into different terms — the embedded offer's signature is re-verified and must
carry the maker's own identity. A take whose signed `taken_at` is older than
15 minutes is dropped as stale rather than served.

### Coin fingerprints in `offer` and `init`

Since v1.1.0 two message bodies carry the sender's *coin fingerprints* (spec
§15), inside the signed body:

| Message | Fields |
|---|---|
| `offer` | `give_fp`, `get_fp` |
| `init` (v1 and v2) | `fp_a`, `fp_b` |

A fingerprint is the first 16 bytes, hex, of the SHA-256 of the ASCII string

```text
pact-coin-fingerprint-v1|<coin_id>|<network>|<genesis_hash>|decimals=<n>|cltv=<b>|segwit_v0=<b>|taproot=<b>|locktime_skew_secs=<n>
```

with booleans as `true` / `false`, the network as `mainnet` / `testnet` /
`regtest`, and the genesis hash as 64 lowercase hex digits in display order.

The fields are optional on the wire and are skipped when absent, so a body
without them serializes — and therefore signs and verifies — byte-identically
to the pre-v1.1.0 format. **No wire epoch changed**: epochs stay v1 = 2,
v2 = 3, and an older peer simply ignores the extra keys.

Rules for an implementation:

- A sender MUST include them.
- A receiver MUST compare each against its own definition of that coin and
  refuse on mismatch: an offer is not listed and cannot be taken; an `init`
  is answered with `abort`.
- A missing fingerprint MUST be refused too, with one closed exception: it is
  accepted for `btcx`, `btc` and `ltc` when the receiver holds them as
  shipped coins, because releases before v1.1.0 sent none. This is what
  keeps a v1.0.x peer tradable on those three coins and on no others.

## Canonical JSON

Signatures commit to a *canonical* JSON encoding (`envelope.rs`, spec §8.1) so
that two implementations always hash the same bytes:

- Object keys are sorted **bytewise**.
- **No whitespace** between tokens.
- Integers are rendered in **decimal**.
- **Floats are rejected** — a number that is not an `i64`/`u64` is an error, not
  a rounding hazard.

The canonical writer is implemented explicitly (not via serde map ordering) so
that a `preserve_order` feature enabled by some unrelated dependency can never
silently change a signature.

## BIP340 signing

Signing (`envelope.rs`) is BIP340 Schnorr by the sender's identity key:

1. Clear `sig` (sign over the unsigned envelope).
2. Serialize to canonical JSON.
3. Compute the digest: `tagged_hash("pact/msg/v1", canonical_bytes)`.
4. Sign with deterministic `sign_schnorr_no_aux_rand`; hex-encode into `sig`.

Verification decodes `from` (32 bytes) and `sig` (64 bytes), recomputes the same
digest, and checks the Schnorr signature. **The caller must additionally check
that `from` matches the identity pinned for this swap** — `verify` only proves
the signature is internally consistent, not that it came from the expected
party.

The tagged-hash construction itself (`pact-proto/src/crypto.rs`) is the BIP340
form: `tagged_hash(tag, msg) = SHA256(SHA256(tag) || SHA256(tag) || msg)`.

## `swap_id` derivation

`swap_id` is 16 hex characters (8 bytes), derived via a tagged hash
(`crypto.rs`):

- v1 HTLC: `swap_id = hex(tagged_hash("pact/swapid/v1", H)[..8])`, where
  `H = SHA256(preimage)`.
- v2 adaptor: the same shape with tag `pact/swapid/v2` over the adaptor point
  `T`.

Offer swap_ids (before a concrete swap exists) are random 8-byte nonces.

## The `PACTSEALED1` sealed-blob format

The blind relay never sees plaintext. A coordination envelope addressed to a
recipient is sealed client-side (`pact-proto/src/seal.rs`, spec §10) into:

```text
PACTSEALED1:<hex(ephemeral_pubkey 33B)>:<hex(nonce 12B)>:<hex(ciphertext)>
```

Construction:

1. Lift the recipient's x-only identity pubkey to its **even-Y** point.
2. Generate a fresh ephemeral secret key; ECDH against the recipient point.
3. Derive the symmetric key: `tagged_hash("pact/relay/ecdh/v1", shared)`.
4. Pick a random 12-byte nonce; encrypt the envelope JSON with
   **ChaCha20-Poly1305**.

A blob whose nonce field is not exactly 12 bytes is rejected as malformed.

Opening reverses this with the recipient's identity key (negating the secret if
its parity is odd, to match the even-Y lift). The operator sees only the
ephemeral pubkey, the nonce, and the ciphertext — sender, type, and contents are
all hidden.

> **Warning** — There is **no plaintext downgrade**. `open_envelope` rejects any
> blob that does not start with `PACTSEALED1`. A board cannot inject an
> unencrypted envelope and have the engine parse it.

## The private-offer slip codec

A *slip* is a private (off-market) offer serialized for an out-of-band channel
such as a chat message (`pact-proto/src/slip.rs`). It is the **same** signed
`offer` envelope, with no new fields and no protocol bump:

```text
pactoffer1:<base64url(canonical_json(offer_envelope))>
```

The base64url is the RFC 4648 URL-safe alphabet, **unpadded** (no `=`).

`decode_slip` is the only trust gate. Before returning anything to the caller it
rejects, in order:

1. an unknown or missing `pactoffer1:` prefix,
2. malformed base64url,
3. bytes that are not a valid `Envelope`,
4. an envelope whose `type` is not `"offer"`,
5. a bad BIP340 signature over the canonical JSON (verified against `from`).

Because a slip is *bearer* — anyone holding it can act on it — this validation
is what guarantees a pasted slip is the maker's genuine, untampered offer before
a card is ever shown. Private offers are covered end-to-end in the chapter
"Private (Off-Market) Offers".
