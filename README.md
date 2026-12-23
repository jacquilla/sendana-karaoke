<div align="center">

<img src="public/sendana-logo.png" alt="Sendana Karaoke Pro" width="140" />

# Sendana Karaoke Pro v2.1.0

**Sistem KTV Profesional berbasis Rust + Tauri v2 (WebView2) — Dark Glass UI, AdBlock 3-Lapis (uBlock Origin + AdGuard + Seek-Skipper), Video Idle 16:9 Kustom, & Remote HP Real-Time.**

[![Rust](https://img.shields.io/badge/Rust-1.80%2B-orange?logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![Tauri v2](https://img.shields.io/badge/Tauri-v2-24C8D8?logo=tauri&logoColor=white)](https://v2.tauri.app/)
[![Windows 10/11](https://img.shields.io/badge/Windows-10%20%2F%2011%20(x64)-0078D6?logo=windows&logoColor=white)](https://github.com/jacquilla/sendana-karaoke/releases/latest)
[![Release](https://img.shields.io/github/v/release/jacquilla/sendana-karaoke?color=f21375&label=Download%20Installer)](https://github.com/jacquilla/sendana-karaoke/releases/latest)

[Download Installer Windows 10/11](https://github.com/jacquilla/sendana-karaoke/releases/latest) · [Fitur Utama](#-fitur-utama) · [Arsitektur](#-arsitektur-v21-rust) · [Cara Build](#-cara-build-dari-source)

</div>

---

## Kenapa v2.1 Pindah Total ke Rust?

Versi sebelumnya menggunakan Electron + Node.js (`express` + `yt-search`) yang memakan RAM besar dan ukuran binary membengkak. Di **v2.1**, seluruh backend berjalan di **Rust + Tauri v2 + WebView2** dengan tampilan **Dark Glass UI** modern:

| Metrik | v1.0 (Electron) | v2.1.0 (Rust + Tauri v2) |
| :--- | :--- | :--- |
| **Ukuran Binary Utama** | ~150 MB+ | **~6 MB** |
| **Runtime Engine** | Bundled Chromium + Node.js | **Native WebView2 (Windows)** |
| **Pemblokir Iklan** | 4 URL statis (mudah tembus) | **3-Lapis: uBlock Origin Quick Fixes + AdGuard (`adblock-rust` auto-update 24 jam) + Seek-Skipper** |
| **Server Remote HP** | Express.js | **Axum + Tokio (Rust async, LAN-only, loopback-locked `/internal/*`)** |
| **Pencarian YouTube** | `yt-search` (Node.js) | **Direct Innertube API (`reqwest` + timeout)** |

---

## Fitur Utama

- **Dark Glass UI, Tema & Volume 1:1**
  - Antarmuka modern **Dark Glass** di Control Station maupun Remote HP, lengkap dengan drawer kustomisasi tema dan slider volume presisi 1:1.
- **Dual-Screen Stage Mode & Tombol `TV Screen`**
  - **Control Station** di layar operator untuk mencari lagu (`m.youtube.com` terintegrasi), mengatur antrean, play/pause, restart, next, purge, dan volume. **Terkunci total dari pemutaran video/Shorts/preview** — klik pada video mana pun langsung memasukkannya ke antrean playlist.
  - **Player Stage** otomatis mendeteksi layar eksternal (TV/Proyektor) dengan penempatan fisik lintas DPI (*fit-to-screen*), menyembunyikan overlay pause/endscreen YouTube, dan menyediakan tombol **`TV Screen`** di Control Station jika TV/HDMI baru dicolok setelah aplikasi berjalan.
- **Pengaturan Aplikasi & Video Idle Kustom (Rekomendasi 16:9)**
  - Ganti video idle (`bg.mp4` sebagai default, rekomendasi **16:9**) langsung dari tombol **Pengaturan** di Control Station tanpa restart, lengkap dengan tombol Reset Default.
  - Nama venue, teks welcome layar idle, logo venue, judul remote, teks kredit, port server, dan durasi banner NEXT semuanya dapat dikonfigurasi (atau dikosongkan), sementara watermark developer (`logo.png`) tetap terkunci.
- **AdBlock 3-Lapis Khusus YouTube (Auto-Update 24 Jam + Tombol Manual)**
  - **Lapis 1 (Network-Level Pure Rust):** Crate `adblock` (`brave/adblock-rust`) terhubung langsung ke WebView2 `WebResourceRequested` dengan deteksi tipe resource asli (`script`, `xhr`, `image`, dll.), otomatis mengunduh & menggabungkan **uBlock Origin Quick Fixes** + **AdGuard DNS Filter** di background setiap 24 jam (*hot-swap* tanpa restart).
  - **Lapis 2 (Cosmetic & Anti-Adblock):** Menyembunyikan banner iklan, promoted cards, popup anti-adblock, serta overlay pause/endscreen YouTube.
  - **Lapis 3 (Seek-Based Ad Skipper):** Loop 150ms untuk iklan *in-stream* (mute otomatis, lompat ke akhir durasi / percepat `16x`, auto-skip tombol iklan).
- **Remote HP Real-Time (Jaringan Wi-Fi Lokal)**
  - Buka alamat IP lokal yang tampil di bar bawah Control Station (contoh: `http://192.168.x.x:3000`) dari browser HP di jaringan Wi-Fi yang sama.
  - Pengunjung bisa mencari lagu YouTube, menambah ke antrean, menggeser urutan, menghapus lagu, atau mengontrol volume/pause/next langsung dari HP.
- **Siap Pakai di Windows 10 & Windows 11**
  - Installer NSIS (`x64`) otomatis mengecek dan memasang **Microsoft Edge WebView2 Runtime** jika belum tersedia di Windows 10.

---

## Arsitektur v2.1 (Rust)

```mermaid
flowchart LR
    HP["Remote HP (public/remote.html)"] <-->|HTTP / JSON :3000| Axum["Rust Axum Server (server.rs)"]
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
│  │  ├─ main.rs         # Multi-window Tauri v2, WebView2 AdBlock hook, secondary screen & IPC
│  │  ├─ config.rs       # Konfigurasi persisten (video idle 16:9, branding, port, pemutar)
│  │  ├─ adguard.rs      # Auto-updating uBlock Origin + AdGuard engine (adblock-rust)
│  │  ├─ server.rs       # Server HTTP Axum (:3000) untuk Remote HP, media & callback webview
│  │  ├─ scripts.rs      # Seek-based YouTube ad-skipper, HUD overlay & No-Play kill-switch
│  │  └─ yt_search.rs    # Pencarian YouTube langsung via Innertube API (reqwest)
│  ├─ capabilities/      # Izin IPC Tauri v2 untuk controller-ui & player-ui
│  ├─ Cargo.toml         # Konfigurasi crate Rust (profile release LTO + strip)
│  └─ tauri.conf.json    # Konfigurasi NSIS Windows 10 installer & bundle assets
├─ ui/
│  ├─ controller.html    # UI Control Station (Dark Glass UI, Pengaturan, TV Screen & Update Adblock)
│  └─ player.html        # UI Player Stage (TV / Proyektor)
├─ public/
│  ├─ remote.html        # UI Remote Kontrol HP (Dark Glass UI)
│  └─ *.png / bg.mp4     # Aset media bawaan (logo.png watermark tetap, bg.mp4 default)
└─ package.json          # Skrip Tauri CLI (dev / build)
```

---

## Instalasi Cepat (Windows 10 / 11)

1. Unduh installer terbaru dari halaman **[Releases](https://github.com/jacquilla/sendana-karaoke/releases/latest)**:
   `Sendana.Karaoke.Pro_2.1.0_x64-setup.exe`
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
