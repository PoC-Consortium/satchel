import { expect, test, type Page } from "@playwright/test";

// USDT on TRON in the production bundle, against an in-memory daemon: the
// wallet card with its fee-coin line, coin setup by network address, an offer
// priced in USDT, and the review that refuses a swap the fee coin cannot pay
// for. No daemon, seed, network service or user configuration is touched.

const BTC = {
  id: "btc",
  display_name: "Bitcoin",
  symbol: "BTC",
  decimals: 8,
  capabilities: { cltv: true, segwit_v0: true, taproot: true },
  configured: true,
  status: "ok",
  tip_height: 900000,
  nodeless: true,
  confirmations: 2,
  default_confirmations: 3,
  min_confirmations: 2,
};

const usdt = (over: Record<string, unknown> = {}) => ({
  id: "usdt-tron",
  display_name: "Tether USD (TRON)",
  symbol: "USDT",
  decimals: 6,
  kind: "account",
  family: "tvm",
  configured: true,
  status: "ok",
  confirmations: 1,
  default_confirmations: 1,
  min_confirmations: 1,
  address: "TXwbFgEw8swBrURDixarei2xiycEU3T9hP",
  default_endpoints: ["https://nile.trongrid.io"],
  htlc_contract: "TC2eukPTDe1w2SoRUPYYfabpxfmi7FgkVZ",
  balance: "25500000",
  gas_symbol: "TRX",
  gas_decimals: 6,
  gas_balance: 300_000_000,
  gas_reserve: 150_000_000,
  gas_ready: true,
  ...over,
});

interface Mock {
  usdt: Record<string, unknown>;
  swaps?: Record<string, unknown>[];
  history?: Record<string, unknown>;
}

async function boot(page: Page, mock: Mock) {
  await page.addInitScript(({ BTC, mock }) => {
    const w = window as unknown as Record<string, unknown>;
    const calls: { method: string; params: unknown[] }[] = [];
    w.testRpcCalls = calls;
    const saved: unknown[] = [];
    w.testSaved = saved;
    const rpc = (method: string, params: unknown[]) => {
      calls.push({ method, params });
      switch (method) {
        case "listmerchants":
          return { active: "test", merchants: [{ id: "test", label: "Test merchant" }] };
        case "getinfo":
          return { seed_exists: true, locked: false, version: "test", identity: "npub1test", network: "testnet" };
        case "listcoins":
          // `testUsdtBalance`: a deposit arriving while the app is open.
          return {
            network: "testnet",
            coins: [BTC, w.testUsdtBalance ? { ...mock.usdt, balance: w.testUsdtBalance } : mock.usdt],
          };
        case "getbalance":
          return params[0] === "btc"
            ? { balance_sat: 150_000_000, pending_sat: 0, immature_sat: 0 }
            : { balance_sat: 25_500_000, pending_sat: 0, immature_sat: 0 };
        case "listpairs":
          return {
            network: "testnet",
            pairs: [
              { coin_a: "btc", coin_b: "usdt-tron", protocols: ["htlc"], selectable: "htlc", both_configured: true, available: true },
            ],
          };
        case "estimateswapfees": {
          const account = (give: boolean) => ({
            coin_id: "usdt-tron",
            kind: "account",
            fee_coin: "TRX",
            fee_decimals: 6,
            energy_price: 100,
            fee_rate_is_fallback: false,
            reserve_native: 150_000_000,
            legs: give
              ? [
                  { name: "fund", energy: 155000, fee_native: 16_500_000 },
                  { name: "refund", energy: 50000, fee_native: 5_500_000 },
                ]
              : [{ name: "redeem", energy: 50000, fee_native: 5_500_000 }],
          });
          const utxo = (give: boolean) => ({
            coin_id: "btc",
            fee_rate_sat_per_vb: 2,
            fee_rate_is_fallback: false,
            legs: give
              ? [
                  { name: "fund", vbytes: 153, fee_sat: 306 },
                  { name: "refund", vbytes: 140, fee_sat: 280 },
                ]
              : [{ name: "redeem", vbytes: 150, fee_sat: 300 }],
          });
          const side = (coin: unknown, give: boolean) => (coin === "usdt-tron" ? account(give) : utxo(give));
          return { platform_fee_sat: 0, give: side(params[0], true), get: side(params[1], false) };
        }
        case "estimatesendfee":
          return { kind: "account", fee_coin: "TRX", fee_decimals: 6, token_fee_native: 4_000_000, native_fee_native: 500_000 };
        case "validatecoin":
          return { ok: true, tip_height: 61234567, genesis_hash: null };
        case "getnewaddress":
          return { address: "TXwbFgEw8swBrURDixarei2xiycEU3T9hP" };
        case "sendtoaddress":
        case "sendgas":
          return { txid: "ab".repeat(32) };
        case "boardstatus":
          return { relays: [] };
        case "boardlistoffers":
          return { offers: [] };
        case "listprivateoffers":
          return { offers: [] };
        case "serverstatus":
          return {
            servers: [
              { coin_id: "usdt-tron", url: "https://nile.trongrid.io", state: "healthy", role: "view", latency_ms: 180.4321, requests: 40, failures: 0 },
              { coin_id: "usdt-tron", url: "https://api.nileex.io", state: "down", role: "standby", retry_in_secs: 40, requests: 3, failures: 3, last_error: "HTTP 429" },
              { coin_id: "usdt-tron", url: "https://nile.tronstack.io", state: "untested", role: "standby", requests: 0, failures: 0 },
            ],
          };
        case "listtransactions":
          return mock.history ?? { kind: "account", available: false, transactions: [] };
        case "listswaps":
          return mock.swaps ?? [];
        case "listadaptorswaps":
        case "listpendingtakes":
        case "listmyoffers":
        case "swapprogress":
          return [];
        default:
          return {};
      }
    };
    w.__TAURI_INTERNALS__ = {
      metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main" } },
      transformCallback: () => 1,
      unregisterCallback: () => {},
      invoke: async (command: string, args: Record<string, unknown> = {}) => {
        switch (command) {
          case "get_ui_prefs":
            return { language: "en", theme: "light", onboarded: true };
          case "pactd_rpc":
            return rpc(args.method as string, (args.params as unknown[]) ?? []);
          case "list_coin_config":
            return {
              network: "testnet",
              board_urls: [],
              coins: [
                { coin_id: "btc", chain_data: "ssl://e.example:50002", funding_wallet: "pact-seed", extra_backends: ["ssl://e.example:50002"] },
                { coin_id: "usdt-tron", chain_data: "https://nile.trongrid.io", funding_wallet: "account", extra_backends: ["https://nile.trongrid.io"] },
              ],
            };
          case "list_coin_templates":
            return { network: "testnet", coins: [] };
          case "compose_coin_url":
            return ((args.conn as { extra_backends?: string[] }).extra_backends ?? []).join(",");
          case "save_coin":
            saved.push(args);
            return null;
          case "get_app_version":
            return "0.0.0-test";
          default:
            return null;
        }
      },
    };
  }, { BTC, mock });
  await page.goto("/");
}

const rpcCalls = (page: Page) =>
  page.evaluate(() => (window as unknown as { testRpcCalls: { method: string; params: unknown[] }[] }).testRpcCalls);

function watchErrors(page: Page): string[] {
  const errors: string[] = [];
  page.on("pageerror", (error) => errors.push(error.message));
  return errors;
}

test("wallet card shows USDT in its own decimals, the fee coin, and sends both", async ({ page }) => {
  const errors = watchErrors(page);
  await boot(page, { usdt: usdt() });
  await page.getByRole("button", { name: "Wallets", exact: true }).click();
  const card = page.locator(".MuiCard-root", { hasText: "Tether USD (TRON)" });
  // 25,500,000 units at six decimals — not 0.255 at Bitcoin's eight.
  await expect(card).toContainText("25.5");
  await expect(card).toContainText("300 TRX for fees");

  // One address that never changes: no talk of fresh addresses.
  await card.getByRole("button", { name: "Receive", exact: true }).click();
  await expect(page.getByRole("dialog")).toContainText("This is your one USDT address");
  await expect(page.getByRole("dialog")).not.toContainText("fresh address");
  await page.getByRole("dialog").getByRole("button", { name: "Close" }).click();

  // Sending the token: no fee rate to pick, the fee is quoted in TRX.
  await card.getByRole("button", { name: "Send", exact: true }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("Spendable: 25.5 USDT");
  await expect(dialog).toContainText("~4 TRX");
  await dialog.getByLabel("USDT address").fill("TXwbFgEw8swBrURDixarei2xiycEU3T9hP");
  const amount = dialog.getByLabel("Amount");
  await amount.fill("1.1234567"); // seven decimals: one too many
  await expect(dialog).toContainText("USDT has 6 decimal places at most.");
  await expect(dialog.getByRole("button", { name: "Review", exact: true })).toBeDisabled();
  await amount.fill("2.5");
  await dialog.getByRole("button", { name: "Review", exact: true }).click();
  await expect(dialog).toContainText("2.5 USDT");
  await dialog.getByRole("button", { name: "Send", exact: true }).click();
  await expect(dialog).toBeHidden();
  let calls = await rpcCalls(page);
  expect(calls.find((c) => c.method === "sendtoaddress")?.params).toEqual([
    "usdt-tron",
    "TXwbFgEw8swBrURDixarei2xiycEU3T9hP",
    "2.5",
  ]);

  // Sending the fee coin goes out by its own call.
  await card.getByRole("button", { name: "Send TRX", exact: true }).click();
  await expect(dialog).toContainText("Spendable: 300 TRX");
  await dialog.getByLabel("TRX address").fill("TXwbFgEw8swBrURDixarei2xiycEU3T9hP");
  await dialog.getByLabel("Amount").fill("12.5");
  await dialog.getByRole("button", { name: "Review", exact: true }).click();
  await dialog.getByRole("button", { name: "Send", exact: true }).click();
  await expect(dialog).toBeHidden();
  calls = await rpcCalls(page);
  expect(calls.find((c) => c.method === "sendgas")?.params).toEqual([
    "usdt-tron",
    "TXwbFgEw8swBrURDixarei2xiycEU3T9hP",
    "12.5",
  ]);
  expect(errors).toEqual([]);
});

test("coin setup takes a network address and nothing else", async ({ page }) => {
  const errors = watchErrors(page);
  await boot(page, { usdt: usdt({ configured: false, status: "unconfigured", address: null, gas_balance: null, gas_ready: null }) });
  await page.getByRole("button", { name: "Settings", exact: true }).first().click();
  await page.getByRole("tab", { name: "Coins", exact: true }).click();
  const card = page.locator(".MuiCard-root", { hasText: "Tether USD (TRON)" }).first();
  await card.getByRole("button", { name: "Set up", exact: true }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("USDT is a token");
  // No node / Electrum choice, no confirmations to pick.
  await expect(dialog).not.toContainText("Electrum");
  await expect(dialog.getByLabel("Confirmations")).toHaveCount(0);
  const field = dialog.getByLabel("Network address (one per line)");
  await expect(field).toHaveValue("https://nile.trongrid.io");

  await field.fill("nile.trongrid.io");
  await dialog.getByRole("button", { name: "Check address", exact: true }).click();
  await expect(dialog).toContainText("must start with http:// or https://");
  await expect(dialog.getByRole("button", { name: "Save", exact: true })).toBeDisabled();

  await field.fill("https://nile.trongrid.io");
  await dialog.getByRole("button", { name: "Check address", exact: true }).click();
  await expect(dialog).toContainText("Right network");
  await dialog.getByRole("button", { name: "Save", exact: true }).click();
  await expect(dialog).toBeHidden();
  const saved = await page.evaluate(() => (window as unknown as { testSaved: unknown[] }).testSaved);
  expect(saved).toEqual([
    {
      coinId: "usdt-tron",
      conn: { funding_wallet: "account", extra_backends: ["https://nile.trongrid.io"] },
      confirmations: null,
    },
  ]);
  const calls = await rpcCalls(page);
  expect(calls.find((c) => c.method === "validatecoin")?.params).toEqual(["usdt-tron", "https://nile.trongrid.io"]);
  expect(errors).toEqual([]);
});

async function reviewOffer(page: Page) {
  await page.getByRole("button", { name: "Post an offer", exact: true }).click();
  // BTC is the thing priced, USDT the unit of price: "sell 0.01 BTC at 95,000".
  await expect(page.getByRole("button", { name: "Sell BTC", exact: true })).toBeVisible();
  await page.getByLabel("Amount").fill("0.01");
  await page.getByRole("textbox", { name: "Price", exact: true }).fill("95000");
  await page.getByRole("button", { name: "Post offer", exact: true }).click();
  return page.getByRole("dialog");
}

test("an offer priced in USDT carries six-decimal amounts and TRX fees", async ({ page }) => {
  const errors = watchErrors(page);
  await boot(page, { usdt: usdt() });
  const dialog = await reviewOffer(page);
  await expect(dialog).toContainText("0.01 BTC");
  await expect(dialog).toContainText("950.0 USDT");
  // The USDT side of the fee preview is in TRX, not in USDT.
  await expect(dialog).toContainText("5.5 TRX");
  await expect(dialog).toContainText("Network fees on the USDT side are paid in TRX");
  await dialog.getByRole("button", { name: "Post offer" }).click();
  const calls = await rpcCalls(page);
  const post = calls.find((c) => c.method === "boardpostoffer");
  expect(post?.params.slice(0, 2)).toEqual(["btc:0.01", "usdt-tron:950.0"]);
  expect(errors).toEqual([]);
});

test("a swap the fee coin cannot pay for is refused in the review", async ({ page }) => {
  const errors = watchErrors(page);
  await boot(page, { usdt: usdt({ gas_balance: 20_000_000, gas_ready: false }) });
  const dialog = await reviewOffer(page);
  await expect(dialog).toContainText("Not enough TRX to trade USDT");
  await expect(dialog).toContainText("about 150 TRX");
  await expect(dialog.getByRole("button", { name: "Post offer" })).toBeDisabled();
  expect(errors).toEqual([]);
});

test("the Network page lists the USDT endpoints with their roles", async ({ page }) => {
  await boot(page, { usdt: usdt({ servers_total: 3, servers_healthy: 1, servers_down: 1 }) });
  await page.getByRole("button", { name: "Network", exact: true }).first().click();
  await page.getByRole("tab", { name: "Tether USD (TRON)" }).click();
  await expect(page.getByText(/up to three carry the traffic/)).toBeVisible();
  await expect(page.getByText("1 / 3 healthy")).toBeVisible();
  for (const url of ["https://nile.trongrid.io", "https://api.nileex.io", "https://nile.tronstack.io"]) {
    await expect(page.getByText(url)).toBeVisible();
  }
  await expect(page.getByText("view", { exact: true })).toBeVisible();
  await expect(page.getByText("retry in 40s")).toBeVisible();
  await expect(page.getByText("180 ms")).toBeVisible();
});

test("a deposit shows on the wallet card without leaving the page", async ({ page }) => {
  await boot(page, { usdt: usdt() });
  await page.getByRole("button", { name: "Wallets", exact: true }).click();
  const card = page.locator(".MuiCard-root", { hasText: "Tether USD (TRON)" });
  await expect(card).toContainText("25.5");
  await page.evaluate(() => {
    (window as unknown as Record<string, unknown>).testUsdtBalance = "125500000";
  });
  // The coin list is polled every ten seconds.
  await expect(card).toContainText("125.5", { timeout: 20_000 });
});

test("a swap names the token by its symbol and points at the swap contract", async ({ page }) => {
  const swap = {
    swap_id: "ab".repeat(16),
    role: "participant",
    state: "funded_a",
    chain_a: { coin_id: "btc", network: "testnet" },
    chain_b: { coin_id: "usdt-tron", network: "testnet" },
    amount_a: 50_000,
    amount_b: 44_000_000,
    t1: 1_900_000_000,
    t2: 1_899_990_000,
    created_at: 1_899_980_000,
    htlc_a_txid: "cd".repeat(32),
    htlc_b_txid: null,
    account_lock_txid: "ef".repeat(32),
    counterparty_identity: "npub1other",
  };
  await boot(page, { usdt: usdt(), swaps: [swap] });
  await page.getByRole("button", { name: "Swaps", exact: true }).click();
  await expect(page.getByText(/Next: lock your USDT\./).first()).toBeVisible();
  await expect(page.getByText(/USDT-TRON/)).toHaveCount(0);
  await page.getByRole("button", { name: "Show on-chain detail" }).first().click();
  await expect(page.getByText("Swap contract")).toBeVisible();
  await expect(page.getByText("TC2eukPTDe1w2SoRUPYYfabpxfmi7FgkVZ")).toBeVisible();
  // Our own lock is a contract call: its transaction is shown beside it.
  await expect(page.getByText("ef".repeat(32))).toBeVisible();
});

test("taking over another machine's USDT swap names that machine", async ({ page }) => {
  const swap = {
    swap_id: "ab".repeat(16),
    role: "participant",
    state: "funded_b",
    chain_a: { coin_id: "btc", network: "testnet" },
    chain_b: { coin_id: "usdt-tron", network: "testnet" },
    amount_a: 70_000,
    amount_b: 63_000_000,
    t1: 1_900_000_000,
    t2: 1_899_990_000,
    created_at: 1_899_980_000,
    htlc_a_txid: "cd".repeat(32),
    htlc_b_txid: null,
    counterparty_identity: "npub1other",
    source: "foreign",
    machine_label: "M-633e",
  };
  await boot(page, { usdt: usdt(), swaps: [swap] });
  await page.getByRole("button", { name: "Swaps", exact: true }).click();
  await page.getByText("Take over", { exact: true }).first().click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("Take over M-633e's swaps?");
  await expect(dialog).not.toContainText("{");
});

test("activity lists token and fee-coin movements and the steps of a swap", async ({ page }) => {
  const errors = watchErrors(page);
  const row = (over: Record<string, unknown>) => ({
    txid: "aa".repeat(32),
    timestamp: 1_798_149_066,
    what: "received",
    native: false,
    amount: "0",
    incoming: false,
    counterparty: "TGoCA3VBr768ratffn81w5LYezVysjcods",
    fee_native: null,
    confirmed: true,
    failed: false,
    ...over,
  });
  const history = {
    kind: "account",
    available: true,
    transactions: [
      row({ txid: "01".repeat(32), what: "swap_claim", amount: "44000000", incoming: true, counterparty: "TC2eukPTDe1w2SoRUPYYfabpxfmi7FgkVZ", fee_native: 7_700_000, confirmed: false }),
      row({ txid: "02".repeat(32), what: "swap_lock", amount: "36400000", counterparty: "TC2eukPTDe1w2SoRUPYYfabpxfmi7FgkVZ", fee_native: 13_382_000 }),
      row({ txid: "03".repeat(32), what: "approve", fee_native: 2_300_000 }),
      row({ txid: "04".repeat(32), what: "received", native: true, amount: "300000000", incoming: true }),
      row({ txid: "05".repeat(32), what: "sent", amount: "5500000", fee_native: 4_000_000, failed: true }),
    ],
  };
  await boot(page, { usdt: usdt(), history });
  await page.getByRole("button", { name: "Wallets", exact: true }).click();
  const card = page.locator(".MuiCard-root", { hasText: "Tether USD (TRON)" });
  await card.getByRole("button", { name: "Activity", exact: true }).click();
  const dialog = page.getByRole("dialog");
  const rows = dialog.locator("tbody tr");
  await expect(rows).toHaveCount(5);
  await expect(rows.nth(0)).toContainText("Received from a swap");
  await expect(rows.nth(0)).toContainText("pending");
  await expect(rows.nth(0)).toContainText("+44.0 USDT");
  await expect(rows.nth(0)).toContainText("7.7");
  await expect(rows.nth(0)).toContainText("Swap contract");
  await expect(rows.nth(1)).toContainText("Locked for a swap");
  await expect(rows.nth(1)).toContainText("−36.4 USDT");
  await expect(rows.nth(1)).toContainText("13.382");
  await expect(rows.nth(2)).toContainText("Swap allowance");
  await expect(rows.nth(3)).toContainText("+300 TRX");
  await expect(rows.nth(3)).toContainText("TGoCA3…sjcods");
  await expect(rows.nth(4)).toContainText("failed");
  await expect(dialog).toContainText("comes from a single network address");
  expect(errors).toEqual([]);
});

test("activity says so when no network address keeps a history", async ({ page }) => {
  await boot(page, { usdt: usdt() });
  await page.getByRole("button", { name: "Wallets", exact: true }).click();
  const card = page.locator(".MuiCard-root", { hasText: "Tether USD (TRON)" });
  await card.getByRole("button", { name: "Activity", exact: true }).click();
  await expect(page.getByRole("dialog")).toContainText("keeps a transaction history");
});
