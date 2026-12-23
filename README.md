<div align="center">

<img src="public/sendana-logo.png" alt="Sendana Karaoke Pro" width="140" />

# Sendana Karaoke Pro v2.0.1

**Sistem KTV Profesional berbasis Rust + Tauri v2 (WebView2) — Super Ringan, AdBlock 3-Lapis (uBlock Origin + AdGuard + Seek-Skipper), & Remote HP Real-Time.**

[![Rust](https://img.shields.io/badge/Rust-1.80%2B-orange?logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![Tauri v2](https://img.shields.io/badge/Tauri-v2-24C8D8?logo=tauri&logoColor=white)](https://v2.tauri.app/)
[![Windows 10/11](https://img.shields.io/badge/Windows-10%20%2F%2011%20(x64)-0078D6?logo=windows&logoColor=white)](https://github.com/jacquilla/sendana-karaoke/releases/latest)
[![Release](https://img.shields.io/github/v/release/jacquilla/sendana-karaoke?color=f21375&label=Download%20Installer)](https://github.com/jacquilla/sendana-karaoke/releases/latest)

[Download Installer Windows 10/11](https://github.com/jacquilla/sendana-karaoke/releases/latest) · [Fitur Utama](#-fitur-utama) · [Arsitektur](#-arsitektur-v20-rust) · [Cara Build](#-cara-build-dari-source)

</div>

---

## Kenapa v2.0 Pindah Total ke Rust?

Versi sebelumnya menggunakan Electron + Node.js (`express` + `yt-search`) yang memakan RAM besar dan ukuran binary membengkak. Di **v2.0**, seluruh backend dirombak total ke **Rust + Tauri v2 + WebView2**:

| Metrik | v1.0 (Electron) | v2.0.1 (Rust + Tauri v2) |
| :--- | :--- | :--- |
| **Ukuran Binary Utama** | ~150 MB+ | **~6 MB** |
| **Runtime Engine** | Bundled Chromium + Node.js | **Native WebView2 (Windows)** |
| **Pemblokir Iklan** | 4 URL statis (mudah tembus) | **3-Lapis: uBlock Origin Quick Fixes + AdGuard (`adblock-rust` auto-update) + Seek-Skipper** |
| **Server Remote HP** | Express.js | **Axum + Tokio (Rust async)** |
| **Pencarian YouTube** | `yt-search` (Node.js) | **Direct Innertube API (`reqwest`)** |

---

## Fitur Utama

- **Dual-Screen Stage Mode & Controller No-Play Lock**
  - **Control Station** di layar operator untuk mencari lagu (`m.youtube.com` terintegrasi), mengatur antrean, play/pause, restart, next, purge, dan volume. **Terkunci total dari pemutaran video/Shorts/preview** — klik pada video mana pun langsung memasukkannya ke antrean playlist.
  - **Player Stage** otomatis mendeteksi monitor eksternal (TV/Proyektor) dan berjalan **fullscreen** dengan layar *idle* animasi (`bg.mp4`), logo TV, dan *marquee* **NEXT SONG** saat lagu tersisa ≤ 90 detik.
- **AdBlock 3-Lapis Khusus YouTube (Auto-Update + Tombol Manual)**
  - **Lapis 1 (Network-Level Pure Rust):** Crate `adblock` (`brave/adblock-rust`) terhubung langsung ke WebView2 `WebResourceRequested`, otomatis mengunduh & menggabungkan **uBlock Origin Quick Fixes** (`uBlockOrigin/uAssets`) + **AdGuard DNS Filter** (`AdGuardSDNSFilter`) di background setiap 24 jam (*hot-swap* tanpa restart).
  - **Lapis 2 (Cosmetic & Anti-Adblock):** Menyembunyikan banner iklan, promoted cards, dan popup anti-adblock YouTube.
  - **Lapis 3 (Seek-Based Ad Skipper):** Loop 150ms untuk iklan *in-stream* (mute otomatis, lompat ke akhir durasi / percepat `16x`, auto-skip tombol iklan).
  - **Tombol Manual `🔄 UPDATE ADBLOCK`** tersedia langsung di bar bawah Control Station untuk memicu update filter kapan saja.
- **Remote HP Real-Time (Tanpa Install Aplikasi)**
  - Cukup buka alamat IP lokal yang tampil di pojok bawah Control Station (contoh: `http://192.168.x.x:3000`) dari browser HP di jaringan Wi-Fi yang sama.
  - Pengunjung bisa mencari lagu YouTube, menambah ke antrean, menggeser urutan, menghapus lagu, atau mengontrol volume/pause/next langsung dari HP.
- **Siap Pakai di Windows 10 & Windows 11**
  - Installer NSIS (`x64`) otomatis mengecek dan memasang **Microsoft Edge WebView2 Runtime** jika belum tersedia di Windows 10.

---

## Arsitektur v2.0 (Rust)

```mermaid
flowchart LR
    HP["Remote HP (remote.html)"] <-->|HTTP / JSON :3000| Axum["Rust Axum Server (server.rs)"]
    Axum <-->|Innertube API| YTAPI["YouTube Search (yt_search.rs)"]
    Axum <-->|Tauri Events| Ctrl["Control Station (ui/controller.html + yt-browse)"]
    Ctrl -->|Tauri IPC| Core["Tauri v2 Core (main.rs)"]
    Core <-->|Auto-Update 24h| AdBlock["uBlock + AdGuard Engine (adguard.rs)"]
    Core -->|Full-Screen + Ad-Skipper| Stage["Player Stage (ui/player.html + yt-player)"]
    Stage -->|POST /internal/song-ended| Axum
```

### Struktur Proyek
```text
sendana-karaoke/
├─ src-tauri/
│  ├─ src/
│  │  ├─ main.rs         # Multi-window Tauri v2, WebView2 AdBlock hook, No-Play guard & IPC
│  │  ├─ config.rs       # Konfigurasi persisten (video idle, branding, port, pemutar)
│  │  ├─ adguard.rs      # Auto-updating uBlock Origin + AdGuard engine (adblock-rust)
│  │  ├─ server.rs       # Server HTTP Axum (:3000) untuk Remote HP & callback webview
│  │  ├─ scripts.rs      # Seek-based YouTube ad-skipper, HUD overlay & No-Play kill-switch
│  │  └─ yt_search.rs    # Pencarian YouTube langsung via Innertube API (reqwest)
│  ├─ capabilities/      # Izin IPC Tauri v2 untuk controller-ui & player-ui
│  ├─ Cargo.toml         # Konfigurasi crate Rust (profile release LTO + strip)
│  └─ tauri.conf.json    # Konfigurasi NSIS Windows 10 installer & bundle assets
├─ ui/
│  ├─ controller.html    # UI Control Station (Operator PC) + Pengaturan & Update Adblock
│  └─ player.html        # UI Player Stage (TV / Proyektor)
├─ public/
│  ├─ remote.html        # UI Remote Kontrol HP
│  └─ *.png / bg.mp4     # Aset media bawaan (logo.png watermark tetap, bg.mp4 default)
└─ package.json          # Skrip Tauri CLI (dev / build)
```

---

## Instalasi Cepat (Windows 10 / 11)

1. Unduh installer terbaru dari halaman **[Releases](https://github.com/jacquilla/sendana-karaoke/releases/latest)**:
   `Sendana.Karaoke.Pro_2.0.1_x64-setup.exe`
2. Jalankan installer dan ikuti langkah instalasi hingga selesai.
3. Hubungkan TV/Proyektor sebagai *Extended Display* (opsional — aplikasi otomatis menempatkan **Player Stage** di layar eksternal).
4. Buka **Sendana Karaoke Pro** dan sambungkan HP ke URL remote yang tampil di bagian bawah layar **Control Station**.

---

## Cara Build dari Source

### Prasyarat
- **Rust** (`rustup`, stable toolchain)
- **Node.js** ≥ 18 (hanya untuk `@tauri-apps/cli`)
- **Windows:** Visual Studio Build Tools (*Desktop development with C++*)
- **Cross-build dari Linux:** `gcc-mingw-w64-x86-64`, `nsis`, dan target `x86_64-pc-windows-gnu`

### Perintah
```bash
# Install Tauri CLI
npm install

# Mode development (Windows)
npm run dev

# Build installer Windows NSIS (Windows)
npm run build

# Cross-build installer Windows 10 dari Linux
npx tauri build --target x86_64-pc-windows-gnu --bundles nsis
```

---

<div align="center">
  <sub>Built with Rust & Tauri v2 · Sendana Professional KTV System</sub>
</div>
