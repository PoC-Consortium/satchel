# Installing Satchel

Installing Satchel is a single download. Before you can trade, each coin also
needs a connection to its network — but for that you can use public Electrum
servers, so there is nothing else you *must* install. This chapter covers the
download, and what to prepare if you would rather use your own coin nodes.

## What you need first: a way to reach each coin

Satchel reaches each coin's network in one of two ways, and you choose per coin:

- **Electrum servers** *(the quick way)* — no node at all. Satchel reads
  blockchain data from Electrum servers and keeps the coin's wallet on your own
  recovery phrase. The servers never see your keys. Satchel comes with a list
  of servers for each of its coins, so there is nothing to install.
- **Your own node** — your own personal copy of a coin's network (for example
  Bitcoin Core for Bitcoin, or a `bitcoin-pocx` node for BTCX). The node's
  wallet then funds your trades. This is the most independent option, but the
  node has to be installed, synchronised and running.

Both ways are available for all three of Satchel's coins — **BTCX, BTC and
LTC** — and you can mix them, one coin on your own node and another on
Electrum servers.

If you plan to use your own node for a coin, have it installed and running
before you go on. Its **RPC interface** must be reachable. *RPC* (Remote
Procedure Call) is simply the doorway through which other programs — like
Satchel's engine — talk to your node. You will point Satchel at the node's
address and port later, in the chapter *"Setting Up Your Coins"*.

> **Note** — Don't worry about the exact RPC settings yet. The chapter *"Setting
> Up Your Coins"* covers the connection form field by field, including how
> Satchel reads your node's login automatically from its *cookie file* so you
> usually don't have to type a password.

> **Tip** — You need at least **two** live coins before Satchel will let you
> trade, because a swap involves two chains. The fastest start is to connect
> every coin through Electrum with one button — see *"Setting Up Your Coins"*.

## Getting the app

Satchel is distributed as a ready-to-run *bundle* — a single download containing
everything the app needs.

1. Go to the project's **releases** page.
2. Download the bundle for your operating system:
   - **Windows** — the Windows installer,
     `Satchel-<version>-Windows-x64-Setup.exe`. Run it, and it installs Satchel
     for you. (An `.msi` package, `Satchel-<version>-Windows-x64.msi`, is
     published as well for those who prefer that format.)
   - **Linux** — pick the format your distribution likes: the AppImage
     (`Satchel-<version>-Linux-x64.AppImage`, a single self-contained file you
     can run directly), or the `.deb` / `.rpm` package
     (`Satchel-<version>-Linux-x64.deb` / `.rpm`).
   - **macOS** — the disk image for your Mac:
     `Satchel-<version>-macOS-AppleSilicon.dmg` for Apple-silicon Macs, or
     `Satchel-<version>-macOS-Intel.dmg` for Intel Macs.
3. Run the installer (or the AppImage, or open the disk image), then launch the
   **Satchel** application.

That's the whole installation. There is nothing to register and no account to
create.

On **Windows**, the Setup installer also tucks the engine's command-line tools —
`pact-cli` and `pactd` — onto your **user PATH**, so you can run them from any
terminal. You won't need them for ordinary trading, but if you do want them,
**open a new terminal** afterwards: an already-open window won't see the change
until it's reopened.

> **Note** — On **Windows**, installing or uninstalling a version first stops
> any `pactd`/`pact-cli` still running **from this install's own folder**.
> This matters if you chose **Keep running** on a previous quit (see the
> chapter "Tracking Your Swaps") and the engine was still alive in the
> background when you upgraded: without this, the running engine would hold a
> file lock through the upgrade, or the new Satchel could end up re-adopting
> the *old* engine binary instead of the freshly installed one. If a stop like
> this ever interrupts a live swap mid-step, that's safe — the engine persists
> its state around every broadcast, and the freshly installed `pactd` picks the
> swap back up via chain-watching as soon as it starts. Only daemons running
> from *this* install's folder are ever touched; a developer build or a
> playground instance running elsewhere on the same machine is untouched.

> **Note** — **Upgrading from 1.0.x** needs no preparation. Version 1.1.0
> speaks the same protocol as 1.0.1 and keeps its data in the same folder, so
> your merchants, settings and swaps carry straight over, and you can keep
> trading BTCX, BTC and LTC with people who haven't upgraded yet.

### What's inside the bundle

The bundle contains two things working together:

- **Satchel** — the app you interact with.
- **The bundled engine** — Satchel ships *Pact*, the swap engine, alongside
  itself and starts it for you automatically. You don't install or run it
  separately; Satchel launches it, supervises it, and shuts it down when you're
  done.

So a single download gives you both the face and the engine. Your own coin
nodes are optional.

> **Note** — On **Windows**, Satchel keeps its merchants, your recovery seed, and
> your settings in **`%LOCALAPPDATA%\org.pocx.satchel`** (your machine-local
> app-data folder), not the roaming `%APPDATA%`. This is deliberate: a spending
> seed should stay tied to this one machine and never roam to others. You don't
> have to do anything with this — it's just where Satchel stores things. The
> chapter *"Settings"* lists the folder for the other operating systems.

> **Note** — Satchel runs **one copy at a time**. If it is already running and
> you start it again, the existing window simply comes to the front; no second
> copy starts.

## macOS: the Gatekeeper prompt

The macOS builds are **not yet signed or notarised**, so macOS will
decline to open Satchel the first time and say it cannot verify the developer.
To allow it, open **System Settings → Privacy & Security**, find the message
about Satchel near the bottom, and choose **Open Anyway**. As on Windows, do
this only for a copy from the official releases page.

## Windows: the SmartScreen prompt

Satchel's builds are **not yet code-signed** — signing is a paperwork step the
project is still completing. Because of this, Windows **SmartScreen** may show a
blue warning the first time you run the app, saying something like *"Windows
protected your PC"*.

This is expected for unsigned software and does not mean anything is wrong. To
run it:

1. Click **More info** in the SmartScreen dialog.
2. Click **Run anyway**.

Satchel will then start normally.

> **Warning** — Only do this for a bundle you downloaded from the **official**
> releases page. Treat any copy of "Satchel" from somewhere else with suspicion —
> a tampered build could put your funds at risk. When in doubt, download fresh
> from the official source.

## First-time prerequisites

On a current, up-to-date copy of **Windows**, you generally need nothing extra:
Satchel uses a component called **WebView2** to draw its window, and WebView2
already ships with modern Windows. If for some reason it is missing, Windows will
offer to install it.

On **Linux** and **macOS**, the bundle is self-contained; follow any notes on
the releases page for your system.

Beyond that, there is nothing else to install — unless you chose to use your
own node for a coin, in which case that node must be up and reachable.

## For developers: building from source

If you'd rather build Satchel yourself from the source code, that path is for
developers and is documented elsewhere:

- The project **`README`** covers the prerequisites (Rust, Node, the Tauri CLI)
  and the build commands.
- The companion *Pact Developer & Integrator Handbook* covers the engine in
  depth.

> **Note** — One quirk of running a development (unpackaged) build: **Windows
> often suppresses its desktop notifications**, because it only reliably shows
> toasts for installed apps. The installed Satchel notifies normally; the test
> button under **Settings → Notifications** says as much if a test toast
> doesn't appear.

Most people don't need this — the prebuilt bundle above is all it takes to start
trading. With Satchel installed, the next chapter walks you through your very
first launch.
