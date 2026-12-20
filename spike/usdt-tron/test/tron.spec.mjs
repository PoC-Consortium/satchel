// THROWAWAY SPIKE — proves the TRON wallet/wire primitives (src/tron.mjs):
//   1. address derivation matches TronWeb (the canonical library);
//   2. base58check <-> 20-byte hex round-trips and matches TronWeb;
//   3. the off-chain swapId matches the deployed contract's swapId();
//   4. contract calldata decodes back to its inputs;
//   5. the SAME 20-byte identity works as a TRON address and as the HTLC
//      contract's `address` parameter (the account-identity bridge).

import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";
import solc from "solc";
import ganache from "ganache";
import { ethers } from "ethers";
import { TronWeb } from "tronweb";
import * as tron from "../src/tron.mjs";

const __dirname = dirname(fileURLToPath(import.meta.url));
const root = join(__dirname, "..");
const H = "0x78445fd4582c78526f83ecaeee3631ad4cb6dd429b3d0b29b0fa56289ebf5991";
const S = "0x38d731c33bc1fd35538f6dac765528d412dd0c9acccbe387cf977a0650160569";

let passed = 0;
const ok = (c, m) => { if (!c) throw new Error("ASSERT FAILED: " + m); passed++; console.log("  \u2713 " + m); };

function compileHtlc() {
  const input = {
    language: "Solidity",
    sources: { "PactHtlcTrc20.sol": { content: readFileSync(join(root, "contracts/PactHtlcTrc20.sol"), "utf8") } },
    settings: { optimizer: { enabled: true, runs: 200 }, evmVersion: "istanbul",
      outputSelection: { "*": { "*": ["abi", "evm.bytecode.object"] } } },
  };
  const out = JSON.parse(solc.compile(JSON.stringify(input)));
  const c = out.contracts["PactHtlcTrc20.sol"]["PactHtlcTrc20"];
  return { abi: c.abi, bytecode: "0x" + c.evm.bytecode.object };
}

async function main() {
  console.log("USDT-TRON Phase-0 spike — TRON wallet/wire primitives\n");
  const tw = new TronWeb({ fullHost: "https://api.trongrid.io" }); // offline: only address utils used

  // (1) address derivation matches TronWeb -----------------------------------
  console.log("[1] key -> TRON address (vs TronWeb)");
  for (let i = 1; i <= 4; i++) {
    const priv = ethers.id("pact-tron-spike-key-" + i); // deterministic 32-byte key
    const mine = tron.privToTronBase58(priv);
    const theirs = tw.address.fromPrivateKey(priv.slice(2)); // TronWeb wants no 0x
    ok(mine === theirs, `priv #${i} -> ${mine} matches TronWeb`);
  }

  // (2) base58 <-> hex20 round-trip + TronWeb cross-check ---------------------
  console.log("\n[2] base58 <-> 20-byte hex");
  const priv = ethers.id("pact-tron-spike-key-1");
  const b58 = tron.privToTronBase58(priv);
  const evm = tron.tronBase58ToEvm(b58);
  ok(tron.evmToTronBase58(evm) === b58, "evm20 -> base58 -> evm20 round-trips");
  ok(("0x" + tw.address.toHex(b58).slice(2)) === evm.toLowerCase(), "tronBase58ToEvm matches TronWeb address.toHex");
  ok(tw.address.fromHex(tron.evmToTronHex(evm)) === b58, "evmToTronHex matches TronWeb address.fromHex");

  // (3) off-chain swapId matches the on-chain contract ------------------------
  console.log("\n[3] swapId parity with the contract");
  const { abi, bytecode } = compileHtlc();
  const g = ganache.provider({ logging: { quiet: true }, chain: { hardfork: "istanbul" }, miner: { defaultGasPrice: 0 } });
  const provider = new ethers.BrowserProvider(g);
  const accs = await g.request({ method: "eth_accounts" });
  const dep = await provider.getSigner(accs[0]);
  const token = accs[5]; // any address; token identity is irrelevant to swapId
  const hc = await (await new ethers.ContractFactory(abi, bytecode, dep).deploy(token)).waitForDeployment();

  const funder = accs[1], receiver = accs[2];
  const amount = 100_000000n, timelock = 1900000000n;
  const onchain = await hc.swapId(H, funder, receiver, amount, timelock);
  const offchain = tron.swapId(H, funder, receiver, amount, timelock);
  ok(onchain.toLowerCase() === offchain.toLowerCase(), "off-chain swapId == contract swapId");

  // (4) calldata decodes back to its inputs -----------------------------------
  console.log("\n[4] contract calldata");
  const data = tron.encodeClaim(H, funder, receiver, amount, timelock, S);
  const decoded = tron.IFACE.decodeFunctionData("claim", data);
  ok(decoded[0].toLowerCase() === H && decoded[5].toLowerCase() === S, "claim calldata round-trips (hashlock, preimage)");
  ok(data.slice(0, 10) === tron.IFACE.getFunction("claim").selector, "claim selector correct");

  // (5) the account-identity bridge, end to end -------------------------------
  console.log("\n[5] one 20-byte identity: TRON account == contract address param");
  const aliceTron = tron.evmToTronBase58(receiver);
  ok(aliceTron.startsWith("T"), `receiver as a TRON address: ${aliceTron}`);
  ok(tron.tronBase58ToEvm(aliceTron) === ethers.getAddress(receiver), "that TRON address maps back to the exact contract address param");

  await g.disconnect();
  console.log(`\nALL TRON PRIMITIVE CHECKS PASSED (${passed} assertions).`);
}

main().catch((e) => { console.error("\nTRON SPIKE FAILED:\n" + (e.stack || e.message)); process.exit(1); });
