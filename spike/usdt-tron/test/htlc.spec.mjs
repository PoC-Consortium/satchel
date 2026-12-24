// THROWAWAY SPIKE — Phase 0 of docs/design/usdt-tron.md. NOT production code.
//
// Proves, on a local EVM (a faithful stand-in for TRON's TVM for the SHA-256
// precompile, storage, and TRC-20 call semantics), that:
//   1. the contract's hashlock check is byte-for-byte Satchel's Bitcoin SHA256;
//   2. the SAME Bitcoin-side preimage/hash vector locks AND unlocks the escrow;
//   3. the full HTLC lifecycle holds: claim, wrong-preimage, refund timing,
//      double-settle, and per-swap uniqueness.
//
// The preimage/hash pair below is the real vector from spec/vectors/htlc_v1.json
// (the Bitcoin HTLC side), so a green run means a hashlock minted by the
// existing engine is spendable on the TVM leg with the same secret.

import { readFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";
import solc from "solc";
import ganache from "ganache";
import { ethers } from "ethers";

const __dirname = dirname(fileURLToPath(import.meta.url));
const root = join(__dirname, "..");

// --- the Bitcoin-side vector (spec/vectors/htlc_v1.json) ---------------------
const S = "0x38d731c33bc1fd35538f6dac765528d412dd0c9acccbe387cf977a0650160569";
const H = "0x78445fd4582c78526f83ecaeee3631ad4cb6dd429b3d0b29b0fa56289ebf5991";

// --- tiny test harness -------------------------------------------------------
let passed = 0;
function ok(cond, msg) {
  if (!cond) throw new Error("ASSERT FAILED: " + msg);
  passed++;
  console.log("  \u2713 " + msg);
}
async function reverts(promise, label) {
  try {
    const tx = await promise;
    await tx.wait();
  } catch (e) {
    passed++;
    console.log(`  \u2713 reverted as expected: ${label}`);
    return;
  }
  throw new Error("ASSERT FAILED: expected revert but it succeeded: " + label);
}

// --- compile -----------------------------------------------------------------
function compile() {
  const sources = {
    "PactHtlcTrc20.sol": { content: readFileSync(join(root, "contracts/PactHtlcTrc20.sol"), "utf8") },
    "MockUsdt.sol": { content: readFileSync(join(root, "contracts/MockUsdt.sol"), "utf8") },
  };
  const input = {
    language: "Solidity",
    sources,
    settings: {
      optimizer: { enabled: true, runs: 200 },
      // istanbul: no PUSH0 — TRON's TVM does not support PUSH0, so a real TRON
      // build must target a TVM-compatible EVM version (see README).
      evmVersion: "istanbul",
      outputSelection: { "*": { "*": ["abi", "evm.bytecode.object"] } },
    },
  };
  const out = JSON.parse(solc.compile(JSON.stringify(input)));
  const fatal = (out.errors || []).filter((e) => e.severity === "error");
  if (fatal.length) {
    throw new Error("solc errors:\n" + fatal.map((e) => e.formattedMessage).join("\n"));
  }
  const pick = (file, name) => ({
    abi: out.contracts[file][name].abi,
    bytecode: "0x" + out.contracts[file][name].evm.bytecode.object,
  });
  return {
    htlc: pick("PactHtlcTrc20.sol", "PactHtlcTrc20"),
    usdt: pick("MockUsdt.sol", "MockUsdt"),
  };
}

async function main() {
  console.log("USDT-TRON Phase-0 spike — HTLC mechanism proof\n");

  // Node's own SHA-256 of the 32-byte preimage must equal the Bitcoin vector H.
  const nodeH = "0x" + createHash("sha256").update(Buffer.from(S.slice(2), "hex")).digest("hex");
  ok(nodeH === H, "Node SHA256(32-byte s) == Bitcoin vector H");

  const { htlc, usdt } = compile();

  const g = ganache.provider({
    logging: { quiet: true },
    chain: { hardfork: "istanbul" },
    miner: { defaultGasPrice: 0 },
  });
  const provider = new ethers.BrowserProvider(g);
  const accs = await g.request({ method: "eth_accounts" });
  const deployer = await provider.getSigner(accs[0]);
  const bob = await provider.getSigner(accs[1]); // funder (locks USDT) — chain B
  const alice = await provider.getSigner(accs[2]); // receiver (reveals s, claims)
  const bobAddr = accs[1];
  const aliceAddr = accs[2];

  // Drive the chain clock through ganache directly — ethers' BrowserProvider
  // caches "latest", so block time is read/advanced via raw requests.
  const latestTs = async () =>
    parseInt((await g.request({ method: "eth_getBlockByNumber", params: ["latest", false] })).timestamp, 16);
  // A PERSISTENT clock offset (not a one-off block timestamp), so ganache's
  // estimateGas/pending block — which it builds from the wall clock — also sees
  // the advanced time; then mine a block to apply it.
  const advanceTime = async (secs) => {
    await g.request({ method: "evm_increaseTime", params: [secs] });
    await g.request({ method: "evm_mine", params: [] });
  };

  const AMOUNT = 100_000000n; // 100 USDT at 6 decimals

  // deploy mock USDT, mint to Bob
  const Usdt = new ethers.ContractFactory(usdt.abi, usdt.bytecode, deployer);
  const token = await (await Usdt.deploy()).waitForDeployment();
  const tokenAddr = await token.getAddress();
  await (await token.mint(bobAddr, 1000_000000n)).wait();

  // deploy HTLC pinned to the token
  const Htlc = new ethers.ContractFactory(htlc.abi, htlc.bytecode, deployer);
  const hc = await (await Htlc.deploy(tokenAddr)).waitForDeployment();
  console.log("  deployed MockUSDT + PactHtlcTrc20\n");

  // (1) the on-chain hashlock check equals Bitcoin's SHA256 ------------------
  console.log("[1] hashlock equivalence");
  const onchain = await hc.sha256Of(S);
  ok(onchain.toLowerCase() === H, "contract sha256Of(s) == Bitcoin vector H");

  // (2) happy path: TRON is chain B — Bob locks USDT, Alice claims with s -----
  console.log("\n[2] happy path (TRON = chain B: Bob locks, Alice reveals s)");
  const now = await latestTs();
  const t2 = BigInt(now + 3600);
  await (await token.connect(bob).approve(await hc.getAddress(), AMOUNT)).wait();
  const id = await hc.swapId(H, bobAddr, aliceAddr, AMOUNT, t2);
  await (await hc.connect(bob).newSwap(H, aliceAddr, AMOUNT, t2)).wait();
  ok((await token.balanceOf(await hc.getAddress())) === AMOUNT, "escrow holds 100 USDT after newSwap");
  ok(BigInt(await hc.secrets(id)) === 0n, "no secret is stored while the entry is unclaimed");
  // The test token answers like the real USDT on TRON: `false` from a transfer
  // that succeeded. Every claim and refund below goes through that.
  ok((await token.connect(bob).transfer.staticCall(aliceAddr, 1n)) === false, "test token: transfer returns false on success, like real USDT");

  // wrong preimage must not unlock
  const badS = "0x" + "11".repeat(32);
  await reverts(hc.connect(alice).claim(H, bobAddr, aliceAddr, AMOUNT, t2, badS), "claim with wrong preimage");

  // correct preimage claims; s is revealed in the Claimed event
  const claimRc = await (await hc.connect(alice).claim(H, bobAddr, aliceAddr, AMOUNT, t2, S)).wait();
  ok((await token.balanceOf(aliceAddr)) === AMOUNT, "Alice received 100 USDT");
  ok((await token.balanceOf(await hc.getAddress())) === 0n, "escrow empty after claim");
  const claimed = claimRc.logs.map((l) => { try { return hc.interface.parseLog(l); } catch { return null; } })
    .find((p) => p && p.name === "Claimed");
  ok(claimed && claimed.args.preimage.toLowerCase() === S, "Claimed event reveals s to the counterparty");
  ok((await hc.secrets(id)).toLowerCase() === S, "contract state holds s for the counterparty (secrets[id])");

  // claimed entry is terminal
  await reverts(hc.connect(alice).claim(H, bobAddr, aliceAddr, AMOUNT, t2, S), "double claim");
  await reverts(hc.connect(bob).refund(H, bobAddr, aliceAddr, AMOUNT, t2), "refund after claim");

  // (3) refund path + timelock + uniqueness -----------------------------------
  console.log("\n[3] refund path, timelock gate, uniqueness");
  const now2 = await latestTs();
  const t1 = BigInt(now2 + 3600);
  // use a distinct hashlock so the entry id differs from scenario 2
  const H2 = "0x" + createHash("sha256").update(Buffer.from("22".repeat(32), "hex")).digest("hex");
  await (await token.connect(bob).approve(await hc.getAddress(), AMOUNT)).wait();
  await (await hc.connect(bob).newSwap(H2, aliceAddr, AMOUNT, t1)).wait();

  // identical params while live -> rejected (anchor uniqueness)
  await (await token.connect(bob).approve(await hc.getAddress(), AMOUNT)).wait();
  await reverts(hc.connect(bob).newSwap(H2, aliceAddr, AMOUNT, t1), "duplicate live swap");

  // refund before timelock -> rejected
  await reverts(hc.connect(bob).refund(H2, bobAddr, aliceAddr, AMOUNT, t1), "refund before timelock");

  // advance past the timelock, then refund succeeds and returns funds to Bob
  const bobBefore = await token.balanceOf(bobAddr);
  await advanceTime(3700); // past the timelock (t1 = now2 + 3600)
  // Explicit gasLimit bypasses ethers' estimateGas pre-flight. ganache builds
  // that pre-flight block from the unadvanced wall clock, so it would spuriously
  // see "too early"; the mined block runs at the advanced time and succeeds.
  await (await hc.connect(bob).refund(H2, bobAddr, aliceAddr, AMOUNT, t1, { gasLimit: 200000 })).wait();
  ok((await token.balanceOf(bobAddr)) === bobBefore + AMOUNT, "Bob refunded 100 USDT after timelock");
  const id2 = await hc.swapId(H2, bobAddr, aliceAddr, AMOUNT, t1);
  ok(BigInt(await hc.secrets(id2)) === 0n, "a refunded entry never holds a secret");

  await g.disconnect();
  console.log(`\nALL CHECKS PASSED (${passed} assertions).`);
}

main().catch((e) => {
  console.error("\nSPIKE FAILED:\n" + (e.stack || e.message));
  process.exit(1);
});
