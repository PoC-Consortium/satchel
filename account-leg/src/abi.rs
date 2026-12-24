//! The HTLC contract ABI — **shared by every account family** whose chain runs
//! the audited `PactHtlc` contract (EVM + TVM/TRON). This is the part that is
//! identical across families; only transport / signing / gas differ (that is
//! the per-family [`crate::AccountLeg`] impl).
//!
//! Everything here is pure and unit-tested against the canonical vectors used
//! throughout the design (`spec/vectors/htlc_v1.json`, `spike/usdt-tron`,
//! `spike/swapleg-proposal`). The selectors and `swap_id` are pinned to the
//! deployed contract.

use ethabi::Token;
use ethereum_types::{H160, U256};
use tiny_keccak::{Hasher, Keccak};

pub fn keccak256(data: &[u8]) -> [u8; 32] {
    let mut k = Keccak::v256();
    k.update(data);
    let mut out = [0u8; 32];
    k.finalize(&mut out);
    out
}

/// The 4-byte Solidity selector of a signature like
/// `"newSwap(bytes32,address,uint256,uint64)"`.
pub fn selector(signature: &str) -> [u8; 4] {
    let h = keccak256(signature.as_bytes());
    [h[0], h[1], h[2], h[3]]
}

/// Canonical HTLC signatures. The `swapId` layout and these selectors MUST match
/// the deployed contract (`spike/usdt-tron/contracts/PactHtlcTrc20.sol`).
pub const SIG_NEW_SWAP: &str = "newSwap(bytes32,address,uint256,uint64)";
pub const SIG_CLAIM: &str = "claim(bytes32,address,address,uint256,uint64,bytes32)";
pub const SIG_REFUND: &str = "refund(bytes32,address,address,uint256,uint64)";
pub const SIG_LOCKS: &str = "locks(bytes32)";
pub const SIG_SECRETS: &str = "secrets(bytes32)";
// TRC-20 surface used by the funding leg.
pub const SIG_APPROVE: &str = "approve(address,uint256)";
pub const SIG_BALANCE_OF: &str = "balanceOf(address)";
pub const SIG_TRANSFER: &str = "transfer(address,uint256)";

/// `keccak256(abi.encode(hashlock, funder, receiver, amount, timelock))` — the
/// per-swap commitment id. MUST equal the contract's `swapId(...)` and the
/// off-chain helpers proven in `spike/usdt-tron/src/tron.mjs`.
pub fn swap_id(
    hashlock: [u8; 32],
    funder: [u8; 20],
    receiver: [u8; 20],
    amount: u128,
    timelock: u64,
) -> [u8; 32] {
    let data = ethabi::encode(&[
        Token::FixedBytes(hashlock.to_vec()),
        Token::Address(H160::from(funder)),
        Token::Address(H160::from(receiver)),
        Token::Uint(U256::from(amount)),
        Token::Uint(U256::from(timelock)),
    ]);
    keccak256(&data)
}

/// Build calldata `selector ‖ abi.encode(args)`. The caller passes the full
/// Solidity signature so the selector is unambiguous.
pub fn encode_call(signature: &str, args: &[Token]) -> Vec<u8> {
    let mut out = selector(signature).to_vec();
    out.extend_from_slice(&ethabi::encode(args));
    out
}

// --- typed arg helpers -------------------------------------------------------
//
// CRITICAL (parity bug caught in spike/tron-rs-sign): an `address` ABI word is
// the CLEAN 20-byte account right-aligned in 32 bytes, high bits ZERO. A TRON
// address carries a `0x41` display prefix that MUST be stripped before it
// becomes an ABI word, or Solidity's external-call decoder reverts on the dirty
// high bits. `addr(..)` takes the 20 bytes only, so a dirty word is unrepresentable.

pub fn addr(a20: [u8; 20]) -> Token {
    Token::Address(H160::from(a20))
}
pub fn u256(x: u128) -> Token {
    Token::Uint(U256::from(x))
}
pub fn u64t(x: u64) -> Token {
    Token::Uint(U256::from(x))
}
pub fn b32(b: [u8; 32]) -> Token {
    Token::FixedBytes(b.to_vec())
}

// --- the HTLC call builders --------------------------------------------------

pub fn calldata_new_swap(
    hashlock: [u8; 32],
    receiver: [u8; 20],
    amount: u128,
    timelock: u64,
) -> Vec<u8> {
    encode_call(
        SIG_NEW_SWAP,
        &[b32(hashlock), addr(receiver), u256(amount), u64t(timelock)],
    )
}
pub fn calldata_claim(
    hashlock: [u8; 32],
    funder: [u8; 20],
    receiver: [u8; 20],
    amount: u128,
    timelock: u64,
    preimage: [u8; 32],
) -> Vec<u8> {
    encode_call(
        SIG_CLAIM,
        &[
            b32(hashlock),
            addr(funder),
            addr(receiver),
            u256(amount),
            u64t(timelock),
            b32(preimage),
        ],
    )
}
pub fn calldata_refund(
    hashlock: [u8; 32],
    funder: [u8; 20],
    receiver: [u8; 20],
    amount: u128,
    timelock: u64,
) -> Vec<u8> {
    encode_call(
        SIG_REFUND,
        &[
            b32(hashlock),
            addr(funder),
            addr(receiver),
            u256(amount),
            u64t(timelock),
        ],
    )
}
pub fn calldata_approve(spender: [u8; 20], amount: u128) -> Vec<u8> {
    encode_call(SIG_APPROVE, &[addr(spender), u256(amount)])
}

/// `transfer(to, amount)` on the token.
pub fn transfer(to: [u8; 20], amount: u128) -> Vec<u8> {
    encode_call(SIG_TRANSFER, &[addr(to), u256(amount)])
}
/// One 32-byte word for a `bytes32`/`address` constant-call parameter (no
/// selector; TRON's `triggerconstantcontract` takes the function + the bare
/// encoded parameter).
pub fn word_addr(a20: [u8; 20]) -> [u8; 32] {
    let mut w = [0u8; 32];
    w[12..].copy_from_slice(&a20);
    w
}

/// Decode the 6-word ABI return of the auto-generated `locks(bytes32)` getter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lock {
    pub funder: [u8; 20],
    pub receiver: [u8; 20],
    pub amount: u128,
    pub timelock: u64,
    pub claimed: bool,
    pub refunded: bool,
}

pub fn decode_lock(ret: &[u8]) -> Option<Lock> {
    if ret.len() < 192 {
        return None;
    }
    let a20 = |w: &[u8]| -> [u8; 20] {
        let mut o = [0u8; 20];
        o.copy_from_slice(&w[12..32]);
        o
    };
    let u = |w: &[u8]| -> u128 {
        let mut hi = [0u8; 16];
        hi.copy_from_slice(&w[16..32]);
        u128::from_be_bytes(hi)
    };
    let funder = a20(&ret[0..32]);
    let receiver = a20(&ret[32..64]);
    let amount = u(&ret[64..96]);
    let timelock = u(&ret[96..128]) as u64;
    let claimed = ret[159] != 0;
    let refunded = ret[191] != 0;
    Some(Lock {
        funder,
        receiver,
        amount,
        timelock,
        claimed,
        refunded,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to_hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }
    fn hx(s: &str) -> Vec<u8> {
        hex::decode(s).unwrap()
    }
    fn h32(s: &str) -> [u8; 32] {
        let v = hx(s);
        let mut o = [0u8; 32];
        o.copy_from_slice(&v);
        o
    }

    #[test]
    fn selectors_match_the_deployed_contract() {
        assert_eq!(to_hex(&selector(SIG_NEW_SWAP)), "a46c7311");
        assert_eq!(to_hex(&selector(SIG_CLAIM)), "9daba885");
        assert_eq!(to_hex(&selector(SIG_REFUND)), "3257ef4a");
        assert_eq!(to_hex(&selector(SIG_APPROVE)), "095ea7b3");
        assert_eq!(to_hex(&selector(SIG_BALANCE_OF)), "70a08231");
    }

    #[test]
    fn swap_id_matches_canonical_vector() {
        let h = h32("78445fd4582c78526f83ecaeee3631ad4cb6dd429b3d0b29b0fa56289ebf5991");
        let mut f = [0u8; 20];
        f[19] = 1;
        let mut r = [0u8; 20];
        r[19] = 2;
        let id = swap_id(h, f, r, 100_000_000u128, 1_900_000_000u64);
        assert_eq!(
            to_hex(&id),
            "013e2980f53193ba7d401128f22f3782e1e2f5130a1b0d839199051db110c9f6"
        );
    }

    #[test]
    fn address_word_has_clean_high_bits() {
        // The dirty-word bug from spike/tron-rs-sign: the address occupies the
        // low 20 bytes and the high 12 bytes MUST be zero.
        let mut a = [0u8; 20];
        a.copy_from_slice(&hx("fb1d45d4dd3cb49a75aa2be3468664c98ac68f09"));
        let cd = calldata_approve(a, 100_000_000);
        // selector(4) + word(32); the address word is cd[4..36].
        assert_eq!(to_hex(&cd[0..4]), "095ea7b3");
        assert_eq!(
            &cd[4..16],
            &[0u8; 12],
            "high 12 bytes of the address word must be zero"
        );
        assert_eq!(
            to_hex(&cd[16..36]),
            "fb1d45d4dd3cb49a75aa2be3468664c98ac68f09"
        );
    }

    #[test]
    fn newswap_calldata_matches_live_run() {
        // Exact bytes broadcast in the PASSED Nile run (spike/tron-rs-sign).
        let h = h32("78445fd4582c78526f83ecaeee3631ad4cb6dd429b3d0b29b0fa56289ebf5991");
        let mut r = [0u8; 20];
        r.copy_from_slice(&hx("b83bb84b7f785a05246b4ce3e0f05d54d353ea78"));
        let cd = calldata_new_swap(h, r, 100_000_000, 0x6b28f519);
        assert_eq!(
            to_hex(&cd),
            "a46c731178445fd4582c78526f83ecaeee3631ad4cb6dd429b3d0b29b0fa56289ebf5991\
             000000000000000000000000b83bb84b7f785a05246b4ce3e0f05d54d353ea78\
             0000000000000000000000000000000000000000000000000000000005f5e100\
             000000000000000000000000000000000000000000000000000000006b28f519"
                .replace(['\n', ' '], "")
                .as_str()
        );
    }

    #[test]
    fn decode_lock_roundtrips() {
        // funder=..01, receiver=..02, amount=100e6, timelock=0x6b28f519,
        // claimed=true, refunded=false
        let mut buf = Vec::new();
        let mut w = [0u8; 32];
        w[31] = 1;
        buf.extend_from_slice(&w); // funder
        w[31] = 2;
        buf.extend_from_slice(&w); // receiver
        buf.extend_from_slice(&{
            let mut a = [0u8; 32];
            a[28..].copy_from_slice(&0x05f5e100u32.to_be_bytes());
            a
        }); // amount
        buf.extend_from_slice(&{
            let mut a = [0u8; 32];
            a[28..].copy_from_slice(&0x6b28f519u32.to_be_bytes());
            a
        }); // timelock
        let mut t = [0u8; 32];
        t[31] = 1;
        buf.extend_from_slice(&t); // claimed=true
        buf.extend_from_slice(&[0u8; 32]); // refunded=false
        let l = decode_lock(&buf).unwrap();
        assert_eq!(l.amount, 100_000_000);
        assert_eq!(l.timelock, 0x6b28f519);
        assert!(l.claimed && !l.refunded);
        assert_eq!(l.funder[19], 1);
        assert_eq!(l.receiver[19], 2);
    }
}
