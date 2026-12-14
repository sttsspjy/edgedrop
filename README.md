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

**Is it safe?** Files go straight from one PC to the other, encrypted, with no account and no
server in between.
- [How it works](#how-it-works) follows a file from one PC to the other.
- [Privacy and security](#privacy-and-security) covers what protects it.
- [Compared with cloud drives and messengers](#compared-with-cloud-drives-and-messengers)
  explains why that matters.
- [Is it safe to run?](#is-it-safe-to-run) lists everything EdgeDrop does on your PC, so you
  can check for yourself that it isn't malware.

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

## Over the internet, and with other people

Devices don't have to be on the same network. Pair them with an **invite code** instead:

1. On one PC: ⋯ → **Pair over the internet** → *Invite one of my devices…*, or for someone
   else's PC one of the *Invite someone else's device* entries (paired with no end date, for
   1 day, 1 week or 30 days). EdgeDrop shows a code like `7KQM-X3WD-9PLA-HN2T` and copies it.
2. Give the code to the other side: read it out on a call or paste it in a chat.
3. On the other PC: ⋯ → **Pair over the internet** → *Enter an invite code…*

From then on its tile shows *Ready* whenever both PCs are on, wherever they are, and dropping
files on it works as on the local network. A code works once, within 15 minutes.

**Your own devices, or someone else's.** An invite says which. Your own devices share their
device list and updates with each other, as with local pairing. Someone else's device only knows
the one PC it was paired with: it never learns about your other devices, can't add or remove
any, and is never used as an update source. Like any paired device, it can send files to that PC
without an accept step. Those files get the "downloaded from the internet" mark that browser
downloads get, so Windows asks before running them.

**Pairings that end.** A pairing with someone else's device can last a day, a week, 30 days or
until one side unpairs. When it ends, the two PCs stop answering each other and the tile says
*Pairing ended*. Right-click any tile → *Pairing ends* to change it. Each PC keeps its own end
date, so change it on both.

**No server, no relay.** An invite turns on ⋯ → Pair over the internet → *Reachable over the
internet* (you can also switch it on there). With it on, EdgeDrop does three things:

- It asks your router to forward a port to it, using UPnP or NAT-PMP. The port is random and
  picked once. When the PC has a public IPv6 address, EdgeDrop listens there too.
- It tells each paired device these addresses whenever they talk. It also leaves a small note
  for each of them on the BitTorrent **DHT**, a distributed table that millions of ordinary
  computers keep and nobody owns.
  - A note is stored under a name only the two devices can compute, and that name changes every
    day.
  - It is encrypted, so only that device can read it.
  - DHT nodes see an unreadable note of a few hundred bytes and nothing else. They never see
    anything you send.
- It connects straight from PC to PC. The encryption is the same as on the local network, and
  so is the rule that only paired keys get an answer.

Because nothing relays your files, **at least one of the two PCs must be reachable**. Either
its router accepts the port forward (UPnP or NAT-PMP switched on; it is on by default on most
home routers), or it has working IPv6. Some providers share one address among many customers
(carrier-grade NAT, common on mobile data), and office or hotel networks are often strict. When
both PCs are on networks like that, they can't reach each other directly. EdgeDrop then says
so; it doesn't send your files through someone else's server. The menu shows how this PC is
doing (*Reachable at …*, or why not), and `edgedrop --net-check` checks the router.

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
| `edgedrop --net-check` | Check whether this PC can be reached over the internet: public IPv6, UPnP/NAT-PMP router, the router's internet address, and a test port forward (removed again right away) |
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

## How it works

What happens to a file, step by step:

1. **Each PC has its own key.** On first start EdgeDrop creates a key pair. The private half
   never leaves the PC. Windows (DPAPI) keeps it encrypted, so only your Windows account on that
   PC can use it. The public half is the PC's ID.
2. **Pairing is the only way in.** Pairing, with the 6-digit code on the local network or with
   an invite code, is how two PCs learn each other's ID and make sure nobody swapped it on the
   way. A PC only talks to the IDs on its own paired list. There is no account, no sign-up and no
   list of users anyone could search.
3. **Finding the other PC.** EdgeDrop first tries the address where that PC was last seen. On
   the local network it can also call out with a broadcast that only that PC recognises. With
   *Reachable over the internet* on, it also tries the addresses that PC gave it last time, then
   looks for the encrypted note that PC left on the DHT (see
   [Over the internet](#over-the-internet-and-with-other-people)).
4. **Proving who is who.** Before anything else, the two PCs run a
   [Noise](https://noiseprotocol.org) handshake. Each proves it holds the private key behind a
   paired ID, and together they make keys for this one connection. If anything doesn't match,
   the connection closes. A stranger gets no reply at all, not even an error.
5. **Sending.** File names and sizes go first, then the contents in pieces of up to 64 KB. Each
   piece is encrypted and sealed (ChaCha20-Poly1305). A piece that was changed, dropped, repeated
   or reordered breaks the connection. It never ends up in your file.
6. **Saving.** The receiving PC writes into a `.edgedrop-part` file and renames it only once it
   is complete. It never overwrites anything (a second `photo.jpg` becomes `photo (1).jpg`),
   never writes outside its receive folder, and never opens or runs what it received.

That is the whole path: your PC, the network, the other PC. No server stores the file, and no
copy is left anywhere else.

## Privacy and security

### What protects you

| If someone… | …this is what happens |
|---|---|
| connects to EdgeDrop's port, on your Wi-Fi or from the internet | The connection closes without a single byte back. They learn that a port is open and nothing else: not whose device it is, not what is on it. |
| records your traffic (public Wi-Fi, your internet provider, a tapped cable) | They get encrypted bytes. No file names, no contents. |
| records it now and steals a device's key later | Still nothing. Each connection's keys are thrown away when it ends (*forward secrecy*). |
| changes data on the way | Every piece is sealed. One changed bit ends the transfer, and the partial file is deleted. |
| pretends to be one of your devices | They would need that device's private key. Its name, address or ID are not enough. |
| sits in the middle while you pair on the local network | The two screens show different 6-digit codes, and you say No. |
| guesses an invite code | 75 random bits, valid for 15 minutes. Wrong guesses get no answer. |
| sends a file named `..\..\Windows\evil.dll`, `C:\x` or `CON` | Names are cleaned: no drive letters, no `..`, no hidden streams, no device names. Everything lands inside the receive folder, under a new name if one is taken. |
| floods the port with connections | At most 3 at a time from one outside address, 24 in total. That can slow down your own connections, but none of theirs gets anything. |
| serves a forged update | It must come over HTTPS and match the SHA-256 published with the release. With a release key built in, it also needs a valid signature (see [Release signing](#release-signing-recommended)). |
| is another person whose PC you paired by invite | Their PC only knows yours: not your other devices, not your device list, and it can't hand you updates. Their files get the "downloaded from the internet" mark, so Windows asks before running them and Office opens them in Protected View. The pairing can end on a date you choose. |

### What leaves your PC, and who can see it

| Who | What they can see |
|---|---|
| Your paired devices | This PC's name, its EdgeDrop version and the addresses where it can be reached. Someone you pair with by invite learns your internet address, as on any direct call or online game. |
| Your network, the Wi-Fi owner, your internet provider | That two addresses exchange encrypted data, when, and how much. |
| DHT nodes (only with *Reachable over the internet* on) | Your internet address, and that it stores or reads under 1 KB of random-looking data under a name that changes every day. Not whom it is for, not what it says. |
| Your router (same setting) | The request to forward one port. |
| GitHub (only with *Update automatically* on) | At most one HTTPS request a day for `latest.json`, with the user agent `EdgeDrop/<version>`. |
| Nobody | File names, file contents, text you send, your list of devices. |

### What it doesn't protect against

- **A PC that is already infected.** Malware on either PC can read files before they are sent
  or after they arrive. Encrypting the transfer can't help with that.
- **Someone using your Windows account.** The key is tied to your Windows account, so whoever
  uses your unlocked account can send and receive as that PC. If you lose a laptop, unpair it
  on any of your other PCs. The others forget it too, the next time they talk.
- **What a paired device sends you.** There is no accept step, by design. EdgeDrop never opens
  or runs received files, and files from someone else's PC are marked like downloads. Still, a
  harmful file is harmful: treat files from other people like email attachments. Text they send
  goes onto your clipboard.
- **A code that leaks.** Whoever uses an invite code first gets the pairing. Read it out, or send
  it over a chat you trust, and check that the new tile has the name you expected. If the other
  person's attempt fails, unpair the device you don't recognise.
- **Unsigned updates.** Unless this repository has a `release-key.pub` (it doesn't yet),
  installed copies trust whatever this repository's GitHub releases publish, over HTTPS and
  checked by SHA-256. So whoever controls the repository controls updates. To take that trust
  away, turn off *Update automatically*, or [sign releases](#release-signing-recommended).
- **Bugs nobody has found yet.** EdgeDrop hasn't had a professional security audit. Its
  cryptography isn't homemade, though. It uses the Noise Protocol Framework, which WireGuard is
  also built on, through the `snow` library, and RustCrypto's implementations.

### Technical summary

- **Keys:** X25519, one key pair per device. The private key is stored DPAPI-encrypted in
  `config.json`.
- **Sessions:** `Noise_IK_25519_ChaChaPoly_BLAKE2s`. The responder only answers static keys on
  its paired list whose pairing hasn't ended. Each frame of up to 64 KB is one AEAD message.
- **Local pairing:** `Noise_XX_25519_ChaChaPoly_BLAKE2s` with a 6-digit code the user compares.
  It only works while pairing mode is on (2 minutes) and only from local addresses.
- **Invite pairing:** `Noise_XXpsk0_25519_ChaChaPoly_BLAKE2s`, with the PSK derived from the code
  (75 random bits plus a check character). Each code is single use and lasts 15 minutes. The
  inviter's terms (own device or another person's, end date) apply on both sides.
- **Finding devices on the LAN:** a UDP broadcast on port 47819 carrying a tag computed from the
  two devices' shared X25519 secret. It is only sent when a device's last known address doesn't
  answer. The only other network traffic is pairing, plus a short version exchange inside the
  encrypted connections.
- **DHT notes:** BEP 44 mutable items. The signing key and the encryption key are derived from
  the pair's shared secret and the date. The note (ChaCha20-Poly1305) holds only the PC's
  addresses.
- **Port forwarding:** UPnP IGD or NAT-PMP, for one random external port (20000–59999) with a
  2-hour lease that is renewed while EdgeDrop runs. Switching the setting off removes it right
  away; otherwise the router drops it 2 hours after the last renewal.
- **Updates:** downloaded with WinHTTP over HTTPS, checked against the SHA-256 in `latest.json`,
  and with an Ed25519 signature over the version and hash when the build has a release key. A new
  exe must report the expected version before it replaces the old one, and the old one is put
  back if the swap fails.
- **Limits:** 3 connections at a time per outside address, 24 in total. Files up to 20 GB by
  default (a setting), and at most 200,000 files per transfer.
- **Invisible to other apps:** no HTTP server, no multicast and no mDNS, so LocalSend and
  similar apps never see EdgeDrop.

Each user's devices form their own private group. Anyone can use EdgeDrop, but no one can see
or reach anyone else's devices, except single PCs of other people that you paired by invite.

## Compared with cloud drives and messengers

Cloud drives (OneDrive, Google Drive, Dropbox…) and messengers (KakaoTalk, WhatsApp, Telegram…)
are convenient, and they work while the other PC is off. The price is that your file goes
through a company's servers, and usually stays there.

| | EdgeDrop | Cloud drive | Messenger |
|---|---|---|---|
| Where the file goes | Straight to the other PC | Uploaded to the provider and stored there | Uploaded to the messenger's servers, kept until it is downloaded or expires |
| Who could read it on the way | Only the two PCs | The provider, which holds the keys (a few services, such as Proton Drive, encrypt end to end) | Signal and WhatsApp: nobody. Telegram and KakaoTalk outside their secret chats: the server can |
| Who knows you sent it | Your network sees encrypted data between two addresses | The provider: who, what, when, file names | The messenger: who sent how much to whom, and when |
| Account | None | Yes | Yes, usually tied to your phone number |
| If someone takes over the account | There is no account to take over | They get all your files, from anywhere | They get your chats and files |
| Copies left behind | Only the received file | Version history, trash, the provider's backups | A server copy until it expires; chat backups, often not end-to-end encrypted |
| Size and quality | The original file, up to 20 GB by default (a setting) | Storage quota | Size limits; photos and videos are often recompressed |
| Links that can be forwarded | None | Share links keep working for whoever has them | — |
| Two PCs at home | Full local network speed | Upload, then download | Upload, then download |
| Works when the other PC is off | No | Yes | Yes |

Even the best end-to-end encrypted messenger has a server in the middle. That server can't read
your file, but it carries it, knows who sent how much to whom and when, and sits behind an
account that a stolen password or a swapped SIM card can open. EdgeDrop has no middle. Apart from
the two PCs themselves, there is nothing to break into, request by court order or leak.

Use something else when the other PC is off (EdgeDrop needs both on), when you send to many
people at once, or when neither network accepts incoming connections (see
[Over the internet](#over-the-internet-and-with-other-people)).

## Is it safe to run?

EdgeDrop is one exe from the internet that starts with Windows and listens on the network, so
it is fair to ask. Below is everything it does on your PC. All of it can be checked in the
source code in this repository: about 9,000 lines of Rust in `src/`, where each file starts
with a comment saying what it is for.

### What it puts on your PC

| Where | What |
|---|---|
| `%APPDATA%\EdgeDrop\` | `config.json`: settings, and each paired device's name, ID and addresses. Your private key is in it too, encrypted by Windows (DPAPI). `history.json`: the last 15 things you received (file paths, or the received text itself). `edgedrop.log` and `edgedrop.old.log`: what happened when, with device names and addresses but never file names or contents. Also `edgedrop.ico`, and `update\` while an update waits to install. |
| Your receive folder (Downloads, unless you pick another) | The files sent to you. |
| `%TEMP%\EdgeDrop\` | Pictures you send from the clipboard. They are deleted on a later start, once they are a day old. |
| `%LOCALAPPDATA%\Programs\EdgeDrop\` | The program, if you chose *Install*. Otherwise it runs from wherever it is. |
| Start menu | `EdgeDrop.lnk` (installed copy). |
| Explorer's *Send to* menu | `EdgeDrop - <device>.lnk`, only if you switch that menu on. |
| Registry: `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` | Value `EdgeDrop`: start with Windows (installed copy, or the setting). |
| Registry: `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\EdgeDrop` | The *Apps & features* entry (installed copy). |

All of this is in your own user account (`HKCU` and your own folders): nothing system-wide,
nothing for other users. *Apps & features* → EdgeDrop → *Uninstall* (or `edgedrop --uninstall`)
removes all of it except the files you received, and asks whether to delete the settings and
pairings too.

### What it runs

- Itself. After an update, the new copy is first started with `--version`, to check that it
  works and is the version it claims to be.
- `cmd.exe`, once, when you uninstall. A running program can't delete its own file, so cmd
  removes the folder a moment after EdgeDrop has quit.
- Nothing else. It never opens or runs files it receives. Clicking a notification shows the file
  in Explorer, and a link someone sent opens in your browser only when you click it.

### What it connects to

- **Your paired devices:** TCP port 47819 on the local network. With *Reachable over the
  internet* on, also the port each device gives over the internet.
- **The local network:** UDP broadcasts on port 47819, only while it looks for a paired device
  whose address changed, or while pairing.
- **github.com,** over HTTPS, at most once a day, to check for updates. This happens only with
  *Update automatically* on, and goes to your own update source instead if you set one.
- **With *Reachable over the internet* on:**
  - your router (UPnP or NAT-PMP), to forward the port;
  - DHT nodes;
  - only while it knows fewer than 8 DHT nodes, the well-known starting points
    `router.bittorrent.com`, `dht.transmissionbt.com`, `dht.libtorrent.org` and
    `relay.pkarr.org`.

Nothing else: no analytics, no crash reports, no ads, no account, no server of its own.

### What it never does

- Ask for administrator rights. It installs no service, driver or scheduled task, and doesn't
  touch firewall rules; Windows asks you the first time.
- Watch the keyboard, the screen or the clipboard. It has no keyboard hooks and no hotkeys, and
  it only reads the clipboard when you choose *Send clipboard*.
- Read files you didn't give it. Only what you drop, paste or pick is sent.
- Look into other programs. The only process it opens is its own previous copy, to wait for it to
  quit during an update.

### Check it yourself

1. **Read the source.** It's all in `src/`. The dependencies are listed in `Cargo.toml`:
   - Microsoft's `windows` crate;
   - `snow` (Noise);
   - RustCrypto's `chacha20poly1305` and `sha2`;
   - `ed25519-dalek`;
   - `serde`, `getrandom` and `mainline` (DHT).
2. **Check where a release came from.** GitHub Actions builds each release from the tagged
   source ([`.github/workflows/build.yml`](.github/workflows/build.yml)); it isn't built on
   someone's PC. The build logs are public under *Actions*. Each release's `latest.json` lists
   the exe's SHA-256. Compare it with `Get-FileHash edgedrop.exe` in PowerShell.
3. **Or build it yourself** (see [Building](#building)) and run your own exe. It still checks
   this repository's releases for updates; turn off *Update automatically* to stay on your own
   build.
4. **Watch it run.**
   - ⋯ → Updates & about → *Open log* shows what it did.
   - Resource Monitor or TCPView shows every connection it has open.
   - `edgedrop --net-check` shows how reachable this PC is from the internet.

### If Windows or your antivirus warns you

- **"Windows protected your PC"** (SmartScreen) appears for programs that aren't signed with a
  paid code-signing certificate and that few people have run yet. It means "unknown publisher",
  not "malware found". Click *More info* → *Run anyway*.
- Some antivirus programs are wary of small unsigned programs that start with Windows, listen on
  the network and replace their own exe to update, because malware does those things too.
  EdgeDrop does them so you never have to think about it, and this page says exactly how. For a
  second opinion, check the exe on [VirusTotal](https://www.virustotal.com) or build it yourself.

## Cost of keeping it running

Measured on the release build: **0 ms of CPU over 30 idle seconds, ~2 MB private memory**,
7 threads, a 1.2 MB executable. When idle the app runs no timers and does no polling: two
threads sit blocked waiting for network traffic, one waits to check for updates (every few
hours, at most once a day), and the window waits for the mouse. The process runs in Windows
*efficiency mode* (EcoQoS). Transfer threads opt out of it so they run at full speed.

With *Reachable over the internet* on, one more thread waits for network changes. Once an hour
EdgeDrop also renews its router port and its DHT notes; a DHT client runs for about a minute
each time, then stops.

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

- Windows only. An Android version could reuse the protocol (`proto.rs`) unchanged.
- The exe is not code-signed (release signing above is EdgeDrop's own update check, not
  Authenticode). PCs with **Smart App Control** turned on will block it until it is code-signed
  (free for open-source projects via SignPath, or via Azure Trusted Signing).
- Both devices must use the same port for pairing beacons to meet (the default is fine).
- Over the internet there is no relay: at least one of the two PCs must accept incoming
  connections (a router port forward or IPv6). Pairing by invite needs EdgeDrop 0.3 on both
  PCs.
- Sending text needs EdgeDrop 0.2 or newer on the receiving PC.
- Self-updating starts with 0.2.0: PCs still on 0.1 need the new exe copied over once by hand.
