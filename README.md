<div align="center">

<img src="public/sendana-logo.png" alt="Sendana Karaoke Pro" width="132" />

# Sendana Karaoke Pro

**A lightweight, modern Karaoke & DJ Stage system built with Rust + Tauri — ad-free YouTube playback, automatic dual-screen TV output, live DJ visuals & stage text, and real-time mobile remote over local Wi-Fi.**

[![Latest Release](https://img.shields.io/github/v/release/jacquilla/sendana-karaoke?color=f21375&label=Release&logo=github)](https://github.com/jacquilla/sendana-karaoke/releases/latest)
[![Build Status](https://img.shields.io/github/actions/workflow/status/jacquilla/sendana-karaoke/release.yml?label=Windows%20Build&logo=githubactions&logoColor=white)](https://github.com/jacquilla/sendana-karaoke/actions)
[![Rust](https://img.shields.io/badge/Backend-Rust-orange?logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![Tauri](https://img.shields.io/badge/Desktop-Tauri%20%2B%20WebView2-24C8D8?logo=tauri&logoColor=white)](https://v2.tauri.app/)
[![Platform](https://img.shields.io/badge/Platform-Windows-0078D6?logo=windows&logoColor=white)](https://github.com/jacquilla/sendana-karaoke/releases/latest)

[Download Windows Installer](https://github.com/jacquilla/sendana-karaoke/releases/latest) · [Key Features](#key-features) · [Architecture](#architecture) · [Quick Start](#quick-start) · [Build from Source](#build-from-source)

</div>

---

## Why Rust + Tauri?

Originally built on Electron + Node.js, Sendana Karaoke Pro was rewritten from the ground up in **Rust + Tauri + WebView2** to deliver professional KTV performance with minimal RAM usage and a tiny footprint:

| Metric | Legacy (Electron) | Current (Rust + Tauri) |
| :--- | :--- | :--- |
| **Installer / Footprint** | ~150 MB+ | **~4.4 MB** |
| **Runtime Engine** | Bundled Chromium + Node.js | **Native Windows WebView2 + Rust** |
| **YouTube AdBlock** | Basic URL blocking | **Multi-layer AdBlock** (`adblock-rust` network hook + cosmetic cleanup + auto-skip) with automatic filter updates |
| **Guest Control** | Extra app or manual handling | **Browser-based Mobile Remote** over local Wi-Fi with real-time SSE sync |
| **TV Stage Output** | Plain YouTube mirroring | **Auto dual-screen fullscreen**, **DJ Visual Mode**, and **live TV text overlays** |

---

## Key Features

### 1. Dual-Screen Control Station & Player Stage
- **Control Station (Operator Screen):** Embedded YouTube search browser, full queue management (add, reorder, remove), playback controls, and a precision volume slider. Playback is locked on the operator screen — clicking any video adds it straight to the queue.
- **Player Stage (TV / Projector):** Automatically launches fullscreen on your secondary display (*DPI-aware*), hides YouTube pause/endscreen overlays, and includes a one-click **TV Screen** button if an HDMI display is connected after startup.

### 2. DJ Visuals & Live TV Text (Desktop & Mobile)
- **DJ Visual Mode:** Replace the YouTube video on the TV with a muted seamless-loop DJ visual while karaoke/music audio continues playing in the background. Supports picking local loop videos straight from a PC folder.
- **Live TV Text Overlay:** Broadcast birthday shoutouts, venue promos, or DJ names in real time from either the PC Control Station or any Mobile Remote:
  - Choose **Scrolling Text** (Top / Center / Bottom, adjustable font size & speed) or **Centered Text** (auto-sized to fit the message).
  - Customize **Glow Effects** (*Neon*, *RGB*, *Beat Pulse*, *Clean Bold*), **offline nightlife fonts**, quick neon color presets, and a **live mini preview** before sending to the TV.

### 3. Real-Time Mobile Remote (No App Required)
- Guests or operators simply open the local Wi-Fi URL displayed in the Control Station footer from any phone browser.
- Powered by **Server-Sent Events (SSE)** for instant sync across all connected devices: search YouTube, manage the queue, adjust volume, switch mobile themes, and control **DJ Visuals & Live TV Text**.

### 4. Multi-Layer YouTube AdBlock & Auto-Updates
- **Network-Level Rust Engine:** Hooks directly into WebView2 using `adblock-rust` with **uBlock Origin** and **AdGuard** filter lists that auto-update in the background (plus a manual update trigger).
- **Cosmetic & Playback Protection:** Hides ad cards, anti-adblock dialogs, and recommendation overlays while automatically skipping in-stream ads.

### 5. Theme Studio, Venue Branding & In-App Updater
- **Theme Studio:** Switch theme presets, customize accent colors, glass opacity/blur, and upload custom background/deck/logo assets with persistent storage.
- **Venue Settings:** Configure venue name, welcome text, custom venue logo, idle background video, remote title, DJ video folder, and player behavior directly in-app without restarting.
- **In-App Updater:** Built-in automatic and manual update checks powered by GitHub Releases.

---

## Architecture

```mermaid
flowchart LR
    HP["Mobile Remote (public/remote.html)"] <-->|HTTP / SSE LAN| Axum["Rust Axum Server (server.rs)"]
    Axum <-->|Innertube API| YTAPI["YouTube Search (yt_search.rs)"]
    Axum <-->|Tauri Events| Ctrl["Control Station (ui/controller.html + yt-browse)"]
    Ctrl -->|Tauri IPC| Core["Tauri Core (main.rs)"]
    Core <-->|Auto-Update Filters| AdBlock["AdBlock Engine (adguard.rs)"]
    Core -->|Fullscreen + Ad-Skipper + DJ/Text| Stage["Player Stage (ui/player.html + yt-player)"]
    Stage -->|Internal Callback| Axum
```

### Project Structure

```text
sendana-karaoke/
├─ src-tauri/
│  ├─ src/
│  │  ├─ main.rs         # Multi-window Tauri core, WebView2 AdBlock hook, dual-screen & IPC
│  │  ├─ config.rs       # Persistent app config, theme preferences & DJ/TV text state
│  │  ├─ server.rs       # Axum HTTP + SSE server for Mobile Remote, media uploads & callbacks
│  │  ├─ adguard.rs      # Auto-updating AdBlock engine (adblock-rust)
│  │  ├─ scripts.rs      # YouTube player injection, ad-skipper & operator screen lock
│  │  ├─ yt_search.rs    # Direct YouTube search via Innertube API
│  │  └─ updater.rs      # GitHub Releases update checker & installer launcher
│  ├─ capabilities/      # Tauri IPC permissions for Control Station & Player Stage
│  ├─ Cargo.toml         # Rust dependencies & release profile
│  └─ tauri.conf.json    # Bundle & Windows NSIS installer configuration
├─ ui/
│  ├─ controller.html    # Control Station UI (Theme Studio, Settings, DJ & TV Text)
│  └─ player.html        # Player Stage UI (TV / Projector, seamless loop & text overlay)
├─ public/
│  ├─ remote.html        # Mobile Remote UI (Dark Glass, queue, volume, DJ & TV Text)
│  ├─ fonts/             # Bundled offline fonts for TV text overlays
│  └─ *.png / *.ico      # Bundled app icons & logos
└─ package.json          # Tauri CLI scripts (dev / build)
```

---

## Quick Start

1. Download the latest Windows NSIS installer (`*-setup.exe`) from **[GitHub Releases](https://github.com/jacquilla/sendana-karaoke/releases/latest)**.
2. Run the installer (Microsoft Edge WebView2 Runtime is downloaded automatically if not already installed).
3. Connect a TV or projector in **Extended Display** mode (*optional* — **Player Stage** automatically opens fullscreen on the secondary screen, or click **TV Screen** anytime).
4. Launch **Sendana Karaoke Pro** and open the local Wi-Fi URL shown in the **Control Station** footer on any phone browser.

---

## Build from Source

### Prerequisites
- **Rust** (`rustup`, stable toolchain)
- **Node.js** & **npm** (for `@tauri-apps/cli`)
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
  <sub>Built with Rust & Tauri · Sendana Professional KTV System</sub>
</div>
