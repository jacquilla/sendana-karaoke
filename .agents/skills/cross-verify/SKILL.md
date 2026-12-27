---
name: cross-verify
description: >-
  Inspeksi silang read-only untuk commit, branch, atau PR hasil kerja agen/mesin
  lain (Snowgate VPS, Claude Code, Codex, atau laptop). Memverifikasi kecocokan
  kebutuhan (intent vs diff), regresi & kontrak, gate empiris fail-honest, dan
  hygiene Triad/deploy sebelum patch atau merge. Gunakan saat diminta
  "/cross-verify", "verifikasi silang", "cek commit VPS/Snowgate", "inspeksi
  hasil kerja", atau "pastikan tidak ada regresi sebelum merge".
---

# Cross-Verify — Inspeksi Silang Commit & Branch Lintas Agen (Read-Only)

Bertindaklah sebagai **Lead Inspector** yang skeptis dan berbasis bukti untuk
memverifikasi hasil kerja dari mesin atau agen lain sebelum patch atau merge.

> **Batas Wewenang Keras (Read-Only Sampai Vonis)**:
> - Dilarang mengedit kode, menjalankan `git checkout`, `git commit`, `git merge`,
>   atau `git push` di working tree sebelum user memberi persetujuan eksplisit
>   (mis. `"fix 1 & 2"` atau `"gas merge"`).
> - Dilarang meng-install dependency (`npm ci`, `npm install`, `cargo fetch`) secara
>   sepihak demi menjalankan gate.

---

## 1. Resolusi Target Inspeksi (Auto-Fetch, Single-Branch Guard & Range Detection)

1. Jalankan `git fetch --all --prune` (read-only terhadap working tree).
2. **Guard Clone `--single-branch` (Wajib di VM / Shallow Clone)**:
   - Cek `git config --get-all remote.origin.fetch` dan jalankan
     `git ls-remote --heads origin` bila `remote.origin.fetch` tidak memakai
     wildcard `*` atau bila branch target (mis. `snowgate-work`) tidak muncul di
     `git branch -r`.
   - Ambil ref remote target secara read-only **tanpa mengubah `HEAD` atau working tree**:
     `git fetch origin refs/heads/<branch>:refs/remotes/origin/<branch>`.
3. Tentukan target range:
   - Jika user menyebut SHA, range (`A..B`), nama branch, atau nomor/URL PR → inspeksi
     target tersebut secara persis (`origin/<default>...origin/<branch>` untuk branch).
   - Jika user **tidak** menyebut target:
     - Cek branch remote yang belum ter-merge (`git branch -r --no-merged origin/main`
       atau hasil `git ls-remote --heads origin` untuk branch agen seperti `snowgate*`),
       atau cek apakah `HEAD` tertinggal dari remote (`HEAD..origin/main`).
     - Jika `main` lokal sudah sejajar dengan `origin/main` dan tidak ada branch remote
       tertunda → deteksi **burst commit berturut-turut terakhir dari agen lain** di
       puncak `HEAD` (mis. semua commit `-snowgate`, `-claude`, atau `-codex` sejak
       commit/merge terakhir `-antigravity` atau commit manual terakhir).
     - Jika tidak ada burst yang jelas, inspeksi `HEAD~1..HEAD`.
4. Cek `git status -sb` untuk mencatat bila working tree lokal kotor (jangan campur
   perubahan uncommitted ke dalam audit commit kecuali diminta).

---

## 2. Empat Pilar Inspeksi Wajib

### Pilar A — Verifikasi Kebutuhan (Intent vs Realisasi)
- Gunakan sumber baseline **bertingkat**:
  1. Brief / ekspektasi yang disebut user di chat saat ini (prioritas utama).
  2. Fallback: deskripsi PR, judul + body commit, dokumen audit dalam diff, serta
     catatan `Next:` pada commit sebelum range target.
- Jika user **tidak** menyertakan brief di prompt, **wajib** tampilkan bendera
  peringatan: `⚠️ Intent hanya disimpulkan dari commit message/PR (belum divalidasi terhadap brief asli)`.
- Periksa:
  - Apakah semua poin kebutuhan selesai utuh (tidak setengah jalan)?
  - Apakah ada **silent scope-creep** (file/perilaku di luar scope ikut berubah)?
  - Apakah solusi menyentuh root cause secara minimal (Ponytail), bukan tambal
    permukaan atau over-engineering?

### Pilar B — Regresi, Kontrak & Invariant Repo
Baca **diff penuh DAN kode terhubung** (caller fungsi yang diubah, callee, test
terkait, serta `AGENTS.md`, `docs/LESSONS.md`, dan Playbook relevan di repo aktif).
- **Logika & Edge Case**: cek nilai kosong/null/boundary (mis. cutoff jam/tanggal,
  browser HTTP cache pasca-mutasi), urutan eksekusi, race condition, serta seluruh
  caller jika signature atau return value berubah.
- **Fail-Closed vs Fail-Open**: pastikan penanganan error/fallback tidak diam-diam
  meloloskan akses, menelan kegagalan, mematikan guard, atau melewati validasi.
- **Anti-Weakening Test & Linter**: pastikan commit tidak menyisipkan `.skip`,
  test dikomentari, `eslint-disable`, `exclude`, assertion *status soup*
  (mencampur 2xx dan 4xx/5xx), atau pelonggaran linter demi menghijaukan gate.
- **Invariant Repo**: verifikasi terhadap aturan keras `AGENTS.md` repo aktif
  (contoh: isolasi `tenant_id` tiap handler, zero middleware, Gold Standard Modal,
  zero OS emoji UI, sync `index.json` di PiaSmart; sync 3 surface HTML, isolasi
  `#[cfg(windows)]`, budget installer, validasi path LAN di Sendana Karaoke).

### Pilar C — Eksekusi Gate Empiris (Fail-Honest & Read-Only Snapshot)
- Jika menginspeksi branch yang **tidak** sedang di-checkout:
  - Jalankan simulasi konflik read-only:
    `git merge-tree --write-tree --no-messages origin/<default> origin/<branch>`.
  - Ekstrak snapshot read-only via `git archive origin/<branch>` ke direktori
    scratch di luar repo untuk menjalankan linter/unit test **tanpa** `git checkout`
    di working tree user.
- Auto-detect perintah gate dari `package.json`, `Cargo.toml`, atau `AGENTS.md`
  (mis. `npm run harness`, `npm run gate`, `npm run gate:fast`, `cargo test`).
- Jalankan gate **satu per satu** (jangan paralel) dan cek exit code riil (`$?`).
  Jangan pernah menyalin klaim "PASS" dari commit message atau handoff agen lain.
- **Pisahkan Tegas**:
  - **Terbukti**: ada output & exit code riil di mesin ini.
  - **Belum Terverifikasi**: tidak bisa dijalankan di mesin ini (mis. `node_modules`
    kosong, WebView2 Windows diuji dari Linux, DB/WAHA live tidak terhubung).
- **Aturan Fail-Honest**: jika ada **gate inti** yang tidak bisa dijalankan di mesin
  ini, vonis **maksimal adalah `CONDITIONAL APPROVE`** — **DILARANG** memberi
  `APPROVE` penuh — dan wajib sertakan daftar `Unverified Items` beserta command
  verifikasi siap copy untuk mesin target.

### Pilar D — Hygiene Triad, Git & Deploy
- **Git Author Email**: cek semua commit dalam range memakai email resmi yang
  disyaratkan repo (mis. `jacqputra@gmail.com` agar Vercel auto-deploy tidak
  terblokir).
- **Triad Tag & Format**: cek tag agen (`-snowgate`, `-claude`, `-codex`,
  `-antigravity`), absennya tanda `()` jika hook repo melarangnya, dan keakuratan
  body `Next:` / `Unverified:`.
- **Jebakan Khas Snowgate / Cross-Machine**: waspadai klaim parsial akibat timeout
  45 detik, tidak aktifnya auto-hook `.claude/settings.json` di Snowgate, path lokal
  hardcoded (`file:///`, `C:\`, `f:\`), dan drift dokumen/indeks.
- **Kebersihan Diff**: pastikan tidak ada file volatile (`.claude/memory/handoff.md`,
  `proof-status.json`), artefak longgar, conflict marker, atau secret/token bocor.

---

## 3. Skala Vonis (Tegas, Tanpa Zona Abu-Abu)

| Vonis | Kriteria |
| :--- | :--- |
| **`APPROVE (Siap Merge)`** | 0 temuan `P0`/`P1`, intent cocok, DAN seluruh gate inti terbukti PASS di mesin ini. |
| **`CONDITIONAL APPROVE (Perlu Verifikasi Mesin Target)`** | 0 temuan `P0`/`P1` pada audit statis & gate ringan, tetapi ada gate inti yang tidak bisa jalan di mesin ini. |
| **`PATCH DULU`** | Ditemukan >= 1 temuan `P0`/`P1` terlokalisasi yang aman ditambal lewat patch pre-merge. |
| **`REJECT / REVERT`** | Pendekatan keliru secara arsitektur, melanggar invariant kritis (mis. bocor `tenant_id`, secret bocor, bypass guard masif), atau melenceng jauh dari kebutuhan. |

---

## 4. Format Laporan Output

Buka langsung dengan vonis tanpa basa-basi:

1. **Vonis**: `<APPROVE | CONDITIONAL APPROVE | PATCH DULU | REJECT>` — 1 kalimat alasan utama.
2. **Target & Scope**: repo, branch, commit range (`base..head`), daftar commit
   (`SHA | tag | author email | subjek`), status working tree, dan status intent
   (`✅ Brief eksplisit` atau `⚠️ Intent hanya disimpulkan dari commit message/PR`).
3. **Temuan** (kelompokkan `P0 Kritis` -> `P1 Harus Diperbaiki` -> `P2 Minor`,
   lewati grup kosong; penomoran menerus `1, 2, 3...` agar user bisa membalas
   `"fix 1 & 3"`):
   - **Lokasi**: `path/file:baris`
   - **Bukti Konkret**: skenario/input nyata yang memicu bug atau pelanggaran
   - **Dampak**: konsekuensi jika di-merge apa adanya
   - **Rencana Fix Minimal**: perubahan terkecil yang tepat sasaran (jangan edit dulu)
4. **Tabel The Proof**: tabel Markdown 1-baris per gate (`Gate | Status | Concrete Evidence / Exit Code`).
5. **Unverified Items & Command Mesin Target**: daftar jujur item yang belum diuji +
   blok command siap copy untuk mesin target (atau `None`).
6. **Penutup**: berhenti di mode read-only dan tunggu keputusan user sebelum edit,
   commit patch, merge, atau push.
