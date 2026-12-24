//! Sync TRON HTTP client (TronGrid / java-tron REST). Same pattern proven in
//! `spike/tron-rs-probe` and `spike/tron-rs-sign`: plain `ureq` POSTs, no async.
//!
//! Finality model: TRON finalizes at the **solid block**. The full-node
//! endpoints (`/wallet/...`) reflect the head; the solidity endpoints
//! (`/walletsolidity/...`) reflect only solidified (irreversible) state. Reading
//! the same fact from both tells us [`crate::Finality`] directly.

use crate::{LegError, Result};
use serde_json::Value;

#[derive(Clone)]
pub struct TronHttp {
    /// Base endpoints, tried in order (spec §10 wants ≥2 independent views; the
    /// engine composes the quorum, this just fails over on transport errors).
    endpoints: Vec<String>,
}

impl TronHttp {
    pub fn new(endpoints: Vec<String>) -> Self {
        TronHttp { endpoints }
    }

    fn post(&self, path: &str, body: &Value) -> Result<Value> {
        let mut last = None;
        for base in &self.endpoints {
            let url = format!("{}{}", base.trim_end_matches('/'), path);
            match ureq::post(&url)
                .set("content-type", "application/json")
                .send_json(body.clone())
            {
                Ok(resp) => {
                    return resp
                        .into_json::<Value>()
                        .map_err(|e| LegError::Transport(e.to_string()))
                }
                Err(e) => last = Some(e.to_string()),
            }
        }
        Err(LegError::Transport(
            last.unwrap_or_else(|| "no endpoints".into()),
        ))
    }

    /// Head block number + blockID (hash) for the TAPoS ref-block fields.
    pub fn now_block(&self) -> Result<(i64, String)> {
        let b = self.post("/wallet/getnowblock", &serde_json::json!({}))?;
        let num = b["block_header"]["raw_data"]["number"]
            .as_i64()
            .ok_or_else(|| LegError::Transport("no block number".into()))?;
        let id = b["blockID"]
            .as_str()
            .ok_or_else(|| LegError::Transport("no blockID".into()))?;
        Ok((num, id.to_string()))
    }

    /// The head-block timestamp in Unix **seconds** — the chain's own clock, for
    /// comparing against a leg's absolute `locktime`. The node reports it in
    /// milliseconds; we floor to seconds.
    pub fn now_block_time_secs(&self) -> Result<u64> {
        let b = self.post("/wallet/getnowblock", &serde_json::json!({}))?;
        let ms = b["block_header"]["raw_data"]["timestamp"]
            .as_i64()
            .ok_or_else(|| LegError::Transport("no block timestamp".into()))?;
        Ok((ms.max(0) as u64) / 1000)
    }

    /// The latest SOLIDIFIED (irreversible) block number.
    pub fn solid_block(&self) -> Result<i64> {
        let b = self.post("/walletsolidity/getnowblock", &serde_json::json!({}))?;
        b["block_header"]["raw_data"]["number"]
            .as_i64()
            .ok_or_else(|| LegError::Transport("no solid block number".into()))
    }

    /// Broadcast signed protobuf bytes (hex). Returns the accepted txid.
    pub fn broadcast_hex(&self, signed_hex: &str, expected_txid: &str) -> Result<String> {
        let resp = self.post(
            "/wallet/broadcasthex",
            &serde_json::json!({ "transaction": signed_hex }),
        )?;
        if resp.get("result").and_then(Value::as_bool) != Some(true) {
            return Err(LegError::Rejected(resp.to_string()));
        }
        if let Some(node_txid) = resp.get("txid").and_then(Value::as_str) {
            if node_txid != expected_txid {
                return Err(LegError::Rejected(format!(
                    "node txid {node_txid} != signed txid {expected_txid}"
                )));
            }
        }
        Ok(expected_txid.to_string())
    }

    /// Transaction info (receipt) by id, or `None` until it is mined.
    pub fn tx_info(&self, txid_hex: &str) -> Result<Option<Value>> {
        let info = self.post(
            "/wallet/gettransactioninfobyid",
            &serde_json::json!({ "value": txid_hex }),
        )?;
        if info.get("blockNumber").is_some() {
            Ok(Some(info))
        } else {
            Ok(None)
        }
    }

    /// A read-only (constant) contract call. Returns the first `constant_result`
    /// hex word-string, or empty if the node returned none. `param_hex` is the
    /// bare ABI-encoded parameter (no selector), per TRON's API. With
    /// `solid=true` the call runs against the solidified (irreversible) state.
    pub fn constant_call(
        &self,
        owner_hex41: &str,
        contract_hex41: &str,
        function_selector: &str,
        param_hex: &str,
        solid: bool,
    ) -> Result<String> {
        let path = if solid {
            "/walletsolidity/triggerconstantcontract"
        } else {
            "/wallet/triggerconstantcontract"
        };
        let v = self.post(
            path,
            &serde_json::json!({
                "owner_address": owner_hex41,
                "contract_address": contract_hex41,
                "function_selector": function_selector,
                "parameter": param_hex,
                "visible": false,
            }),
        )?;
        Ok(v["constant_result"][0].as_str().unwrap_or("").to_string())
    }

    /// Estimated energy for a (would-be) call, via the constant-call receipt.
    pub fn estimate_energy(
        &self,
        owner_hex41: &str,
        contract_hex41: &str,
        function_selector: &str,
        param_hex: &str,
    ) -> Result<u64> {
        let v = self.post(
            "/wallet/triggerconstantcontract",
            &serde_json::json!({
                "owner_address": owner_hex41,
                "contract_address": contract_hex41,
                "function_selector": function_selector,
                "parameter": param_hex,
                "visible": false,
            }),
        )?;
        Ok(v["energy_used"].as_u64().unwrap_or(0))
    }

    /// The id (hash, hex) of block 0. A TRON network's chain id is the last
    /// four bytes of it, which is how one network is told from another.
    pub fn genesis_block_id(&self) -> Result<String> {
        let b = self.post("/wallet/getblockbynum", &serde_json::json!({ "num": 0 }))?;
        b["blockID"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| LegError::Transport("no genesis blockID".into()))
    }

    /// Is there contract code at this address on the node's chain?
    pub fn contract_exists(&self, addr_b58: &str) -> Result<bool> {
        let v = self.post(
            "/wallet/getcontract",
            &serde_json::json!({ "value": addr_b58, "visible": true }),
        )?;
        Ok(v["bytecode"].as_str().is_some_and(|code| !code.is_empty()))
    }

    /// What one unit of energy costs when it is paid for by burning the
    /// native coin, in sun — a chain parameter the network votes on.
    pub fn energy_price_sun(&self) -> Result<u64> {
        let v = self.post("/wallet/getchainparameters", &serde_json::json!({}))?;
        v["chainParameter"]
            .as_array()
            .and_then(|params| {
                params
                    .iter()
                    .find(|p| p["key"].as_str() == Some("getEnergyFee"))
            })
            .and_then(|p| p["value"].as_u64())
            .ok_or_else(|| LegError::Transport("no getEnergyFee chain parameter".into()))
    }

    /// TRX balance (sun) of an account by base58 address.
    pub fn balance_sun(&self, addr_b58: &str) -> Result<i64> {
        let v = self.post(
            "/wallet/getaccount",
            &serde_json::json!({ "address": addr_b58, "visible": true }),
        )?;
        Ok(v["balance"].as_i64().unwrap_or(0))
    }

    /// Free + delegated energy available to an account.
    pub fn energy_available(&self, addr_b58: &str) -> Result<u64> {
        let v = self.post(
            "/wallet/getaccountresource",
            &serde_json::json!({ "address": addr_b58, "visible": true }),
        )?;
        let limit = v["EnergyLimit"].as_u64().unwrap_or(0);
        let used = v["EnergyUsed"].as_u64().unwrap_or(0);
        Ok(limit.saturating_sub(used))
    }

    /// Query the HTLC's `Claimed(id, preimage)` events for one swap id, newest
    /// first, and return the `preimage` field if present. Uses TronGrid's event
    /// API (`/v1/contracts/{addr}/events`).
    ///
    /// `only_confirmed=false`: the revealed secret is self-verifying
    /// (`sha256(s)==hashlock`, re-checked by the caller) and actionable the
    /// instant it appears — once we hold `s` we can claim our own leg even if
    /// the TRON claim later reorgs. Waiting for solidification here would only
    /// delay our counter-claim, so we read the reveal as early as possible.
    pub fn claimed_preimage(&self, contract_b58: &str, id_hex: &str) -> Result<Option<[u8; 32]>> {
        // event API lives under the base host, not /wallet.
        for base in &self.endpoints {
            let url = format!(
                "{}/v1/contracts/{}/events?event_name=Claimed&only_confirmed=false&limit=200",
                base.trim_end_matches('/'),
                contract_b58
            );
            let resp = match ureq::get(&url).call() {
                Ok(r) => r,
                Err(_) => continue,
            };
            let v: Value = resp
                .into_json()
                .map_err(|e| LegError::Transport(e.to_string()))?;
            if let Some(items) = v["data"].as_array() {
                for it in items {
                    let r = &it["result"];
                    // `id` is the indexed topic; `preimage` the data word.
                    let ev_id = r["id"].as_str().unwrap_or("");
                    if ev_id.trim_start_matches("0x").eq_ignore_ascii_case(id_hex) {
                        if let Some(p) = r["preimage"].as_str() {
                            let bytes = hex::decode(p.trim_start_matches("0x"))
                                .map_err(|e| LegError::Transport(e.to_string()))?;
                            if bytes.len() == 32 {
                                let mut o = [0u8; 32];
                                o.copy_from_slice(&bytes);
                                return Ok(Some(o));
                            }
                        }
                    }
                }
            }
            return Ok(None);
        }
        Ok(None)
    }
}
