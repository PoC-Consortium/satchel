// Private-chain helper for the regtest harness (pact/harness/framework/tron.py):
// deploy the HTLC + a mock USDT on a local TRON node, and fund test accounts.
// It is the harness's "faucet and deployer" — nothing here is used in production.
//
//   node scripts/regtest.mjs address <host> <privkey>
//       -> prints {"address":"T…"} — the account that key signs for
//   node scripts/regtest.mjs deploy <host> <privkey> [token]
//       -> prints {"usdt":"T…","htlc":"T…"}. With [token], no test token is
//          deployed: the HTLC is pinned to that existing one (a public test
//          network's copy of the real USDT, say)
//   node scripts/regtest.mjs mint <host> <privkey> <usdt> <to> <usdt-units>
//       -> mints <usdt-units> mock USDT (base units) to <to>
//   node scripts/regtest.mjs lock <host> <privkey> <usdt> <htlc> <hashlock-hex> <receiver> <usdt-units> <timelock>
//       -> locks <usdt-units> from the key's OWN account under <hashlock-hex>,
//          for scenarios where somebody places a lock that is not the agreed one
//   node scripts/regtest.mjs sendtrx <host> <privkey> <to> <sun>
//       -> pays <sun> from the key's account (a PUBLIC test network has no
//          admin faucet; there the harness tops parties up from one funded key)
//
// TRX is not handled here on the private chain: the harness sets balances through the node's own
// test-admin API (tre_setAccountBalance).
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
  // A public network answers this only some blocks later: allow two minutes.
  for (let i = 0; i < 240; i++) {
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

async function deploy(tw, existingToken) {
  const { htlc, usdt } = compile();
  const usdtAddr = existingToken ?? tw.address.fromHex(
    (await tw.contract().new({ abi: usdt.abi, bytecode: usdt.bytecode, feeLimit: FEE_LIMIT, parameters: [] })).address);
  const lock = await tw.contract().new({
    abi: htlc.abi,
    bytecode: htlc.bytecode,
    feeLimit: FEE_LIMIT,
    parameters: [tw.address.toHex(usdtAddr)],
  });
  console.log(JSON.stringify({ usdt: usdtAddr, htlc: tw.address.fromHex(lock.address) }));
}

async function mint(tw, usdtAddr, to, units) {
  const { usdt } = compile();
  const token = await tw.contract(usdt.abi, usdtAddr);
  const txid = await token.mint(to, units).send({ feeLimit: FEE_LIMIT });
  await confirmed(tw, txid, "mint");
  const bal = await token.balanceOf(to).call();
  console.log(JSON.stringify({ to, usdt: bal.toString() }));
}

async function lock(tw, usdtAddr, htlcAddr, hashlock, receiver, units, timelock) {
  const { htlc, usdt } = compile();
  const me = tw.defaultAddress.base58;
  const token = await tw.contract(usdt.abi, usdtAddr);
  await confirmed(tw, await token.mint(me, units).send({ feeLimit: FEE_LIMIT }), "mint");
  await confirmed(tw, await token.approve(htlcAddr, units).send({ feeLimit: FEE_LIMIT }), "approve");
  const escrow = await tw.contract(htlc.abi, htlcAddr);
  const txid = await escrow
    .newSwap("0x" + hashlock.replace(/^0x/, ""), receiver, units, timelock)
    .send({ feeLimit: FEE_LIMIT });
  await confirmed(tw, txid, "newSwap");
  console.log(JSON.stringify({ txid, funder: me }));
}

async function sendtrx(tw, to, sun) {
  const res = await tw.trx.sendTransaction(to, Number(sun));
  if (!res?.result) throw new Error(`sendtrx failed: ${JSON.stringify(res)}`);
  await confirmed(tw, res.txid ?? res.transaction?.txID, "sendtrx");
  console.log(JSON.stringify({ to, sun: Number(sun) }));
}

const [cmd, host, pk, ...rest] = process.argv.slice(2);
if (!cmd || !host || !pk) {
  console.error("usage: regtest.mjs address|deploy|mint|lock|sendtrx <host> <privkey> …");
  process.exit(2);
}
const tw = new TronWeb({ fullHost: host, privateKey: pk.replace(/^0x/, "") });
try {
  if (cmd === "address") console.log(JSON.stringify({ address: tw.defaultAddress.base58 }));
  else if (cmd === "deploy") await deploy(tw, rest[0]);
  else if (cmd === "mint") await mint(tw, ...rest);
  else if (cmd === "lock") await lock(tw, ...rest);
  else if (cmd === "sendtrx") await sendtrx(tw, ...rest);
  else throw new Error(`unknown command ${cmd}`);
} catch (e) {
  console.error(e?.stack || String(e));
  process.exit(1);
}
