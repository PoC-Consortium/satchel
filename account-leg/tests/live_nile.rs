//! LIVE Nile integration — drives the real `AccountLeg` TRAIT METHODS end to
//! end against the deployed contracts, using the funded throwaway key. This is
//! the adapter analogue of `spike/tron-rs-sign` (which exercised the raw flow);
//! here every step goes through `fund` / `read_lock` / `claim` /
//! `read_revealed_preimage` / `refund` / `settlement_final`.
//!
//! Ignored by default (needs the network + funded key). Run with:
//!   cargo test -p account-leg --test live_nile -- --ignored --nocapture
//!
//! Reads the gitignored throwaway key/state from `spike/usdt-tron` (NOT in git,
//! NOT derived from any real Pact seed).

use account_leg::{AccountLeg, Finality, FundingRef, LegTerms, Party, TvmLeg};

const NILE: &str = "https://nile.trongrid.io";
const S_HEX: &str = "38d731c33bc1fd35538f6dac765528d412dd0c9acccbe387cf977a0650160569";

/// The TVM endpoint + key/state files, overridable by env so the SAME proven
/// trait-level tests run against a local `tronbox/tre` node in CI (Increment 6)
/// as against Nile. Defaults reproduce the historical Nile behaviour exactly, so
/// `--ignored` with no env set is unchanged.
///   TRON_GRID_URL   — FullNode HTTP base (default Nile)
///   TRON_KEY_FILE   — JSON `{ "privateKey": "0x…" }` for the funded key
///   TRON_STATE_FILE — JSON `{ "usdt": "41…", "htlc": "41…" }` deploy addresses
fn grid_url() -> String {
    std::env::var("TRON_GRID_URL").unwrap_or_else(|_| NILE.to_string())
}
fn key_file() -> String {
    std::env::var("TRON_KEY_FILE").unwrap_or_else(|_| {
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../spike/usdt-tron/.nile-key.json"
        )
        .to_string()
    })
}
fn state_file() -> String {
    std::env::var("TRON_STATE_FILE").unwrap_or_else(|_| {
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../spike/usdt-tron/.nile-state.json"
        )
        .to_string()
    })
}
const H_HEX: &str = "78445fd4582c78526f83ecaeee3631ad4cb6dd429b3d0b29b0fa56289ebf5991";
const AMOUNT: u128 = 100_000_000; // 100 USDT @ 6dp

fn h32(s: &str) -> [u8; 32] {
    let v = hex::decode(s).unwrap();
    let mut o = [0u8; 32];
    o.copy_from_slice(&v);
    o
}
fn a20_from_hex41(h: &str) -> [u8; 20] {
    let v = hex::decode(h).unwrap(); // 0x41 + 20 bytes
    let mut o = [0u8; 20];
    o.copy_from_slice(&v[1..21]);
    o
}
fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn load() -> (TvmLeg, [u8; 20], [u8; 20]) {
    let key: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(key_file()).expect("key")).unwrap();
    let state: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(state_file()).expect("state")).unwrap();

    let priv_hex = key["privateKey"].as_str().unwrap().trim_start_matches("0x");
    let mut k = [0u8; 32];
    k.copy_from_slice(&hex::decode(priv_hex).unwrap());
    let token20 = a20_from_hex41(state["usdt"].as_str().unwrap());
    let htlc20 = a20_from_hex41(state["htlc"].as_str().unwrap());

    let leg = TvmLeg::new("usdt-tron".into(), vec![grid_url()], token20, htlc20).with_key(k);
    (leg, token20, htlc20)
}

fn ephemeral_receiver() -> [u8; 20] {
    use sha2::{Digest, Sha256};
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let d: [u8; 32] = Sha256::digest(n.to_le_bytes()).into();
    let mut o = [0u8; 20];
    o.copy_from_slice(&d[..20]);
    o
}

fn mint(leg: &TvmLeg, token20: [u8; 20], to20: [u8; 20], amount: u128) {
    use account_leg::abi;
    let data = abi::encode_call(
        "mint(address,uint256)",
        &[abi::addr(to20), abi::u256(amount)],
    );
    // On a fast, deterministic chain (tronbox/tre) two identical `mint`
    // calldatas broadcast within the same ref-block window hash to the SAME txid
    // and the node rejects the second as DUP_TRANSACTION_ERROR (Nile's slower
    // blocks hid this). Retry across a fresh block so the ref-block hash — and
    // thus the txid — differs. A real swap never dups (its terms are unique);
    // this is only the test's token-minting setup.
    for attempt in 0..6 {
        match leg.send_call(token20, data.clone()) {
            Ok(_) => return,
            Err(e) if format!("{e:?}").contains("DUP_TRANSACTION") && attempt < 5 => {
                std::thread::sleep(std::time::Duration::from_millis(3500));
            }
            Err(e) => panic!("mint: {e:?}"),
        }
    }
}

#[test]
#[ignore]
fn claim_path_through_the_trait() {
    let (leg, token20, _htlc20) = load();
    let funder = leg.funder_addr20().expect("funder");
    let receiver = ephemeral_receiver();
    let terms = LegTerms {
        coin_id: "usdt-tron".into(),
        hashlock: h32(H_HEX),
        amount: AMOUNT,
        locktime: now_secs() + 3600,
        claimant: Party::Account20(receiver),
        refunder: Party::Account20(funder),
    };

    leg.preflight_gas(&terms).expect("gas gate");
    mint(&leg, token20, funder, AMOUNT);

    let fr = leg.fund(&terms).expect("fund");
    let id = match fr {
        FundingRef::Contract { id, .. } => id,
        _ => panic!("account leg must return a Contract ref"),
    };
    println!("funded, swap id = {}", hex::encode(id));

    let (lock, fin) = leg.read_lock(&terms).expect("read_lock");
    assert!(lock.is_some(), "lock must be visible after fund");
    assert!(matches!(fin, Finality::Pending | Finality::Final));

    let before = leg.token_balance(receiver).unwrap();
    let settle = leg.claim(&terms, &h32(S_HEX)).expect("claim");
    let after = leg.token_balance(receiver).unwrap();
    assert_eq!(
        after - before,
        AMOUNT,
        "claim must move exactly AMOUNT to receiver"
    );
    println!(
        "claimed, receiver {before} -> {after}, settle tx {}",
        settle.txid_hex()
    );

    // A claimed lock holds nothing: it no longer reads as funded, and its
    // history says so.
    let (lock, _) = leg.read_lock(&terms).expect("read_lock after claim");
    assert!(lock.is_none(), "a claimed lock must not read as funded");
    assert!(matches!(
        leg.read_lock_status(&terms).expect("status"),
        account_leg::LockStatus::Claimed(_)
    ));

    // The revealed preimage is the cross-chain signal. The confirmed-event
    // indexer can lag the claim by a minute; poll, and accept lag without
    // failing (correctness of equality is still asserted when it appears).
    let mut seen = None;
    for _ in 0..8 {
        if let Some(s) = leg.read_revealed_preimage(&terms).expect("read preimage") {
            seen = Some(s);
            break;
        }
        std::thread::sleep(std::time::Duration::from_secs(5));
    }
    match seen {
        Some(s) => {
            assert_eq!(hex::encode(s), S_HEX, "revealed preimage must equal s");
            println!("revealed preimage matches the Bitcoin-side s");
        }
        None => println!("(event indexer lag: preimage not yet confirmed — path exercised, equality not asserted this run)"),
    }
}

#[test]
#[ignore]
fn refund_path_through_the_trait() {
    let (leg, token20, _htlc20) = load();
    let funder = leg.funder_addr20().expect("funder");
    let receiver = ephemeral_receiver();
    // Base the lock on the CHAIN clock (the adapter's head-block time), not the
    // host wall-clock.
    let chain_now = leg.now_secs().expect("chain clock");
    let terms = LegTerms {
        coin_id: "usdt-tron".into(),
        hashlock: h32(H_HEX),
        amount: AMOUNT,
        locktime: chain_now + 15,
        claimant: Party::Account20(receiver),
        refunder: Party::Account20(funder),
    };

    leg.preflight_gas(&terms).expect("gas gate");
    mint(&leg, token20, funder, AMOUNT);

    let before = leg.token_balance(funder).unwrap();
    leg.fund(&terms).expect("fund");

    // Advance the chain clock to the lock, then refund. A local tronbox/tre node
    // produces blocks ON DEMAND (no empty-block timer), so `block.timestamp`
    // stays frozen while idle — we POKE the chain with a cheap, unique tx (a
    // 1-unit mint to a fresh address each iteration, so the dup-tx guard never
    // trips) to mint a fresh block and move its timestamp forward. On a
    // time-driven chain (Nile) this is simply a harmless extra mint while we
    // wait. The adapter's own `refund` pre-check reads the same head-block clock,
    // returning `TooEarly` until maturity.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(240);
    loop {
        let now = leg.now_secs().expect("chain clock");
        if now >= terms.locktime {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out: block.timestamp {now} never reached locktime {}",
            terms.locktime
        );
        println!(
            "poking chain: block.timestamp {now} < locktime {} ...",
            terms.locktime
        );
        mint(&leg, token20, ephemeral_receiver(), 1); // fresh block, unique tx
        std::thread::sleep(std::time::Duration::from_secs(1));
    }

    let settle = leg.refund(&terms).expect("refund");
    let after = leg.token_balance(funder).unwrap();
    assert_eq!(
        after, before,
        "refund must return AMOUNT to funder (net zero over lock+refund)"
    );

    let (lock, _) = leg.read_lock(&terms).expect("read_lock after refund");
    assert!(lock.is_none(), "a refunded lock must not read as funded");
    assert!(matches!(
        leg.read_lock_status(&terms).expect("status"),
        account_leg::LockStatus::Refunded(_)
    ));

    let fin = leg.settlement_final(&settle).expect("settlement_final");
    assert!(matches!(fin, Finality::Pending | Finality::Final));
    println!("refunded, funder net-zero, settlement finality = {fin:?}");
}
