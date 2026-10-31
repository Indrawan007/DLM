# DLM

Download manager berbasis terminal (TUI) untuk Linux, ditulis dalam Rust.

- Multi-connection per file (HTTP `Range`), otomatis turun ke single-stream kalau server tidak mendukung. Dukungan Range dikenali dari header `Accept-Ranges` **atau** dari balasan `206`, jadi CDN yang tidak mengirim header itu tetap dapat multi-koneksi.
- Resume setelah pause/restart (part file `.part.N`). Unduhan yang sedang aktif saat aplikasi tertutup dilanjutkan otomatis; yang sengaja di-pause tetap paused.
- Retry otomatis dengan backoff untuk kegagalan sementara (koneksi putus di tengah jalan, `429`/`5xx`) — melanjutkan dari part file, bukan dari nol.
- Nama file yang tabrakan otomatis diberi akhiran ` (1)`, ` (2)`, dst. agar tidak saling menimpa.
- Antrian unduhan dengan batas konkurensi + pembatas bandwidth **global** (token bucket dibagi semua unduhan aktif, jadi `bandwidth_limit_mbps` benar-benar total, bukan per-file).
- Persisten di SQLite — riwayat unduhan (termasuk alasan kegagalan) tetap ada setelah aplikasi ditutup.
- Integrasi browser (Chrome/Chromium/Brave/Edge/Firefox) lewat native messaging, lengkap dengan `Referer` halaman asal link. Mode **ambil alih**: sekali klik pada unduhan di browser, berkasnya langsung dikelola DLM (dengan fallback aman ke browser kalau DLM tidak berjalan).
- Monitor clipboard (Wayland, `wl-paste --watch`).
- Notifikasi desktop, statistik, tema yang bisa dikonfigurasi, dan log diagnostik in-app (`l`).

## Instalasi

Tiga jalur, pilih salah satu. Semuanya menghasilkan binary yang sama; bedanya
hanya di mana berkasnya ditaruh dan siapa yang mengurus dependensi.

### 1. Skrip pemasang (disarankan)

```sh
git clone https://github.com/Indrawan007/DLM.git
cd DLM
./install.sh              # build + pasang ke ~/.local/bin (tanpa sudo)
./install.sh --system     # atau ke /usr/local/bin (memakai sudo)
```

Skripnya memeriksa dependensi build (`cargo` + sebuah C compiler, karena
`rusqlite` memakai fitur `bundled`), **melaporkan** dependensi runtime yang
hilang beserta efeknya alih-alih gagal diam-diam, memasang binary +
`dlm-launcher` + entri `.desktop` + ikon hicolor, menjalankan integrasi
browser, lalu memverifikasi hasilnya lewat `dlm --version`.

Kalau ada `dlm` lain yang lebih dulu ketemu di `PATH`, Anda akan diberi tahu —
itu penyebab umum "kok versinya tidak naik-naik" sesudah build ulang.

Opsi lain: `--prefix DIR`, `--no-browser`, `--no-launcher`, `--uninstall`
(menghapus berkas pasangannya saja, **bukan** data di `~/.config/dlm`), dan
`--help`.

### 2. Paket Arch (makepkg)

```sh
cd packaging
makepkg -si                                     # branch default PKGBUILD
DLM_BRANCH=arena/63207614-dlm makepkg -si       # branch lain, untuk mencoba
```

Nama paketnya `dlm-git`: `pkgver()` menurunkan versi dari `Cargo.toml` + git,
jadi tidak pernah basi. Binary ke `/usr/bin/dlm`, launcher ke
`/usr/bin/dlm-launcher`, ikon + `.desktop` ke `/usr/share`, dan berkas
integrasi browser ke `/usr/share/dlm/browser/`.

Sesudah memasang — dan **sesudah setiap upgrade** — pacman mencetak satu
langkah yang tidak bisa dilakukannya sendiri karena menulis ke `$HOME` Anda:

```sh
/usr/share/dlm/browser/install.sh
```

Dependensi runtime (`python`, `wl-clipboard`, `hyprland`, `kitty`, daemon
notifikasi) masuk `optdepends`, jadi `makepkg -si` tidak memaksa Anda memasang
semuanya.

### 3. Manual

```sh
cargo build --release --locked
sudo install -Dm755 target/release/dlm /usr/local/bin/dlm
sudo install -Dm755 hyprland/dlm.sh /usr/local/bin/dlm-launcher
sudo install -Dm644 packaging/dlm.desktop /usr/local/share/applications/dlm.desktop
bash browser/install.sh
```

`--locked` memakai `Cargo.lock` yang persis diuji CI. Jalur
`cargo install --path . --locked --force` (binary ke `~/.cargo/bin/dlm`) juga
sah; pastikan saja `~/.cargo/bin` ada di `PATH`.

### Build tanpa memasang (untuk pengembangan)

```sh
cargo build --release
./target/release/dlm
./target/release/dlm --version   # cetak versi, tanpa membuka TUI
cargo test -- --test-threads=1   # beberapa test memakai socket/env sementara
```

### Upgrade dari versi lama

Tiga hal yang perlu diperhatikan:

1. **Jalankan ulang `browser/install.sh` setiap upgrade.** Native host
   (`~/.config/dlm/dlm-host.py`) adalah *salinan* berkas dari repo, dan lokasi
   socket pernah berpindah dari `/tmp/dlm.sock` ke `$XDG_RUNTIME_DIR/dlm.sock`
   (+ file penemuan `~/.config/dlm/socket.path`). Host lama yang tertinggal
   tidak akan bisa menghubungi DLM yang baru: gejalanya ekstensi tampak "tidak
   merespons" padahal aplikasinya jalan. Reload juga ekstensinya di browser
   (`chrome://extensions` → ↻) karena manifest-nya ikut berubah.
2. **Config dan riwayat tidak perlu dihapus.** `~/.config/dlm/config.toml`
   diisi default untuk kunci yang belum ada lalu disimpan balik, dan skema
   `dlm.db` yang lama di-upgrade otomatis lewat `ALTER TABLE`, jadi riwayat
   unduhan tetap ada sesudah upgrade.
3. **Setujui permission baru (sejak 0.10.0).** Ekstensi kini meminta `downloads`
   dan `storage` untuk fitur *ambil alih unduhan browser*. Chrome akan
   menonaktifkan ekstensi sampai Anda menyetujuinya di
   `chrome://extensions` (Firefox: `about:addons` → *Permissions*). Kalau tidak
   ingin perilaku itu, cukup matikan sakelar **Ambil alih unduhan browser** di
   popup setelah menyetujui — tanpa itu ekstensi tidak pernah menahan atau
   membatalkan unduhan, hanya meneruskan URL lewat klik kanan.

Sebelum upgrade, keluar dulu dari DLM yang sedang berjalan (`q`) supaya tidak
ada dua instance yang memperebutkan clipboard.

## Tombol

| Tombol | Fungsi |
| --- | --- |
| `a` | Tambah URL |
| `↑` `↓` / `k` `j` | Pindah pilihan (daftar ikut scroll) |
| `p` | Pause / lanjutkan |
| `r` | Ulangi unduhan yang gagal |
| `d` | Hapus item terpilih |
| `c` | Bersihkan item selesai dari daftar (file di disk tetap ada) |
| `s` | Statistik |
| `l` | Log diagnostik (pengganti pesan yang dulu dicetak ke stderr) |
| `i` | Info konfigurasi |
| `q` / `Esc` / `Ctrl+C` | Keluar |

Di dalam dialog **Add URL**: `←` `→` `Home` `End` memindahkan kursor, `Delete`
menghapus char di kanan kursor, `Ctrl+U` mengosongkan input, dan paste dari
clipboard didukung (bracketed paste — URL panjang masuk sebagai satu event,
bukan rentetan ketikan). Kalau URL-nya ditolak (skema bukan `http(s)://` atau
terlalu panjang), dialog **tetap terbuka** dengan alasannya di baris bantuan,
jadi teks yang sudah diketik tidak hilang.

## Konfigurasi

`~/.config/dlm/config.toml` (dibuat otomatis saat pertama kali jalan):

```toml
download_dir = "~/Downloads/dlm"
max_concurrent = 2       # minimal 1; nilai 0 otomatis diperbaiki
num_chunks = 4           # dibatasi 1..=32
bandwidth_limit_mbps = 0 # 0 = tanpa batas; berlaku untuk TOTAL semua unduhan
notifications = true
clipboard_monitor = true # pantau clipboard
clipboard_auto_add = false # true = URL hasil copy langsung masuk antrian
socket_server = true     # socket untuk ekstensi browser
user_agent = "dlm/<versi>" # default-nya mengikuti versi aplikasi

[theme]
header = "Cyan"          # nama warna, "#RRGGBB", atau "Rgb(255,87,51)"
success = "Green"
error = "Red"
# ... lihat config.toml yang dibuat otomatis untuk kunci lengkapnya

[hyprland]
enabled = false          # true = terapkan window rule saat DLM dimulai
workspace = "special:dlm"
float_window = true
window_size = "900 550"
```

Nilai yang tidak masuk akal (mis. `max_concurrent = 0`, atau `workspace`
kosong) dikoreksi otomatis saat load lalu koreksinya disimpan kembali, supaya
antrian tidak pernah macet dan file config tidak terus salah tiap restart.

Dua hal lain yang sengaja dibuat memaafkan:

- **Salah ketik nama kunci** (mis. `max_concurent`) diabaikan oleh TOML, dan
  dulu gejalanya membingungkan: nilainya diubah, tapi yang berlaku tetap
  default. Sekarang setiap kunci yang tidak dikenal dicatat di log `[l]`
  (`⚠ config.toml: kunci tidak dikenal diabaikan: max_concurent`).
- **Config yang sintaksnya rusak** tidak lagi membuat aplikasi tidak bisa
  dijalankan. Isinya disalin ke `config.toml.invalid` (tidak ada pengaturan
  yang hilang), pesannya dicetak ke terminal *dan* log `[l]`, lalu default
  dipakai sehingga start berikutnya normal. Dulu `dlm` langsung keluar — dan
  kalau dijalankan lewat keybind, jendelanya menutup sebelum Anda sempat
  membaca apa pun.

Riwayat unduhan disimpan di `~/.config/dlm/dlm.db`. Skema lama di-upgrade
otomatis saat start (kolom baru ditambahkan lewat `ALTER TABLE`), jadi riwayat
tidak hilang setelah upgrade.

## Integrasi browser

```sh
./browser/install.sh
```

Skrip itu memasang native messaging host (`~/.config/dlm/dlm-host.py`) dan
manifest untuk Firefox, Chrome, Chromium, serta fork Chromium yang terdeteksi.
Setelah itu load ekstensinya:

- **Chrome/Chromium/Brave/Edge**: `chrome://extensions` → Developer mode → *Load unpacked* → pilih `browser/extension`.
- **Firefox**: `about:debugging` → *Load Temporary Add-on* → pilih `browser/extension/manifest.firefox.json`.

Ada dua cara pakai, keduanya berakhir di antrian yang sama:

- **Sekali klik (default)** — jalankan DLM, lalu klik unduhan apa pun di browser
  seperti biasa. Unduhan itu **diambil alih** DLM secara otomatis; browser tidak
  lagi menyimpan berkasnya sendiri. Lihat *Ambil alih unduhan browser* di bawah.
- **Klik kanan** — klik kanan sebuah link → **Download with DLM**. Berguna untuk
  tautan yang tidak langsung memicu unduhan (mis. untuk disimpan nanti).

Klik ikon ekstensi untuk membuka popup: ada sakelar *Ambil alih unduhan browser*
dan indikator apakah DLM sedang berjalan.

Alurnya: ekstensi → native messaging (stdio) → `dlm-host.py` → Unix socket →
TUI DLM. Lokasi socket-nya `$XDG_RUNTIME_DIR/dlm.sock` (mis.
`/run/user/1000/dlm.sock`), fallback ke `~/.cache/dlm.sock`; path yang
sebenarnya dipakai selalu dicatat di `~/.config/dlm/socket.path` dan dibaca
oleh native host, jadi perbedaan environment XDG antara browser dan terminal
tidak masalah. Override manual: `DLM_SOCKET_PATH=/path/dlm.sock`.

Ekstensi juga mengirim halaman asal link (`pageUrl`), dan DLM meneruskannya
sebagai header `Referer` pada probe maupun setiap request chunk — ini yang
membuat link dari situs dengan hotlink protection tidak langsung kena `403`.

### Cookie (situs yang butuh login)

Banyak situs baru melayani berkasnya kalau request membawa sesi login user.
Untuk itu ekstensi mengambil cookie lewat `chrome.cookies.getAll({url})` —
termasuk cookie `HttpOnly` yang tidak bisa dibaca `document.cookie` — lalu
mengirimnya ke DLM, yang memasangnya sebagai header `Cookie` pada probe dan
pada setiap chunk.

**Cookie hanya dikirim ke origin tempat ia diambil** (`skema + host + port`).
Ini penting karena probe menyimpan URL *final* hasil redirect dan URL itulah
yang dipakai semua request chunk — tanpa pengikat ini, unduhan yang berbelok ke
CDN di host lain akan ikut menerima sesi login Anda. Pencocokannya sengaja lebih
ketat daripada aturan domain cookie di browser: satu unduhan berasal dari satu
halaman, jadi tidak ada alasan mengirim sesinya ke host lain. Kalau cookie
ditahan karena origin berubah, alasannya dicatat sekali di log `[l]` (unduhan
ber-login biasanya berakhir `403` di titik itu).

**Cookie hanya hidup di memori.** Tidak ada kolom cookie di SQLite dan tidak
ada field cookie di `DownloadTask`, jadi sesi login Anda tidak pernah tertulis
ke `downloads.db` (ada test `schema_never_stores_cookies` yang mengunci ini).
Nilainya juga tidak pernah dicetak: tipe `Cookie` punya `Debug` yang menyensor
isi, dan log `[l]` hanya menyebut jumlah byte-nya.

Konsekuensinya: setelah DLM ditutup, unduhan yang butuh login tidak bisa
dilanjutkan otomatis — part file-nya tetap ada, tapi request-nya tidak lagi
terautentikasi. Kirim ulang linknya dari browser; cookie baru ikut terkirim dan
unduhan melanjutkan dari part file yang sudah ada.

**Permission yang dibutuhkan**: `cookies`, `downloads`, `storage`, dan host
permission `<all_urls>` (Chrome MV3 memakai key `host_permissions`, Firefox MV2
menaruhnya di `permissions`).

- `cookies` + `<all_urls>` — mengambil sesi login untuk situs yang menolak
  request tanpa autentikasi (lihat bagian *Cookie* di atas).
- `downloads` — **fitur ambil alih**: memantau unduhan browser, menahannya, lalu
  membatalkannya hanya setelah DLM menerimanya. Tanpa permission ini ekstensi
  hanya bisa meneruskan URL, jadi satu-satunya jalan adalah klik kanan.
- `storage` — menyimpan sakelar popup.

Semuanya bisa dimatikan/dikurangi: matikan sakelar *Ambil alih* di popup untuk
berhenti memakai `downloads` sama sekali (ekstensi tidak akan pernah menahan
atau membatalkan unduhan, hanya meneruskan URL), atau hapus `"cookies"` dan
`"<all_urls>"` dari manifest agar pengambilan cookie gagal dengan anggun dan
unduhan tetap jalan seperti sebelumnya.

Browser menampilkan peringatan permission baru saat ekstensi diperbarui — itu
konsekuensi dari fitur ini, bukan sesuatu yang bisa dihindari. Catatan Chrome:
`downloads.pause()`/`resume()` baru ada sejak Chrome 96, karena itu manifest
memasang `minimum_chrome_version: 96`.

### Ambil alih unduhan browser (one-click)

Supaya terasa seperti IDM — klik sekali, sisanya DLM — ekstensi mendengarkan
`chrome.downloads.onCreated` (Chrome **dan** Firefox). Urutannya sengaja
dirancang agar tidak pernah menghilangkan berkas user:

1. Unduhan yang baru muncul **ditahan** dengan `downloads.pause(id)` — bukan
   dibatalkan.
2. URL, `Referer` (halaman asal), dan cookie dikirim ke DLM.
3. Baru setelah DLM menjawab `{"status":"ok"}` (±1,5 detik), unduhan browser
   dibatalkan dan entrinya dihapus dari daftar unduhan browser.
4. Kalau DLM tidak berjalan atau tidak menjawab, unduhan di-`resume` dan
   **browser yang menyelesaikannya** — tanpa peringatan, tanpa berkas hilang,
   tanpa byte yang terunduh ulang.

Yang sengaja dilewati (tetap diunduh browser seperti biasa):

- Bukan `http(s)` — mis. `blob:`, `data:`, `filesystem:`. Isinya dibuat di
  memori browser dan tidak punya URL yang bisa di-`GET` ulang.
- Manifest streaming (`.m3u8`/`.mpd`). DLM mengunduh satu berkas per URL; HLS
  dan DASH butuh parser segmen yang belum ada.
- Unduhan yang dibuat ekstensi lain (`byExtensionId`) — supaya tidak ada loop.
- Berkas yang selesai sebelum sempat ditahan (biasanya sangat kecil).

**Filter duplikat di sisi DLM.** Karena URL dikirim *sebelum* browser
membatalkan unduhannya, satu klik bisa tiba dua kali (event `onCreated` yang
terpicu ulang). `App::add_url_with_context` menolak URL yang sudah ada di
antrian dan masih berjalan — `Probing`, `Queued`, `Downloading`, `Paused`, atau
`Merging` — dan mencatat alasannya di log `[l]`. Status `Completed` dan `Error`
tidak menahan, jadi mengunduh ulang berkas yang sudah selesai atau mencoba lagi
URL yang tadi gagal tetap bisa.

Filter itu berlaku untuk sumber **otomatis** saja (browser dan clipboard
auto-add), karena keduanya bisa mengirim URL yang sama tanpa user bermaksud
begitu. URL yang Anda ketik/paste sendiri di dialog `[a]` selalu diterima —
cukup dicatat di log kalau ternyata sudah ada di antrian, karena menambah
salinan kedua dengan nama berkas berbeda adalah permintaan yang sah.

**Catatan keamanan.** Karena berkasnya kini diunduh DLM, pemeriksaan yang
biasanya dilakukan browser saat mengunduh — Safe Browsing di Chrome, *Download
Protection* di Firefox — **tidak ikut berlaku** untuk unduhan yang diambil alih.
DLM adalah klien HTTP biasa: ia tidak memindai berkas dan tidak mengenal daftar
situs berbahaya. Kalau Anda mengunduh berkas yang tidak dikenal, matikan dulu
sakelar ambil alih di popup, atau periksa berkasnya sendiri sebelum dijalankan.

**Batasan yang tidak bisa dihilangkan** (sama seperti IDM): unduhan yang
dihasilkan lewat `POST` atau yang dibuat JavaScript sebagai `blob:` tidak bisa
diambil alih, karena DLM hanya bisa melakukan `GET` atas sebuah URL.


Cookie yang cacat dibuang satu per satu, bukan membuat seluruh request ditolak:
bukan string, kosong, lebih dari 32 KB, atau mengandung karakter kontrol
(CR/LF akan memecah protokol socket yang satu-baris-per-request, jadi itu
ditolak sebagai pencegahan injeksi).

Kalau DLM sudah berjalan di sesi yang sama, instance kedua tidak akan merebut
socket-nya (socket yang masih hidup dideteksi dulu, instance kedua mengalah dan
mencatatnya di log `[l]`).

## Arch Linux + Hyprland

DLM tidak punya kode khusus distro: ia program Rust yang memanggil `hyprctl`,
`wl-paste`, dan daemon notifikasi sebagai proses eksternal. Di Arch + Hyprland
semuanya jalan apa adanya; yang perlu diperhatikan hanya daftar paketnya.

```sh
sudo pacman -S --needed rust base-devel python wl-clipboard hyprland kitty mako
```

**Untuk build**

| Paket | Kenapa dibutuhkan |
| --- | --- |
| `rust` | `cargo build --release` |
| `base-devel` | C compiler + `make`: `rusqlite` memakai fitur `bundled`, jadi SQLite ikut di-compile dari sumber saat build |

TLS memakai **rustls** (`reqwest` dimatikan fitur default-nya), jadi **tidak**
perlu `openssl` atau `pkg-config`. Tidak ada dependensi C di luar SQLite.

**Untuk runtime**

| Paket | Untuk apa | Wajib? |
| --- | --- | --- |
| `python` | `dlm-host.py` (native messaging host) | hanya untuk integrasi browser |
| `hyprland` | `hyprctl`: window rule + scratchpad | tidak — tanpa `hyprctl`, DLM jalan sebagai TUI biasa dan bagian `[hyprland]` dilewati |
| `kitty` | terminal yang dipanggil `hyprland/dlm.sh` | tidak — ganti lewat `DLM_TERMINAL` |
| `wl-clipboard` | `wl-paste --watch`, monitor clipboard Wayland | tidak — tanpa ini monitor clipboard nonaktif dan alasannya dicatat di log `[l]` |
| `mako` / `dunst` / `swaync` | daemon notifikasi | tidak — **Hyprland tidak membawa daemon notifikasi sendiri**; tanpa salah satunya notifikasi gagal dan penyebabnya dicatat di log `[l]` |

Setiap dependensi opsional yang hilang dicatat ke log diagnostik, bukan membuat
aplikasi mogok: yang berkurang hanya fiturnya.

### Memasang launcher di Hyprland

`./install.sh` dan `makepkg -si` sudah memasang launcher-nya, jadi tinggal
buat keybind-nya:

```sh
# hyprland.conf
bind = SUPER, D, exec, dlm-launcher
```

Kalau Anda memasang manual tanpa skrip, salin sendiri launcher-nya:

```sh
cp hyprland/dlm.sh ~/.config/dlm/ && chmod +x ~/.config/dlm/dlm.sh
# hyprland.conf
bind = SUPER, D, exec, ~/.config/dlm/dlm.sh
```

`dlm` harus ada di `PATH`, karena skrip memanggilnya lewat nama (bukan path ke
repo). DLM lalu terbuka sebagai scratchpad (`special:dlm`).

Terminal default `kitty`, bisa diganti lewat variabel `DLM_TERMINAL`:

```sh
DLM_TERMINAL=alacritty ~/.config/dlm/dlm.sh
```

Skripnya menjalankan `<terminal> --class dlm -e dlm`, jadi terminal pengganti
harus menerima `--class` — kitty, alacritty, dan wezterm bisa. `foot` memakai
`--app-id`, bukan `--class`; kalau itu terminal Anda, salin `dlm.sh` lalu ganti
argumennya agar window rule `class:^(dlm)$` tetap cocok.

Aturan window juga bisa diterapkan oleh aplikasinya sendiri: isi
`[hyprland] enabled = true` di `~/.config/dlm/config.toml` dan DLM mengirim
`hyprctl keyword windowrulev2 ...` saat start (satu perintah per opsi: float,
workspace, size, center). Kalau `hyprctl` menolak salah satunya, penolakannya
dicatat di log `[l]` dan DLM tetap jalan.

## Pengembangan

```sh
bash tests/preflight.sh          # SEMUA pemeriksaan di bawah sekaligus
bash tests/preflight.sh --tanpa-rust   # kalau belum ada toolchain Rust

cargo test -- --test-threads=1   # unit test Rust
python3 tests/dlm_host_test.py   # uji end-to-end native messaging host
node tests/extension_test.js     # perilaku takeover ekstensi (chrome tiruan)
```

`tests/preflight.sh` menjalankan pemeriksaan yang sama dengan CI (versi, `bash
-n`, native host, ekstensi, manifest, paket Arch, lalu `cargo fmt`/`clippy`/
`test`/build kalau `cargo` tersedia) dan exit non-zero kalau ada yang gagal.
Berguna kalau ingin memastikan sendiri sebelum commit, tanpa menunggu CI.

`--test-threads=1` dipakai karena beberapa test menyentuh proses global
(environment `DLM_SOCKET_PATH` dan buffer log diagnostik).

Seluruh `src/*.rs` sudah **rustfmt-clean**, dan `cargo fmt --check` adalah
gate yang **memblokir**: jalankan `cargo fmt --all` sebelum commit. Kalau
lingkungan Anda tidak punya toolchain Rust, workflow CI menyediakan job
manual `fmt-fix` (Repository → Actions → *CI* → *Run workflow*) yang
merapikan format lalu meng-commit hasilnya balik ke branch.

CI (`.github/workflows/ci.yml`) menjalankan `cargo fmt --check`,
`cargo test`, `cargo clippy -D warnings`, build release, pemeriksaan
integrasi browser (Python compile + E2E native host, `node --check`,
validasi JSON manifest, dan `bash -n` untuk skrip shell), serta
`tests/version_check.sh` untuk konsistensi versi.

Laporan lengkap tiap run diposting sebagai komentar commit dan diunggah
sebagai artifact `rust-check-report`; kalau fmt gagal, potongan diff-nya
ikut dilampirkan di laporan itu.

## Versi

Penomoran versi mengikuti [Semantic Versioning 2.0.0](https://semver.org/lang/id/):
`MAJOR.MINOR.PATCH`.

| Bagian | Dinaikkan kalau | Contoh |
| --- | --- | --- |
| `PATCH` | perbaikan bug yang kompatibel ke belakang | `0.7.0` → `0.7.1` |
| `MINOR` | ada fitur baru / perubahan perilaku yang kompatibel ke belakang | `0.7.0` → `0.8.0` |
| `MAJOR` | ada perubahan yang merusak: format config, skema DB tanpa migrasi, argumen CLI, atau protokol socket | `0.7.0` → `1.0.0` |

Selama `MAJOR` masih `0` (fase pengembangan awal), aturan yang sama dipakai
satu tingkat lebih longgar sesuai anjuran SemVer: fitur baru menaikkan `MINOR`,
perbaikan bug menaikkan `PATCH`. Menambah field opsional ke skema DB **tidak**
termasuk breaking selama migrasinya otomatis (`ALTER TABLE`), seperti yang
dilakukan `src/db.rs`.

**Setiap update atau perbaikan bug wajib menaikkan versi** dan mencatat isinya.
Checklist-nya:

1. Naikkan `version` di `Cargo.toml` — ini sumber kebenarannya.
2. Samakan `Cargo.lock` (jalankan `cargo update -p dlm --precise <versi>`, atau
   build sekali supaya Cargo yang menulisnya). CI memakai `--locked`, jadi kalau
   lupa, build langsung merah.
3. Samakan `version` di `browser/extension/manifest.json` dan
   `browser/extension/manifest.firefox.json`.
4. Tambah entri `## [<versi>] - <tanggal>` di `CHANGELOG.md` (format
   [Keep a Changelog](https://keepachangelog.com/id-ID/1.1.0/): `Added`,
   `Changed`, `Fixed`, `Security`).
5. Jalankan `bash tests/version_check.sh` — CI menjalankan skrip yang sama.
   Skrip itu juga menolak literal versi (`x.y.z`) di `install.sh` dan
   `packaging/`: `pkgver()` PKGBUILD menurunkannya dari `Cargo.toml`, jadi
   tidak boleh ada nomor versi kedua yang bisa basi.

Kode Rust tidak boleh menulis nomor versi secara hardcode. Header TUI, komentar
file config yang dibuat aplikasi, dan User-Agent default (`dlm/<versi>`) semuanya
memakai `crate::VERSION` (`env!("CARGO_PKG_VERSION")`), jadi langkah 1 sudah
otomatis mengubah ketiganya; `version_check.sh` menolak literal seperti
`"DLM v0.6"` atau `"dlm/0.6"` di `src/*.rs` supaya tidak muncul versi yang
berbeda-beda di dalam satu build.

## Lisensi

MIT — lihat [LICENSE](LICENSE).
