# PRD: Vocal FX Bus, EQ Mic & Dynamic Wet Fader (`/fx`) — Fase 2

- **Status:** Final Locked (Terverifikasi terhadap `src-tauri/src/audio.rs` v2.8.0 — 2 preferensi ringan di §8 terkunci, siap dieksekusi)
- **Target Repo:** `sendana-karaoke` (`v2.8.0`+, melanjutkan fondasi Fase 1 `docs/prd/vocal-audio-mixer-v1.md`)
- **Target Hardware:** PC Windows RAM 4 GB, USB Soundcard → Mixer Fisik (FxSound tetap dipakai terpisah untuk polish musik YouTube)
- **Prinsip Desain:** Ponytail (0 crate baru, < 250 KB RAM, zero-alloc callback, 1 arsitektur terpadu dengan Fase 1, extensible untuk efek baru)

---

## 1. Latar Belakang, Scope & Invarian Keras

### 1.1 Scope Fase 2
- **Fokus 100% pada Jalur Vokal Mic (`src-tauri/src/audio.rs` + HTTP/Tauri + UI `/mixer` & `/fx`):** menambahkan **Preset Efek Vokal 1-Klik**, **EQ Mic (HPF + 3-Band Cytomic TPT SVF)**, **OBS-style Hysteresis Soft Noise Gate**, **Abbey Road Wet-Bus Filter**, **Sidechain Auto-Ducking FX**, dan **Parallel FX Bus** (`Dattorro Plate Reverb`, `Slapback Delay`, `Karaoke Echo`) yang dikendalikan lewat **1 Fader Wet Vertikal Dinamis**.
- **Di Luar Scope (Zero Touch):**
  - Jalur musik YouTube (`src-tauri/src/scripts.rs`), AdGuard, pitch shifter, dan perilaku halaman Cari Lagu **tidak boleh diubah sama sekali**.
  - Output musik tetap boleh melewati FxSound di Windows; agar vokal bebas *double-processing* & latency ekstra, `output_device` di `audio.json` diarahkan langsung ke USB Soundcard fisik.
  - **Sengaja Ditolak di Fase 2 (Ponytail & Anti-Feedback):** Vocal Compressor penuh / De-Esser (berisiko menaikkan bocoran speaker → *feedback/nging* di ruangan karaoke) serta Convolution Reverb / Auto-Tune (terlalu berat untuk PC RAM 4 GB).

### 1.2 Budget Dependency & Resource
- **0 crate baru** di `src-tauri/Cargo.toml` (seluruh DSP ditulis dalam Rust murni `f32`).
- **Budget RAM tambahan:** `< 250 KB` hingga `48 kHz` (`223.3 KB` @ 44.1 kHz, `243.0 KB` @ 48 kHz); pada `96 kHz` alokasi delay line diskalakan proporsional 2× menjadi `486.0 KB` (tetap `< 0.5 MB`, pre-allocated berdasarkan `sample_rate` aktual sebelum `stream.play()`).
- **Budget CPU tambahan:** `< 1%` dari 1 core @ 48 kHz.
- **Hard Real-Time Contract Fase 1 tetap berlaku mutlak:** di audio callback dilarang alokasi heap, mutex, logging, file I/O, dan `unwrap()`/`panic!`.

---

## 2. Arsitektur Signal Chain (Parallel FX Bus — Di dalam `make_output_callback`)

Seluruh DSP Fase 2 dijalankan di **`make_output_callback`** (bukan `make_input_callback`), sehingga:
1. `peak_pre` & `clip_pre` (`-1 dBFS`) di `make_input_callback` tetap murni sinyal mentah receiver setelah `dc_block_sample`.
2. Ring buffer `HeapRb<f32>` tetap **mono 1x** (hemat memori & zero perubahan pada `DriftController`).
3. Ekor Reverb/Echo tetap meluruh alami saat input underrun (`0.0`).

```text
Input 1 (Mono) -> [make_input_callback: DC Blocker ~20 Hz + peak_pre] -> HeapRb<f32>
  -> [make_output_callback]:
     1. Cytomic TPT SVF HPF (85/100 Hz) — potong sub-bass/rumble sebelum detector gate
     2. OBS Hysteresis Soft Noise Gate (Open -42 dBFS / Close -50 dBFS, Hold 180 ms, Soft Floor -12 dB, default OFF)
     3. Cytomic TPT SVF 3-Band Vocal EQ (Low 180 Hz | Mid 3.0 kHz | High 9.0 kHz)
     4. Anti-Ghost Mute Gate: fx_in = eq_out * mute_send_gain * bypass_gain [putus send saat MUTE MIC aktif]
     ├─► Dry Path (Mixxx Dry+Wet Additive Send — suara kering 100% konstan, L = R) ─────────┐
     └─► Parallel FX Bus -> Abbey Road Band-Limit Filter (HPF 350 Hz + LPF 8.5 kHz)         │
           • Slot 1: Dattorro Plate Reverb (unmodulated, Pre-Delay 20 ms, Stereo Taps L≠R)  │
           • Slot 2: Slapback Delay (80–160 ms, linear fractional interp, fb <= 0.15)       │
           • Slot 3: Karaoke Echo (180–350 ms, linear fractional interp, fb <= 0.45 + LPF)  │
           • [Extensible Slot N untuk v3: Doubler / Chorus]                                 │
           -> Sum Wet (L, R) × Per-Sample Wet Ramp (12 ms) × Sidechain Auto-Ducking (-4 dB) │
           -> Wet-Return Soft Limiter (plafon 0.65 / ~-3.7 dBFS sebelum campur ke Dry)      │
           -> Graceful FX Bypass (MC mode, ramp 50 ms + cut send) ──────────────────────────┘
     5. Sum (Dry + Wet_L, Dry + Wet_R) × Vocal Master Fader (0.0..=1.5) × Vocal Mute Ramp (12 ms)
     6. Soft Clip Ceiling per-channel: y_l = soft_clip_vocal(out_l), y_r = soft_clip_vocal(out_r)
     7. peak_post = max(|y_l|, |y_r|) -> Stereo Output (L, R; fallback mono jika ch == 1)
```

---

## 3. Spesifikasi DSP & Guardrail Kritis (Hasil Audit `audio.rs` v2.8.0)

### 3.1 OBS-Style Hysteresis Soft Noise Gate
- **Dual-Threshold Hysteresis:** `open_threshold = -42 dBFS` (`~0.00794`), `close_threshold = -50 dBFS` (`~0.00316`) — mencegah gate *chattering* saat bocoran musik ruangan berada dekat ambang.
- **Timing:** `attack = 5 ms`, `hold = 180 ms` (menjaga ujung suku kata tidak terpotong), `release = 120 ms`.
- **Soft Floor:** `-12 dB` (`gain = 0.25`), bukan hard mute `0.0`.
- **Default State (Locked):** **OFF** (`noise_gate_enabled: false`), agar sinyal vokal awal tetap natural; dapat diaktifkan manual lewat toggle `Noise Gate` di tab `Efek` bila ruangan bising/bocor.

### 3.2 Cytomic TPT SVF (HPF + 3-Band Vocal EQ)
- Menggunakan **2-Pole Trapezoidal State Variable Filter (Cytomic TPT SVF)** menggantikan Direct Form II Biquad agar **100% stabil dan bebas klik/overshoot** saat koefisien diubah secara real-time (geser slider EQ live atau tekan Preset 1-klik) dengan presisi `f32` tinggi di frekuensi rendah.
- **Bands & Batas Anti-Feedback:**
  - **HPF:** 2nd-order (`85 Hz` default, `100 Hz` di preset MC), toggle `hpf_enabled`.
  - **Low Shelf (`180 Hz`):** `-9.0 dB` s/d `+6.0 dB`.
  - **Mid Peaking (`3000 Hz`, Q = `1.0`):** `-9.0 dB` s/d `+6.0 dB`.
  - **High Shelf (`9000 Hz`):** `-9.0 dB` s/d `+6.0 dB`.

### 3.3 Abbey Road Wet-Bus Filter
- Dipasang **khusus di pintu masuk FX Send Bus** (sebelum Reverb/Delay/Echo, tidak menyentuh Dry Path):
  - **HPF `350 Hz`** (menghilangkan bass keruh/mendem dari ekor gema).
  - **LPF `8.5 kHz`** (menghilangkan desis tajam huruf "S/C" pada ekor gema).

### 3.4 Tiga Slot Efek Bawaan & Sample-Rate Scaling Wajib
- **Aturan Alokasi Kritis:** Seluruh delay line **wajib dihitung dinamis berdasarkan `sample_rate` aktual** (`sample_rate.clamp(8000, 192_000)`) saat `make_output_callback` dibuat (pre-allocated sebelum `stream.play()`), dengan indeks modular/bitmask yang **mustahil panic/out-of-bounds**.
- **Slot 1 — Dattorro Plate Reverb (Unmodulated, Ponytail Lock):**
  - Pre-Delay **`20 ms`** (memisahkan konsonan kering penyanyi dari ekor reverb agar vokal tetap tajam di depan musik).
  - 4 cascaded allpass input diffusers + 2 cross-coupled tank + damping LPF + multi-tap stereo output **`L ≠ R`** (memberi ruang stereo alami dari mic mono!).
  - Panjang delay line asli Jon Dattorro (`29,761 Hz`) **wajib diskalakan** proporsional ke `sample_rate` aktual: `((base * sample_rate) / 29_761).max(1)`.
  - Tanpa LFO modulation di Fase 2 (2x lebih ringan CPU, nol risiko *pitch wobble* pada vokal).
  - Parameter: `reverb_wet` (`0.0..=0.55`, UI `0%..=100%`), `reverb_room` (`0.2..=0.9`), `reverb_damping` (`0.1..=0.8`).
- **Slot 2 — Slapback Delay (Pop / Rock):**
  - Buffer pre-allocated maks `200 ms`, **Linear Fractional Delay Interpolation** + smoothing pada `delay_time_ms` (anti-*zipper* saat digeser live).
  - Parameter: `delay_wet` (`0.0..=0.45`, UI `0%..=100%`), `delay_time_ms` (`80..=160 ms`), `delay_feedback` (`0.0..=0.15`).
- **Slot 3 — Karaoke Echo (Dangdut / Ballad):**
  - Buffer pre-allocated maks `400 ms`, **Linear Fractional Delay Interpolation** + smoothing pada `echo_time_ms` + 1-pole LPF (~3.5 kHz) di jalur feedback.
  - Parameter: `echo_wet` (`0.0..=0.45`, UI `0%..=100%`), `echo_time_ms` (`180..=350 ms`), `echo_feedback` (**dikunci keras `0.0..=0.45`**, anti-*runaway oscillation*).

### 3.5 Sidechain Auto-Ducking, Mixxx `Dry+Wet` Send & Anti-Ghost Mute
- **Mixxx `Dry+Wet` Additive Send:** Sinyal kering vokal tetap `100%` konstan (`1.0`); fader vertikal Wet hanya menambah porsi Wet Bus di atas Dry (suara penyanyi tidak pernah tenggelam saat Reverb dinaikkan).
- **Sidechain Auto-Ducking (`auto_duck_enabled`, default `true`):** Envelope follower dari sinyal kering (`attack ~20 ms`, `release ~90 ms`) menekan Wet Bus secara lembut hingga `-4 dB` (`~0.63`) saat penyanyi aktif melafalkan lirik, lalu mekar penuh saat jeda/ujung kalimat.
- **Anti-Ghost Mute:** Saat `vocal_mute == true`, input ke FX Send Bus ikut di-ramp ke `0.0` agar tank Reverb/Echo tidak menampung suara selama di-mute.
- **Graceful MC Bypass (`fx_bypass`):** Memutus FX Send + ramp halus `50 ms` pada Wet Return ke `0.0` (bebas bunyi klik/potong kasar).
- **Lock-Free Atomic Sync (Seqlock):** Seluruh field FX di `AudioControl` memakai `AtomicU32`/`AtomicBool` + single-writer seqlock `fx_version: AtomicU64` (ganjil = writer aktif, genap = snapshot konsisten). Callback memakai `try_load_fx_params()` non-blocking (skip 1 blok bila sedang ditulis, nol spin-wait & nol torn snapshot). Anti-denormal flush-to-zero (`|v| < 1e-15 -> 0.0`) di seluruh state filter & delay.
- **Wet-Return Soft Ceiling:** Total wet return sebelum dicampur ke dry melewati rational soft limiter (`knee 0.45`, plafon `0.65` / `~-3.7 dBFS`) agar kombinasi Reverb + Delay + Echo tidak mendorong vokal kering masuk ke clipping.

### 3.6 Catatan Audit Sampingan pada `audio.rs` v2.8.0 (L570)
- Di `src-tauri/src/audio.rs` L570, `err_callback` saat ini mengabaikan `cpal::ErrorKind::DeviceChanged`. Jika saat tes fisik hot-unplug USB di Windows status tidak otomatis berubah ke `"Mic tidak terhubung"`, evaluasi penanganan `DeviceChanged` di L570 sekalian pada Fase 2A-1.

---

## 4. Konfigurasi (`audio.json`) & Preset Vokal 1-Klik

Tambahkan field `fx: VocalFxConfig` dengan `#[serde(default)]` pada `AudioConfig` (100% backward-compatible dengan `audio.json` v2.8.0):

```json
{
  "fx": {
    "preset": "studio",
    "fx_bypass": false,
    "auto_duck_enabled": true,
    "noise_gate_enabled": false,
    "hpf_enabled": true,
    "hpf_hz": 85,
    "eq_low_db": 1.0,
    "eq_mid_db": 1.5,
    "eq_high_db": 2.0,
    "reverb_wet": 0.22,
    "reverb_room": 0.55,
    "reverb_damping": 0.45,
    "delay_wet": 0.0,
    "delay_time_ms": 115,
    "delay_feedback": 0.10,
    "echo_wet": 0.08,
    "echo_time_ms": 210,
    "echo_feedback": 0.22
  }
}
```

### Tabel 4 Preset Bawaan (+ `custom`)
| Preset | HPF | Low | Mid | High | Reverb Wet | Delay Wet | Echo Wet | Auto-Duck | Catatan |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :--- |
| **`mc`** | 100 Hz | `-1.0 dB` | `+1.5 dB` | `0.0 dB` | `0.00` | `0.00` | `0.00` | OFF | Kering, jernih untuk bicara/MC (`fx_bypass: true`) |
| **`studio`** *(Default)* | 85 Hz | `+1.0 dB` | `+1.5 dB` | `+2.0 dB` | `0.22` | `0.00` | `0.08` | ON | Pop & ballad umum, vokal empuk & jelas |
| **`hall`** | 85 Hz | `+1.5 dB` | `+2.0 dB` | `+1.5 dB` | `0.34` | `0.00` | `0.18` | ON | Dangdut & panggung lebar (echo 250 ms, fb 0.30) |
| **`warm`** | 80 Hz | `+2.5 dB` | `-1.5 dB` | `-1.0 dB` | `0.25` | `0.10` | `0.06` | ON | Meredam suara tajam/cempreng, tambah body |

---

## 5. Kontrak API HTTP, SSE Sync & Tauri Commands

### 5.1 HTTP Routes (`src-tauri/src/server.rs`)
- **`GET /fx`**: serve `remote.html` (SPA route sejajar dengan `/` dan `/mixer`).
- **`GET /api/audio/fx`**: mengembalikan `VocalFxConfig` live (dengan `attach_cors_pna` untuk `ALLOWED_APP_ORIGINS`).
- **`POST /api/audio/fx`**:
  - Menerima partial update JSON (`preset`, `fx_bypass`, `auto_duck_enabled`, `noise_gate_enabled`, `hpf_enabled`, `eq_*`, `reverb_*`, `delay_*`, `echo_*`). Catatan: `selected_slot` (`reverb`/`delay`/`echo`) adalah state UI lokal per perangkat (bukan bagian dari `VocalFxConfig` / `audio.json`).
  - Validasi ketat: tolak `{}` kosong, `NaN`/`Inf`, nilai di luar batas aman, atau `preset` tak dikenal dengan **exact `400 BAD_REQUEST`**.
  - Jika `preset` dikirim (`mc`/`studio`/`hall`/`warm`), terapkan seluruh nilai preset tersebut; jika parameter manual diubah, otomatis set `preset = "custom"`.
  - Update atomic lock-free instan (tanpa tulis disk pada setiap drag fader; simpan ke `audio.json` saat ganti preset atau debounced/eksplisit).
  - Broadcast state `fx` terbaru lewat `sse_tx` (`/api/events` yang sudah ada) agar semua HP & Controller PC langsung sinkron tanpa channel SSE baru.

### 5.2 Tauri Commands (`src-tauri/src/main.rs`)
- `get_vocal_fx` — membaca `VocalFxConfig` live.
- `set_vocal_fx` — update partial/preset dari Controller PC (memakai sanitizer & broadcaster yang sama dengan HTTP `POST /api/audio/fx`).

---

## 6. Desain UI/UX (1 Arsitektur, Menyesuaikan Layar HP vs PC)

### 6.1 Mobile Remote HP (`public/remote.html`) — 3 Tab Sejajar
1. **`Cari Lagu`** (`/`) — tidak berubah sama sekali.
2. **`Mixer`** (`/mixer`) — tetap fokus & bersih: status mic, meter + CLIP, fader vertikal **VOCAL**, tombol **MUTE MIC** besar, + 1 pill indikator preset aktif (tap → lompat ke tab `Efek`) + Mini Player.
3. **`Efek`** (`/fx`) — tab khusus Preset, Dynamic Wet Fader, & EQ Mic:
   - **Bar Preset 1-Klik:** `MC` · `Studio` · `Hall` · `Warm`.
   - **Chip Selector Slot Efek:** `[ Reverb 40% ]` · `[ Delay 0% ]` · `[ Echo 18% ]` (titik hijau menyala bila wet > 0%).
   - **Area Utama (2 Kolom):**
     - **Kiri:** **1 Fader Vertikal Besar `WET`** (`0%..=100%` UI dipetakan ke plafon aman DSP, `touch-action: none`, throttle 40 ms + final send saat release) yang dinamis mengikuti chip terpilih (label otomatis: `REVERB WET`, `DELAY WET`, atau `ECHO WET`) + tombol besar **`FX BYPASS (MC)`**.
     - **Kanan:** 2 slider parameter karakter khusus slot terpilih (`Room` & `Damping` untuk Reverb; `Time ms` & `Feedback` untuk Delay/Echo) + toggle `Auto-Duck FX`.
   - **Card EQ Mic (di bawahnya):** Toggle `HPF 85 Hz` + toggle `Noise Gate` + 3 slider horizontal `Low` · `Mid` · `High` (`-9..=+6 dB`).
   - **Bawah:** Persistent Mini Player (`#nowPlayingCard` + `toggle-pause` + `next`).
   - **Efisiensi SSE:** `EventSource("/api/audio/meter")` tetap **hanya aktif di tab `/mixer`** (ditutup di `/fx` dan `/`).

### 6.2 Controller PC (`ui/controller.html`) — 3 Tab Sejajar *(Locked)*
- Header panel kiri menggunakan **3 tab (`Cari Lagu` | `Mixer` | `Efek`)** sejajar dengan Mobile Remote HP, dengan `syncBrowseBounds()` tetap memakai kondisi `appSettingsOpen || activeView !== "search"` (browser YouTube hanya muncul di tab `Cari Lagu`).
- **Tab `Cari Lagu`:** tidak berubah sama sekali.
- **Tab `Mixer` (`#mixerPane`):** tetap fokus & bersih seperti Fase 1 — status mic, meter + CLIP, fader vertikal **VOCAL**, tombol **MUTE MIC** besar, + 1 pill indikator preset aktif (klik → lompat ke tab `Efek`).
- **Tab `Efek` (`#fxPane`):** memanfaatkan lebar desktop untuk **Bar Preset 1-Klik (`MC` · `Studio` · `Hall` · `Warm`)**, **Chip Selector `[Reverb | Delay | Echo]`**, **1 Fader Vertikal Besar `FX WET`** + tombol besar **`FX BYPASS (MC)`**, parameter slot terpilih + toggle `Auto-Duck FX`, serta **Card EQ Mic** (`HPF 85 Hz`, toggle `Noise Gate` default OFF, 3 slider `Low` · `Mid` · `High`).
- **Efisiensi SSE:** `EventSource("/api/audio/meter")` tetap hanya aktif saat tab `Mixer` terbuka (ditutup di `Cari Lagu` dan `Efek`).
- Panel kanan utama (`#nowPlayingCard` + `#pauseBtn` + `#nextBtn`) tetap tampil permanen di semua tab.

---

## 7. Rencana Sub-Fase & Verifikasi (Red → Restore → Green)

- **Fase 2A-1 (Config, Atomic Sync & Pre-FX Vocal Tone — `audio.rs`):**
  - `VocalFxConfig` (`#[serde(default)]` di `AudioConfig`, 100% backward-compatible `audio.json` v2.8.0), `VocalFxConfig::sanitize`, 4 preset bawaan (`mc`, `studio`, `hall`, `warm`), dan lock-free atomic sync (`fx_version: AtomicU64` Release/Acquire) + anti-denormal flush-to-zero.
  - **OBS Hysteresis Soft Noise Gate** (default OFF) + **Cytomic TPT SVF** (HPF `85/100 Hz` + 3-Band Vocal EQ) di `make_output_callback` (jalur dry), plus evaluasi `cpal::ErrorKind::DeviceChanged` di `audio.rs` L570.
  - **Unit Tests Wajib:** backward-compat `audio.json` v2.8.0 & `sanitize` bounds, stabilitas 10.000 sample (zero `NaN`/`Inf`, bounded output), Cytomic SVF step modulation tanpa overshoot/blow-up, OBS gate hysteresis tidak *chattering* (termasuk bypass saat default OFF), serta ceiling `-1 dBFS` tetap ketat.
- **Fase 2A-2 (Parallel FX Bus, Stereo Spatial FX & Auto-Ducking — `audio.rs`):**
  - **Abbey Road Wet-Bus Filter** (`HPF 350 Hz` + `LPF 8.5 kHz`), **Dattorro Plate Reverb** (unmodulated, Pre-Delay `20 ms`, scaled ke `sample_rate` aktual, stereo taps `L ≠ R`), **Slapback Delay** (`80–160 ms`, linear fractional interp), **Karaoke Echo** (`180–350 ms`, linear fractional interp + LPF feedback `<= 0.45`).
  - **Mixxx `Dry+Wet` Additive Send**, **Sidechain Auto-Ducking (`-4 dB`)**, **Anti-Ghost Mute Gate**, **Graceful MC Bypass (`50 ms` ramp)**, dan stereo soft clip per-channel (`L, R`).
  - **Unit Tests Wajib:** scaling delay line pada `44100`/`48000`/`96000` Hz tanpa panic/OOB, stabilitas 10.000 sample full chain (zero `NaN`/`Inf`, bounded output), anti-ghost mute saat unmute, stereo decorrelation `L != R` pada Dattorro, auto-ducking & graceful bypass ramp tanpa klik, serta ceiling `-1 dBFS` tetap ketat.
- **Fase 2B (API HTTP + SSE Sync + Tauri Commands — `server.rs`, `main.rs`):**
  - `GET /fx`, `GET/POST /api/audio/fx`, `get_vocal_fx`/`set_vocal_fx`, broadcast sync lewat `/api/events`, strict contract tests (`400 BAD_REQUEST` untuk `{}`/`NaN`/out-of-range/unknown preset) + CI `windows-latest` HIJAU.
- **Fase 2C (UI `/fx` Remote HP + Controller PC 3 Tab + `gate.mjs` guard):**
  - Implementasi UI + guard baru di `scripts/gate.mjs` + `npm run gate` & CI `windows-latest` HIJAU.

---

## 8. Keputusan Preferensi Terkunci (Locked)
1. **Soft Noise Gate (`-42 / -50 dBFS`, Hold `180 ms`, floor `-12 dB`):** **LOCKED → Default OFF** (`noise_gate_enabled: false`, toggle manual tersedia di tab `Efek`).
2. **Layout Controller PC:** **LOCKED → 3 Tab Terpisah (`Cari Lagu | Mixer | Efek`)** sejajar dengan Mobile Remote HP (`syncBrowseBounds()` menyembunyikan browser saat `activeView !== "search"`).
