// THROWAWAY P3 spike — the WRITE/SIGN half of a TRON AccountLeg, proven LIVE on
// the Nile testnet from Rust. Companion to spike/tron-rs-probe (the read half)
// and to the TronWeb-based lifecycle in spike/usdt-tron (the JS proof).
//
// What it proves end-to-end, with txs this process builds + signs + broadcasts:
//   1. mint    — give the funder Mock-USDT (6 decimals)
//   2. approve — let the HTLC pull the escrow
//   3. newSwap — lock USDT under H = SHA256(s) (the Bitcoin-side vector)
//   4. claim   — reveal s; USDT moves to the fixed receiver   (CLAIM path)
//   5. newSwap — a second lock with a short timelock
//   6. refund  — after block.timestamp >= timelock, funder recovers it (REFUND path)
//
// Every step is a TriggerSmartContract tx: anychain-tron builds the protobuf
// raw_data, we hash it (SHA-256) and sign with libsecp256k1 (65-byte recoverable
// sig), then POST the signed bytes over plain HTTP. The txid is knowable a
// priori (= SHA256(raw_data)), so we verify the node mined the EXACT bytes we
// signed. Reads/gas checks reuse the triggerconstantcontract pattern.
//
// Secrets: the throwaway Nile key + deployed addresses live in
// spike/usdt-tron/.nile-key.json / .nile-state.json (gitignored). NOT in git,
// NOT derived from any real Pact seed.

use anychain_core::Address as _;
use anychain_core::Transaction as _;
use anychain_tron::abi::{contract_function_call, Param};
use anychain_tron::{TronAddress, TronFormat, TronTransaction, TronTransactionParameters};
use ethabi::Token;
use ethereum_types::{H160, U256};
use libsecp256k1::{Message, SecretKey};
use sha2::{Digest, Sha256};
use std::{thread, time::Duration};

const HOST: &str = "https://nile.trongrid.io";
// Canonical Bitcoin-side vector from spec/vectors/htlc_v1.json (SHA256(s)==H).
const S_HEX: &str = "38d731c33bc1fd35538f6dac765528d412dd0c9acccbe387cf977a0650160569";
const H_HEX: &str = "78445fd4582c78526f83ecaeee3631ad4cb6dd429b3d0b29b0fa56289ebf5991";
const AMOUNT: u64 = 100_000_000; // 100 USDT @ 6 decimals
const FEE_LIMIT_SUN: i64 = 100_000_000; // 100 TRX cap per tx (a cap, not a charge)

fn main() {
    // --- load throwaway key + deployed contract addresses (gitignored) --------
    let keyf = concat!(env!("CARGO_MANIFEST_DIR"), "/../usdt-tron/.nile-key.json");
    let statef = concat!(env!("CARGO_MANIFEST_DIR"), "/../usdt-tron/.nile-state.json");
    let key: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(keyf).expect("read .nile-key.json"))
            .expect("parse key");
    let state: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(statef).expect("read .nile-state.json"))
            .expect("parse state");

    let priv_hex = key["privateKey"].as_str().expect("privateKey").trim_start_matches("0x");
    let sk_bytes = hex_to_vec(priv_hex);
    let sk = SecretKey::parse_slice(&sk_bytes).expect("secret key");

    // Funder = our key. Derive its TRON address with the SDK; cross-check the
    // base58 against the address stored in the key file.
    let funder = TronAddress::from_secret_key(&sk, &TronFormat::Standard).expect("addr");
    let funder_b58 = funder.to_base58();
    println!("funder (derived in Rust): {funder_b58}");
    assert_eq!(
        funder_b58,
        key["address"].as_str().unwrap(),
        "SDK-derived address must match the funded account"
    );

    let token = tron_addr_from_hex41(state["usdt"].as_str().unwrap());
    let htlc = tron_addr_from_hex41(state["htlc"].as_str().unwrap());
    let token_b58 = token.to_base58();
    let htlc_b58 = htlc.to_base58();
    println!("token (Mock USDT): {token_b58}");
    println!("htlc  (PactHtlc) : {htlc_b58}");

    // Fresh receiver each run → a distinct swapId, so re-runs never collide with
    // a prior live entry ("swap exists"). We only need its address (anyone may
    // push claim; funds always go to `receiver`).
    let rk = SecretKey::parse_slice(&sha256(&now_nanos().to_le_bytes())).expect("recv key");
    let receiver = TronAddress::from_secret_key(&rk, &TronFormat::Standard).expect("recv addr");
    println!("receiver (ephemeral): {}", receiver.to_base58());

    // --- gas precondition (the TRX gate; AccountLeg::preflight_gas) -----------
    let trx_sun = get_balance_sun(&funder_b58);
    println!("\nfunder TRX balance: {} TRX", trx_sun as f64 / 1e6);
    assert!(
        trx_sun >= 2 * FEE_LIMIT_SUN,
        "need TRX headroom for claim AND refund gas (funds-trap guard)"
    );

    let h = bytes32(H_HEX);
    let s = bytes32(S_HEX);

    // =========================================================================
    // CLAIM path
    // =========================================================================
    // Long timelock so refund can never race the claim on this entry.
    let claim_timelock = (now_secs() + 3600) as u64;

    println!("\n== CLAIM path ==");
    // 1. mint USDT to the funder.
    let mint_data = contract_function_call(
        "mint",
        &[param_addr(&funder), Param::from(U256::from(AMOUNT))],
    );
    send(&sk, &funder_b58, &token_b58, mint_data, "mint");

    // 2. approve the HTLC to pull `AMOUNT`.
    let approve_data = contract_function_call(
        "approve",
        &[param_addr(&htlc), Param::from(U256::from(AMOUNT))],
    );
    send(&sk, &funder_b58, &token_b58, approve_data, "approve");

    // 3. newSwap(hashlock, receiver, amount, timelock).
    let new_data = contract_function_call(
        "newSwap",
        &[
            param_b32(h),
            param_addr(&receiver),
            Param::from(U256::from(AMOUNT)),
            param_u64(claim_timelock),
        ],
    );
    send(&sk, &funder_b58, &htlc_b58, new_data, "newSwap(claim)");

    let recv_before = balance_of(&token_b58, &funder_b58, &receiver);
    // 4. claim(hashlock, funder, receiver, amount, timelock, preimage).
    let claim_data = contract_function_call(
        "claim",
        &[
            param_b32(h),
            param_addr(&funder),
            param_addr(&receiver),
            Param::from(U256::from(AMOUNT)),
            param_u64(claim_timelock),
            param_b32(s),
        ],
    );
    send(&sk, &funder_b58, &htlc_b58, claim_data, "claim");
    let recv_after = balance_of(&token_b58, &funder_b58, &receiver);
    println!("  receiver USDT: {recv_before} -> {recv_after}");
    assert_eq!(
        recv_after - recv_before,
        AMOUNT as u128,
        "claim must move exactly AMOUNT to the receiver"
    );
    println!("  CLAIM ok: preimage s revealed on-chain, {AMOUNT} base-units moved.");

    // =========================================================================
    // REFUND path
    // =========================================================================
    println!("\n== REFUND path ==");
    let refund_timelock = (now_secs() + 35) as u64; // short, in the near future
    let new_data2 = contract_function_call(
        "newSwap",
        &[
            param_b32(h),
            param_addr(&receiver),
            Param::from(U256::from(AMOUNT)),
            param_u64(refund_timelock),
        ],
    );
    // fresh mint+approve for the second lock
    send(
        &sk,
        &funder_b58,
        &token_b58,
        contract_function_call("mint", &[param_addr(&funder), Param::from(U256::from(AMOUNT))]),
        "mint",
    );
    send(
        &sk,
        &funder_b58,
        &token_b58,
        contract_function_call("approve", &[param_addr(&htlc), Param::from(U256::from(AMOUNT))]),
        "approve",
    );
    let funder_before = balance_of(&token_b58, &funder_b58, &funder);
    send(&sk, &funder_b58, &htlc_b58, new_data2, "newSwap(refund)");

    // Wait until block.timestamp has passed the timelock (plus leeway for SR
    // clock skew — the locktime_skew modeled in protocol-tron.md §4).
    let wait = refund_timelock as i64 - now_secs() + 8;
    if wait > 0 {
        println!("  waiting {wait}s for block.timestamp >= timelock ...");
        thread::sleep(Duration::from_secs(wait as u64));
    }

    let refund_data = contract_function_call(
        "refund",
        &[
            param_b32(h),
            param_addr(&funder),
            param_addr(&receiver),
            Param::from(U256::from(AMOUNT)),
            param_u64(refund_timelock),
        ],
    );
    send(&sk, &funder_b58, &htlc_b58, refund_data, "refund");
    let funder_after = balance_of(&token_b58, &funder_b58, &funder);
    println!("  funder USDT around refund: {funder_before} -> {funder_after}");
    // funder paid AMOUNT into the lock then got AMOUNT back => net zero on USDT.
    assert_eq!(
        funder_after, funder_before,
        "refund must return exactly AMOUNT to the funder (net zero over lock+refund)"
    );
    println!("  REFUND ok: escrow returned to funder after the timelock.");

    println!("\nPASSED: Rust built, signed and broadcast the full HTLC lifecycle on Nile (claim + refund).");
}

// =============================================================================
// Build + sign + broadcast one TriggerSmartContract tx, then wait for its
// receipt and assert SUCCESS. Returns nothing; panics on any failure.
// =============================================================================
fn send(sk: &SecretKey, owner_b58: &str, contract_b58: &str, data: Vec<u8>, label: &str) {
    // 1. protobuf Contract (TriggerSmartContract) via the SDK.
    let contract = anychain_tron::trx::build_trigger_contract(owner_b58, contract_b58, data)
        .expect("build_trigger_contract");

    // 2. raw_data params. Fix the timestamp EXPLICITLY: anychain-tron fills a
    //    zero timestamp with "now" at serialize time, which would make the bytes
    //    we hash differ from the bytes embedded in the signed tx. Pinning it
    //    makes to_bytes() deterministic (expiration = timestamp + 5min).
    let (num, id_hex) = now_block();
    let mut params = TronTransactionParameters::default();
    params.set_timestamp(now_millis());
    params.set_ref_block(num, &id_hex);
    params.set_fee_limit(FEE_LIMIT_SUN);
    params.set_contract(contract);

    // 3. build the tx; the UNSIGNED serialization is exactly the raw_data
    //    protobuf, and TRON's txid == SHA256(raw_data). So we sign that digest
    //    and know the txid before broadcasting.
    let mut tx = TronTransaction::new(&params).expect("tx new");
    let raw = tx.to_bytes().expect("raw bytes (unsigned)");
    let digest = sha256(&raw);
    let txid_hex = hex::encode(digest);

    // 4. explicit recoverable secp256k1 signature over the digest.
    let msg = Message::parse_slice(&digest).expect("digest");
    let (sig, recid) = libsecp256k1::sign(&msg, sk);
    let signed = tx.sign(sig.serialize().to_vec(), recid.serialize()).expect("sign");

    // 5. broadcast the signed protobuf bytes (hex) and wait for the receipt.
    let resp = post(
        "/wallet/broadcasthex",
        serde_json::json!({ "transaction": hex::encode(&signed) }),
    );
    if resp.get("result").and_then(|r| r.as_bool()) != Some(true) {
        // broadcasthex echoes {result:true,...} on accept; anything else is a
        // pre-broadcast rejection (bad sig, dup, taposError, ...).
        panic!("[{label}] broadcast rejected: {resp}");
    }
    // The node may echo its own txid; it MUST equal the one we computed.
    if let Some(node_txid) = resp.get("txid").and_then(|t| t.as_str()) {
        assert_eq!(node_txid, txid_hex, "[{label}] node mined different bytes than we signed");
    }

    let receipt = wait_receipt(&txid_hex);
    let result = receipt["receipt"]["result"].as_str().unwrap_or("");
    let ok = receipt.get("blockNumber").is_some()
        && receipt.get("resMessage").is_none()
        && (result.is_empty() || result == "SUCCESS");
    assert!(ok, "[{label}] tx {txid_hex} not SUCCESS: {receipt}");
    let energy = receipt["receipt"]["energy_usage_total"].as_i64().unwrap_or(0);
    println!("  {label:<16} ok  txid={}… energy={energy}", &txid_hex[..12]);
}

// --- HTTP helpers (sync ureq, same pattern as tron-rs-probe) -----------------

fn post(path: &str, body: serde_json::Value) -> serde_json::Value {
    ureq::post(&format!("{HOST}{path}"))
        .set("content-type", "application/json")
        .send_json(body)
        .unwrap_or_else(|e| panic!("POST {path} failed: {e}"))
        .into_json()
        .expect("decode JSON")
}

/// Current head block number + blockID (hash) for the TAPoS ref-block fields.
fn now_block() -> (i64, String) {
    let b = post("/wallet/getnowblock", serde_json::json!({}));
    let num = b["block_header"]["raw_data"]["number"].as_i64().expect("block number");
    let id = b["blockID"].as_str().expect("blockID").to_string();
    (num, id)
}

/// Poll gettransactioninfobyid until the tx has a receipt (or time out).
fn wait_receipt(txid_hex: &str) -> serde_json::Value {
    for _ in 0..20 {
        let info = post("/wallet/gettransactioninfobyid", serde_json::json!({ "value": txid_hex }));
        if info.get("blockNumber").is_some() {
            return info;
        }
        thread::sleep(Duration::from_secs(3));
    }
    panic!("tx {txid_hex} never confirmed within timeout");
}

fn get_balance_sun(addr_b58: &str) -> i64 {
    let v = post("/wallet/getaccount", serde_json::json!({ "address": addr_b58, "visible": true }));
    v["balance"].as_i64().unwrap_or(0)
}

/// TRC-20 balanceOf via a constant (read-only) call — the tron-rs-probe pattern.
fn balance_of(token_b58: &str, owner_b58: &str, who: &TronAddress) -> u128 {
    // parameter = the address left-padded into one 32-byte ABI word.
    let mut word = [0u8; 32];
    word[12..].copy_from_slice(&who.as_bytes()[1..]); // drop the 0x41 prefix
    let v = post(
        "/wallet/triggerconstantcontract",
        serde_json::json!({
            "owner_address": owner_b58,
            "contract_address": token_b58,
            "function_selector": "balanceOf(address)",
            "parameter": hex::encode(word),
            "visible": true
        }),
    );
    let hexr = v["constant_result"][0].as_str().unwrap_or("0");
    u128::from_str_radix(hexr.trim_start_matches("0x"), 16).unwrap_or(0)
}

// --- small encoders / parsers ------------------------------------------------

fn param_b32(b: [u8; 32]) -> Param {
    Param { type_: "bytes32".into(), value: Token::FixedBytes(b.to_vec()) }
}
/// An `address` ABI word MUST be the CLEAN 20-byte account, right-aligned in 32
/// bytes with zero high bits. anychain-tron's `From<&TronAddress> for Param`
/// (via `to_token`) leaves the TRON `0x41` prefix byte in the word; Solidity's
/// external-call decoder then reverts on the dirty high bits. So we strip the
/// 0x41 and build the Token ourselves. (This is exactly the kind of per-family
/// encoding detail the real AccountLeg owns.)
fn param_addr(a: &TronAddress) -> Param {
    Param {
        type_: "address".into(),
        value: Token::Address(H160::from_slice(&a.as_bytes()[1..])),
    }
}
fn param_u64(x: u64) -> Param {
    Param { type_: "uint64".into(), value: Token::Uint(U256::from(x)) }
}

fn tron_addr_from_hex41(hex41: &str) -> TronAddress {
    use std::str::FromStr;
    TronAddress::from_str(hex41).expect("tron address from 41-hex")
}

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize().into()
}

fn bytes32(hex_s: &str) -> [u8; 32] {
    let v = hex_to_vec(hex_s);
    assert_eq!(v.len(), 32, "expected 32 bytes");
    let mut o = [0u8; 32];
    o.copy_from_slice(&v);
    o
}

fn hex_to_vec(s: &str) -> Vec<u8> {
    hex::decode(s.trim_start_matches("0x")).expect("hex")
}

fn now_secs() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64
}
fn now_millis() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as i64
}
fn now_nanos() -> u128 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
}
