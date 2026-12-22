# Job Hunter Dashboard (Rust + Gemini AI)

Aplikasi web lokal berbasis **Rust (`axum` + `tokio` + `reqwest`)** dan **Gemini API** untuk mencari, menyaring, memberi skor kecocokan lowongan kerja terhadap `master/master_profile.json`, serta menghasilkan paket **CV (ATS 1 Halaman & Corporate 2 Halaman berfoto) + Cover Letter PDF** secara otomatis dengan alur **Human-in-the-Loop (ACC oleh kamu sebelum submit)**.

## Cara Menjalankan

1. **Cara paling cepat:** klik ganda file `run_dashboard.bat` di folder `d:\job-hunter`.
2. **Atau lewat terminal:**
   ```powershell
   cd d:\job-hunter
   .\target\release\job-hunter.exe
   ```
3. Buka browser ke: **http://127.0.0.1:8080**

## Setup Awal (Sekali Saja)

1. Salin `master/master_profile.example.json` menjadi `master/master_profile.json` dan isi profil Anda (opsional: simpan pas foto 3x4 sebagai `master/photo.jpg` untuk CV Corporate).
2. Buka menu **Pengaturan (API Key)** di pojok kanan atas dashboard.
3. Masukkan **Gemini API Key** (bisa dibuat gratis di `https://aistudio.google.com/apikey`). Key ini sudah cukup untuk scoring, generate CV/Cover Letter, **dan** fitur **Cari Lowongan Otomatis (Gemini Google Search)** tanpa perlu SerpApi.
4. *(Opsional)* Tersedia juga sumber tambahan **Remotive** (gratis tanpa API key untuk kerja Remote), **JSearch (RapidAPI)**, dan **SerpApi**.
5. Klik **Simpan Pengaturan**.

## Fitur Utama

- **Input Manual Lowongan + 1-Klik Generate CV & Cover Letter:**
  - Klik **+ Tambah Lowongan** -> isi posisi, perusahaan, link, dan tempel deskripsi lowongan (JD).
  - Centang opsi **Langsung buatkan paket CV + Cover Letter (PDF)** dan pilih bahasa (ID, EN, atau Keduanya).
- **Ekstrak Banyak Lowongan dari Email Job Alert:**
  - Di modal **+ Tambah Lowongan**, pilih tab **Ekstrak Banyak dari Email / Halaman Job Alert** -> tempel isi email dari LinkedIn/JobStreet/Glints -> Gemini otomatis mengekstrak daftar lowongan, menghapus duplikat, dan memberi skor kecocokan.
- **Cari Lowongan Otomatis:**
  - Menarik lowongan terbaru via SerpApi (Google Jobs) atau JSearch (RapidAPI) berdasarkan target role kamu.
- **Alur Human-in-the-Loop (ACC):**
  - Review skor kecocokan, kekuatan, celah, dan tips interview.
  - Preview PDF langsung di browser, salin teks Cover Letter ringkas, lalu klik **ACC**, **Submitted**, **Interview**, **Offer**, atau **Skip**.
- **Integrasi Chat Antigravity:**
  - Tiap lowongan punya tombol **Salin Prompt untuk Chat Antigravity** jika kamu ingin paket CV + Cover Letter dibuatkan langsung lewat chat Antigravity.

## Deploy Online ke Vercel + Neon Postgres

Aplikasi ini mendukung mode cloud (HP & Laptop) lewat **`Dockerfile.vercel`** + **Neon Postgres** (penyimpanan lowongan, profil, pas foto, dan PDF tersimpan permanen di Postgres) + proteksi login password (`APP_PASSWORD`).

1. Import repo GitHub ini ke **Vercel** (Vercel otomatis mendeteksi `Dockerfile.vercel`).
2. Tambahkan integrasi **Neon Postgres** di Vercel Marketplace (`vercel install neon`) sehingga `DATABASE_URL` otomatis terpasang.
3. Tambahkan Environment Variables di Vercel Project Settings:
   - `APP_PASSWORD`: password pribadi kamu untuk login ke dashboard.
   - `GEMINI_API_KEY`: API key dari Google AI Studio.
   - `GEMINI_MODEL`: `gemini-4-hydrogen` (opsional, default sudah `gemini-4-hydrogen`).
4. Setelah live, buka URL Vercel -> login dengan `APP_PASSWORD` -> buka menu **Profil & Foto** untuk mengupload `master_profile.json` dan `photo.jpg` kamu ke Neon Postgres.

## Struktur Folder

```text
d:\job-hunter\
├── master\              # master_profile.json, photo.jpg, dan CV dasar
├── applications\        # Folder paket tiap lamaran (cv-id/, cv-en/, cover-letter/, templates-html/)
├── data\store.json      # Penyimpanan tracker lowongan & pengaturan lokal
├── src\                 # Kode sumber Rust backend
├── static\index.html    # Antarmuka Web Dashboard
└── run_dashboard.bat    # Launcher cepat
```
