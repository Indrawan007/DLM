# Arsitektur DLM

Dokumen ini menjelaskan bagaimana potongan-potongan DLM saling terhubung,
keputusan rancangan yang melatarinya, dan di mana menyentuh kode ketika ingin
mengubah perilaku tertentu.

---

## 1. Peta modul

```
src/
├── main.rs         Entry point, VERSION (env!("CARGO_PKG_VERSION")), --version/-V
├── instance.rs     Kunci satu-instance (flock ~/.config/dlm/dlm.lock)
├── perms.rs        Izin owner-only untuk ~/.config/dlm, dlm.db, dan config.toml
├── screen.rs       Layar penuh + raw mode, dipulihkan saat keluar, error, atau panic
├── app.rs          Loop TUI, mesin status DownloadTask, antrian & slot, deduplikasi URL,
│                   pembersihan sisa part/segmen, penyimpanan cookie in-memory
├── download.rs     Downloader HTTP (HEAD/GET probe, chunked Range + single-stream,
│                   retry backoff, atomic merge, native HLS segment downloader),
│                   RateLimiter global
├── headers.rs      Cookie terikat origin + clean_user_agent (header kontekstual
│                   dari browser; murni, tanpa jaringan/disk)
├── filename.rs     FilenameHint + sanitize/truncate/extract_filename +
│                   content_disposition_filename (penamaan berkas aman; murni)
├── stream.rs       Parser M3U8 (master & media playlist), pemilihan variant + batas
│                   bitrate, #EXT-X-BYTERANGE, #EXT-X-MAP, #EXT-X-KEY, penolakan
│                   DASH/SAMPLE-AES/audio terpisah
├── aes.rs          Implementasi AES-128-CBC + PKCS#7 murni Rust (streaming decryptor
│                   untuk segmen HLS terenkripsi, diuji terhadap FIPS-197 / SP 800-38A)
├── server.rs       Unix domain socket server ($XDG_RUNTIME_DIR / ~/.cache, discovery
│                   ~/.config/dlm/socket.path), parser JSON/URL berbatas 64 KiB
├── db.rs           SQLite ~/.config/dlm/dlm.db (15 kolom, migrasi ALTER TABLE otomatis,
│                   zero cookie di disk)
├── config.rs       ~/.config/dlm/config.toml, sanitize(), pemulihan TOML rusak ke
│                   config.toml.invalid, deteksi kunci tak dikenal (unknown_keys)
├── ui.rs           Renderer Ratatui (fit_width CJK/emoji, detail HLS, dialog + overlay
│                   fit_lines & centered_rect aman terhadap terminal sempit/pendek)
├── stats.rs        Agregasi statistik unduhan dari SQLite
├── theme.rs        Parser warna tema (nama, #RRGGBB, Rgb(r,g,b))
├── diag.rs         Ring-buffer log diagnostik (80 baris × 300 char) pengganti stderr
├── clipboard.rs    Monitor clipboard Wayland (wl-paste --watch) dengan supervisor
└── notify.rs       Notifikasi desktop (notify-rust)

browser/
├── dlm-host.py     Native Messaging host (Python 3 stdlib): framing 4-byte LE, validasi
│                   url/referer/cookie/filename_hint/max_bandwidth, handler ping
├── install.sh      Pemasang native host & manifest Chrome/Chromium/Firefox
└── extension/
    ├── manifest.json / manifest.firefox.json   MV3 & MV2 (hak + script dijaga sejajar)
    ├── background.js   One-click takeover (downloads.onCreated), menu klik kanan,
    │                   penerus pesan dlm-video, pengambil cookie HttpOnly
    ├── content.js      Detektor <video> berkas langsung + tombol overlay Shadow DOM
    ├── sniffer.js      Pengendus pasif webRequest.onResponseStarted untuk HLS/DASH/media
    │                   (state di chrome.storage.session, tidak pernah ke disk)
    └── popup.{html,js} Panel toolbar: status ping DLM, sakelar takeover, video halaman,
                        media jaringan + pemilih kualitas HLS, pengecualian situs
```

---

## 2. Model runtime: satu loop, banyak aktor

`App::run()` memegang terminal dalam raw mode + alternate screen dan menjalankan
satu loop non-blocking (~30 ms poll):

```
  keyboard / paste ──┐
  clipboard_rx     ──┼─▶ App (single owner atas Vec<DownloadTask>, DB, cookies)
  socket_rx        ──┤      │
  event_rx         ──┘      ├─▶ tokio::spawn(probe)    + spawn_exit_guard → WorkerExited
                            └─▶ tokio::spawn(download) + spawn_exit_guard → WorkerExited
```

Keuntungan model ini:
- **Tidak ada `Arc<Mutex<Task>>`.** Hanya `App` yang mengubah `self.tasks` dan
  `self.db`. Worker mengirim `DownloadEvent` lewat channel `mpsc` dan
  menerima sinyal berhenti lewat `CancellationToken`.
- **Satu pool slot `max_concurrent`.** Baik `Probing` (yang sudah dimulai),
  `Downloading`, maupun `Merging` dihitung `DownloadTask::occupies_slot()`.
  Task baru selalu masuk `Probing` dan hanya di-spawn lewat `fill_probe_queue()`
  bila slot tersedia.
- **Penjaga worker (`spawn_exit_guard`).** Setiap worker probe/download
  dibungkus pengawas yang **selalu** mengirim `DownloadEvent::WorkerExited`
  ketika task selesai — normal maupun panic — sehingga slot konkurensi tidak
  pernah macet selamanya.

---

## 3. Siklus hidup satu unduhan

```
  Probing ──(ProbeFailed)──▶ Error
     │
  (Probed)
     ├── slot penuh ──▶ Queued ──(slot bebas)──┐
     └── slot ada ─────────────────────────────▼
                                          Downloading ──(pause [p])──▶ Paused
                                               │                          │
                                     (semua chunk/segmen lengkap)    ([p] lagi)
                                               ▼                          │
                                            Merging ◀─────────────────────┘
                                               │
                                          (Completed)
                                               ▼
                                           Completed
```

### Berkas biasa (HTTP Range / single-stream)
1. **Probe** (`Downloader::probe`): kirim `HEAD` (fallback `GET Range: bytes=0-0`),
   tentukan nama berkas (`Content-Disposition` > `FilenameHint` > URL), ukuran,
   dukungan Range, serta URL final hasil redirect.
2. **Multi-chunk / Single-stream**: jika server mendukung Range dan ukuran
   mencukupi (`>= 256 KiB`), berkas dibagi `num_chunks` (1..=32) dan seluruh
   worker menulis langsung ke offset masing-masing pada satu berkas sementara
   `<nama>.dlm-part` (`pwrite` / `FileExt::write_all_at` di Unix dengan pipa
   double-buffer adaptif 256 KiB..2 MiB per worker; single-stream `>= 4 MiB`
   memakai buffer 1 MiB). Operasi koordinator berjalan `O(1)` dengan satu
   akuisisi mutex per paket TCP. Worker yang selesai lebih dulu mencuri separuh sisa
   terbesar dari segmen aktif (work stealing, minimal sisa 1 MiB, maks 128
   segmen). Peta dan offset `flushed` disimpan atomik di sidecar
   `<nama>.dlm-chunks` (`dlm-pwrite-v1`), di-throttle 1 dtk dan dipaksa pada
   init/split/retry/jeda/batal. Sisa `.part.N` lama (v0.21.0 ke bawah)
   dimigrasikan satu kali ke `.dlm-part`. Setelah semua segmen `Done` dan
   kontigu, berkas di-`fsync` lalu di-`rename` atomik ke nama akhir (tanpa
   fase salin/merge 2×). Versi berkas di server (`ETag`, `Last-Modified`,
   ukuran) disimpan di `<nama>.dlm-remote` dan dicocokkan dengan setiap jawaban.
   Kalau berganti, part file dibuang: isi baru berukuran sama diulang otomatis
   (paling banyak dua kali, yang terakhir satu koneksi), ukuran yang berbeda
   berakhir sebagai error yang bisa diulang dengan `[r]`.
3. **Retry otomatis**: kegagalan sementara (jaringan putus, `429`, `5xx`)
   ditangani per chunk dengan rollback `claimed` ke `flushed` lalu backoff
   ber-jitter (`Retry-After` dihormati) sambil menyambung dari byte terakhir.

### Stream HLS (native, tanpa ffmpeg)
1. Saat probe mendeteksi manifest HLS (`.m3u8` / `Content-Type` MPEGURL),
   `src/stream.rs` membaca master playlist (memilih variant terbaik yang tidak
   melewati `max_bandwidth` jika disetel user, mengutamakan `AVERAGE-BANDWIDTH`
   bila seragam), lalu mengurai media playlist (`#EXTINF`, `#EXT-X-BYTERANGE`,
   `#EXT-X-MAP`, `#EXT-X-KEY`, `#EXT-X-MEDIA-SEQUENCE`).
2. Segmen diunduh paralel selebar `num_chunks` ke direktori kerja tersembunyi
   `.<nama>.segments/` (`stream_work_dir`). Setiap segmen ditulis ke berkas
   sementara lalu di-`fsync` + `rename` sehingga pause/retry melanjutkan per
   segmen. Daftar segmen tidak dipersisten, jadi stream yang dilanjutkan
   sesudah restart di-probe ulang dulu (`needs_stream_probe`) dengan nama berkas
   yang dipertahankan. Nama segmen VOD adalah indeksnya (`seg-00012`); segmen
   live memakai nomor urut siaran plus sidik jari URL (`live_file_name`), karena
   indeks bergeser setiap kali playlist-nya maju. Manifest di atas
   `MAX_MANIFEST_BYTES` (8 MiB) ditolak, tidak pernah dipotong.
3. Jika manifest memakai `METHOD=AES-128`, kunci 16-byte diambil sekali per URI
   (dengan `Referer` dan `Cookie` origin yang sama), dan segmen didekripsi
   sambil mengalir oleh `src/aes.rs` (hanya menahan <= 15 byte sisa blok + IV)
   sehingga segmen di disk selalu plaintext.
4. Penggabungan tetap mengikuti urutan playlist (init segment `#EXT-X-MAP` di
   depan untuk fMP4 → `.mp4`, atau concat MPEG-TS → `.ts`), atomik lewat
   `.merge-tmp`. Kalau playlist punya beberapa `#EXT-X-MAP`, header bagian
   terpanjang ditaruh paling depan dan sisanya di depan segmennya masing-masing
   (`init_segment` dan `init_changes`).

---

## 4. Pembatas bandwidth global

Satu `Arc<RateLimiter>` (token bucket) dibagi seluruh worker — baik unduhan
berkas multi-chunk maupun jendela segmen paralel HLS (dan pengambilan kunci
AES-128). Artinya `bandwidth_limit_mbps` benar-benar membatasi **total** lalu
lintas DLM, bukan dikalikan per-task atau per-chunk. Konversi satuan memakai
desimal standar jaringan (`1 Mbps = 125_000 B/s`).

---

## 5. Persistensi

- **Konfigurasi** (`~/.config/dlm/config.toml`): nilai tak aman dikoreksi
  `Config::sanitize()` dan disimpan ulang. TOML yang rusak disalin ke
  `config.toml.invalid`, dicatat ke stderr + log `[l]`, lalu diganti default.
  Kunci yang salah ketik dilaporkan lewat `unknown_keys()` ke log `[l]`.
- **Database** (`~/.config/dlm/dlm.db`): tabel `downloads` (15 kolom: `id`,
  `url`, `filename`, `total_size`, `downloaded`, `status`, `num_chunks`,
  `accept_ranges`, `created_at`, `error_msg`, `referer`, `kind`,
  `manifest_url`, `duration_secs`, `max_bandwidth`). Skema lama dimigrasi
  otomatis lewat `ALTER TABLE`. Saat startup, status aktif (`downloading`,
  `merging`, `probing`) berubah menjadi `queued` agar otomatis dilanjutkan,
  sedangkan `paused` tetap `paused`.
- **Cookie tidak pernah ditulis ke disk.** `App::cookies` adalah `HashMap` di
  memori saja; entri dihapus saat task `Completed` atau dihapus user (tetap
  disimpan saat `Error` untuk `[r]` retry).

---

## 6. Integrasi browser: rantai empat lapis

```
  [Browser]
    ├── downloads.onCreated (takeover one-click) ──┐
    ├── contextMenus ("Download with DLM")       ──┼─▶ background.js
    ├── content.js (tombol overlay <video>)      ──┤      │
    └── popup.js (panel stream + kualitas HLS)   ──┘      │ sendNativeMessage
                                                          ▼
                                                    dlm-host.py (stdio 4-byte LE)
                                                          │ Unix socket (JSON 1 baris)
                                                          ▼
                                                    src/server.rs ──▶ App
```

### Takeover satu klik (safe pause-before-cancel)
1. `chrome.downloads.onCreated` menangkap unduhan baru, menyaring skema
   non-HTTP (`blob:`, `data:`, `chrome-extension:`, …), `byExtensionId`, dan
   manifest streaming (`.m3u8`/`.mpd`), lalu mencatat `item.id` di `Set`
   `handled` (maks 256) **sebelum `await` pertama**.
2. Memeriksa setelan `takeover` di `chrome.storage.local` (default `true`) dan
   memastikan unduhan masih `in_progress`.
3. Menahan unduhan (`pause`), mengambil `Referer` + cookie sesi (`cookies.getAll`),
   lalu mengirim ke `dlm-host.py` dengan `takeover: true`.
4. `App::accept_browser_request` langsung mem-probe URL-nya, di luar jatah
   `max_concurrent` (maks 8), dan baru menjawab `ok` lewat `settle_handoff`
   sesudah probe berhasil. Probe yang gagal dijawab `error` dan task-nya dibuang.
5. Hanya jika DLM menjawab `{"status":"ok"}`, unduhan dibatalkan (`cancel`)
   dan — bila `cancel` sukses — dihapus dari daftar unduhan browser (`erase`).
   Selain itu unduhan di-`resume` ke browser secara senyap.

Yang menyerah lebih dulu selalu yang paling dekat dengan unduhannya: DLM 15
detik (`HANDOFF_TIMEOUT_SECS`), host 20 detik (`TAKEOVER_TIMEOUT`), ekstensi 25
detik (`ACK_TIMEOUT_MS`). Begitu DLM menyerah, probe yang selesai belakangan
gagal mengirim jawabannya dan task-nya dibuang, jadi berkasnya tidak pernah
diunduh kedua pihak. Urutan ini dijaga `tests/extension_test.js`.

### Status langsung (ping)
Popup mengirim `{"ping": true}` langsung ke `dlm-host.py`. Host menyambung ke
socket DLM dan mengirim `{}\n`; jawaban apa pun dari server (meski `no url`)
membuktikan proses DLM hidup tanpa menambah task atau log, lalu diterjemahkan
host menjadi `{"status": "ok"}`.

### Deteksi video & stream (tanpa jejak di disk)
- `content.js` memasang tombol overlay dalam closed Shadow DOM pada `<video>`
  berkas langsung (>= 200px, >= 10 dtk, >= 35% terlihat, maks 4 per halaman).
- `sniffer.js` mengamati `webRequest.onResponseStarted` secara pasif dan
  menyimpan daftar stream per tab **hanya di `chrome.storage.session`** (hilang
  saat sesi browser berakhir). Preferensi pengecualian situs disimpan di
  `chrome.storage.sync` (`dlmVideoSettings`).

---

## 7. Integrasi platform (semua opsional, gagal dengan anggun)

- **Clipboard** (`src/clipboard.rs`): menjalankan `wl-paste --watch`; jika
  tidak ada, dicatat sekali di log `[l]`.
- **Hyprland** (`src/app.rs` + `hyprland/dlm.sh`): mengirim `hyprctl keyword
  windowrulev2` hanya jika `[hyprland] enabled = true`.
- **Notifikasi** (`src/notify.rs`): memakai `notify-rust`; kegagalan daemon
  notifikasi dicatat ke `[l]`.
- **Diagnostik** (`src/diag.rs`): ring-buffer global menggantikan `eprintln!`
  saat raw mode aktif, ditampilkan di footer dan overlay `[l]`.

---

## 8. Keamanan: keputusan dan alasannya

| Risiko | Mitigasi |
| --- | --- |
| Symlink attack di `/tmp` | Socket hanya di `$XDG_RUNTIME_DIR`/`~/.cache` dengan direktori `0700` |
| Dua instance mengunduh antrian yang sama | `src/instance.rs`: `flock` pada `~/.config/dlm/dlm.lock` diambil sebelum database dibuka; instance kedua keluar |
| Dua instance berebut socket | Instance kedua mendeteksi socket aktif lalu mengalah; cleanup hanya menghapus discovery miliknya |
| Proses lain se-uid mengirim URL ke socket | Socket `0600` memang tanpa autentikasi selain kepemilikan berkas: proses se-user sudah se-trust dengan DLM (ia juga bisa membaca `dlm.db` yang sama). Model ancaman ini dinyatakan eksplisit — dan menjadi alasan socket tidak boleh pernah berubah menjadi TCP |
| Filesystem tanpa `flock` (NFS/direktori read-only) | Kunci instance gagal-terbuka demi start tetap jalan, tetapi degradasinya diperingatkan di stderr saat start (`InstanceLock::is_degraded`), bukan hanya tercatat di log `[l]` |
| Server mengirim byte salah dengan panjang benar | Integritas diverifikasi dari ukuran + validator (`ETag`/`Last-Modified` pada resume), bukan checksum isi — tidak ada checksum standar yang disediakan semua server. Batas ini dinyatakan di README |
| Injeksi request lewat cookie/referer/hint | Karakter kontrol (termasuk CR/LF) ditolak **sebelum** trim di seluruh jalur (ekstensi, host, server) |
| Alokasi memori tak terbatas | `BufReader::take(MAX_LINE + 1)` (64 KiB) + timeout 10 dtk per koneksi socket |
| XSS di panel popup | `popup.js` hanya memakai `textContent`/`createElement`; dilarang `innerHTML` (dijaga CI) |
| Kebocoran sesi login | Cookie hanya di memori, tidak ada kolom DB (`schema_never_stores_cookies`), `Debug` disensor |
| Kebocoran cookie ke host lain | `Cookie::applies_to` mengikat origin (`skema + host + port`) pada redirect maupun segmen HLS |
| Token URL bocor lewat `Referer` | `Referer` otomatis `reqwest` dimatikan; hanya halaman asal dari browser yang dikirim, juga sesudah redirect |
| Riwayat dibaca user lain di mesin yang sama | `src/perms.rs`: `~/.config/dlm` `0700`, `dlm.db` dan `config.toml` `0600`, diperbaiki setiap start |
| Jejak tontonan stream di disk | `sniffer.js` hanya memakai `chrome.storage.session`, tidak pernah `storage.local` |
| Satu klik menghasilkan dua task | Deduplikasi `id` di `background.js` + filter duplikat `UrlSource::{Browser,Clipboard}` di `app.rs` |
| Part/segmen yatim setelah `[d]` | `App::removed_paths` menyapu ulang `.dlm-part`, `.dlm-part.migrate`, `.dlm-chunks`, `.dlm-remote`, `.part.N`, dan `.segments/` saat event terminal worker tiba |
| Unduhan hilang saat takeover | `pause` lebih dulu; `cancel` hanya sesudah probe DLM berhasil dan dijawab `ok`; `resume` otomatis bila gagal/timeout |
| Nama file berbahaya dari server/halaman | `FilenameHint::parse` + `sanitize_filename()` + `truncate_filename()` + `unique_filename()` |

---

## 9. Alur data ringkas untuk satu unduhan

```
1  URL masuk (dialog / clipboard / browser) → UrlSource menentukan kebijakan duplikat
2  add_url_with_context → validasi → INSERT 'probing' → fill_probe_queue
3  spawn Downloader::probe → HEAD / Range 0-0 → FileInfo (file biasa atau manifest HLS)
4  event Probed → nama unik → db.update_info → try_start_download
5  spawn worker (+ exit guard) ── retry mandiri per chunk / jendela HLS
     ├── berkas biasa: N worker (+ work stealing) → pwrite .dlm-part + .dlm-chunks → fsync → rename
     └── stream HLS  : jendela N segmen (+ batch AES-128) → .segments/ → .merge-tmp → rename
6  event Completed → status 'completed' → hapus cookie/UA memori → notifikasi → fill_queue
```

---

## 10. Di mana mengubah apa

| Ingin mengubah | Sentuh |
| --- | --- |
| Aturan antrian, duplikat, atau pembersihan task terhapus | `src/app.rs` (`fill_queue`, `duplicate_reason`, `cleanup_removed_task`) |
| Logika probe, chunk, retry, merge, atau unduh segmen HLS | `src/download.rs`; nama berkas di `src/filename.rs`, cookie/User-Agent di `src/headers.rs` |
| Parser M3U8, pemilihan kualitas, atau aturan penolakan stream | `src/stream.rs` |
| Dekripsi AES-128-CBC / PKCS#7 | `src/aes.rs` |
| Protokol socket / batas payload | `src/server.rs`, `browser/dlm-host.py`, `tests/mock_dlm_server.py` |
| Perilaku takeover, menu konteks, atau forwarding `dlm-video` | `browser/extension/background.js`, `tests/extension_test.js` |
| Tampilan popup, sakelar takeover, atau pemilih kualitas HLS | `browser/extension/popup.html`, `browser/extension/popup.js` |
| Pemulihan config atau validasi field | `src/config.rs` |
| Layout TUI, dialog, dan pemotongan teks/baris | `src/ui.rs` |
