# Arsitektur DLM

DLM adalah **satu proses Rust** yang menjalankan tiga hal sekaligus:

1. **TUI** (ratatui + crossterm) sebagai satu-satunya pemilik state aplikasi.
2. **Mesin unduh HTTP** berjalan sebagai task latar di atas runtime tokio.
3. **Server Unix socket** + **pemantau clipboard** sebagai pintu masuk URL dari luar.

Tidak ada daemon terpisah, tidak ada database server, tidak ada proses anak selain
`wl-paste` dan `hyprctl` (opsional). Semua data berjalan di dalam satu proses;
yang keluar-masuk hanyalah **event** lewat channel dan **baris JSON** lewat socket.

---

## 1. Peta modul

| Berkas | Peran | ± baris |
| --- | --- | --- |
| `src/main.rs` | Titik masuk: `--version`, lalu `App::new()` + `App::run()`. Konstanta `VERSION` dari `Cargo.toml` lewat `env!`. | 39 |
| `src/app.rs` | **Inti**: model `DownloadTask`, `Status`, penjadwal antrian, penanganan tombol, penanganan event, loop utama. | 1591 |
| `src/download.rs` | Lapisan HTTP: probe metadata, unduhan single & chunked, rencana chunk, `RateLimiter` token bucket, penurunan nama file, klasifikasi error sementara, tipe `Cookie`. | 1740 |
| `src/ui.rs` | Semua penggambaran ratatui. Fungsi murni `fn draw(frame, &App)` — **tidak pernah mengubah state**. | 713 |
| `src/db.rs` | Persistensi SQLite + migrasi `ALTER TABLE`. | 416 |
| `src/config.rs` | Load/simpan `config.toml`, nilai default, koreksi nilai tidak masuk akal. | 351 |
| `src/server.rs` | Unix socket: bind, penjaga satu instance, protokol satu baris, validasi request. | 651 |
| `src/theme.rs` | Parse warna (`"Cyan"`, `"#RRGGBB"`, `"Rgb(r,g,b)"`) → `ratatui::style::Color`. | 220 |
| `src/stats.rs` | `impl Database` untuk query agregat (total, selesai, gagal, hari ini). | 192 |
| `src/clipboard.rs` | Supervisor `wl-paste --watch` dengan restart + backoff. | 110 |
| `src/notify.rs` | Notifikasi desktop di thread OS terpisah (tidak memblokir TUI). | 90 |
| `src/diag.rs` | Ring buffer diagnostik global (`Mutex<VecDeque<String>>`, 80 baris) untuk overlay `[l]`. | 110 |

Prinsip pembagiannya: **`app.rs` memutuskan, `download.rs` mengerjakan, `ui.rs` hanya
menampilkan, `db.rs` hanya menyimpan.** Modul bawah (download/server/db) tidak pernah
mengimpor `App`; komunikasi ke atas selalu lewat `mpsc::Sender<DownloadEvent>`.

---

## 2. Model runtime: satu loop, banyak aktor

```
                        ┌──────────────────────── proses dlm ────────────────────────┐
                        │                                                            │
  keyboard / paste ────►│  LOOP UTAMA (app.rs::run, ~30 ms/tick)                     │
                        │   1. terminal.draw(|f| ui::draw(f, &self))                 │
                        │   2. event::poll(30ms) → handle_key / handle_paste         │
                        │   3. drain clipboard_rx  → notify (+ auto-add opsional)    │
                        │   4. drain socket_rx     → add_url_with_context            │
                        │   5. drain event_rx      → handle_event  (state machine)   │
                        │   6. recalculate_speed() untuk task aktif                  │
                        └───────▲───────────────▲──────────────────▲─────────────────┘
                                │               │                  │
              mpsc<DownloadEvent>│      mpsc<Request>│       mpsc<String>
                                │               │                  │
                    ┌───────────┴──┐   ┌────────┴───────┐   ┌──────┴─────────┐
                    │ task probe & │   │ server socket  │   │ clipboard      │
                    │ worker unduh │   │ (UnixListener) │   │ (wl-paste)     │
                    │ (tokio::spawn)│  │ tokio::spawn   │   │ tokio::spawn   │
                    └──────┬───────┘   └────────▲───────┘   └────────────────┘
                           │                    │
                    reqwest + rustls      dlm-host.py ◄── native messaging ◄── ekstensi
                           │
                    part file .part.N ──merge──► file final
```

Konsekuensi penting dari desain ini:

- **State aplikasi hanya disentuh dari loop utama.** Worker unduh tidak pernah menulis
  `App` atau SQLite; mereka hanya mengirim event. Jadi tidak ada lock di sekitar
  `Vec<DownloadTask>` sama sekali — tidak ada data race, tidak ada deadlock UI.
- **Pembatalan lewat `CancellationToken`**, bukan dengan mematikan task. Worker
  memeriksa token di setiap chunk data, jadi pause responsif dan part file tetap utuh.
- **Satu-satunya state bersama antar-worker** adalah `Arc<RateLimiter>` (global) dan
  `Arc<Mutex<Vec<u64>>>` progres per unduhan.
- **UI tidak bisa macet karena jaringan**: `terminal.draw` dan `event::poll` berjalan
  di loop yang sama dengan penjadwal, tapi I/O jaringan ada di task lain. Loop tetap
  berdetak 30 ms walaupun koneksi menggantung, sehingga tombol `q`/`p` selalu dilayani.

---

## 3. Siklus hidup satu unduhan

### 3.1 Masuknya URL

Tiga pintu masuk, semuanya menyempit ke satu fungsi `App::add_url_with_context(url,
referer, cookie)`:

| Sumber | Jalur |
| --- | --- |
| Dialog `[a]` | `handle_add_dialog_key` → `add_url` |
| Clipboard | `clipboard.rs` → `clipboard_rx` → `notify_clipboard_url` (+ `add_url` hanya bila `clipboard_auto_add = true`) |
| Browser | ekstensi → native host → socket → `server.rs::parse_request` → `socket_rx` |

Di titik itu terjadi validasi terpusat (trim, wajib `http(s)://`, maksimum 8192 byte),
lalu: `id = uuid v4`, baris `probing` ditulis ke SQLite, task disisipkan di posisi 0
(teratas), cookie dipetakan ke `HashMap<task_id, Cookie>` **di memori saja**.

### 3.2 Probe (menemukan ukuran, nama, dukungan Range)

`fill_probe_queue()` menjalankan probe hanya selama `slot_count() < max_concurrent` —
probe pun memakai slot, supaya 100 URL yang masuk bersamaan tidak berarti 100 HEAD
paralel.

`Downloader::probe()`:

1. **HEAD** (timeout 30 s, maksimum 3 percobaan dengan jeda 1 s + 2 s).
   Kalau sukses, ambil nama dari `Content-Disposition`, ukuran dari `Content-Length`,
   dukungan Range dari `Accept-Ranges`.
2. Kalau nama belum otoritatif **atau** Range belum terbukti, lanjut ke
   **`probe_via_get()`**: `GET` dengan `Range: bytes=0-0`.
   - `206` → server jelas mendukung Range; ukuran sebenarnya dibaca dari
     `Content-Range: bytes 0-0/N` (bukan `Content-Length` yang cuma 1 byte).
   - `200` → server mengabaikan Range → unduhan nanti single-stream.
   - Body hanya 1 byte, jadi tidak menyedot bandwidth.
3. HEAD gagal / non-2xx → langsung fallback ke GET.

Hasilnya: `FileInfo { url, filename, total_size, accept_ranges, referer, cookie }`.
`url` di sini adalah **URL final setelah redirect**; URL itulah yang dipakai semua
request chunk berikutnya supaya redirect tidak diikuti ulang per chunk.

Event `Probed` membawa info ini ke loop utama → nama file dibereskan
(`unique_filename` menambahkan ` (1)`, ` (2)` bila bentrok, supaya dua unduhan tidak
berbagi `.part.N`), lalu `db.update_info()` dan `try_start_download()`.

### 3.3 State machine

```
            ┌──────────┐  probe ok, slot tersedia   ┌────────────┐
   URL baru │ PROBING  │ ──────────────────────────► │DOWNLOADING │
            └────┬─────┘                             └──┬──────┬──┘
                 │ slot penuh / HEAD gagal              │      │ semua chunk utuh
                 ▼                                      │      ▼
            ┌──────────┐   [p] resume                   │  ┌─────────┐
            │  QUEUED  │◄───────────────────────────────┘  │ MERGING │
            └────┬─────┘                                   └────┬────┘
                 │                                              │ rename
                 │ [p] / cancel token                           ▼
                 ▼                                        ┌───────────┐
            ┌──────────┐                                  │ COMPLETED │
            │  PAUSED  │                                  └───────────┘
            └──────────┘
                 ▲
                 │ error tak-sementara (403/404) atau 3× retry gagal
            ┌────┴──────────┐   [r]  ─────► PROBING (ulang, part file dipertahankan)
            │ ERROR(pesan)  │
            └───────────────┘
```

`Status::from_db()` sengaja memetakan `downloading`/`merging` (arti: proses mati di
tengah jalan) menjadi **`Queued`**, bukan `Paused` — supaya unduhan yang terputus
karena crash otomatis dilanjutkan saat start, sementara `Paused` yang benar-benar
disengaja user tidak pernah dibangunkan sendiri.

### 3.4 Penjadwalan slot

`max_concurrent` adalah jumlah slot total, dipakai bersama oleh probe dan unduhan:

- `occupies_slot()` = `Downloading` ∨ `Merging` ∨ (`Probing` **dan** probe-nya sudah
  benar-benar di-spawn).
- `slot_count_excluding(id)` dipakai saat memulai unduhan: task yang baru selesai probe
  masih "memegang" slot probe-nya, jadi menghitung dirinya sendiri akan membuatnya
  memblokir transisinya sendiri ketika semua slot penuh.
- `fill_queue()` memanggil `fill_probe_queue()` lebih dulu, baru memulai `Queued`
  satu per satu sampai slot habis. Fungsi ini dipanggil ulang setiap kali ada slot
  bebas (selesai, gagal, pause, hapus).

### 3.5 Eksekusi: single-stream vs chunked

`Downloader::download()` memilih strategi:

```
accept_ranges == false  ∨  total_size == 0  ∨  total_size < 1 MiB
        └──────────────────────► download_single()   (1 koneksi, 1 part file .part.0)

selain itu
        └──────────────────────► download_chunked()  (N koneksi paralel, .part.0…N-1)
```

**Single stream** (`download_single`) — dipakai juga untuk server tanpa
`Content-Length`: baca stream, tulis ke `.part.0`, kirim `ChunkProgress`, lalu
verifikasi `downloaded == total_size` **sebelum** rename. Stream yang berakhir bukan
bukti file utuh (server bisa menutup koneksi di tengah), jadi ukuran tetap dicek.
Urutan penutupannya `flush → fsync → rename → fsync(dir)`, supaya mati listrik
tidak meninggalkan file final 0 byte.

**Chunked** (`download_chunked`):

1. `chunk_plan(total_size, num_chunks)` membagi byte menjadi range berurutan;
   chunk terakhir menyerap sisa pembagian (tidak ada byte hilang / dobel), jumlah
   chunk di-clamp `1..=total_size`.
2. Satu `tokio::spawn` per chunk, di-stagger 100 ms × indeks agar tidak menabrak
   server sekaligus.
3. `download_one_chunk()` mengirim `Range: bytes={start+existing}-{end}`; `existing`
   dibaca dari ukuran part file yang sudah ada di disk → **inilah resume**.
4. Validasi: balasan wajib `206`, dan `Content-Range` yang dikirim server harus mulai
   tepat di byte yang diminta. Kalau tidak, request ditolak sebelum satu byte ditulis —
   mencegah file korup yang lolos diam-diam.
5. Setiap chunk diverifikasi panjangnya di akhir; chunk pendek = error sementara.
6. Semua worker sukses → `Merging` → `merge_chunks()`: verifikasi ukuran **semua**
   part dulu, gabung ke `<nama>.merge-tmp`, fsync, rename ke nama final, baru hapus
   part. Kegagalan di tengah merge tidak menghancurkan part yang sudah terunduh.

### 3.6 Retry otomatis

Retry ada di **lapisan app**, membungkus `dl.download(...)` (bukan di dalam chunk),
maksimum `MAX_DOWNLOAD_RETRIES = 3` (tiga percobaan total) dengan jeda `2^attempt`
detik — praktisnya 2 s lalu 4 s:

- Hanya untuk kegagalan **sementara**: I/O/connect/timeout reqwest, HTTP `429`/`5xx`,
  dan error yang dibungkus tipe `TransientError` (chunk terputus, ukuran tidak cocok).
  `403`/`404` langsung final — retry hanya membuang waktu.
- Tidurnya memakai `tokio::select!` dengan `cancel.cancelled()`, jadi user tetap bisa
  pause saat sedang menunggu backoff.
- Karena resume berbasis part file, setiap percobaan melanjutkan dari byte terakhir,
  bukan dari nol.

---

## 4. Pembatas bandwidth global

`RateLimiter` adalah token bucket yang **dibagi seluruh aplikasi**: satu
`Arc<RateLimiter>` dibuat di `App::new()`, lalu di-clone ke setiap `Downloader`, chunk
worker, dan task. Karena itu `bandwidth_limit_mbps = 8` benar-benar berarti 8 Mbit/s
total, bukan 8 per file (versi lama bisa mencapai 2× limit saat `max_concurrent = 2`).

- Kapasitas burst = 0,5 detik dari limit (`BURST_SECS`) — cukup menyerap read jaringan
  yang bergelombang tanpa melewati rata-rata.
- Kelebihan pemakaian dicatat sebagai **utang negatif** lalu dibayar dengan tidur
  (maksimum 5 detik sekali tidur), jadi tidak mungkin deadlock walaupun satu read
  lebih besar daripada kapasitas burst.
- `limit_bps = 0` → `acquire()` langsung kembali (tanpa batas).
- Aritmetikanya dipisah ke fungsi murni `refill_and_spend()` supaya bisa diuji tanpa
  bergantung pada waktu nyata.

---

## 5. Persistensi

**SQLite** (`~/.config/dlm/dlm.db`, `rusqlite` fitur `bundled` — SQLite di-compile
ikut saat build). Satu koneksi, dimiliki `App`, dan **hanya ditulis dari loop utama**.
Worker tidak pernah menyentuh DB → tidak ada `SQLITE_BUSY`, tidak perlu WAL, tidak
perlu lock.

```
downloads(id PK, url, filename, total_size, downloaded, status,
          num_chunks, accept_ranges, created_at, error_msg, referer)
```

- Skema baru dibuat lewat `CREATE TABLE IF NOT EXISTS`; DB lama di-upgrade dengan
  array `MIGRATIONS` (`ALTER TABLE ADD COLUMN`) — riwayat user tidak hilang.
- Tulis progres **di-throttle per detik** (`last_db_persist`), bukan per event —
  event chunk bisa datang ribuan kali per detik.
- Saat keluar, progres terakhir disimpan untuk semua task, lalu `CancellationToken`
  semua task dibatalkan.
- **Tidak ada kolom cookie**, dan `Cookie` bukan field `DownloadTask`. Sesi login tidak
  pernah menyentuh disk; ada test `schema_never_stores_cookies` yang mengunci ini.
  Konsekuensi: setelah restart, unduhan ber-login harus dikirim ulang dari browser
  (part file tetap ada, jadi melanjutkan dari byte terakhir).
- `error_msg` ikut dipersisten supaya setelah restart pesan "403"/"DNS gagal" masih
  terbaca, bukan sekadar "Previous error".

**`config.toml`** (`~/.config/dlm/config.toml`) di-load dengan serde + `#[serde(default)]`
per field, jadi file lama tetap valid saat ada kunci baru. Nilai yang tidak masuk akal
(`max_concurrent = 0`, `num_chunks` di luar 1..=32, `workspace` kosong) **dikoreksi saat
load lalu disimpan kembali**, supaya antrian tidak pernah macet permanen dan file tidak
terus salah setiap start.

Dua jalur "memaafkan" yang disengaja, keduanya supaya satu kesalahan ketik tidak
membuat aplikasi tidak bisa dipakai:

- **Kunci tidak dikenal** — `unknown_keys()` membandingkan isi file dengan hasil
  serialisasi `Config::default()` (rekursif ke `[theme]` dan `[hyprland]`), jadi daftar
  "kunci sah" tidak pernah basi. Hasilnya dicatat di `[l]`, bukan dijadikan error.
- **Sintaks rusak** — `load_from()` menyalin isi file ke `config.toml.invalid`, mencetak
  pesannya ke terminal (sebelum alternate screen) **dan** `[l]`, lalu memakai default dan
  menulis ulang config yang sah. Sebelumnya `?` di sini membuat `dlm` keluar seketika —
  dan lewat keybind jendelanya menutup sebelum pesannya terbaca.
  `load_from()` menerima path eksplisit supaya pemulihan ini bisa diuji tanpa menyentuh
  `~/.config/dlm` milik user.

---

## 6. Integrasi browser: rantai empat lapis

```
[1] ekstensi (background.js) — dua pemicu
      a. takeover:  chrome.downloads.onCreated → pause(id) → kirim → cancel+erase
         (hanya setelah DLM menjawab ok; gagal → resume(id), browser yang lanjut)
      b. klik kanan: chrome.contextMenus "Download with DLM" (contexts: ["link"])
      + chrome.cookies.getAll({url})  ← termasuk cookie HttpOnly
      chrome.runtime.sendNativeMessage("com.dlm.downloader", {url, referer, cookie})
                    │  stdio, framing 4-byte little-endian + JSON
                    ▼
[2] native messaging host (~/.config/dlm/dlm-host.py, Python stdlib)
      baca frame → validasi (url ≤ 8192, referer http(s), cookie ≤ 32 KB & tanpa
      karakter kontrol) → cari socket kandidat → tulis 1 baris JSON → baca 1 baris
      balasan → kirim balik ke browser
                    │  Unix socket, protokol satu baris per request
                    ▼
[3] server.rs (UnixListener, di dalam proses DLM)
      take(MAX_LINE+1).read_line → parse_request (serde_json) → validasi →
      mpsc::send(Request{url, referer, cookie}) → balas {"status":"ok"}
                    │
                    ▼
[4] App::add_url_with_context → antrian unduh yang sama dengan dialog [a]
```

Detail yang penting:

- **Penemuan socket.** Socket ada di `$XDG_RUNTIME_DIR/dlm.sock` (fallback
  `~/.cache/dlm.sock`), dan path aktualnya selalu ditulis ke
  `~/.config/dlm/socket.path`. Native host membaca file itu lebih dulu, lalu mencoba
  kandidat lain — perlu, karena lingkungan browser tidak selalu mewarisi `XDG_*`.
  Override manual: `DLM_SOCKET_PATH`.
- **Satu instance.** Sebelum bind, `socket_is_alive()` mencoba connect. Kalau ada yang
  mendengarkan, instance kedua **mengalah** (mencatatnya di `[l]`) alih-alih merebut
  socket. Socket mati/sisa crash dibersihkan, dengan cek symlink lebih dulu.
- **Validasi berlapis**, di setiap batas: ekstensi membatasi panjang cookie, host Python
  memvalidasi ulang, `server.rs` memvalidasi lagi, dan `add_url_with_context`
  memvalidasi sekali lagi untuk semua sumber. Ini bukan duplikasi iseng — masing-masing
  lapisan bisa dipanggil tanpa lapisan sebelumnya (mis. `echo url | socat` langsung ke
  socket).
- **`Referer`** (dari `pageUrl`) dikirim pada probe **dan** setiap request chunk;
  inilah yang membuat link dari situs ber-hotlink-protection tidak langsung 403.
- **Cookie terikat origin.** `Cookie::for_url(raw, url)` menyimpan origin
  (`skema+host+port`), dan `applies_to()` hanya mengizinkan pemasangan header pada
  request ke origin yang identik. Tanpa ini, unduhan yang ter-redirect ke CDN pihak
  ketiga akan ikut membawa sesi login `situs.com`. Origin berbeda → cookie ditahan,
  alasannya dicatat sekali di log.
- **Cookie tidak bisa bocor ke log.** `Debug` untuk `Cookie` ditulis manual dan
  menyensor nilai; log hanya menyebut jumlah byte dan origin.
- Kalau pengambilan cookie gagal, unduhan **tetap jalan** tanpa autentikasi — cookie
  yang cacat dibuang satu per satu, bukan menolak seluruh request.

### Takeover (one-click) — urutan yang tidak boleh diubah

`chrome.downloads.onCreated` menerima unduhan yang baru muncul, lalu:

0. Dicek dulu lewat `downloads.search({id})`: hanya state `in_progress` yang diurus.
   Berkas kecil yang sudah selesai sebelum sempat ditahan dibiarkan ke browser.
1. **Ditahan**, bukan dibatalkan: `downloads.pause(id)`. Kalau penahanan gagal, ekstensi
   berhenti di sini — membatalkan unduhan yang masih berjalan berarti berkas user
   hilang dan harus diulang manual.
2. URL + `Referer` + cookie dikirim ke DLM, menunggu balasan maksimal 1,5 detik.
3. Balasan `{"status":"ok"}` → **baru** `downloads.cancel(id)` + `erase(id)`.
4. Tidak ada balasan / error → `downloads.resume(id)`, browser menyelesaikan sendiri.

Filter sisi ekstensi: hanya `http(s)`, bukan `byExtensionId`, bukan
`blob:`/`data:`/`filesystem:`, dan bukan `.m3u8`/`.mpd` (HLS/DASH butuh parser segmen).
Id yang sudah ditangani dicatat **sebelum** `await` apa pun (`markHandled`), karena dua
pemanggilan beruntun bisa sama-sama lolos pemeriksaan dan mengirim dua URL.

Karena satu unduhan kini bisa masuk lewat dua jalur sekaligus, `App::add_url_with_context`
menolak URL yang sudah ada di antrian **dan masih berjalan**
(`DownloadTask::blocks_duplicate()`: `Probing`/`Queued`/`Downloading`/`Paused`/`Merging`).
Status `Completed` dan `Error` tidak menahan, supaya unduh-ulang dan retry tetap mungkin.
Penolakan dicatat di log `[l]` — tanpa itu URL yang diklik user menghilang tanpa penjelasan.

Cakupannya ditentukan `UrlSource` (`source_rejects_duplicates()`):

| Sumber | Duplikat | Alasan |
| --- | --- | --- |
| `Browser` (socket) | ditolak | takeover mengirim URL sebelum browser membatalkan unduhannya, dan `onCreated` bisa terpicu dua kali — user tidak pernah bermaksud menduplikat |
| `Clipboard` (auto-add) | ditolak | isi clipboard yang sama bisa terbaca berkali-kali |
| `Manual` (dialog `[a]`) | **diterima**, dicatat | menambah salinan kedua dengan nama berkas berbeda adalah permintaan yang sah |

Pencocokan URL memakai `DownloadTask::matches_url()`: URL **asli** dan URL final
hasil redirect sama-sama cocok, karena browser selalu mengirim URL asli sementara
task yang sudah selesai probe menyimpan URL final.

---

## 7. Integrasi platform (semua opsional, gagal dengan anggun)

| Fitur | Mekanisme | Kalau tidak tersedia |
| --- | --- | --- |
| Clipboard | `wl-paste --watch` sebagai proses anak; supervisor me-restart dengan backoff 2→30 s; dedup URL terakhir | Dicatat di `[l]`, monitor nonaktif |
| Notifikasi | `notify-rust` di `std::thread` terpisah | Dicatat di `[l]` (Hyprland tidak membawa daemon notifikasi) |
| Window rules | `hyprctl keyword windowrulev2 …` saat start (`float`, `workspace`, `size`, `center`) | Dicatat; DLM jalan sebagai TUI biasa |
| Launcher | `hyprland/dlm.sh` → `hyprctl dispatch exec` dengan fallback ke `<terminal> --class dlm -e dlm` | — |

Filosofi yang konsisten: **dependensi runtime yang hilang mengurangi fitur, bukan
membuat aplikasi mogok** — dan alasannya selalu bisa dibaca user.

### Kenapa ada `diag.rs`

Saat raw mode + alternate screen aktif, `eprintln!` dari task latar akan mencetak ke
tengah layar TUI dan merusak render. Karena itu semua diagnostik ditampung di ring
buffer global (80 baris, satu baris maksimum 300 karakter), ditampilkan sebagai ticker
satu baris di footer, dan bisa dibaca lengkap lewat overlay `[l]`. Lock yang keracunan
(panic di thread lain) dipulihkan lewat `into_inner` — diagnostik tidak boleh
menjatuhkan aplikasi.

---

## 8. Keamanan: keputusan dan alasannya

| Risiko | Mitigasi |
| --- | --- |
| Symlink attack di `/tmp` | Socket tidak pernah di `/tmp`; hanya `$XDG_RUNTIME_DIR`/`~/.cache`, direktori di-set `0700` |
| Dua instance berebut socket | Instance kedua mendeteksi socket hidup lalu mengalah; cleanup saat keluar hanya menghapus discovery miliknya sendiri |
| Injeksi request lewat cookie/referer | CR/LF dan karakter kontrol ditolak **sebelum** trim (bukan dirapikan), karena protokolnya satu baris per request |
| Alokasi memori tak terbatas | `BufReader::take(MAX_LINE+1)` membatasi alokasi, bukan sekadar memeriksa setelah baris terbaca; timeout 10 s per koneksi |
| Parser naif (`cari substring "url"`) | `serde_json` sungguhan — mencegah injeksi lewat value yang memuat `"url"` |
| Kebocoran sesi login | Cookie hanya di memori, tidak ada kolom DB, `Debug` disensor, tidak pernah dicetak |
| Kebocoran sesi ke host lain | Cookie terikat origin dan hanya dipasang pada request ke origin yang sama |
| File korup yang lolos | Verifikasi ukuran chunk, verifikasi panjang total, validasi `Content-Range`, verifikasi semua part sebelum merge, merge ke file sementara |
| Satu klik menghasilkan dua task | Filter duplikat di `add_url_with_context` (hanya untuk sumber otomatis; status berjalan menahan URL) |
| Part file yatim setelah `[d]` pada unduhan aktif | Task yang dihapus dicatat di `App::removed_paths`; event terminal worker-nya memicu `remove_part_files` sekali lagi |
| Unduhan user hilang karena takeover | Ekstensi hanya `pause`; `cancel` dilakukan setelah DLM menjawab `ok`, dan `resume` dipakai saat gagal |
| Nama file berbahaya dari server | `sanitize_filename()` (buang path/traversal), `truncate_filename()` untuk batas filesystem, `unique_filename()` anti-tabrakan |

---

## 9. Alur data ringkas untuk satu unduhan

```
1  URL masuk (dialog/clipboard/browser) → UrlSource menentukan apakah duplikat ditolak
2  add_url_with_context → validasi → INSERT 'probing' → fill_probe_queue
3  spawn Downloader::probe → HEAD → (GET Range 0-0) → FileInfo
4  event Probed → nama unik → db.update_info → try_start_download
5  spawn tokio: download(info)  ── maks. 3 percobaan, jeda 2 s lalu 4 s
6     chunked: N worker → Range → .part.N → ChunkProgress*  (limiter.acquire tiap read)
7     verifikasi tiap chunk → Merging → merge ke .merge-tmp → fsync → rename
8  event Completed → status 'completed' → notifikasi → fill_queue (slot berikutnya)
```

---

## 10. Di mana mengubah apa

| Ingin mengubah | Sentuh |
| --- | --- |
| Aturan penjadwalan / prioritas antrian | `app.rs`: `fill_queue`, `fill_probe_queue`, `try_start_download`, `slot_count*` |
| Perilaku HTTP, header, Range, nama file | `download.rs`: `probe*`, `download_single`, `download_one_chunk`, `chunk_plan`, `extract_filename` |
| Kebijakan retry | `app.rs` (`MAX_DOWNLOAD_RETRIES`, loop retry) + `download.rs` (`is_transient_error`, `is_retryable_status`) |
| Tampilan / tata letak / tema | `ui.rs` + `theme.rs` |
| Field persisten baru | `db.rs`: `SCHEMA` + `MIGRATIONS` (+ `DbTask`, `App::load_from_db`, `handle_event`) |
| Kunci konfigurasi baru | `config.rs` (`Config` + `Default` + koreksi di `load`) |
| Protokol socket / validasi request | `server.rs` + `browser/dlm-host.py` (batasannya harus selaras) |
| Tombol / overlay | `app.rs::handle_key` + `ui.rs` (`centered_rect` meng-clamp dialog ke area, `fit_lines` menjaga baris "[any key] Close" tetap terlihat di terminal pendek) |
| Perilaku takeover / popup ekstensi | `browser/extension/background.js`, `popup.js`, manifest (permission) |
| Pesan baru dari browser ke DLM | `browser/dlm-host.py` + `src/server.rs` (`parse_request`) — batasannya harus selaras |

Semua pemeriksaan itu bisa dijalankan lokal sekaligus lewat `bash tests/preflight.sh`
(atau `--tanpa-rust` bila belum ada toolchain) — penting karena CI butuh Actions yang aktif.

Aturan yang dijaga CI (`tests/version_check.sh` + `.github/workflows/ci.yml`):
`cargo fmt --check` memblokir, `clippy -D warnings`, `cargo test -- --test-threads=1`
(beberapa test memakai env/socket global), `node --check` + validasi manifest JSON,
`python3 tests/dlm_host_test.py` (E2E native host melawan `tests/mock_dlm_server.py`),
dan konsistensi nomor versi di `Cargo.toml` ⇄ `Cargo.lock` ⇄ manifest ekstensi ⇄
`CHANGELOG.md` — tanpa literal versi kedua di `install.sh`/`packaging/`.
