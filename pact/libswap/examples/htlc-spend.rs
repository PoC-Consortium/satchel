//! pep-dex test helper: build a v1 HTLC output script and its redeem/refund
//! transactions with the REAL libswap code, so a regtest harness can check
//! them against a live node (tools/pep-regtest/rust_htlc_check.py).
//!
//! Usage: `htlc-spend '<json>'`, prints one JSON object.
//!
//! Input fields:
//!   wrap          "p2sh" | "p2wsh"
//!   hash_h        hex SHA256(preimage)
//!   redeem_key    hex secret key of the redeem branch
//!   refund_key    hex secret key of the refund branch
//!   locktime      Unix time T
//! and, to build a spend (omit for just the output script):
//!   mode          "redeem" | "refund"
//!   txid, vout    funding outpoint
//!   value_sat     funding value
//!   fee_sat       absolute fee
//!   dest_spk      hex scriptPubKey to pay
//!   preimage      hex preimage (redeem only)
//!
//! Output: {"spk": hex, "redeem_script": hex, "tx": hex?, "txid": hex?}

use anyhow::{bail, Context, Result};
use bitcoin::secp256k1::{Secp256k1, SecretKey};
use bitcoin::{OutPoint, ScriptBuf, Txid};
use libswap::htlc::{Htlc, HtlcWrap};
use libswap::swap::{build_redeem_tx, build_refund_tx};
use serde_json::{json, Value};
use std::str::FromStr;

fn hex32(v: &Value, key: &str) -> Result<[u8; 32]> {
    let bytes = hex::decode(v[key].as_str().with_context(|| format!("missing {key}"))?)?;
    bytes
        .as_slice()
        .try_into()
        .with_context(|| format!("{key} must be 32 bytes"))
}

fn main() -> Result<()> {
    let arg = std::env::args()
        .nth(1)
        .context("usage: htlc-spend '<json>'")?;
    let v: Value = serde_json::from_str(&arg)?;
    let secp = Secp256k1::new();
    let redeem_key = SecretKey::from_slice(&hex32(&v, "redeem_key")?)?;
    let refund_key = SecretKey::from_slice(&hex32(&v, "refund_key")?)?;
    let wrap = match v["wrap"].as_str() {
        Some("p2sh") => HtlcWrap::P2sh,
        Some("p2wsh") => HtlcWrap::P2wsh,
        other => bail!("wrap must be p2sh or p2wsh, got {other:?}"),
    };
    let htlc = Htlc::new(
        hex32(&v, "hash_h")?,
        redeem_key.public_key(&secp),
        refund_key.public_key(&secp),
        v["locktime"].as_u64().context("missing locktime")? as u32,
    )?
    .with_wrap(wrap);

    let mut out = json!({
        "spk": hex::encode(htlc.script_pubkey().as_bytes()),
        "redeem_script": hex::encode(htlc.witness_script().as_bytes()),
    });
    let Some(mode) = v["mode"].as_str() else {
        println!("{out}");
        return Ok(());
    };
    let outpoint = OutPoint {
        txid: Txid::from_str(v["txid"].as_str().context("missing txid")?)?,
        vout: v["vout"].as_u64().context("missing vout")? as u32,
    };
    let value = v["value_sat"].as_u64().context("missing value_sat")?;
    let fee = v["fee_sat"].as_u64().context("missing fee_sat")?;
    let dest = ScriptBuf::from_bytes(hex::decode(
        v["dest_spk"].as_str().context("missing dest_spk")?,
    )?);
    let tx = match mode {
        "redeem" => build_redeem_tx(
            &htlc,
            outpoint,
            value,
            dest,
            fee,
            &hex32(&v, "preimage")?,
            &redeem_key,
        )?,
        "refund" => build_refund_tx(&htlc, outpoint, value, dest, fee, &refund_key)?,
        other => bail!("mode must be redeem or refund, got {other:?}"),
    };
    out["tx"] = json!(bitcoin::consensus::encode::serialize_hex(&tx));
    out["txid"] = json!(tx.compute_txid().to_string());
    println!("{out}");
    Ok(())
}
