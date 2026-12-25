//! Satchel's coins: the trusted coin registry, the capability flags the pair
//! resolver consumes, the coin-pack reader, and the definitions of every
//! coin other than BTCX.
//!
//! Layering (see the `btcx` repository README):
//! - the shared wallet stack (`chain-params`, `chain-keys`, `chain-electrum`,
//!   `chain-wallet`) holds mechanisms for any Bitcoin-family chain;
//! - the shared `params-btcx` crate holds the BTCX values;
//! - this crate holds every other coin's values and everything a swap needs
//!   to know about a coin.

pub mod account;
pub mod pack;

/// The pack files themselves (shipped packs embedded at compile time).
pub use coin_packs;
pub mod params;
pub mod registry;
