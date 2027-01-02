# DLM

Download manager berbasis terminal (TUI) untuk Linux, ditulis dalam Rust.

Platform yang didukung adalah **Linux** (binary memakai Unix socket, `flock`,
dan — secara opsional — Wayland/Hyprland). Toolchain Rust minimum adalah
**1.89** (field `rust-version` di `Cargo.toml`; job CI `msrv` membuktikan
toolchain itu masih bisa mengompilasi seluruh target).

- Multi-connection per file (HTTP `Range`) dengan **segmentasi dinamis (work stealing)** dan **penulisan offset langsung (`pwrite`)** ke satu berkas sementara `<nama>.dlm-part` tanpa fase salin/merge 2×; otomatis turun ke single-stream kalau server tidak mendukung. Dukungan Range dikenali dari header `Accept-Ranges` **atau** dari balasan `206`, jadi CDN yang tidak mengirim header itu tetap dapat multi-koneksi.
- Resume setelah pause/restart lewat sidecar `<nama>.dlm-chunks` (`dlm-pwrite-v1`), termasuk migrasi otomatis satu kali dari berkas `.part.N` lama (v0.21.0 ke bawah). Unduhan yang sedang aktif saat aplikasi tertutup dilanjutkan otomatis; yang sengaja di-pause tetap paused. Kalau berkas di server sudah berganti (`ETag`/`Last-Modified` atau ukurannya berbeda), byte lama dibuang alih-alih disambung.
- Retry otomatis dengan backoff untuk kegagalan sementara (koneksi putus di tengah jalan, `429`/`5xx`) — melanjutkan dari offset terakhir yang aman ditulis, bukan dari nol.
- Nama file yang tabrakan otomatis diberi akhiran ` (1)`, ` (2)`, dst. agar tidak saling menimpa.
- Antrian unduhan dengan batas konkurensi + pembatas bandwidth **global** (token bucket dibagi semua unduhan aktif, jadi `bandwidth_limit_mbps` benar-benar total, bukan per-file).
- Persisten di SQLite — riwayat unduhan (termasuk alasan kegagalan) tetap ada setelah aplikasi ditutup.
- Integrasi browser (Chrome/Chromium/Brave/Edge/Firefox) lewat native messaging: **pengambilalihan unduhan satu klik** (seperti IDM, dengan fallback aman ke browser kalau DLM mati), menu klik kanan, deteksi video & stream HLS (termasuk `AES-128` + pemilih kualitas), lengkap dengan `Referer` dan cookie sesi in-memory.
- Monitor clipboard (Wayland, `wl-paste --watch`).
- Notifikasi desktop, statistik, tema yang bisa dikonfigurasi, dan log diagnostik in-app (`l`).

## Jenis file yang dapat diunduh

DLM **tidak menyaring berdasarkan ekstensi**. Yang menentukan bisa-tidaknya
sebuah unduhan adalah cara server menyajikannya: alamat `http(s)://` yang
membalas `2xx` dengan isi berkas akan diunduh, apa pun namanya. Jadi daftar di
bawah bukan daftar putih — isinya menjelaskan jalur unduhan mana yang dikenali
DLM, apa hasilnya, dan apa yang memang sengaja ditolak.

### Berkas biasa (satu URL, satu berkas)

| Kategori | Contoh ekstensi | Catatan |
| --- | --- | --- |
| Arsip & paket | `.zip` `.7z` `.rar` `.tar` `.gz` `.tar.gz` `.bz2` `.xz` `.zst` | multi-koneksi `Range`; otomatis turun ke single-stream kalau server tidak mendukung |
| Paket aplikasi | `.deb` `.rpm` `.pkg.tar.zst` `.AppImage` `.flatpakref` `.exe` `.msi` `.apk` | `.exe`/`.msi`/`.apk` hanyalah berkas; DLM tidak menjalankannya |
| Disk image & VM | `.iso` `.img` `.qcow2` `.vmdk` `.ova` | jenis unduhan yang paling diuntungkan multi-koneksi |
| Dokumen | `.pdf` `.epub` `.mobi` `.docx` `.xlsx` `.pptx` `.odt` `.csv` `.txt` | |
| Gambar | `.jpg` `.jpeg` `.png` `.webp` `.avif` `.gif` `.svg` `.tiff` | |
| Audio | `.mp3` `.flac` `.wav` `.ogg` `.opus` `.m4a` `.aac` | |
| Video berupa berkas langsung | `.mp4` `.mkv` `.webm` `.avi` `.mov` `.m4v` `.ts` | kalau URL-nya video progresif, ini jalur biasa — bukan jalur [stream HLS](#stream-hlsdash-panel) |
| Tanpa ekstensi / ekstensi asing | `…/download?id=42`, `…/file.bin`, `…/blob.dat` | ekstensi bukan syarat; nama ditebak dari `Content-Disposition` lalu dari URL |

Contoh-contoh di atas tidak lengkap dan tidak pernah diperiksa: berkas `.xyz`
atau URL tanpa ekstensi tetap masuk antrian selama server membalas dengan isi
berkas. Yang berlaku untuk semua baris di tabel itu:

- **Nama berkas** diambil dari `Content-Disposition` kalau ada (server yang tahu
  isinya), lalu `?filename=`/`?file_name=` di URL, lalu segmen terakhir path,
  lalu `?file=`/`?name=`/`?download=`/`?unduh=` (hanya kalau path tidak menyebut
  nama berkas), lalu judul halaman kalau dikirim lewat ekstensi browser.
  Endpoint generik (`download.php`, `index.php`, `…/files/12345/`) tidak dipakai
  sebagai nama, dan ekstensi yang tidak disebut siapa pun dipinjam dari
  `Content-Type` — jadi unduhan dari `…/v/8f72ab9c` tersimpan sebagai
  `8f72ab9c.mp4`, bukan `download`. Nama yang tabrakan diberi akhiran
  ` (1)`, ` (2)`, dst. Aturan lengkapnya ada di
  [`docs/audit-penamaan-file.md`](docs/audit-penamaan-file.md).
- **Server tanpa `Range`** tetap bisa diunduh, hanya dengan satu koneksi. Pause
  dan retry juga tetap jalan, tetapi karena server itu tidak melayani `Range`,
  byte yang sudah masuk dibuang dan unduhan dimulai ulang dari nol.
- **Tidak ada batas ukuran** dari sisi DLM; yang dibatasi hanya panjang URL
  (8192 karakter) dan skemanya (`http`/`https`).
- **Situs yang butuh login** hanya bisa lewat ekstensi browser: cookie sesi dan
  `Referer` halaman ikut dikirim di memori. TUI sendiri tidak punya login.

### Stream HLS (`.m3u8` / `.m3u`)

Manifest HLS diunduh DLM sendiri, segmen demi segmen, tanpa `ffmpeg` — detail
mekanismenya di [Unduh stream HLS](#unduh-stream-hls-tanpa-ffmpeg).

| Bentuk manifest | Hasil | Catatan |
| --- | --- | --- |
| Media playlist VOD (`#EXT-X-ENDLIST`) | `.ts` (MPEG-TS) atau `.mp4` (fMP4, kalau ada `#EXT-X-MAP`) | ekstensi `.m3u8` diganti mengikuti container hasilnya |
| Master playlist (banyak kualitas) | `.ts`/`.mp4` kualitas terbaik, atau di bawah batas bitrate dari panel | tangga kualitasnya dicatat di log `[l]` |
| `#EXT-X-KEY:METHOD=AES-128` | `.ts`/`.mp4` yang sudah didekripsi | kunci diambil sekali per URI, IV mengikuti RFC 8216 |
| `#EXT-X-BYTERANGE` | `.ts`/`.mp4` | segmen diambil lewat `Range`; server yang mengabaikan `Range` ditolak |
| Tanpa `#EXT-X-ENDLIST` (live) | snapshot segmen yang terdaftar saat itu | tidak mengekor siaran tanpa ujung |
| Audio saja dalam satu playlist (mis. podcast `.m3u8`) | `.ts`/`.mp4` berisi audio | asal audionya ada di playlist itu, bukan di `#EXT-X-MEDIA` terpisah |

### Yang tidak bisa diunduh, dan kenapa

| Jenis | Sebabnya | Perilaku DLM |
| --- | --- | --- |
| **DASH** (`.mpd`) | video dan audio berada di `Representation` terpisah dan wajib di-mux; jalur native belum punya muxer | ditolak saat probe dengan alasan itu; panel browser hanya menyediakan *Salin URL* |
| **Video ber-DRM** (Widevine, PlayReady, FairPlay) | kunci dekripsi tidak pernah diekspos ke halaman — tidak ada cara teknis, bukan keterbatasan DLM | panel menandai `ContentProtection`; tidak ada jalur unduh |
| **HLS `SAMPLE-AES` / `SAMPLE-AES-CTR`** (metode selain `AES-128`) | yang terenkripsi hanya sebagian NAL unit; mendekripsi segmen penuh justru merusak video | tombol kirim disembunyikan, dan DLM menolak kalau URL-nya tetap dikirim |
| **HLS dengan audio terpisah** (`#EXT-X-MEDIA:TYPE=AUDIO`) | menggabung segmen video saja menghasilkan berkas bisu | ditolak saat probe; alasannya tersimpan di riwayat |
| **Playlist tanpa segmen** / manifest yang isinya bukan media | tidak ada yang bisa diunduh | ditolak terang-terangan, bukan disimpan sebagai berkas teks |
| **Potongan DASH** (`.m4s`, atau URL tanpa ekstensi yang dikirim `video/mp4`) | itu satu fragmen beberapa detik, bukan berkas utuh | panel menyembunyikan tombol kirim kalau lebih dari 4 berkas media terlihat di satu tab |
| **`blob:` / `data:` / `filesystem:`** | isinya dibuat di dalam proses browser, tidak pernah dilayani lewat HTTP | dilewati ekstensi; di TUI skemanya ditolak |
| **`ftp://` / `sftp://` / `file://` / `magnet:` / torrent** | bukan HTTP | input hanya menerima `http(s)://`; URL lebih panjang dari 8192 karakter juga ditolak |
| **Situs dengan extractor sendiri** (YouTube dkk.) | butuh deciphering signature dan negosiasi format per situs — pekerjaan yt-dlp, bukan pengunduh HTTP generik | hanya URL yang bisa di-`GET` langsung yang dipakai; extractor per-situs adalah non-goal tertulis di [`docs/rencana-fitur-download-video.md`](docs/rencana-fitur-download-video.md) |
| **Unduhan `POST` / formulir / WebSocket** | DLM hanya mengirim `GET`/`HEAD` | URL-nya harus bisa diambil tanpa body permintaan |

Dua hal yang perlu diketahui soal keandalan, supaya tidak disalahartikan sebagai
jaminan:

- **Yang diperiksa adalah ukuran, bukan isi.** Selesai-tidaknya unduhan
  dibuktikan oleh jumlah byte yang cocok dengan klaim server (dan, untuk resume,
  validator `ETag`/`Last-Modified`). Tidak ada pemeriksaan checksum, jadi server
  yang mengirim byte salah dengan panjang benar tetap terlihat "selesai".
- **Jawaban `200` berisi halaman HTML tersimpan apa adanya.** Halaman login atau
  galat CDN yang dibungkus status `200` tidak bisa dibedakan dari berkas biasa
  sebelum isinya masuk. Status gagal yang jelas (`403`, `404`, dan seterusnya)
  dilaporkan sebagai error; hanya `408`, `425`, `429`, `500`, `502`, `503`, dan
  `504` yang di-retry otomatis.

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
makepkg -si                                     # default branch repo
DLM_BRANCH=<nama-branch> makepkg -si            # branch lain, untuk mencoba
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

#### Mengajukan ke AUR (yay / paru)

Paket ini **belum terdaftar di AUR**, jadi `yay -S dlm-git` dan
`paru -S dlm-git` belum akan menemukannya — jalur di atas (`makepkg -si` dari
clone) yang tersedia sekarang. Mengajukannya butuh akun AUR dan SSH key Anda,
jadi langkah itu tidak bisa diotomatiskan dari repo; yang bisa diotomatiskan
adalah merakit berkasnya:

```sh
bash packaging/make-aur.sh          # rakit packaging/aur/ siap push
```

Repo AUR hanya memuat tiga berkas — `PKGBUILD`, `dlm.install`, `.SRCINFO` —
dan **bukan** sumber kode (AUR mengambilnya dari GitHub saat build). Skrip itu
menyalin PKGBUILD + `.install`, membangkitkan `.SRCINFO` dengan
`makepkg --printsrcinfo` (fallback `mksrcinfo`), dan menulis ulang `pkgver=`
dari `Cargo.toml`: `pkgver()` baru berjalan saat build, sedangkan `.SRCINFO`
dibangkitkan dari nilai yang *dideklarasikan*, jadi tanpa penulisan ulang itu
halaman AUR menampilkan placeholder. `.SRCINFO` tidak pernah ditulis tangan —
kalau tool pembangkitnya tidak ada, skrip berhenti dan memberi tahu cara
memasangnya.

Hasilnya **tidak di-commit** (`packaging/aur/.gitignore`): repo AUR adalah git
repo terpisah, dan menyimpan salinan PKGBUILD di sini hanya menciptakan dua
berkas yang bisa saling berbeda tanpa ketahuan.

```sh
ssh aur@aur.archlinux.org                              # uji SSH key dulu
git clone ssh://aur@aur.archlinux.org/dlm-git.git /tmp/dlm-aur
cp packaging/aur/{PKGBUILD,dlm.install,.SRCINFO} /tmp/dlm-aur/
cd /tmp/dlm-aur && git add PKGBUILD dlm.install .SRCINFO
git commit -m "dlm-git: paket awal" && git push
```

Isi dulu baris `# Maintainer:` di `packaging/PKGBUILD` dengan nama dan email
Anda — skrip menolak berjalan kalau baris itu masih placeholder, dan AUR
mencatat maintainer sebagai orang yang dihubungi kalau paketnya bermasalah.
Pastikan juga nama `dlm-git` belum dipakai orang lain di
<https://aur.archlinux.org/packages/dlm-git>. Sesudah itu perbarui dengan
menjalankan skrip yang sama lalu commit + push; setiap kali PKGBUILD berubah,
`.SRCINFO` wajib dibangkitkan ulang.

Ada `--stage-only` untuk merakit tanpa `.SRCINFO` (dipakai CI dan mesin
non-Arch); bundle semacam itu tidak boleh di-push.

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
   tidak akan bisa menghubungi DLM yang baru atau menjawab `ping` status di
   popup: gejalanya ekstensi tampak "tidak merespons" padahal aplikasinya jalan.
2. **Reload ekstensi di browser dan terima izin baru.** Di `chrome://extensions`
   klik ↻ (atau muat ulang Temporary Add-on di Firefox) karena manifest-nya
   ikut berubah — sejak 0.19.0 ekstensi meminta permission `downloads` untuk
   pengambilalihan unduhan satu klik.
3. **Config dan riwayat tidak perlu dihapus.** `~/.config/dlm/config.toml`
   diisi default untuk kunci yang belum ada lalu disimpan balik (kalau ada
   sintaks rusak disalin ke `config.toml.invalid`, dan kunci salah ketik
   dilaporkan di log `[l]`), dan skema `dlm.db` yang lama di-upgrade otomatis
   lewat `ALTER TABLE`, jadi riwayat unduhan tetap ada sesudah upgrade.

Sebelum upgrade, keluar dulu dari DLM yang sedang berjalan (`q`). Versi baru
menolak instance kedua, tetapi versi lama belum memegang kuncinya, jadi keduanya
masih bisa berjalan bersamaan dan mengunduh berkas yang sama.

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
bukan rentetan ketikan). Kalau URL ditolak (kosong, lupa `http(s)://`, atau
terlalu panjang), dialog tetap terbuka dan menampilkan alasannya supaya Anda
tidak harus mengetik ulang dari nol.

## Konfigurasi

`~/.config/dlm/config.toml` (dibuat otomatis saat pertama kali jalan):

```toml
download_dir = "~/Downloads/dlm"
max_concurrent = 2       # minimal 1; nilai 0 otomatis diperbaiki
num_chunks = 8           # dibatasi 1..=32; juga lebar jendela segmen HLS
bandwidth_limit_mbps = 0 # 0 = tanpa batas; berlaku untuk TOTAL semua unduhan
notifications = true
clipboard_monitor = true # pantau clipboard
clipboard_auto_add = false # true = URL hasil copy langsung masuk antrian
socket_server = true     # socket untuk ekstensi browser
user_agent = "dlm/<versi>" # default-nya mengikuti versi aplikasi
forward_browser_user_agent = false # true = teruskan User-Agent browser untuk link dari ekstensi (hanya di memori)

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
Kunci yang salah ketik (mis. `max_concurent` atau `theme.hedaer`) dilaporkan di
log `[l]` alih-alih diabaikan diam-diam; kalau sintaks TOML rusak, isi aslinya
disalin ke `config.toml.invalid`, peringatan dicetak ke stderr + log `[l]`, dan
default dipakai sehingga DLM tetap bisa dibuka.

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

### Izin ekstensi

Manifest meminta izin yang luas karena memang itu syarat takeover ala IDM, dan
ekstensinya di-load *unpacked* dari repo dengan `key` tetap di `manifest.json`
(ID ekstensi stabil; tidak ada alur update senyap dari store). Justifikasinya
per izin:

| Izin | Untuk apa |
| --- | --- |
| `downloads` | Menahan (`pause`/`cancel`/`resume`) unduhan browser yang diambil alih |
| `cookies` | Membaca cookie milik URL itu sendiri (termasuk `HttpOnly`) untuk dikirim ke DLM — hanya di memori, tidak pernah ke disk |
| `webRequest` | Mengamati respons untuk mendeteksi stream HLS/DASH (murni observasional; tidak pernah memblokir halaman) |
| `storage` | Sakelar takeover (`storage.local`) + daftar stream sesi (`storage.session`, yang tidak menyentuh disk) |
| `nativeMessaging` | Satu-satunya jalan ke `dlm-host.py` |
| `contextMenus` | Menu klik kanan *Download with DLM* |
| `notifications` | Menyatakan hasil pengiriman dari klik kanan/panel |
| host `<all_urls>` | Content script overlay + pengambilan cookie untuk URL apa pun yang user unduh |

Cara pakai:

- **Satu klik (ambil alih otomatis, default aktif):** jalankan DLM lalu klik
  tombol download biasa di browser — ekstensi menahannya sebentar (`pause`),
  mengirim URL + `Referer` + cookie sesi ke DLM, lalu membatalkan entri browser
  sesudah DLM menjawab `ok`. DLM baru menjawab `ok` setelah servernya benar-benar
  mau melayaninya, jadi tautan sekali pakai atau sesi yang ditolak dilanjutkan
  browser seperti biasa. Kalau DLM tidak berjalan, unduhan langsung di-`resume`;
  kalau pemeriksaannya tidak selesai dalam 15 detik, DLM melepasnya dan browser
  yang mengunduh.
  Sakelarnya (*Ambil alih unduhan browser*) dan status DLM aktif/mati bisa
  dilihat kapan saja lewat ikon DLM di toolbar. Skema `blob:`/`data:`, unduhan
  milik ekstensi lain, serta manifest streaming (`.m3u8`/`.mpd`, yang punya
  jalur panel sendiri) dilewati.
- **Klik kanan:** klik kanan link mana pun di browser → **Download with DLM**.
- **Video & stream HLS:** klik tombol overlay di atas player `<video>` atau
  buka panel toolbar untuk mengirim stream HLS lengkap dengan pilihan kualitas.

Alurnya: ekstensi → native messaging (stdio) → `dlm-host.py` → Unix socket →
TUI DLM. Lokasi socket-nya `$XDG_RUNTIME_DIR/dlm.sock` (mis.
`/run/user/1000/dlm.sock`), fallback ke `~/.cache/dlm.sock`; path yang
sebenarnya dipakai selalu dicatat di `~/.config/dlm/socket.path` dan dibaca
oleh native host, jadi perbedaan environment XDG antara browser dan terminal
tidak masalah. Override manual: `DLM_SOCKET_PATH=/path/dlm.sock`.

Ekstensi juga mengirim halaman asal link (`pageUrl`), dan DLM meneruskannya
sebagai header `Referer` pada probe maupun setiap request chunk — ini yang
membuat link dari situs dengan hotlink protection tidak langsung kena `403`.

### Video (tombol di atas player)

Buka halaman yang memutar video berupa **berkas langsung** (`.mp4`, `.webm`,
dst.) — tombol `⬇ Download with DLM` muncul di sudut kanan atas player, dan
satu klik mengirimnya ke antrian. Jalur alternatif: klik ikon DLM di toolbar
browser, yang membuka [panel](#stream-hlsdash-panel) — di sana video berkas
langsung yang terdeteksi bisa dikirim dengan satu tombol, sekaligus melihat
stream apa yang terekam di tab itu.

Tombolnya hanya penanda, bukan pemicu otomatis: **tidak ada yang diunduh
sebelum Anda klik**. Deteksi boleh otomatis, unduh tidak — sama seperti
`clipboard_auto_add` yang default-nya mati.

Nama berkasnya diambil dari judul halaman tempat video diputar, karena URL
video dari CDN sering hanya berisi token (`…/a1b2c3d4?token=…`). Kalau server
mengirim `Content-Disposition`, nama dari server yang menang — server yang tahu
isi berkasnya, halaman hanya menebak. Judul yang tidak berekstensi meminjam
ekstensi dari URL, jadi `Judul Video` + `…/a1b2.mp4` tersimpan sebagai
`Judul Video.mp4`.

Supaya tidak berisik, tombol dilewati untuk video lebar < 200px, durasi < 10
detik, atau yang kurang dari 35% areanya terlihat — iklan dan avatar tidak
perlu tombol unduh. Maksimal 4 tombol per halaman.

**Yang tidak didukung, dan memang tidak bisa dari sisi ekstensi:**

| Jenis | Kenapa |
| --- | --- |
| Stream `blob:` / MSE (HLS `.m3u8`, DASH `.mpd`) | URL blob hanya berarti di dalam proses browser; diunduh dari luar tidak bisa. Ini yang dipakai mayoritas situs streaming besar. Sejak 0.13.0 manifest-nya **terdeteksi** dan dilaporkan di panel, tapi belum bisa diunduh — lihat [Stream HLS/DASH](#stream-hlsdash-panel). |
| Video ber-DRM (Widevine, PlayReady) | Kunci dekripsinya tidak pernah diekspos ke halaman. Bukan keterbatasan DLM — IDM juga tidak bisa. Panel menandai stream yang membawa `ContentProtection` atau metode kunci non-`AES-128` supaya tidak ada harapan yang keliru. |

Ringkasan lengkap jalur unduhan yang didukung dan yang ditolak — termasuk untuk
berkas biasa, HLS, dan DASH — ada di
[Jenis file yang dapat diunduh](#jenis-file-yang-dapat-diunduh).

Sisanya butuh pekerjaan di sisi aplikasi (downloader segmen dan muxing), bukan
di sisi ekstensi. Rencananya terpetakan per fase di
[`docs/rencana-fitur-download-video.md`](docs/rencana-fitur-download-video.md).

**Mematikan deteksi.** Paling gampang lewat panel: klik ikon DLM → *Matikan
deteksi di situs ini*. Preferensinya disimpan di `chrome.storage.sync` dengan
kunci `dlmVideoSettings`, jadi bisa juga diubah langsung:

```js
// lewat DevTools halaman ekstensi (chrome://extensions → "service worker")
chrome.storage.sync.set({ dlmVideoSettings: {
  enabled: false,              // matikan seluruh deteksi
  minWidthPx: 200,             // lebar minimum video
  minDurationSecs: 10,         // durasi minimum (detik)
  disabledSites: ["situs.com"] // kecualikan situs (ikut subdomainnya)
}});
```

Nilainya dibaca ulang saat itu juga tanpa perlu memuat ulang halaman. Sakelar
di panel menulis ke kunci yang sama, dan `minDurationSecs` / `minWidthPx` yang
tidak ditampilkan panel tetap ikut tersimpan — panel hanya mengubah
`disabledSites`.

### Stream HLS/DASH (panel)

Klik ikon DLM di toolbar browser. Panelnya memisahkan dua jalur deteksi, karena
yang dilihatnya beda:

- **Video di halaman** — `<video>` yang sumbernya berkas http(s) langsung,
  ditemukan di DOM halaman. Ini jalur tombol overlay; di panel ada tombol
  *Kirim ke DLM*-nya.
- **Media di jaringan** — yang terlihat lewat `webRequest`, yaitu manifest HLS
  (`.m3u8`) / DASH (`.mpd`) lengkap dengan ringkasannya (jumlah segmen, durasi,
  VOD atau live, kualitas di master playlist, metode enkripsi, tanda kemungkinan
  ber-DRM), **dan** berkas media biasa (`video/mp4`, `audio/mpeg`) yang
  diminta halaman. Keduanya bisa dikirim ke DLM — berguna untuk player yang
  tombol overlay-nya tertutup elemen halaman atau video di dalam iframe.

**Manifest HLS bisa dikirim sejak 0.14.0** dan diunduh DLM sendiri, segmen demi
segmen — lihat [Unduh stream HLS](#unduh-stream-hls-tanpa-ffmpeg). Yang tetap
tidak ditawar panel adalah manifest yang hasilnya sudah pasti gagal:

- **DASH** — video dan audionya berada di track terpisah dan wajib di-mux. DLM
  menolak dengan alasan itu, jadi panel hanya menyediakan *Salin URL*.
- **HLS dengan metode kunci yang tidak bisa dibuka DLM** (`#EXT-X-KEY` selain
  `METHOD=AES-128`, misalnya `SAMPLE-AES`) — yang terenkripsi di sana hanya
  sebagian NAL unit, jadi mendekripsi seluruh segmen tidak menghasilkan video.
  Tombolnya disembunyikan dan peringatannya menjelaskan alasannya, karena tombol
  yang hanya menghasilkan baris error di DLM tidak membantu siapa pun.
  `AES-128` justru **bisa** dikirim sejak 0.18.0 dan dibuka DLM sendiri — lihat
  [Unduh stream HLS](#unduh-stream-hls-tanpa-ffmpeg).

Manifest HLS yang **gagal dibaca ekstensi** tetap boleh dikirim: ekstensi
membacanya tanpa `Referer` halaman, sedangkan DLM mem-probe sendiri dengan
`Referer` dan cookie, lalu melaporkan hasilnya apa adanya. Menahan tombol di
sana justru menyembunyikan stream yang sebenarnya bisa diunduh.

Sebaliknya, tombol kirim pada berkas biasa juga tidak selalu dipasang. DASH
mengirim tiap segmen sebagai `video/mp4` dan URL-nya sering tanpa ekstensi, jadi
potongan seperti itu sampai di panel sebagai "berkas". Kalau lebih dari 4 berkas
media terlihat dalam satu tab, tombol kirim disembunyikan dan alasannya
dijelaskan — mengunduh satu potongan hanya menghasilkan beberapa detik video.
Batas itu tidak berlaku untuk manifest: manifest bukan potongan.

Cara kerjanya: `webRequest.onResponseStarted` **diamati** (tidak ada yang
diblokir atau diubah — `webRequestBlocking` memang tidak tersedia untuk
ekstensi MV3 biasa), lalu manifest-nya dibaca sendiri oleh ekstensi untuk
membedakan master playlist dari media playlist. Konsekuensi yang perlu
diketahui:

- Membaca manifest berarti **satu request tambahan per manifest** ke server
  situs itu, dikirim dengan cookie origin-nya (`credentials: "include"`) karena
  banyak situs menolak melayani manifest tanpa sesi login.
- Permission **`webRequest`** diminta sejak 0.13.0, jadi browser akan
  menampilkan persetujuan baru saat ekstensi diperbarui. `<all_urls>` memang
  sudah diminta untuk cookie.
- Daftar stream **tidak pernah ditulis ke disk**: state disimpan di
  `chrome.storage.session` (hilang saat sesi browser berakhir) supaya service
  worker MV3 yang dimatikan browser bisa memulihkannya. Jejak tontonan di
  profil Anda sama tidak diinginkannya dengan cookie di `downloads.db`. Di
  browser tanpa `storage.session` (Firefox < 101), daftar itu hanya hidup di
  memori dan hilang saat halaman background dimuat ulang — panel memberitahu
  kalau ini yang terjadi.
- Daftar dibuang saat tab ditutup atau saat tab berpindah halaman, dan
  dibatasi 20 stream per tab. Segmen tidak disimpan, hanya dihitung: satu film
  berisi ribuan segmen dan URL-nya tidak berguna bagi Anda.
- Stream dari situs yang dikecualikan (`disabledSites`) tidak dicatat sama
  sekali, dan deteksi bisa dimatikan seluruhnya lewat `enabled: false`.
- Daftar yang kosong dijelaskan sebabnya. "Kosong" bisa berarti deteksi
  dimatikan, situs ini dikecualikan, `webRequest` tidak tersedia, atau
  halamannya memang tidak memutar apa pun — dan keempatnya terlihat beda di
  panel, supaya Anda tidak menyimpulkan fiturnya rusak.

### Unduh stream HLS (tanpa ffmpeg)

DLM mengunduh stream HLS sendiri: tidak ada `ffmpeg`, tidak ada proses anak, dan
tidak ada dependensi runtime tambahan. Segmen diambil satu per satu lewat HTTP
biasa, lalu disambung jadi satu berkas.

- **Hasilnya `.ts` atau `.mp4`.** Concat MPEG-TS memang menghasilkan aliran TS
  yang sah tanpa muxer apa pun (itu alasan HLS memakai TS), jadi berkasnya
  langsung bisa diputar VLC/mpv. Untuk fMP4 (`#EXT-X-MAP`), init segment ditulis
  paling depan lalu fragmen-fragmennya menyusul — hasilnya fragmented MP4 dengan
  ekstensi `.mp4`. Nama berkas turunan manifest (`index.m3u8`) diganti
  ekstensinya mengikuti container itu; judul halaman tempat video diputar tetap
  dipakai sebagai usulan nama seperti pada unduhan biasa. Kalau nama manifest
  generik (`index`, `master`, `playlist`, `stream`), nama direktori induknya
  yang dipakai — `…/film/index.m3u8` tersimpan sebagai `film.ts`, bukan
  `index.ts`. Tanpa induk yang berarti, nama manifest tetap dipakai.
- **Kualitas bisa dibatasi dari panel browser.** Kartu stream HLS di panel
  memuat `<select>` berisi tangga kualitas master playlist — `1920x1080 5.0
  Mbps`, `1280x720 2.4 Mbps`, dan seterusnya — dengan pilihan default
  "Otomatis". Yang dikirim ke DLM adalah **batas bitrate** (bit/detik), bukan
  nomor variant: DLM membaca master playlist-nya sendiri dan mengambil kualitas
  terbaik yang tidak melewati batas itu. Bentuk ini tidak bergantung pada urutan
  variant yang sama di kedua sisi (playlist bisa berubah antara panel membaca
  dan DLM mengunduh), dan tidak pernah gagal — batas yang lebih rendah dari
  semua variant menghasilkan kualitas terkecil, bukan penolakan. Batasnya ikut
  tersimpan di `downloads.db`, jadi task yang antri lalu dijalankan sesudah
  restart tetap menghormati pilihan itu. Kualitas yang benar-benar terpilih
  muncul di baris detail TUI, dan tanpa pilihan apa pun perilakunya persis
  seperti sebelumnya: variant ber-bitrate tertinggi. Angka yang dipakai
  adalah `AVERAGE-BANDWIDTH` kalau SELURUH variant menyatakannya, dan kembali ke
  `BANDWIDTH` kalau ada satu saja yang tidak: `BANDWIDTH` adalah laju puncak, dan
  encoder VBR justru menaruh puncak tinggi pada kualitas rendah (scene kompleks
  sebentar saja sudah cukup), jadi mengurutkan lewat puncak bisa memilih 720p di
  atas 1080p — berkas lebih besar untuk gambar lebih kecil. Mencampur rata-rata
  dengan puncak dalam satu perbandingan juga tidak adil, karena rata-rata pasti
  di bawah puncak. Seri dipecah oleh tinggi gambar, bukan oleh urutan di
  playlist. Baris `🎬 HLS master: …` di log diagnostik (`[l]`) memuat seluruh
  tangga kualitas dan menutupnya dengan `dipilih …` beserta codec-nya (dan
  menyebut batasnya, `🎬 HLS master (batas 1500 kbps): …`, kalau user memasangnya),
  jadi tidak perlu menebak dari ukuran berkas.
- **Segmen yang berbagi satu berkas didukung.** Playlist `#EXT-X-BYTERANGE`
  memotong satu berkas besar menjadi banyak segmen (umum pada fMP4 dan arsip
  siaran). DLM mengirim header `Range` per segmen, menolak server yang
  mengabaikan Range dan membalas 200 — karena 200 berisi seluruh berkas, dan
  menyimpannya berarti berkas itu ditulis sekali per segmen lalu digabung — dan
  memeriksa panjang jawaban terhadap playlist, jadi segmen yang terpotong
  dikenali saat itu juga, bukan dari video yang patah sesudahnya.
- **Stream `AES-128` dibuka sendiri.** `#EXT-X-KEY:METHOD=AES-128` menyebut URI
  kunci, dan SELURUH segmen adalah ciphertext AES-128-CBC penuh dengan padding
  PKCS#7 — jadi membukanya tidak perlu tahu apa pun tentang isi segmennya. DLM
  mengambil kuncinya **sekali per URI** (playlist biasa menyebut satu URI untuk
  ratusan segmen, dan server kunci yang memakai nonce sekali pakai bisa membalas
  kunci berbeda untuk permintaan kedua), dengan `Referer` dan cookie halaman yang
  sama seperti yang dikirim ke segmennya, lalu mendekripsi tiap segmen sambil
  byte-nya tiba: yang ditahan di memori hanya sisa yang belum genap satu blok
  (maksimal 15 byte) dan IV yang sedang berjalan, jadi pemakaian memori tidak
  ikut melebar bersama jendela paralel. Dekripsi AES-128-CBC-nya ditulis sendiri
  di `src/aes.rs` dan diuji terhadap vektor terbitan FIPS-197 dan SP 800-38A —
  bukan terhadap keluaran modul itu sendiri — karena CI memakai `--locked` dan
  crates.io tidak tersedia, jadi crate `aes`/`cbc` tidak bisa ditambah.
  IV-nya mengikuti RFC 8216 §5.2: atribut `IV=0x…` menang, dan kalau playlist
  tidak menyebutnya dipakai nomor urut segmen (`#EXT-X-MEDIA-SEQUENCE` + posisi
  segmen di daftar `#EXTINF`). Direktori kerja selalu berisi plaintext, jadi
  resume tidak pernah menggabungkan ciphertext dengan plaintext, dan unduhan yang
  dilanjutkan sesudah token kuncinya kedaluwarsa tetap bisa selesai. Kunci yang
  salah muncul sebagai pesan `kunci atau IV salah untuk segmen ini` dan **tidak**
  di-retry: mengulang dengan kunci yang sama tidak akan pernah berhasil.
- **`SAMPLE-AES` tetap ditolak.** Yang terenkripsi di sana hanya sebagian NAL
  unit — header serta tabel PAT/PMT dibiarkan terbuka — jadi mendekripsi seluruh
  segmen sebagai CBC tidak menghasilkan video, dan hasilnya tetap tidak bisa
  diputar pemutar biasa tanpa dekripsi CENC. Panel browser menyembunyikan tombol
  kirim untuk metode ini dan menampilkannya untuk `AES-128`.
- **Beberapa segmen diambil sekaligus.** Lebar jendelanya adalah `num_chunks`
  dari config (default 4, dibatasi 1..=32) — knob "berapa koneksi paralel untuk
  SATU unduhan" yang sudah ada, jadi tidak ada key config baru untuk hal yang
  sama. Yang dijaga supaya paralel tidak mengubah hasilnya: urutan penggabungan
  tetap urutan playlist dan bukan urutan selesai (tiap segmen punya part
  file-nya sendiri, dinamai dari indeksnya), `RateLimiter` global tetap satu
  angka untuk seluruh jendela sehingga batas bandwidth user tidak dikalikan per
  segmen, dan pause di tengah jendela menjatuhkan segmen yang sedang terbang
  sebagai part file — resume mengambilnya ulang dari awal, karena segmen
  setengah jadi tidak pernah dianggap lengkap.
- **Resume per segmen.** Segmen disimpan di direktori kerja tersembunyi
  `.<nama>.segments/` di folder unduhan, satu berkas per segmen, dan part file
  baru di-rename setelah seluruh isinya masuk dan di-fsync. Jadi pause, mati
  listrik, atau `[r]` retry melanjutkan dari segmen yang belum lengkap — bukan
  mengulang dari awal seperti downloader yang memanggil `ffmpeg`.
- **Header fMP4 yang berganti di tengah.** Playlist dengan sisipan iklan bisa
  menyebut beberapa `#EXT-X-MAP`. Semuanya ditulis di depan segmennya
  masing-masing, dan header milik bagian terpanjang ditaruh paling depan. Banyak
  pemutar hanya membaca header pertama, jadi bagian lainnya (biasanya iklan)
  masih bisa tampil rusak; log `[l]` menyebutnya.
- **Batas bandwidth, pause, dan hapus tetap berlaku.** `RateLimiter` global,
  `CancellationToken`, dan pembersihan sisa unduhan (`remove_part_files`) yang
  sudah ada dipakai apa adanya; menghapus unduhan stream ikut membersihkan
  direktori kerja segmennya.
- **Progress dan ETA.** Playlist tidak pernah menyebut ukuran byte, jadi angka
  "total" adalah perkiraan dari rata-rata segmen yang sudah masuk dan dikoreksi
  jadi ukuran berkas sebenarnya begitu penggabungan selesai. Yang pasti adalah
  jumlah segmen dan durasi, dan keduanya ditampilkan di baris detail bersama
  kualitas yang terpilih
  (`🎬 HLS · 1920x1080 @ 4800 kbps · segmen 120/900 · durasi 30:00`).
- **Playlist live diunduh sebagai snapshot.** Tanpa `#EXT-X-ENDLIST` tidak ada
  titik selesai, jadi DLM mengambil segmen yang terdaftar saat itu, mencatatnya
  di log diagnostik (`[l]`), lalu selesai. Mengekor live stream tanpa batas
  bukan yang diminta user saat menekan unduh. Unduhan yang dijeda lalu
  dilanjutkan memakai daftar segmen TERBARU: segmen yang masih terdaftar tidak
  diunduh ulang, dan yang sudah lewat dari jendela siaran tidak ikut digabung.
- **Yang ditolak, ditolak terang-terangan.** DASH, stream dengan metode kunci
  yang tidak bisa dibuka DLM (`SAMPLE-AES` dan apa pun selain `AES-128`), playlist
  yang audionya terpisah (`#EXT-X-MEDIA:TYPE=AUDIO` — menggabung videonya saja
  menghasilkan berkas bisu), dan playlist tanpa segmen semuanya gagal dengan
  pesan yang menyebut alasannya, dan pesan itu dipersisten ke `downloads.db`
  supaya tetap terbaca setelah restart. Menyimpan playlist sebagai berkas video
  — yang terlihat seperti unduhan berhasil tapi tidak bisa diputar — sengaja
  tidak pernah dilakukan.
- **Integritas diverifikasi dari ukuran, bukan isi.** Selesai-tidaknya unduhan
  dibuktikan oleh jumlah byte yang cocok dengan klaim server (dan, untuk resume,
  validator `ETag`/`Last-Modified` di sidecar `.dlm-remote`). DLM tidak memeriksa
  checksum isi: server yang mengirim byte salah dengan panjang benar akan
  menghasilkan berkas yang tampak selesai tetapi korup. Itu batas yang disadari
  — tidak ada checksum standar yang bisa dipegang semua server — dan dinyatakan
  di sini supaya tidak disalahartikan sebagai jaminan isi.
- **Cookie dan Referer ikut ke segmen, dengan pengikat origin.** URL segmen
  dikendalikan server dan bisa berbelok ke host lain, jadi cookie hanya dikirim
  ke origin asalnya (`Cookie::applies_to`) — sama seperti unduhan berkas.
  Cookie tetap hanya hidup di memori.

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

**Permission yang dibutuhkan**: `cookies` + host permission `<all_urls>`
(Chrome MV3 memakai key `host_permissions`, Firefox MV2 menaruhnya di
`permissions`), `downloads` (sejak 0.19.0, untuk pengambilalihan unduhan
browser satu klik — hanya `pause` dulu dan `resume` otomatis bila DLM tidak
merespons), `storage` (`chrome.storage.local` untuk sakelar takeover,
`chrome.storage.sync` untuk `dlmVideoSettings`, dan `chrome.storage.session`
untuk daftar stream sementara tanpa menulis ke disk), serta `webRequest` (untuk
[deteksi stream](#stream-hlsdash-panel) secara pasif — tidak ada request yang
diblokir, diubah, atau ditahan). Kalau Anda tidak membutuhkan cookie, hapus
`"cookies"` dan `"<all_urls>"` dari manifest: pengambilan cookie gagal dengan
anggun dan unduhan tetap jalan seperti sebelumnya.

Cookie yang cacat dibuang satu per satu, bukan membuat seluruh request ditolak:
bukan string, kosong, lebih dari 32 KB, atau mengandung karakter kontrol
(CR/LF akan memecah protokol socket yang satu-baris-per-request, jadi itu
ditolak sebagai pencegahan injeksi).

DLM hanya berjalan satu kali per user. Instance kedua keluar dengan pesan "DLM
sudah berjalan", karena dua instance akan mengunduh antrian yang sama ke berkas
yang sama. Kuncinya (`~/.config/dlm/dlm.lock`) dilepas otomatis saat DLM
berakhir, termasuk saat crash, jadi berkasnya tidak perlu dihapus.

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
repo). DLM lalu terbuka sebagai scratchpad (`special:dlm`). Menekan keybind-nya
lagi memfokuskan window yang sudah terbuka.

Terminal default `kitty`, bisa diganti lewat variabel `DLM_TERMINAL`:

```sh
DLM_TERMINAL=alacritty ~/.config/dlm/dlm.sh
```

Skripnya menjalankan `<terminal> --class dlm -e dlm`, jadi terminal pengganti
harus menerima `--class`, misalnya kitty atau alacritty. Untuk `foot` dan
`footclient` skripnya otomatis memakai `--app-id`.

Aturan window juga bisa diterapkan oleh aplikasinya sendiri: isi
`[hyprland] enabled = true` di `~/.config/dlm/config.toml` dan DLM mengirim
`hyprctl keyword windowrulev2 ...` saat start (satu perintah per opsi: float,
workspace, size, center). Kalau `hyprctl` menolak salah satunya, penolakannya
dicatat di log `[l]` dan DLM tetap jalan.

## Pengembangan

Lihat [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) untuk peta modul, alur
runtime, dan invarian keamanan.

```sh
bash tests/preflight.sh              # jalankan semua pemeriksaan CI sekaligus
bash tests/preflight.sh --tanpa-rust # sama, tanpa toolchain Rust

cargo test -- --test-threads=1       # unit test Rust
python3 tests/dlm_host_test.py       # uji end-to-end native messaging host + ping
node tests/extension_logic_test.js   # logika murni ekstensi (batas byte, kontrol)
node tests/sniffer_logic_test.js     # deteksi stream HLS/DASH + ringkasan panel
node tests/extension_test.js         # perilaku takeover, menu klik kanan, & dlm-video
bash tests/extension_files_check.sh  # berkas & konsistensi manifest ekstensi
bash tests/version_check.sh          # versi seragam di semua tempat
```

`--test-threads=1` dipakai karena beberapa test menyentuh proses global
(environment `DLM_SOCKET_PATH` dan buffer log diagnostik).

Seluruh `src/*.rs` sudah **rustfmt-clean**, dan `cargo fmt --check` adalah
gate yang **memblokir**: jalankan `cargo fmt --all` sebelum commit. Kalau
lingkungan Anda tidak punya toolchain Rust, workflow CI menyediakan job
manual `fmt-fix` (Repository → Actions → *CI* → *Run workflow*) yang
merapikan format lalu meng-commit hasilnya balik ke branch.

CI (`.github/workflows/ci.yml`) menjalankan `cargo fmt --check`,
`cargo test`, `cargo clippy -D warnings`, build release, pemeriksaan
integrasi browser (Python compile + E2E native host, `node --check` untuk
**semua** berkas JS lewat glob, konsistensi kedua manifest termasuk target
`importScripts()` di sisi MV3, uji logika murni ekstensi, uji pengendus stream
dan panel, larangan `innerHTML` di `popup.js`, validasi JSON manifest, dan
`bash -n` untuk skrip shell), serta `tests/version_check.sh` untuk konsistensi
versi.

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
