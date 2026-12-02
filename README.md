# EdgeDrop

A thin gray strip on the edge of your screen. Hover it and it opens into a 2×2 grid of
**your** devices. Drag files onto a device and they land in that device's receive folder.
No accept step, nothing to pick in between.

```
 collapsed            hovered / dragging
                      ┌──────────┬──────────┐
     ▌                │  LAPTOP  │ + Pair a │
     ▌   ── hover ──▶ │  Ready   │  device  │
     ▌                ├──────────┼──────────┤
                      │          │          │
                      └──────────┴──────────┘
                      Saving to Downloads · right-click for options
```

## Setup (once per device)

1. Copy `edgedrop.exe` to each PC (e.g. `C:\Apps\EdgeDrop\`) and run it.
2. Windows Firewall will ask about network access. Allow it on **Private networks**.
   If your Wi-Fi is set to *Public*, either switch it to Private
   (Settings → Network → Wi-Fi → your network → Private) or tick Public as well.
3. On both PCs: hover the strip and click **+ Pair a device** (or right-click → *Pair a new device…*).
   Each PC shows a 6-digit code. If the codes match, click **Yes** on both. That's the only
   confirmation step there is.
4. Right-click the panel to set the **receive folder** and turn on **Start with Windows**.

## Using it

| Action | Result |
|---|---|
| Hover the strip | Panel opens; tiles show *Ready* / *Offline* |
| Drag files/folders onto a tile | Sent immediately; the tile shows progress, then *Sent ✓* |
| Click the footer | Opens the last received item (or the receive folder) |
| Right-click a tile | Rename the tile, unpair, cancel a transfer |
| Right-click anywhere | Pairing, this device's name, receive folder, left/right edge, autostart, quit |

The strip itself shows what's happening while collapsed: a blue fill for transfer progress,
a green flash when something finishes, red on failure, purple while pairing.
It hides itself while a full-screen app (game, video) is in front.

Files that already exist are never overwritten (`photo (1).jpg`). Unfinished files are
deleted if a transfer breaks. Each file can be at most **20 GB** (`max_file_gb` in the config),
and the receiver also refuses a transfer if its disk doesn't have room for it.

There's also a scriptable sender: `edgedrop.exe --send <device name> <file or folder>...`
(useful for an Explorer *Send to* shortcut).

## Privacy and security

- **Invisible to everyone else.** EdgeDrop uses its own protocol on port 47819. It has no HTTP,
  no multicast and no mDNS, so LocalSend and similar apps never see it. It sends nothing on the
  network unless you hover the strip, drop a file, or are pairing.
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
  (and about unpairing) the next time they talk. Up to four tiles are shown.
- The private key is stored with Windows DPAPI, so it can only be decrypted by your Windows
  account on that PC.

Each user's devices form their own private group. Anyone can use EdgeDrop, but no one can see
or reach anyone else's devices.

## Cost of keeping it running

Measured on the release build: **0 ms of CPU over 30 idle seconds, ~2 MB private memory**,
7 threads, an 800 KB executable. When idle the app runs no timers and does no polling: two
threads sit blocked waiting for network traffic and the window waits for the mouse. The
process runs in Windows *efficiency mode* (EcoQoS). Transfer threads opt out of it so they
run at full speed.

## Building

Needs Rust (GNU toolchain) and WinLibs MinGW. Visual Studio is not required.

```powershell
winget install Rustlang.Rustup
rustup default stable-x86_64-pc-windows-gnu
winget install BrechtSanders.WinLibs.POSIX.UCRT
.\build.ps1          # -> target\release\edgedrop.exe
.\build.ps1 test     # unit + end-to-end protocol tests
```

Settings live in `%APPDATA%\EdgeDrop\config.json`, the log in `edgedrop.log` next to it.

## Known limits / next steps

- Windows only. An Android version could reuse the protocol (`proto.rs`) unchanged.
- The exe is unsigned. PCs with **Smart App Control** turned on will block it until it is
  code-signed (free for open-source projects via SignPath, or via Azure Trusted Signing).
- Both devices must use the same port for pairing beacons to meet (the default is fine).
- The strip sits on the primary monitor.
