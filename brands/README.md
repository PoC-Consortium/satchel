# Brands

One swap network, many faces. A brand is a folder here; the build picks one
with the `SATCHEL_BRAND` environment variable (default: `satchel`).

```
brands/<name>/
  brand.json   identity: name, app identifier, ports, update source, theme
  logo.svg     sidebar logo
  icons/       optional: 32x32.png, 128x128.png, 128x128@2x.png, icon.icns, icon.ico
```

## What a brand may change

| Field | Used for |
|---|---|
| `name` | product name; every `{app}` in the UI copy |
| `window_title` | main window and HTML title |
| `identifier` | app identifier = the per-user data folder; must be unique per brand |
| `short_description`, `long_description` | installer metadata |
| `ports` | the managed engine's RPC port per network; must not collide with another installed brand |
| `update_repo` | `owner/repo` on GitHub whose releases the update check reads |
| `user_agent` | HTTP user agent of the update check |
| `theme.dark` / `theme.light` | `primary` and `primary_contrast` colours |

## What a brand may NOT change

Relays, board ids, wire epochs and coin parameters. Every brand trades on the
same network with the same coin definitions; a brand only chooses how the
client looks and which coins it shows.

## Building a brand

```
# UI + app + pact-cli all read the same variable
export SATCHEL_BRAND=<name>
node brands/tauri-config.mjs <name>          # writes satchel/tauri.brand.conf.json
cd satchel && cargo tauri build --config tauri.brand.conf.json
```

Without `SATCHEL_BRAND` everything builds as Satchel and no overlay is needed.
