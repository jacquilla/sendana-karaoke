# PRD: Vocal Audio I/O Engine & Live Mixer (`/mixer`) — Fase 1

- **Status:** Locked (Siap Eksekusi Fase 1A)
- **Target Repo:** `sendana-karaoke` (Sendana Karaoke Pro v2.7.0+)
- **Target Hardware:** PC Windows RAM 4 GB, USB Soundcard → Mixer Fisik
- **Prinsip Desain:** Ponytail (smallest safe validated diff, zero-bloat, strict real-time safety)

---

## 1. Latar Belakang & Topologi Sinyal

### 1.1 Topologi Fisik
- **Musik:** YouTube di WebView2 → Output USB Soundcard (WASAPI Shared Mode) → Mixer Fisik.
- **Vokal:** 1 receiver mic wireless untuk 2 handheld → 1 kabel jack mono → **Input 1 (Channel 0)** USB Soundcard → Audio Thread `cpal` → Duplikasi Mono ke Stereo (L = R) → Output USB Soundcard (WASAPI Shared Mode) → Mixer Fisik.
- **Input 2 (Channel 1):** Cadangan, default `inactive` (`secondary_input_enabled: false`).

### 1.2 Batasan Keras Hardware & OS
- **RAM Target 4 GB:** Tidak boleh menambah runtime berat atau dependency baru di luar daftar yang disetujui.
- **WASAPI Shared Mode (Wajib):** Output `cpal` tidak boleh menggunakan Exclusive Mode karena akan membungkam audio YouTube di WebView2.
- **Direct Monitor Fisik:** Tombol Direct Monitor pada USB soundcard wajib `OFF` saat fader/mute dikendalikan oleh aplikasi.

---

## 2. Budget Dependency (Terkunci)

Penambahan crate pada `src-tauri/Cargo.toml` dibatasi secara ketat hanya pada:
1. **`cpal`** — Audio I/O lintas-platform (WASAPI di Windows).
2. **`ringbuf`** — Lock-free SPSC ring buffer (pengecualian dependency yang disetujui secara tertulis; alasan: *battle-tested* untuk jalur audio real-time tanpa mutex).
3. **Feature tambahan pada crate eksisting (`windows`):** Tambah `Win32_System_Threading` pada `windows = "0.62"` (`#[cfg(windows)]`) untuk registrasi MMCSS (`AvSetMmThreadCharacteristicsW`). **0 crate baru.**
4. **Tanpa WebSocket:** Tidak mengaktifkan `axum/ws`. Transport real-time menggunakan pola **SSE + POST** yang sudah ada.

---

## 3. Konfigurasi & Enumerasi Device (`audio.json`)

File JSON kecil disimpan di `app_local_data_dir/audio.json` (mengikuti pola `config.json` dan `theme.json`):

```json
{
  "input_device": null,
  "output_device": null,
  "sample_rate": 48000,
  "buffer_size": 256,
  "input_channel": 0,
  "secondary_input_enabled": false,
  "vocal_gain": 1.0,
  "vocal_mute": false
}
```

### 3.1 Aturan Sanitasi (`AudioConfig::sanitize`)
- `buffer_size`: hanya menerima `128 | 256 | 512`, nilai lain fallback ke `256`.
- `sample_rate`: ikuti kapabilitas device, prioritaskan `48000` Hz (fallback ke `44100` Hz atau default device).
- `vocal_gain`: clamp ke `0.0..=1.5` (anti-`NaN`/`Inf`).
- `input_channel`: default `0` (Input 1); `secondary_input_enabled`: default `false`.

### 3.2 Enumerasi & Urutan Auto-Selection Device
- Enumerasi semua device I/O yang tersedia: nama device, daftar supported sample rate, channel count, dan sample format (`f32`, `i16`, `u16`).
- **Log seluruh kandidat device** yang ditemukan saat startup/enumerasi.
- **Urutan prioritas pemilihan (jangan hardcode nama device):**
  1. Device eksplisit dari `audio.json` (jika non-null dan ditemukan).
  2. **OS Default Device** (`default_input_device()` / `default_output_device()`).
  3. Fallback pola nama USB audio (hindari webcam/camera jika ada kandidat lain).

---

## 4. Arsitektur Audio Thread & Real-Time Safety

### 4.1 Isolasi Thread & MMCSS
- **Thread Terpisah (`sendana-audio`):** Manajemen `cpal`, enumerasi, dan watchdog reconnect berjalan di `std::thread` terpisah — **bukan** di dalam runtime Tokio/Axum.
- **MMCSS (`#[cfg(windows)]`):** Panggil `AvSetMmThreadCharacteristicsW("Pro Audio")` **di dalam thread callback `cpal`** (sekali pada panggilan pertama) menggunakan `thread_local!`. **Dilarang** memanggil `AvRevertMmThreadCharacteristics` dari thread lain (tidak boleh memakai `Drop` guard lintas-thread).

### 4.2 Hard Real-Time Contract di Callback Audio
Di dalam input callback dan output callback **DILARANG KERAS**:
- Alokasi heap (`Vec::push`, `String`, `Box`, `format!`)
- Lock (`Mutex`, `RwLock`)
- Akses file / I/O jaringan
- Logging (`println!`, `eprintln!`)
- `unwrap()`, `expect()`, atau operasi yang bisa `panic!`

Seluruh buffer dan SPSC `ringbuf` (pre-allocated) wajib disiapkan **sebelum** stream dijalankan. Callback mendukung format sample minimal `f32` dan `i16` (konversi `i16 -> f32` tanpa alokasi).

### 4.3 Buffer WASAPI Shared & Fallback
- Coba `BufferSize::Fixed(cfg.buffer_size)` terlebih dahulu.
- Jika ditolak oleh driver/WASAPI Shared (`StreamConfigNotSupported`), **fallback otomatis ke `BufferSize::Default`** (jangan gagal/disconnect).
- Ukur `actual_buffer_size` (`data.len() / channels`) langsung dari callback aktual, simpan ke `AtomicU32`, log nilai aktualnya, dan tampilkan di status `/mixer` agar latency riil terlihat saat pengujian.

### 4.4 Kontrol Lock-Free & Per-Sample Gain Ramping
Kontrol dari Axum ke audio thread hanya melalui atomic (`Arc<AudioControl>`):
- `target_gain_bits: AtomicU32` (`f32::to_bits()`, range `0.0..=1.5`)
- `vocal_mute: AtomicBool`

**Gain Ramping (Anti-Click):**
- Output callback menyimpan `current_gain: f32`.
- Target efektif = `0.0` jika `vocal_mute == true`, atau `target_gain` jika `false`.
- Perubahan `current_gain` menuju target dilakukan secara halus **per sample** (~12 ms full-scale ramp) agar tidak muncul bunyi klik saat fader digeser atau tombol MUTE ditekan.

### 4.5 DSP Minimal, Soft Clip `-1 dBFS`, & Anti-Kresek
1. **1-Pole DC Blocker (~20 Hz) + Anti-Denormal:**
   - $y[n] = x[n] - x[n-1] + 0.995 \cdot y[n-1]$ dengan flush-to-zero untuk nilai $|v| < 10^{-15}$.
   - Menghilangkan DC offset & denormal CPU spike dari ADC USB murah.
2. **Soft Clip Pengaman Speaker (`-1 dBFS`):**
   - Knee mulai di $t = 0.75$, plafon asimtotik ketat di $c = 0.89125$ ($-1.0\text{ dBFS}$), $h = c - t = 0.14125$.
   - Untuk $|x| \le 0.75$: output $= x$ (bit-exact / transparan).
   - Untuk $|x| > 0.75$:
     $$d = |x| - t, \qquad y = \operatorname{sign}(x) \cdot \left(t + h \cdot \frac{d}{d + h}\right)$$
   - Guard anti-`NaN`/`Inf`: non-finite sample menjadi `0.0`.
3. **Output Kontinu `0.0` (Anti-Kresek Idle / Ganti Lagu):**
   - Output stream tetap terbuka kontinu dan menulis `0.0` saat mic di-mute atau tidak ada sinyal (tanpa anti-sleep dither `-100 dB` di Fase 1).
4. **Penanganan Clock Drift (Latency-Budget First):**
   - **Target fill ring buffer:** `1 × actual_buffer_size` (menjaga latency budget live vocal tetap rendah).
   - **Deadband & Koreksi:**
     - `fill > 1.5 × actual_buffer_size`: drop 1 sample.
     - `fill < 0.25 × actual_buffer_size`: duplicate 1 sample (tahan sample terakhir).
     - Cooldown minimal `64` sample antar koreksi untuk mencegah osilasi.
   - **Telemetri Watchdog (setiap 10 detik, di luar callback):** Catat dan log ringkas `fill_avg`, `fill_max`, `drift_drops`, dan `drift_dups` untuk evaluasi target fill setelah tes fisik.

### 4.6 Peak Meter (`peak_pre` & `peak_post`)
- `peak_pre`: peak absolut diukur setelah konversi format & DC-blocker, **sebelum** fader/mute/soft-clip.
- `peak_post`: peak absolut diukur setelah fader/mute/soft-clip (level aktual keluar ke mixer).
- `clip_pre`: `true` jika `peak_pre >= 0.89125` (`-1 dBFS`).
- Disimpan ke `AtomicU32` di audio thread, dibaca & di-reset oleh broadcaster SSE maksimal **15x per detik** (`66 ms` interval), dan **idle** bila tidak ada klien terhubung.

### 4.7 Resilience & Hot-Unplug
- State machine atomic: `Disconnected | Running | Reconnecting | Error`.
- Jika mic/USB soundcard tidak ada saat startup atau dicabut mendadak saat lagu berjalan:
  - Aplikasi **tidak boleh crash/panic**.
  - Musik YouTube, antrean, dan AdGuard tetap berjalan normal.
  - Watchdog mencoba enumerasi & reconnect berkala (setiap 2–3 detik).
  - UI Controller & Remote HP menampilkan status **"Mic tidak terhubung"**.

---

## 5. Kontrak API HTTP & SSE (`server.rs`)

- **`GET /api/audio/devices`**: Mengembalikan daftar device I/O terenumerasi (nama, supported sample rates, formats, channels) serta config aktif.
- **`POST /api/audio/mixer`**: Menerima `{ "vocal_gain"?: number, "vocal_mute"?: boolean }`, memvalidasi range (`0.0..=1.5`, tolak `NaN`/`Inf`), memperbarui atomic control + simpan config (debounced/explicit).
- **`GET /api/audio/meter` (SSE, maks 15 Hz):**
  ```json
  {
    "status": "running",
    "input_device": "USB Audio CODEC",
    "output_device": "USB Audio CODEC",
    "sample_rate": 48000,
    "requested_buffer_size": 256,
    "actual_buffer_size": 480,
    "peak_pre": 0.42,
    "peak_post": 0.38,
    "clip_pre": false,
    "vocal_gain": 1.0,
    "vocal_mute": false
  }
  ```

---

## 6. UI/UX Halaman `/mixer` (Controller PC & Mobile Remote HP)

- **Navigasi Tab:** Tambah tab **Cari Lagu** dan **Mixer** (`/mixer`) pada Controller (`ui/controller.html`) dan Mobile Remote (`public/remote.html`).
  - **Invarian Keras:** Halaman Cari Lagu dan AdGuard tidak boleh berubah perilakunya. Pada Controller, pindah ke tab Mixer menyembunyikan child webview `yt-browse` tanpa destroy/reload. Pada Mobile Remote, route `/mixer` me-serve `remote.html` (SPA) agar koneksi SSE & mini player tidak putus.
- **Komponen `/mixer`:**
  - Status koneksi mic + info device & buffer aktual (atau badge **"Mic tidak terhubung"**).
  - **Meter Level Mic Vertikal** (`peak_post`) + indikator **CLIP kecil** (`clip_pre >= -1 dBFS`, peak-hold visual **1.2 detik**).
  - **Fader Vocal Vertikal** (`0.0` – `1.5`, touch-friendly).
  - **Tombol MUTE Besar** (min tinggi 56–64 px).
  - **Persistent Mini Player:** Lagu sedang berjalan + tombol **Pause/Play** + tombol **Next**.
- **Pengaturan Device Audio:** Di modal Settings Center Controller (Bahasa Inggris, gaya Spotify Dark + Green).

---

## 7. Pembagian Fase & Kriteria Verifikasi

- **Fase 1A (Backend Audio Engine):** `Cargo.toml` (`cpal`, `ringbuf`, `windows/Win32_System_Threading`), `AudioConfig`, `src-tauri/src/audio.rs` (DSP, soft-clip, gain ramp, ringbuf drift controller, device selector, watchdog, MMCSS `thread_local!`), unit tests + cek ukuran binary sebelum/sesudah.
- **Fase 1B (Axum API + SSE 15 Hz + Tauri Commands):** Wire `audio.rs` ke `main.rs` & `server.rs` (`/api/audio/devices`, `/api/audio/mixer`, `/api/audio/meter`, `/mixer` route) + contract tests.
- **Fase 1C (UI `/mixer` Controller + Remote HP + Settings Audio):** Tab navigasi Cari Lagu ↔ Mixer, proteksi `yt-browse`, meter + CLIP 1.2s hold, fader vertikal, tombol MUTE besar, mini player, `npm run gate`.
- **Verifikasi Fisik (PC Target Windows 4 GB):** WASAPI Shared actual buffer & latency, log watchdog 10 detik (`fill_avg`, `fill_max`, `drift_drops`, `drift_dups`), hot-unplug USB, dan tes ganti lagu YouTube anti-kresek.

---

## 8. Implementation Blueprint & Titik Bedah Codebase (Hasil Audit)

Titik integrasi aktual pada codebase `v2.7.0` agar agen VM dapat mengeksekusi Fase 1A–1C secara bedah tanpa eksplorasi ulang:

### 8.1 Backend Rust (`src-tauri/`)
- **`src-tauri/Cargo.toml`:**
  - Tambah `cpal` dan `ringbuf` pada `[dependencies]`.
  - Pada `[target.'cfg(windows)'.dependencies]`, tambah feature `"Win32_System_Threading"` pada `windows = "0.62"` (untuk `AvSetMmThreadCharacteristicsW`).
- **`src-tauri/src/audio.rs` (baru):**
  - `AudioConfig` (`audio.json` di `app_local_data_dir`, pola identik `AppConfig`/`ThemeConfig` di `config.rs`).
  - `AudioControl` (`AtomicU32` gain bits, `AtomicBool` mute) & `AudioTelemetry` (`AtomicU8` status, `AtomicU32` `peak_pre_bits`, `peak_post_bits`, `actual_buffer_size`, `sample_rate`, `ring_fill`, `AtomicU64` `drift_drops`, `drift_dups`).
  - Pure DSP helpers (mudah di-unit-test tanpa hardware audio): `dc_block_sample`, `step_gain_ramp`, `soft_clip_vocal`, `DriftController` (target `1x`, drop `> 1.5x`, dup `< 0.25x`, cooldown `64` sample).
  - Thread OS terpisah `sendana-audio` + enumerasi device + fallback `BufferSize::Fixed -> BufferSize::Default` + `thread_local!` MMCSS di callback `#[cfg(windows)]` + watchdog reconnect 2–3 detik & log telemetri tiap 10 detik.
- **`src-tauri/src/main.rs`:**
  - Tambah `mod audio;` dan field `audio: Arc<AudioEngine>` pada `AppState` (L27) lalu teruskan ke `start_http_server(...)` (L722).
  - Daftarkan Tauri commands di `invoke_handler` (L654): `get_audio_devices`, `get_audio_config`, `save_audio_config`, `set_vocal_mixer`, `get_audio_status`.
- **`src-tauri/src/server.rs`:**
  - Tambah `pub audio: Arc<AudioEngine>` pada `ServerState` (L85).
  - Tambah route di `start_http_server` (sekitar L280–289):
    - `.route("/mixer", get(serve_remote_html))`
    - `.route("/api/audio/devices", get(handle_audio_devices))`
    - `.route("/api/audio/mixer", post(handle_audio_mixer))`
    - `.route("/api/audio/meter", get(handle_audio_meter))` — SSE 66 ms (~15 Hz), hanya aktif selama koneksi klien terbuka.

### 8.2 Controller PC (`ui/controller.html`)
- **Proteksi `yt-browse` + AdGuard (`syncBrowseBounds`, L3072–3090):**
  - Saat ini `syncBrowseBounds()` sudah memindahkan child webview ke `x: -10000, y: -10000, width: 100, height: 100` ketika `appSettingsOpen === true`.
  - Perluas kondisi menjadi `if (appSettingsOpen || activeView === "mixer")` — child webview YouTube + AdGuard tidak pernah di-destroy atau di-reload saat pindah tab **Cari Lagu ↔ Mixer**.
- **Layout Tab & Mini Player:**
  - Tambah tab switch **Cari Lagu | Mixer** di header panel kiri (`Search Engine`, L2045). Saat tab Mixer aktif, tampilkan `<div id="mixerPane">` di posisi `#ytWebview` (L2050).
  - Panel kanan (`#panelTrack`, L2054) sudah memuat `#nowPlayingCard` (L2080) + `#controlsDeck` (`#pauseBtn` L2103, `#nextBtn` L2123) sehingga mini player otomatis tetap tampil permanen saat tab Mixer dibuka.
- **Settings Center Audio Device (L2280–2310):**
  - Tambah section **Vocal Audio I/O** (Bahasa Inggris, gaya Spotify Dark + Green) untuk dropdown input/output device, sample rate, dan buffer size (`128/256/512`).

### 8.3 Mobile Remote HP (`public/remote.html`)
- **SPA Routing `/mixer`:**
  - Tambah segmented tab bar **Cari Lagu** (`/`) | **Mixer** (`/mixer`) tepat di bawah `<header class="header">` (L1001). Sinkronkan dengan `window.location.pathname === "/mixer"` + `history.pushState`.
- **View Switching & Persistent Mini Player:**
  - Saat tab **Mixer** aktif: sembunyikan `#searchForm` (L1004), `#searchSection` (L1030), dan card `#remoteQueue` (L1055); tampilkan `<section id="mixerView">` (status mic + actual buffer/latency, meter vertikal `peak_post`, indikator CLIP kecil dari `clip_pre >= -1 dBFS` dengan hold 1.2 detik, fader vertikal `0.0..=1.5`, tombol MUTE besar).
  - Pertahankan `#nowPlayingCard` (L1038) + kontrol `toggle-pause` (L1106) & `next` (L1112) tetap tampil di halaman Mixer.
- **Efisiensi SSE Meter:**
  - Buka `new EventSource("/api/audio/meter")` **hanya saat tab Mixer aktif**, dan tutup (`close()`) saat kembali ke tab Cari Lagu agar hemat baterai HP & 0 beban CPU di PC 4 GB saat idle.

---

## 9. Checklist Verifikasi & Pengukuran Binary (Agen VM / Windows)

Wajib dijalankan dan dilaporkan verbatim dalam tabel **The Proof** pada Fase 1A:

### 9.1 Pengukuran Ukuran Binary Release (Sebelum vs Sesudah)
Jalankan di Windows sebelum menambah `cpal`/`ringbuf` dan sesudah Fase 1A selesai:
```powershell
# Baseline (sebelum edit Cargo.toml)
cargo build --release --manifest-path src-tauri/Cargo.toml
(Get-Item src-tauri/target/release/sendana-karaoke.exe).Length

# Sesudah Fase 1A (setelah tambah cpal + ringbuf + audio.rs)
cargo build --release --manifest-path src-tauri/Cargo.toml
(Get-Item src-tauri/target/release/sendana-karaoke.exe).Length
```
Target budget: tetap menjaga installer lean (~4–5 MB); laporkan delta byte & persentase secara persis.

### 9.2 Unit & Contract Tests Wajib (Red → Restore → Green)
1. **`AudioConfig::sanitize`:** buffer size invalid (`999`, `0`) → `256`; valid (`128`, `256`, `512`) dipertahankan; `vocal_gain` out-of-range (`-0.5`, `5.0`, `NaN`, `Inf`) → clamp `0.0..=1.5` (non-finite → `1.0`).
2. **`soft_clip_vocal`:**
   - $|x| \le 0.75$ bit-exact (`soft_clip_vocal(0.5) == 0.5`, `soft_clip_vocal(-0.75) == -0.75`).
   - $|x| > 0.75$ halus dan monoton, tidak pernah melewati `0.89125` bahkan untuk input `±10.0` atau `±1000.0`.
   - `NaN` / `Inf` → `0.0`.
3. **`step_gain_ramp`:** transisi `0.0 -> 1.5` dan `1.5 -> 0.0` (mute) bergerak halus tanpa lompatan melebihi `max_step_per_sample`.
4. **`dc_block_sample`:** sinyal DC konstan (`+0.5`) meluruh mendekati `0.0`; subnormal/denormal (`1e-30`) di-flush ke `0.0`; zero `NaN`/`Inf`.
5. **`DriftController`:**
   - Fill di deadband (`0.25x..=1.5x`) → `None` (0 drop, 0 dup).
   - Fill `> 1.5x` → `Drop` 1 sample, lalu cooldown `64` sample menahan koreksi beruntun.
   - Fill `< 0.25x` → `Duplicate` 1 sample, lalu cooldown `64` sample.
6. **`clip_pre` threshold:** `0.89124` → `false`; `0.89125` (`-1 dBFS`) → `true`.
7. **Device Auto-Selection Order:** uji urutan prioritas (1) explicit config match → (2) OS default → (3) USB name fallback (menghindari webcam jika ada kandidat lain).
8. **Execution Gates:**
   - `cargo test --manifest-path src-tauri/Cargo.toml`
   - `cargo check --manifest-path src-tauri/Cargo.toml --all-targets`
   - `npm run gate`

