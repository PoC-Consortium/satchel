// THROWAWAY P3 probe — read the deployed PactHtlcTrc20 on Nile from Rust and
// confirm its SHA-256 precompile returns the Bitcoin vector H. This is the
// read half of a TRON AccountLeg adapter proven live, with no TRON SDK: just
// an HTTPS POST to triggerconstantcontract + ABI-return decode.
//
// (The write/sign half — building+signing a TRON protobuf tx — is the larger
// remaining P3 chunk; it is already proven to work live via TronWeb in
// spike/usdt-tron. This probe closes the question "can the Rust engine read a
// real TRON contract?".)

const HOST: &str = "https://nile.trongrid.io";
// The live Nile deployment from spike/usdt-tron (hex, 41-prefixed).
const HTLC_HEX: &str = "4169af206426b27f9e4d0654a3066fee7c85cc6b2e";
// The Bitcoin-side vector from spec/vectors/htlc_v1.json.
const S: &str = "38d731c33bc1fd35538f6dac765528d412dd0c9acccbe387cf977a0650160569";
const H: &str = "78445fd4582c78526f83ecaeee3631ad4cb6dd429b3d0b29b0fa56289ebf5991";

fn main() {
    let url = format!("{HOST}/wallet/triggerconstantcontract");
    // bytes32 argument = the 32 preimage bytes as one ABI word (no selector).
    let body = serde_json::json!({
        "owner_address": HTLC_HEX,
        "contract_address": HTLC_HEX,
        "function_selector": "sha256Of(bytes32)",
        "parameter": S,
        "visible": false
    });

    let resp = ureq::post(&url)
        .set("content-type", "application/json")
        .send_json(body)
        .expect("POST triggerconstantcontract failed");
    let v: serde_json::Value = resp.into_json().expect("decode JSON");

    let got = v["constant_result"][0]
        .as_str()
        .unwrap_or_else(|| panic!("no constant_result: {v}"))
        .to_lowercase();

    println!("Rust -> Nile read of PactHtlcTrc20.sha256Of(s)");
    println!("  contract (Nile): {HTLC_HEX}");
    println!("  returned H     : 0x{got}");
    println!("  Bitcoin vector : 0x{H}");
    if got == H {
        println!("  MATCH: the real TRON contract's SHA-256 == the Bitcoin vector H.");
    } else {
        eprintln!("  MISMATCH");
        std::process::exit(1);
    }
}
