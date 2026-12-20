// The UI's ONLY data paths (load-bearing invariant from SATCHEL_PLAN Phase E):
//   1. invoke('pactd_rpc', { method, params })  → all pactd JSON-RPC, INCLUDING
//      the C10 merchant registry (createmerchant/listmerchants/loadmerchant/…)
//   2. the get_/set_/save_ Satchel commands      → daemon-level config + UI prefs
// No other backend surface, and no swap logic, ever lives in the UI.

import { invoke } from "@tauri-apps/api/core";
import { tr } from "../i18n";
import type {
  CoinConfig,
  CoinConnInput,
  CoinTemplateList,
  ContactBook,
  Merchant,
  MerchantList,
  PrivateOffer,
  SwapFees,
  UiPrefs,
} from "./types";

/** True when running inside the Tauri webview (so `invoke` is wired up). */
export function inTauri(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

/**
 * One call shape for every pactd JSON-RPC method. Goes through Satchel's Rust
 * `pactd_rpc` proxy, which holds the cookie. Rejects with a string message
 * (Satchel maps daemon errors to `Err(String)`), so callers `catch (e)` and
 * surface `String(e)`.
 */
export async function rpc<T = unknown>(method: string, params: unknown[] = []): Promise<T> {
  return (await invoke("pactd_rpc", { method, params })) as T;
}

// ---- Merchant registry (C10) — now pactd RPCs, not Satchel commands --------
// pactd owns merchants (the Bitcoin-Core wallet analog). These are thin wrappers
// over `pactd_rpc`; switching is in-process (no relaunch).

export const listMerchants = () => rpc<MerchantList>("listmerchants");

/** Create a new merchant + switch to it (the seed is provisioned afterwards via
 *  the createseed/importseed RPCs). Returns the new `{ id, label }`. */
export const createMerchant = (label: string) =>
  rpc<Merchant>("createmerchant", [label]);

/** Switch the active merchant in-process. pactd refuses to switch away from a
 *  merchant with a live swap (fund-safety gate) — surfaced as a thrown error. */
export const selectMerchant = (id: string) => rpc<Merchant>("loadmerchant", [id]);

/** Rename a merchant — changes only its user-facing label (id/identity/seed are
 *  immutable). Touches just the manifest, so it's safe even mid-swap. Returns
 *  the updated `{ id, label }`. */
export const renameMerchant = (id: string, label: string) =>
  rpc<Merchant>("renamemerchant", [id, label]);

// ---- Satchel-native commands (persist daemon-level config + UI prefs) -------
// Tauri converts these camelCase arg keys to the Rust snake_case params.

/** Read per-install UI prefs from satchel.json (UI-1). */
export const getUiPrefs = () => invoke("get_ui_prefs") as Promise<UiPrefs>;

/** Patch per-install UI prefs in satchel.json (UI-1). Pass only what changed. */
export const setUiPrefs = (patch: Partial<UiPrefs>) =>
  invoke("set_ui_prefs", {
    theme: patch.theme ?? null,
    language: patch.language ?? null,
    navOpen: patch.nav_open ?? null,
    onboarded: patch.onboarded ?? null,
    offerTtlMin: patch.offer_ttl_min ?? null,
    notify: patch.notify ?? null,
    allCoins: patch.all_coins ?? null,
  }) as Promise<void>;

/** Push localized tray strings (issue #55): the tooltip mirrors the live-swap
 *  count; the menu labels follow the UI language. */
export const setTrayStatus = (tooltip: string, showLabel: string, quitLabel: string) =>
  invoke("set_tray_status", { tooltip, showLabel, quitLabel }) as Promise<void>;

/** Read the local-only contact book from satchel.json. Returns null until the
 *  UI has written one (an empty book). */
export const getContacts = () => invoke("get_contacts") as Promise<ContactBook | null>;

/** Persist the whole contact book (the UI writes the full map through on every
 *  change — it's small and single-user). Local only; never leaves the machine. */
export const setContacts = (contacts: ContactBook) =>
  invoke("set_contacts", { contacts }) as Promise<void>;

export const listCoinConfig = () => invoke("list_coin_config") as Promise<CoinConfig>;

/** Coin templates (connection defaults + icon availability) for the current
 *  network — the source for the setup picker. */
export const listCoinTemplates = () =>
  invoke("list_coin_templates") as Promise<CoinTemplateList>;

/** Save (upsert) a coin's structured connection. Satchel composes the backend
 *  URL (reading the cookie when auth = cookie) and relaunches pactd. */
export const saveCoin = (coinId: string, conn: CoinConnInput, confirmations: number | null) =>
  invoke("save_coin", { coinId, conn, confirmations }) as Promise<void>;

/** Preview the backend URL Satchel would compose+save for a structured
 *  connection — handed to `validatecoin` so validation hits the exact URL. */
export const composeCoinUrl = (coinId: string, conn: CoinConnInput) =>
  invoke("compose_coin_url", { coinId, conn }) as Promise<string>;

/** A coin's icon (from its coin pack) as a data: URL, or null. */
export const getCoinIcon = (coinId: string) =>
  invoke("get_coin_icon", { coinId }) as Promise<string | null>;

export const removeCoin = (coinId: string) => invoke("remove_coin", { coinId }) as Promise<void>;

export const saveBoard = (urls: string) => invoke("save_board", { urls }) as Promise<void>;

/** Save Nostr relay URLs (comma-separated; empty disables the transport). */
export const saveNostrRelays = (urls: string) =>
  invoke("save_nostr_relays", { urls }) as Promise<void>;

/** RC2: a dev-shareable diagnostics bundle for one swap (record + log lines),
 *  secrets scrubbed. Backs the per-swap "Dump logs" button. */
export const dumpSwap = (swapId: string) =>
  rpc<{ swap_id: string; pactd_version: string; record: unknown; log: string[] }>("dumpswap", [
    swapId,
  ]);

// ---- Private (off-market) offers — the Pact handbook (private offers) ------
// Thin wrappers over pactd RPCs. A private offer is built/signed/stored locally
// and handed to a friend as a `slip` string over their own chat; nothing is
// posted to a board. The friend's `takeOffer(slip)` routes into the same swap
// path as a board take.

/** Build a private offer; returns the pasteable slip string. give/want are
 *  `coin:amount`; t1/t2 are seconds (T2 < T1). `protocol` (optional) pins the
 *  swap type; omitted → the engine default. */
export const makePrivateOffer = (
  give: string,
  want: string,
  t1Secs: number,
  t2Secs: number,
  protocol?: string,
  ttlSecs?: number,
) =>
  rpc<{ slip: string }>(
    "makeprivateoffer",
    // protocol (param 4) + ttl_secs (param 5) optional; null at 4 sets the ttl
    // without forcing a protocol (opt_str ignores null).
    [give, want, t1Secs, t2Secs, protocol ?? null, ttlSecs ?? null],
  );

/** Take an offer from a pasted slip (decode + verify happen in pactd). */
export const takeOffer = (slip: string) => rpc<{ taken: boolean }>("takeoffer", [slip.trim()]);

/** The maker's outstanding private offers (local list). */
export const listPrivateOffers = () => rpc<{ offers: PrivateOffer[] }>("listprivateoffers");

/** Stop honoring a private offer's slip before its ttl lapses. */
export const cancelPrivateOffer = (offerId: string) =>
  rpc<{ cancelled: boolean }>("cancelprivateoffer", [offerId]);

// ---- app update check (GitHub releases, Phoenix pattern) -------------------
// Thin wrappers over the Satchel-native Rust commands. The check hits
// PoC-Consortium/satchel; failures (no releases yet / offline) reject and are
// treated as "no update" by the caller.

/** Update info from `check_app_update` (mirrors Rust `UpdateInfo`). */
export interface UpdateInfo {
  available: boolean;
  currentVersion: string;
  latestVersion: string | null;
  releaseUrl: string | null;
  releaseNotes: string | null;
  publishedAt: string | null;
}

/** Current app version (= satchel crate version) from the backend. */
export const getAppVersion = () => invoke("get_app_version") as Promise<string>;

/** Check GitHub for a newer release. Rejects on network/parse/no-release. */
export const checkAppUpdate = () => invoke("check_app_update") as Promise<UpdateInfo>;

/** Open an http(s) URL in the OS default browser (the webview blocks nav). */
export const openExternal = (url: string) => invoke("open_external", { url }) as Promise<void>;

/** Normalize a thrown value (string from Tauri, Error, anything) to a message. */
export function errMsg(e: unknown): string {
  const raw = typeof e === "string" ? e : e instanceof Error ? e.message : String(e);
  return friendlyError(raw);
}

/** The common failures in plain words first, with the technical text kept in
 *  brackets (support and bug reports need it). Anything else passes through
 *  unchanged. */
const FRIENDLY: [RegExp, string][] = [
  [/insufficient (funds|balance)|not enough (funds|balance)|cannot cover/i, "errors.funds"],
  [/connection refused|timed? ?out|unreachable|failed to lookup|no route to host|connection reset/i, "errors.network"],
  [/pactd is not running|engine (is )?not running/i, "errors.engine"],
  [/(wrong|bad|invalid|incorrect) passphrase/i, "errors.passphrase"],
  [/invalid address|unknown address|address .*(invalid|malformed)/i, "errors.address"],
  [/\bdust\b|below the minimum|too small/i, "errors.tooSmall"],
];
export function friendlyError(raw: string): string {
  for (const [re, key] of FRIENDLY) {
    if (re.test(raw)) return `${tr(key)} (${raw})`;
  }
  return raw;
}

/** The leg the user will LOCK and whether the core wallet covers it. */
export interface LockFunds {
  ok: boolean;
  coin: string;
  /** Spendable balance (sat). */
  haveSat: number;
  /** Lock amount + funding fee (sat). */
  needSat: number;
  feeSat: number;
  amountSat: number;
}

/** Pre-flight funds check for the leg the user will LOCK before they commit
 *  (maker locks `give`, taker locks `get`). Mirrors the engine's ensure_can_fund
 *  intent — balance must cover the lock amount plus the funding fee — so the
 *  make/take summaries can warn + disable BEFORE the RPC. Returns null when it
 *  can't be assessed (node/wallet unreadable); the UI then doesn't block, since
 *  the engine still hard-gates. `lockCoin` is passed as the `give` side of
 *  estimateswapfees so its `fund` leg is the lock-leg funding fee. */
export async function assessLockFunds(
  lockCoin: string,
  otherCoin: string,
  amountSat: number,
): Promise<LockFunds | null> {
  try {
    const [bal, fees] = await Promise.all([
      rpc<{ balance_sat: number }>("getbalance", [lockCoin]),
      rpc<SwapFees>("estimateswapfees", [lockCoin, otherCoin]),
    ]);
    const feeSat = fees.give.legs.find((l) => l.name === "fund")?.fee_sat ?? 0;
    const needSat = amountSat + feeSat;
    return {
      ok: bal.balance_sat >= needSat,
      coin: lockCoin,
      haveSat: bal.balance_sat,
      needSat,
      feeSat,
      amountSat,
    };
  } catch {
    return null;
  }
}
