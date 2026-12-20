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
| `coins` | optional: the shipped coins this face shows, by coin id (see [`coins/`](../coins/README.md)); omitted = all of them |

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

## Choosing coins

`"coins": ["btc", "ltc"]` makes a face show only those shipped coins: the
others disappear from coin setup, the wallet cards, the pair list and the
noticeboard (offers in a hidden coin are not listed). It is a display choice.
The engine inside every face is the same and knows every shipped coin, and a
coin's definition cannot be changed by a brand. Coins a user adds as their own
packs are always shown.

The user can show all shipped coins anyway with the expert option "Show all
coins" in Settings (Coins tab); the option appears only in a face that hides
coins and is off by default. A brand's list is therefore a default, not a lock.

## Two faces on one machine

Two brands install and run side by side as long as their `identifier` and
their three `ports` differ; the brand tests refuse a brand that collides with
another one in this folder. Each face then has its own data folder, its own
seed and wallets, and its own engine process. On Windows each installer adds
its folder to `PATH`, so a bare `pact-cli` in a terminal is whichever face was
installed first; call the other by its full path.

Two faces swap with each other like two copies of the same face: the swap
engine (`pactd`) is built without any brand, and a test keeps it that way.

## Releasing a brand

`.github/workflows/release.yml` builds one brand per run.

- A face that publishes releases does so from its own repository, the one its
  `update_repo` names: set the repository variable `SATCHEL_BRAND` to the
  brand's folder name and push version tags as usual. The draft release and
  the installer file names carry the brand's name.
- To try a brand's installers without publishing, run the workflow by hand on
  a branch and give it the brand; the installers are attached to the run.

## Coins Satchel shows

The Satchel brand lists `btcx`, `btc` and `ltc`. Dogecoin and Pepecoin ship in
every build's engine but are not shown in Satchel by default; a face that wants them
names them in its own `coins` list (or leaves the list out to show every
shipped coin).

## The sample brand

`brands/demo` ("Demo Swap") is not a product. It exists so the brand switch
is built and tested on every change: CI builds the UI and the app's tests with
it, and it exercises the coin selection (it leaves out `btcx`).
