# Changelog

## 0.3.0

### Over the internet, and with other people
- **Invite codes**: pair two PCs that aren't on the same network. One PC makes a code like
  `7KQM-X3WD-9PLA-HN2T`, and the other side types it in (read it out on a call or paste it in
  a chat). The code keys the handshake (Noise XXpsk0): without it, nothing is answered. A code
  works once, for 15 minutes.
- **Someone else's device**: an invite can pair a PC of another person. That PC only knows the
  one PC it was paired with. It never sees your other devices, can't change your device list,
  and is never used as an update source.
- **Pairings that end**: after 1 day, 1 week, 30 days, or never. Right-click a tile →
  *Pairing ends* changes it.
- **Reachable over the internet** (⋯ → Pair over the internet). It doesn't use a server or a
  relay:
  - it forwards a router port with UPnP or NAT-PMP, and listens on IPv6 where the PC has a
    public address;
  - devices exchange their addresses whenever they talk;
  - each PC leaves an encrypted note for each paired device on the BitTorrent DHT, under a name
    only those two devices can compute;
  - files go straight from PC to PC.
- `edgedrop --net-check` shows whether this PC can be reached from the internet.

### Hardening
- Local pairing (the 6-digit code) only accepts connections from the local network.
- Each address outside your network gets at most 3 connections at once.
- Files from someone else's device get the "downloaded from the internet" mark, as browser
  downloads do: Windows asks before running them, and Office opens them in Protected View.

### Documentation
- README: how a transfer works step by step, what protects it and what doesn't, a comparison
  with cloud drives and messengers, and everything EdgeDrop does on your PC.

## 0.2.0

### Updates and installing
- **Updates itself.** New versions come from your other PCs (they fetch a newer EdgeDrop
  directly from the paired PC that runs it), from an update feed (a synced folder, an https
  URL or GitHub releases; checked once a day), or from *Update from a file…*. The update is
  installed in place, without a transfer running, and EdgeDrop restarts in a second.
- Optional **release signing** (Ed25519, `--gen-release-key` / `--sign-release`). With a
  `release-key.pub` in the repo, only signed updates install without asking.
- **Installs for the current user** on first start (no admin): Start menu entry, *Apps &
  features* entry with uninstall, start with Windows. `--portable` skips it.
- `build.ps1 publish <folder>` writes an update feed. A GitHub workflow tests every push and
  publishes a release for each `v*` tag.

### The panel
- New look: a header with the device name, round avatars, anti-aliased corners, light and dark
  themes that follow Windows and use the accent colour, an app icon.
- Tiles show transfer **speed and time left**, the number of items, *seen 3 h ago* for
  offline devices, and grow to fit up to **eight devices**.
- **Drag the top bar** to move the strip to either edge of any monitor, at any height.
- Opens after a short rest (configurable), so passing the screen edge doesn't pop it open.
  The strip can be visible, faint, or invisible until hovered. It fades in.
- **Click a device to pick files.** A failed send is retried with one click; clicking an
  offline device looks for it again.
- The ⋯ menu is reorganised into *Recently received*, *Settings* and *Updates & about*.

### Sending and receiving
- **Send text**: drag selected text onto a device and it lands in that PC's clipboard.
- **Send the clipboard** (files, text, or a copied picture as PNG) from a device's menu.
- **Notification-area icon** with notifications when something arrives (click to show it),
  and a status tooltip.
- **Recently received** list (last 15 items), each one shows the file or copies the text again.
- Optional **subfolder per sending device**.
- **Explorer *Send to* entries** for each device.
- Starting EdgeDrop again opens the running one's panel. `--send` hands the files to the
  running EdgeDrop so progress shows on the strip.

### Fixes
- An offline device's failed send was never marked as *Offline* (the check compared the full
  error text).
- The log no longer grows forever (it is rotated at 512 KB).
