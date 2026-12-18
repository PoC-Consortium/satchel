import { expect, test, type Page } from "@playwright/test";

// pep-dex: Pepecoin and Dogecoin have CLTV but no SegWit (classic P2SH HTLC).
// The offer form derives tradable pairs client-side and must offer PEP/LTC
// exactly like the engine's registry::protocols_for does (CLTV on both legs).
async function boot(page: Page) {
  await page.addInitScript(() => {
    const w = window as unknown as Record<string, unknown>;
    const coins = [
      { id: "pep", display_name: "Pepecoin", symbol: "PEP", configured: true, status: "ok", tip_height: 1339723,
        capabilities: { cltv: true, segwit_v0: false, taproot: false }, confirmations: 60, nodeless: true },
      { id: "ltc", display_name: "Litecoin", symbol: "LTC", configured: true, status: "ok", tip_height: 3231994,
        capabilities: { cltv: true, segwit_v0: true, taproot: false }, confirmations: 6, nodeless: true },
    ];
    const rpc: Record<string, unknown> = {
      listmerchants: { active: "m1", merchants: [{ id: "m1", label: "Test", identity: "7f".repeat(32), active: true, locked: false }] },
      getinfo: { seed_exists: true, locked: false, version: "test", network: "mainnet", identity: "7f".repeat(32) },
      listcoins: { coins },
      listpairs: { pairs: [] },
      boardlistoffers: { offers: [] }, listmyoffers: { offers: [] }, listswaps: { swaps: [] },
      listadaptorswaps: { swaps: [] }, listpendingtakes: { takes: [] }, listprivateoffers: { offers: [] },
      boardstatus: { relays: [] }, getfeepolicy: {}, swapprogress: { progress: [] }, setblocklist: {},
    };
    w.__TAURI_INTERNALS__ = {
      metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main" } },
      transformCallback: () => 1,
      unregisterCallback: () => {},
      invoke: async (command: string, args: { method?: string; params?: unknown[] } = {}) => {
        if (command === "get_ui_prefs") return { language: "en", theme: "light", onboarded: true, nav_open: true, offer_ttl_min: 60 };
        if (command === "get_contacts") return {};
        if (command === "pactd_rpc") {
          const m = args.method!;
          if (m === "getbalance") return { balance_sat: 0 };
          if (m in rpc) return rpc[m];
          return {};
        }
        return null;
      },
    };
  });
  await page.goto("/");
}

test("PEP/LTC is offered as a tradable pair (CLTV-only HTLC)", async ({ page }) => {
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await boot(page);
  await page.getByText("Create private offer", { exact: true }).first().click();
  await expect(page.getByText(/No tradable pairs/)).toHaveCount(0);
  await expect(page.getByText(/PEP\s*\/\s*LTC/).first()).toBeVisible();
  expect(errors).toEqual([]);
});
