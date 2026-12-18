import { expect, test, type Page } from "@playwright/test";

// pep-dex: the newcomer-friendly flows — Receive shows a scannable QR code,
// the offer form takes a TOTAL by default, and the swap dock speaks in steps.
const ADDR = "PZJkS2jC6MTSihTgfFpcefxEyeJFgjgGxs";
async function boot(page: Page, swaps: unknown[] = [], offers: unknown[] = []) {
  await page.addInitScript(({ ADDR, swaps, offers }) => {
    const w = window as unknown as Record<string, unknown>;
    w.testOffers = offers;
    const coins = [
      { id: "pep", display_name: "Pepecoin", symbol: "PEP", configured: true, status: "ok", tip_height: 1339780,
        capabilities: { cltv: true, segwit_v0: false, taproot: false }, confirmations: 20, nodeless: true },
      { id: "ltc", display_name: "Litecoin", symbol: "LTC", configured: true, status: "ok", tip_height: 3231994,
        capabilities: { cltv: true, segwit_v0: true, taproot: false }, confirmations: 6, nodeless: true },
    ];
    const rpc: Record<string, unknown> = {
      listmerchants: { active: "m1", merchants: [{ id: "m1", label: "Test", identity: "7f".repeat(32), active: true, locked: false }] },
      getinfo: { seed_exists: true, locked: false, version: "test", network: "mainnet", identity: "7f".repeat(32) },
      listcoins: { coins }, listpairs: { pairs: [] }, boardlistoffers: { offers: (w as { testOffers?: unknown[] }).testOffers ?? [] }, listmyoffers: { offers: [] },
      listswaps: swaps, listadaptorswaps: [], listpendingtakes: [], listprivateoffers: { offers: [] },
      boardstatus: { relays: [] }, getfeepolicy: {}, swapprogress: (swaps as { progress?: unknown }[]).map((x) => x.progress).filter(Boolean), setblocklist: {},
      getnewaddress: { address: ADDR }, listtransactions: { transactions: [] },
      estimateswapfees: { platform_fee_sat: 0, give: { coin_id: "pep", fee_rate_sat_per_vb: 1000, legs: [{ name: "fund", vbytes: 226, fee_sat: 226000 }] }, get: { coin_id: "ltc", fee_rate_sat_per_vb: 2, legs: [{ name: "redeem", vbytes: 150, fee_sat: 300 }] } },
    };
    w.__TAURI_INTERNALS__ = {
      metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main" } },
      transformCallback: () => 1,
      unregisterCallback: () => {},
      invoke: async (command: string, args: { method?: string } = {}) => {
        if (command === "get_ui_prefs") return { language: "en", theme: "light", onboarded: true, nav_open: true, offer_ttl_min: 60 };
        if (command === "get_contacts") return {};
        if (command === "list_coin_config") return { coins: [], network: "mainnet", board_urls: [] };
        if (command === "pactd_rpc") {
          const m = args.method!;
          if (m === "getbalance") return { balance_sat: 10000000000 };
          if (m in rpc) return rpc[m];
          return {};
        }
        return null;
      },
    };
  }, { ADDR, swaps, offers });
  await page.goto("/");
}

test("Receive shows the address as a QR code with a copy button", async ({ page }) => {
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await boot(page);
  await page.getByText("My coins", { exact: true }).first().click();
  await page.getByRole("button", { name: "Receive" }).first().click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText(ADDR);
  const qr = dialog.getByRole("img", { name: "QR code of the address" });
  await expect(qr).toBeVisible();
  expect(await qr.getAttribute("src")).toMatch(/^data:image\/png;base64,/);
  await expect(dialog.getByRole("button", { name: "Copy address" })).toBeVisible();
  expect(errors).toEqual([]);
});

test("Offer form takes the total by default and hides expert settings", async ({ page }) => {
  await boot(page);
  await page.getByText("Private offers", { exact: true }).first().click();
  await expect(page.getByLabel(/You want in total/)).toBeVisible();
  await expect(page.getByText("Safety timelock")).toHaveCount(0);
  await page.getByRole("button", { name: "Advanced settings" }).click();
  await expect(page.getByText("Safety timelock")).toBeVisible();
});

test("A running swap reads as plain steps", async ({ page }) => {
  const now = Math.floor(Date.now() / 1000);
  await boot(page, [{
    swap_id: "s1", role: "initiator", state: "funded_a", chain_a: { coin_id: "pep" }, chain_b: { coin_id: "ltc" },
    amount_a: 100000000000, amount_b: 1800000, t1: now + 40000, t2: now + 20000, created_at: now - 600,
    htlc_a_txid: "ab".repeat(32), counterparty_identity: "55".repeat(32), source: "local",
    progress: { swap_id: "s1", watching: "our_lock", coin: "pep", confs: 5, needed: 20, updated_at: now },
  }]);
  await expect(page.getByText("Step 2 of 4")).toBeVisible();
  await expect(page.getByText("Your coins are being locked safely")).toBeVisible();
  await expect(page.getByText(/about 15 min left/)).toBeVisible();
  await expect(page.getByText(/Nothing to do/)).toBeVisible();
});

test("Swap start page lists matching offers best-first with one Take button", async ({ page }) => {
  const now = Math.floor(Date.now() / 1000);
  const body = (give: string, ga: number, get: string, gt: number) => ({
    give_asset: give, give_amount: ga, get_asset: get, get_amount: gt, created: now - 60, ttl_secs: 86400,
    t1_secs: 43200, t2_secs: 21600, protocol: "pact-htlc-v1", wire: 1,
  });
  await boot(page, [], [
    { swap_id: "o1", from: "11".repeat(32), body: body("ltc", 1000000, "pep", 50000000000) },   // 0.01 LTC for 500 PEP
    { swap_id: "o2", from: "22".repeat(32), body: body("ltc", 3000000, "pep", 100000000000) },  // 0.03 LTC for 1000 PEP (better)
    { swap_id: "o3", from: "33".repeat(32), body: body("pep", 50000000000, "ltc", 1000000) },   // wrong direction
  ]);
  await expect(page.getByRole("heading", { name: "Swap" })).toBeVisible();
  await expect(page.getByText("Best offer", { exact: true })).toBeVisible();
  const cards = page.getByRole("button", { name: "Take" });
  await expect(cards).toHaveCount(2);
  // The best rate (0.03 LTC per 1000 PEP) comes first.
  await expect(page.getByText("1 PEP = 0.00003 LTC")).toBeVisible();
  await cards.first().click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("Takes about 1–2 hours");
  await expect(dialog).toContainText("you get your PEP back automatically");
});
