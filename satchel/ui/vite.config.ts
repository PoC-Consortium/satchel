import { existsSync, readdirSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import { en } from "./src/i18n/en";

// The brand profile ("one network, many faces", see brands/README.md): the
// same SATCHEL_BRAND variable the Rust builds read selects brands/<name>/.
// Its brand.json is compiled in as `__BRAND__`, its folder is importable as
// `@brand/...`, and its window title goes into index.html.
const brandDir = resolve(
  dirname(fileURLToPath(import.meta.url)),
  "../../brands",
  process.env.SATCHEL_BRAND || "satchel",
);
const brand = JSON.parse(readFileSync(resolve(brandDir, "brand.json"), "utf8"));
// A brand may show only some of the shipped coins (`coins` in brand.json).
// The engine still knows every coin, so the UI is told which shipped ones to
// leave out; coins the user adds as packs are never hidden.
const shippedCoins = [
  ...readFileSync(resolve(brandDir, "../../coins/index.toml"), "utf8")
    .replace(/#.*$/gm, "")
    .matchAll(/"([a-z0-9]+)"/g),
].map((m) => m[1]);
brand.hidden_coins = Array.isArray(brand.coins)
  ? shippedCoins.filter((id) => !brand.coins.includes(id))
  : [];

// A brand may reword the interface (`wording/<language>.json` in its folder):
// a flat map from a text's key ("nav.corkboard") to the brand's own text, per
// language. Checked here so a typo fails the build instead of silently
// showing the standard text: the language must be one the app ships, the key
// must exist, and the text may only use the placeholders the standard text has.
const languages = [
  ...readFileSync(resolve(brandDir, "../../satchel/ui/src/i18n/index.tsx"), "utf8").matchAll(
    /\{ code: "([a-z-]+)", name:/g,
  ),
].map((m) => m[1]);
const standardText = (key: string): string | undefined => {
  let cur: unknown = en;
  for (const part of key.split(".")) {
    if (cur === null || typeof cur !== "object") return undefined;
    cur = (cur as Record<string, unknown>)[part];
  }
  return typeof cur === "string" ? cur : undefined;
};
const placeholders = (text: string) => new Set([...text.matchAll(/\{(\w+)\}/g)].map((m) => m[1]));
const wordingDir = resolve(brandDir, "wording");
brand.wording = {} as Record<string, Record<string, string>>;
for (const file of existsSync(wordingDir) ? readdirSync(wordingDir) : []) {
  const where = `brands/${brand_folder()}/wording/${file}`;
  const lang = file.replace(/\.json$/, "");
  if (!file.endsWith(".json") || !languages.includes(lang)) {
    throw new Error(`${where}: not a language the app ships (${languages.join(", ")})`);
  }
  const map = JSON.parse(readFileSync(resolve(wordingDir, file), "utf8"));
  if (map === null || typeof map !== "object" || Array.isArray(map)) {
    throw new Error(`${where}: must be an object of "key": "text"`);
  }
  for (const [key, text] of Object.entries(map)) {
    const standard = standardText(key);
    if (standard === undefined) throw new Error(`${where}: unknown text key "${key}"`);
    if (typeof text !== "string" || !text.trim()) {
      throw new Error(`${where}: "${key}" must be a non-empty text`);
    }
    const allowed = placeholders(standard).add("app");
    const extra = [...placeholders(text)].filter((name) => !allowed.has(name));
    if (extra.length) {
      throw new Error(`${where}: "${key}" uses {${extra.join("}, {")}}, which the standard text does not have`);
    }
  }
  brand.wording[lang] = map;
}
function brand_folder(): string {
  return process.env.SATCHEL_BRAND || "satchel";
}

// Satchel's frontend build. Output goes to `ui/dist`, which tauri.conf.json
// points `frontendDist` at (and which `tauri::generate_context!()` embeds at
// compile time, so `cargo build` needs `dist` to exist — run `npm run build`
// first, or use `cargo tauri dev` which runs `beforeDevCommand`).
//
// Fixed dev port 5173 so tauri.conf.json's `devUrl` matches; `strictPort`
// makes a port clash fail loudly instead of silently moving the HMR server
// out from under Tauri.
export default defineConfig({
  plugins: [
    react(),
    {
      name: "brand-title",
      transformIndexHtml: (html: string) => html.replace("%BRAND_TITLE%", brand.window_title),
    },
  ],
  define: { __BRAND__: JSON.stringify(brand) },
  resolve: { alias: { "@brand": brandDir } },
  // Relative base so the embedded assets resolve under Tauri's custom
  // protocol (tauri://localhost) rather than an absolute host root.
  base: "./",
  clearScreen: false,
  build: {
    outDir: "dist",
    emptyOutDir: true,
    target: "esnext",
  },
  server: {
    // Bind explicitly to IPv4. Vite's default `localhost` binds to IPv6 `::1`
    // only on Windows, while Tauri's dev-server health probe hits IPv4
    // `127.0.0.1` — the mismatch leaves Tauri stuck "Waiting for your frontend
    // dev server to start". Pin both sides to 127.0.0.1 (see tauri.conf.json
    // devUrl) so they agree.
    host: "127.0.0.1",
    port: 5173,
    strictPort: true,
    // The brand folder lives outside the UI root.
    fs: { allow: [".", brandDir] },
  },
});
