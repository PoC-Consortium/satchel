// THROWAWAY SPIKE — edge cases for the HTLC contract: the token-movement checks
// against non-standard tokens (no-return and false-return) and the input
// guards. Complements test/htlc.spec.mjs (the mechanism/lifecycle proof).

import { readFileSync, readdirSync } from "node:fs";
import { createHash } from "node:crypto";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";
import solc from "solc";
import ganache from "ganache";
import { ethers } from "ethers";

const __dirname = dirname(fileURLToPath(import.meta.url));
const root = join(__dirname, "..");
const H = "0x78445fd4582c78526f83ecaeee3631ad4cb6dd429b3d0b29b0fa56289ebf5991";
const S = "0x38d731c33bc1fd35538f6dac765528d412dd0c9acccbe387cf977a0650160569";

let passed = 0;
function ok(c, m) { if (!c) throw new Error("ASSERT FAILED: " + m); passed++; console.log("  \u2713 " + m); }
// `fn` runs the call; use `.staticCall` (eth_call) so ganache propagates the
// real revert reason — its estimateGas path strips it to "missing revert data".
async function reverts(fn, label, wantMsg) {
  try { await fn(); }
  catch (e) {
    const msg = e.reason || e.shortMessage || e.message || "";
    if (wantMsg && !msg.includes(wantMsg)) throw new Error(`wrong revert for ${label}: wanted "${wantMsg}", got "${msg}"`);
    passed++; console.log(`  \u2713 reverted as expected: ${label}${wantMsg ? ` ("${wantMsg}")` : ""}`); return;
  }
  throw new Error("ASSERT FAILED: expected revert but succeeded: " + label);
}

function compileAll() {
  const dir = join(root, "contracts");
  const sources = {};
  for (const f of readdirSync(dir).filter((f) => f.endsWith(".sol"))) {
    sources[f] = { content: readFileSync(join(dir, f), "utf8") };
  }
  const input = {
    language: "Solidity", sources,
    settings: { optimizer: { enabled: true, runs: 200 }, evmVersion: "istanbul",
      outputSelection: { "*": { "*": ["abi", "evm.bytecode.object"] } } },
  };
  const out = JSON.parse(solc.compile(JSON.stringify(input)));
  const fatal = (out.errors || []).filter((e) => e.severity === "error");
  if (fatal.length) throw new Error("solc errors:\n" + fatal.map((e) => e.formattedMessage).join("\n"));
  const all = {};
  for (const file of Object.keys(out.contracts))
    for (const name of Object.keys(out.contracts[file]))
      all[name] = { abi: out.contracts[file][name].abi, bytecode: "0x" + out.contracts[file][name].evm.bytecode.object };
  return all;
}

async function main() {
  console.log("USDT-TRON Phase-0 spike — edge cases\n");
  const c = compileAll();
  const g = ganache.provider({ logging: { quiet: true }, chain: { hardfork: "istanbul" }, miner: { defaultGasPrice: 0 } });
  const provider = new ethers.BrowserProvider(g);
  const accs = await g.request({ method: "eth_accounts" });
  const dep = await provider.getSigner(accs[0]);
  const bob = await provider.getSigner(accs[1]);
  const alice = await provider.getSigner(accs[2]);
  const bobAddr = accs[1], aliceAddr = accs[2];
  const latestTs = async () => parseInt((await g.request({ method: "eth_getBlockByNumber", params: ["latest", false] })).timestamp, 16);
  const AMOUNT = 100_000000n;

  const factory = (name, signer = dep) => new ethers.ContractFactory(c[name].abi, c[name].bytecode, signer);
  const deploy = async (name, args = []) => (await factory(name).deploy(...args)).waitForDeployment();

  // (1) the escrow accepts a NO-RETURN token (USDT-on-ETH shape) ----------
  console.log("[1] non-standard tokens");
  {
    const tok = await deploy("NoReturnUsdt");
    const ta = await tok.getAddress();
    await (await tok.mint(bobAddr, 1000_000000n)).wait();
    const hc = await deploy("PactHtlcTrc20", [ta]);
    const hca = await hc.getAddress();
    await (await tok.connect(bob).approve(hca, AMOUNT)).wait();
    const t = BigInt((await latestTs()) + 3600);
    await (await hc.connect(bob).newSwap(H, aliceAddr, AMOUNT, t)).wait();
    await (await hc.connect(alice).claim(H, bobAddr, aliceAddr, AMOUNT, t, S)).wait();
    ok((await tok.balanceOf(aliceAddr)) === AMOUNT, "no-return token: full claim succeeds (judged by the balance, not the return)");
  }

  // (2) a token that returns false AND moves nothing cannot be locked ------
  {
    const tok = await deploy("FalseUsdt");
    const ta = await tok.getAddress();
    await (await tok.mint(bobAddr, 1000_000000n)).wait();
    const hc = await deploy("PactHtlcTrc20", [ta]);
    await (await tok.connect(bob).approve(await hc.getAddress(), AMOUNT)).wait();
    const t = BigInt((await latestTs()) + 3600);
    await reverts(() => hc.connect(bob).newSwap.staticCall(H, aliceAddr, AMOUNT, t), "false-return token funding", "transferFrom failed");
  }

  // (3) input guards + lookup -------------------------------------------------
  console.log("\n[2] input guards");
  const usdt = await deploy("MockUsdt");
  const ua = await usdt.getAddress();
  await (await usdt.mint(bobAddr, 1000_000000n)).wait();
  const hc = await deploy("PactHtlcTrc20", [ua]);
  const hcAddr = await hc.getAddress();
  await (await usdt.connect(bob).approve(hcAddr, 1000_000000n)).wait();
  const now = await latestTs();
  await reverts(() => hc.connect(bob).newSwap.staticCall(H, aliceAddr, AMOUNT, BigInt(now - 1)), "timelock in the past", "timelock in past");
  await reverts(() => hc.connect(bob).newSwap.staticCall(H, aliceAddr, 0n, BigInt(now + 3600)), "zero amount", "amount=0");
  await reverts(() => hc.connect(bob).newSwap.staticCall(H, ethers.ZeroAddress, AMOUNT, BigInt(now + 3600)), "zero receiver", "receiver=0");
  await reverts(() => hc.connect(bob).newSwap.staticCall(H, hcAddr, AMOUNT, BigInt(now + 3600)), "receiver is the escrow itself", "receiver=escrow");
  await reverts(() => hc.connect(alice).claim.staticCall(H, bobAddr, aliceAddr, AMOUNT, BigInt(now + 3600), S), "claim with no funded swap", "no swap");

  // (4) constructor guard (deploy has no staticCall; accept a generic revert) --
  await reverts(() => factory("PactHtlcTrc20").deploy(ethers.ZeroAddress), "deploy with token=0");

  await g.disconnect();
  console.log(`\nALL EDGE CHECKS PASSED (${passed} assertions).`);
}

main().catch((e) => { console.error("\nEDGE SPIKE FAILED:\n" + (e.stack || e.message)); process.exit(1); });
