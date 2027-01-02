# Audit Penamaan Berkas

Audit terfokus pada **penamaan berkas unduhan**: dari mana DLM mengambil nama,
kenapa sebagian unduhan berakhir bernama `download` (atau `index.mp4`,
`download.php`) alih-alih nama berkas sebenarnya, dan apa yang diperbaiki di
**0.23.7**.

- **Tanggal:** 2 Januari 2027
- **Objek:** `src/filename.rs` (penamaan murni), pemanggilnya di
  `src/download.rs` (`probe_headers`, `probe_via_get`, `file_info_from_response`,
  `stream_file_info`), serta pemakai hasilnya di `src/app.rs`
  (`DownloadEvent::Probed` → `unique_filename`).
- **Versi sebelum perbaikan:** 0.23.6.

**Ringkasan:** kerusakan yang dilaporkan — "namanya malah `download`, bukan nama
filenya" — bukan satu bug, melainkan **enam** celah di satu keputusan yang sama:
sumber nama yang dikenali terlalu sempit (hanya `?filename=` dan segmen path
terakhir), nama generik endpoint diterima apa adanya, dan tidak ada jalan
keluar selain string cadangan `download` ketika semua sumber itu kosong.
Perbaikannya terkonsentrasi di `filename.rs` (fungsi murni) ditambah tiga titik
pemanggil di `download.rs`, jadi sanitasi anti-traversal, pemotongan 200 byte,
dan penanganan tabrakan nama tidak berubah.

---

## 1. Peta jalur penamaan

Nama akhir sebuah unduhan ditentukan berurutan oleh:

| # | Sumber | Kode | Menang atas |
| --- | --- | --- | --- |
| 1 | `Content-Disposition` (`filename*` → `filename`) | `content_disposition_filename` | semuanya |
| 2 | Hint dari halaman (judul video, lewat ekstensi browser) | `FilenameHint` + `apply_filename_hint` | URL, **bukan** `Content-Disposition` |
| 3 | `?filename=` / `?file_name=` | `extract_filename` | path |
| 4 | Segmen path terakhir | `extract_filename` | — |
| 5 | `?file=` / `?name=` / `?download=` / `?unduh=` (0.23.7) | `extract_filename` | path generik |
| 6 | Cadangan `download` (+ ekstensi dari `Content-Type`, 0.23.7) | `extract_filename` + `with_content_type_extension` | — |

Semua nilai melewati `sanitize_filename` (ambil komponen daun, buang karakter
kontrol, tolak `.`/`..`/kosong) dan `truncate_filename` (200 byte, ekstensi
dipertahankan). Hasilnya disimpan di `FileInfo.filename`; `app.rs` lalu
menambahkan akhiran ` (1)`, ` (2)` lewat `unique_filename` kalau namanya sudah
dipakai task lain atau sudah ada di disk.

Dua flag ikut menentukan perilaku: `filename_from_content_disposition` dan
`filename_from_url_query`. Keduanya dibaca untuk memutuskan apakah HEAD sudah
cukup (tanpa probe GET kedua) dan apakah nama baru boleh mengalahkan nama yang
sudah dimiliki sebuah task saat retry.

---

## 2. Metode & keterbatasan

Sandbox audit ini **tidak punya toolchain Rust** (`cargo`/`rustc` tidak ada),
jadi `cargo test` tidak bisa dijalankan di sini. Karena itu:

1. Seluruh keputusan penamaan dibaca langsung dari kode (fungsi murni: string
   masuk, string keluar — tidak ada jaringan/disk).
2. Logika 0.23.6 dan logika usulan **diport ke Python** lalu dijalankan atas
   korpus URL/kepala HTTP yang sama, supaya selisih perilakunya terlihat
   sebagai tabel, bukan dugaan. Hasilnya ada di §4.
3. Perbaikan diimplementasikan di Rust bersama tes unit baru
   (`src/filename.rs`); kompilasi dan tesnya diverifikasi CI
   (`cargo test`, `cargo clippy -D warnings`), bukan di sandbox ini.

Yang **tidak** bisa dibuktikan di sini: perilaku terhadap server sungguhan
(header aneh dari CDN tertentu) dan hasil `cargo fmt`. Tes unit menutup
semantikanya; sisanya menunggu run CI pertama.

---

## 3. Temuan

### N-01 — Cadangan `download` tanpa ekstensi (Tinggi)

`extract_filename` mengambil `path_segments().next_back()` — segmen terakhir
**apa adanya**. Untuk URL yang path-nya berakhir `/`, hasilnya string kosong
yang ditolak `sanitize_filename`, lalu jatuh ke literal `"download"`:

| URL | 0.23.6 |
| --- | --- |
| `https://example.com/files/` | `download` |
| `https://example.com/` | `download` |
| `https://example.com/api/v1/files/12345/` | `download` |

Selain menghilangkan nama, hasilnya juga **tanpa ekstensi** — berkas yang
diunduh tidak dikenali pemutar maupun file manager meski isinya benar.

**Perbaikan.** Segmen path ditelusuri mundur: URL berakhiran `/` tetap punya
calon nama di segmen sebelumnya (`…/releases/v1.2.0/` → `v1.2.0`). Calon dari
induk hanya dipakai kalau masuk akal — bukan kata generik, bukan deretan angka
(`…/files/12345/` hanya ID), dan bukan nama satu-dua huruf (`/p/`, `/v/` hampir
selalu shard CDN). Kalau tetap tidak ada nama, ekstensi dipinjam dari
`Content-Type` (N-04), jadi hasil terburuknya `download.pdf`, bukan `download`.

### N-02 — Query nama berkas hanya `filename`/`file_name` (Tinggi)

Banyak situs menyebut nama berkas di query dengan kunci lain, dan semuanya
diabaikan:

| URL | 0.23.6 | seharusnya |
| --- | --- | --- |
| `…/download?file=video.mp4` | `download` | `video.mp4` |
| `…/download.php?file=video.mp4` | `download.php` | `video.mp4` |
| `…/get?id=42&name=Laporan.pdf` | `get` | `Laporan.pdf` |
| `…/files/?name=video.mkv` | `download` | `video.mkv` |

**Perbaikan.** Kunci query dibagi dua tingkat:

- **Eksplisit** — `filename`, `file_name`, `file-name`: dipakai apa adanya
  (sesudah sanitasi) dan tetap menang atas path, sama seperti sebelumnya.
- **Longgar** — `file`, `name`, `download`, `unduh`: hanya menang kalau path
  tidak menyebut nama berkas yang masuk akal, **dan** nilainya memuat huruf.
  Syarat huruf itu yang mencegah `?download=1` menjadi berkas bernama `1`.

Konsekuensi yang disengaja: `…/report.pdf?name=foo` tetap `report.pdf`
(sebelumnya `foo`), karena path yang menyebut nama berkas lebih dipercaya
daripada query yang tidak menyatakan dirinya sebagai nama.

### N-03 — Nama endpoint diterima sebagai nama berkas (Tinggi)

Path yang hanya menyebut **endpoint** dipakai apa adanya, sehingga unduhan
tersimpan sebagai `download.php`, `getfile.aspx`, `get`, atau (untuk stream)
`index.mp4`:

| URL | 0.23.6 | 0.23.7 |
| --- | --- | --- |
| `…/download.php` | `download.php` | `download` + ekstensi `Content-Type` |
| `…/getfile.aspx?fileID=9` | `getfile.aspx` | `getfile` |
| `…/film/index.m3u8` (HLS) | `index.ts` | `film.ts` |

**Perbaikan.** Daftar `GENERIC_STEMS` (download, get, file(s), index, master,
playlist, stream, hls, …) dipakai **hanya untuk memutuskan nama**, tidak pernah
untuk menolak unduhan. Nama generik yang berakhiran ekstensi skrip
(`.php`, `.asp`, `.aspx`, `.jsp`, `.cgi`, …) kehilangan ekstensi itu: `.php`
menyebut teknologi servernya, bukan isi berkasnya. `.html`/`.htm` sengaja
**tidak** dibuang supaya berkas HTML yang benar-benar diunduh tidak kehilangan
nama. Nama seperti `download.mp4` tidak dianggap generik — ekstensinya menyebut
isi berkas.

### N-04 — Ekstensi tidak dipinjam dari `Content-Type` (Sedang)

Nama dari URL sering tidak menyebut jenis berkas (`…/v/8f72ab9c`,
`…/unduh/laporan`). Sebelumnya hasilnya tanpa ekstensi sama sekali, meski server
menyebutkannya di `Content-Type`.

**Perbaikan.** `extension_for_content_type` memetakan jenis yang **tidak
ambigu** ke ekstensi (`.pdf`, `.zip`, `.7z`, `.iso`, `.epub`, `.apk`, `.deb`,
`.rpm`, `.docx`, `.jpg`, `.png`, `.mp3`, `.flac`, `.mp4`, `.mkv`, `.webm`,
`.ts`, …). `text/html`, `application/json`, dan `application/octet-stream`
sengaja tidak dipetakan: ketiganya lebih sering berarti "ini bukan berkas yang
Anda kira" (halaman login, respons API, lampiran tanpa tipe). Ekstensi hanya
ditambahkan kalau nama belum punya ekstensi, dan nama dari
`Content-Disposition` tidak disentuh — server tetap otoritatif atas namanya
sendiri. Karena sebagian server baru mengirim `Content-Type` di jawaban GET,
probe kedua boleh meningkatkan nama cadangan hasil HEAD (nama dari server atau
query tidak pernah ditimpa di titik itu).

### N-05 — `filename` ber-URL-encoding disimpan mentah (Sedang)

Parameter lama `filename="Laporan%20Akhir.pdf"` disimpan apa adanya, sehingga
berkas bernama `Laporan%20Akhir.pdf`. `filename*` (RFC 5987) memang sudah
didekode, tetapi tidak semua server memakainya.

**Perbaikan.** Nilai `filename` yang mengandung `%` dicoba didekode; kalau
hasilnya bukan UTF-8 sah atau memuat karakter kontrol, nilai aslinya dipakai.
`100%.zip` dan `laporan 50%.pdf` tetap utuh karena bukan percent-encoding yang
sah.

### N-06 — Hasil stream HLS dinamai dari manifest (Sedang)

`stream_file_info` memakai nama manifest sebagai turunan nama hasil. Manifest
hampir selalu bernama `index.m3u8`, `master.m3u8`, atau `playlist.m3u8`, jadi
hasilnya `index.mp4` — nama yang tidak membantu siapa pun, terutama karena
beberapa unduhan stream bisa berakhir dengan nama yang sama.

**Perbaikan.** Kalau stem manifest generik (atau kosong), nama direktori induk
dipakai (`…/film/index.m3u8` → `film.ts`), dengan syarat induknya bukan kata
generik, bukan deretan angka, dan bukan nama satu-dua huruf. Kalau tidak ada
induk yang berarti, nama manifest tetap dipakai (`index.ts`), karena
`download.ts` tidak lebih jelas. Hint judul halaman tetap menang atas keduanya.

---

## 4. Sebelum vs sesudah (hasil port Python atas korpus yang sama)

`ctl` = `Content-Type` yang dikirim server. Kolom "sesudah" sudah termasuk
ekstensi dari `Content-Type`.

| URL | ctl | 0.23.6 | 0.23.7 |
| --- | --- | --- | --- |
| `…/files/` | `application/pdf` | `download` | `download.pdf` |
| `…/` | `application/pdf` | `download` | `download.pdf` |
| `…/` | — | `download` | `download` |
| `…/download?file=video.mp4` | octet-stream | `download` | `video.mp4` |
| `…/download.php?file=video.mp4` | octet-stream | `download.php` | `video.mp4` |
| `…/download.php` | `application/zip` | `download.php` | `download.zip` |
| `…/get?id=42&name=Laporan.pdf` | octet-stream | `get` | `Laporan.pdf` |
| `…/unduh/laporan` | `application/pdf` | `laporan` | `laporan.pdf` |
| `…/api/v1/files/12345/` | `application/pdf` | `download` | `download.pdf` |
| `…/v/8f72ab9c` | `video/mp4` | `8f72ab9c` | `8f72ab9c.mp4` |
| `…/v/8f72ab9c?filename=video%20final.mp4` | `video/mp4` | `video final.mp4` | `video final.mp4` |
| `…/report.pdf?name=foo` | `application/pdf` | `report.pdf` | `report.pdf` |
| `…/video.mp4?filename=other.mp4` | `video/mp4` | `other.mp4` | `other.mp4` |
| `…/releases/v1.2.0/` | — | `download` | `v1.2.0` |
| `…/d/xyz.mkv?token=abc` | matroska | `xyz.mkv` | `xyz.mkv` |
| `…/files/?name=video.mkv` | matroska | `download` | `video.mkv` |
| `…/..%2F..%2Fetc%2Fpasswd` | — | `passwd` | `passwd` |
| `…/unduhan/download` | `application/pdf` | `download` | `download.pdf` |
| `…/a.zip?download=1` | `application/zip` | `a.zip` | `a.zip` |
| `…/a.zip?filename=` | `application/zip` | `a.zip` | `a.zip` |
| `…/file.bin` | octet-stream | `file.bin` | `file.bin` |
| `…/unduh/pdf` | `application/pdf` | `pdf` | `pdf` |
| `…/v/7f3a9c2e11` | `video/mp4` | `7f3a9c2e11` | `7f3a9c2e11.mp4` |
| `…/getfile.aspx?fileID=9` | octet-stream | `getfile.aspx` | `getfile` |

Hasil stream (container mengikuti playlist):

| Manifest | 0.23.6 | 0.23.7 |
| --- | --- | --- |
| `…/film/index.m3u8` | `index.ts` | `film.ts` |
| `…/film/master.m3u8` | `master.mp4` | `film.mp4` |
| `…/serial/season-2/playlist.m3u8` | `playlist.ts` | `season-2.ts` |
| `…/film/1080p/index.m3u8` | `index.mp4` | `1080p.mp4` |
| `…/hls/index.m3u8` | `index.mp4` | `index.mp4` |
| `…/stream.m3u8` | `stream.ts` | `stream.ts` |
| `…/film/film.m3u8` | `film.ts` | `film.ts` |

`Content-Disposition`:

| Header | 0.23.6 | 0.23.7 |
| --- | --- | --- |
| `filename="Laporan%20Akhir.pdf"` | `Laporan%20Akhir.pdf` | `Laporan Akhir.pdf` |
| `filename="laporan 50%.pdf"` | `laporan 50%.pdf` | `laporan 50%.pdf` |
| `filename=""` | (ditolak) | (ditolak) |
| `filename*=UTF-8''My%20File%20%E2%9C%93.zip` | `My File ✓.zip` | `My File ✓.zip` |

---

## 5. Yang sengaja tidak diubah

| Hal | Alasan |
| --- | --- |
| `filename="=?UTF-8?B?…?="` (RFC 2047) tidak didekode | Butuh dekoder base64/quoted-printable sendiri; server yang memakainya jarang dan namanya masih bisa diubah user sesudah unduh. Dicatat sebagai batas, bukan bug yang tersembunyi |
| Hanya `Content-Disposition` pertama yang dibaca | Header ganda hampir selalu identik; membacanya semua menambah jalur yang tidak bisa diuji terhadap server nyata |
| Nama dari `Content-Disposition` tidak ditambahi ekstensi `Content-Type` | Server yang menyebut nama sendiri dianggap tahu isinya; menambahkan `.pdf` ke `filename="laporan"` bisa salah kalau server memang ingin tanpa ekstensi |
| `?id=`, `?token=`, `?fileID=` tidak pernah dipakai sebagai nama | Itu identifier, bukan nama. Memakainya akan mengembalikan bug yang sedang diperbaiki dalam bentuk lain |
| `truncate_filename` mengizinkan ekstensi sampai 21 byte, `extension_of` 11 | Tidak berbahaya: batas pertama soal panjang nama, yang kedua soal "apakah ini ekstensi yang masuk akal". Menyamakannya bukan perbaikan bug |
| Sanitasi anti-traversal, batas 200 byte, akhiran ` (1)` | Tidak diubah. Semua sumber nama baru tetap lewat `sanitize_filename`, jadi tidak ada jalan baru keluar dari `download_dir` |

---

## 6. Verifikasi

- **Tes unit baru** di `src/filename.rs` (`mod tests`): tabel URL → nama,
  prioritas query eksplisit vs longgar vs path, pembuangan ekstensi skrip,
  peminjaman ekstensi dari `Content-Type`, dekode `filename` ber-encoding,
  pemakaian direktori induk untuk stream, dan penjagaan agar nama seperti
  `download.mp4`/`index.zip` tidak ikut dianggap generik.
- **Tes lama yang harus tetap lulus**: `prefers_explicit_filename_query_over_random_path`,
  `decodes_filename_from_url_path`, `prefers_rfc5987_filename`,
  `handles_quoted_filename_and_strips_directories`,
  `filename_hint_borrows_the_extension_from_the_url_name`.
- **Belum dijalankan di sandbox ini** (tanpa `cargo`): `cargo test`,
  `cargo clippy -D warnings`, `cargo fmt --check`. Verifikasinya adalah run CI
  pertama sesudah perubahan ini masuk.

---

## 7. Kalau mau menambahkan sumber nama baru

Urutan di `extract_filename` sengaja eksplisit, bukan rantai `or_else` yang
panjang. Untuk sumber baru:

1. Tambahkan ke `EXPLICIT_QUERY_KEYS` kalau nilainya **menyatakan diri** sebagai
   nama berkas, atau `LOOSE_QUERY_KEYS` kalau hanya kadang-kadang.
2. Kalau sumbernya bukan query, tambahkan sebagai fungsi kecil yang
   mengembalikan `Option<String>` yang sudah lewat `sanitize_filename`.
3. Tambahkan satu baris ke tabel tes `names_come_from_the_most_informative_source`
   — bukan tes terpisah — supaya seluruh urutan prioritas terbaca di satu tempat.
