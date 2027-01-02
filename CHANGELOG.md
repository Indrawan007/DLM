# Changelog

Semua perubahan penting pada proyek ini dicatat di file ini.

Format mengikuti [Keep a Changelog](https://keepachangelog.com/id-ID/1.1.0/),
dan penomoran versi mengikuti [Semantic Versioning](https://semver.org/lang/id/)
(`MAJOR.MINOR.PATCH`). Lihat bagian [Versi](README.md#versi) di README untuk
aturan menaikkan versi dan checklist rilisnya.

Versi 0.6.0 ke bawah belum punya changelog tertulis; riwayatnya ada di log git.

## [Unreleased]

## [0.23.7] - 2027-01-02

Perbaikan penamaan berkas hasil audit `docs/audit-penamaan-file.md`: unduhan
yang dulu tersimpan sebagai `download` (atau `index.mp4`, `download.php`)
sekarang memakai nama yang benar-benar disebut server/URL. Tidak ada perubahan
format config, skema database, argumen CLI, maupun protokol socket.

### Added

- **README: bagian "Jenis file yang dapat diunduh".** Satu tempat yang
  menjawab pertanyaan "berkas apa saja yang bisa diunduh DLM": tabel berkas
  biasa per kategori (arsip, paket aplikasi, disk image, dokumen, gambar,
  audio, video progresif, serta URL tanpa ekstensi) beserta catatan penamaan
  dan server tanpa `Range`, tabel bentuk manifest HLS yang didukung
  (VOD/master/AES-128/`BYTERANGE`/live/audio saja) dengan hasil `.ts` atau
  `.mp4`, dan tabel hal yang sengaja ditolak (DASH, DRM, metode kunci selain
  `AES-128`, audio terpisah, potongan DASH, `blob:`/`data:`, FTP/torrent,
  extractor per-situs, unduhan `POST`) lengkap dengan sebabnya.

### Fixed

- **Unduhan tidak lagi bernama `download` ketika URL tidak menyebut nama
  berkas.** Segmen path ditelusuri mundur, jadi URL berakhiran `/`
  (`…/releases/v1.2.0/`) tetap memakai segmen sebelumnya sebagai nama, dan
  induk yang hanya ID (`…/files/12345/`) sengaja tidak dipakai. Kalau semua
  sumber kosong, ekstensi dipinjam dari `Content-Type` sehingga hasilnya
  `download.pdf`, bukan berkas tanpa ekstensi (audit N-01, N-04).
- **Nama berkas dari query lebih luas, dengan prioritas dua tingkat.**
  `?filename=`/`?file_name=`/`?file-name=` tetap menang atas path, sedangkan
  `?file=`/`?name=`/`?download=`/`?unduh=` hanya menang kalau path tidak
  menyebut nama berkas yang masuk akal — dan nilainya harus memuat huruf,
  supaya `?download=1` tidak menjadi berkas bernama `1`. Efeknya
  `…/download?file=video.mp4` tersimpan sebagai `video.mp4`, sementara
  `…/report.pdf?name=foo` tetap `report.pdf` (audit N-02).
- **Nama endpoint tidak lagi dipakai apa adanya.** `download.php`,
  `getfile.aspx`, `get`, `index`, `master`, dan `playlist` dikenali sebagai
  nama generik; ekstensi skripnya dibuang (`.php` menyebut teknologi server,
  bukan isi berkas) dan query yang menyebut nama berkas dipakai lebih dulu.
  `download.mp4` dan `index.zip` tidak ikut dianggap generik karena
  ekstensinya menyebut isi berkas (audit N-03).
- **Ekstensi dari `Content-Type` untuk nama yang tidak menyebut jenis berkas.**
  `…/v/8f72ab9c` kini tersimpan `8f72ab9c.mp4`, bukan `8f72ab9c`. Hanya jenis
  yang tidak ambigu yang dipetakan; `text/html`, `application/json`, dan
  `application/octet-stream` sengaja tidak, karena lebih sering berarti
  respons yang bukan berkas. Nama dari `Content-Disposition` tidak disentuh,
  dan karena sebagian server baru mengirim `Content-Type` di jawaban GET,
  probe kedua boleh melengkapi ekstensi yang tidak disebut HEAD (audit N-04).
- **`Content-Disposition: filename="…%20…"` didekode.** Nama ber-URL-encoding
  di parameter lama tidak lagi tersimpan dengan `%20` di dalamnya; nilai yang
  bukan percent-encoding sah (`100%.zip`) tetap utuh (audit N-05).
- **Hasil stream HLS tidak lagi bernama `index.mp4`/`playlist.ts`.** Kalau
  nama manifest generik, nama direktori induknya dipakai
  (`…/film/index.m3u8` → `film.ts`); hint judul halaman tetap menang atas
  keduanya (audit N-06).

## [0.23.6] - 2027-01-01

Perbaikan atas temuan audit mendalam 0.23.5; status tiap temuan dirinci di
`docs/AUDIT.md` bagian "Status tindak lanjut". Tidak ada perubahan format
config, skema database, argumen CLI, maupun protokol socket.

### Fixed

- **`DLM_TERMINAL` kini divalidasi sebagai satu binary/path.** Nilai yang
  mengandung spasi atau karakter di luar nama binary ditolak dengan pesan
  yang jelas dan jatuh ke `kitty`, alih-alih berperilaku berbeda antara
  jalur `hyprctl dispatch` dan fallback (audit L-02).
- **Pemasangan native host tidak lagi memakai `sed` untuk substitusi path.**
  `browser/install.sh` kini menulis manifest lewat Python (yang sudah wajib
  ada), jadi `$HOME` yang mengandung `|`, `&`, atau `\` tetap menghasilkan
  JSON yang sah (audit L-03).
- **Kegagalan kunci instance kini terlihat saat start.** Di filesystem tanpa
  `flock` DLM tetap berjalan (fail-open seperti sebelumnya), tetapi sekarang
  diberi peringatan di stderr — bukan hanya satu baris di log `[l]`
  (audit L-05).
- **Satu-satunya `unreachable!()` di kode produksi dihapus.** Jalur
  duplikat di `src/app.rs` kini memakai fallback defensif, sehingga
  penambahan status baru tidak bisa mengubahnya menjadi panic di TUI
  (audit L-01).
- **Batas manifest di jalur fallback sniffer.** Bila `response.body`
  reader tidak tersedia, deklarasi `Content-Length` kini tetap menolak
  manifest yang jelas-jelas melewati batas sebelum body ditelan utuh
  (audit L-07).

### Security

- **Workflow `cargo audit` mingguan + Dependabot** untuk ekosistem cargo
  dan github-actions, supaya advisory RustSec atas 285 paket terkunci
  terdeteksi terjadwal — bukan hanya saat seseorang kebetulan membaca
  advisory (audit M-02).
- **Izin CI dipersempit ke least-privilege:** default workflow kini
  `contents: read`; hanya job yang memang menulis — manual `fmt-fix`
  (push hasil fmt) serta `rust`/`msrv` (posting laporan sebagai komentar
  commit) — yang menerima `contents: write` terbatas. Seluruh action di-pin ke SHA commit (komentar
  menunjukkan versinya) agar tag yang dipindah tidak diam-diam mengubah
  kode yang jalan di CI (audit M-03).

### Changed

- **`download.rs` dipecah secara mekanis** menjadi `filename.rs`
  (penamaan berkas murni) dan `headers.rs` (Cookie + User-Agent), dengan
  re-export dari `download.rs` sehingga jalur `crate::download::*` untuk
  modul lain tidak berubah. Pemecahan `app.rs`/`download.rs` sisanya
  tetap sebagai pekerjaan bertahap (audit M-01, parsial).
- **Notifikasi desktop memakai satu thread pekerja + antrean**, bukan
  thread OS baru per notifikasi (audit L-09).
- **Fitur `tokio` dipersempit dari `full`** ke subset yang dipakai
  (`fs`, `io-util`, `macros`, `net`, `process`, `rt-multi-thread`,
  `sync`, `time`) — permukaan dependensi yang diaudit ikut mengecil
  (audit L-08).
- **`rust-version = "1.89"` dideklarasikan** dan dijaga job CI `msrv`
  (fitur kode sendiri butuh ≥1.88; `notify-rust 4.18.2` dan `uuid 1.28.0`
  di lockfile menuntut ≥1.89); platform yang didukung dinyatakan
  eksplisit: Linux (audit M-08).
- **Test override path socket tidak lagi mengubah environment proses**,
  lewat helper `socket_path_with`; flag `--version` diekstrak menjadi
  fungsi murni `contains_version_flag` yang bisa dites (audit L-10, L-11).
- **Batas integritas dan model ancaman didokumentasikan terang-terangan:**
  verifikasi unduhan berbasis ukuran (bukan checksum isi), kepercayaan
  socket kepada proses se-uid, dan justifikasi tiap izin ekstensi
  (audit M-05, M-07, L-06).

## [0.23.5] - 2026-12-23

Nomor 0.23.4 dilewati: sudah dipakai di sebuah branch yang tidak dirilis.

Tutup DLM versi lama sebelum memasang versi ini. Versi lama tidak mengenal kunci
instance, jadi keduanya masih bisa berebut antrian yang sama.

### Fixed

- **Dua DLM tidak lagi mengunduh antrian yang sama.** Instance kedua dulu hanya
  mengalah soal socket, tetapi tetap melanjutkan unduhan aktif milik instance
  pertama ke part file yang sama. Sekarang ia keluar dengan pesan yang jelas
  (`flock` pada `~/.config/dlm/dlm.lock`), dan `dlm-launcher` memfokuskan window
  yang sudah terbuka.
- **Stream HLS yang dilanjutkan sesudah restart mengunduh segmennya lagi.**
  Sebelumnya teks playlist-nya disimpan sebagai `.ts` dan bisa ditandai selesai.
  Manifest kini dibaca ulang lebih dulu, dan segmen yang sudah ada tetap dipakai.
- **Resume tidak lagi menyambung ke berkas yang sudah diganti di server.**
  `ETag`, `Last-Modified`, dan ukuran disimpan di `<nama>.dlm-remote` lalu
  dicocokkan pada setiap jawaban. Part file dari versi sebelumnya tetap bisa
  dilanjutkan.
- **Menghapus stream yang sedang di-probe ulang** kini ikut menghapus segmennya.
- **`Referer` halaman asal bertahan saat redirect.** Sebelumnya diganti dengan
  URL sebelum redirect: CDN dengan hotlink protection bisa membalas `403`, dan
  token di URL unduhan ikut terkirim ke host tujuan.
- **`foot` dan `footclient` bisa dipakai sebagai `DLM_TERMINAL`.** Launcher
  Hyprland kini memberi keduanya `--app-id`, bukan `--class` yang mereka tolak.
- **Ambil alih tidak lagi menghapus unduhan yang tidak bisa diambil DLM.** DLM
  baru menjawab `ok` sesudah servernya terbukti mau melayaninya. Tautan sekali
  pakai dan sesi yang ditolak dilanjutkan browser.
- **Server yang lambat tidak lagi membuat berkas terunduh dua kali.** Ekstensi
  dulu menyerah setelah 1,5 detik sementara DLM tetap memprosesnya. Kedua
  perbaikan ini baru berlaku kalau ekstensi, `dlm-host.py`, dan DLM sama-sama
  diperbarui; versi yang bercampur tetap jalan dengan perilaku lama.
- **Batas kualitas dari panel memakai bitrate yang sama dengan DLM.** Memilih
  720p bisa menghasilkan 1080p kalau playlist menyebut `AVERAGE-BANDWIDTH`.
- **Daftar stream tidak hilang saat service worker bangun.** Request yang
  membangunkannya dulu ditimpa oleh state lama.
- **Playlist fMP4 dengan beberapa `#EXT-X-MAP`** kini membawa semua header-nya,
  bukan hanya yang terakhir.
- **Manifest besar tidak lagi dipotong diam-diam**, yang menghasilkan video
  terpotong tetapi ditandai selesai. Batasnya naik dari 512 KB ke 8 MB, dan
  yang melebihinya ditolak dengan pesan.
- **Melanjutkan siaran live tidak lagi mencampur segmen** dari dua posisi yang
  berbeda.
- **Stream yang dijeda lalu dilanjutkan tetap memakai semua koneksinya**, bukan
  turun menjadi satu.
- **Menghapus unduhan yang belum selesai tidak lagi menghapus berkas lain**
  yang kebetulan bernama sama.
- **Terminal selalu dipulihkan** saat DLM berhenti karena error atau panic, dan
  progress tetap disimpan. Pesan panic dari task latar masuk log `[l]`.

### Security

- **Riwayat dan config hanya bisa dibaca pemiliknya.** `~/.config/dlm` menjadi
  `0700`, `dlm.db` dan `config.toml` menjadi `0600`, termasuk berkas yang sudah
  ada dari versi lama.
- **`rustls-webpki` 0.103.16 dan `webpki-roots` 1.0.10.** Menolak sertifikat dari
  CA perantara emSign yang kunci privatnya bocor (RUSTSEC-2026-0381,
  RUSTSEC-2026-0382).

## [0.23.3] - 2026-12-16

### Fixed

- **Perbaikan parser HLS (`src/stream.rs`).** `#EXT-X-MAP:BYTERANGE` tanpa
  `@offset` kini memakai offset `0` sesuai RFC 8216 §4.3.2.5; overflow `u64`
  pada `ByteRange` ditolak saat resolusi dan dilindungi `saturating_add` pada
  `header_value()`/`end()`; `resolve()` menolak skema non-HTTP(S); serta
  `parse_iv()` dan `parse_media_sequence()` menolak tanda `+` di depan angka.
- **Hardening ekstensi browser (`background.js`, `content.js`, `sniffer.js`,
  `popup.js`).** `sendToDLM()` kini memvalidasi `isHttpUrl(url)` sebelum
  membaca cookie atau mengirim ke native host; `cookiesFor()` menolak karakter
  kontrol; `notify()` membaca `chrome.runtime.lastError`; `content.js`
  menolak karakter kontrol di `isHttpUrl()`; `inspectManifest()` di
  `sniffer.js` membersihkan timeout di `finally` agar aktif selama body
  dibaca, menyaring `moz-extension://` di samping `chrome-extension://`, dan
  mengikat batas spasi pada regex atribut `summarizeMpd()`; serta `popup.js`
  mencocokkan subdomain pada `disabledSites` selaras `content.js`/`sniffer.js`.

## [0.23.2] - 2026-12-16

### Fixed

- **Retry status sementara pada probe `HEAD` sebelum fallback ke `GET`.**
  `probe_headers` kini mengulang status sementara yang dikenali
  `is_retryable_status` (`408`/`425`/`429`/`500`/`502`/`503`/`504`) hingga 3
  percobaan — menghormati `Retry-After` yang dibatasi maksimal 5 detik —
  sebelum jatuh ke `probe_via_get`.
- **Tunggu singkat flush worker saat keluar aplikasi.** Setelah menyimpan
  progres ke DB, membatalkan token, dan memulihkan terminal dari raw mode,
  `App::run` kini memanggil `wait_for_workers_flush` (paralel, batas 2 detik)
  supaya worker aktif sempat menuntaskan flush `PwritePipe` dan penulisan
  sidecar `.dlm-chunks` sebelum runtime berakhir.
- **Pencatatan diagnostik untuk `.part.N` legacy yang melebihi batas chunk.**
  `migrate_legacy_parts_if_present` kini mencatat peringatan ke ring buffer
  diagnostik alih-alih melewatkannya secara diam-diam saat `src_len > chunk.size`.
- **Konsistensi byte UTF-8 & anti-karakter kontrol di ekstensi browser.**
  `cookiesFor` di `browser/extension/background.js` kini mengukur `MAX_COOKIE`
  dalam byte UTF-8 (`TextEncoder`), dan `isHttpUrl` menolak karakter kontrol
  agar selaras dengan `dlm-host.py` dan `server.rs`.

## [0.23.1] - 2026-12-16

### Fixed

- **Seeding progres resume `pwrite` tidak lagi reset ke 0%.** `DownloadEvent::Started`
  di `app.rs` kini memakai `seed_chunk_progress_sync` yang membaca sidecar
  `dlm-pwrite-v1` (dan jatuh kembali ke `.part.N` lama), sehingga resume/retry
  unduhan `pwrite` mempertahankan tampilan progres asli.
- **Migrasi `.part.N` lama tetap berjalan meski `.part.0` tidak ada + rollback aman.**
  `migrate_legacy_parts_if_present` kini memeriksa seluruh indeks segmen legacy
  (bukan hanya `.part.0`) dan menghapus `.dlm-part` hasil migrasi bila
  penulisan sidecar gagal agar percobaan berikutnya dapat mengulang dari
  `.part.N` yang masih utuh.
- **Cegah race kondisi jeda → lanjut cepat & mutasi `ChunkProgress` terlambat.**
  Menambahkan kunci async per task (`task_locks`) di `spawn_download` supaya
  worker baru selalu menunggu worker lama selesai meng-flush/menutup `.dlm-part`,
  serta menjaga handler `ChunkProgress` agar mengabaikan event ketika task tidak
  lagi aktif. `download_chunked_with_config` juga melepas `shared` sebelum
  `finalize_pwrite_file` agar fd benar-benar tertutup sebelum `rename`.
- **Pencegahan tabrakan nama berkas & pembersihan state `Probing`/`Completed`.**
  `unique_filename` kini ikut memeriksa `<nama>.dlm-part` dan `<nama>.part.0`;
  `delete_selected` tidak menghapus file/part saat task masih `Probing`;
  `Completed` ikut membersihkan `user_agent` di memori dan entri `task_locks`.
- **Hardening karakter kontrol, batas byte UTF-8, dan pembaca clipboard terbatas.**
  Menolak karakter kontrol pada `url` dan `referer` di `server.rs`, `dlm-host.py`,
  `mock_dlm_server.py`, serta `with_context_headers`; menyamakan cek panjang
  `MAX_URL`/`MAX_REFERER`/`MAX_COOKIE` ke byte UTF-8; mengganti pembacaan baris
  clipboard tak terbatas dengan `read_bounded_line` (maks 8256 byte); dan
  memastikan resume single-stream berkas utuh melakukan `sync_file` + laporan
  progres akhir sebelum `rename`.

### Changed

- **Batas input URL manual & format ETA panjang.** `MAX_URL_INPUT` pada dialog
  tambah URL diselaraskan ke `8192` byte (setara jalur browser/socket), dan
  tampilan `ETA` di panel detail memakai `format_duration` sehingga unduhan
  `>= 100 menit` tampil sebagai `ETA h:mm:ss`.

## [0.23.0] - 2026-12-16

### Changed

- **Hot-path `WorkCoordinator` `O(1)` & akuisisi mutex tunggal per paket.**
  Karena `WorkCoordinator::segments` bersifat append-only, indeks `Vec` segmen
  dicari sekali di awal attempt (`segment_lookup`) sehingga operasi klaim,
  flush, rollback, dan penandaan selesai berjalan `O(1)`. Klaim byte dan
  pengecekan snapshot progres TUI digabung dalam satu akuisisi mutex
  (`claim_bytes_and_progress_at`), memangkas kunci mutex per paket TCP dari 2
  menjadi 1 tanpa alokasi `Vec` saat interval 75 ms belum lewat.
- **Fast-path lock-free untuk throttle sidecar `dlm-chunks`.** `persist_layout`
  kini memeriksa cap waktu atomik (`last_persist_ms` + `persist_epoch`) sebelum
  menyentuh `layout_lock` dan `coordinator` pada penyimpanan periodik, sehingga
  flush cepat tidak lagi memicu kontensi mutex ganda setiap buffer.
- **Pipa double-buffer `pwrite` & ukuran buffer tulis adaptif (256 KiB → 2 MiB).**
  `PwritePipe` menumpang-tindihkan pembacaan paket TCP dengan maksimal satu
  penulisan `spawn_blocking` di latar belakang per worker (seluruh jalur batal,
  error, dan akhir attempt selalu menunggu penulisan aktif selesai sebelum
  kembali). Target buffer menyesuaikan kecepatan pengisian (`<= 100 ms` digandakan
  hingga 2 MiB, `>= 500 ms` diturunkan kembali ke 256 KiB). Jalur single-stream
  untuk berkas `>= 4 MiB` kini memakai buffer `1 MiB`.

## [0.22.0] - 2026-12-16

### Added

- **Header HTTP ramah-CDN & opsi penerusan `User-Agent` browser.** Klien HTTP
  kini mengirim header bawaan `Accept: */*` dan `Accept-Language: en-US,en;q=0.9`
  (tanpa memaksa `Accept-Encoding: gzip` agar isi biner/Content-Range tetap
  akurat). Ditambahkan opsi konfigurasi `forward_browser_user_agent` (default
  `false`, ditampilkan di layar Info Config sebagai `Fwd UA`) beserta jalur
  `user_agent` opsional end-to-end dari ekstensi browser (`background.js`) ->
  `dlm-host.py` -> `server.rs` -> `app.rs` -> `download.rs`. Nilai dibatasi
  maksimal 512 byte UTF-8, menolak karakter kontrol sebelum `trim()`, hanya
  hidup di memori (tidak disimpan ke SQLite), dan dipakai hanya bila opsi
  config diaktifkan.
- **Migrasi otomatis `.part.N` lama ke berkas tunggal `pwrite`.** Saat
  melanjutkan unduhan multi-chunk dari format v0.21.0 atau lebih awal,
  `migrate_legacy_parts_if_present` menyalin part lama sekali saja ke
  `<nama>.dlm-part` (melalui berkas sementara `.dlm-part.migrate`) dan menulis
  sidecar state `dlm-pwrite-v1` sebelum menghapus `.part.N`.

### Changed

- **Penulisan offset langsung (`pwrite`) menggantikan fase `.part.N` + merge.**
  Seluruh worker chunk kini menulis paralel langsung ke offset masing-masing
  pada satu berkas sementara `<nama>.dlm-part` yang disiapkan via `set_len`
  (`write_all_at` di Unix, fallback portable non-Unix), memakai buffer 256 KiB
  reusable per worker melalui `spawn_blocking`. Hal ini memangkas I/O disk
  pasca-unduh dari 2× menjadi 1× dan menghilangkan jeda penyalinan/merge untuk
  berkas multi-GB.
- **Format sidecar `<nama>.dlm-chunks` versi `dlm-pwrite-v1`.** Sidecar kini
  mencatat header ukuran total dan offset `flushed` per segmen (terpisah dari
  `claimed` sehingga kegagalan `pwrite` tidak pernah melompati byte) dengan
  throttle penulisan 1 detik (dan dipaksa pada inisialisasi, split, retry,
  jeda, serta pembatalan). Finalisasi memverifikasi seluruh segmen lengkap dan
  kontigu, menjalankan `sync_all`, me-`rename` atomik ke berkas akhir, lalu
  menghapus sidecar.
- **Pembersihan sisa file unduhan diperluas.** `remove_part_files` kini turut
  menghapus `<nama>.dlm-part` dan `<nama>.dlm-part.migrate` saat tugas dihapus.

## [0.21.0] - 2026-12-16

### Added

- **Segmentasi dinamis (work stealing) untuk unduhan multi-chunk.** Worker yang
  lebih dulu menuntaskan rangenya kini otomatis membelah dua sisa terbesar dari
  segmen yang masih aktif (minimal sisa 1 MiB agar tidak memicu overhead HTTP
  berlebih, dengan batas aman 128 segmen). Tata letak segmen disimpan atomik di
  berkas sidecar `<nama>.dlm-chunks` agar resume setelah berhenti/restart tetap
  menyambung akurat dan dibersihkan otomatis saat merge atau hapus tugas.
  Proyeksi progress tetap dipetakan ke bucket `num_chunks` awal sehingga format
  event, tampilan bar `C0..CN`, dan skema database tidak berubah.
- **Progress live di tengah segmen HLS.** Selama segmen HLS sedang diunduh,
  penghitung byte in-flight (`AtomicU64` + guard RAII) memancarkan pembaruan
  berkala setiap 150 ms sehingga angka kecepatan dan ETA tidak lagi membeku
  sampai satu segmen tuntas.
- **Tampilan Mbps di panel detail & petunjuk konfigurasi lama.** Panel detail
  menampilkan laju unduhan dalam `(X.X Mbps)` berdampingan dengan satuan
  `MB/s`, dan log diagnostik memberi petunjuk saat `config.toml` lama masih
  memakai `num_chunks < 8`.

### Changed

- **Optimasi pipeline HLS.** Menghapus `fsync` per segmen (sinkronisasi penuh
  tetap dijalankan sekali pada berkas gabungan akhir) dan memindahkan dekripsi
  AES-128-CBC ke batch `256 KiB` pada blocking threadpool (`spawn_blocking`)
  agar penerimaan jaringan tidak terhambat komputasi dekripsi software.
- **Tuning koneksi awal & ambang multi-chunk.** Ambang aktivasi multi-chunk
  diturunkan dari 1 MiB menjadi 256 KiB (`MULTI_CHUNK_MIN_SIZE`). Jeda awal
  antar-worker dihilangkan untuk `num_chunks <= 8`, dan dipangkas menjadi
  `(index * 10).min(150) ms` untuk `num_chunks > 8`.
- **Satuan kecepatan desimal SI & EMA adaptif.** `format_speed` kini memakai
  basis desimal SI (`1 MB/s = 1_000_000 B/s = 8 Mbps`) selaras dengan
  `bandwidth_limit_bps` dan angka speedtest/ISP; kolom kecepatan di daftar
  dilebarkan ke 9 karakter. Perhitungan kecepatan diperbarui setiap 250 ms
  dengan EMA adaptif (`alpha = 0.60` saat ramp-up, `0.35` saat stabil).

## [0.20.0] - 2026-11-29

### Added

- **Retry mandiri per-chunk dengan resume tepat dari byte terakhir.** Gangguan
  sementara pada satu chunk (TCP reset, `read_timeout`, koneksi terputus di
  tengah stream, HTTP 408/425/429/5xx) kini hanya menyambung ulang chunk yang
  bermasalah sambil membiarkan chunk lain terus mengunduh penuh tanpa terputus.
  Penghitung kegagalan berturut-turut otomatis di-reset setiap kali sebuah
  percobaan berhasil maju minimal 64 KiB (hingga batas aman 32 kali sambung
  ulang per chunk), sehingga unduhan multi-GB pada jaringan tidak stabil tetap
  tuntas otomatis.
- **Dukungan header `Retry-After` & jitter deterministik per koneksi.** Status
  HTTP `429`/`503` dengan header `Retry-After` dihormati otomatis (dibatasi
  1–30 detik) dan retry eksponensial memakai jitter berbeda antar chunk agar
  tidak menghantam CDN secara serentak.
- **HTTP client bersama di seluruh sesi (`Downloader::build_client` &
  `with_client`).** Satu `reqwest::Client` dibagi ke seluruh probe dan unduhan
  sehingga koneksi TCP/TLS hangat hasil `probe()` langsung terpakai ulang tanpa
  handshake TLS dan inisialisasi pool ulang per task.

### Changed

- **I/O tulis disk ber-buffer 256 KiB (`BufWriter`).** Jalur multi-chunk,
  single-stream, dan segmen HLS kini menulis lewat buffer 256 KiB alih-alih
  memicu satu syscall blocking per paket TCP (4–16 KiB), memangkas overhead
  syscall 16×–64× sekaligus tetap meng-`flush` penuh sebelum jeda, retry, atau
  rename.
- **Penggabungan berkas zero-copy (`copy_file_range`).** `merge_chunks` dan
  `merge_segments` kini menggabungkan part/segmen di thread blocking lewat
  `std::io::copy` antar `std::fs::File` (memakai `copy_file_range(2)` di Linux)
  alih-alih menyalin 8 KiB per iterasi lewat threadpool Tokio — puluhan kali
  lebih cepat untuk berkas multi-GB dengan jaminan atomis `.merge-tmp` +
  `fsync` + `rename` yang sama.
- **Eliminasi backpressure channel TUI & lock mati di hot path jaringan.**
  Mutex `progress` yang tidak pernah dibaca di `download_chunked` dihapus,
  event `ChunkProgress` di-throttle per 75 ms memakai `try_send` non-blocking
  (dengan kirim terjamin saat jeda/selesai), dan kapasitas channel event `App`
  dinaikkan dari 512 ke 2048.
- **Tuning jaringan & paralelisme default.** `Client` kini menyalakan
  `tcp_nodelay(true)`, `tcp_keepalive(20s)`, `read_timeout(30s)` (4× lebih
  cepat mendeteksi soket macet dibanding 120s), `pool_max_idle_per_host(32)`,
  dan `pool_idle_timeout(60s)`; stagger chunk dipangkas dari `100 ms × indeks`
  menjadi `25 ms × indeks` (maks 250 ms); default `num_chunks` naik dari 4 ke 8
  dengan bar progress chunk adaptif di TUI; `MAX_SEGMENT_ATTEMPTS` naik 4 → 6
  dan `MAX_DOWNLOAD_RETRIES` naik 3 → 5; profil release menambahkan
  `codegen-units = 1`.
- **Perhitungan kecepatan & ETA lebih halus (EMA).** `recalculate_speed` memakai
  exponential moving average (`alpha = 0.35`) agar angka tidak berloncatan liar
  pada jaringan bursty namun tetap meluruh cepat ke 0 saat koneksi macet.
- **Pembatalan instan pada soket macet.** `.send()`, `stream.next()`, dan
  `limiter.acquire()` di seluruh jalur unduhan kini dibungkus `tokio::select!`
  dengan `CancellationToken` sehingga `[p]` (jeda) dan `[d]` (hapus) merespons
  dalam hitungan milidetik walau koneksi sedang menggantung.

### Fixed

- **Rantai error multi-chunk sebelumnya terhapus sehingga auto-retry tidak
  pernah jalan.** `download_chunked` dulunya membungkus kegagalan dengan
  `anyhow!("Chunk {} gagal: {:#}", i, e)` yang membuang tipe `TransientError`
  dan `reqwest::Error`, membuat `is_transient_error()` selalu mengembalikan
  `false`. Kini rantai error dipertahankan via `.context(...)`, `download_chunked`
  memakai `JoinSet` + child token untuk deteksi fail-fast serta flush bersih
  pada chunk lain, dan `is_transient_error()` memeriksa seluruh `err.chain()`
  termasuk `reqwest::Error::is_request()` serta `io::ErrorKind` jaringan
  sementara (`ConnectionReset`, `UnexpectedEof`, `BrokenPipe`, dll.).

## [0.19.1] - 2026-11-29

### Fixed

- **Status unduhan berubah menjadi `ERROR: Worker berhenti tanpa hasil` padahal
  download masih berjalan normal di latar belakang.** Saat probe selesai normal,
  event `Probed` langsung memindahkan task ke `Downloading` dan men-spawn worker
  unduhan baru sebelum `spawn_exit_guard` milik probe sempat mengirim
  `WorkerExited`. Karena `WorkerExited` belum membawa identitas worker,
  `handle_event` mengira worker unduhan yang baru mulai itu telah mati, lalu
  menimpa statusnya menjadi `Error` dan melepas `cancel_token` tanpa
  membatalkan chunk-chunk yang sedang berjalan. Setiap worker (probe maupun
  download) kini diberi nomor generasi monotonik `worker_id` yang dicocokkan
  terhadap `DownloadTask::active_worker` lewat `expects_worker_exit()`, sehingga
  `WorkerExited` terlambat milik probe atau worker lama yang dijeda diabaikan
  tanpa mengganggu unduhan aktif.
- **Event `Paused` terlambat dari worker lama tidak lagi menimpa worker baru
  setelah pause lalu cepat-cepat resume.** Handler `DownloadEvent::Paused` kini
  hanya menyentuh task yang memang masih berstatus `Paused`, dan `[p]` langsung
  melepas `cancel_token` + `active_worker` saat menjeda.

## [0.19.0] - 2026-11-29

### Added

- **Pengambilalihan unduhan browser satu klik (*one-click takeover*, seperti
  IDM).** Mengklik tombol download biasa di browser kini otomatis mengambil
  alih unduhan ke DLM — tidak perlu lagi selalu klik kanan → *Download with
  DLM*. Ekstensi menahannya lebih dulu (`pause`), mengirim URL + `Referer` +
  cookie sesi ke DLM, lalu baru membatalkan & menghapus entri browser sesudah
  DLM menjawab `ok`. Kalau DLM tidak berjalan atau tidak merespons dalam
  1,5 detik, unduhan di-`resume` ke browser tanpa ada berkas yang hilang.
  Skema `blob:`/`data:`/`chrome-extension:`, unduhan milik ekstensi lain
  (`byExtensionId`), berkas yang sudah selesai sebelum ditahan, serta manifest
  streaming (`.m3u8`/`.mpd`, yang ditangani panel stream atau klik kanan)
  dilewati.
- **Sakelar takeover dan status DLM langsung di panel popup.** Panel ekstensi
  kini menampilkan lencana status aplikasi DLM desktop (`DLM aktif` / `DLM
  mati`) lewat pesan `{"ping": true}` ke `dlm-host.py` tanpa menambah task,
  serta sakelar *Ambil alih unduhan browser* (`takeover` di
  `chrome.storage.local`, default aktif) di atas daftar video halaman dan
  media jaringan HLS/DASH.
- **Deduplikasi URL untuk sumber otomatis (`UrlSource::Browser` dan
  `UrlSource::Clipboard`).** URL yang masih dalam perjalanan (`Probing`,
  `Queued`, `Downloading`, `Paused`, `Merging`) — baik URL asli maupun URL
  final hasil redirect — tidak didaftarkan dua kali jika dikirim berulang oleh
  takeover atau clipboard. Status `Completed` dan `Error` tetap diizinkan
  diunduh ulang, dan input manual lewat `[a]` selalu diizinkan (dengan catatan
  di log `[l]`).
- **`docs/ARCHITECTURE.md`** — peta arsitektur lengkap DLM (Rust core, HLS +
  AES-128 streaming, protokol socket, native host, ekstensi browser, serta
  invarian keamanan).
- **`tests/extension_test.js` dan `tests/preflight.sh`** — uji perilaku
  takeover (`pause → native → cancel → erase`, fallback `resume`, timeout,
  dedup id, filter skema/manifest, menu klik kanan, serta penerusan pesan
  `dlm-video`) yang ikut dijalankan di CI, plus skrip preflight lokal satu
  perintah untuk semua pemeriksaan CI (`--tanpa-rust` bila tanpa toolchain).

### Changed

- **Permission `"downloads"` ditambahkan** pada kedua manifest ekstensi
  (`manifest.json` dan `manifest.firefox.json`, tetap sejajar), dan
  `"minimum_chrome_version": "96"` ditetapkan di `manifest.json`.
- **Pesan `{"ping": true}` di `browser/dlm-host.py`** memeriksa hidup-matinya
  socket DLM secara cepat tanpa membuat task atau membanjiri log.

### Fixed

- **`config.toml` yang sintaksnya rusak tidak lagi membuat DLM gagal start.**
  Isi yang rusak disalin ke `config.toml.invalid` (tidak ada pengaturan user
  yang hilang), alasannya dicetak ke terminal **dan** dicatat ke log `[l]`,
  lalu default dipakai dan ditulis ulang sehingga start berikutnya normal.
- **Kunci config yang salah ketik tidak lagi diabaikan diam-diam.**
  `unknown_keys()` memeriksa TOML secara rekursif terhadap `Config::default()`
  (termasuk `[theme]` dan `[hyprland]`) dan melaporkan kunci asing ke log `[l]`.
- **Dialog `[a]` tetap terbuka dan menampilkan alasan saat URL ditolak.**
  Salah ketik URL (kosong, lupa `http(s)://`, atau > 8192 byte) tidak lagi
  menghapus ketikan; baris bantuan diganti pesan error berwarna `theme.error`
  dan hilang kembali begitu user mengetik atau menempel teks baru.
- **Notifikasi browser & clipboard hanya muncul bila URL benar-benar diterima**
  (dan menghormati `config.notifications`). URL duplikat atau cacat tidak lagi
  memunculkan notifikasi palsu.
- **Sisa `.part.N` dan direktori segmen `.segments/` setelah `[d]` pada unduhan
  aktif kini dibersihkan tuntas.** Task yang dihapus dicatat di
  `App::removed_paths` (maks 64 entri); saat event terminal dari worker-nya
  (`Paused`/`Completed`/`Error`/`WorkerExited`) tiba, `remove_part_files`
  dijalankan ulang tanpa menyentuh berkas final bila unduhan sempat selesai.
- **Cookie sesi dibersihkan dari memori saat unduhan `Completed`** (tetap
  disimpan saat `Error` agar `[r]` bisa mengulang situs ber-login).
- **`centered_rect` dan overlay pendek diperbaiki.** Perhitungan lebar memakai
  `u32` (mencegah overflow `u16` di terminal sangat lebar), tinggi di-clamp ke
  area terminal, dan `fit_lines()` menjaga baris petunjuk `[any key] Close`
  tetap terlihat di overlay Config dan Statistik pada terminal pendek.

## [0.18.0] - 2026-11-28

### Added

- **Stream HLS `AES-128` bisa diunduh** (M4 butir 4a). `#EXT-X-KEY:METHOD=AES-128`
  menyebut URI kunci, dan SELURUH segmen adalah ciphertext AES-128-CBC penuh
  dengan padding PKCS#7 — jadi membukanya tidak perlu tahu apa pun tentang isi
  segmennya, dan kuncinya memang tersedia di playlist (beda dengan DRM, yang
  kuncinya tidak pernah diekspos ke halaman). Sampai 0.17.0 playlist seperti ini
  ditolak walau downloader segmennya sudah ada.
- **`src/aes.rs`** — AES-128 lengkap ditulis sendiri: ekspansi kunci, ronde maju
  (dipakai hanya di tes, sebagai pasangan round-trip), ronde inversi (yang dipakai
  produksi), CBC, dan pemeriksaan PKCS#7. Ini bukan pilihan gaya: CI memakai
  `--locked` dan crates.io tidak tersedia, jadi crate `aes`/`cbc` tidak bisa
  ditambah, sedangkan shell out ke `openssl` melanggar "tanpa ffmpeg, tanpa proses
  anak" dan mengembalikan masalah argv — URI kunci serta cookie akan terbaca user
  lokal lain lewat `/proc/<pid>/cmdline`.
- **Kunci diunduh sekali per URI**, sebelum jendela paralel dibuka, dengan
  `Referer` dan cookie halaman yang sama seperti yang dikirim ke segmen (URI kunci
  biasanya dijaga perlindungan hotlink yang sama), timeout 30 detik, dan byte-nya
  ikut dihitung `RateLimiter`. Jawabannya ditolak kalau `Content-Length`-nya di
  atas 64 KB (halaman login yang menyamar sebagai kunci), kalau body-nya lewat
  batas itu sambil diterima, dan kalau panjangnya bukan tepat 16 byte. Pagar yang
  kedua ada karena jawaban `Transfer-Encoding: chunked` tidak mengumumkan
  panjangnya, jadi `Content-Length` tidak selalu bisa dibaca lebih dulu. Sekali
  per URI bukan sekadar penghematan: server kunci yang memakai nonce sekali pakai
  bisa membalas kunci BERBEDA untuk permintaan kedua, dan segmen yang tadinya
  benar jadi tidak terbuka. Fase ini memeriksa token pembatalan di tiap URI, jadi
  [p] menghentikan unduhan saat itu juga — playlist dengan rotasi kunci bisa
  menyebut puluhan URI, dan satu permintaan boleh memakan 30 detik dikali empat
  percobaan.
- **IV mengikuti RFC 8216 §5.2**: atribut `IV=0x…` menang; kalau playlist tidak
  menyebutnya, dipakai nomor urut segmen (`#EXT-X-MEDIA-SEQUENCE` + posisinya di
  daftar `#EXTINF`) sebagai 16 byte big-endian. Rotasi kunci di tengah playlist
  ikut didukung — kunci yang berlaku untuk satu segmen adalah `#EXT-X-KEY`
  terakhir sebelum segmen itu.
- **Dekripsi mengalir, bukan menampung.** `SegmentDecryptor` hanya menyimpan sisa
  yang belum genap satu blok (maksimal 15 byte), IV yang sedang berjalan, dan SATU
  blok terakhir yang ditahan sampai aliran selesai karena di situlah padding
  berada. Jadi pemakaian memori tidak bergantung pada ukuran segmen maupun lebar
  jendela paralel, dan part file selalu berisi plaintext: resume tidak pernah
  menggabungkan ciphertext dengan plaintext, dan unduhan yang dilanjutkan sesudah
  token kuncinya kedaluwarsa tetap bisa selesai.
- **Panel browser menawarkan tombol kirim untuk `AES-128`.** `popup.js` menyaring
  metode kunci lewat `unsupportedKeyMethods()` dengan aturan yang sama persis
  seperti `KeyMethod::is_supported` di `src/stream.rs`, karena tombol di panel
  menjanjikan apa yang akan dilakukan DLM.

### Changed

- **Penolakan stream terenkripsi sekarang menyebut metodenya dan batasnya.**
  `ManifestSummary` mendapat `unsupported_key: Option<String>` di samping
  `encrypted: bool`, karena satu boolean tidak bisa membedakan "terenkripsi tapi
  bisa dibuka" dari "terenkripsi dan tidak bisa": pesannya menjadi *playlist
  terenkripsi dengan SAMPLE-AES; yang bisa dibuka DLM sendiri hanya AES-128
  (#EXT-X-KEY:METHOD=AES-128)*. `SAMPLE-AES` tetap ditolak — yang terenkripsi di
  sana hanya sebagian NAL unit, jadi mendekripsi seluruh segmen sebagai CBC tidak
  menghasilkan video.
- **Peringatan di panel untuk stream `AES-128` berubah dari penolakan menjadi
  penjelasan** ("DLM mengunduh kuncinya dari URI di playlist dan membuka
  segmennya sendiri"), dan peringatan live tidak lagi tertutup olehnya: stream
  live yang terenkripsi sekarang mengatakan keduanya, karena "snapshot, bukan
  seluruh siaran" menentukan apa yang didapat user.
- **Kunci yang salah dilaporkan sebagai kunci yang salah.** Kegagalan padding
  berbunyi `kunci atau IV salah untuk segmen ini: byte terakhir 0x4b, di luar
  0x01..0x10` dan sengaja TIDAK dibungkus `TransientError`: empat percobaan ulang
  dengan kunci yang sama tidak akan pernah berhasil, jadi retry hanya menunda
  satu-satunya informasi yang dibutuhkan user.

### Fixed

- **`#EXT-X-MEDIA-SEQUENCE` tidak lagi diabaikan parser.** Tag-nya jatuh ke lengan
  `_ => {}`, jadi nomor urut segmen selalu dianggap mulai dari 0. Untuk playlist
  tanpa enkripsi itu tidak berpengaruh; untuk playlist `AES-128` itu berarti IV
  yang salah di setiap segmen dan berkas hasil yang tidak bisa diputar. Nilainya
  yang bukan angka sekarang dilaporkan sebagai error, bukan diam-diam jadi 0.

### Security

- Kunci AES-128 hanya hidup di memori dan tidak pernah dipersisten: tidak ke
  `downloads.db`, tidak ke log diagnostik (yang dicatat hanya jumlah segmen
  terenkripsi dan jumlah URI kunci), dan tidak ke argv proses mana pun karena
  tidak ada proses anak. Cookie tetap hanya dikirim ke origin asalnya
  (`Cookie::applies_to`), termasuk pada request kunci.
- **URI kunci tidak dicetak utuh ke log.** Ringkasan playlist (`🎬 HLS …`)
  menyebut dari mana kuncinya diminta karena itu yang berguna saat mendiagnosis
  403, tapi URI kunci rutin membawa token sesi di query string-nya — jadi yang
  dicetak dipotong seperti URL segmen di string yang sama. Byte kuncinya tidak
  punya jalur ke log sama sekali: yang tercatat hanya jumlahnya.

Tes: 32 tes Rust baru sehingga 228 — 16 di `src/aes.rs`, 15 di jalur unduhan dan
dekripsi, 1 di parser. Vektor ujinya terbitan resmi (FIPS-197 Lampiran B, vektor
all-zero, SP 800-38A F.2.1 CBC-AES128.Decrypt) dan fixture segmennya dibangkitkan
pycryptodome lalu didekripsi balik sebelum dipakai, jadi tidak ada satu pun tes
yang membandingkan `src/aes.rs` dengan keluarannya sendiri. Panel browser bertambah
7 pemeriksaan sehingga 305. Satu pelajaran yang layak dicatat di
`docs/rencana-fitur-download-video.md` §6.5: rencana awalnya "setengah AES" —
menyusun dekripsi CBC dari cipher maju, `P_i = E_K(C_i) ⊕ C_{i-1}` — dan itu
keliru, karena bentuk tersebut adalah CBC *enkripsi*; dekripsinya
`P_i = D_K(C_i) ⊕ C_{i-1}` (FIPS-197 §5.3), jadi tabel inversi dan ketiga ronde
inversnya wajib ada. Kekeliruan itu tertangkap oleh oracle Python sebelum satu
baris pun masuk repo.

## [0.17.0] - 2026-11-28

### Added

- **Segmen HLS diambil lewat jendela paralel** (M4 butir 4d). Sampai 0.16.0
  segmen diunduh satu per satu, jadi di koneksi yang lambat PER SAMBUNGAN —
  bukan lambat secara total — sebagian besar waktunya habis untuk bolak-balik
  request, bukan untuk mengunduh. Lebar jendelanya memakai `num_chunks` dari
  config (default 4, dibatasi 1..=32): knob "berapa koneksi paralel untuk SATU
  unduhan" itu sudah ada, sudah di-clamp, dan sudah terdokumentasi, jadi
  unduhan stream tidak memperkenalkan angka ajaib maupun key config baru.
- **`segment_window()`**, satu fungsi kecil yang menjamin lebarnya tidak pernah
  0. Ini bukan hiasan: `buffer_unordered(0)` tidak pernah menghasilkan item
  sama sekali, jadi jendela nol bukan "satu segmen pada satu waktu" melainkan
  unduhan yang menggantung selamanya tanpa error apa pun. `Config` sudah
  meng-clamp `num_chunks`, tapi `Downloader` bisa dibangun dari angka mana pun.

Yang dijaga supaya paralel tidak mengubah HASILnya, masing-masing dengan
tesnya sendiri:

- Urutan penggabungan adalah urutan PLAYLIST, bukan urutan selesai. Nama part
  file diturunkan dari indeks segmen, jadi tidak mungkin ada dua penulis untuk
  satu berkas, dan `merge_segments` membaca menurut `plan`.
- `RateLimiter` tetap global: batas bandwidth pilihan user adalah satu angka
  untuk seluruh jendela, bukan dikalikan per segmen. Menaikkan `num_chunks`
  mempercepat unduhan, bukan melewati batasnya.
- Pause di tengah jendela menjatuhkan segmen yang sedang terbang. Part file-nya
  tertinggal dan TIDAK di-rename, jadi resume mengulang segmen itu dari awal —
  segmen setengah jadi tidak pernah terlihat lengkap.
- Satu segmen yang gagal membatalkan seluruh unduhan, karena video yang bolong
  di tengah lebih merusak daripada tidak ada video dan ukurannya tidak
  mengkhianati. Pesan errornya tetap menyebut nomor di playlist walau yang
  kembali lebih dulu ke loop adalah kegagalan itu.
- Resume menyaring segmen yang sudah utuh SEBELUM jendela dibuka, jadi segmen
  dari sesi sebelumnya tidak ikut diminta ulang.

Tes: 6 tes Rust baru sehingga 196. Yang membuktikan "paralel" bukan berkas
hasilnya — berkas yang benar bentuknya sama saja apakah segmennya diambil satu
per satu atau bertiga — melainkan server uji, yang sekarang bisa menahan
jawaban dan melaporkan puncak request yang dilayani bersamaan beserta urutan
pelepasannya (`serve_holding` → `TestServer`). Pembatalan di tengah jendela
tidak mengandalkan tidur sekian milidetik: token-nya dikirim sesudah puncak
in-flight benar-benar mencapai lebar jendelanya, jadi tesnya tidak gagal di
mesin lambat dan tidak lulus tanpa menguji apa pun di mesin cepat. Seluruh tes
stream yang sudah ada tetap berjalan di jendela 1 lewat `run_download`, jadi
artinya tidak berubah walau jalur kodenya sekarang sama; tes jendela lebar
memanggil `run_download_window`.

## [0.16.0] - 2026-11-28

### Added

- **Pemilih kualitas stream HLS.** Kartu stream di panel browser sekarang memuat
  `<select>` berisi tangga kualitas master playlist (`1920x1080 5.0 Mbps`,
  `1280x720 2.4 Mbps`, …) dengan pilihan default "Otomatis — kualitas terbaik".
  Yang dikirim ke DLM adalah **batas bitrate** dalam bit/detik, bukan nomor
  variant: DLM membaca master playlist-nya sendiri lalu mengambil kualitas
  terbaik yang tidak melewati batas itu. Bentuk ini dipilih karena panel dan DLM
  membaca playlist pada waktu yang berbeda dan isinya bisa berubah di antaranya
  (token diperbarui, kualitas ditambah) — batas bitrate tetap berarti hal yang
  sama walau daftarnya bergeser, dan tidak pernah gagal: batas di bawah semua
  variant menghasilkan kualitas terkecil, bukan penolakan.
- **Protokol socket mendapat key opsional `max_bandwidth`** (aditif: tanpa key
  itu perilakunya persis seperti sebelumnya). Nilainya disaring di TIGA lapisan
  dengan aturan yang sama — `popup.js` (`ceilingFor`), `background.js`
  (`cleanBandwidth`), `browser/dlm-host.py` (`clean_max_bandwidth`) — lalu
  sekali lagi di `src/server.rs`: hanya bilangan bulat positif sampai
  `MAX_BANDWIDTH_LIMIT` (2 Gbps) yang diteruskan, sisanya dibuang tanpa membuat
  request ditolak.
- **Kualitas yang terpilih terlihat di TUI**, bukan hanya di log: baris detail
  stream sekarang `🎬 HLS · 1920x1080 @ 4800 kbps · segmen 12/480 · durasi
  48:10` (`ManifestSummary::quality`). Log master playlist ikut menyebut batasnya
  — `🎬 HLS master (batas 1500 kbps): …` — supaya "dipilih 640x360" terbaca
  sebagai permintaan user, bukan sebagai kesalahan DLM.
- **Batas bitrate dipersisten** di kolom `max_bandwidth` (migrasi aditif ke-6):
  pilihan user bukan hasil probe yang bisa dihitung ulang, jadi task yang antri
  lalu dijalankan sesudah restart — atau di-`[r]` retry — tetap menghormatinya.

### Fixed

- **Angka 0 tidak pernah sampai ke pemilihan kualitas.** Bagi `pick_variant`,
  "tidak ada batas" dan "batas 0 bit/detik" adalah dua hal yang sangat berbeda:
  yang pertama mengambil kualitas terbaik, yang kedua mengambil kualitas
  TERENDAH (ia memang tidak pernah menolak). Karena itu 0 dibuang di ketiga
  lapisan browser dan di `src/server.rs`, dan `ceiling_or_none` di `src/app.rs`
  menerjemahkan 0 dari kolom DB kembali menjadi "tidak dibatasi" — tanpa itu
  seluruh riwayat lama diam-diam turun ke kualitas terendah sesudah upgrade.

Tes: 9 tes Rust baru (label kualitas memakai angka yang benar-benar dipakai
memilih; batas bitrate sampai ke variant yang lebih rendah dan isi berkasnya
diperiksa; batas di bawah semua variant tetap mengunduh yang terkecil; parsing
`max_bandwidth` termasuk batas atasnya; round-trip SQLite; `ceiling_or_none`;
baris detail TUI) sehingga 190 tes Rust. Di sisi browser: 17 assertion
`cleanBandwidth`, 20 assertion panel (tangga kualitas, "otomatis" = null, isi
payload), dan 13 tes end-to-end native host terhadap mock server yang meniru
`parse_request`.

## [0.15.0] - 2026-11-28

### Added

- **Dukungan `#EXT-X-BYTERANGE`.** Playlist HLS boleh memotong SATU berkas besar
  menjadi banyak segmen — bentuk yang umum pada fMP4 dan pada arsip siaran.
  Rentang byte tiap segmen sekarang di-parse dan diminta lewat header `Range`,
  termasuk dua bentuk yang mudah salah:
  - `#EXT-X-BYTERANGE:<panjang>` tanpa `@<offset>` berarti "lanjutkan dari byte
    sesudah segmen sebelumnya", dan hanya sah kalau URI-nya sama dengan URI
    segmen sebelumnya (RFC 8216 §4.3.2.2). Untuk URI yang berbeda DLM gagal
    dengan pesan, bukan menebak offset dan mengambil byte milik berkas lain.
  - `BYTERANGE="…"` sebagai atribut `#EXT-X-MAP`, jadi init segment fMP4 juga
    boleh berupa potongan berkas.
  Penanda resume tidak berubah: tiap segmen tetap menempati satu berkas sendiri
  di direktori kerja yang isinya byte rentang itu, jadi aturan "berkas tanpa
  akhiran `.part` = segmen utuh" berlaku apa adanya.

### Fixed

- **Playlist `#EXT-X-BYTERANGE` tidak lagi diunduh berulang kali.** Sampai
  0.14.0 parser mengabaikan tag itu sama sekali: setiap segmen mengunduh SELURUH
  berkas lalu menggabungkannya, jadi hasilnya berukuran berlipat dan tidak bisa
  diputar — tanpa satu pesan pun, karena unduhannya tercatat "berhasil". Ini
  sebabnya BYTERANGE masuk sebagai perbaikan bug, bukan sekadar fitur baru.
- **Server yang mengabaikan `Range` ditolak untuk segmen ber-rentang.** Balasan
  200 berisi seluruh berkas, bukan segmen itu, jadi DLM gagal dengan pesan yang
  menyebut Range-nya daripada menyimpan byte yang salah. Balasan 206 untuk
  rentang yang BERBEDA dari yang diminta juga ditolak — pola yang sama dengan
  jalur unduhan berkas — dan panjang jawaban diperiksa terhadap playlist,
  sehingga segmen yang terpotong dikenali saat itu juga (lalu di-retry) bukan
  dari video yang patah sesudah ratusan segmen digabung.
- **Angka `#EXT-X-BYTERANGE` yang rusak ditolak, bukan diabaikan.** `abc`, `4@`,
  `@10`, `4@abc`, dan panjang 0 semuanya gagal dengan pesan yang menyebut
  tag-nya; menebak angka berarti mengambil byte milik segmen lain dan
  menghasilkan video yang patah di tempat yang tidak bisa ditebak user.
- Ringkasan playlist di log diagnostik kini menyebut kalau segmennya dipotong
  dari berkas bersama, karena cara mengambilnya berbeda (header Range wajib).

Tes: 7 tes unit parser (offset eksplisit, lanjutan tanpa offset, URI berbeda,
segmen pertama tanpa pendahulu, enam nilai rusak, `#EXT-X-MAP`, header `Range`
yang inklusif di kedua ujung, penyebutan di ringkasan) dan 2 tes end-to-end
terhadap server HTTP loopback — tiga segmen dipotong dari satu berkas 20 byte
dan hasil gabungnya harus persis 14 byte pertama dalam urutan playlist, plus
penolakan server yang mengabaikan Range. Server uji sekarang bisa menghormati
`Range` (206 + `Content-Range`) lewat `serve_with(routes, true)`; defaultnya
tetap mengabaikan Range, supaya seluruh tes lama melihat server yang sama
persis seperti sebelumnya.

## [0.14.0] - 2026-11-28

### Added

- **Unduh stream HLS, semuanya native Rust — tanpa `ffmpeg`, tanpa proses anak.**
  Fase 3 di `docs/rencana-fitur-download-video.md` dikerjakan sebagai **Opsi B
  murni**: modul baru `src/stream.rs` mengenali dan mem-parse playlist, dan
  `src/download.rs` mengunduh segmen satu per satu lalu menyambungnya. Alasan
  memilih jalur ini daripada memanggil `ffmpeg` tercatat di dokumen rencana:
  resume per segmen, `RateLimiter` global, pause/cancel lewat
  `CancellationToken`, dan progres yang akurat semuanya sudah ada di DLM dan
  tetap berlaku apa adanya, sedangkan proses anak tidak bisa memakai satu pun
  dari itu — dan cookie di argv proses anak terbaca semua user lokal lewat
  `/proc/<pid>/cmdline`, yang memaksa adanya proxy header loopback hanya untuk
  menyembunyikannya.
  - **Pengenalan manifest mendahulukan Content-Type, lalu ekor path.**
    `FileInfo` sekarang membawa `manifest: Option<ManifestSummary>`, diisi saat
    probe (HEAD maupun GET ber-`Range`) mengenali `application/vnd.apple.mpegurl`
    atau URL berakhiran `.m3u8`/`.m3u`/`.mpd`. Banyak server mengirim playlist
    sebagai `application/octet-stream`, dan banyak pula yang menyajikan manifest
    tanpa ekstensi di URL-nya (`/manifest?token=…`) — kedua arah itu harus
    tertangkap, karena kalau tidak DLM menyimpan berkas TEKS berisi playlist
    dengan ekstensi video.
  - **Master playlist diselesaikan saat probe.** Kualitas terbaik dipilih, lalu
    media playlist-nya dibaca sehingga jumlah segmen, durasi, dan container hasil
    penggabungan sudah diketahui sebelum unduhan dimulai. Peringkatnya memakai
    `AVERAGE-BANDWIDTH` kalau SELURUH variant menyatakannya dan kembali ke
    `BANDWIDTH` kalau tidak: `BANDWIDTH` adalah laju puncak yang dijamin encoder,
    dan encoder VBR menaruh puncak tinggi justru pada kualitas rendah, jadi
    mengurutkan lewat puncak bisa memilih 720p di atas 1080p. Mencampur rata-rata
    satu variant dengan puncak variant lain juga tidak adil, karena rata-rata
    pasti di bawah puncak — karena itu aturannya semua-atau-tidak-sama-sekali,
    dan satuan yang dipakai disebut di log bersama angkanya. Seri dipecah tinggi
    gambar, bukan urutan di playlist.
  - **Pilihan kualitas dilaporkan, bukan terjadi dalam diam.** Seluruh tangga
    kualitas dicatat di log (`🎬 HLS master: 3 kualitas: …; dipilih 1920x1080 @
    4800 kbps rata-rata (avc1.640028,…)`), SEBELUM playlist variant itu diambil
    — kalau URL variant mati atau butuh cookie lain, user tetap bisa melihat
    pilihan mana yang sedang dicoba. Codec hanya disebut untuk yang terpilih
    supaya daftar enam kualitas tidak terpotong batas panjang log.
  - **Batas baca dijaga selama body dibaca, bukan sesudahnya.** `fetch_text`
    berhenti di `MAX_MANIFEST_BYTES` (512 KB) dan membuang baris terakhir yang
    terpotong supaya tidak mengunduh URL hasil potongan — alasan yang sama
    dengan `BufReader::take` di `src/server.rs`.
  - **Segmen punya part file sendiri.** Direktori kerja `.<nama>.segments/`
    berisi satu berkas per segmen (`seg-00001`, plus `init` untuk `#EXT-X-MAP`),
    ditulis sebagai `.part` lalu di-fsync dan di-rename. Berkas tanpa akhiran
    `.part` artinya "segmen ini utuh" — itulah penanda resume-nya, dan alasan
    satu segmen yang terpotong tidak pernah ikut tergabung.
  - **Concat, bukan muxing.** MPEG-TS dirancang supaya segmen yang disambung
    tetap jadi aliran TS yang sah, jadi hasilnya `.ts`; init segment fMP4 yang
    diikuti fragmen-fragmennya menghasilkan fragmented MP4, jadi `.mp4`.
    Keduanya diputar VLC/mpv tanpa alat tambahan. Penggabungan memakai pola
    `merge_chunks` yang sudah teruji: verifikasi semua segmen dulu, gabung ke
    `.merge-tmp`, fsync, rename, baru hapus direktori kerja.
  - **Retry per segmen** (maksimum 4 percobaan, backoff 1/2/4/8 detik) hanya
    untuk kegagalan sementara; 403/404/410 pada segmen hampir selalu berarti
    token URL-nya kedaluwarsa, dan retry hanya menunda pesan yang perlu dibaca
    user. Pesan kegagalannya menyebut posisi (`segmen ke-812 gagal: HTTP 404`).
  - **Event baru `DownloadEvent::StreamProgress`** membawa perkiraan ukuran
    total dan hitungan segmen, karena playlist tidak pernah menyebut byte.
    Perkiraannya dari rata-rata segmen yang sudah masuk, tidak boleh lebih
    kecil dari yang sudah terunduh (progress bar tidak boleh mundur), dan
    dikoreksi jadi ukuran berkas sebenarnya begitu penggabungan selesai.
  - **Baris detail TUI untuk stream**: `🎬 HLS · segmen 120/900 · durasi 30:00`,
    plus `format_duration()` di samping `format_bytes`/`format_speed`.
- **Kolom baru di `downloads.db`**: `kind` (`file`/`hls`/`dash`),
  `manifest_url`, dan `duration_secs`, lewat tiga entri `MIGRATIONS` tambahan
  (`ALTER TABLE ... ADD COLUMN`, idempoten, database lama tetap terbaca).
  Setelah restart baris stream masih tertanda sebelum probe ulang selesai.
  Cookie tetap tidak punya kolom — test `schema_never_stores_cookies` tidak
  diubah dan tetap lulus.
- **22 assertion baru di `tests/sniffer_logic_test.js`** (total 278) untuk
  kebijakan kirim yang baru, dan test Rust baru yang menjalankan downloader
  stream end-to-end terhadap server HTTP/1.1 minimal di `127.0.0.1` (ditulis
  tangan, bukan dependensi test baru): urutan penggabungan, pemilihan variant
  dari master playlist, resume yang tidak mengunduh ulang segmen lama, fMP4
  dengan init segment di depan, segmen yang hilang, pembatalan sebelum segmen
  pertama, dan manifest raksasa yang ditolak sebelum dibaca.

### Changed

- **Panel browser: manifest HLS kini punya tombol *Kirim ke DLM*.** Di 0.13.0
  manifest sengaja tidak bisa dikirim karena DLM belum punya downloader segmen;
  sekarang yang tetap ditahan hanya yang hasilnya sudah pasti gagal, yaitu
  **DASH** (video dan audio terpisah, wajib di-mux) dan **HLS terenkripsi**
  (`#EXT-X-KEY`, termasuk `AES-128` yang dekripsi CBC-nya belum ada). Manifest
  yang gagal dibaca ekstensi justru tetap boleh dikirim: ekstensi membacanya
  tanpa `Referer` halaman, sedangkan DLM mem-probe sendiri dengan `Referer` dan
  cookie, lalu melaporkan hasilnya apa adanya.
- **Manifest HLS dikirim beserta judul halaman sebagai `filename_hint`.** Nama
  turunan URL manifest hampir selalu `index.m3u8` atau token CDN, jadi tanpa
  usulan setiap unduhan HLS bernama `index.ts`, `index (1).ts`, dan seterusnya.
  DLM tetap memperlakukannya sebagai usulan: `Content-Disposition` menang, dan
  tabrakan nama diberi suffix sendiri. Kebijakan berkas media biasa tidak
  berubah (tanpa hint) — satu halaman bisa memuat beberapa berkas dan memberi
  semuanya judul yang sama hanya menghasilkan bentrok nama.
- **Peringatan di panel disesuaikan kenyataan baru.** "Enkripsi … di luar
  cakupan downloader segmen biasa" tidak lagi masuk akal sekarang downloader-nya
  ada, jadi pesannya menyebut apa yang belum: pembuka stream terenkripsi.
  Peringatan live juga diperjelas — yang diunduh adalah snapshot segmen yang
  terdaftar saat ini.
- **Playlist live (`tanpa #EXT-X-ENDLIST`) diunduh sebagai snapshot**, dicatat
  di log diagnostik, lalu selesai. Mengekor live stream tanpa batas bukan yang
  diminta user saat menekan unduh, dan menunggu 100% yang tidak akan pernah
  datang lebih membingungkan daripada berkata terus terang.

### Fixed

- **`is_transient_error` sekarang mengenali kegagalan sementara yang terbungkus
  konteks.** Kegagalan satu segmen dibungkus `segmen ke-12 gagal: …`, sehingga
  `TransientError`-nya bukan lagi error teratas dan retry unduhan di `app.rs`
  tidak pernah jalan padahal melanjutkan dari segmen itu murah. Akar penyebabnya
  ikut diperiksa, sejalan dengan cara error reqwest diperlakukan.

### Security

- **Penolakan terjadi sebelum satu byte pun ditulis ke disk.** DASH, stream
  terenkripsi, audio terpisah, dan playlist tanpa segmen ditolak di
  `try_start_download` dengan pesan yang dipersisten ke `downloads.db`, bukan
  dari worker sesudah retry berulang. Tidak ada jalur yang menyimpan playlist
  sebagai berkas video.
- **Cookie ke segmen tetap terikat origin.** URL segmen dikendalikan server dan
  bisa berbelok ke host lain, jadi `with_context_headers` hanya memasang cookie
  kalau `Cookie::applies_to(url)` cocok — sesi login user tidak ikut ke CDN
  pihak ketiga. Cookie tetap hanya di memori, dan log diagnostik hanya mencatat
  panjangnya.

## [0.13.0] - 2026-11-28

### Added

- **Deteksi stream HLS/DASH.** Berkas baru `browser/extension/sniffer.js`
  mengamati `webRequest.onResponseStarted` di konteks background, mengenali
  manifest `.m3u8` / `.mpd` dari lalu lintas tab, lalu **membaca manifest-nya**
  untuk membedakan master playlist (daftar kualitas) dari media playlist
  (daftar segmen) dan melaporkan: jumlah segmen, durasi total, VOD atau live
  (`#EXT-X-ENDLIST`), metode enkripsi (`EXT-X-KEY`), fMP4 (`EXT-X-MAP`), dan
  untuk DASH jumlah representation serta ada tidaknya `ContentProtection`.
  Badge toolbar menampilkan jumlah stream per tab.
  - **Terdeteksi saja, belum diunduh.** DLM belum punya downloader segmen
    maupun muxer (Fase 3 di `docs/rencana-fitur-download-video.md`), jadi tidak
    ada tombol unduh untuk stream. Mengirim URL `.m3u8` ke antrian sekarang
    akan menghasilkan berkas TEKS berisi playlist — jauh lebih menyesatkan
    daripada berkata terus terang. Yang bisa dilakukan dari panel: menyalin URL
    manifest.
  - **`webRequest` dipakai observasional.** Tidak ada `webRequestBlocking`
    (memang tidak tersedia untuk ekstensi MV3 biasa) dan tidak ada request
    halaman yang ditahan atau diubah — ekstensi hanya menonton.
  - **Klasifikasi mendahulukan Content-Type, bukan ekstensi URL.** `.ts` adalah
    ekstensi berkas TypeScript juga, dan `application/dash+xml` mengandung
    "xml", jadi urutan pemeriksaannya dikunci lewat tes: manifest → segmen
    (`video/mp2t`, `video/iso.segment`, `.m4s`/`.m4f`) → berkas `video/*` →
    audio → penyaring non-media → tebakan dari ekstensi.
  - **State per tab dibatasi** (20 stream per tab, 40 tab, 24 variant per
    master, manifest maksimal 512 KB) dan dibuang saat tab ditutup atau saat
    navigasi utama. Batas ukuran dijaga SELAMA body dibaca, bukan sesudahnya —
    alasan yang sama dengan `BufReader::take` di `src/server.rs`.
  - **Segmen hanya dihitung, tidak disimpan.** Satu film berisi ribuan segmen;
    menyimpan URL-nya tidak berguna bagi user dan hanya memenuhi memori. Badge
    pun hanya diperbarui saat jumlah stream berubah, bukan per segmen.
  - **Persistensi lewat `chrome.storage.session`, tidak pernah
    `storage.local`.** Service worker MV3 bisa dimatikan browser kapan pun,
    jadi state harus bisa dipulihkan; tapi `storage.local` akan menuliskan
    jejak tontonan user ke profilnya di disk, dan repo ini sudah menolak
    menyimpan cookie ke disk. Di browser tanpa `storage.session` (Firefox lama)
    state hanya hidup di memori — keterbatasan ini dicatat di README, bukan
    diakali dengan menulis ke disk.
- **Panel di ikon toolbar** (`browser/extension/popup.html` + `popup.js`).
  Isinya dua jalur deteksi: **video di halaman** (dari DOM, jalur tombol
  overlay) dan **media di jaringan** (dari `webRequest`) — yang kedua memuat
  manifest HLS/DASH beserta ringkasannya *dan* berkas media biasa
  (`video/mp4`, `audio/mpeg`) yang diminta halaman. Berkas biasa itu diberi
  tombol *Kirim ke DLM* karena memang sudah didukung sejak 0.12.0; manifest
  tidak, dan catatan "belum didukung" hanya dipasang kalau daftar memang
  memuat manifest — mengklaim ketidakmampuan di atas `.mp4` yang justru bisa
  diunduh sama menyesatkannya dengan menjanjikan unduhan yang gagal.
  - Pengiriman dari daftar jaringan memakai URL tab sebagai `Referer` tapi
    **tanpa `filename_hint`**: satu halaman bisa memuat beberapa berkas, dan
    memberi semuanya judul halaman yang sama hanya menghasilkan bentrok nama
    di disk.
  - Tombol itu disembunyikan kalau berkas media dalam satu tab lebih dari 4.
    DASH mengirim tiap segmen sebagai `video/mp4` dan URL-nya sering tanpa
    ekstensi, jadi yang datang berbondong hampir pasti potongan stream —
    menawarkan tombol kirim di sana berarti user mengunduh beberapa detik
    video lalu mengira fiturnya rusak.
  - Ada juga sakelar "matikan deteksi di situs ini", yang di 0.12.0 hanya bisa
    diubah lewat `chrome.storage.sync` secara manual.
  - Daftar yang kosong dijelaskan sebabnya, karena "kosong" punya empat arti
    yang berbeda: deteksi dimatikan seluruhnya, situs ini dikecualikan,
    `webRequest` tidak tersedia di browser/ekstensi ini, atau halamannya memang
    tidak memutar apa pun. Sniffer melaporkan `detecting` (apakah listener
    `webRequest` benar-benar terpasang) dan listener pesan tetap dipasang walau
    `webRequest` tidak ada — kegagalan yang bisa dijelaskan lebih berguna
    daripada kegagalan yang sunyi.
  - Semua data halaman dirender lewat `textContent` / `createElement`, tidak
    pernah `innerHTML`: URL, judul, dan Content-Type datang dari lalu lintas
    jaringan, jadi memperlakukannya sebagai HTML berarti memberi halaman jalan
    menyuntik markup ke dokumen ekstensi.
- **`tests/sniffer_logic_test.js`** — 256 assertion untuk `classify`,
  `parsePlaylist`, `parseAttributes`, `summarizeMpd`, `parseIsoDuration`, mesin
  state (penyaringan request, batas, badge, persistensi, pemulihan, pesan dari
  panel), dan — berpasangan — kalimat yang ditampilkan `popup.js` dari ringkasan
  sniffer. Parser juga diberi masukan rusak (playlist kosong, tag tanpa nilai,
  CRLF, 5000 segmen, string 100 KB) untuk memastikan tidak ada yang melempar:
  satu playlist rusak tidak boleh mematikan deteksi untuk seluruh sesi.
  Tes ini memastikan `storage.local` tidak pernah disentuh dan tidak ada kata
  "cookie" yang ikut tertulis ke session.

### Changed

- **Klik ikon toolbar sekarang membuka panel, bukan langsung mengirim video.**
  Sejak `default_popup` dipasang, `action.onClicked` / `browser_action.onClicked`
  tidak pernah dipicu browser lagi, jadi handler-nya dihapus dan kemampuannya
  pindah ke tombol "Kirim ke DLM" di dalam panel. Jalur tombol overlay di atas
  player tidak berubah.
- **Permission baru: `webRequest` di kedua manifest.** Tanpa host permission
  tambahan (`<all_urls>` sudah ada sejak 0.12.0). Saat memasang ulang ekstensi,
  browser akan meminta persetujuan baru — wajar, karena deteksi stream memang
  butuh melihat lalu lintas jaringan.
- `background.js` memuat `sniffer.js` lewat `importScripts()` (MV3 hanya boleh
  menyebut satu berkas di `background.service_worker`); di Firefox MV2 keduanya
  terdaftar di `background.scripts`. Paritas ini diperiksa
  `tests/extension_files_check.sh`, yang sekarang ikut membaca target
  `importScripts()` dari service worker — kalau tidak, berkas yang hanya ada di
  sisi MV3 tidak pernah dibandingkan dengan manifest Firefox.
- **Perbaikan pemilihan Referer di `background.js`.** `sender.url` dipakai
  hanya kalau berupa http(s): pesan `dlm-video` sekarang bisa datang dari panel
  ekstensi sendiri, dan di sana `sender.url` adalah URL popup
  (`chrome-extension://…`) yang akan menimpa referer halaman yang benar lalu
  dibuang `sendToDLM` — hasilnya unduhan terkirim tanpa Referer.
- `tests/extension_files_check.sh`: rujukan `default_popup` ikut diperiksa
  keberadaannya, dan `popup.js` dilarang memakai `innerHTML` /
  `insertAdjacentHTML` / `document.write` di luar komentar.
- CI (job "Browser integration") menjalankan `tests/sniffer_logic_test.js`
  sebagai langkah tersendiri, sesudah tes logika ekstensi yang sudah ada.

### Known limitations

- Membaca manifest berarti ekstensi mengirim **satu request tambahan per
  manifest** ke server yang sama, dengan cookie origin tersebut
  (`credentials: "include"`) karena banyak situs menolak melayani manifest
  tanpa sesi login. Konsekuensinya terlihat di log server situs itu.
- Stream yang terdeteksi belum bisa diunduh; menunggu Fase 3 (downloader
  segmen + muxer) dan keputusan `ffmpeg` vs mesin segmen Rust asli.
- Segmen DASH yang URL-nya tidak berekstensi dan dikirim sebagai `video/mp4`
  akan tercatat sebagai berkas tersendiri. Membedakannya dari video utuh butuh
  mencocokkan URL terhadap template di MPD, yang baru masuk akal dikerjakan
  bersama Fase 3; sementara itu panel menyembunyikan tombol kirim kalau berkas
  media dalam satu tab lebih dari 4, karena yang berbondong hampir pasti
  potongan stream.

## [0.12.0] - 2026-11-28

### Added

- **Tombol "Download with DLM" di atas player video.** Berkas baru
  `browser/extension/content.js` disuntik ke semua frame, mencari `<video>` yang
  sumbernya berkas http(s) langsung (`currentSrc` / `src` / `<source>`), lalu
  menempelkan tombol di sudut kanan atas player. Satu klik mengirim URL itu ke
  aplikasi lewat jalur yang sudah ada (native messaging → `dlm-host.py` → socket
  → antrian), lengkap dengan `Referer` dan cookie sesi.
  - Tombolnya hidup di dalam **shadow root tertutup**: CSS halaman tidak bisa
    merusak tampilannya, dan CSS tombol tidak bocor ke halaman. Posisinya
    `fixed` dan diperbarui lewat `requestAnimationFrame` saat scroll, resize,
    dan `fullscreenchange`.
  - **Deteksi otomatis, unduh tidak.** Tidak ada yang dikirim sebelum tombol
    diklik. Ini mengikuti sikap `clipboard_auto_add` yang default-nya mati:
    membuka sesuatu tidak boleh diam-diam memicu unduhan.
  - Video hiasan disaring — lebar < 200px, durasi < 10 detik, atau kurang dari
    35% areanya yang terlihat — supaya tombol tidak muncul di atas iklan dan
    avatar. Maksimal 4 tombol per halaman, video terluas yang menang.
  - Klik ikon toolbar jadi jalur cadangan untuk player yang tombolnya tertutup
    elemen halaman. Jalur ini hanya melihat frame utama (batasan
    `chrome.tabs.sendMessage` tanpa `frameId`); untuk video di dalam iframe,
    pakai tombol overlay yang memang menempel di frame tempat video berada.
  - Preferensi (`enabled`, `minWidthPx`, `minDurationSecs`, `disabledSites`)
    dibaca dari `chrome.storage.sync` dan dijepit ke rentang wajar saat load,
    mengikuti pola `Config::sanitize` di `src/config.rs`.
  - **Yang sengaja tidak didukung:** stream `blob:` / Media Source Extensions
    (HLS, DASH) dan video ber-DRM (Widevine/PlayReady). URL blob hanya berarti
    di dalam proses browser dan tidak bisa diunduh dari luar; menawarkan tombol
    untuk itu hanya menghasilkan unduhan yang gagal. Rencana lanjutannya
    terpetakan di `docs/rencana-fitur-download-video.md`.
- **Nama berkas usulan dari halaman (`filename_hint`).** Judul halaman tempat
  video diputar ikut dikirim dan dipakai sebagai nama berkas, karena URL video
  dari CDN sering hanya berisi token (`…/a1b2c3d4?token=…`) dan nama turunannya
  tidak berarti apa pun. Kalau judulnya tidak berekstensi, ekstensi dari nama
  turunan URL dipinjam — `Judul Video` + `…/a1b2.mp4` menjadi `Judul Video.mp4`,
  karena berkas video tanpa `.mp4` tidak dikenali pemutar maupun file manager.
- **`tests/extension_files_check.sh`** — memastikan setiap berkas yang dirujuk
  kedua manifest benar-benar ada, dan kedua manifest (Chrome MV3 / Firefox MV2
  yang dirawat dengan tangan) meminta permission serta script yang sama. Nama
  berkas yang salah ketik di manifest tidak terdeteksi browser sampai ekstensi
  dimuat, jadi tanpa ini gejalanya adalah tombol yang tidak pernah muncul.
- **`tests/extension_logic_test.js`** — menguji aturan `cleanHint` /
  `truncateToBytes` yang tidak terlihat oleh `node --check`: batas nama berkas
  dihitung dalam BYTE UTF-8 dan pemotongan tidak boleh membelah pasangan
  surrogate.

### Changed

- **Protokol socket menerima field opsional `filename_hint`.** Bentuknya tidak
  berubah — tetap satu baris JSON masuk, satu baris JSON keluar — jadi
  `dlm-host.py` lama tetap jalan dengan DLM baru dan sebaliknya.
- `Downloader::probe` dipecah: kerja HEAD/GET pindah ke `probe_headers` yang
  privat, dan `probe` jadi pembungkus tipis yang menerapkan hint di satu tempat
  keluar. `probe_headers` punya empat jalur `return Ok(...)`; menerapkan hint di
  masing-masingnya adalah cara pasti untuk melupakan salah satunya.
- `browser/dlm-host.py`: pemeriksaan karakter kontrol cookie dan hint sekarang
  lewat satu fungsi `is_control_character`, dan cakupannya disamakan persis
  dengan `char::is_control()` di Rust (U+0000–U+001F **dan** U+007F–U+009F).
  Sebelumnya C1 control lolos di host.
- Ekstensi meminta permission `storage` (untuk preferensi deteksi). Permission
  ini tidak memicu peringatan browser; `<all_urls>` sudah diminta sejak fitur
  cookie.
- CI: pemeriksaan sintaks JS tidak lagi menyebut `background.js` secara
  eksplisit — `tests/extension_files_check.sh` memakai glob, jadi berkas JS baru
  ikut terperiksa tanpa perlu ada yang ingat memperbarui workflow.

### Security

- `filename_hint` adalah masukan dari halaman web, jadi diperlakukan seperti
  cookie:
  - Karakter kontrol **ditolak utuh, bukan dibersihkan** — protokol socket satu
    baris per request, jadi CR/LF di dalam field apa pun memecah satu request
    menjadi dua dan bisa menyelundupkan URL lain ke antrian.
  - Dibatasi 256 **byte** UTF-8 (`MAX_HINT_LEN`), dihitung byte di ketiga
    lapisan (ekstensi, host Python, Rust) supaya keputusannya sama; judul
    berbahasa non-ASCII bisa tiga kali lebih banyak byte daripada karakter.
  - `sanitize_filename` mengambil komponen terakhir saja, jadi `../../.bashrc`
    dari halaman jahat menjadi `.bashrc` — tidak pernah keluar `download_dir`.
  - Hint **tidak pernah jadi nama otoritatif**: `Content-Disposition` dari
    server selalu menang, dan `filename_from_url_query` dimatikan saat hint
    terpakai. Flag itulah yang membuat `probe` berhenti di HEAD dan yang membuat
    retry berani mengganti nama; membiarkannya menyala akan mengubah arti
    keduanya.
  - Hint yang cacat dibuang tanpa menolak request — sama seperti `referer` dan
    `cookie`. Unduhannya tetap jalan, hanya namanya yang jatuh ke turunan URL.
- Cookie tetap hanya hidup di memori dan tetap terikat ke origin asalnya; tidak
  ada perubahan skema DB di rilis ini, dan test `schema_never_stores_cookies`
  tidak disentuh.

## [0.11.0] - 2026-10-23

### Added

- **Perakit bundle AUR: `packaging/make-aur.sh`.** Menyiapkan `packaging/aur/`
  berisi `PKGBUILD` + `dlm.install` + `.SRCINFO` yang siap di-push ke
  `ssh://aur@aur.archlinux.org/dlm-git.git`, supaya paketnya bisa dipasang
  lewat `yay -S dlm-git` / `paru -S dlm-git`. Perlu dicatat: sampai versi ini
  jalur AUR **belum** tersedia — paketnya belum pernah diajukan, dan
  pengajuannya butuh akun AUR + SSH key maintainer, jadi langkah `git push`-nya
  memang tidak bisa diotomatiskan dari repo. Yang diotomatiskan adalah
  merakit berkasnya dengan benar.
  - `.SRCINFO` selalu dibangkitkan (`makepkg --printsrcinfo`, fallback
    `mksrcinfo`), tidak pernah ditulis tangan. Isinya turunan mekanis dari
    PKGBUILD, dan `.SRCINFO` yang tidak cocok membuat halaman AUR serta
    yay/paru menampilkan metadata yang salah. Kalau tool pembangkitnya tidak
    ada, skrip berhenti dan memberi tahu cara memasangnya.
  - `pkgver=` di bundle ditulis ulang dari `Cargo.toml` menjadi
    `<versi>.r0.g0`. `pkgver()` baru berjalan saat build, sedangkan `.SRCINFO`
    dibangkitkan dari nilai yang *dideklarasikan*, jadi tanpa penulisan ulang
    ini halaman AUR menampilkan placeholder `0.r0.g0`. Repo ini sendiri tetap
    bebas literal versi — dijaga `tests/version_check.sh`, yang daftarnya kini
    mencakup `packaging/make-aur.sh`.
  - `--stage-only` merakit tanpa `.SRCINFO` untuk CI dan mesin non-Arch;
    bundle semacam itu ditandai tidak boleh di-push.
  - Baris `# Maintainer:` yang masih placeholder menghentikan pengajuan,
    karena AUR mencatat maintainer sebagai orang yang dihubungi Trusted User
    kalau paketnya bermasalah.
- **README: bagian "Mengajukan ke AUR (yay / paru)"** berisi perintah persis
  dari perakit sampai `git push`, plus catatan memeriksa ketersediaan nama.

### Changed

- **`source=` PKGBUILD mengikuti default branch repo.** Sebelumnya hardcoded
  `#branch=${DLM_BRANCH:-Update-Fitur}`. Paket AUR tidak boleh bergantung pada
  satu branch pengembangan yang bisa berpindah atau dihapus, dan baris itu akan
  basi begitu garis 0.10.0 masuk ke `main`. Sekarang fragmen `#branch=` hanya
  muncul kalau `DLM_BRANCH` benar-benar diset.

### Fixed

- **Contoh `DLM_BRANCH` menunjuk branch yang tidak ada.** README dan komentar
  PKGBUILD menyuruh `DLM_BRANCH=arena/63207614-dlm` — nama branch sebuah sesi
  kerja lama. Copy-paste perintah itu gagal saat makepkg mengambil sumber.
- **Bundle AUR tidak lagi berisiko ikut ter-commit.** `packaging/aur/`
  sekarang punya `.gitignore` sendiri: repo AUR adalah git repo terpisah, jadi
  menyimpan salinan PKGBUILD di sini hanya menciptakan dua berkas yang bisa
  saling berbeda tanpa ketahuan.

## [0.10.0] - 2026-10-23

Dua perilaku di versi ini di-port dari branch `main`, yang berkembang paralel
sejak v0.6 dan isinya selebihnya sudah terlampaui oleh garis 0.9.0.

### Added

- **Penanganan `416 Range Not Satisfiable`.** Server memakai 416 untuk bilang
  "range yang kamu minta tidak ada", dan header `Content-Range: bytes */N` yang
  menyertainya justru membocorkan ukuran berkas sebenarnya. Dua kasus yang
  perlakuannya bertolak belakang kini dibedakan:
  - **`N` sama dengan ukuran part file** → part file sudah **lengkap**: berkas
    dipromosikan menjadi hasil akhir dan unduhan ditandai selesai. Sebelumnya
    kasus ini gagal dengan pesan `HTTP 416`, dan karena 416 termasuk 4xx (bukan
    kegagalan sementara) retry otomatis tidak menolong — unduhan yang
    sebenarnya sudah utuh tampak gagal permanen dan harus di-retry manual.
  - **`N` berbeda dari ukuran part file** → part file **basi** (berkas di
    server berubah atau menyusut): part dibuang, sebabnya dicatat ke log `[l]`,
    dan unduhan diulang dari nol tanpa Range. Dijamin maksimal dua putaran,
    karena request kedua tidak mengirim Range sehingga tidak mungkin 416 lagi.
  - Di jalur probe, `Range: bytes=0-0` yang dibalas 416 dengan `bytes */0`
    dikenali sebagai **berkas 0 byte** — bukan kegagalan. Sebelumnya unduhan
    berkas kosong mati dengan `HTTP 416` yang membingungkan.
- **Watchdog untuk worker yang mati tanpa hasil.** Setiap worker (probe maupun
  unduhan) kini diawasi supervisor yang selalu mengirim
  `DownloadEvent::WorkerExited` begitu worker selesai, **termasuk kalau worker
  panic** — `JoinHandle::await` menghasilkan `Err`, dan dalam kasus itu semua
  `tx.send(...)` di dalam worker tidak pernah dijalankan. Kalau task masih
  memegang slot saat event itu tiba, task ditandai
  `Error("Worker berhenti tanpa hasil (kemungkinan crash internal)")`,
  dipersisten ke DB, dinotifikasi, lalu slotnya dibebaskan supaya antrian jalan
  lagi. Sebelumnya task semacam itu menggantung **selamanya** di status aktif
  dengan 0 B/s: tidak ada pesan error, `[r]` tidak bisa memakainya (retry hanya
  bekerja pada status Error), dan slot konkurensinya tidak pernah bebas.
  Syaratnya memakai `occupies_slot()`, yang juga mencakup `Probing` dengan
  probe yang sudah di-spawn — persis kasus yang membuat antrian macet permanen
  karena `fill_probe_queue` hanya memilih task ber-`probing_started == false`.

### Changed

- Branch `main` (3 commit "Fix Bugs" sejak v0.6, +2607/−761 di 23 file)
  di-merge sebagai parent dengan strategi `ours`: isinya dinyatakan terlampaui
  oleh garis 0.9.0, sementara dua perilaku uniknya di-port sebagai commit
  tersendiri di atas. Tree hasil merge **identik** dengan 0.9.0 (diverifikasi
  lewat tree hash), jadi tidak ada kode era v0.6 yang menyelinap lewat
  auto-merge — merge biasa menghasilkan 19 berkas konflik, termasuk add/add
  pada `install.sh` dan `browser/dlm-host.py` yang merupakan dua implementasi
  terpisah untuk masalah yang sama.

## [0.9.0] - 2026-10-23

### Added

- **Jalur instalasi resmi.** Sebelumnya repo hanya punya `browser/install.sh`
  (integrasi browser), dan README cuma menunjukkan `cargo build --release` lalu
  menjalankan binary dari `target/release/` — tidak ada cara memasang DLM ke
  sistem, jadi binary lama gampang tertinggal (misalnya masih versi lama
  sementara kodenya sudah jauh di depan) tanpa ada yang memberi tahu.
  - **`install.sh`** di root: memeriksa dependensi build (`cargo`, dan sebuah C
    compiler karena `rusqlite` memakai fitur `bundled`), **melaporkan**
    dependensi runtime yang hilang beserta efeknya alih-alih gagal diam-diam,
    build dengan `--release --locked`, lalu memasang binary, `dlm-launcher`,
    entri `.desktop`, dan ikon hicolor ke `~/.local` (default, tanpa sudo) atau
    `/usr/local` (`--system`). Skripnya memverifikasi hasil lewat
    `dlm --version` dan **memperingatkan kalau ada `dlm` lain yang membayangi di
    `PATH`** — penyebab umum "kok versinya tidak naik-naik". Ada `--uninstall`
    yang hanya menghapus berkas pasangannya, bukan data di `~/.config/dlm`.
  - **`packaging/PKGBUILD`** (`dlm-git`), siap `makepkg -si`: `pkgver()`
    menurunkan versi dari `Cargo.toml` + git sehingga tidak ada nomor versi
    hardcode yang bisa basi; build `--locked --offline`; `check()` menjalankan
    test secara serial; `depends` hanya `gcc-libs`, `glibc`, dan
    `hicolor-icon-theme` (TLS memakai rustls, jadi **tidak** ada dependensi
    OpenSSL), sementara `python`, `wl-clipboard`, `hyprland`, `kitty`, dan
    daemon notifikasi masuk `optdepends` karena semuanya opsional. Repo dan
    branch sumber bisa diganti lewat `DLM_REPO` / `DLM_BRANCH`.
  - **`packaging/dlm.desktop`** + **`packaging/dlm.install`**: DLM muncul di app
    launcher lewat `dlm-launcher` (yang membuka terminal sendiri dan, di luar
    Hyprland, jatuh ke terminal biasa), dan pacman mencetak langkah integrasi
    browser saat install **maupun saat upgrade** — persis langkah yang terlewat
    waktu lokasi socket berpindah dari `/tmp` ke `$XDG_RUNTIME_DIR`.
- **Lisensi MIT.** `LICENSE` baru, field `license` + `description` +
  `repository` di `Cargo.toml`, `license=('MIT')` di PKGBUILD, dan bagian
  *Lisensi* di README. Sebelumnya repo tidak menyatakan lisensi sama sekali —
  secara hukum itu berarti semua hak dilindungi, dan membuat paketnya tidak
  bisa diajukan ke AUR.
- **README**: bagian *Instalasi* (tiga jalur: skrip, paket Arch, manual) dan
  *Upgrade dari versi lama* (kenapa `browser/install.sh` wajib diulang setiap
  upgrade, dan jaminan bahwa `config.toml` + `dlm.db` di-upgrade otomatis).

### Fixed

- **Bit executable skrip diperbaiki di git.** `browser/install.sh`,
  `hyprland/dlm.sh`, dan `tests/version_check.sh` selama ini tersimpan dengan
  mode `100644`, jadi perintah yang didokumentasikan README —
  `./browser/install.sh` — gagal dengan *Permission denied* di clone baru
  (README sampai perlu menyuruh `chmod +x` manual sesudah menyalin launcher).
  Ketiganya kini `100755`, dan CI menolak regresi: setiap skrip ber-shebang
  harus executable, sementara `PKGBUILD`/`dlm.install`/`dlm.desktop` justru
  tidak boleh.

### Changed

- CI memvalidasi berkas pengemasan: `bash -n` untuk `install.sh`,
  `packaging/PKGBUILD`, dan `packaging/dlm.install`; kelengkapan field & fungsi
  wajib PKGBUILD; kunci wajib `.desktop`; binary yang dirujuk `Exec=` harus
  benar-benar dipasang oleh PKGBUILD; dan `pkgver()` harus membaca
  `Cargo.toml`.
- `tests/version_check.sh` menambah satu penjaga: tidak boleh ada literal versi
  (`x.y.z`) di `install.sh` maupun `packaging/` — versi paket harus selalu
  diturunkan dari `Cargo.toml`, sama seperti aturan untuk `src/*.rs`.

## [0.8.1] - 2026-10-23

Rilis perbaikan (PATCH) untuk perilaku yang sudah ada sejak sebelum 0.8.0.
Tidak ada perubahan antarmuka, format config, skema DB, argumen CLI, maupun
protokol socket.

### Security

- **Permission `downloads` dibuang dari kedua manifest ekstensi.** Hak itu
  hanya dipakai oleh blok kode yang dikomentari (fitur opsional "intercept
  semua download browser"), jadi selama ini ekstensi meminta hak yang tidak
  pernah digunakan. Meminta permission berlebih memperbesar permukaan serangan
  dan menyulitkan review toko ekstensi. Cara memasangnya kembali dicatat di
  `background.js` tepat di atas blok tersebut.

### Fixed

- **Gagalnya notifikasi desktop tidak lagi ditelan diam-diam.** Hyprland — dan
  banyak compositor Wayland minimal lainnya — **tidak membawa daemon notifikasi
  sendiri**, jadi tanpa `mako`/`dunst`/`swaync` keempat pemanggil `show()`
  selalu gagal. Versi lama memakai `let _ = ...show()` sehingga yang terlihat
  user hanyalah "tidak ada notifikasi" tanpa petunjuk sebabnya; sekarang
  penyebabnya masuk log diagnostik (ticker footer dan overlay `[l] Log`) beserta
  nama daemon yang perlu dipasang.

### Added

- **Dokumentasi dependensi Arch Linux + Hyprland** di README: paket apa yang
  dibutuhkan untuk build (`base-devel` untuk C compiler karena `rusqlite`
  memakai fitur `bundled`; tidak perlu OpenSSL karena TLS memakai `rustls`) dan
  untuk runtime (`wl-clipboard`, daemon notifikasi, terminal, `hyprctl`), plus
  mana yang wajib dan mana yang opsional beserta perilaku degrade-nya.

## [0.8.0] - 2026-10-23

### Added

- **Penerusan cookie sesi login** untuk situs yang baru melayani berkasnya
  setelah request terautentikasi. Alurnya: ekstensi mengambil cookie lewat
  `chrome.cookies.getAll({url})` (termasuk yang `HttpOnly`, yang tidak bisa
  dibaca `document.cookie`) → native host → socket → header `Cookie` pada probe
  **dan** pada setiap chunk — selama host tujuannya masih origin yang sama
  (lihat bagian Security di bawah). Cookie disimpan **hanya di memori**
  (`App::cookies`, dipetakan ke task id): tidak ada kolom cookie di SQLite dan
  tidak ada field cookie di `DownloadTask`, jadi sesi login user tidak pernah
  mengendap sebagai plaintext di `downloads.db`. Test `schema_never_stores_cookies`
  mengunci jaminan itu — kalau suatu saat ada yang menambah kolom cookie,
  test-nya gagal dan keputusannya harus diambil secara sadar.
- **Tipe `Cookie` dengan `Debug` yang menyensor isinya.** `Request` dan
  `FileInfo` menurunkan `Debug` ke tipe ini, jadi `{:?}` di jalur error mana pun
  tidak bisa membocorkan nilai cookie; yang terlihat hanya `<N byte, disensor>`.
  Log diagnostik juga hanya mencatat panjangnya, tidak pernah isinya.
- **Batas per field di protokol socket**: `MAX_URL` 8192, `MAX_REFERER` 8192,
  `MAX_COOKIE_LEN` 32768, dengan `MAX_LINE` (batas alokasi satu baris) dinaikkan
  dari 8192 ke 65536 supaya URL + referer + cookie sesi yang wajar muat dalam
  satu request. Field yang cacat dibuang satu per satu — URL-nya tetap diterima.
- **6 pemeriksaan E2E baru** di `tests/dlm_host_test.py` (11 → 17): cookie
  diteruskan utuh, referer + cookie bersama-sama, cookie bukan string / kosong /
  >32 KB dibuang, dan cookie berisi newline ditolak.

### Security

- **Cookie ditolak kalau mengandung karakter kontrol.** Socket DLM memakai
  protokol satu baris per request, jadi CR/LF di dalam nilai cookie akan memecah
  satu request menjadi dua dan membuka jalan menyuntik URL lain ke antrian
  unduh. Penjaganya ada di tiga lapis: `Cookie::for_url` (Rust), `clean_cookie`
  (native host), dan mock server untuk test.
- **Cookie terikat pada origin tempat ia dikumpulkan** dan hanya dipasang pada
  request ke origin yang sama (`skema + host + port`). Ini penting karena probe
  menyimpan **URL final hasil redirect** dan URL itulah yang dipakai semua
  request chunk: tanpa pengikat, unduhan yang berbelok ke CDN di host lain akan
  menerima sesi login user untuk situs asal — kebocoran kredensial ke pihak
  ketiga. `Cookie::for_url(raw, url)` menolak URL non-http(s) dan origin `null`;
  `Cookie::applies_to(url)` yang memutuskan apakah header dipasang. Pencocokan
  origin sengaja lebih ketat daripada aturan domain cookie browser: satu
  unduhan berasal dari satu halaman, jadi tidak ada alasan mengirim sesinya ke
  host lain. Kalau cookie ditahan, alasannya dicatat **sekali** ke log
  diagnostik (bukan per chunk), karena unduhan ber-login biasanya berakhir 403
  di titik itu dan tanpa catatan tersebut penyebabnya tak terlihat dari TUI.
  *(Diperbaiki sebelum 0.8.0 dirilis, jadi tidak ada versi terkirim yang
  membocorkan cookie lintas origin.)*
- **Permission ekstensi bertambah**: `cookies` + host permission `<all_urls>`
  (Chrome MV3 memakai key `host_permissions`, Firefox MV2 di dalam
  `permissions`). Ini konsekuensi yang disadari dari fitur cookie — browser akan
  menampilkan peringatan permission baru saat ekstensi diperbarui. Tanpa cookie,
  unduhan tetap jalan seperti sebelumnya.

### Changed

- `Downloader::probe`, `probe_via_get`, dan `file_info_from_response` menerima
  cookie; helper `with_referer` diperluas menjadi `with_context_headers(request,
  url, referer, cookie)` yang memasang `Referer` dan — hanya kalau
  `cookie.applies_to(url)` — `Cookie` sekaligus.
- `App::add_url_with_referer` menjadi `add_url_with_context(url, referer,
  cookie)`; cookie dibersihkan dari memori saat task dihapus atau saat
  "clear completed".
- `tests/mock_dlm_server.py` mencerminkan batas-batas baru di `server.rs` dan
  menggema **panjang** cookie (bukan isinya) sebagai bukti penerusan.

### Catatan setelah restart

Karena cookie hanya di memori, unduhan yang butuh login tidak bisa dilanjutkan
otomatis setelah aplikasi ditutup — part file-nya tetap ada, tapi request-nya
tidak lagi terautentikasi. Kirim ulang linknya dari browser (yang akan mengirim
cookie baru), dan unduhan melanjutkan dari part file yang sudah ada.

## [0.7.0] - 2026-10-23

Rilis perbaikan hasil audit kode menyeluruh: 18 temuan (keandalan unduhan,
TUI, keamanan, dokumentasi) diperbaiki, dan jumlah test naik dari 43 menjadi 76.

### Added

- **Retry otomatis kegagalan sementara.** Jaringan putus di tengah stream atau
  server sibuk (408/425/429/5xx) dicoba ulang sampai 3 kali dengan backoff `2^n`
  detik. Tidur backoff-nya bisa dibatalkan, jadi tombol pause tetap responsif,
  dan unduhan selalu dilanjutkan dari part file yang sudah ada di disk — tidak
  ada byte yang diunduh ulang. Klasifikasi error memakai tipe `TransientError`,
  bukan mencocokkan teks pesan, supaya keputusan retry tidak rusak saat wording
  error diubah.
- **Log diagnostik di dalam aplikasi** (`src/diag.rs`, baru). Semua pesan dari
  task latar ditampung ring buffer 80 baris, ditampilkan sebagai satu baris
  ticker di footer, dan bisa dibaca lengkap lewat overlay **`[l] Log`**.
- **Penerusan `Referer` end-to-end**: halaman asal link dikirim ekstensi browser
  (`info.pageUrl`) → native host → socket → probe & setiap chunk → database.
  Situs dengan proteksi hotlink yang menolak request tanpa `Referer` kini bisa
  diunduh. Nilai non-`http(s)` (mis. `about:blank`) dibuang.
- **Bracketed paste dan kursor yang bisa digeser** di dialog tambah URL:
  `←` `→` `Home` `End` `Delete` `Ctrl+U`. Paste teks panjang mengambil token
  http(s) pertama, dan input dibatasi 2048 char pada batas char yang sah.
- **Persisten penyebab kegagalan**: kolom `error_msg` disimpan ke SQLite dan
  ditampilkan lagi setelah aplikasi dimatikan-nyalakan.
- **`dlm --version` / `dlm -V`** mencetak versi lalu keluar tanpa menyentuh
  terminal (aman dipanggil dari script).
- **Auto-upgrade skema database** lewat `ALTER TABLE` (kolom `error_msg` dan
  `referer`), jadi DB lama dari 0.6.0 tetap bisa dipakai.
- **`tests/version_check.sh`** + job CI "Konsistensi versi": menjaga nomor versi
  tetap sama di `Cargo.toml`, `Cargo.lock`, dan kedua manifest ekstensi, serta
  melarang versi hardcode di kode Rust.

### Changed

- **Batas bandwidth sekarang global.** Satu `Arc<RateLimiter>` (token bucket)
  dibagi semua task. Sebelumnya setiap task mendapat limit penuh, sehingga
  `max_concurrent = 2` dengan `bandwidth_limit_mbps = 8` bisa memakai 16 Mbps —
  dua kali yang dijanjikan config.
- **Dukungan Range juga disimpulkan dari respons 206**, bukan hanya dari header
  `Accept-Ranges`. Banyak server mendukung Range tanpa mengirim header itu di
  respons HEAD; sebelumnya unduhan seperti itu selamanya jatuh ke single-stream.
- **Progress tidak anjlok lagi saat resume/retry.** `chunk_progress` di-seed dari
  ukuran part file yang benar-benar ada di disk (di-clamp ke ukuran chunk), bukan
  dinolkan — dulu bar progres sempat jatuh ke ~1/n lalu naik kembali.
- **Redirect diselesaikan satu kali** saat probe; URL final dipakai semua chunk.
  URL final tidak dipersisten (URL bertoken sekali-pakai bisa kedaluwarsa) dan
  dibersihkan saat retry manual.
- **Bagian `[hyprland]` di config benar-benar dihormati**: `float_window`,
  `workspace`, `window_size`, dan `center` kini dipakai `setup_hyprland`, dan
  `Config::sanitize` memulihkan default untuk nilai kosong. Sebelumnya seluruh
  bagian itu adalah config mati.
- **Kolom daftar sejajar untuk teks lebar.** `display_width()` / `fit_width()`
  menghitung lebar tampilan (CJK dan emoji dihitung 2 sel, combining mark 0 sel)
  menggantikan `truncate(&nama, 29)` + `{:<30}` yang menghitung jumlah char.
- **Socket hanya di path milik user**: `$XDG_RUNTIME_DIR/dlm.sock`, fallback
  `~/.cache/dlm.sock` (folder 0700), override lewat `DLM_SOCKET_PATH`, dan file
  penemuan `~/.config/dlm/socket.path`.
- **Seluruh `src/*.rs` dirapikan dengan `cargo fmt --all`**, dan
  `cargo fmt --check` naik status dari sekadar laporan menjadi **gate yang
  memblokir**. Gate CI sekarang: fmt, clippy `-D warnings`, test, build release,
  integrasi browser, dan konsistensi versi. Perapian ini murni format — trailing
  comma, kurung kurawal berlebih di match arm, `continue` → `continue;`, dan
  urutan `use` (default `reorder_imports`); tidak ada perubahan perilaku. Untuk
  lingkungan tanpa toolchain Rust tersedia job manual `fmt-fix` yang merapikan
  format lalu meng-commit hasilnya balik ke branch.
- Semua string versi (header TUI, komentar file config, User-Agent HTTP default
  `dlm/<versi>`) diturunkan dari `crate::VERSION` (`env!("CARGO_PKG_VERSION")`),
  jadi menaikkan versi cukup mengubah satu baris di `Cargo.toml`.

### Fixed

- **Daftar unduhan bisa discroll.** Item yang dipilih tidak pernah terlihat kalau
  riwayat lebih panjang daripada panel — TUI terasa macet walau navigasinya jalan.
  Sekarang viewport mengikuti seleksi (`ListState` offset) dengan indikator
  `↕ / ↑ / ↓` di judul panel.
- **Hasil unduhan tidak hilang saat listrik mati.** `fsync` file sebelum rename
  dan `fsync` direktori sesudahnya, di jalur single-stream maupun merge chunk.
- **Instance kedua tidak lagi mengambil alih socket.** Kalau path socket masih
  bisa di-connect, instance baru mengalah dan mencatatnya di log; hanya pemilik
  socket yang menghapusnya saat keluar. Sebelumnya instance kedua merebut path,
  membuat instance pertama tidak terjangkau browser, lalu menghapus file
  discovery milik instance pertama saat ia keluar.
- **Baca socket dibatasi.** `BufReader::take(8192)` di dalam timeout 10 detik —
  sebelumnya satu klien nakal bisa mengirim data tanpa newline dan memaksa
  alokasi memori tak terbatas.
- **Dependency `bytes` yang tidak terpakai dihapus** dari `Cargo.toml` dan
  `Cargo.lock`.
- **README dikoreksi**: path socket (dulu menyebut `/tmp/dlm.sock`), daftar
  keybinding (termasuk `[l]` dan tombol dialog tambah URL), bagian `[theme]` dan
  `[hyprland]` yang sebelumnya tidak terdokumentasi, semantik bandwidth global,
  dan perilaku single-instance.

### Security

- Path socket `/tmp/dlm.sock` yang world-writable dibuang (permukaan serangan
  symlink: user lain bisa menautkan path itu ke file korban atau menyamar sebagai
  socket DLM). Penghapusan socket basi juga didahului pemeriksaan symlink.
- Penerusan **cookie sengaja tidak diikutkan** dalam rilis ini: itu memerlukan
  permission `cookies` + host permission `<all_urls>` pada ekstensi dan
  menyimpan cookie sesi user sebagai plaintext di SQLite. `Referer` sudah
  menutup kasus proteksi hotlink yang paling umum.

[0.8.0]: https://github.com/Indrawan007/DLM/compare/v0.7.0...v0.8.0
[0.7.0]: https://github.com/Indrawan007/DLM/compare/80f04a5...v0.7.0
