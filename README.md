<div align="center">

<img src="assets/brand/nikgob-mark.svg" width="84" alt="music.nikgob" />

# music.nikgob

**Native local-first music player in Rust for Desktop & Android — automatic library curation, streaming bridge, on-device karaoke alignment, taste learning, decentralized multi-device Mesh, and MCP.**

Made by **[NikGob](https://github.com/NikGob)**

[![Русский](https://img.shields.io/badge/README-Русский-2b6cb0?style=for-the-badge)](README.ru.md)
[![Version](https://img.shields.io/badge/version-0.2.6-d97706?style=for-the-badge)](https://github.com/NikGob/music.nikgob/releases)
[![License](https://img.shields.io/badge/license-PolyForm%20Strict%201.0.0-4b5563?style=for-the-badge)](LICENSE.md)

<br />

<img src="assets/preview/hero.gif" width="100%" alt="music.nikgob — Home, dynamic Material 3 Expressive palette, and Now Playing" />

</div>

---

> [!WARNING]
> **Early Public Release (`v0.2.6`) — Real-World Testing Welcome**
>
> `music.nikgob` is a daily-driver personal player developed in the open. Expect rough edges in newer areas:
> - **Spotify & SoundCloud** work across desktop, Android, and `nikgobd`, but have seen **limited real-world testing** across different account tiers, regional restrictions, rate limits, and multi-device handoffs.
> - **Linux builds** (`x86_64` Wayland/X11, NixOS flake, and headless `nikgobd` on `x86_64` / `aarch64`) compile and run, but have been **tested far less** than Windows (especially PipeWire/PulseAudio hot-plugging, WebKitGTK sign-in dialogs, and keyring edge cases).
> - **Android app** (`arm64-v8a`, Android 8.0–15+) runs the full native Rust UI, audio engine, offline library, and Mesh sync over a thin Kotlin shell (including an offline QR scanner and 16 KB page support), though it has been tested on fewer device models than Windows.
> - **LG webOS TV & Meta Quest clients** (`tv-webos/`, `vr-quest/`) are experimental thin LAN clients.
> - **Localization**: full **Russian and English** UI across desktop and mobile (switched live in Settings), plus Hebrew/RTL text rendering.

---

## Concept

Streaming services rent access to disappearing catalogs; traditional local players make you babysit folders, tags, and files by hand. **`music.nikgob` combines local ownership with streaming convenience in a single native binary:**

1. **Permanent Track Identity, Replaceable Sources.** Every song has a stable UUID (linked to MusicBrainz / ISRC / AcoustID). Playlists, likes, play history, and recommendation models point to the track ID — never to a file path or stream URL. A track can hold multiple sources (`Hi-Res FLAC > CD FLAC > Opus > AAC/MP3 > Spotify > YouTube Music > SoundCloud`) and always plays the best available one.
2. **Stream Now, Own on Like.** Search and listen instantly across your local library, **Spotify**, **YouTube Music**, and **SoundCloud** through one audio engine (gapless playback, R128 loudness normalization, 10-band EQ, speed/pitch control, Discord Rich Presence, Last.fm & ListenBrainz scrobbling). Hit **Like** on a streaming track and the player queues it in the Wishlist, searches configured download sources (Torznab/Prowlarr torrents via embedded `librqbit`, Soulseek, Bandcamp, Internet Archive, Subsonic, KHInsider, JioSaavn, Monochrome), verifies lossless authenticity via spectrum analysis (catching fake MP3-to-FLAC transcodes), encodes a working `.opus` (`~160 kbps VBR`), archives the bit-exact `.flac` master (with safe Opus-verified local pruning and optional encrypted/hashed Google Drive / `rclone` backup), writes clean tags + cover art, and **silently replaces the stream in all your playlists and mixes**. Lossy files are never re-encoded (`lossy -> lossy` never happens).
3. **Zero-WebView Native UI (Desktop & Android).** Drawn directly on OpenGL via `egui` + `fastframe` following **Material 3 Expressive**: analytical spring physics, smooth spring scrolling, morphing Material polygon covers (`androidx.graphics.shapes` port), dynamic per-album color schemes (`material-colors`), audio-reactive ambient clouds, optional Sea Glass / Liquid Glass shader styles, and a 4-mode FFT visualizer (`F12`). Closing to the tray drops redraws to **zero** and trims GPU textures while music keeps playing. Built-in SHA-256 verified auto-updater keeps releases current.
4. **On-Device Lyrics, Stats & Taste Engine.** Pulls lyrics and subtitles directly from YouTube / Spotify plus LRCLIB, Genius, and LyricsPlus, checking timing against the actual audio to catch mismatched takes. Optional local ONNX models (MDX-Net vocal separation + wav2vec2 / MMS CTC forced alignment on GPU or CPU) build syllable- and word-level karaoke timing offline. Recommendations combine `bliss` audio features, optional `Discogs-EffNet` embeddings, similarity graphs (YouTube radio, Deezer, Last.fm, ListenBrainz), and your listening history (**My Wave**, **In Rotation**, Daylist, Daily Mixes, Artist/Track Radio) — including deduplicated history import from **Spotify Account / Extended exports** and **Google Takeout (YouTube / YouTube Music)** with strict music-only filtering.
5. **Decentralized Multi-Device Mesh (`Межсеть`), Headless `nikgobd` & Interactive MCP.** Pair PC, Android, and Raspberry Pi / Linux servers (`nikgobd`) over `iroh` (QUIC) + mDNS with QR/link invites (`nkm1`), reverse Join-Me codes (`nkj1`), and a built-in offline Android QR scanner. Sync history, likes, playlists, `.opus` libraries, and `.flac` masters by device profile without cloud accounts, hand off playback Spotify-Connect-style, share smart-link cards & stateless playlists via `music.nikgob.com`, or control everything through the local REST API (`/v1`, SSE, Swagger) and built-in **MCP server** (`nikgob mcp`) with an **in-app interactive approval dialog** (least-privilege Guest by default, per-client revocation in Settings). The entire workspace compiles against a single **`ring`** TLS/crypto stack for lean binaries.

---

## Preview

### Syllable Karaoke & Dynamic Now Playing
Word- and syllable-level karaoke sweep with soft-edge fade, audio-checked timing, wavy progress bar, and Material polygon cover morphing.

<img src="assets/preview/lyrics.gif" width="100%" alt="Synced English karaoke lyrics and dynamic Now Playing" />

### Library, Albums & Queue Shuffle Wave
Managed `Music/Artist/Year - Album/` hierarchy, partial vs. full album views, and queue shuffle where the playing song stays anchored while surrounding tracks ripple into place.

<img src="assets/preview/library-shuffle.gif" width="100%" alt="Library, album view, and queue shuffle animation" />

### Audio-Reactive Visualizer & Interactive Settings Stage
<table>
<tr>
<td width="50%" valign="top">
<strong>4 Visualizer Modes (<code>F12</code>)</strong><br />
Cover, Spectrum, Shapes, and Calm — driven by 64-band FFT and beat detection in the active album's palette.<br /><br />
<img src="assets/preview/visualizer.gif" width="100%" alt="Audio-reactive visualizer modes" />
</td>
<td width="50%" valign="top">
<strong>Interactive Settings Stage</strong><br />
Simple & Detailed presets, <code>Ctrl+Z</code> undo, and a live preview stage showing every visual option on hover before you click.<br /><br />
<img src="assets/preview/settings-stage.gif" width="100%" alt="Live settings preview stage" />
</td>
</tr>
</table>

### Decentralized Multi-Device Mesh & Pairing
Hub-and-spokes Network Map showing live replication speed, remote playback handoff, guest speakers/TVs, and one-click QR / link / Linux installer pairing.

<img src="assets/preview/mesh.gif" width="100%" alt="Multi-device Mesh Network Map and Add Device QR pairing modal" />

### Android & Mobile App
Native Rust UI, audio engine, offline SQLite library, and Mesh sync over a thin Kotlin shell (`arm64-v8a`, Android 8.0–15+) — featuring redesigned Material 3 Expressive Settings, 5-tab navigation, built-in offline Camera2 + ZXing QR scanner, direct Android App Links, Opus-only mobile sync, metered-network/battery guards, and lock-screen controls. The same interface runs on desktop as `nikgob-phone` for development.

<table>
<tr>
<td width="72%" valign="middle">
<img src="assets/preview/mobile-preview.png" width="100%" alt="Android app — Home, Mesh with live Raspberry Pi handoff, and Now Playing" />
</td>
<td width="28%" valign="middle" align="center">
<img src="assets/preview/mobile-showcase.gif" width="100%" alt="Android app animated walkthrough — Home, Now Playing sheet, and synced syllable lyrics" />
</td>
</tr>
</table>

---

## Install & Build

### Open-Source Linux & Raspberry Pi Installer
Install the headless daemon (`nikgobd`, default) or Linux desktop player (`--desktop`) on any `x86_64` / `aarch64` Linux machine or Raspberry Pi with strict fail-closed `SHA256SUMS.txt` verification (`install.sh` is tracked right in this repository):

```sh
# Headless daemon (systemd user service) — optionally pass a Mesh pairing ticket after `--`
sh -c 'd=$(mktemp -d) && trap "rm -rf -- \"$d\"" EXIT && curl -fsSL https://music.nikgob.com/install.sh -o "$d/i.sh" && sh "$d/i.sh" "$@"' sh

# Desktop player
sh -c 'd=$(mktemp -d) && trap "rm -rf -- \"$d\"" EXIT && curl -fsSL https://music.nikgob.com/install.sh -o "$d/i.sh" && sh "$d/i.sh" --desktop'
```

### Prebuilt Binaries
Grab the latest `v0.2.6` release from [**GitHub Releases**](https://github.com/NikGob/music.nikgob/releases):
- **Windows (`x86_64`)**: `music.nikgob-0.2.6.exe` — standalone portable `.exe` (static CRT, zero installer needed; system WebView2 is only used if signing into YouTube Music / SoundCloud).
- **Android (`arm64-v8a`, Android 8.0+)**: `music.nikgob-0.2.6-android-arm64.apk` — sideload it (allow installs from unknown sources).
- **Linux (`x86_64`)**: `music.nikgob-0.2.6-linux-x86_64.tar.gz` and Arch `music.nikgob-0.2.6-1-x86_64.pkg.tar.zst`.
- **NixOS (`x86_64`)**: zero-compile flake install (`nix profile add github:NikGob/music.nikgob`, or NixOS module `inputs.music-nikgob.nixosModules.default` with `programs.music-nikgob.enable = true`; `.#nikgob` builds from source, `.#nikgobd` provides the headless daemon), or the lean release archive `music.nikgob-0.2.6-nixos-x86_64.tar.gz`.
- **Linux headless server (`x86_64` & `aarch64` / Raspberry Pi 4/5)**: `nikgobd-0.2.6-linux-x86_64.tar.gz` and `nikgobd-0.2.6-linux-aarch64.tar.gz` — standalone headless daemon (zero GUI deps) with `systemd` user & system units and Docker/Compose files.
- **LG webOS TV**: `music.nikgob-0.2.6-webos.ipk` — experimental thin LAN client.

### Build from Source

Requires **Rust 1.98+** (2024 edition; pinned in [`rust-toolchain.toml`](rust-toolchain.toml)).

```bash
# Clean release binary (no demo catalog, screenshot runner, or developer UI)
cargo build --release -p nikgob

# Headless daemon (Raspberry Pi / Linux server / background node)
cargo build --release -p nikgobd

# Mobile UI harness on desktop
cargo run --release -p nikgob-mobile --bin nikgob-phone
```

**Release packaging scripts:**
```powershell
# Windows standalone .exe -> releases\music.nikgob-0.2.6.exe
.\scripts\release.ps1

# Windows build with developer & demo tools -> releases\music.nikgob-0.2.6-dev.exe
.\scripts\release.ps1 -Dev
```
```bash
# Linux tarball + Arch package (+ --nixos for lean NixOS package, --dev for developer build)
./scripts/release-linux.sh

# Headless nikgobd for Linux servers (x86_64 glibc 2.35+, aarch64 glibc 2.36+)
./scripts/release-linux-daemon.sh all   # or x86_64 / aarch64
```

### Developer & Demo Profile (`--features dev`)

All demo data, synthetic services, UI sweep tools, and screenshot/GIF automation are gated behind the `dev` Cargo feature and **excluded from release builds**.

To explore or record the UI with a seeded 21-release catalog, 90 days of synthetic listening history, and Cover Art Archive covers without touching your personal library (`%LOCALAPPDATA%\nikgob-demo-profile`):

```bash
cargo run --features dev -p nikgob -- --demo-profile
```

Inside `--demo-profile`, tracks without local audio play as seekable silence; press **`Y`** (or choose *Play from YouTube* in `⋮`) to stream the real audio from YouTube Music on the fly.

---

## Community Integrations

- **[OpenCapsule](https://github.com/yawaflua/OpenCapsule)** — community voice-assistant integration connecting `music.nikgob` to Marusya / VK Capsule smart speakers via the local API.

---

## Workspace Layout

`core` and `runtime` know nothing about `egui`; desktop and mobile frontends talk to the player strictly through `nikgob-view` snapshots and commands.

| Layer | Crates & Packages |
|---|---|
| **Core & Audio** | `crates/core` (models, settings, i18n, shared mesh ticket & log scrubbing), `crates/audio` (Symphonia + `libopus` gapless decode, R128, 10-band EQ, time-stretch/speed, FFT, `cpal` output), `crates/playback` (engine & live capture), `crates/library` (SQLite WAL, FTS, userdata merge, dedup & stats) |
| **Import & Sources** | `crates/import` (AcoustID fingerprint, spectrum fake-FLAC check, Opus encode, `.cue` split, atomic layout, FLAC masters, Google Takeout YouTube Music parser), `crates/metadata` (MusicBrainz, CAA, Deezer, LRCLIB, Genius), `crates/sources`, `crates/torrent` (`librqbit`), `crates/indexer-prowlarr`, `crates/soulseek` (`nikgob-slsk`), `crates/cloud-backup` (Google Drive / `rclone`) |
| **Streaming** | `crates/youtube` (`rustypipe`), `crates/spotify` (Web API + `librespot`), `crates/soloist` (official Spotify headless capture), `crates/soundcloud` (API v2 HLS), `crates/sc-widget` (DRM widget capture), `crates/deezer` |
| **Intelligence** | `crates/recs` (`bliss` vectors, `Discogs-EffNet`, skip/taste model, similarity graph, open-world wave & mixes), `crates/align` (MDX-Net vocal separation, wav2vec2/MMS CTC forced alignment, Whisper) |
| **Runtime, Mesh & API** | `crates/runtime` (state loop, queues, stream failover, TV & MCP pairing), `crates/api` (REST `/v1`, SSE, Swagger, loopback MCP pairing), `crates/mcp` (stdio & HTTP MCP server with auto-pair), `crates/mesh` (Ed25519 ring, mDNS, SPAKE2, `iroh` QUIC sync & remote zones) |
| **Frontends & Web** | `crates/view` (UI-agnostic view model), `crates/motion` (M3E springs), `crates/shapes` (polygon morphing), `crates/md3e` (desktop UI), `crates/mobile` (mobile UI & `nikgob-phone`), `crates/android` (JNI bridge, Camera2 QR & Wi-Fi binding), `crates/app` (`nikgob`), `crates/nikgobd` (headless daemon), `android/` (Kotlin shell), `share-web/` & `share-api/` (smart links, `/pair`, `/install.sh`) |

---

## Help Wanted — What Needs Fixing & Testing

Contributions, bug reports, and real-world testing are very welcome. Highest-impact areas right now:

- **Spotify & SoundCloud Hardening (`crates/spotify`, `crates/soloist`, `crates/soundcloud`, `crates/sc-widget`)**
  - Test Free vs. Premium / Go+ account edge cases, token refresh, and `Retry-After` rate-limit backoff.
  - Spotify multi-device Connect handoffs and forward seeking into unbuffered `librespot` ranges without stalling stream cancellation.
  - SoundCloud OAuth provider popups, long-session HLS stream recovery, and clean Linux fallback where WebView2 Widevine capture is unavailable.
- **Linux Desktop & Raspberry Pi Testing (`crates/app`, `crates/audio`, `crates/nikgobd`, `install.sh`)**
  - Wayland vs. X11 window hiding/tray lifecycle, fractional scaling, Adwaita/CSD titlebars, and WebKitGTK sign-in dialogs across GNOME, KDE, Hyprland, and Sway.
  - PipeWire / PulseAudio sink enumeration, hot-plugging USB DACs, and Secret Service keyring persistence (GNOME Keyring, KWallet, KeePassXC).
  - Real-world pairing, LAN blob sync, and remote playback with `nikgobd` on Raspberry Pi 4/5 (`aarch64`) and headless Linux servers (`x86_64`).
- **Android Field Testing (`android/`, `crates/mobile`, `crates/android`)**
  - Test across more Android vendors and OEM battery policies (audio focus, Bluetooth media buttons, Camera2 QR preview geometry on diverse aspect ratios, background sync limits).
- **UI Responsiveness & Large Libraries (`crates/runtime`, `crates/md3e`, `crates/youtube`)**
  - Profile real-world RAM and background analysis peaks on very large libraries (50,000+ tracks) and spill very long stream buffers to disk.
- **Recommendations & Wave (`crates/recs`, `crates/runtime/src/recs`)**
  - Refine My Wave and Daily Mixes: live niche refill on dry filters, fresher releases in the wave pool, smoother artist rotation, and stronger new-music balance.
- **LG webOS TV Client (`tv-webos/`)**
  - Ground-up TV interface redesign tailored to living-room D-pad ergonomics and 10-foot viewing distances.

---

## Contributing & License

Copyright © 2026 **[NikGob](https://github.com/NikGob)**.  
Licensed under the [**PolyForm Strict License 1.0.0**](LICENSE.md) — free for personal, research, and non-commercial use; redistribution of modified versions and commercial use are not permitted.

**Pull Request Exception for Contributors:**  
Notwithstanding the restriction on making changes or new works in the PolyForm Strict License 1.0.0, **NikGob** grants you permission to fork this repository and modify the source code **solely for personal testing and submitting Pull Requests back to [`NikGob/music.nikgob`](https://github.com/NikGob/music.nikgob)**. By submitting a Pull Request, you agree that the maintainer may include, modify, and distribute your contribution as part of `music.nikgob` under the project's license.
