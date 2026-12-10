# EdgeDrop

A thin strip on the edge of your screen. Rest the mouse on it and it opens into a panel of
**your** devices. Drop files (or text) on a device and they land on that PC. There is no accept
step and nothing to pick in between.

```
 collapsed            hovered / dragging
                      ⠿ EdgeDrop · Desk        ⋯
     ▌                ┌──────────┬──────────┐
     ▌   ── hover ──▶ │ (L)      │ (O)      │
     ▌                │ Laptop   │ Office PC│
                      │ Sending  │ Ready    │
                      │ 37% ▬▬── │          │
                      ├──────────┼──────────┤
                      │ (S)      │    +     │
                      │ Surface  │ Pair a   │
                      │ Offline  │ device   │
                      └──────────┴──────────┘
                      ↓ report.pdf from Office PC — click to show
```

## Setup (once per device)

1. Run `edgedrop.exe`. On first start it offers to **install itself for your account**:
   it goes to `%LOCALAPPDATA%\Programs\EdgeDrop`, gets a Start menu entry and an *Apps & features*
   entry (so it can be uninstalled normally), and starts with Windows. No admin rights are needed.
   Say *No* (or start it with `--portable`) to just run it from where it is.
2. Windows Firewall will ask about network access. Allow it on **Private networks**.
   If your Wi-Fi is set to *Public*, either switch it to Private
   (Settings → Network → Wi-Fi → your network → Private) or tick Public as well.
3. On both PCs: open the panel and click **+ Pair a device**. Each PC shows a 6-digit code.
   If the codes match, click **Yes** on both. That is the only confirmation step there is.
   Pair a third PC with any one of yours and the others learn about it automatically.

You only copy the exe by hand once. After that, every PC keeps itself up to date
(see [Updates](#updates)).

## Using it

| Do this | What happens |
|---|---|
| Rest the mouse on the strip | The panel opens (after a short pause, so passing the edge doesn't open it; adjustable) |
| Drag files/folders onto a device | Sent right away. The tile shows progress, speed and time left |
| Drag selected **text** onto a device | It lands in that PC's **clipboard** (links get an *open* notification) |
| **Click** a device | Pick files to send |
| **Right-click** a device | *Send clipboard* (files, text or a screenshot), *Try again*, *Cancel*, rename, unpair |
| Click a device whose send failed | Tries again |
| Click an offline device | Looks for it again on the network |
| Drag the panel's **top bar** | Moves the strip to any left/right edge of any monitor, at any height |
| ⋯ button (or right-click anywhere) | Pairing, *Recently received*, settings, updates |
| Click the footer | Shows the last received item, or the receive folder (or installs a waiting update) |
| Explorer → right-click → **Send to** → *EdgeDrop - Laptop* | Sends from Explorer (turn on in Settings; on Windows 11 it's under *Show more options*) |

The collapsed strip shows what's happening: a blue fill for transfer progress, a green flash
when something finishes, red on failure, purple while pairing. It hides itself while a
full-screen app (game, video) is in front.

**Settings** (⋯ → Settings): device name, receive folder, a subfolder per sending device,
strip edge/monitor/visibility (visible, faint, invisible until hovered), how quickly it opens,
theme (follows Windows, dark, light; uses your accent colour), notification-area icon,
notifications when something arrives, *Send to* entries, start with Windows.

**Notification-area icon** (on by default): click it to open the panel from anywhere, right-click
for the menu. When something arrives you get a notification; click it to see the file.

Files that already exist are never overwritten (`photo (1).jpg`). Unfinished files are
deleted if a transfer breaks. Each file can be at most **20 GB** (`max_file_gb` in the config),
and the receiver also refuses a transfer if its disk doesn't have room for it.

### Command line

| Command | |
|---|---|
| `edgedrop --send <device> <files or folders>...` | Send (uses the running EdgeDrop, so progress shows on the strip) |
| `edgedrop --ping <device>` | Test the connection to a device |
| `edgedrop --version` | Print the version |
| `edgedrop --check-update` | Show what the update source offers (downloads nothing) |
| `edgedrop --uninstall` | Remove EdgeDrop (also in *Apps & features*) |
| `edgedrop --portable` | Run without the install offer |

`<device>` is the tile name, the device's own name, or the start of its key (8+ hex digits).
Starting EdgeDrop again while it runs simply opens its panel.

## Updates

EdgeDrop updates itself in place. It downloads the new exe, checks it, swaps it in and
restarts in about a second. It only does this when no transfer is running and the panel is
closed, and it tells you afterwards. There are three ways a new version reaches a PC
(from 0.2.0 on: a PC still running 0.1 needs the new exe once by hand):

1. **From your other PCs, automatically.** Paired devices tell each other their version. When
   one PC runs a newer EdgeDrop, the others fetch it **directly from that PC** over the same
   encrypted connection as file transfers. So you update one PC (even by copying the exe there)
   and the rest follow. If the copy carries a valid release signature (see below) it installs
   by itself. Otherwise you get a notification and it installs after one click.
   *Turn off:* ⋯ → Updates & about → *Get new versions from my other devices*.
2. **From an update feed.** Once a day EdgeDrop reads `latest.json` from its update source and
   installs a newer version. The source can be:
   - a **folder**: a OneDrive/Dropbox/Google Drive folder or a NAS share (`\\nas\apps\edgedrop`).
     Publish into it with `.\build.ps1 publish <folder>` and every PC that syncs it updates itself.
   - an **https URL** of a `latest.json`, with `edgedrop.exe` next to it (or a `url` field).
   - by default, this repository's **GitHub releases** (`…/releases/latest/download/latest.json`).

   Set it under ⋯ → Updates & about → *Update source…*. *Check for updates now* checks
   right away. *Update automatically* off means it only downloads, then waits for your click.
3. **By hand.** ⋯ → Updates & about → *Update from a file…*, then pick a newer (or older)
   `edgedrop.exe`.

Nothing is installed unless its SHA-256 matches, it is a Windows program and it reports the
expected version when run with `--version`. If the swap fails, the old exe is put back.

> **Building from a private fork?** GitHub only serves release files of *public* repositories
> to anonymous downloads. Use a folder feed or P2P updates, or set the default source at build
> time with the `EDGEDROP_UPDATE_SOURCE` environment variable (a repository *variable* of the
> same name in CI).

### Publishing a release

```powershell
# 1. Bump "version" in Cargo.toml (and add a CHANGELOG entry).
# 2a. Folder feed: build and publish in one go.
.\build.ps1 publish "$env:OneDrive\EdgeDrop"
# 2b. GitHub: push a tag. The workflow tests, builds and creates the release with
#     edgedrop.exe + latest.json (+ the signature).
git tag v0.2.1; git push origin v0.2.1
```

### Release signing (recommended)

Signing lets EdgeDrop trust an update no matter where it came from (feed, another PC):

```powershell
edgedrop.exe --gen-release-key
```

- Save the **public** key as `release-key.pub` in the repo root and commit it. It is built into
  every exe from then on.
- Keep the **private** key secret. Set it as the `EDGEDROP_SIGNING_KEY` environment variable
  when you run `build.ps1 publish`, and/or as an Actions *secret* with the same name.

Builds that contain a public key refuse feed updates that aren't signed with the matching
private key, and install P2P updates by themselves only when they are signed.
Lose the private key and you'll have to hand out one new build with a new public key.

## Privacy and security

- **Invisible to everyone else.** EdgeDrop uses its own protocol on port 47819. It has no HTTP
  server, no multicast and no mDNS, so LocalSend and similar apps never see it. On the local
  network it sends nothing unless you hover the strip, drop a file, or are pairing (plus a short
  version exchange inside those encrypted connections).
- **Update checks** are the only internet traffic: at most once a day, an HTTPS request for
  `latest.json` from the update source (nothing about you or your devices is sent).
  Turning off *Update automatically* stops them.
- **Only your devices get an answer.** Every connection is a
  [Noise](https://noiseprotocol.org) `IK` handshake (X25519, ChaCha20-Poly1305, BLAKE2s).
  The caller must already know this device's public key, and must prove it holds the private
  key of a paired device. Anything else (a port scan, LocalSend, a stranger running EdgeDrop)
  gets the connection closed without a single byte back.
- **Finding a device after its IP changes** uses a UDP broadcast tagged with a key that only
  the two paired devices can compute. Nobody else can tell what it is or who it's for, and
  nobody else replies.
- **Pairing** only works while you have pairing mode on (2 minutes). It is a Noise `XX`
  handshake with a 6-digit comparison code, so a man-in-the-middle would show two different
  codes.
- **Multiple devices:** pair a new device with any one of yours and the others learn about it
  (and about unpairing) the next time they talk. Up to eight tiles are shown.
- **Updates** are checked by SHA-256 and, with a release key, by an Ed25519 signature over
  the version and the hash. A paired device can offer you an unsigned build, but it only
  installs after you click.
- The private key is stored with Windows DPAPI, so it can only be decrypted by your Windows
  account on that PC.

Each user's devices form their own private group. Anyone can use EdgeDrop, but no one can see
or reach anyone else's devices.

## Cost of keeping it running

Measured on the release build: **0 ms of CPU over 30 idle seconds, ~2 MB private memory**,
7 threads, a 1.2 MB executable. When idle the app runs no timers and does no polling: two
threads sit blocked waiting for network traffic, one waits to check for updates (every few
hours, at most once a day), and the window waits for the mouse. The process runs in Windows
*efficiency mode* (EcoQoS). Transfer threads opt out of it so they run at full speed.

## Building

Needs Rust (GNU toolchain) and WinLibs MinGW. Visual Studio is not required.

```powershell
winget install Rustlang.Rustup
rustup default stable-x86_64-pc-windows-gnu
winget install BrechtSanders.WinLibs.POSIX.UCRT
.\build.ps1                    # -> target\release\edgedrop.exe
.\build.ps1 test               # unit + end-to-end protocol tests
.\build.ps1 publish <folder>   # release build + latest.json (+ signature) into <folder>
```

With MinGW's `windres` on PATH the exe gets its icon and version info; the icon is drawn in
code (`src/art.rs`). `cargo test -- --ignored render_previews` renders the panel in
several states to PNGs in `%TEMP%\edgedrop-preview` for checking UI changes.

Settings live in `%APPDATA%\EdgeDrop\config.json`, the log in `edgedrop.log` next to it
(⋯ → Updates & about → *Open log*). `EDGEDROP_HOME` points EdgeDrop at another data folder,
which lets a second instance run for testing.

## License

MIT, see [LICENSE](LICENSE).

## Known limits / next steps

- Windows, plus an Android app in [`android/`](android/README.md) that speaks the same protocol and pairs
  with your PCs. No macOS, Linux or iOS version yet.
- The exe is not code-signed (release signing above is EdgeDrop's own update check, not
  Authenticode). PCs with **Smart App Control** turned on will block it until it is code-signed
  (free for open-source projects via SignPath, or via Azure Trusted Signing).
- Both devices must use the same port for pairing beacons to meet (the default is fine).
- Sending text needs EdgeDrop 0.2 or newer on the receiving PC.
- Self-updating starts with 0.2.0: PCs still on 0.1 need the new exe copied over once by hand.
