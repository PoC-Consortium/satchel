# Adding Coins and Brands

Satchel is built as **one swap network with many faces**. Two things are meant
to be extended without touching the swap engine:

- **Coins** are *packs*: a folder with a definition file and an icon.
- **Brands** are *profiles*: a folder with a name, a logo, colours, a default
  coin selection and, if wanted, its own wording. A brand is how you ship your
  own client on the same network.

This page is the practical guide to both. The reference material lives next to
the code: [`coins/README.md`](https://github.com/PoC-Consortium/satchel/blob/master/coins/README.md)
and [`brands/README.md`](https://github.com/PoC-Consortium/satchel/blob/master/brands/README.md).

| You want to… | Do this | Needs a build? |
|---|---|---|
| Try a coin on your own machine | Drop a pack into your `coins` folder | No |
| Ship a coin to all users | Add the pack to the repository's shipped list (and to the `coins` list of each brand that should show it by default) | Yes |
| Ship your own client | Add a brand folder and build with it | Yes |

---

## Part 1 — Adding a coin

### Which coins fit

A coin can be added as a pack alone when its chain is Bitcoin-compatible in the
ways the engine relies on:

| Requirement | Why |
|---|---|
| `OP_CHECKLOCKTIMEVERIFY` (BIP65) is active | Refunds are time-locked with it |
| Bitcoin-style transactions and scripts | The engine builds and signs them |
| A public Electrum-protocol server exists (or the node has a current Bitcoin Core RPC) | The engine reads the chain through one of the two |
| Header layout is `bitcoin`, `pocx` or `auxpow` | The engine verifies headers itself |

SegWit and Taproot are optional. What the chain supports decides which swap
protocol its pairs can use:

| Chain supports | Swaps available | Wallet type (Electrum) |
|---|---|---|
| Taproot | v1 (HTLC) and v2 (adaptor signatures) | BIP-86 |
| SegWit v0 only | v1, as P2WSH | BIP-84 |
| Neither | v1, wrapped in P2SH | BIP-44 (P2PKH) |

A v2 swap needs Taproot on **both** chains of the pair.

Coins that work differently (account-based chains, smart-contract chains, a new
header layout) need engine support first; a pack cannot add that.

### Step 1 — Write the pack

Create `coins/<coin_id>/` with two files. The folder name is the coin id:
lowercase letters and digits.

```
coins/mycoin/
  coin.toml
  icon.svg        (svg, png, jpg or webp)
```

Copy the closest shipped pack as a starting point:

- `coins/ltc` for a chain with SegWit and Taproot and a current node RPC,
- `coins/doge` or `coins/pep` for an older chain without SegWit.

```toml
pack_version = 1
coin_id = "mycoin"              # must equal the folder name
display_name = "My Coin"
symbol = "MYC"
decimals = 8
bip32_coin_type = 1234          # the coin's SLIP-44 number
target_spacing_secs = 60        # block time
icon = "icon.svg"
capabilities = { cltv = true, segwit_v0 = false, taproot = false }

[mainnet]                       # also [testnet] and [regtest]; at least one
min_feerate_sat_vb = 1000       # lowest fee rate the engine will pay
dust_floor_sat = 1000000        # optional: flat dust limit in base units
locktime_skew_secs = 7200       # optional: chain without BIP113, see below
default_confirmations = 20      # optional: default depth for swaps
consensus  = { genesis_hash = "…", header_format = "auxpow", magic = "c0a0f0e0", default_p2p_port = 33874, p2pkh_prefix = 56, p2sh_prefix = 22, wif_prefix = 158 }
connection = { electrum = ["ssl://electrum.example.org:50002"] }
```

Where the values come from, for a Bitcoin Core fork:

| Field | Source in the coin's code |
|---|---|
| `genesis_hash`, `magic`, `default_p2p_port`, address prefixes, `bech32_hrp` | `src/chainparams.cpp`, per network |
| `capabilities` | The deployments in `chainparams.cpp`: is SegWit active, is Taproot active |
| `min_feerate_sat_vb`, `dust_floor_sat` | `src/policy/policy.h`, `src/validation.h` |
| `bip32_coin_type` | The SLIP-44 registry |
| `header_format` | `auxpow` for merge-mined chains, otherwise `bitcoin` |

> **Warning** — `capabilities`, `genesis_hash`, `decimals` and
> `locktime_skew_secs` are safety-critical. They are claims about the chain's
> consensus rules. A wrong value can make swaps on that coin unsafe. Write the
> source and the date of your check into a comment at the top of the pack, as
> the shipped packs do.

Two fields deserve a closer look:

- **`locktime_skew_secs`**: on a chain without BIP113, a block's own timestamp
  gates lock-times, and it may run up to two hours ahead of real time. Set
  `7200` for such a chain. The value only widens safety margins, so when in
  doubt, set it.
- **`connection`**: these are the defaults the coin-setup form is pre-filled
  with. Leave out every `rpc_*` field if the coin's node cannot be used
  directly (old Bitcoin Core forks); the app then offers Electrum only.

### Step 2 — Check the servers

The repository carries a probe that connects exactly as the app does and
verifies TLS, protocol version, the genesis hash and the newest headers:

```
cd pact
export PACT_COINS_DIR=/path/to/folder-holding-mycoin    # PowerShell: $env:PACT_COINS_DIR = "..."
cargo run -p libswap --example electrum_probe -- mycoin ssl://electrum.example.org:50002
```

`PACT_COINS_DIR` names the folder that *contains* your pack folder; the probe
needs it for a coin that is not shipped yet, and you list the servers to test
on the command line. Once the pack is shipped (step 3b), the variable is not
needed and `electrum_probe -- mycoin --all` tests every mainnet server the
pack lists.

Ship at least two servers from two different operators where they exist.

### Step 3a — Use it yourself (no build)

Drop the pack folder into the `coins` folder next to the app's `satchel.json`
and restart:

| System | Folder (mainnet) |
|---|---|
| Windows | `%LOCALAPPDATA%\org.pocx.satchel\coins\` |
| macOS | `~/Library/Application Support/org.pocx.satchel/coins/` |
| Linux | `~/.local/share/org.pocx.satchel/coins/` |

On testnet and regtest the app keeps a separate `satchel.json` in a `testnet`
or `regtest` subfolder; the `coins` folder goes next to that one.

(A branded client uses its own identifier in place of `org.pocx.satchel`. A
hand-run engine takes `pactd --coins-dir <folder>`.)

The coin appears labelled **Unofficial**:

- Nobody but you has vouched for its definition.
- You can only trade it with someone who added the *same* pack. The clients
  compare a fingerprint of the definition and refuse each other on a mismatch.
- It can never replace a shipped coin, and a pack that fails to parse is
  skipped without affecting the others.

### Step 3b — Ship it to everyone (build)

1. Put the pack under `coins/<coin_id>/` in the repository.
2. Add the id to `shipped` in `coins/index.toml`. The order there is the
   display order. This puts the coin into the engine of every build.
3. Decide which clients show it by default. A brand without a `coins` list
   shows every shipped coin automatically. A brand with a list shows the new
   coin by default only if its id is added there: Satchel's list
   (`brands/satchel/brand.json`) is `btcx`, `btc`, `ltc`, so a newly shipped
   coin appears in Satchel by default only once it is added to that list too.
   Otherwise it sits behind the expert switch **Show all coins**
   (**Settings → Coins**), next to Dogecoin and Pepecoin.
4. Run the checks:

   ```
   cargo test --manifest-path coin-packs/Cargo.toml
   cargo test --manifest-path pact/Cargo.toml -p pact-coins
   cargo test --manifest-path satchel/Cargo.toml
   ```

   One test (`shipped_fingerprints_are_pinned` in
   `pact/coins/src/registry.rs`) pins the mainnet fingerprint of every shipped
   coin. Add the new coin's fingerprint there (`pact-cli listcoins` against a
   mainnet engine prints it).
5. Prove it on regtest. `pact/harness/tests/dogefam.py` is the model: per coin it
   runs a real swap with the coin as the maker's leg, one with it as the
   taker's leg, a refund, and a swap whose funding confirms under a changed
   txid, against the coin's own node and an ElectrumX server. Add your coin's node to the harness and run the same scenarios.
6. Do one small real swap on mainnet before announcing the coin.

### The fingerprint rule

Every coin has a fingerprint: a short digest of coin id, network, genesis
hash, decimals, the three capabilities and `locktime_skew_secs`. Offers and
swap handshakes carry it.

- Change one of **those** fields in a shipped pack and every client on the old
  pack is cut off from that coin. Treat it like a network upgrade.
- Fees, dust, confirmations, address prefixes, names, icons and servers are
  local policy. They can change in any release.

### Checklist for a new coin

- [ ] Consensus values taken from the coin's source, with source and date in a comment
- [ ] `capabilities` confirmed against the chain's active deployments
- [ ] `locktime_skew_secs = 7200` if the chain lacks BIP113
- [ ] At least two Electrum servers pass the probe
- [ ] Pack tests pass; fingerprint pinned
- [ ] Coin id added to the `coins` list of every brand that should show it by default (Satchel's included, if it should; otherwise Satchel users reach it through **Show all coins**)
- [ ] Regtest scenarios pass with the coin's real node
- [ ] One small mainnet swap done

---

## Part 2 — Making your own client (a brand)

A brand changes how the client looks, how it words its interface and which
coins it shows by default. It does not create a separate network: your users
and Satchel's users swap with each other, and see the same offers for every
coin both clients show.

The engine ships five coin packs. A brand's `coins` list is the default its
users see: the Satchel app shows BTCX, BTC and LTC by default and hides
Dogecoin and Pepecoin. The list is not a lock. In a client whose brand hides
coins, the user can show every shipped coin with the expert switch
**Show all coins** (see "Coins: a default, not a lock" below).

### What a brand can and cannot change

| Can change | Cannot change |
|---|---|
| Product name and window title | Relays and noticeboard ids |
| Logo and app icons | Wire format and protocol versions |
| Theme colours (dark and light) | Coin definitions |
| App identifier (= data folder) and engine ports | The swap engine: `pactd` is built without any brand |
| Which shipped coins are shown by default | |
| Interface wording, per language | |
| Where the update check looks | |

### Step 1 — Create the brand folder

Fork the repository and copy the sample brand:

```
brands/mybrand/
  brand.json
  logo.svg        sidebar logo
  icons/          optional: 32x32.png, 128x128.png, 128x128@2x.png, icon.icns, icon.ico
  wording/        optional: <language>.json, your own interface texts
```

```json
{
  "name": "My Swap",
  "window_title": "My Swap — trustless swaps",
  "identifier": "org.example.myswap",
  "short_description": "Trustless P2P atomic swaps",
  "long_description": "My Swap — desktop wallet for trustless cross-chain atomic swaps.",
  "ports": { "mainnet": 9757, "testnet": 9758, "regtest": 9759 },
  "update_repo": "example/myswap",
  "user_agent": "My-Swap-Wallet",
  "coins": ["btc", "ltc", "doge", "pep"],
  "theme": {
    "dark":  { "primary": "#4fb3a5", "primary_contrast": "#10201d" },
    "light": { "primary": "#1f7f72", "primary_contrast": "#ffffff" }
  }
}
```

| Field | Notes |
|---|---|
| `name` | Replaces every `{app}` in the interface text, in all 26 languages |
| `identifier` | Must be unique. It names the per-user data folder, so two brands never share a seed or wallets |
| `ports` | The engine's local RPC port per network. Must differ from every other brand a user might install (Satchel uses 9737–9739) |
| `update_repo` | `owner/repo` on GitHub whose releases the in-app update check reads: your fork |
| `coins` | Optional. The shipped coins this client shows by default. Leave it out to show all five. Satchel's own list is `["btcx", "btc", "ltc"]`; name `doge` and `pep` (as above) to show Dogecoin and Pepecoin from the start |
| `icons/` | Optional. Without it the build uses Satchel's icons. If the folder exists, all five files must be there |

#### Coins: a default, not a lock

`coins` is a display choice, and it sets the default your users see. Hidden
coins disappear from coin setup (the first-run dialog and its
**Connect all via Electrum** button included), wallets, the pair list and the
noticeboard. The engine inside every client still knows all shipped coins — a
hand-run `pactd` / `pact-cli` works with all five whatever the brand — and
coins a user adds as their own pack are always shown.

A user can override the list. In a client whose brand hides coins, the
**Coins** tab of the settings ends with an **Expert options** card holding
one switch, **Show all coins** ("{app} hides some coins the swap engine
supports. Switch this on to set up and trade them too. They are less tested
here: start with small amounts."). It is off by default. Switched on, every
shipped coin appears in coin setup, the first-run dialog, wallets, the pair
list and the noticeboard, without a restart; switched off, they are hidden
again, and a hidden coin that was connected stays configured in the engine.
The choice is stored as `all_coins` with the other UI preferences in
`satchel.json`. A brand that shows every shipped coin has no such card.

The Satchel brand lists only `btcx`, `btc` and `ltc`, so Satchel hides
Dogecoin and Pepecoin by default. The sample brand `brands/demo` lists `btc`,
`ltc`, `doge` and `pep`: it shows them and hides BTCX by default.

### Own wording (optional)

A brand may reword any text of the interface, per language, without touching
the shared language files. Add one file per language to a `wording` folder
in your brand:

```
brands/mybrand/wording/en.json
brands/mybrand/wording/de-de.json
```

```json
{
  "nav.corkboard": "Marketplace",
  "coinWizard.title": "Connect your coins to {app}"
}
```

Each file is a flat map from a text key to your text. The rules:

- **File name** — the language code the app uses (`en`, `de-de`, `es-es`,
  `pt-br`, `zh-cn`, …; the list is `LANGUAGES` in
  `satchel/ui/src/i18n/index.tsx`).
- **Key** — the dotted path of a text in `satchel/ui/src/i18n/en.ts`, for
  example `nav.corkboard`.
- **Placeholders** — a text may use the placeholders the standard text has,
  plus `{app}` (your product name), and no others.
- **Everything else stays standard.** Texts you do not list keep the standard
  wording, so a brand carries only what it changes.
- **Lookup order** — your wording in the user's language, the standard text
  in that language, your wording in English, standard English.

The interface build checks every wording file: an unknown language, an
unknown key or a placeholder the standard text does not have stops the build.
A key that is removed upstream therefore fails your build instead of going
stale unnoticed. The sample brand `brands/demo` renames one menu entry in
English and German.

### Step 2 — Build it

```
export SATCHEL_BRAND=mybrand                 # PowerShell: $env:SATCHEL_BRAND = "mybrand"
node brands/tauri-config.mjs mybrand         # writes satchel/tauri.brand.conf.json
cd satchel
cargo tauri build --config tauri.brand.conf.json
```

The interface, the app and `pact-cli` all read the same variable. Without it
everything builds as Satchel. The full build steps, including the engine
binaries the bundle needs, are on [Building from Source](Building-from-Source).

Check your brand before building:

```
cargo test --manifest-path brand/Cargo.toml
```

The tests refuse a brand with a missing or malformed field, one whose
identifier or ports collide with another brand in the folder, and a `coins`
list naming a coin that is not shipped. The wording files are checked by the
interface build itself (see "Own wording"). Another test
(`the_swap_engine_carries_no_brand`) fails if `pactd` or the crates under it
ever come to depend on the brand.

### Step 3 — Release it

The release workflow (`.github/workflows/release.yml`) builds one brand per run
for Windows, macOS and Linux.

- **Publishing:** in your fork, set the repository variable `SATCHEL_BRAND` to
  your brand's folder name, then push a version tag. The draft release and the
  installer file names carry your brand's name.
- **Trying without publishing:** run the workflow by hand on a branch and enter
  the brand. The installers are attached to the run; no release is created.

Installers are unsigned unless you add your own signing certificates.

### Staying in step with the network

Your client is a fork, so it stays compatible as long as it carries the same
engine and the same coin packs.

- Merge from upstream regularly; brand folders do not conflict with upstream
  changes.
- Keep your wording in your brand folder (`wording/<language>.json`), not in
  the shared language files, so upstream merges do not conflict.
- Do not edit shipped packs in your fork. A changed consensus value changes
  the coin's fingerprint and cuts your users off from everyone else on that
  coin.
- A coin only your client should offer belongs upstream as a shipped pack, or
  to your users as an unofficial pack. Both keep the fingerprints aligned.

### Two clients on one machine

Two brands install and run side by side when identifier and ports differ. Each
has its own data folder, seed, wallets and engine process. On Windows each
installer adds its folder to `PATH`; a bare `pact-cli` in a terminal is
whichever was installed first, so call the other by its full path.

### Checklist for a new brand

- [ ] Unique `identifier` and three unused `ports`
- [ ] `coins` list names the shipped coins you want shown by default (or is left out to show all)
- [ ] Own wording, if any, lives in `wording/<language>.json` and the interface build accepts it
- [ ] `update_repo` points at your own repository
- [ ] Logo, and all five icon files if you ship `icons/`
- [ ] `cargo test --manifest-path brand/Cargo.toml` passes
- [ ] Trial run of the release workflow on a branch, installer tried on a clean machine
- [ ] Shipped coin packs untouched
