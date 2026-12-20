# How Atomic Swaps Work

An *atomic swap* trades coins on two different chains so that **either both legs complete or neither does** — no third party ever holds your coins. Three ideas make it work:

1. **The maker funds first.** Whoever initiates locks their coins on chain A; the taker then locks on chain B. Both legs are constructed so a counterparty cannot grab one without releasing the other.
2. **The chain enforces the deal.** A single on-chain secret links the two legs: the act of claiming one leg reveals what the other side needs to claim the other. The deal settles itself.
3. **A timelock refunds you if a side walks.** Every locked output has a *refund* path that becomes spendable after a deadline. If the counterparty disappears, the engine automatically refunds you when the timelock matures. The taker's deadline is always earlier than the maker's, so the maker can never be left exposed.

Pact ships **two protocol versions**, both reviewed and running on mainnet. Which one a swap uses is fixed by the offer: the maker picks the **Swap type** when posting — **Standard (HTLC)**, v1, is the default, and **Private (Taproot)**, v2, is offered as the alternative whenever both coins of the pair have Taproot (any pair among BTCX, BTC and LTC, on every network). The taker takes the offer as posted. Over the RPC an offer posted without an explicit protocol is v1 whenever the pair supports it.

## v1 — HTLC (hashlock + timelock)

The maker picks a secret *s* and publishes its hash *H*. Each leg is a Pay-to-Witness-Script-Hash output that says "spend with the preimage of *H* before the timelock, or refund after it." When the maker claims their leg by revealing *s*, that same *s* is exposed on-chain, letting the taker claim the other leg. The shared preimage is what links the two legs.

On a chain **without SegWit** (Dogecoin, Pepecoin) the same script, byte for byte, is wrapped as **P2SH** instead: the spend carries its items in the scriptSig and signs with the legacy signature hash. Those chains also lack BIP113, so a refund can confirm up to two hours before its timelock; the engine widens every timelock margin on such a leg by that skew. Pairs that include one of these coins are **v1 only** — v2 needs Taproot on both chains.

## v2 — Taproot / MuSig2 adaptor

Each leg is an ordinary-looking Taproot output co-owned 2-of-2 via MuSig2, with a single-key timelock refund tucked in a tapleaf. The legs are linked by an *adaptor secret* baked into pre-signed redeem signatures: when the maker broadcasts their (adapted) signature, the secret leaks out of the 64-byte on-chain signature, and the taker uses it to finish their leg. On chain a completed swap looks like two normal key-path spends — no hash, no unusual script.

## At a glance

| | v1 HTLC | v2 adaptor |
|---|---|---|
| On-chain footprint | Visible HTLC script (hash + branches) | Looks like ordinary Taproot payments |
| Privacy | Lower — legs are linkable by *H* | Higher — no shared on-chain marker |
| Links the legs via | Hash preimage *s* | Adaptor secret in the redeem signature |
| Cooperative redeem RBF-bumpable | Yes | **No** (sealed into the pre-signed sig and broadcast non-replaceable; the fee commits at the live market rate and a CPFP child lifts it if the market climbs) |
| Refund RBF-bumpable | Yes | Yes (single-key timelock path) |
| Chain needs | CLTV (P2WSH with SegWit, P2SH without) | Taproot on both chains |
| Mainnet | Yes (reviewed) | Yes (reviewed) |

Before any of this starts, both sides must hold the same definition of each coin: offers and handshake messages carry a **coin fingerprint**, and a mismatch is refused before funds move (see [Security Model](Security-Model)).

The deep protocol detail — exact scripts, key derivation, the adaptor mechanism, timelock margins — lives in the **Pact Developer Handbook** protocol chapters: <https://github.com/PoC-Consortium/satchel/tree/master/docs/handbook-pact>. See also [Security Model](Security-Model).
