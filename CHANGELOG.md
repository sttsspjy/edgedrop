# Changelog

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
