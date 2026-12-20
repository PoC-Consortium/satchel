// THROWAWAY SPIKE — TRON wallet + wire primitives (Phase-0 proof of the P3/P4
// building blocks). Pure functions, no network. In the real engine these live
// in a Rust `chain-tron` crate; here they are proven offline against TronWeb
// (the canonical library) and against the deployed HTLC contract.
//
// The whole point: a TRON account is secp256k1 (the SAME curve the Pact seed
// already derives), and its on-chain identity is a 20-byte value — exactly the
// `address` the HTLC contract stores. base58check is only a display encoding
// over `0x41 ‖ <20 bytes> ‖ checksum`. So the engine derives the key as it does
// today and only needs this encoding/decoding adapter plus ABI call building.

import { ethers } from "ethers";

const ABI = [
  "function newSwap(bytes32 hashlock, address receiver, uint256 amount, uint64 timelock) returns (bytes32)",
  "function claim(bytes32 hashlock, address funder, address receiver, uint256 amount, uint64 timelock, bytes32 preimage)",
  "function refund(bytes32 hashlock, address funder, address receiver, uint256 amount, uint64 timelock)",
  "function swapId(bytes32 hashlock, address funder, address receiver, uint256 amount, uint64 timelock) pure returns (bytes32)",
];
export const IFACE = new ethers.Interface(ABI);

/// secp256k1 private key (0x… 32 bytes) -> TRON address, 21-byte hex "41….".
export function privToTronHex(priv) {
  const pub = ethers.SigningKey.computePublicKey(priv, /*compressed=*/ false); // 0x04 ‖ X ‖ Y
  const hash = ethers.keccak256(ethers.getBytes(pub).slice(1)); // drop the 0x04 tag
  return "41" + hash.slice(2).slice(-40); // 0x41 ‖ last 20 bytes of keccak
}

/// 21-byte TRON hex ("41….") -> base58check string ("T….").
export function tronHexToBase58(tronHex) {
  const body = ethers.getBytes("0x" + tronHex);
  const checksum = ethers.getBytes(ethers.sha256(ethers.sha256(body))).slice(0, 4);
  return ethers.encodeBase58(ethers.concat([body, checksum]));
}

export const privToTronBase58 = (priv) => tronHexToBase58(privToTronHex(priv));

/// The 20-byte on-chain identity shared by a TRON account and an EVM/TVM
/// `address` contract parameter. These bridge the two forms.
export const evmToTronHex = (evm) => "41" + evm.toLowerCase().replace(/^0x/, "");
export const evmToTronBase58 = (evm) => tronHexToBase58(evmToTronHex(evm));

export function tronBase58ToEvm(b58) {
  let hex = ethers.decodeBase58(b58).toString(16);
  hex = hex.padStart(50, "0"); // 25 bytes: 0x41 ‖ 20 ‖ 4-byte checksum
  if (hex.slice(0, 2) !== "41") throw new Error("not a TRON mainnet address (missing 0x41 prefix)");
  return ethers.getAddress("0x" + hex.slice(2, 42)); // the 20-byte body
}

/// The per-swap commitment id — MUST equal the contract's
/// keccak256(abi.encode(hashlock, funder, receiver, amount, timelock)).
export function swapId(hashlock, funder, receiver, amount, timelock) {
  const enc = ethers.AbiCoder.defaultAbiCoder().encode(
    ["bytes32", "address", "address", "uint256", "uint64"],
    [hashlock, funder, receiver, amount, timelock]
  );
  return ethers.keccak256(enc);
}

/// Contract call data. On TRON this is what `triggerSmartContract` carries; the
/// TVM uses the identical Ethereum ABI, so this encoding is wire-correct there.
export const encodeNewSwap = (hashlock, receiver, amount, timelock) =>
  IFACE.encodeFunctionData("newSwap", [hashlock, receiver, amount, timelock]);
export const encodeClaim = (hashlock, funder, receiver, amount, timelock, preimage) =>
  IFACE.encodeFunctionData("claim", [hashlock, funder, receiver, amount, timelock, preimage]);
export const encodeRefund = (hashlock, funder, receiver, amount, timelock) =>
  IFACE.encodeFunctionData("refund", [hashlock, funder, receiver, amount, timelock]);
