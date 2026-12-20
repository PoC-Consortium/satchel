import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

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
