<div align="center">

<img src="public/sendana-logo.png" alt="Sendana Karaoke Pro" width="132" />

# Sendana Karaoke Pro

**Sistem Karaoke & DJ Stage modern berbasis Rust + Tauri — ringan, bebas iklan YouTube, siap dual-screen TV, dan terhubung real-time dengan Remote HP via Wi-Fi lokal.**

[![Latest Release](https://img.shields.io/github/v/release/jacquilla/sendana-karaoke?color=f21375&label=Release&logo=github)](https://github.com/jacquilla/sendana-karaoke/releases/latest)
[![Build Status](https://img.shields.io/github/actions/workflow/status/jacquilla/sendana-karaoke/release.yml?label=Windows%20Build&logo=githubactions&logoColor=white)](https://github.com/jacquilla/sendana-karaoke/actions)
[![Rust](https://img.shields.io/badge/Backend-Rust-orange?logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![Tauri](https://img.shields.io/badge/Desktop-Tauri%20%2B%20WebView2-24C8D8?logo=tauri&logoColor=white)](https://v2.tauri.app/)
[![Platform](https://img.shields.io/badge/Platform-Windows-0078D6?logo=windows&logoColor=white)](https://github.com/jacquilla/sendana-karaoke/releases/latest)

[Download Installer Windows](https://github.com/jacquilla/sendana-karaoke/releases/latest) · [Fitur Utama](#fitur-utama) · [Arsitektur](#arsitektur) · [Cara Penggunaan](#cara-penggunaan) · [Build dari Source](#build-dari-source)

</div>

---

## Mengapa Sendana Karaoke Pro?

Dirancang khusus untuk operasional ruang karaoke, lounge, hingga penggunaan rumahan yang menginginkan pengalaman setara sistem KTV profesional tanpa beban RAM berat atau biaya lisensi rumit.

| Aspek | Pendekatan Konvensional | Sendana Karaoke Pro (Rust + Tauri) |
| :--- | :--- | :--- |
| **Performa & Memori** | Membundel browser penuh & runtime berat | **Native WebView2 + backend Rust** yang sangat ringan & responsif |
| **Bebas Iklan YouTube** | Pemblokiran dasar yang mudah tertembus | **AdBlock berlapis** (level jaringan `adblock-rust` + kosmetik + auto-skip) dengan pembaruan filter otomatis |
| **Kontrol Tamu** | Harus install aplikasi tambahan | **Remote HP berbasis browser** via Wi-Fi lokal dengan sinkronisasi real-time (SSE) |
| **Tampilan Panggung TV** | Sekadar mirror layar YouTube | **Dual-screen otomatis**, mode **Visual DJ**, dan **Teks TV live** (ucapan, promo, nama DJ) |
| **Kustomisasi Venue** | Tampilan kaku / hardcoded | **Theme Studio**, branding venue, logo, dan video latar dapat diubah langsung dari aplikasi |

---

## Fitur Utama

### 1. Dual-Screen Control Station & Player Stage
- **Control Station (Layar Operator):** Dilengkapi peramban pencarian YouTube terintegrasi, manajemen antrean lagu (tambah, urutkan, hapus), kontrol pemutaran, dan slider volume presisi. Pemutaran video dikunci di layar operator — setiap video yang diklik otomatis masuk ke antrean.
- **Player Stage (Layar TV / Proyektor):** Otomatis berpindah ke layar eksternal dalam mode fullscreen (*DPI-aware*), menyembunyikan overlay pause/endscreen YouTube, dan menyediakan tombol **TV Screen** jika HDMI baru disambungkan setelah aplikasi berjalan.

### 2. Layar DJ & Teks TV (Live dari PC & HP)
- **Mode Visual DJ:** Ganti tampilan video YouTube di TV dengan animasi video latar DJ tanpa suara (*seamless loop*) sementara audio karaoke/musik tetap berjalan di latar belakang. Mendukung pemilihan video langsung dari folder lokal PC.
- **Teks di Layar TV:** Kirim ucapan ulang tahun, promo venue, atau nama DJ secara instan dari Controller PC maupun Remote HP:
  - **Teks Berjalan** (posisi Atas / Tengah / Bawah, ukuran huruf & kecepatan dapat diatur) atau **Teks Tengah** (ukuran otomatis menyesuaikan panjang pesan).
  - Pilihan **Efek Cahaya** (*Neon Menyala*, *Pelangi RGB*, *Kedip Beat*, *Polos Tebal*), koleksi **Gaya Huruf offline**, preset warna neon, serta **pratinjau langsung** sebelum ditampilkan ke TV.

### 3. Remote HP Real-Time (Tanpa Install Aplikasi)
- Tamu atau operator cukup membuka alamat Wi-Fi lokal yang tampil di **Control Station** melalui browser HP mana pun.
- Didukung **Server-Sent Events (SSE)** untuk sinkronisasi instan: cari lagu YouTube, kelola antrean, atur volume, ganti tema tampilan HP, hingga kontrol **Layar DJ & Teks TV** secara real-time.

### 4. AdBlock YouTube Berlapis & Auto-Update
- **Level Jaringan (Rust):** Terintegrasi langsung ke WebView2 menggunakan `adblock-rust` dengan filter **uBlock Origin** & **AdGuard** yang diperbarui otomatis secara berkala (serta tombol pembaruan manual).
- **Level Tampilan & Pemutaran:** Membersihkan elemen iklan, dialog anti-adblock, overlay rekomendasi, dan melewati iklan in-stream secara otomatis.

### 5. Theme Studio, Branding Venue & In-App Updater
- **Theme Studio:** Ubah preset warna, warna aksen, transparansi/blur *Dark Glass*, serta unggah latar belakang dan aset kustom yang tersimpan permanen.
- **Pengaturan Venue:** Atur nama venue, teks sambutan, logo venue, video idle, judul remote, folder video DJ, dan preferensi pemutar langsung dari menu pengaturan tanpa perlu restart.
- **Pembaruan Aplikasi:** Dilengkapi pengecekan update otomatis & manual langsung dari GitHub Releases.

---

## Arsitektur

```mermaid
flowchart LR
    HP["Remote HP (public/remote.html)"] <-->|HTTP / SSE LAN| Axum["Rust Axum Server (server.rs)"]
    Axum <-->|Innertube API| YTAPI["YouTube Search (yt_search.rs)"]
    Axum <-->|Tauri Events| Ctrl["Control Station (ui/controller.html + yt-browse)"]
    Ctrl -->|Tauri IPC| Core["Tauri Core (main.rs)"]
    Core <-->|Auto-Update Filter| AdBlock["AdBlock Engine (adguard.rs)"]
    Core -->|Fullscreen + Ad-Skipper + DJ/Text| Stage["Player Stage (ui/player.html + yt-player)"]
    Stage -->|Internal Callback| Axum
```

### Struktur Proyek

```text
sendana-karaoke/
├─ src-tauri/
│  ├─ src/
│  │  ├─ main.rs         # Core Tauri multi-window, WebView2 AdBlock hook, dual-screen & IPC
│  │  ├─ config.rs       # Persistensi konfigurasi aplikasi, tema & state visual DJ/Teks
│  │  ├─ server.rs       # Server HTTP Axum + SSE untuk Remote HP, upload media & callback lokal
│  │  ├─ adguard.rs      # Engine AdBlock (adblock-rust) dengan pembaruan filter otomatis
│  │  ├─ scripts.rs      # Injeksi skrip pemutar YouTube, ad-skipper & proteksi layar operator
│  │  ├─ yt_search.rs    # Pencarian YouTube langsung via Innertube API
│  │  └─ updater.rs      # Pengecekan & instalasi pembaruan dari GitHub Releases
│  ├─ capabilities/      # Izin IPC Tauri untuk Control Station & Player Stage
│  ├─ Cargo.toml         # Dependensi Rust & profil rilis
│  └─ tauri.conf.json    # Konfigurasi bundle & installer NSIS Windows
├─ ui/
│  ├─ controller.html    # UI Control Station (Theme Studio, Settings, Layar DJ & Teks TV)
│  └─ player.html        # UI Player Stage (TV / Proyektor, seamless loop & overlay teks)
├─ public/
│  ├─ remote.html        # UI Remote HP (Dark Glass, antrean, volume, Layar DJ & Teks TV)
│  ├─ fonts/             # Koleksi font offline untuk Teks TV
│  └─ *.png / *.ico      # Aset ikon & logo bawaan
└─ package.json          # Skrip Tauri CLI (dev / build)
```

---

## Cara Penggunaan

1. Unduh installer Windows terbaru (`*-setup.exe`) melalui halaman **[GitHub Releases](https://github.com/jacquilla/sendana-karaoke/releases/latest)**.
2. Jalankan installer (WebView2 Runtime akan diunduh otomatis jika belum terpasang di Windows).
3. Hubungkan TV atau proyektor dalam mode **Extended Display** (*opsional* — **Player Stage** otomatis terbuka fullscreen di layar kedua, atau klik tombol **TV Screen** kapan saja).
4. Buka **Sendana Karaoke Pro**, lalu buka alamat Wi-Fi lokal yang tampil di footer **Control Station** pada browser HP untuk mulai mengontrol dari jarak jauh.

---

## Build dari Source

### Prasyarat
- **Rust** (`rustup`, toolchain stabil)
- **Node.js** & **npm** (untuk `@tauri-apps/cli`)
- **Windows:** Visual Studio Build Tools (*Desktop development with C++*)
- **Cross-build dari Linux:** `gcc-mingw-w64-x86-64`, `nsis`, dan target `x86_64-pc-windows-gnu`

### Perintah
```bash
# Install Tauri CLI
npm install

# Mode pengembangan (Windows)
npm run dev

# Build installer Windows NSIS (Windows)
npm run build

# Cross-build installer Windows NSIS dari Linux
npx tauri build --target x86_64-pc-windows-gnu --bundles nsis
```

---

<div align="center">
  <sub>Dibangun dengan Rust & Tauri · Sendana Professional KTV System</sub>
</div>
