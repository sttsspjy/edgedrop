# EdgeDrop for Android

Send files and text between your phone and your EdgeDrop PCs on the same network. It speaks the
same protocol as the Windows app (`src/proto.rs`): only paired devices get an answer, every
connection is Noise-encrypted, and nothing goes through the internet.

## Install

1. Copy `EdgeDrop-0.2.0.apk` to the phone (USB, cloud drive, or EdgeDrop itself once paired) and
   open it. Android asks to allow installing apps from that source; allow it. Needs Android 10+.
2. Open EdgeDrop and allow notifications.
3. On the PC: open the panel and click **+ Pair a device**. On the phone: tap **Pair a device**.
   Check that both screens show the same 6-digit code and say **Yes** on both.
   Your other PCs learn about the phone automatically.

Phone and PC must be on the same Wi-Fi/LAN. If the phone doesn't find the PC (some routers drop
broadcasts), use **⋮ → Pair by IP address…** with the PC's address while the PC is in pairing mode.

## Using it

| Do this | What happens |
|---|---|
| Tap a device | Pick files to send |
| Long-press a device | Photos & videos, a whole folder, the clipboard, typed text, rename, details, unpair |
| **Share → EdgeDrop** in any app | Pick a device; it's sent right away |
| Tap a device whose send failed / that is offline | Tries again / looks for it on the network |
| Send from a PC | Files land in **Downloads/EdgeDrop** (no overwrites: `photo (1).jpg`); text and links go to the phone's clipboard, with a notification |

A quiet **Ready to receive** notification stays while the phone can receive in the background
(its **Stop** button quits). If the phone's battery saver closes EdgeDrop anyway, use
**⋮ → Keep receiving in the background…**. **⋮ → Start when the phone starts** is on by default.

## Building

Needs JDK 17+ and the Android SDK (platform 35, build-tools 35).

```sh
cd android
./gradlew assembleRelease     # app/build/outputs/apk/release/app-release.apk
./gradlew testDebugUnitTest   # protocol, crypto and two-engine tests
```

Release signing uses `keystore.properties` + `edgedrop-release.jks` (both git-ignored). **Back
them up**: Android only installs an update over an existing install if it is signed with the same
key. Without them, release builds fall back to the debug key.

More tests:

- `EDGEDROP_EXE=<path to a debug edgedrop.exe> ./gradlew testDebugUnitTest --tests '*InteropTest*'`
  pairs with, sends to and receives from the real Windows app (build it with `.\build.ps1 debug`;
  it runs on port 47821 with its own data folder, and it puts test text on the PC clipboard).
- `ADB=<path to adb> ./gradlew testDebugUnitTest --tests '*DeviceTest*'` drives the installed APK
  on an emulator or phone over adb (pairing dialog, receiving into Downloads, share sheet).
  It clears the app's data first.

## Layout

- `core/`: plain JVM code, a port of `proto.rs`, `net.rs`, `pair.rs`, `send.rs` and `recv.rs`
  (Noise IK/XX with X25519, ChaCha20-Poly1305 and BLAKE2s via BouncyCastle; the platform's
  ChaCha20-Poly1305 is used when available).
- `EdgeService`: foreground service that keeps the listening sockets open.
- `MediaStoreSink`: writes received files to Downloads/EdgeDrop without storage permissions.
- `Store`: settings in the app's private storage; the private key is wrapped with an Android
  Keystore key, so a copied config is useless on another phone.

The app reports protocol version 0.2.0 in its hello. PCs never offer it Windows updates, and it has
no self-update of its own: install a newer APK over the old one.
