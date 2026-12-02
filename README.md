<p align="center">
  <img src="docs/art/banner.png" width="800" alt="undertow, a native desktop music player for Navidrome, Jellyfin and Subsonic servers: the now-playing screen with the signal path panel, over its own blurred album cover">
</p>

# Undertow

A fast, native desktop music player for your own server. Undertow streams from **Navidrome, Gonic, Airsonic and any other OpenSubsonic/Subsonic server, and from Jellyfin**, and plays your lossless library **gapless** and **bit-perfect**, with **WASAPI exclusive mode on Windows**. It is written in Rust with a GPU-accelerated immediate-mode UI. There is no Electron, no web view and no background runtime: one small executable for Windows, macOS and Linux.

> Status: early release. Everything marked "verified" below is covered by automated tests that run without a sound card. Behaviour on real audio hardware is listed honestly under [What is not verified yet](#what-is-not-verified-yet).

## Features

- **Servers:** OpenSubsonic / Subsonic API (Navidrome, Gonic, Airsonic-Advanced, and others) and Jellyfin, including Jellyfin Quick Connect. The address is probed to tell the two apart. Several servers can be saved and switched.
- **Lossless playback:** FLAC, ALAC, WAV, AIFF, plus MP3, AAC, Vorbis and Opus. Decoding is pure Rust (Symphonia; Opus through a pure-Rust decoder), so there is nothing to install.
- **Gapless:** the next track is opened while the current one plays, and the hand-over happens on the exact sample.
- **Bit-perfect output:** the output device is opened at each file's own sample rate when it supports it. On Windows, exclusive mode (WASAPI) skips the system mixer. The signal-path panel states plainly what is happening: *Exclusive*, *Shared* (the OS mixer is in the path) or *Shared, resampled*. A track counts as bit-perfect only when nothing but the device sits between the file and the DAC (no gain, no resampling, no mixer).
- **ReplayGain:** track or album mode with pre-amp and a level for untagged files. Off by default so samples stay untouched.
- **Library:** albums (newest, frequent, recent, random, A-Z, starred), artists, genres, playlists, favourites, search, cover art, lyrics (synchronised when the server provides them).
- **Queue:** drag to reorder, remove, jump, restore on start.
- **Scrobbling and now playing** to the server (Subsonic scrobble, Jellyfin playback reports).
- **Media keys and OS media controls** (Windows SMTC, macOS Now Playing, Linux MPRIS).
- **Light on memory:** audio is streamed through a bounded buffer and covers are decoded at thumbnail size; see the table below.
- **Private by design:** passwords and tokens live in the operating system's keychain (Windows Credential Manager, macOS Keychain, Secret Service). They are never written to the config file or to logs, and URLs are logged without their query strings.

## Screenshots

<p>
  <img src="docs/screens/library.png" alt="Album grid with cover art" width="49%">
  <img src="docs/screens/now-playing.png" alt="Now playing: large cover, FLAC 24/96 to WASAPI exclusive badge, signal path and synchronised lyrics" width="49%">
</p>
<p>
  <img src="docs/screens/album.png" alt="An album with its tracks" width="49%">
  <img src="docs/screens/queue.png" alt="The play queue" width="49%">
</p>

The screenshots come from the offline UI tests with invented artists and albums and cover art generated in code (no real artwork). The player state in them is a fixed demo moment, not a recording of a real device.

## Install

Download a build for your platform from the Releases page, or build from source:

```
cargo build --release
```

Linux needs the ALSA, D-Bus and windowing development packages:

```
sudo apt-get install libasound2-dev libdbus-1-dev libxkbcommon-dev libwayland-dev libx11-dev libxcursor-dev libxi-dev libxrandr-dev libgl1-mesa-dev libssl-dev pkg-config
```

Rust 1.95 or newer is required.

## First run

1. Start `undertow`. The "Add a server" window opens.
2. Enter your server address (for example `https://music.example.com`) and press **Check**. Undertow reports whether it found OpenSubsonic or Jellyfin.
3. Sign in with a user name and password (or an API key on servers that support one, or Quick Connect on Jellyfin).
4. Open an album and press Play.

Self-signed certificates can be trusted per server with the checkbox in the same window.

## Command line

```
undertow --version
undertow --devices                    list audio output devices (opens nothing)
undertow --device-formats [DEVICE]    Windows: exclusive-mode formats the device accepts
undertow --probe-file FILE [SECONDS]  decode a file into a silent test sink and report it
undertow --probe-server URL USER PASSWORD [SECONDS]
undertow --write-icon icon.png [SIZE]
```

The probe commands never open a sound device or a window, which makes them suitable for CI and for checking a server from a script.

## Memory

Measured with `scripts/measure.ps1` (peak working set of the player process while it decodes a file into the silent sink; the GUI is not included in that number). The headless figures below come from one run on Windows 11 (release build, 120 s of a 180 s sine file, captured samples folded into running totals so the probe itself stays flat); the GUI rows are not measured yet.

| Scenario                                   | Peak working set |
| ------------------------------------------ | ---------------- |
| Headless decode of a 16/44.1 FLAC          | 12.5 MB          |
| Headless decode of a 24/96 FLAC            | 14.7 MB          |
| GUI idle, library of ~1000 albums loaded   | to be measured   |
| GUI playing, now-playing view open         | to be measured   |

## Architecture

| Part | Choice |
| ---- | ------ |
| UI | `egui` / `eframe` (glow), no web view |
| HTTP | blocking `ureq` on a small thread pool, `rustls`; no async runtime |
| Decode | `symphonia`, `opus-decoder` |
| Resampling (only when needed) | `rubato` |
| Output | `cpal` (shared), `wasapi` (Windows exclusive) |
| OS integration | `souvlaki` (media keys), `keyring` (secrets) |

Network access goes through an `Http` trait, so the Subsonic and Jellyfin clients are tested against a recorded mock rather than a live server. The engine runs on its own thread and talks to the UI through channels; the UI never blocks on the network or on audio.

## What is not verified yet

- **WASAPI exclusive mode on a real device.** The code path compiles and the format negotiation can be inspected with `--device-formats`, but it has not been listened to or bit-compared on hardware.
- **macOS and Linux output devices.** Shared-mode output goes through `cpal`; bit-perfect output on those systems depends on the OS mixer settings and is reported as *Shared*.
- **Jellyfin server-side transcoding and Opus streams** are exercised by unit tests only.
- Offline cache for tracks is not implemented.

Checked against public demo servers (`cargo test --test live -- --ignored`): Navidrome 0.65 (MP3 stream) and Jellyfin 12.4 (FLAC stream) sign in, list albums and decode into the silent sink.

## Development

```
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test
```

Tests never open a sound device: the engine is driven into a software sink that captures the samples. Screenshots in `docs/screens` are generated from demo data by the UI test suite (`UNDERTOW_WRITE_SCREENS=1 cargo test screens`). The same suite checks that covers are fetched and drawn.

The Windows executable carries its icon (`assets/undertow.ico`, embedded by `build.rs`). That needs a resource compiler (the Windows SDK's `rc.exe`); without one the build prints a warning and goes on with the default icon.

## License

Licensed under either of MIT ([LICENSE-MIT](LICENSE-MIT)) or Apache-2.0 ([LICENSE-APACHE](LICENSE-APACHE)) at your option.
