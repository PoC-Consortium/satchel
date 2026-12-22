// Private-chain helper for the regtest harness (pact/harness/framework/tron.py):
// deploy the HTLC + a mock USDT on a local TRON node, and fund test accounts.
// It is the harness's "faucet and deployer" — nothing here is used in production.
//
//   node scripts/regtest.mjs deploy <host> <funded-privkey>
//       -> prints {"usdt":"T…","htlc":"T…"}
//   node scripts/regtest.mjs fund <host> <funded-privkey> <usdt> <to> <usdt-units> <trx>
//       -> mints <usdt-units> mock USDT (base units) and sends <trx> TRX to <to>
//
// The private key is a pre-funded account of the throwaway local node (it hands
// them out at /admin/accounts-json). Never a real key.

import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";
import solc from "solc";
import { TronWeb } from "tronweb";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
// tronbox/tre rejects feeLimit > 1_000_000_000 (1000 TRX).
const FEE_LIMIT = 1_000_000_000;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function compile() {
  const files = ["PactHtlcTrc20.sol", "MockUsdt.sol"];
  const sources = {};
  for (const f of files) sources[f] = { content: readFileSync(join(root, "contracts", f), "utf8") };
  const input = {
    language: "Solidity",
    sources,
    settings: {
      optimizer: { enabled: true, runs: 200 },
      evmVersion: "istanbul", // TVM: no PUSH0
      outputSelection: { "*": { "*": ["abi", "evm.bytecode.object"] } },
    },
  };
  const out = JSON.parse(solc.compile(JSON.stringify(input)));
  const fatal = (out.errors || []).filter((e) => e.severity === "error");
  if (fatal.length) throw new Error(fatal.map((e) => e.formattedMessage).join("\n"));
  const pick = (file, name) => ({
    abi: out.contracts[file][name].abi,
    bytecode: out.contracts[file][name].evm.bytecode.object,
  });
  return { htlc: pick("PactHtlcTrc20.sol", "PactHtlcTrc20"), usdt: pick("MockUsdt.sol", "MockUsdt") };
}

// Wait for a tx's receipt and turn an on-chain revert into a thrown error
// (TRON's send() returns a txid at once and does not surface a revert).
async function confirmed(tw, txid, label) {
  for (let i = 0; i < 60; i++) {
    const info = await tw.trx.getTransactionInfo(txid).catch(() => null);
    if (info && info.blockNumber) {
      const res = info.receipt?.result;
      if (res && res !== "SUCCESS") throw new Error(`${label} reverted on-chain: ${res}`);
      return info;
    }
    await sleep(500);
  }
  throw new Error(`${label}: tx ${txid} not confirmed in time`);
}

async function deploy(tw) {
  const { htlc, usdt } = compile();
  const token = await tw.contract().new({ abi: usdt.abi, bytecode: usdt.bytecode, feeLimit: FEE_LIMIT, parameters: [] });
  const usdtAddr = tw.address.fromHex(token.address);
  const lock = await tw.contract().new({
    abi: htlc.abi,
    bytecode: htlc.bytecode,
    feeLimit: FEE_LIMIT,
    parameters: [tw.address.toHex(usdtAddr)],
  });
  console.log(JSON.stringify({ usdt: usdtAddr, htlc: tw.address.fromHex(lock.address) }));
}

async function fund(tw, usdtAddr, to, units, trx) {
  const { usdt } = compile();
  const token = await tw.contract(usdt.abi, usdtAddr);
  if (BigInt(units) > 0n) {
    const txid = await token.mint(to, units).send({ feeLimit: FEE_LIMIT });
    await confirmed(tw, txid, "mint");
  }
  if (Number(trx) > 0) {
    const res = await tw.trx.sendTransaction(to, Math.round(Number(trx) * 1e6));
    if (!res.result) throw new Error("TRX transfer rejected: " + JSON.stringify(res));
    await confirmed(tw, res.transaction.txID, "TRX transfer");
  }
  const bal = await token.balanceOf(to).call();
  console.log(JSON.stringify({ to, usdt: bal.toString(), sun: String(await tw.trx.getBalance(to)) }));
}

const [cmd, host, pk, ...rest] = process.argv.slice(2);
if (!cmd || !host || !pk) {
  console.error("usage: regtest.mjs deploy|fund <host> <privkey> …");
  process.exit(2);
}
const tw = new TronWeb({ fullHost: host, privateKey: pk.replace(/^0x/, "") });
try {
  if (cmd === "deploy") await deploy(tw);
  else if (cmd === "fund") await fund(tw, ...rest);
  else throw new Error(`unknown command ${cmd}`);
} catch (e) {
  console.error(e?.stack || String(e));
  process.exit(1);
}
