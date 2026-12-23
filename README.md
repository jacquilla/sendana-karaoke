<div align="center">

<img src="public/sendana-logo.png" alt="Sendana Karaoke Pro" width="140" />

# Sendana Karaoke Pro

**A lightweight, professional KTV system built with Rust + Tauri v2 (WebView2) — Dark Glass UI, 3-Layer YouTube AdBlock, Custom 16:9 Idle Video, & Real-Time Mobile Remote.**

[![Rust](https://img.shields.io/badge/Rust-1.80%2B-orange?logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![Tauri v2](https://img.shields.io/badge/Tauri-v2-24C8D8?logo=tauri&logoColor=white)](https://v2.tauri.app/)
[![Windows 10/11](https://img.shields.io/badge/Windows-10%20%2F%2011%20(x64)-0078D6?logo=windows&logoColor=white)](https://github.com/jacquilla/sendana-karaoke/releases/latest)
[![Release](https://img.shields.io/github/v/release/jacquilla/sendana-karaoke?color=f21375&label=Download%20Installer)](https://github.com/jacquilla/sendana-karaoke/releases/latest)

[Download Latest Windows Installer](https://github.com/jacquilla/sendana-karaoke/releases/latest) · [Features](#features) · [Architecture](#architecture) · [Build from Source](#build-from-source)

</div>

---

## Why Rust + Tauri v2?

Originally built on Electron + Node.js (`express` + `yt-search`), the entire backend was rewritten in **Rust + Tauri v2 + WebView2** for minimal RAM usage, a tiny binary footprint, and native Windows performance:

| Metric | Legacy (Electron) | Current (Rust + Tauri v2) |
| :--- | :--- | :--- |
| **Main Binary Size** | ~150 MB+ | **~6 MB** |
| **Runtime Engine** | Bundled Chromium + Node.js | **Native WebView2 (Windows)** |
| **Ad Blocker** | 4 static URLs | **3-Layer: uBlock Origin Quick Fixes + AdGuard (`adblock-rust`, 24h auto-update) + Seek-Skipper** |
| **Mobile Remote Server** | Express.js | **Axum + Tokio (Rust async, LAN-only, loopback-locked `/internal/*`)** |
| **YouTube Search** | `yt-search` (Node.js) | **Direct Innertube API (`reqwest` with timeout)** |

---

## Features

- **Dark Glass UI, Custom Themes & 1:1 Volume Control**
  - Modern Dark Glass interface on both the desktop Control Station and Mobile Remote, with built-in theme presets and a 1:1 precision volume slider.
- **Dual-Screen Stage Mode & `TV Screen` Control**
  - **Control Station** runs on the operator screen with an embedded `m.youtube.com` search browser, queue management, playback controls, and volume. **Playback is locked on the controller** — clicking any video or Short adds it directly to the queue.
  - **Player Stage** automatically moves to a secondary display (TV/Projector) in fullscreen using physical monitor coordinates (DPI-aware, always fit-to-screen), hides YouTube pause/endscreen overlays, and includes a **`TV Screen`** button in the Control Station if an HDMI display is connected after launch.
- **App Settings & Custom Idle Video (16:9 Recommended)**
  - Replace the default idle background video (`bg.mp4`, **16:9** recommended) directly from the **Settings** modal without restarting, with one-click reset to default.
  - Venue name, idle welcome text, venue logo, remote page title, credit text, server port, default volume, and NEXT banner timing are all configurable (and can be left blank). The developer watermark (`logo.png`) remains fixed.
- **3-Layer YouTube AdBlock (24h Auto-Update + Manual Trigger)**
  - **Layer 1 (Network-Level Rust):** `adblock` (`brave/adblock-rust`) hooks directly into WebView2 `WebResourceRequested` with real resource context matching, automatically fetching and hot-swapping **uBlock Origin Quick Fixes** and **AdGuard DNS Filter** every 24 hours.
  - **Layer 2 (Cosmetic & Anti-Adblock):** Hides ad banners, promoted cards, anti-adblock dialogs, and YouTube pause/endscreen recommendation overlays.
  - **Layer 3 (Seek-Based Ad Skipper):** Fast 150ms loop that mutes in-stream ads, seeks to end / speeds up `16x`, and auto-clicks skip buttons.
- **Real-Time Mobile Remote (Local Wi-Fi, No App Required)**
  - Guests on the same local Wi-Fi network simply open the local IP shown in the Control Station footer (e.g. `http://192.168.x.x:3000`) in any phone browser to search YouTube, queue/reorder/delete songs, and control playback or volume.
- **Ready for Windows 10 & Windows 11**
  - The NSIS (`x64`) installer automatically installs the **Microsoft Edge WebView2 Runtime** if missing on Windows 10.

---

## Architecture

```mermaid
flowchart LR
    HP["Mobile Remote (public/remote.html)"] <-->|HTTP / JSON :3000| Axum["Rust Axum Server (server.rs)"]
    Axum <-->|Innertube API| YTAPI["YouTube Search (yt_search.rs)"]
    Axum <-->|Tauri Events| Ctrl["Control Station (ui/controller.html + yt-browse)"]
    Ctrl -->|Tauri IPC| Core["Tauri v2 Core (main.rs)"]
    Core <-->|Auto-Update 24h| AdBlock["uBlock + AdGuard Engine (adguard.rs)"]
    Core -->|Full-Screen + Ad-Skipper| Stage["Player Stage (ui/player.html + yt-player)"]
    Stage -->|POST /internal/song-ended| Axum
```

### Project Structure

```text
sendana-karaoke/
├─ src-tauri/
│  ├─ src/
│  │  ├─ main.rs         # Multi-window Tauri v2, WebView2 AdBlock hook, secondary screen & IPC
│  │  ├─ config.rs       # Persistent config (16:9 idle video, branding, port, player settings)
│  │  ├─ adguard.rs      # Auto-updating uBlock Origin + AdGuard engine (adblock-rust)
│  │  ├─ server.rs       # Axum HTTP server (:3000) for Mobile Remote, media & local callbacks
│  │  ├─ scripts.rs      # Seek-based YouTube ad-skipper, HUD overlay & No-Play kill-switch
│  │  └─ yt_search.rs    # Direct YouTube search via Innertube API (reqwest)
│  ├─ capabilities/      # Tauri v2 IPC permissions for controller-ui & player-ui
│  ├─ Cargo.toml         # Rust dependencies & release profile (LTO + strip)
│  └─ tauri.conf.json    # Windows NSIS installer & bundle configuration
├─ ui/
│  ├─ controller.html    # Control Station UI (Dark Glass UI, Settings, TV Screen & AdBlock)
│  └─ player.html        # Player Stage UI (TV / Projector idle & stage view)
├─ public/
│  ├─ remote.html        # Mobile Remote UI (Dark Glass UI)
│  └─ *.png / bg.mp4     # Bundled media assets (fixed logo.png watermark, default bg.mp4)
└─ package.json          # Tauri CLI scripts (dev / build)
```

---

## Quick Install (Windows 10 / 11)

1. Download the latest Windows `x64` NSIS installer (`*-setup.exe`) from **[GitHub Releases](https://github.com/jacquilla/sendana-karaoke/releases/latest)**.
2. Run the installer and follow the setup steps.
3. Connect a TV or projector as an *Extended Display* (optional — **Player Stage** automatically opens fullscreen on the secondary screen, or click **TV Screen** anytime).
4. Launch **Sendana Karaoke Pro** and connect phones to the local Wi-Fi URL displayed in the **Control Station** footer.

---

## Build from Source

### Prerequisites
- **Rust** (`rustup`, stable toolchain)
- **Node.js** ≥ 18 (for `@tauri-apps/cli`)
- **Windows:** Visual Studio Build Tools (*Desktop development with C++*)
- **Cross-build from Linux:** `gcc-mingw-w64-x86-64`, `nsis`, and the `x86_64-pc-windows-gnu` target

### Commands
```bash
# Install Tauri CLI
npm install

# Development mode (Windows)
npm run dev

# Build Windows NSIS installer (Windows)
npm run build

# Cross-build Windows NSIS installer from Linux
npx tauri build --target x86_64-pc-windows-gnu --bundles nsis
```

---

<div align="center">
  <sub>Built with Rust & Tauri v2 · Sendana Professional KTV System</sub>
</div>
