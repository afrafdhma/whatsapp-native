# WhatsApp Native (Rust + WebView2)

Wrapper desktop Windows ringan untuk [WhatsApp Web](https://web.whatsapp.com/) yang dibangun dengan **Rust**, **tao**, **wry**, dan **Microsoft Edge WebView2**.

Tampilan dan fitur WhatsApp Web dibiarkan **100% asli** tanpa perubahan UI, sambil menekan penggunaan RAM dan menjaga sesi login tetap tersimpan permanen.

## Fitur Utama

- **UI Asli 100%**: Memuat `https://web.whatsapp.com/` apa adanya tanpa injeksi CSS/JS atau toolbar tambahan.
- **Sesi Permanen (Anti-Logout)**:
  - Profil WebView2 disimpan permanen di `%LOCALAPPDATA%\WhatsAppNative\WebView2Data` (tidak di folder temp dan tidak dihapus saat ditutup).
  - **Single-instance lock** (`Local\WhatsAppNative_SingleInstance_v1`) mencegah dua proses berebut profil yang sama; membuka aplikasi kedua akan memunculkan jendela yang sudah berjalan.
  - Tombol **X (Close)** menyembunyikan jendela ke **system tray** agar sesi tetap login dan notifikasi tetap aktif.
  - Menu **Keluar** menutup WebView dengan rapi sehingga cookies/IndexedDB tersimpan ke disk.
  - User-Agent bawaan WebView2 tidak dimodifikasi sehingga dikenali stabil oleh WhatsApp Web.
- **Optimasi RAM & Ukuran Kecil**:
  - Ukuran binary release hanya **0,58 MB** (`opt-level = "z"`, `lto = true`, `codegen-units = 1`, `strip = true`, `panic = "abort"`).
  - Flag Chromium/WebView2 hemat memori (`--renderer-process-limit=1`, batas disk cache 64 MB, media cache 32 MB, `--js-flags=--max-old-space-size=256 --optimize-for-size`, menonaktifkan extensions, sync, translate, autofill, component update, dan background networking).
  - Pemangkasan working set otomatis (`EmptyWorkingSet`) khusus pada process tree aplikasi ini saat di-close ke tray, di-minimize, 10 detik setelah startup, dan setiap 45 detik saat tersembunyi.
- **System Tray Native Windows**:
  - **Buka WhatsApp**
  - **Bersihkan RAM Sekarang**
  - **Muat Ulang**
  - **Mulai saat Windows boot** (toggle registry `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` dengan `--minimized`)
  - **Keluar**
  - Tooltip menampilkan pemakaian RAM real-time (mis. `WhatsApp (89 MB)`).
- **Navigasi Aman**: Tautan di luar domain WhatsApp dibuka di browser default Windows agar tidak membuat popup WebView baru yang boros RAM.

## Hasil Pengukuran RAM Nyata

Diukur pada Windows 11/10 dengan WebView2 Runtime `159.0.4402.78`, mencakup seluruh process tree (`whatsapp-native.exe` + semua child `msedgewebview2.exe`):

| Mode | Total Working Set (RAM) | Private Bytes |
| --- | --- | --- |
| **Background / Tray** (`--minimized` / di-close ke tray) | **89,6 MB** | 374,8 MB |
| **Visible / Terbuka** (setelah load `web.whatsapp.com`) | **642,9 MB** | 455,5 MB |
| **Host Rust saja** | **0,8 MB** (tray) / **21,9 MB** (aktif) | ~3,8 MB |

> Catatan: Saat jendela terbuka aktif, engine Chromium WebView2 dan service worker `web.whatsapp.com` membutuhkan memori lebih besar agar fitur penuh (telepon, voice note, kamera, media, sticker, notifikasi) tetap berjalan normal. Saat di-minimize atau di-close ke system tray, Working Set turun di bawah **100 MB (89,6 MB)**.

## Cara Menggunakan (File Siap Pakai)

1. Unduh atau jalankan [`release/WhatsAppNative.exe`](release/WhatsAppNative.exe) (juga tersedia di halaman **Releases** GitHub).
2. Scan QR WhatsApp sekali saja.
3. Tutup jendela dengan tombol **X** untuk menyembunyikannya ke system tray tanpa logout.
4. Untuk auto-start saat PC menyala, klik kanan ikon WhatsApp di system tray lalu aktifkan **Mulai saat Windows boot**.

**Syarat Sistem:**
- Windows 10 / 11 (64-bit)
- Microsoft Edge WebView2 Runtime (umumnya sudah terpasang di Windows 10/11 terbaru)

## Struktur Folder

```text
whatsapp-native/
├── assets/
│   ├── icon.ico        # Icon multi-size Windows (16–256px)
│   ├── icon.png        # Pratinjau PNG 64x64
│   └── icon_64.rgba    # Raw RGBA yang di-embed ke binary
├── release/
│   └── WhatsAppNative.exe  # File siap pakai (0,58 MB)
├── src/
│   └── main.rs         # Host Rust + WebView2 + tray + RAM trimmer
├── build.rs            # Embed icon & metadata Windows
├── Cargo.toml
├── Cargo.lock
└── README.md
```

## Build dari Source

Pastikan toolchain Rust (`stable-x86_64-pc-windows-msvc`) sudah terpasang:

```powershell
cargo build --release
```

Hasil binary berada di `target\release\whatsapp-native.exe`.

## Reset Data / Logout Penuh

Jika ingin menghapus seluruh sesi login dan cache lokal, keluar lewat menu tray (**Keluar**), lalu hapus folder:

```text
%LOCALAPPDATA%\WhatsAppNative
```
