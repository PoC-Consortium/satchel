// Writes satchel/tauri.brand.conf.json: the Tauri config overlay for one brand.
// Usage: node brands/tauri-config.mjs <brand>
// Pass the result to the bundler: cargo tauri build --config tauri.brand.conf.json
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const name = process.argv[2] ?? process.env.SATCHEL_BRAND ?? "satchel";
const dir = join(here, name);
const brand = JSON.parse(readFileSync(join(dir, "brand.json"), "utf8"));
const base = JSON.parse(readFileSync(join(here, "..", "satchel", "tauri.conf.json"), "utf8"));

const overlay = {
  productName: brand.name,
  identifier: brand.identifier,
  app: {
    // An overlay replaces arrays whole, so carry the base window over.
    windows: [{ ...base.app.windows[0], title: brand.window_title }],
  },
  bundle: {
    shortDescription: brand.short_description,
    longDescription: brand.long_description,
  },
};
const icons = ["32x32.png", "128x128.png", "128x128@2x.png", "icon.icns", "icon.ico"];
if (existsSync(join(dir, "icons"))) {
  const missing = icons.filter((f) => !existsSync(join(dir, "icons", f)));
  if (missing.length) throw new Error(`brand ${name}: icons/ lacks ${missing.join(", ")}`);
  overlay.bundle.icon = icons.map((f) => `../brands/${name}/icons/${f}`);
}
const out = join(here, "..", "satchel", "tauri.brand.conf.json");
writeFileSync(out, JSON.stringify(overlay, null, 2) + "\n");
console.log(`wrote ${out} for brand ${brand.name} (${brand.identifier})`);
