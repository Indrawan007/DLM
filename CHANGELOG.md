# Changelog

Semua perubahan penting pada proyek ini dicatat di file ini.

Format mengikuti [Keep a Changelog](https://keepachangelog.com/id-ID/1.1.0/),
dan penomoran versi mengikuti [Semantic Versioning](https://semver.org/lang/id/)
(`MAJOR.MINOR.PATCH`). Lihat bagian [Versi](README.md#versi) di README untuk
aturan menaikkan versi dan checklist rilisnya.

Versi 0.6.0 ke bawah belum punya changelog tertulis; riwayatnya ada di log git.

## [0.12.0] - 2026-10-31

> **Catatan penomoran.** Garis `main` sudah memakai `0.11.0` untuk pekerjaan
> paket AUR (PR #4), dengan isi yang berbeda dari rilis ini. Supaya tidak ada
> dua rilis berbeda bernomor sama, seluruh perubahan ambil alih unduhan browser
> + audit di bawah ini dirilis sebagai `0.12.0`.

### Fixed

- **Filter duplikat URL terlalu luas.** Sejak mode ambil alih (0.10.0) URL yang
  sudah ada di antrian ditolak untuk **semua** sumber, termasuk ketika user
  sendiri mengetik/paste URL di dialog `[a]`. Akibatnya permintaan yang sah —
  mengunduh berkas yang sama dua kali dengan nama berbeda — diabaikan tanpa
  penjelasan selain satu baris di log. Sekarang sumbernya dibedakan lewat
  `UrlSource`: duplikat ditolak untuk sumber **otomatis** (`Browser`,
  `Clipboard` — keduanya bisa terpicu berulang tanpa user bermaksud begitu),
  sementara input `Manual` selalu diterima dan hanya dicatat di log.
  Pencocokan URL juga mengenali URL asli **dan** URL final hasil redirect
  (`DownloadTask::matches_url`), jadi unduhan yang berbelok ke CDN tidak lolos
  dari filter setelah probe selesai.
- **Dialog `[a]` menghapus teks yang sudah diketik saat URL ditolak.** Menekan
  Enter dengan skema salah (mis. `htp://…`) menutup dialog dan mengosongkan
  input, sehingga semuanya harus diketik ulang. Dialog sekarang hanya ditutup
  kalau task benar-benar masuk antrian (`add_url` mengembalikan `bool`).
- **`config.toml` dengan sintaks rusak membuat DLM tidak bisa dijalankan sama
  sekali.** `Config::load()` memakai `?`, jadi satu salah ketik TOML membuat
  aplikasi keluar seketika — dan kalau diluncurkan lewat keybind, jendelanya
  menutup sebelum pesan error sempat terbaca. Sekarang isi yang rusak disalin
  ke `config.toml.invalid` (tidak ada pengaturan user yang hilang), alasannya
  dicetak ke terminal **dan** log `[l]`, lalu default dipakai dan config baru
  ditulis sehingga start berikutnya normal.
- **Nama kunci config yang salah ketik diabaikan diam-diam.** (`max_concurent`,
  `theme.hedaer`, …) Nilai yang tampak sudah diubah tapi yang berlaku tetap
  default, tanpa petunjuk apa pun. `unknown_keys()` sekarang membandingkan isi
  file dengan hasil serialisasi `Config::default()` — rekursif, jadi `[theme]`
  dan `[hyprland]` ikut diperiksa — dan melaporkannya di log `[l]`.
- **Dialog `[a]` tidak memberi tahu kenapa URL ditolak.** Setelah dialog
  dibiarkan terbuka (lihat di atas), menekan Enter dengan URL cacat tampak tidak
  melakukan apa-apa karena alasannya hanya masuk log `[l]`. Baris bantuan di
  dialog sekarang diganti pesan alasannya (warna `theme.error`), dan pesan itu
  hilang begitu user mulai mengetik lagi.
- **Notifikasi "link diterima" muncul untuk URL yang justru ditolak.** Jalur
  socket memberi notifikasi sebelum `add_url_with_context` memutuskan, jadi
  duplikat dan URL cacat tetap memunculkan notifikasi padahal tidak ada yang
  masuk antrian. Notifikasi sekarang hanya dikirim kalau task benar-benar
  ditambahkan (alasannya tetap tercatat di log `[l]`).
- **Menghapus unduhan yang sedang berjalan meninggalkan `.part.N` yatim.**
  `[d]` membatalkan token, langsung menghapus task, lalu menyapu part file —
  tetapi worker hanya melihat token itu saat chunk berikutnya tiba, dan chunk
  yang belum sempat mulai (di-stagger 100 ms per indeks) membuat part file
  **baru sesudah** penyapuan itu. Hasilnya berkas sampah di direktori unduhan
  tanpa jejak di daftar. Task yang dihapus kini dicatat di
  `App::removed_paths`, dan event terminal dari worker-nya
  (`Paused`/`Completed`/`Error`) memicu pembersihan kedua. Daftarnya dibatasi
  64 entri supaya tidak tumbuh sepanjang sesi, dan file final tidak pernah
  disentuh kalau ternyata unduhannya sempat selesai.
- **Overlay di terminal pendek kehilangan petunjuk penutupnya.** `centered_rect`
  tidak meng-clamp tinggi dialog, jadi pada terminal rendah isi overlay
  digambar keluar area dan baris `[any key] Close` yang terpotong. Tinggi kini
  di-clamp ke area, dan `fit_lines()` memastikan baris terakhir (petunjuk)
  selalu ikut tampil dengan memangkas isi dari tengah.

### Added

- **`tests/preflight.sh`** — menjalankan semua pemeriksaan CI dalam satu
  perintah: konsistensi versi, `bash -n` seluruh skrip, native host (compile +
  E2E), ekstensi (`node --check` + uji perilaku), validasi manifest beserta
  berkas yang dirujuk, konsistensi paket Arch, lalu `cargo fmt`/`clippy`/
  `test`/`build --locked` bila `cargo` tersedia (`--tanpa-rust` untuk
  melewatinya). Exit non-zero kalau ada yang gagal. Ini jalur verifikasi
  mandiri ketika GitHub Actions tidak bisa dipakai (mis. billing akun), yang
  membuat seluruh job CI berhenti sebelum sempat berjalan.

## [0.10.1] - 2026-10-31

### Fixed

- **`centered_rect` bisa overflow `u16`.** `r.width * pct` dihitung pada `u16`,
  jadi terminal yang sangat lebar (>910 kolom) membuat build debug panic dan
  build release menghitung lebar dialog yang salah. Perkaliannya kini memakai
  `u32`, dan `pct` dibatasi 100.
- **Cookie tidak lagi menumpuk di memori setelah unduhan selesai.** Entri
  `App::cookies` hanya dibuang saat task dihapus atau daftar dibersihkan,
  sehingga sesi login situs tetap tersimpan di RAM setelah berkasnya utuh
  (dan setelah task selesai dibiarkan di daftar berhari-hari). Sekarang entri
  dibuang begitu status menjadi `Completed`. Task `Error` sengaja **tidak**
  dibuang: `[r]` memerlukan cookie yang sama untuk mencoba ulang situs
  ber-login.
- **Entri unduhan browser tidak dihapus kalau pembatalannya gagal.** Sebelumnya
  `downloads.erase()` dipanggil tanpa memeriksa hasil `downloads.cancel()`.
  Kalau cancel ditolak, entri yang masih "paused" itu satu-satunya jejak
  unduhan di browser — menghapusnya membuat unduhan menghilang dari daftar
  tanpa bisa dipulihkan user.
- Pesan penutup `browser/install.sh` masih menjelaskan cara pakai lama
  (hanya klik kanan). Sekarang menyebut mode ambil alih, popup, dan permintaan
  persetujuan permission `downloads` + `storage`.

### Added

- **`tests/extension_test.js`** — uji perilaku `background.js` dengan objek
  `chrome` tiruan: urutan `pause → kirim → cancel → erase`, fallback
  `resume` saat host mati atau tidak menjawab, sakelar ambil alih, filter
  `blob:`/`data:`/`.m3u8`, deduplikasi id, `cancel` yang gagal, serta
  penanganan `referer`/cookie pada jalur klik kanan. Dijalankan CI di job
  *integration* (`node tests/extension_test.js`) karena bagian ini tidak
  tersentuh `cargo test`.

## [0.10.0] - 2026-10-31

### Added

- **Mode "ambil alih unduhan browser" (one-click, seperti IDM).** Sebelumnya
  setiap berkas butuh klik kanan → *Download with DLM*. Sekarang unduhan
  browser otomatis diteruskan ke DLM, jadi satu klik pada link sudah cukup.
  - Ekstensi mendengarkan `chrome.downloads.onCreated` (Chrome **dan**
    Firefox), lalu menahan unduhan itu dengan `downloads.pause(id)` —
    **bukan** membatalkannya — mengirim URL + `Referer` + cookie ke DLM,
    dan baru memanggil `downloads.cancel()` setelah DLM menjawab
    `{"status":"ok"}`. Kalau DLM tidak berjalan atau tidak menjawab dalam
    1,5 detik, unduhan cukup di-`resume` sehingga **browser yang
    melanjutkannya**: tidak ada berkas yang hilang dan tidak ada byte yang
    diunduh ulang.
  - Filter yang menjaga takeover tidak memangsa aset web: hanya `http(s)`,
    bukan unduhan yang dibuat ekstensi lain (`byExtensionId`), bukan
    `blob:`/`data:`/`filesystem:`, dan bukan manifest streaming
    (`.m3u8`/`.mpd`) yang butuh parser segmen HLS/DASH yang belum ada.
    Id yang sudah ditangani diingat supaya `onCreated` yang terpanggil dua
    kali tidak menghasilkan dua task.
  - **Popup setelan** (klik ikon ekstensi): sakelar *Ambil alih unduhan
    browser* (default aktif, disimpan di `chrome.storage.local`) dan
    indikator status DLM yang diambil lewat pesan `{"ping":true}`.
- **`dlm-host.py`: pesan `ping`.** Native host menjawab `{"status":"ok"}`
  kalau socket DLM bisa dihubungi, tanpa menambahkan unduhan apa pun — server
  membalas setiap baris yang masuk, termasuk request tanpa `url`, jadi adanya
  balasan sudah membuktikan TUI-nya hidup. Ada test E2E untuk kasus DLM hidup,
  DLM mati, dan ping yang tidak mengganggu request berikutnya.
- **Filter duplikat URL di `App::add_url_with_context`.** Takeover mengirim URL
  **sebelum** browser membatalkan unduhannya, jadi satu klik bisa tiba dua
  kali. URL yang sudah ada di antrian dan masih berjalan (`Probing`, `Queued`,
  `Downloading`, `Paused`, `Merging`) kini ditolak sebelum menyentuh SQLite,
  dan alasannya dicatat di log `[l]` — tanpa itu dua task akan berebut nama
  berkas dan menulis ke `.part.N` yang sama. Status `Completed` dan `Error`
  sengaja **tidak** menahan, supaya mengunduh ulang berkas yang sudah selesai
  atau mencoba lagi URL yang tadi gagal tetap mungkin.

### Changed

- **Permission ekstensi bertambah:** `downloads` (untuk memantau dan
  menahan unduhan) dan `storage` (untuk menyimpan sakelar popup). Chrome akan
  menampilkan peringatan permission baru saat ekstensi diperbarui. Matikan
  sakelar di popup kalau tidak menginginkan perilaku ini — tanpa itu ekstensi
  hanya meneruskan URL, tidak pernah membatalkan unduhan.
- `minimum_chrome_version: 96` di manifest Chrome, karena
  `downloads.pause()`/`downloads.resume()` baru tersedia sejak versi itu.
- `browser/extension/manifest.json` dan `manifest.firefox.json` kini memakai
  `popup.html` sebagai `default_popup`.
- CI memeriksa `popup.js` dengan `node --check` dan memastikan berkas yang
  dirujuk manifest (`background.js`, `popup.html`, ikon) benar-benar ada.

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
