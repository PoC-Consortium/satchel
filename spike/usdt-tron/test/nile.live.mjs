// THROWAWAY SPIKE — the LIVE Phase-0 run on the TRON Nile testnet (real TVM:
// real SHA-256 precompile, real block.timestamp, real solidification). Closes
// the one P0 item the local-EVM harness could not: a genuine TRON node.
//
// Usage:
//   node test/nile.live.mjs
// First run: generates a throwaway testnet key, prints its address + the faucet
// link, and exits. Fund that address (free testnet TRX), then run it again — it
// deploys the token + HTLC, then does approve -> newSwap -> claim(s) with the
// REAL Bitcoin vector, and a short-timelock refund. Everything on-chain on Nile.
//
// The generated key and deployed addresses are thrown-away testnet artifacts;
// both files are gitignored. This key is NOT derived from any real Pact seed.

import { readFileSync, writeFileSync, existsSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";
import solc from "solc";
import { TronWeb } from "tronweb";
import { ethers } from "ethers";
import { privToTronBase58 } from "../src/tron.mjs";

const __dirname = dirname(fileURLToPath(import.meta.url));
const root = join(__dirname, "..");
const HOST = process.env.TRON_HOST || "https://nile.trongrid.io";
const KEYF = join(root, ".nile-key.json");
const STATEF = join(root, ".nile-state.json");

const S = "0x38d731c33bc1fd35538f6dac765528d412dd0c9acccbe387cf977a0650160569";
const H = "0x78445fd4582c78526f83ecaeee3631ad4cb6dd429b3d0b29b0fa56289ebf5991";
const AMOUNT = 100_000000n; // 100 USDT at 6 decimals
// Deploy/call fee cap. Nile allows a generous cap; a local tronbox/tre node
// rejects feeLimit > 1_000_000_000 (1000 TRX). Override for tre via env.
const FEE_LIMIT = Number(process.env.TRON_FEE_LIMIT) || 2_000_000_000;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function loadOrCreateKey() {
  if (existsSync(KEYF)) return JSON.parse(readFileSync(KEYF, "utf8"));
  const pk = ethers.Wallet.createRandom().privateKey; // 0x…
  const rec = { privateKey: pk, address: privToTronBase58(pk) };
  writeFileSync(KEYF, JSON.stringify(rec, null, 2));
  return rec;
}

function compile() {
  const files = ["PactHtlcTrc20.sol", "MockUsdt.sol"];
  const sources = {};
  for (const f of files) sources[f] = { content: readFileSync(join(root, "contracts", f), "utf8") };
  const input = { language: "Solidity", sources, settings: {
    optimizer: { enabled: true, runs: 200 }, evmVersion: "istanbul", // TVM: no PUSH0
    outputSelection: { "*": { "*": ["abi", "evm.bytecode.object"] } } } };
  const out = JSON.parse(solc.compile(JSON.stringify(input)));
  const fatal = (out.errors || []).filter((e) => e.severity === "error");
  if (fatal.length) throw new Error(fatal.map((e) => e.formattedMessage).join("\n"));
  const pick = (file, name) => ({ abi: out.contracts[file][name].abi, bytecode: out.contracts[file][name].evm.bytecode.object });
  return { htlc: pick("PactHtlcTrc20.sol", "PactHtlcTrc20"), usdt: pick("MockUsdt.sol", "MockUsdt") };
}

async function main() {
  const key = loadOrCreateKey();
  const tw = new TronWeb({ fullHost: HOST, privateKey: key.privateKey.replace(/^0x/, "") });
  const me = tw.defaultAddress.base58;
  const balTrx = Number(await tw.trx.getBalance(me)) / 1e6;

  console.log("USDT-TRON Phase-0 LIVE run on Nile");
  console.log("  endpoint:", HOST);
  console.log("  funder address:", me);
  console.log("  TRX balance:", balTrx, "\n");

  if (balTrx < 200) {
    console.log("==> ACTION NEEDED: fund this address with testnet TRX, then re-run.");
    console.log("    Nile faucet:  https://nileex.io/join/getJoinPage");
    console.log("    (paste the address above; it grants free test TRX in ~seconds.)");
    console.log("    ~1000 TRX is plenty for deploys + calls. Then: node test/nile.live.mjs");
    return;
  }

  const { htlc, usdt } = compile();
  let state = existsSync(STATEF) ? JSON.parse(readFileSync(STATEF, "utf8")) : {};

  // deploy token + HTLC once; reuse across re-runs to save energy
  if (!state.usdt) {
    console.log("deploying MockUSDT…");
    const c = await tw.contract().new({ abi: usdt.abi, bytecode: usdt.bytecode, feeLimit: FEE_LIMIT, parameters: [] });
    state.usdt = c.address; writeFileSync(STATEF, JSON.stringify(state, null, 2));
  }
  if (!state.htlc) {
    console.log("deploying PactHtlcTrc20 (pinned to the token)…");
    const c = await tw.contract().new({ abi: htlc.abi, bytecode: htlc.bytecode, feeLimit: FEE_LIMIT,
      parameters: [tw.address.toHex(state.usdt)] });
    state.htlc = c.address; writeFileSync(STATEF, JSON.stringify(state, null, 2));
  }
  console.log("  USDT:", state.usdt, "\n  HTLC:", state.htlc, "\n");

  const token = await tw.contract(usdt.abi, state.usdt);
  const hc = await tw.contract(htlc.abi, state.htlc);
  const receiver = privToTronBase58(ethers.Wallet.createRandom().privateKey); // receives USDT; needs no TRX

  // Send a state-changing call and WAIT for its on-chain receipt. TRON .send()
  // returns a txid immediately and does NOT surface a revert, and a dependent
  // call must not race ahead of an unconfirmed parent (~3s blocks) — exactly
  // what made an un-waited claim read 0. This also turns an on-chain revert
  // (REVERT / OUT_OF_ENERGY) into a thrown error.
  const send = async (method, label) => {
    const txid = await method.send({ feeLimit: 1_000_000_000 });
    for (let i = 0; i < 40; i++) {
      await sleep(3000);
      const info = await tw.trx.getTransactionInfo(txid);
      if (info && info.blockNumber) {
        const res = info.receipt?.result;
        if (res && res !== "SUCCESS")
          throw new Error(`${label} reverted on-chain: ${res} ${JSON.stringify(info.contractResult || [])}`);
        return info;
      }
    }
    throw new Error(`${label}: tx ${txid} not confirmed in time`);
  };
  let ok = 0;
  const check = (c, m) => { if (!c) throw new Error("ASSERT FAILED: " + m); ok++; console.log("    \u2713 " + m); };

  // [1] REAL TVM SHA-256 precompile accepts the Bitcoin vector -------------
  const raw = await hc.sha256Of(S).call();
  // TronWeb may return a bytes32 as a hex string or a BigNumber-like; normalize.
  const hex = typeof raw === "string" ? raw : (raw?._hex ?? raw?.toString?.() ?? String(raw));
  const got = "0x" + hex.replace(/^0x/, "").toLowerCase().padStart(64, "0");
  console.log("[1] real-TVM sha256Of(s):", got);
  check(got.toLowerCase() === H.toLowerCase(), "real TVM SHA-256 precompile == Bitcoin vector H");

  // ensure the funder holds USDT to escrow (wait for it to confirm)
  await send(token.mint(me, (10_000_000000n).toString()), "mint");

  // [2] happy path: approve -> newSwap -> claim(s) --------------------------
  console.log("[2] happy path (approve -> newSwap -> claim with the preimage)");
  const tClaim = Math.floor(Date.now() / 1000) + 3600;
  await send(token.approve(state.htlc, AMOUNT.toString()), "approve");
  await send(hc.newSwap(H, receiver, AMOUNT.toString(), tClaim), "newSwap");
  await send(hc.claim(H, me, receiver, AMOUNT.toString(), tClaim, S), "claim");
  const rbal = BigInt((await token.balanceOf(receiver).call()).toString());
  check(rbal === AMOUNT, `receiver got ${Number(rbal) / 1e6} USDT via claim(s) on Nile`);

  // [3] refund path with a real short timelock ------------------------------
  console.log("[3] refund path (real 60s block.timestamp timelock)");
  const tRefund = Math.floor(Date.now() / 1000) + 60;
  const H2 = ethers.sha256("0x" + "22".repeat(32));
  await send(token.approve(state.htlc, AMOUNT.toString()), "approve");
  await send(hc.newSwap(H2, receiver, AMOUNT.toString(), tRefund), "newSwap");
  const before = BigInt((await token.balanceOf(me).call()).toString());
  console.log("    waiting for the timelock to pass…");
  await sleep(70000);
  await send(hc.refund(H2, me, receiver, AMOUNT.toString(), tRefund), "refund");
  const after = BigInt((await token.balanceOf(me).call()).toString());
  check(after - before === AMOUNT, "funder refunded after the timelock on Nile");

  console.log(`\nLIVE NILE RUN COMPLETE — ${ok}/3 on-chain checks passed.`);
  console.log("  USDT:", state.usdt, " HTLC:", state.htlc, " (Nile)");
}

main().catch((e) => { console.error("\nNILE LIVE RUN FAILED:\n" + (e.stack || e.message)); process.exit(1); });
