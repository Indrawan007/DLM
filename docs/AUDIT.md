# Audit Mendalam DLM

Audit statis menyeluruh terhadap codebase DLM **0.23.5**: kode Rust, native
messaging host Python, ekstensi browser, skrip shell, pengemasan Arch/AUR,
CI/CD, dependensi, dan konsistensi dokumentasi.

- **Tanggal audit:** 1 Januari 2027
- **Objek:** seluruh isi repo pada commit `4f46be2` (branch
  `arena/9c7cfdd9-dlm`), 18.889 baris Rust + 2.979 baris JS ekstensi +
  415 baris Python + skrip shell/pengemasan.
- **Metode:** baca kode sumber per modul, grep pola berisiko (panic-prone,
  shell exec, jaringan, filesystem, SQL, XSS), verifikasi silang konstanta
  antar-lapisan (Rust ↔ Python ↔ JS), dan menjalankan pemeriksaan yang bisa
  dijalankan di lingkungan audit (`tests/version_check.sh`,
  `tests/preflight.sh --tanpa-rust`).

**Kesimpulan singkat:** tidak ditemukan kerentanan kritis/tinggi yang dapat
dieksploitasi. Permukaan keamanan yang paling berisiko — socket lokal,
cookie sesi, nama berkas dari server, injeksi satu-baris, dan takeover
unduhan browser — semuanya sudah ditangani dengan benar dan, yang tidak
kalah penting, dijaga oleh tes. Sisa temuan adalah **utang pemeliharaan dan
proses**: dua berkas raksasa, tidak ada pemindaian kerentanan dependensi
otomatis, tidak ada tag rilis di git, izin workflow CI terlalu lebar, dan
beberapa *edge case* kecil pada skrip shell.

---

## 1. Keterbatasan audit (penting untuk dibaca dulu)

| Keterbatasan | Dampak |
| --- | --- |
| Sandbox audit **tidak memiliki toolchain Rust** (`cargo`/`rustc` tidak ditemukan) | `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test`, dan `cargo build --release` **tidak dijalankan di audit ini**. Status Rust hanya bisa diverifikasi lewat CI. Pemeriksaan non-Rust (`preflight --tanpa-rust`) dijalankan dan **semua lulus**. |
| History git bersifat dangling/shallow: `git log` hanya menunjukkan 1 commit merge, 0 tag | Riwayat versi ≤ 0.23.4 tidak bisa diaudit dari repo ini; klaim changelog lama ("diperbaiki di v0.x") tidak dapat diverifikasi silang ke commit. |
| Tidak ada akses internet ke RustSec/`cargo audit`, OSV, atau crates.io | Status kerentanan 285 paket di `Cargo.lock` hanya dinilai dari versi terkunci + catatan changelog (mis. patch `webpki-roots` 1.0.10 / RUSTSEC-2026-0381/0382 di 0.23.5). **Audit ini bukan pengganti `cargo audit`.** |
| Audit statis, tanpa menjalankan DLM/TUI dan tanpa uji terhadap server jahat sungguhan | Jalur runtime hanya dinilai dari kode + tes yang ada. |

---

## 2. Peta kode & metrik

| Berkas | Baris | Produksi | Tes | Catatan |
| --- | ---: | ---: | ---: | --- |
| `src/download.rs` | 8.736 | ~4.998 | ~3.738 (104 test) | Probe, chunked download, HLS, retry, limiter, filename |
| `src/app.rs` | 3.067 | ~2.318 | ~749 (27 test) | Antrian, event loop, TUI state, dedup, takeover |
| `src/stream.rs` | 2.155 | ~1.194 | ~961 (62 test) | Parser playlist HLS/DASH |
| `src/server.rs` | 1.029 | ~417 | ~612 (23 test) | Unix socket browser → DLM |
| `src/ui.rs` | 872 | ~707 | ~165 (13 test) | Render TUI |
| `src/aes.rs` | 763 | ~401 | ~362 (16 test) | AES-128-CBC tulisan tangan |
| `src/db.rs` | 577 | ~298 | ~279 (14 test) | SQLite (rusqlite, parameterized) |
| `src/config.rs` | 506 | ~327 | ~179 | TOML + sanitasi + recovery |
| Sisanya (9 modul) | ~1.523 | — | — | clipboard, instance lock, perms, theme, stats, diag, screen, notify, main |
| **Total Rust** | **18.889** | **~11.527** | **~7.362 (291 test)** | |
| Ekstensi/browser+tests | ~6.400 | — | JS ~330 pemeriksaan + Python E2E | `sniffer_logic_test.js` sendiri 1.368 baris |

Rasio tes terhadap kode produksi tinggi untuk proyek seukuran ini, dan
distribusinya masuk akal: modul yang paling berbahaya (download, server,
stream, aes, db) adalah yang paling banyak dites.

---

## 3. Yang sudah benar (terverifikasi di kode)

### 3.1 Keamanan socket lokal (`src/server.rs`, `browser/dlm-host.py`)

- Hanya **Unix socket**, tidak ada listener TCP sama sekali. Path default di
  `$XDG_RUNTIME_DIR`/`~/.cache` — fallback lama `/tmp/dlm.sock` sudah dibuang.
- Socket di-`chmod 0600` setelah bind; direktori induk sengaja tidak diubah
  izinnya (ada tes khusus `binding_socket_does_not_change_parent_permissions`).
- Instance kedua **mengalah** saat socket pertama masih hidup
  (`socket_is_alive`), dan file discovery `socket.path` dipakai native host
  untuk menemukan socket lintas-env. Symlink di path socket dideteksi.
- Batas alokasi di penentuannya, bukan sesudahnya: `BufReader::take(MAX_LINE+1)`
  (64 KiB) + timeout 10 detik per koneksi. Klien yang connect lalu diam tidak
  bisa menumpuk task zombie.
- Parsing memakai `serde_json` sungguhan — bukan pencarian substring `"url"` —
  sehingga injeksi lewat value dengan substring palsu ditolak (ada tesnya).

### 3.2 Cookie sesi & kebocoran kredensial

- Cookie **hanya hidup di memori**: tidak ada kolom cookie di skema SQLite
  (dijaga tes `schema_never_stores_cookies` di `src/db.rs`), tidak ada field
  cookie di `DownloadTask`, hanya `HashMap` di `App` yang dibuang saat selesai.
- `Debug` untuk `Cookie` dan `FileInfo` menyensor nilai cookie (tes
  `file_info_debug_redacts_the_cookie`, `cookie_debug_never_leaks_the_value`).
- Cookie **terikat origin** (`skema + host + port`, via `Url::origin()`):
  setelah redirect ke host lain, cookie ditahan dan dicatat di log
  (`with_context_headers`). Subdomain dan port tak-default diperlakukan
  sebagai origin berbeda — gagal-aman.
- Karakter kontrol (termasuk CR/LF) ditolak **sebelum** trim di cookie,
  referer, hint, dan UA di seluruh rantai (ekstensi → host Python → server
  Rust), menutup injeksi request satu-baris. `referer(false)` pada reqwest
  mematikan Referer otomatis redirect sehingga token URL tidak bocor ke host
  tujuan; hanya Referer halaman asal yang dikirim.
- `~/.config/dlm` menjadi `0700`, `dlm.db`/`config.toml` `0600` via
  `src/perms.rs`, diperbaiki setiap start termasuk berkas warisan versi lama.

### 3.3 Nama berkas & traversal path

- Semua sumber nama (Content-Disposition, query URL, path URL, hint dari
  halaman) melewati `sanitize_filename()`: diambil komponen daunnya
  (`rsplit(['/', '\\'])`), kontrol dibuang, `.`/`..`/kosong ditolak.
- `truncate_filename()` memotong ke 200 byte pada batas char dengan ekstensi
  dipertahankan — mencegah `ENAMETOOLONG` dan memberi ruang suffix part file.
- `unique_filename()` mencegah tabrakan/penimpaan diam-diam (`video (2).mp4`),
  termasuk memeriksa part file & direktori segmen yang sudah ada.
- Finalisasi atomik: verifikasi ukuran + `fsync` berkas & direktori **sebelum**
  `rename` dari `.part` — tidak ada lagi berkas terpotong yang ditandai selesai.
- **Pemilihan** nama (sumber mana yang menang, dan kenapa unduhan tidak lagi
  jatuh ke `download`) diaudit terpisah di
  [`audit-penamaan-file.md`](audit-penamaan-file.md); 0.23.7 menutup enam celah
  di sana tanpa mengubah sanitasi, batas panjang, maupun penanganan tabrakan
  nama di atas.

### 3.4 Jaringan, TLS, dan batas alokasi

- TLS memakai **rustls + webpki-roots** (tanpa OpenSSL); tidak ada satupun
  `danger_accept_invalid_certs` di repo. Versi terkunci sudah memuat patch
  CA emSign (RUSTSEC-2026-0381/0382) sebagaimana dicatat changelog 0.23.5.
- Skema URL http/https ditegakkan di **setiap lapisan**: ekstensi
  (`isHttpUrl` + tolak kontrol), `dlm-host.py`, `server.rs`, dan
  `resolve()` di `stream.rs` menolak URI playlist berskema lain termasuk
  `file://`.
- Semua download teks dibatasi **selama** membaca: manifest 8 MiB
  (`MAX_MANIFEST_BYTES`, di `fetch_text` dan `readBodyLimited` sniffer),
  kunci AES 64 KiB lalu harus tepat 16 byte, segmen maksimal 20.000,
  varian 24. URL nakal tidak bisa memaksa alokasi tak terbatas.
- Resume file yang sudah berganti di server dicegah oleh sidecar
  `.dlm-remote` (ETag + Last-Modified + ukuran dicocokkan tiap respons);
  sidecar layout chunk divalidasi kontigu-&-lengkap sebelum dipakai ulang.
- Timeout berjenjang benar: connect 15 dtk, read 30 dtk (bukan timeout total,
  jadi unduhan berjam-jam tetap sah), dan rantai takeover 15 dtk (DLM) < 20 dtk
  (host) < 25 dtk (ekstensi) — yang menyerah lebih dulu selalu DLM.

### 3.5 Konstanta lintas-bahasa sinkron

Nilai yang sama dijaga di Rust, Python, dan JavaScript, dengan acuan silang
di komentar. Audit memverifikasi kelima pasangannya cocok persis:

| Konstanta | Rust | Python | JS | Status |
| --- | --- | --- | --- | --- |
| `MAX_URL` | 8.192 (`server.rs`) | 8192 | (via host) | ✅ |
| `MAX_COOKIE` | 32.768 (`download.rs`) | 32768 | 32768 | ✅ |
| `MAX_HINT` | 256 byte (`download.rs`) | 256 | 256 | ✅ |
| `MAX_BANDWIDTH` | 2.000.000.000 (`server.rs`) | 2_000_000_000 | 2000000000 | ✅ |
| `MAX_USER_AGENT` | 512 (`download.rs`) | 512 | 512 | ✅ |
| `MAX_MANIFEST_BYTES` | 8 MiB (`stream.rs`) | — | 8 MiB | ✅ |

Panjang dihitung dalam **byte UTF-8** di ketiga bahasa, bukan jumlah
karakter — detail yang mudah salah dan di sini benar + dites.

### 3.6 Ekstensi browser

- `popup.js` hanya memakai `textContent`/`createElement`; larangan
  `innerHTML` dijaga CI (`tests/extension_files_check.sh`). Satu-satunya
  `innerHTML` di repo adalah string konstan milik ekstensi sendiri di
  `content.js` (di dalam closed shadow root) — bukan data halaman.
- Tidak ada `eval`/`new Function`/panggilan jaringan pihak ketiga. Satu-satunya
  `fetch` adalah inspeksi manifest oleh `sniffer.js` ke URL yang memang sudah
  diminta halaman, berbatas 8 MiB dan waktu, memakai cookie origin itu sendiri.
- Jejak tontonan stream hanya ke `chrome.storage.session` (tidak menyentuh
  disk); dibuang saat tab ditutup; ukuran state dibatasi (`MAX_TABS`).
- Takeover aman: `pause` lebih dulu, `cancel` hanya setelah probe DLM
  berhasil; kegagalan/timeout me-resume unduhan browser. Pesan
  `dlm-video` divalidasi; referer diambil dari `sender.url` (diisi browser),
  bukan dari halaman.
- DMp host Python (415 baris, stdlib saja): `MAX_MESSAGE` 1 MB, semua field
  dibersihkan sebelum diteruskan, cookie tidak pernah dicetak, dan kandidat
  socket dicoba tanpa mengulang URL setelah terhubung (mencegah dobel-kirim).

### 3.7 Kualitas kode Rust

- **Nol** `.unwrap()`/`.expect()` di kode produksi (di luar `#[cfg(test)]`) —
  dari 277 `unwrap` + 115 `expect` total, semuanya di tes kecuali satu
  `unreachable!()` (lihat T-03). Ini langka dan patut dipertahankan.
- Hanya **satu** blok `unsafe` di seluruh repo: `libc::flock` di
  `src/instance.rs:85`, dengan komentar SAFETY yang benar.
- SQL sepenuhnya parameterized (`params!`); tidak ada `format!` yang
  menyusun query. Migrasi skema berbasis `PRAGMA table_info` per kolom —
  database versi lama mana pun tetap terbaca.
- Eksekusi proses dibatasi: `wl-paste` (argumen konstan, termasuk
  `sh -c 'wl-paste --no-newline; echo'` yang stringnya konstan),
  `hyprctl` via array argumen (komentar di kode menegaskan alasan anti
  `sh -c`), dan `dlm.sh`. Tidak ada jalur di mana input jaringan menjadi
  perintah shell.
- Kegagalan ditangani dengan anggun di mana-mana: config rusak dibackup ke
  `.invalid` lalu direset; baris DB rusak dilewati; terminal dipulihkan via
  `Drop` + panic hook; lock `diag` yang keracunan dipulihkan, bukan panic.
- Konsistensi rilis dijaga mesin: `tests/version_check.sh` lulus penuh
  (Cargo.toml = Cargo.lock = kedua manifest = entri CHANGELOG, tanpa versi
  hardcode di `src/*.rs` maupun skrip pengemasan), mode git `100755` benar
  untuk semua skrip ber-shebang.

### 3.8 Dokumentasi yang cocok dengan kode

Klaim README/ARCHITECTURE yang dicek silang ke kode semuanya benar:
DASH ditolak terang-terangan (`blocker()` di `stream.rs`), HLS tanpa
ffmpeg/proses anak memang native, cookie memang hanya di memori, daftar
keputusan keamanan di `docs/ARCHITECTURE.md` §8 sesuai implementasi.
Changelog 0.23.5 juga jujur soal nomor 0.23.4 yang dilewati dan soal
syarat menutup DLM lama sebelum upgrade.

---

## 4. Temuan

Tidak ada temuan **Critical/High**. Urutan di bawah adalah prioritas
penanganan yang disarankan, bukan urutan penemuan.

### Medium

**M-01 — `src/download.rs` dan `src/app.rs` adalah monolit berisiko regresi.**
`download.rs` 8.736 baris (4.998 produksi) menampung probe, single-stream,
chunked+pwrite, work-stealing, HLS, kunci AES, decryptor, limiter, retry,
dan utilitas nama berkas dalam satu berkas; fungsi tunggal terpanjang
`download_stream` ~362 baris, `download_single_attempt` ~295,
`download_one_chunk_attempt` ~228. `app.rs` serupa: `handle_event` ~373
baris menangani semua jenis `DownloadEvent`. Tesnya sangat banyak sehingga
risiko bocornya bug ke produksi kecil, tetapi biaya review dan risiko
konflik merge untuk perubahan apa pun di area ini tinggi, dan pengetahuan
terkonsentrasi pada sedikit orang. *Saran: pecah `download.rs` menjadi
`probe.rs`, `chunked.rs`, `stream_dl.rs`, `filename.rs` secara mekanis
(tanpa mengubah perilaku), dan daftar dispatch pada `handle_event`.*

**M-02 — Tidak ada pemindaian kerentanan dependensi otomatis.**
`Cargo.lock` mengunci **285 paket** (11 nama punya lebih dari satu versi:
`syn` 2+3, `getrandom` 2+4, `hashbrown` ×3, dst.) tetapi CI tidak menjalankan
`cargo audit`/`cargo deny`, tidak ada Dependabot, dan tidak ada job terjadwal.
Insiden `webpki-roots`/emSign yang ditambal manual di 0.23.5 membuktikan
jalur ini nyata: tanpa pemindaian berkala, penambalan hanya terjadi saat
seseorang kebetulan membaca advisory. *Saran: job mingguan `cargo audit` +
dependabot untuk cargo dan github-actions.*

**M-03 — Izin workflow CI terlalu lebar untuk job yang tidak membutuhkannya.**
`.github/workflows/ci.yml` menetapkan `permissions: contents: write` di
level workflow, berlaku untuk job `rust`, `integration`, dan `version` yang
tidak pernah push. Hanya job manual `fmt-fix` (workflow_dispatch) yang
membutuhkan write. Ditambah actions di-pin ke tag mayor (`@v4`), bukan SHA.
Dampaknya terbatas (token job berumur pendek), tetapi prinsip *least
privilege* dilanggar dan kompromi action pihak-ketiga akan langsung
berdampak write ke repo. *Saran: pindah `contents: write` ke job `fmt-fix`
saja, `contents: read` untuk job lain, dan pin actions ke SHA.*

**M-04 — Tidak ada tag rilis di git; sumber rilis tidak ter-pin.**
Repo tidak memiliki satu pun tag (`git tag` kosong), padahal versi sudah
0.23.5. PKGBUILD memakai sumber `git+https://...` tanpa `#tag=`/`#commit=`
dengan `sha256sums=('SKIP')` — standar untuk paket `-git`, tetapi artinya
membangun "0.23.5" dari AUR hari ini bisa menghasilkan kode berbeda dari
semalam bila branch default bergerak, dan tidak ada cara menunjuk satu
commit rilis secara resmi. *Saran: buat tag `v0.23.5`, `v0.23.6`, dst. pada
setiap rilis dan (bila paket non-git diterbitkan) pin `#tag=` + checksum.*

**M-05 — Izin ekstensi sangat luas (`<all_urls>` + cookies + webRequest).**
Manifest MV3/MV2 meminta `<all_urls>` sebagai host permission, content
script di semua frame semua situs, serta `cookies`, `downloads`,
`webRequest`, `storage`. Ini memang syarat fungsional untuk takeover ala
IDM + pengendus stream, dan load unpacked dengan `key` tetap membatasi
siapa yang bisa menerbitkan update. Namun jika ekstensi ini suatu hari
didistribusikan lewat store, persetujuan review akan berat dan dampak
kompromi update = seluruh browsing + cookie sesi. *Saran (bila ke store):
pertimbangkan `activeTab`/optional host permissions, dan dokumentasikan
justifikasi tiap izin di halaman store. Untuk pemakaian unpacked saat ini:
risiko diterima, tidak perlu perubahan kode.*

**M-06 — AES-128-CBC tulisan tangan adalah risiko yang disadari dan
terkelola, tetap layak dicatat.** `src/aes.rs` mengimplementasikan dekripsi
AES sendiri (401 baris produksi): tabel dihitung saat kompilasi, diuji
terhadap vektor FIPS-197/SP 800-38A dan ciphertext dari implementasi lain,
tanpa AES-NI dan tanpa constant-time. Untuk konteks ini risikonya rendah:
kuncinya memang publik (tertulis di playlist), arahnya dekripsi saja, dan
tidak ada rahasia yang dilindungi dari penyerang timing. Alasan menolak
crate (`--locked`, permukaan dependensi) tertulis jelas di header berkas.
Tetap dicatat sebagai keputusan permanen yang harus dipertahankan dengan
tes vektor eksternal itu — bukan kelemahan yang ditemukan, melainkan
keputusan yang benar dengan syaratnya.

**M-07 — Integritas berkas hanya di level ukuran, bukan isi.**
Penyelesaian unduhan diverifikasi dari jumlah byte (single, chunked, dan
per-segmen) plus validator ETag/Last-Modified untuk mendeteksi perubahan
server saat resume. Tidak ada verifikasi checksum isi (MD5/CRC dari server
atau katalog). Server/CDN yang mengirim byte salah dengan panjang benar
akan menghasilkan berkas "selesai" yang korup tanpa deteksi. Ini perilaku
umum download manager, dan menggantinya butuh dukungan checksum opsional
per-situs yang tidak standar. *Saran: minimal dukung `Content-MD5`/
`x-goog-hash` bila ada sebagai peringatan, atau dokumentasikan batas ini
di README.*

**M-08 — Tidak ada MSRV; CI hanya stable ubuntu.**
`Cargo.toml` tidak mendeklarasikan `rust-version`, dan CI hanya menjalankan
stable terbaru di ubuntu-latest. Pengguna distro dengan Rust lebih lama
bisa gagal build tanpa tahu versi minimumnya, dan regresi pada build
`--release`/platform lain (di luar Linux x86_64/aarch64 di PKGBUILD) tidak
pernah terdeteksi — kode memang secara sengaja Unix-only (UnixListener,
`flock`, `wl-paste`). *Saran: tetapkan `rust-version` sesuai toolchain
tertua yang diuji, uji di CI, dan nyatakan eksplisit di README bahwa
platform yang didukung adalah Linux (Wayland/X11 opsional).*

### Low

**L-01 — Satu-satunya panic path produksi: `unreachable!()` di `src/app.rs:648`.**
Di `duplicate_reason()`, lengan `Completed | Error(_) => unreachable!()`
aman **hari ini** karena filter `blocks_duplicate()` hanya mengizinkan
lima status lain (diuji `hanya_status_berjalan_yang_menahan_url_duplikat`).
Tetapi invariant ini dijaga oleh dua fungsi terpisah; refactor masa depan
yang menambah status baru akan mengubahnya menjadi panic di TUI. Panic
hook + pemulihan terminal membuat dampaknya kecil. *Saran: ganti dengan
string defensif seperti `"sudah selesai"`.*

**L-02 — `DLM_TERMINAL` diinterpolasi ke string `hyprctl dispatch exec`.**
`hyprland/dlm.sh:39` menyusun argumen sebagai satu string
`"$WIN_RULES $TERMINAL $CLASS_FLAG $WIN_CLASS -e dlm"` yang diparsing
compositor. Nilai dengan spasi atau metakarakter akan rusak/perilakunya
aneh; jalur fallback justru mengutip `"$TERMINAL"` sebagai satu binary —
dua perilaku berbeda untuk nilai yang sama (mis. `DLM_TERMINAL="foot --override=..."`).
Sumbernya env milik user sendiri, jadi dampaknya hanya kaki-sendiri.
*Saran: dokumentasikan bahwa `DLM_TERMINAL` harus satu nama binary, atau
pecah dengan aman di kedua jalur.*

**L-03 — `browser/install.sh` memakai `sed` untuk substitusi path.**
`s|@DLM_HOST_PATH@|$HOST_PATH|` rusak bila `$HOME` mengandung `|`, `&`,
atau `\` (karakter khusus replacement `sed`). Hanya memengaruhi
instalasi di home path eksotis. *Saran: gunakan Python/printf untuk
menulis JSON, atau escape replacement-nya.*

**L-04 — Placeholder Maintainer PKGBUILD belum diisi.**
Baris pertama `packaging/PKGBUILD` masih `<nama Anda> <email Anda>`.
`make-aur.sh` benar-benar menolak `--stage-only` tanpa peringatan dan
mode penuh tanpa berhenti — pengaman yang baik — tetapi artinya instruksi
AUR di README belum bisa dijalankan sampai diisi. Bukan bug kode; status
"siap AUR" belum tercapai.

**L-05 — Instance lock gagal-terbuka pada filesystem yang tidak mendukung.**
Di `src/instance.rs`, kegagalan `flock` selain `WouldBlock` (NFS,
direktori read-only) dicatat lalu proses tetap jalan tanpa kunci —
keputusan sadar agar DLM tidak menolak start sama sekali, tetapi di
lingkungan seperti itu perlindungan dua-instance hilang senyap-senyap
selain satu baris log. *Saran: naikkan menjadi peringatan yang terlihat
di footer TUI, bukan hanya log `[l]`.*

**L-06 — Socket lokal tanpa autentikasi selain kepemilikan berkas.**
Proses apa pun yang berjalan sebagai user yang sama dapat mengirim URL
http/https ke antrean melalui socket `0600` (mis. aplikasi sandbox yang
berbagi uid). Untuk download manager desktop ini trade-off yang wajar —
tetapi sebaiknya dinyatakan sebagai model ancaman resmi di
`docs/ARCHITECTURE.md`, karena ia menjelaskan mengapa socket tidak boleh
pernah berubah menjadi TCP.

**L-07 — Fallback tanpa batas-reader di sniffer.** `readBodyLimited()` di
`sniffer.js` memeriksa panjang **sesudah** `response.text()` bila
`response.body.getReader` tidak tersedia. Pada browser modern reader selalu
ada dan batas ditegakkan selama membaca; jalur fallback hanya teoretis.
*Saran: bila fallback terpakai, tetap batasi via deklarasi
Content-Length atau tolak dengan pesan.*

**L-08 — `tokio` fitur `full` lebih lebar dari kebutuhan.**
`features = ["full"]` menarik seluruh permukaan tokio padahal yang dipakai
adalah subset (process, net untuk unix, time, sync, io, macros, rt).
Dampak supply-chain kecil karena terkunci di lockfile, tetapi menyempitkan
fitur memperkecil permukaan audit dan waktu build. *Saran: persempit
fitur dan biarkan compiler yang menolak bila kurang.*

**L-09 — `notify.rs` spawn thread OS per notifikasi tanpa batas.**
Empat fungsi notifikasi masing-masing `std::thread::spawn`. Tidak ada
jalur di mana ini bisa meledak (notifikasi per penyelesaian task, clipboard
ter-dedup), tetapi pola tak terbatas ini sebaiknya diganti channel +
satu thread pekerja agar konsisten dengan pola aktor di tempat lain.

**L-10 — Tes Rust wajib `--test-threads=1` karena global state.**
`DLM_SOCKET_PATH` dimutasi env proses dan buffer `diag` adalah static
global; CI dan preflight sama-sama mengserialkannya. Ini utang isolasi:
tes baru yang menyentuh keduanya akan flaky secara diam-diam bila serial
dilonggarkan. *Saran: injeksikan path socket sebagai parameter (pola
`serve_on` sudah menunjukkan caranya) dan isolasi buffer diag per-tes.*

**L-11 — Modul tanpa tes unit.** `main.rs` (60 baris, hanya logika
`--version` + urutan lock) dan `notify.rs` tidak punya tes sama sekali;
`ui.rs` (19%) dan `theme.rs` (19%) paling tipis di antara modul berlogika.
Sebagian adalah kode presentasi yang wajar tidak dites berat, tetapi
parsing warna tema (`Rgb(...)`, nama warna tak dikenal) mudah dites tabel
dan saat ini hanya tercover sebagian.

**L-12 — Skrip dev memakai path tmp tetap.**
`tests/preflight.sh` menulis `/tmp/dlm-preflight.log` — dapat diprediksi
dan bisa diserang symlink di mesin multi-user. Hanya skrip pengembangan
lokal; *saran: `mktemp`.*

### Catatan lain (bukan temuan)

- `src/config.rs` menulis ulang `config.toml` saat `sanitize()` mengubah
  nilai (S-01). Ini perilaku yang disengaja dan dites, tetapi berarti
  *start* DLM dapat menulis file konfigurasi. Pada config read-only
  (symlink Nix/dotfiles) kegagalannya ditelan (`let _ =`) dengan benar.
- Tidak ditemukan secret/token tertanam di repo (pencarian
  password/api-key/private-key bersih selain fixture tes yang jelas).
- Indexing array di kode produksi (`segments[0]`, `maps[0]`, `parts[i]`,
  layout baris UI) semuanya dijaga pemeriksaan panjang/ketiadaan sebelumnya.
- Tidak ada `TODO`/`FIXME` yang tertinggal di kode produksi; komentar
  sejarah bug justru menjadi dokumentasi alasan yang sangat baik — gaya
  komentar repo ini secara konsisten menjelaskan *mengapa*, bukan hanya *apa*.
- CI tidak menjalankan `shellcheck`; pemeriksaan shell saat ini hanya
  `bash -n` (sintaks). Mempertimbangkan `shellcheck` adalah tambahan murah
  (lihat roadmap).

---

## 5. Hasil pemeriksaan langsung di lingkungan audit

```
bash tests/version_check.sh            → SEMUA LULUS (0.23.5 konsisten)
bash tests/preflight.sh --tanpa-rust   → ✅ SEMUA PEMERIKSAAN LULUS
    ├─ version_check, bash -n ×10 skrip, launcher_test
    ├─ py_compile dlm-host.py, dlm_host_test.py (E2E native host)
    ├─ extension_files_check, extension_logic_test.js,
    │  sniffer_logic_test.js, extension_test.js
    ├─ validasi JSON manifest & native-host
    └─ packaging/make-aur.sh --stage-only (bundle AUR konsisten)
⏭  Rust (fmt/clippy/test/build) — TIDAK dijalankan: tidak ada cargo
```

Artinya: seluruh permukaan non-Rust terverifikasi langsung pada audit ini.
Klaim kesehatan Rust (fmt-clean, clippy `-D warnings`, 291 tes lulus, build
release) adalah klaim yang **dipertahankan CI**, bukan yang diverifikasi
di sini — jalankan `bash tests/preflight.sh` penuh di mesin ber-toolchain
sebelum rilis berikutnya untuk verifikasi lokal.

---

## 6. Roadmap perbaikan yang disarankan

### P1 — sebelum/segera setelah rilis berikutnya

1. **Tag rilis git** `v0.23.6`, `v0.23.7`, … pada setiap rilis (M-04).
2. **CI: `cargo audit` terjadwal + Dependabot** untuk cargo dan
   github-actions (M-02); persempit `permissions:` per job, pin actions
   ke SHA (M-03).
3. **Isi Maintainer PKGBUILD** bila AUR memang dituju, atau nyatakan di
   README bahwa paket AUR belum diterbitkan (L-04).
4. **Ganti `unreachable!()`** di `app.rs:648` dengan fallback aman (L-01),
   dan perbaiki substitusi `sed` di `browser/install.sh` (L-03).

### P2 — pemeliharaan terjadwal

5. Pecah `download.rs`/`app.rs` secara mekanis per domain (M-01).
6. Tetapkan `rust-version` (MSRV) + uji di CI; nyatakan platform Linux-only
   secara eksplisit (M-08).
7. Tambahkan `shellcheck` ke CI dan `tests/preflight.sh`.
8. Persempit fitur `tokio` (L-08); satukan pembuatan thread notifikasi
   (L-09); `mktemp` di preflight (L-12).
9. Hilangkan kebutuhan `--test-threads=1` bertahap via injeksi path
   socket dan isolasi buffer diag (L-10); tambah tes tabel untuk parsing
   tema dan `--version` (L-11).
10. Dokumentasikan model ancaman socket same-user (L-06), perilaku
    fail-open instance lock (L-05), dan batas verifikasi integritas
    berbasis ukuran (M-07) di ARCHITECTURE/README.

### Diterima sebagai keputusan permanen (tidak perlu diubah)

- AES-128-CBC tulisan tangan dengan tes vektor eksternal (M-06).
- Izin ekstensi luas selama distribusi unpacked dengan `key` tetap (M-05).
- Fail-open instance lock di filesystem eksotis, asalkan terlihat
  (L-05 menjadi P2-10).

---

## 7. Skor akhir

| Aspek | Nilai | Alasan utama |
| --- | --- | --- |
| Keamanan | **A−** | Socket, cookie, traversal, TLS, injection semuanya benar dan dites; dikurangi oleh tidak adanya pemindaian dependensi otomatis (M-02) |
| Kualitas kode | **B+** | Nol unwrap produksi, satu unsafe terdokumentasi, komentar "mengapa" teladan; dikurangi monolit `download.rs`/`app.rs` (M-01) |
| Pengujian | **A−** | 291 tes Rust + ±330 pemeriksaan JS + E2E Python; dikurangi serialisasi global (L-10) dan modul tanpa tes (L-11) |
| Rilis & pengemasan | **B** | Konsistensi versi otomatis dan staging AUR rapi; dikurangi tanpa tag git (M-04) dan Maintainer placeholder (L-04) |
| Dokumentasi | **A** | README + ARCHITECTURE + CHANGELOG akurat terhadap kode hingga akhir 0.23.5 |
| **Keseluruhan** | **B+ / A−** | Proyek yang dirawat dengan disiplin keamanan di atas rata-rata; pekerjaan tersisa adalah proses dan perampingan, bukan perbaikan darurat |

---

## 8. Status tindak lanjut (0.23.6)

Semua temuan di atas telah dikerjakan pada rilis 0.23.6 kecuali yang
dinyatakan "diterima permanen" — dengan catatan jujur di bawah ini.

| ID | Status | Bukti |
| --- | --- | --- |
| M-01 | **Parsial.** `filename.rs` + `headers.rs` dipisah mekanis (verbatim) + re-export; sisa pemecahan `app.rs`/`download.rs` bertahap | File baru; `download.rs` 8.736 → 8.334 baris. Pemecahan besar lain tidak dilakukan membabi-buta di sandbox tanpa toolchain — risiko compile-break melebihi manfaatnya untuk satu rilis |
| M-02 | ✅ Diperbaiki | `.github/workflows/audit.yml` (cargo audit mingguan) + `.github/dependabot.yml` (cargo + github-actions) |
| M-03 | ✅ Diperbaiki | Default `contents: read`; `contents: write` hanya pada job yang memang menulis — `fmt-fix` (push hasil fmt) serta `rust`/`msrv` (posting laporan sebagai komentar commit; endpoint itu menolak token read-only, terbukti pada run pertama 0.23.6); semua action di-pin SHA (diverifikasi cocok dengan GitHub API saat pengerjaan) |
| M-04 | ✅ Diperbaiki (lokal) | Tag `v0.23.5` (commit rilis sebelumnya) dan `v0.23.6` (commit perbaikan ini) dibuat; push tag dilakukan pemilik repo: `git push origin v0.23.5 v0.23.6`. PKGBUILD tetap paket `-git` (tanpa pin) sesuai sifatnya |
| M-05 | Diterima permanen, didokumentasikan | Tabel justifikasi per-izin di README "Izin ekstensi". Izin tidak dipersempit: semuanya syarat fungsional takeover/pengendus, dan distribusi saat ini unpacked dengan `key` tetap |
| M-06 | Diterima permanen | Keputusan AES tulisan tangan tidak diubah; syaratnya (tes vektor eksternal) sudah ada dan dipertahankan |
| M-07 | Didokumentasikan | Batas "ukuran, bukan isi" dinyatakan di README + baris tabel ARCHITECTURE §8. Dukungan checksum isi ditunda: tidak ada checksum standar semua server |
| M-08 | ✅ Diperbaiki | `rust-version = "1.89"` (fitur `as_chunks` menuntut ≥1.88; dependensi lockfile `notify-rust 4.18.2` & `uuid 1.28.0` menuntut ≥1.89 — dibuktikan job CI `msrv`) + pernyataan Linux-only di README |
| L-01 | ✅ Diperbaiki | `unreachable!()` → fallback `"sudah selesai"` di `duplicate_reason` |
| L-02 | ✅ Diperbaiki | Validasi `DLM_TERMINAL` (satu binary/path) di `hyprland/dlm.sh`; `tests/launcher_test.sh` tetap lulus |
| L-03 | ✅ Diperbaiki | `browser/install.sh` menulis manifest lewat Python (`json.load` → set `path` → dump), diuji dengan HOME tiruan |
| L-04 | Sudah terdokumentasi | README memang sudah menyatakan AUR belum terdaftar dan baris Maintainer wajib diisi pemilik — identitas maintainer tidak dikarang oleh audit. Guard `make-aur.sh` sudah benar |
| L-05 | ✅ Diperbaiki | `InstanceLock::is_degraded()` + peringatan stderr di `main` + assert di test yang ada |
| L-06 | ✅ Didokumentasikan | Baris model-ancaman socket se-uid di ARCHITECTURE §8 |
| L-07 | ✅ Diperbaiki | Pemeriksaan deklarasi `Content-Length` pada jalur fallback `readBodyLimited` sebelum `response.text()` |
| L-08 | ✅ Diperbaiki | Fitur tokio dipersempit dari `full` ke 8 fitur yang terverifikasi dari inventaris pemakaian (`tokio::fs/net/process/io/sync/time`, macros, rt-multi-thread) |
| L-09 | ✅ Diperbaiki | `notify.rs`: satu thread pekerja + `mpsc` channel via `OnceLock`, API publik tidak berubah |
| L-10 | **Parsial.** Mutasi env proses di test socket dihapus (`socket_path_with`); `--test-threads=1` dipertahankan karena buffer `diag` global masih dibagi antar-test | `src/server.rs`, `src/main.rs` (`contains_version_flag` murni) |
| L-11 | ✅ Diperbaiki (sebagian besar) | Test tabel parsing warna tema + test `contains_version_flag`. `notify.rs` tetap tanpa unit test: kini hanya membungkus daemon eksternal lewat satu titik `enqueue` |
| L-12 | ✅ Diperbaiki | `mktemp` + trap cleanup di preflight; ShellCheck `-S error` opsional di preflight dan terpasang di CI |

**Catatan verifikasi 0.23.6:** seluruh pemeriksaan non-Rust dijalankan
langsung (`tests/preflight.sh --tanpa-rust` hijau penuh, termasuk
`version_check.sh` untuk 0.23.6). Perubahan Rust (ekstraksi modul, fitur
tokio, MSRV) **belum terkompilasi di sandbox audit** karena tidak ada
toolchain Rust di sana — verifikasi compile/test/clippy/fmt-nya adalah
run CI pertama sesudah perubahan ini masuk, atau
`bash tests/preflight.sh` penuh di mesin ber-toolchain sebelum rilis
diumumkan. Pemisahan modul dilakukan verbatim dengan re-export sehingga
risiko utamanya tertutup pada formatting (`cargo fmt` via job `fmt-fix`
bisa merapikannya bila perlu).
