# Rencana teknis: fitur "Download Video" ala IDM

> **Status:** M1 (Fase 1) **sudah diimplementasikan** sebagai `0.12.0`, dan M2
> (Fase 2 — deteksi stream HLS/DASH) **sudah diimplementasikan** sebagai
> `0.13.0`; keduanya dicatat di `CHANGELOG.md`. Fase 3 masih berupa usulan —
> belum ada kodenya, dan keputusan Opsi A/B (§6) masih ditunda.
> **Versi DLM yang dibahas:** `0.13.0` (lihat `Cargo.toml`); bagian Fase 3 di
> bawah masih ditulis terhadap kondisi `0.11.0`.
> Penyimpangan dari rencana dicatat apa adanya, bukan dengan menulis ulang
> rencananya: M1 di [§4.6](#46-penyimpangan-dari-rencana-saat-implementasi),
> M2 di [§5.5](#55-penyimpangan-dari-rencana-saat-implementasi) — supaya
> alasan tiap perubahan tetap terlihat.

Dokumen ini menjawab satu pertanyaan: *mungkinkah DLM punya tombol "Download this
video" yang muncul di atas player, seperti IDM?* Jawabannya **mungkin**, dan
sebagian besar pipa yang dibutuhkan sudah ada. Yang perlu dipetakan adalah bagian
mana yang murah, bagian mana yang mahal, dan bagian mana yang **tidak mungkin**
sama sekali.

---

## Daftar isi

1. [Ringkasan](#1-ringkasan)
2. [Ruang lingkup & non-goals](#2-ruang-lingkup--non-goals)
3. [Kondisi saat ini](#3-kondisi-saat-ini)
4. [Fase 1 — video progresif](#4-fase-1--video-progresif-mudah)
5. [Fase 2 — sniffing HLS/DASH](#5-fase-2--sniffing-stream-hlsdash-sedang)
6. [Fase 3 — mengunduh & menggabung stream](#6-fase-3--mengunduh--menggabung-stream-berat)
7. [Protokol socket & keamanan](#7-protokol-socket--keamanan)
8. [Database, config, dan TUI](#8-database-config-dan-tui)
9. [Dependensi & pengemasan](#9-dependensi--pengemasan)
10. [Rencana tes & CI](#10-rencana-tes--ci)
11. [Versi & changelog](#11-versi--changelog)
12. [Urutan kerja](#12-urutan-kerja)
13. [Risiko & mitigasi](#13-risiko--mitigasi)
14. [Pertanyaan terbuka](#14-pertanyaan-terbuka)

---

## 1. Ringkasan

Fitur "download video di mana saja" pada IDM terdiri dari empat kemampuan yang
saling lepas. Repo ini sudah punya kemampuan keempat, belum punya tiga lainnya:

| # | Kemampuan | Status di DLM |
| --- | --- | --- |
| 1 | Menyuntik tombol overlay ke halaman yang punya `<video>` | ❌ belum ada content script |
| 2 | Mengendus URL media dari lalu lintas jaringan (HLS/DASH) | ❌ belum ada `webRequest` |
| 3 | Mengunduh stream tersegmentasi + menggabungnya jadi satu berkas | ❌ `probe()` hanya HEAD untuk `Content-Length` |
| 4 | Mengirim URL + `Referer` + `Cookie` ke aplikasi desktop, lalu unduh multi-chunk/resume | ✅ **sudah lengkap** |

Konsekuensinya: pekerjaan ini sebaiknya dipecah jadi tiga fase yang masing-masing
berdiri sendiri dan bisa dirilis terpisah.

| Fase | Hasil yang dirasakan user | Beban kerja | Perubahan sisi Rust |
| --- | --- | --- | --- |
| **1** | Tombol "Download with DLM" muncul di player yang videonya berkas langsung (`.mp4`/`.webm`) | Kecil | Hampir nol (satu field opsional) |
| **2** | Stream HLS/DASH **terdeteksi** dan bisa dipilih (daftar kualitas) | Sedang | Nol (masih di sisi ekstensi) |
| **3** | Stream HLS benar-benar **terunduh** jadi satu berkas video | Besar | Modul baru + migrasi DB + dependensi opsional |

Fase 1 sudah memberi nilai nyata pada banyak situs (video self-hosted, portal
berita, e-learning, CDN yang menyajikan MP4 progresif) dengan risiko sangat
kecil. Fase 3 setara menanam sebagian yt-dlp ke dalam DLM dan sebaiknya hanya
dikerjakan setelah Fase 1–2 membuktikan bahwa mayoritas video target user
ternyata berupa `blob:`.

---

## 2. Ruang lingkup & non-goals

### Yang dikejar

- Deteksi `<video>` pada halaman apa pun (termasuk di dalam iframe) dan tombol
  overlay yang bisa diklik user.
- Deteksi stream HLS (`.m3u8`) dan DASH (`.mpd`) dari lalu lintas jaringan tab aktif.
- Pengiriman URL media ke DLM lengkap dengan `Referer`, `Cookie`, dan nama berkas usulan.
- **Selalu atas tindakan user.** Tidak ada unduhan yang mulai sendiri.

### Non-goals (sengaja tidak dikerjakan)

| Non-goal | Alasan |
| --- | --- |
| **DRM / EME** (Widevine, PlayReady, FairPlay) | Kunci dekripsinya tidak pernah diekspos ke halaman. Tidak ada cara teknis. IDM pun tidak bisa. Berlaku untuk Netflix, Disney+, Prime Video, Spotify. |
| **Extractor per-situs** (YouTube dkk.) | Butuh deciphering signature & negosiasi format per situs — itu pekerjaan yt-dlp dengan ribuan extractor, bukan fitur sniffing generik. Kebijakan Chrome Web Store juga melarang ekstensi pengunduh video YouTube. |
| **Merekam stream live tanpa ujung** | `#EXT-X-ENDLIST` tidak ada, jadi tidak ada "selesai" yang bisa ditarget. Bisa menyusul sebagai fitur terpisah (batas durasi/ukuran), bukan bagian rencana ini. |
| **Otomatis membajak semua download browser** | Blok `chrome.downloads.onDeterminingFilename` di `browser/extension/background.js:31-39` sengaja tetap dikomentari, dan permission `downloads` sengaja tidak diminta. Menyalakannya adalah keputusan produk terpisah. |

### Prinsip desain yang diwarisi dari repo ini

Repo ini sudah punya preseden yang jelas soal "jangan diam-diam":
`clipboard_auto_add` default-nya **false**, dengan alasan tertulis di
`src/config.rs:27-31` — *"copy link apa pun tidak boleh diam-diam memicu
download"*. Fitur video harus mengikuti sikap yang sama: deteksi boleh otomatis,
**unduh tidak boleh**.

---

## 3. Kondisi saat ini

Alur yang sudah berjalan hari ini:

```
klik kanan link → context menu (background.js)
    → chrome.runtime.sendNativeMessage({url, referer, cookie})
    → dlm-host.py  (stdio, 4-byte length + JSON)
    → Unix socket  (1 baris JSON → 1 baris JSON)
    → src/server.rs parse_request()
    → mpsc::Sender<Request> → src/app.rs → antrian
    → src/download.rs probe() → download_chunked() → merge_chunks()
```

Titik-titik yang akan disentuh:

| Berkas | Peran sekarang | Relevansi |
| --- | --- | --- |
| `browser/extension/manifest.json` (MV3) | `permissions: nativeMessaging, contextMenus, notifications, cookies` | tambah `content_scripts`, nanti `webRequest` |
| `browser/extension/manifest.firefox.json` (MV2) | sama, kunci `permissions` (bukan `host_permissions`) | perubahan harus diduplikasi |
| `browser/extension/background.js` | context menu + `cookiesFor()` + `sendToDLM()` | tambah listener pesan dari content script |
| `browser/dlm-host.py` | validasi & terusan ke socket | tambah pembersih field baru |
| `src/server.rs:28` `Request` | `{url, referer, cookie}` | tambah field opsional |
| `src/server.rs:227` `parse_request` | JSON dengan key opsional, toleran | **sudah backward-compatible** |
| `src/download.rs:17` `FileInfo` | hasil probe: filename, ukuran, accept_ranges | urutan penentuan nama berkas |
| `src/download.rs:1443` `sanitize_filename` | ambil leaf, buang pemisah path | dipakai ulang untuk nama dari halaman |
| `src/db.rs:23,36` `SCHEMA`/`MIGRATIONS` | `ALTER TABLE` bertahap | pola untuk kolom baru |
| `src/app.rs:45` `Status` | ada `Probing, Queued, Downloading, Paused, Merging, Completed, Error` | `Merging` bisa jadi pola untuk status muxing |
| `install.sh:130-145` | cek dependensi runtime **opsional** (`have wl-paste` → warn) | pola persis untuk `ffmpeg` |
| `packaging/PKGBUILD:30-36` | `optdepends=(...)` | tambah `ffmpeg` |

Dua hal penting yang sudah benar dan harus dipertahankan:

- **Cookie tidak pernah dipersisten.** Tidak ada kolom cookie di SQLite, tidak ada
  field cookie di `DownloadTask`; cookie hidup di `App::cookies`
  (`src/app.rs:188`) dan diikat ke origin asal (`Cookie::applies_to`,
  `src/download.rs:104`). Ada tes `schema_never_stores_cookies` yang mengunci ini.
  Fitur video **tidak boleh** melonggarkannya.
- **Protokol socket satu baris per request**, jadi CR/LF di dalam field apa pun =
  injeksi request kedua. Pola penolakannya sudah ada di `clean_cookie`
  (`browser/dlm-host.py`) dan `Cookie::for_url` (`src/download.rs:71`). Setiap
  field baru wajib ikut pola itu.

---

## 4. Fase 1 — video progresif (mudah)

**Tujuan:** kalau `<video>` di halaman mengarah langsung ke berkas `http(s)`,
munculkan tombol overlay; satu klik mengirimnya ke DLM dengan nama berkas yang
masuk akal.

### 4.1 Manifest

`browser/extension/manifest.json` (MV3) — tambahan:

```json
"content_scripts": [{
  "matches": ["<all_urls>"],
  "js": ["content.js"],
  "css": ["overlay.css"],
  "run_at": "document_idle",
  "all_frames": true
}],
"web_accessible_resources": [{
  "resources": ["icons/icon-48.png"],
  "matches": ["<all_urls>"]
}]
```

Catatan yang tidak boleh terlewat:

- **`all_frames: true` wajib.** Banyak player dipasang di iframe. Kalau video ada
  di iframe lintas-origin, content script di frame itu tetap bisa mengirim
  `chrome.runtime.sendMessage` ke background sendiri — jadi tidak perlu
  meneruskan lewat frame induk.
- `manifest.firefox.json` (MV2) perlu perubahan yang sama; bedanya `<all_urls>`
  di MV2 ditaruh di `permissions`, bukan `host_permissions`. CI sudah
  memvalidasi kedua berkas sebagai JSON (`.github/workflows/ci.yml:139-147`).
- Tidak ada permission baru di Fase 1 — `host_permissions: ["<all_urls>"]` sudah
  diminta hari ini untuk cookie. Artinya **browser tidak menampilkan peringatan
  permission baru** untuk Fase 1. (Peringatan baru muncul di Fase 2.)

### 4.2 `browser/extension/content.js` (berkas baru)

Tanggung jawab:

1. **Temukan kandidat video.**
   - `document.querySelectorAll("video")` saat load, plus `MutationObserver`
     untuk node yang muncul belakangan (SPA mengganti isi DOM terus-menerus).
   - Media event (`loadedmetadata`, `loadeddata`, `play`, `emptied`) **tidak
     bubble** — harus dipasang dengan `addEventListener(..., { capture: true })`
     pada `document`. Ini jebakan paling umum pada implementasi semacam ini.
2. **Klasifikasikan sumbernya.**

   | Nilai `currentSrc` / `src` / `<source src>` | Kelas | Tindakan Fase 1 |
   | --- | --- | --- |
   | `http(s)://…` + `type=video/*` atau ekstensi `.mp4/.webm/.m4v/.ogv/.mov` | **progresif** | tampilkan tombol |
   | `blob:https://…` | **MSE** (HLS/DASH) | diam; ditangani Fase 2 |
   | `data:`, kosong, `about:` | bukan target | diam |

   Urutan pembacaan: `v.currentSrc` → `v.src` → anak `<source>`. `currentSrc`
   yang paling bisa dipercaya karena itu yang benar-benar dipilih browser
   (dan berubah saat user mengganti kualitas).
3. **Gambar tombol overlay.**
   - **Masukkan ke Shadow DOM** (`attachShadow({mode:"closed"})`). Dua alasan:
     CSS halaman tidak bisa merusak tampilan tombol, dan CSS kita tidak bocor ke
     halaman. `overlay.css` lalu dimuat ke dalam shadow root, bukan ke dokumen.
   - Posisi mengikuti `getBoundingClientRect()` video; diperbarui pada `scroll`
     (passive), `resize`, `fullscreenchange`, dan transisi CSS.
   - Hanya satu tombol per video; kalau beberapa video terlihat, pilih yang
     terluas di viewport.
4. **Saring gangguan.** Jangan tampilkan tombol untuk video hiasan: lewati kalau
   `videoWidth < 200` atau `duration < 10` detik (ambang bisa diatur dari
   config/popup, lihat §8.2). Tanpa filter ini tombol muncul di atas iklan dan
   avatar — keluhan utama pada fitur semacam ini.
5. **Kirim saat diklik.**

   ```js
   chrome.runtime.sendMessage({
     type: "dlm-video",
     url: candidateUrl,
     referer: location.href,
     title: document.title,
     duration: v.duration || 0
   });
   ```

6. **Hormati saklar mati.** Status on/off disimpan di `chrome.storage.sync`
   supaya ikut terbawa antar-mesin; daftar situs yang dikecualikan per-origin di
   `chrome.storage.local`. Saklarnya diakses dari popup `action` (yang saat ini
   cuma punya `default_title` — `manifest.json:12-18`).

### 4.3 `browser/extension/background.js`

Perubahan kecil dan aditif:

```js
chrome.runtime.onMessage.addListener((msg, sender, sendResponse) => {
    if (msg && msg.type === "dlm-video" && msg.url) {
        // referer = halaman tempat video berada; pakai sender.url kalau ada
        sendToDLM(msg.url, msg.referer || (sender && sender.url), msg.title);
        sendResponse({ ok: true });
    }
    return false;
});
```

`sendToDLM(url, referer)` yang sudah ada (`background.js:76`) tinggal diberi
parameter ketiga `title`, yang ikut dimasukkan ke pesan native. Pengambilan
cookie tidak berubah — `cookiesFor(url)` sudah benar dan sudah membatasi ke
origin URL.

Opsional tapi murah: naikkan badge `chrome.action.setBadgeText({text:"1"})` saat
content script melaporkan video progresif, supaya user tahu tombol tersedia
tanpa harus mengarahkan mouse ke player.

### 4.4 Sisi Rust: satu field opsional

Field baru yang benar-benar dibutuhkan di Fase 1 cuma satu: **nama berkas usulan**.
Alasannya konkret — `extract_filename(url)` (`src/download.rs:1479`) menurunkan
nama dari path URL, dan URL video hasil CDN sering berbentuk
`https://cdn.example.com/a1b2c3d4?token=…` → nama berkas jadi `a1b2c3d4`. Judul
halaman jauh lebih berguna.

Perubahan:

- `Request` (`src/server.rs:28`) mendapat `filename_hint: Option<String>` dan
  `page_title: Option<String>` (judul dipakai untuk fallback kedua / tampilan).
- `parse_request` (`src/server.rs:227`) mengekstraknya dengan pola yang sama
  persis seperti `referer`/`cookie`: kalau cacat → **dibuang, request tetap
  Valid**, bukan ditolak.
- `FileInfo` (`src/download.rs:17`) mendapat `filename_hint: Option<String>`,
  lalu urutan penentuan nama jadi:

  ```
  Content-Disposition  →  filename_hint (tersanitasi)  →  query URL  →  path URL
  ```

- **Jebakan penting:** di `src/download.rs:242-246` ada logika
  `filename_is_authoritative` yang menentukan apakah hasil HEAD dipercaya untuk
  `accept_ranges`. Hint dari halaman **bukan** sumber otoritatif untuk ukuran
  maupun range — ia hanya memengaruhi nama. Logika itu tidak boleh ikut berubah,
  kalau tidak, unduhan yang seharusnya multi-chunk bisa turun jadi single-chunk.

### 4.5 Beban kerja Fase 1

| Item | Perkiraan |
| --- | --- |
| `content.js` + `overlay.css` | 250–400 baris |
| `background.js`, kedua manifest | ~40 baris |
| `dlm-host.py` (pembersih field) | ~30 baris |
| Rust (`server.rs`, `download.rs`, `app.rs`) | ~60 baris + tes |
| Tes & CI | ~150 baris |
| README + CHANGELOG | — |

Estimasi: **1–2 hari kerja**, tanpa dependensi baru, tanpa perubahan DB, tanpa
perubahan permission yang terlihat user.

### 4.6 Penyimpangan dari rencana saat implementasi

M1 sudah dikerjakan. Lima hal berubah dari rencana di atas, semuanya ke arah
yang lebih sederhana atau lebih aman:

| Rencana | Yang dikerjakan | Alasan |
| --- | --- | --- |
| `overlay.css` sebagai berkas terpisah + `web_accessible_resources` | CSS ditanam sebagai `<style>` **di dalam shadow root** | CSS yang dideklarasikan di `content_scripts` disuntik ke dokumen halaman, justru keluar dari isolasi shadow DOM: CSS halaman bisa menimpanya dan CSS kita bocor ke halaman. Menanamnya di shadow root menutup dua arah, dan `web_accessible_resources` jadi tidak perlu — permukaan manifest lebih kecil. |
| Field `page_title` **dan** `filename_hint` di protokol | Hanya `filename_hint`; ekstensi yang mengisinya dari `document.title` | Dua field untuk satu keperluan. Satu field = satu aturan sanitasi, satu tes, satu tempat gagal. Kalau nanti butuh judul untuk tampilan (bukan nama berkas), field itu bisa ditambah tanpa merusak yang sekarang. |
| Hint langsung menggantikan nama fallback | Hint **meminjam ekstensi** dari nama turunan URL (`with_extension_from`) | Judul halaman hampir tidak pernah berekstensi, dan berkas video tanpa `.mp4` tidak dikenali pemutar maupun file manager. Tanpa ini hasilnya terasa seperti bug walau isinya benar. |
| `probe` diberi parameter, lalu hint diterapkan di dalamnya | `probe` dipecah: kerja HEAD/GET pindah ke `probe_headers` privat, `probe` jadi pembungkus tipis | `probe_headers` punya empat jalur `return Ok(...)`. Menerapkan hint di masing-masingnya adalah cara pasti untuk melupakan salah satunya; satu tempat keluar tidak bisa lupa. |
| Pemeriksaan CI ditambah per berkas JS | `tests/extension_files_check.sh` (glob) + `tests/extension_logic_test.js` | Daftar eksplisit di CI adalah alasan `content.js` bisa lolos tanpa pernah diperiksa sintaksnya. Glob menutup itu permanen, sekaligus menjaga dua manifest yang dirawat tangan tidak melenceng. |

Satu hal yang **bertambah** dari rencana: klik ikon toolbar jadi jalur cadangan
(`chrome.tabs.sendMessage`), untuk player yang tombolnya tertutup elemen
halaman. Batasannya dicatat jujur di kode dan README — tanpa `frameId`, frame
yang menjawab lebih dulu yang menang, jadi untuk video di dalam iframe tombol
overlay tetap jalur yang benar.

Yang **tidak** berubah dari rencana: tidak ada dependensi baru, tidak ada
perubahan skema DB, hint tidak pernah jadi nama otoritatif, dan cookie tetap
hanya di memori.

---

## 5. Fase 2 — sniffing stream HLS/DASH (sedang)

**Masalahnya:** situs besar tidak menaruh URL di `video.src`. Mereka memakai
Media Source Extensions — `video.src` bernilai `blob:https://…` dan data
sebenarnya datang sebagai segmen kecil. URL blob tidak bisa diunduh dari luar
browser, jadi satu-satunya jalan adalah **mengamati lalu lintas jaringannya**.

### 5.1 API yang dipakai

```js
chrome.webRequest.onResponseStarted.addListener(onResponse, {
    urls: ["<all_urls>"],
    types: ["media", "xmlhttprequest", "other"]
}, ["responseHeaders"]);
```

- Di MV3, `webRequest` **observasional tersedia** untuk ekstensi biasa; yang
  tidak tersedia adalah `webRequestBlocking`. Kita memang tidak perlu memblokir
  apa pun, jadi ini bukan hambatan.
- Permission baru: `"webRequest"` di `permissions` (MV3) — **ini yang memicu
  peringatan permission baru di browser**. README sudah punya pola menjelaskan
  hal semacam ini ke user (bagian *Cookie* menjelaskan mengapa `cookies` +
  `<all_urls>` diminta); penjelasan yang sama perlu ditambah di sini.
- `details.tabId`, `details.frameId`, `details.initiator`, dan `responseHeaders`
  memberi semua yang dibutuhkan untuk mengaitkan stream ke tab.

### 5.2 Klasifikasi

| Sinyal | Kelas |
| --- | --- |
| `Content-Type: application/vnd.apple.mpegurl` / `application/x-mpegurl`, atau path `.m3u8` | **HLS** |
| `Content-Type: application/dash+xml`, atau path `.mpd` | **DASH** |
| `Content-Type: video/mp2t`, path `.ts`/`.m4s` | segmen (bukan manifest — jangan ditawari sebagai unduhan) |
| `Content-Type: video/mp4`, `video/webm` | progresif (jalur Fase 1) |

Dua hal yang perlu perhatian khusus:

1. **Membedakan master playlist dan media playlist.** `webRequest` tidak bisa
   membaca body respons. Jadi setelah manifest terdeteksi, background harus
   melakukan `fetch()` sendiri (dengan cookie origin itu) lalu memeriksa apakah
   isinya mengandung `#EXT-X-STREAM-INF`. Kalau ya → master, tawarkan pilihan
   kualitas dari `RESOLUTION=`/`BANDWIDTH=`; kalau tidak → media playlist,
   langsung bisa dipakai.
2. **Umur service worker MV3.** Worker bisa dimatikan browser kapan pun, jadi
   peta "stream terdeteksi per tab" tidak boleh hanya hidup di variabel modul.
   Simpan di `chrome.storage.session`, dan bersihkan pada
   `webNavigation.onCompleted` / `chrome.tabs.onRemoved`. Tanpa ini daftar
   kualitas jadi basi antar-halaman dan tumbuh tak terbatas.

### 5.3 Batas Fase 2

Fase 2 **berhenti di deteksi dan pelaporan**. Keluarannya:

- badge + popup berisi daftar stream yang terdeteksi di tab aktif, dengan
  pilihan kualitas, dan tombol "Kirim ke DLM";
- untuk HLS, URL media playlist yang dikirim — yang baru bisa *dieksekusi* DLM
  setelah Fase 3 ada.

Supaya tidak menyesatkan user, kalau Fase 3 belum ada, popup harus berkata terus
terang: *"stream terdeteksi — pengunduhan stream belum didukung di versi ini"*.
Mengirim URL `.m3u8` ke DLM 0.12 apa adanya akan menghasilkan berkas teks
berisi playlist, dan itu jauh lebih buruk daripada tidak menawarkan apa-apa.
Jadi: **Fase 2 dan Fase 3 sebaiknya dirilis bersamaan, atau Fase 2 menandai
stream sebagai "terdeteksi saja".**

### 5.4 Beban kerja Fase 2

| Item | Perkiraan |
| --- | --- |
| `sniffer.js` (listener + klasifikasi + storage.session) | 250–350 baris |
| `popup.html` + `popup.js` (daftar stream & kualitas) | 200–300 baris |
| manifest (permission `webRequest`, `storage`, `action.default_popup`) | kecil |
| Rust | **nol** |

Estimasi: **2–4 hari kerja.**

### 5.5 Penyimpangan dari rencana saat implementasi

M2 sudah dikerjakan. Ukurannya: `sniffer.js` **919 baris** (perkiraan §5.4:
250–350) dan `popup.html` + `popup.js` **771 baris** (perkiraan: 200–300),
dengan **nol baris Rust** sesuai perkiraan. Melesetnya bukan karena listener
`webRequest`-nya besar — itu cuma beberapa puluh baris — melainkan karena dua
parser (playlist HLS dan ringkasan MPD), semua batas state, dan pemulihan dari
`storage.session` ikut hidup di berkas yang sama. Rencananya mengira "deteksi"
berarti mengenali URL; yang ternyata dibutuhkan adalah mengenali URL **lalu
membaca isinya**, karena tanpa itu panel tidak bisa membedakan VOD dari live
atau stream biasa dari yang ber-DRM.

Yang berubah dari rencana:

| Rencana | Yang dikerjakan | Alasan |
| --- | --- | --- |
| `types: ["media", "xmlhttprequest", "other"]` + bersihkan state pada `webNavigation.onCompleted` | `types` ditambah `"main_frame"`, dan navigasi utama itulah yang membersihkan state tab. `webNavigation` tidak dipakai | Sinyal "halaman berganti" sudah tersedia gratis di `onResponseStarted`; memakai `webNavigation` berarti menambah satu permission lagi untuk informasi yang sama. |
| Popup berisi daftar stream **dan tombol "Kirim ke DLM"** | Panel melaporkan + menyalin URL manifest, tanpa tombol kirim untuk stream | §5.3 sendiri sudah memberi pilihan ini: selama Fase 3 belum ada, mengirim `.m3u8` hanya menyimpan berkas teks berisi playlist. Tombol kirim tetap ada, tapi hanya untuk video berkas langsung. |
| Popup sebagai berkas baru, jalur toolbar M1 tidak disebut | `default_popup` dipasang dan handler `action.onClicked` **dihapus**; kemampuan "kirim video tab aktif" pindah ke tombol di panel | Sesudah `default_popup` ada, browser tidak pernah memicu `onClicked` lagi — mempertahankannya berarti meninggalkan satu jalur mati yang terlihat hidup. Di panel, user juga melihat dulu apa yang akan dikirim. |
| Panel mendaftar **stream** saja | Panel mendaftar semua media yang terlihat di jaringan, dan berkas biasa (`video/mp4`, `audio/mpeg`) justru **diberi tombol kirim** | §5.3 hanya memikirkan manifest. Padahal respons `video/mp4` di jaringan adalah jalur Fase 1 yang sudah didukung penuh, dan inilah satu-satunya cara mengirim video yang tombol overlay-nya tertutup elemen halaman atau yang berada di dalam iframe — tanpa perlu menebak dari DOM. Konsekuensinya catatan "belum didukung" dipasang per jenis, bukan di atas seluruh daftar, dan tombol kirim pada berkas biasa ikut disembunyikan kalau jumlahnya lebih dari 4 dalam satu tab — segmen DASH dikirim sebagai `video/mp4` dan sering tanpa ekstensi, jadi yang datang berbondong hampir pasti potongan stream, bukan video utuh. |
| `fetch()` manifest untuk membedakan master vs media | Tetap, tapi ditambah batas 512 KB yang dijaga **selama** body dibaca, timeout 8 detik, dan URL relatif diselesaikan terhadap `response.url` | `fetch` tanpa batas adalah cara satu URL nakal memaksa alokasi tak terbatas — alasan yang sama dengan `BufReader::take` di `src/server.rs`. Dan sesudah redirect, URI relatif di dalam manifest harus diselesaikan terhadap lokasi manifest final, bukan URL asal. |
| Tabel klasifikasi §5.2: `video/mp2t`/`.ts`/`.m4s` = segmen, `video/mp4` = progresif | Segmen diperiksa **sebelum** aturan `video/*`, plus penyaring Content-Type non-media sebelum tebakan ekstensi | `video/mp2t` juga diawali `video/`, jadi aturan "progresif" yang diletakkan lebih dulu menamai tiap segmen sebagai berkas tersendiri: panel penuh "video" dan hitung segmennya nol. Ini bug nyata yang ketahuan dari tes, bukan dari membaca kode. `.ts` juga ekstensi TypeScript, dan `application/dash+xml` mengandung "xml" — dua arah jebakan yang saling meniadakan. |
| DASH: cukup terdeteksi sebagai `.mpd` | Ditambah ringkasan MPD dangkal (static/dynamic, jumlah `Representation`, `SegmentTemplate`, `ContentProtection`, durasi ISO 8601) tanpa parser XML | Menandai kemungkinan DRM dan membedakan live/VOD lebih berguna bagi user daripada struktur lengkapnya. `DOMParser` tidak tersedia di service worker MV3, dan detail yang lebih dalam baru terpakai di Fase 3 (yang praktis selalu butuh ffmpeg untuk DASH). |
| "Simpan di `chrome.storage.session`" tanpa angka | Batas eksplisit: 20 stream per tab, 40 tab, 24 variant per master; segmen **dihitung**, tidak disimpan; badge hanya diperbarui saat jumlah stream berubah | §5.2 menyebut "tumbuh tak terbatas" sebagai risiko tanpa menyebut angkanya. Satu film berisi ribuan segmen: menyimpan URL-nya tidak berguna, dan memperbarui badge untuk tiap segmen hanya membebani browser tanpa mengubah apa pun yang terlihat. |
| §10 merencanakan tes manual untuk Fase 2 | Ditambah `tests/sniffer_logic_test.js` (256 assertion) + langkah CI baru, termasuk uji berpasangan dengan kalimat yang ditampilkan `popup.js` | Deteksi tidak punya compiler yang menolaknya. Salah urutan di `classify` atau salah baca master/media playlist baru ketahuan saat user melihat panel yang isinya keliru — dan itu persis kelas bug yang lolos review kode. Tesnya juga mengunci dua kebijakan: `storage.local` tidak pernah disentuh, dan tidak ada kata "cookie" yang ikut tertulis ke session. |
| Tidak direncanakan | `tests/extension_files_check.sh` kini membaca target `importScripts()` dari service worker MV3, memeriksa keberadaan `default_popup`, dan melarang `innerHTML` di `popup.js` | MV3 hanya boleh menyebut satu berkas di manifest, jadi paritas Chrome/Firefox tidak bisa diperiksa dari manifest saja. Dan panel merender URL + judul dari lalu lintas jaringan: menyisipkannya sebagai HTML berarti memberi halaman jalan menyuntik markup ke dokumen ekstensi. |

Yang **tidak** berubah dari rencana: tidak ada dependensi baru, **nol baris
Rust**, tidak ada perubahan skema DB maupun config, `webRequest` tetap
observasional (tidak ada `webRequestBlocking`, tidak ada request yang ditahan),
cookie tidak pernah ditulis ke disk atau ke log, dan deteksi tidak pernah
memicu unduhan dengan sendirinya.

---

## 6. Fase 3 — mengunduh & menggabung stream (berat)

Ini bagian yang membuat pekerjaan melompat kelas. Ada dua strategi, dan
**keputusannya masih terbuka** (ditunda atas permintaan — lihat §14).

### 6.1 Opsi A — delegasikan ke `ffmpeg`

DLM mengunduh manifest, memilih variant, lalu menjalankan:

```sh
ffmpeg -headers "Referer: …\r\nUser-Agent: …\r\n" -cookies "…" \
       -i "<media-playlist-url>" -c copy "<keluaran>.mp4"
```

| Aspek | Penilaian |
| --- | --- |
| Jumlah kode | Sedikit (spawn proses + parse stderr) |
| Keandalan format | Tinggi — ffmpeg menangani AES-128, fMP4, discontinuity, DASH |
| Progress | Bisa: parse `time=00:00:12.34` dari stderr, dibandingkan dengan total durasi dari jumlah `#EXTINF` |
| Resume | **Tidak ada.** Gagal di segmen 800/900 → ulang dari nol |
| Multi-chunk / rate limiter DLM | Tidak berlaku (`RateLimiter` di `src/download.rs:762` tidak bisa dipakai) |
| Dependensi | `ffmpeg` jadi dependensi runtime opsional baru |

**Masalah keamanan yang wajib diselesaikan lebih dulu (khusus Opsi A).**
Argumen proses terlihat oleh semua user lokal lewat `/proc/<pid>/cmdline`
(mode 0444). Menaruh cookie sesi di argv berarti **membocorkan sesi login user
ke user lain di mesin yang sama** — dan itu bertentangan langsung dengan sikap
repo ini yang sudah menolak menulis cookie ke disk maupun ke log. Tiga jalan
keluar, dari yang paling disarankan:

1. **Proxy lokal penyuntik header (disarankan).** DLM sudah punya server socket
   (`src/server.rs:79`) dan pola bind ke direktori milik user. Tambahkan listener
   HTTP loopback berumur pendek yang meneruskan request ke origin dan menyuntik
   `Cookie`/`Referer` dari memori. Yang diberikan ke ffmpeg lalu URL
   `http://127.0.0.1:<port>/…` tanpa rahasia apa pun. Cookie tetap tidak pernah
   meninggalkan proses DLM.
2. **Environment variable.** `/proc/<pid>/environ` hanya bisa dibaca pemilik
   proses, jadi ini jauh lebih baik daripada argv — tapi masih terlihat oleh
   proses lain milik user yang sama, dan butuh wrapper shell untuk ekspansinya.
3. **argv apa adanya** — hanya boleh kalau didokumentasikan sebagai pengecualian
   eksplisit dan dibatasi pada mesin single-user. Tidak disarankan.

Opsi A juga tetap menyisakan pekerjaan: manajemen siklus hidup proses anak
(batalkan saat user menekan `d`/`q` — sekarang DLM memakai `CancellationToken`),
parsing progress, dan penanganan ffmpeg yang tidak terpasang.

### 6.2 Opsi B — engine segmen asli di Rust

Modul baru `src/stream.rs`:

```
fetch manifest → parse M3U8 → daftar segmen
    → unduh segmen paralel (pakai ulang RateLimiter + is_transient_error)
    → tulis ke direktori part (pola part_file_path)
    → rangkai → (opsional) remux ke .mp4
```

Yang cocok dengan arsitektur yang sudah ada:

- `RateLimiter` (`src/download.rs:762`) dan `is_transient_error`
  (`src/download.rs:1150`) bisa dipakai ulang apa adanya.
- Pola "tulis part → verifikasi → gabung ke berkas sementara → rename di akhir"
  (`merge_chunks`, `src/download.rs:1043`) sudah persis seperti yang dibutuhkan
  untuk resume level-segmen: segmen yang sudah ada tidak diunduh ulang.
- `CancellationToken` sudah dipakai di semua jalur unduh.

Yang tidak cocok / mahal:

| Masalah | Detail |
| --- | --- |
| `#EXT-X-KEY:METHOD=AES-128` | Butuh dekripsi AES-128-CBC → crate `aes`+`cbc` (dependensi baru) atau shell out ke `openssl`. IV bisa eksplisit atau diturunkan dari nomor urut segmen. **Dikerjakan di M4 (`0.18.0`) tanpa keduanya** — lihat §6.5. |
| fMP4 (`.m4s`) | Ada `#EXT-X-MAP` (init segment) yang wajib ditulis lebih dulu; kalau tidak, hasilnya tidak bisa diputar. |
| `#EXT-X-DISCONTINUITY` | Penanda bahwa parameter stream berubah — aman untuk concat TS, bermasalah untuk muxing. |
| `#EXT-X-BYTERANGE` | Satu URL bisa dipakai beberapa segmen dengan offset — perlu dukungan Range. |
| Hasil akhir | Concat **MPEG-TS bisa dilakukan tanpa ffmpeg** (cukup sambungkan byte — itu sebabnya HLS memakai TS), tapi hasilnya `.ts`, bukan `.mp4`. Bisa diputar di VLC/mpv; untuk `.mp4` tetap butuh remux → ffmpeg lagi. |
| DASH | Jauh lebih rumit: XML, `SegmentTemplate` dengan `$Number$`/`$Time$`, video dan audio sebagai track terpisah yang **wajib** di-mux. |

### 6.3 Rekomendasi scoping Fase 3

> **Digugurkan oleh keputusan owner (2026-11-28): Fase 3 dikerjakan sebagai
> Opsi B murni.** Rekomendasi hybrid di bawah tetap dibiarkan terbaca sebagai
> catatan alasan, tapi tidak diikuti: tidak ada `ffmpeg` di runtime, tidak ada
> `optdepends` di PKGBUILD, dan tidak ada remux opsional. Konsekuensinya
> diterima secara sadar — keluarannya `.ts` (atau `.mp4` untuk fMP4), bukan
> hasil remux ke MP4 progressive.

- **Kerjakan HLS dulu. Tunda DASH.** DASH hampir selalu butuh ffmpeg untuk
  menggabung audio+video, jadi manfaat engine native-nya sebagian besar hilang.
- **Kalau Opsi B dipilih, tetap sediakan remux ffmpeg opsional** supaya hasilnya
  `.mp4`; tanpa itu, keluaran `.ts` akan terasa seperti bug bagi user biasa.
- **Hybrid paling pragmatis:** engine segmen asli (Opsi B) untuk mengunduh —
  supaya dapat progress, resume, dan rate limit khas DLM — lalu satu panggilan
  ffmpeg di akhir untuk remux. Ini mempertahankan identitas DLM sekaligus tidak
  menulis parser container sendiri.

### 6.4 Beban kerja Fase 3

| Item | Opsi A | Opsi B (hybrid) |
| --- | --- | --- |
| Parser M3U8 + tes fixture | — | 300–450 baris |
| Downloader segmen + resume | — | 400–600 baris |
| Dekripsi AES-128 | — | 100–150 baris + 2 crate baru (kenyataannya `0.18.0`: 763 baris di `src/aes.rs` — 400 baris di luar `mod tests` + 363 baris tes — dan nol crate) |
| Integrasi ffmpeg (spawn, progress, cancel) | 250–350 baris | 120–180 baris |
| Proxy loopback penyuntik header | 200–300 baris | 200–300 baris (kalau cookie dibutuhkan ffmpeg) |
| Migrasi DB + status TUI | ~100 baris | ~200 baris |
| **Perkiraan waktu** | **4–6 hari** | **2–3 minggu** |

### 6.5 Pelaksanaan M3 (0.14.0) — keputusan dan penyimpangan

Dikerjakan sebagai **Opsi B murni** (§6.3 digugurkan). Yang menyimpang dari
tabel §6.2 dan §6.4:

| Rencana | Pelaksanaan | Alasan |
| --- | --- | --- |
| Dekripsi AES-128 (100–150 baris + 2 crate) | **Awalnya ditunda, lalu dikerjakan di M4 (`0.18.0`) tanpa crate apa pun**: `src/aes.rs` menulis AES-128 lengkap (ekspansi kunci, ronde maju untuk round-trip tes, ronde inversi untuk produksi) plus CBC dan pemeriksaan PKCS#7; dekripsinya mengalir di dalam `fetch_segment_once`, dan kuncinya diunduh sekali per URI sebelum jendela paralel dibuka. `SAMPLE-AES` tetap ditolak. | `aes`/`cbc` tetap tidak bisa ditambah offline (sandbox tanpa crates.io, CI memakai `--locked`), dan shell out ke `openssl` melanggar Opsi B murni sekaligus mengembalikan masalah argv §6.1 — URI kunci dan cookie akan terbaca user lokal lain lewat `/proc/<pid>/cmdline`. Menolak selamanya berarti menolak stream yang kuncinya justru tersedia di playlist, jadi yang dikerjakan adalah menulis sendiri. Pelengkapnya di bawah tabel ini. |
| DASH | **Ditunda**, ditolak di probe dengan pesan | Sesuai §6.3: video+audio terpisah wajib di-mux, dan muxer MP4 sendiri jauh di luar cakupan satu milestone. |
| `install.sh` / PKGBUILD `optdepends` | **Tidak disentuh** | Konsekuensi langsung Opsi B murni: tidak ada dependensi runtime baru. |
| `src/config.rs` bagian `[video]` | **Tidak disentuh** | Tidak ada yang perlu dikonfigurasi user: kualitas dipilih otomatis dan `stream_backend` tidak masuk akal lagi tanpa ffmpeg. Ditunda sampai pemilih kualitas ada. |
| Proxy loopback penyuntik header (200–300 baris) | **Tidak diperlukan** | Tidak ada proses anak, jadi tidak ada argv yang bisa dibaca user lokal lain lewat `/proc/<pid>/cmdline`. |
| Unduhan segmen paralel | **Sekuensial dulu di Fase 3; jendelanya dipasang di M4 (`0.17.0`)** | Alasan menundanya terbukti benar, dan itu sebabnya pengerjaannya murah: yang membuat paralel aman sudah ada lebih dulu — part file per segmen yang dinamai dari indeksnya (tidak mungkin dua penulis untuk satu berkas), rename hanya sesudah isinya utuh dan di-fsync, `RateLimiter` global, dan penggabungan yang membaca menurut urutan playlist. `0.17.0` hanya menambah penjadwalannya (`buffer_unordered` selebar `num_chunks`), tanpa mengubah format berkas di disk maupun satu pun jaminan di atas. |
| `#EXT-X-BYTERANGE` | **Koreksi: baris ini awalnya ditulis "ditolak", dan itu keliru.** Parser 0.14.0 mengabaikan tag-nya sama sekali (masuk lengan `_ => {}`), jadi playlist yang memotong satu berkas besar menjadi banyak segmen mengunduh berkas itu UTUH sekali per segmen lalu menggabungnya — persis "berkas rusak" yang ingin dihindari, hanya tanpa pesannya. Diperbaiki di M4 (`0.15.0`): rentang di-parse (termasuk bentuk tanpa offset dan `BYTERANGE=` di dalam `#EXT-X-MAP`), segmen diambil dengan header `Range`, dan server yang mengabaikan Range ditolak karena 200 berisi seluruh berkas bukan segmen itu. | Pelajaran yang lebih umum daripada kasusnya: "ditolak dengan pesan" dan "diabaikan diam-diam" adalah dua hal berbeda, dan hanya yang pertama bisa diverifikasi dari tes. Setiap tag yang tidak dipahami parser sebaiknya dihitung dan dilaporkan di `describe()`, bukan hilang. |
| Live stream | **Snapshot** segmen yang terdaftar saat unduhan dimulai, dicatat di log | Mengekor live tanpa batas bukan yang diminta user saat menekan unduh, dan 100% yang tidak pernah datang lebih membingungkan. |
| Pemilih kualitas di TUI | **Belum ada**: peringkat otomatis memakai `AVERAGE-BANDWIDTH` (kalau seluruh variant menyatakannya), fallback `BANDWIDTH`, seri dipecah tinggi gambar. Seluruh tangga kualitas **dan** yang terpilih dicatat di log | Satu unduhan = satu berkas, jadi pilihan interaktif menyusul (§14). Yang dikerjakan sekarang adalah bagian yang bisa dikerjakan tanpa UI: memilih dengan dasar yang benar dan *mengatakannya* — lihat catatan di bawah tabel ini. |

Yang ternyata **lebih murah** dari perkiraan §6.4: parser M3U8 (~350 baris
termasuk ~40 tes) dan engine segmen (~400 baris termasuk tes end-to-end terhadap
server HTTP lokal). Yang lebih mahal: bagian "berkata tidak" — setiap kombinasi
yang tidak didukung (DASH, metode kunci yang tidak bisa dibuka, audio terpisah,
playlist kosong, manifest raksasa, container yang berubah di tengah jalan) butuh
pesan sendiri, karena
pesan yang menyalahkan jaringan membuat user menekan retry untuk sesuatu yang
tidak akan pernah berhasil.

**Soal memilih kualitas.** Rencana §6.2 hanya menulis "parse M3U8 → daftar
segmen"; pemilihan variant ternyata keputusan yang perlu alasan tertulis, karena
angkanya tidak berarti hal yang sama di setiap playlist:

- `BANDWIDTH` adalah laju **puncak** yang dijamin encoder. Encoder VBR menaruh
  puncak tinggi justru pada variant berkualitas rendah (scene kompleks sebentar
  saja sudah cukup), jadi mengurutkan lewat puncak bisa memilih 720p @ puncak
  7 Mbps di atas 1080p @ puncak 5 Mbps — user mendapat berkas lebih besar untuk
  gambar lebih kecil, tanpa satu pesan pun yang menjelaskannya.
- `AVERAGE-BANDWIDTH` adalah perkiraan laju sesungguhnya, jadi itu yang dipakai
  `pick_variant` **kalau seluruh variant menyatakannya**. Kalau sebagian tidak
  menyatakannya, seluruh peringkat kembali ke `BANDWIDTH`: mencampur puncak dan
  rata-rata dalam satu perbandingan tidak adil, dan `BANDWIDTH` wajib ada di
  setiap `#EXT-X-STREAM-INF` sedangkan `AVERAGE-BANDWIDTH` opsional.
- Seri dipecah `RESOLUTION`, bukan urutan di playlist. Master playlist kadang
  memuat dua entri ber-bitrate sama (profil codec berbeda, atau sisa encoding
  lama), dan tanpa pemecah seri yang terpilih adalah yang kebetulan muncul
  terakhir — pilihan yang tidak bisa dijelaskan ke user.

Log-nya yang bicara lebih dulu. Satu baris `MasterPlaylist::describe()` memuat
seluruh tangga kualitas (tinggi lebih dulu, codec hanya untuk yang terpilih
supaya barisnya tidak terpotong batas log) diakhiri `dipilih …`, dan dicatat
**sebelum** playlist variant diambil: kalau URL variant itu mati atau butuh
cookie lain, user tetap bisa melihat pilihan mana yang sedang dicoba.

Sejak `0.16.0` (M4 butir 4b) pemilih interaktifnya ada, dan bentuknya adalah
**batas bitrate**, bukan indeks atau URL variant:

- Panel browser sudah memuat tangga kualitas untuk ringkasan manifest, jadi
  `<select>` di kartu stream tidak memerlukan request tambahan maupun state
  baru; pilihan default-nya "Otomatis" yang berarti **tidak ada key
  `max_bandwidth` sama sekali** di payload.
- Indeks variant ditolak sebagai bentuk protokol: panel dan DLM membaca
  playlist yang sama tapi pada waktu yang berbeda, dan master playlist bisa
  berubah di antara keduanya (token diperbarui, kualitas ditambah). Batas
  bitrate tetap berarti hal yang sama walau daftarnya bergeser, dan tidak
  pernah gagal — kalau batasnya di bawah semua variant, `pick_variant`
  mengambil yang terkecil, bukan menolak unduhan.
- Batasnya dibandingkan dengan dasar yang sama seperti peringkatnya
  (`AVERAGE-BANDWIDTH` bila seluruh variant menyatakannya, §6.5), jadi angka
  yang dilihat user di panel dan angka yang dipakai memilih tidak pernah
  berbeda satuan.
- Kualitas yang terpilih sekarang juga muncul di baris detail TUI
  (`🎬 HLS · 1920x1080 @ 4800 kbps · segmen 12/480 · durasi 48:10`) lewat
  `ManifestSummary::quality`, dan batasnya ikut disebut di baris log master
  (`🎬 HLS master (batas 1500 kbps): …`) supaya "dipilih 640x360" terbaca
  sebagai permintaan user, bukan sebagai kesalahan.

**Soal membuka stream terenkripsi (`0.18.0`, M4 butir 4a).** Rencana §6.2
menawarkan dua jalan — crate `aes`+`cbc`, atau shell out ke `openssl` — dan
keduanya tertutup: CI memakai `--locked` tanpa crates.io, dan shell out
melanggar Opsi B murni (§6.3) sekaligus mengembalikan masalah argv §6.1. Yang
tersisa menulis AES-128-CBC sendiri, dan itu layak dikerjakan karena kunci
segmen HLS justru tersedia di URI yang tertulis di playlist — beda dengan DRM,
yang kuncinya tidak pernah diekspos ke halaman.

- **Yang dibutuhkan hanya satu arah, tapi arah itu INVERSI.** Rencana awalnya
  "setengah AES": dekripsi CBC disusun dari cipher maju,
  `P_i = E_K(C_i) ⊕ C_{i-1}`. Bentuk itu adalah CBC *enkripsi*; dekripsinya
  `P_i = D_K(C_i) ⊕ C_{i-1}` (FIPS-197 §5.3), jadi `InvSubBytes`,
  `InvShiftRows`, `InvMixColumns`, dan tabel inversinya wajib ada. Kekeliruan
  ini tertangkap sebelum satu baris pun masuk repo karena tiap langkah diuji
  silang terhadap pycryptodome lewat transliterasi Python. Cipher maju-nya tetap
  disimpan, tapi hanya `#[cfg(test)]` sebagai pasangan round-trip.
- **Tabelnya dihitung dari definisinya, bukan disalin.** `SBOX`/`INV_SBOX`
  dibangun `const fn` dari inversi di GF(2⁸) dan transformasi afine, lalu
  tesnya membandingkan hasilnya dengan angka terbitan (FIPS-197: `SBOX[0x00]` =
  `0x63`, `[0x53]` = `0xed`, `[0xff]` = `0x16`) dan memeriksa bahwa SBOX-nya
  bijektif serta `INV_SBOX[SBOX[i]] == i`. Menyalin 256 angka hex dari sumber
  lain adalah 256 kesempatan salah ketik yang tidak akan ditemukan dengan
  membaca ulang.
- **Vektor ujinya terbitan resmi, fixture segmennya dari implementasi lain.**
  FIPS-197 Lampiran B, vektor all-zero, dan SP 800-38A F.2.1
  (CBC-AES128.Decrypt) dipakai apa adanya; fixture HLS (kunci ASCII, IV dari
  nomor urut, `#EXT-X-MEDIA-SEQUENCE` yang menggeser IV, rotasi kunci, plaintext
  tepat satu blok, segmen multi-blok, dan satu kontrol negatif kunci salah)
  dibangkitkan pycryptodome dan tiap fixture didekripsi balik sebelum dipakai.
  Tidak ada satu pun tes yang membandingkan `src/aes.rs` dengan keluarannya
  sendiri.
- **Tanpa AES-NI, dan itu tidak mengganggu.** Dekripsi berjalan sambil byte
  segmen tiba dari jaringan, jadi waktu menunggu socket jauh lebih besar
  daripada waktu ronde AES; tabelnya juga dihitung saat kompilasi, sehingga
  biaya runtime-nya hanya beberapa kilobyte data tanpa inisialisasi.
- **Kunci diunduh SEKALI per URI, sebelum jendela paralel dibuka**, dengan
  `Referer` dan cookie halaman yang sama seperti segmennya (URI kunci biasanya
  dijaga perlindungan hotlink yang sama), timeout 30 detik, byte-nya ikut
  dihitung `RateLimiter`, ditolak kalau `Content-Length`-nya di atas 64 KB, dan
  harus tepat 16 byte. Karena jawaban chunked tidak mengumumkan panjangnya,
  batas 64 KB itu ditegakkan sekali lagi sambil body diterima — persis pola
  `fetch_text` untuk manifest. "Sekali per URI" bukan sekadar penghematan:
  server kunci yang memakai nonce sekali pakai bisa membalas kunci BERBEDA untuk
  permintaan kedua, dan segmen yang tadinya benar jadi tidak terbuka. Hanya
  segmen yang belum ada di disk yang butuh kunci, jadi resume tidak menyentuh
  server kunci sama sekali — dan itu justru sering menentukan, karena token
  kunci kedaluwarsa selama jeda unduhan yang panjang. Token pembatalan juga
  diperiksa di tiap URI: playlist dengan rotasi kunci bisa menyebut puluhan URI,
  dan [p] harus menghentikan unduhan saat itu juga, bukan sesudah semuanya
  terambil. Yang dicetak ke log hanya URI kunci yang sudah dipotong, seperti URL
  segmen di ringkasan yang sama — URI kunci rutin membawa token sesi, dan byte
  kuncinya sendiri tidak punya jalur ke log.
- **IV mengikuti RFC 8216 §5.2**: atribut `IV=0x…` menang; kalau tidak disebut,
  dipakai nomor urut segmen (`#EXT-X-MEDIA-SEQUENCE` + posisinya di daftar
  `#EXTINF`) sebagai 16 byte big-endian. Init segment tidak punya nomor urut,
  jadi `#EXT-X-MAP` terenkripsi TANPA `IV` ditolak dengan menyebut RFC 8216
  §4.3.4.4: menebak nol atau nomor segmen pertama sama-sama karangan, dan
  hasilnya berkas yang tidak bisa diputar tanpa pesan yang menjelaskannya.
- **Dekripsi mengalir, bukan menampung.** `SegmentDecryptor` hanya menyimpan
  sisa yang belum genap satu blok (maksimal 15 byte), IV yang sedang berjalan,
  dan SATU blok terakhir yang ditahan sampai aliran selesai karena di situlah
  padding PKCS#7 berada. Jadi memori tidak bergantung pada ukuran segmen maupun
  lebar jendela paralel, dan direktori kerja selalu berisi plaintext — resume
  tidak pernah menggabungkan ciphertext dengan plaintext.
- **Padding rusak = kunci salah = bukan kegagalan sementara.** `strip_pkcs7`
  memeriksa `1..=16` dan bahwa seluruh byte padding-nya sama; kegagalannya
  dilaporkan apa adanya (`kunci atau IV salah untuk segmen ini: byte terakhir
  0x4b, di luar 0x01..0x10`) dan sengaja TIDAK dibungkus `TransientError`,
  karena empat percobaan ulang dengan kunci yang sama hanya menunda satu-satunya
  informasi yang dibutuhkan user.
- **`SAMPLE-AES` tetap ditolak, dan sekarang alasannya bisa disebut.**
  `ManifestSummary.unsupported_key` memuat deskripsi metode pertama yang tidak
  bisa dibuka, jadi pesannya berbunyi "playlist terenkripsi dengan SAMPLE-AES;
  yang bisa dibuka DLM sendiri hanya AES-128 (#EXT-X-KEY:METHOD=AES-128)".
  `encrypted: bool` tidak cukup untuk itu: AES-128 juga "terenkripsi" tapi bisa
  diunduh, dan satu boolean tidak bisa membedakan keduanya. `popup.js` menyaring
  metode dengan aturan yang sama persis (`unsupportedKeyMethods`), karena tombol
  di panel menjanjikan apa yang akan dilakukan DLM.

---

## 7. Protokol socket & keamanan

Protokolnya tidak berubah bentuk: tetap **1 baris JSON masuk → 1 baris JSON
keluar** (`src/server.rs:171`). Yang bertambah hanya key opsional, jadi
`dlm-host.py` lama tetap jalan dengan DLM baru dan sebaliknya.

### 7.1 Bentuk pesan

Request:

```json
{
  "url": "https://cdn.example.com/video.mp4?token=…",
  "referer": "https://example.com/halaman",
  "cookie": "sess=…",
  "filename_hint": "Judul Video dari Halaman",
  "max_bandwidth": 1500000
}
```

| Field | Status |
| --- | --- |
| `url`, `referer`, `cookie` | ada sejak sebelum dokumen ini |
| `filename_hint` | **ada sejak `0.12.0`** (M1) |
| `max_bandwidth` | **ada sejak `0.16.0`** (M4 butir 4b) — bit/detik, opsional; tidak ada key berarti kualitas terbaik |
| `page_title` | **dibatalkan** — satu keperluan cukup satu field; lihat §4.6 |
| `kind` (`file` / `hls` / `dash`) | usulan Fase 3, **tidak pernah ada** — DLM mengenali jenis dari jawaban server |
| `duration_secs` | usulan Fase 3, **tidak pernah ada** — dihitung sendiri dari playlist |

Respons tidak berubah: `{"status":"ok"}` atau `{"status":"error","msg":"…"}`.
Batas `filename_hint` adalah `MAX_HINT_LEN = 256` **byte** di
`src/download.rs`, dicerminkan `MAX_HINT` di `browser/dlm-host.py` dan di
`background.js` — ketiganya dihitung dalam byte UTF-8, bukan jumlah karakter.

`max_bandwidth` diperlakukan dengan pola yang sama: `MAX_BANDWIDTH_LIMIT =
2_000_000_000` bit/detik di `src/server.rs`, dicerminkan `MAX_BANDWIDTH` di
`browser/dlm-host.py` dan `background.js`. Nilainya bukan string jadi tidak ada
permukaan injeksi baru, tapi aturannya tetap harus sama di tiga tempat — kalau
host meloloskan angka yang ditolak DLM, user melihat pilihannya "terkirim" lalu
diabaikan tanpa pesan. Di SETIAP lapisan nilai yang tidak masuk akal (0,
negatif, pecahan, di atas batas) DIBUANG, bukan membuat request ditolak:
kehilangan batas kualitas berarti user dapat kualitas terbaik, sedangkan
menolak request berarti user tidak dapat apa-apa.

### 7.2 Setiap field baru adalah permukaan injeksi baru

Ini bagian yang paling penting untuk tidak diremehkan, karena protokolnya
line-based:

| Ancaman | Mitigasi | Preseden di repo |
| --- | --- | --- |
| CR/LF di field → memecah satu request jadi dua (menyelundupkan URL lain ke antrian) | Tolak karakter `< 0x20` dan `0x7F` **sebelum** `strip()` | `clean_cookie` di `browser/dlm-host.py`; `Cookie::for_url` di `src/download.rs:71` |
| Path traversal dari nama berkas halaman (`../../.bashrc`) | Pakai ulang `sanitize_filename` (`src/download.rs:1443`) yang sudah mengambil leaf lewat `rsplit(['/', '\\'])`; tambah penolakan nama kosong / titik-saja (`""`, `"."`, `".."`) | `sanitize_filename` sudah dipakai untuk `Content-Disposition` |
| Field raksasa → alokasi berlebihan | Batas panjang eksplisit, mis. `MAX_HINT = 256`, `MAX_TITLE = 512` (byte), sejajar `MAX_URL = 8_192` / `MAX_REFERER = 8_192` (`src/server.rs:17-20`) | `MAX_LINE`, `take()` di `serve_with` |
| Parser substring yang bisa dipalsukan | Sudah aman: `parse_request` memakai `serde_json`, bukan pencarian substring `"url"` (lihat komentar `src/server.rs:221-226` dan tes `rejects_injection_via_fake_url_substring`) | pertahankan |
| Cookie bocor ke host lain setelah redirect | Sudah aman: `Cookie::applies_to` mengikat ke origin asal | jangan dilonggarkan untuk segmen HLS — **setiap segmen harus lewat pemeriksaan yang sama**, dan URL segmen di playlist bisa saja menunjuk host lain |
| Cookie bocor ke proses eksternal (ffmpeg) | Proxy loopback penyuntik header (§6.1) | sikap "cookie hanya di memori" |

Baris terakhir itu perlu ditegaskan: pada Fase 3, URL segmen datang **dari isi
playlist yang dikendalikan server**, bukan dari user. Playlist bisa menyuruh
client mengambil segmen (atau `#EXT-X-KEY`) dari host mana pun. Kalau cookie
dipasang tanpa pemeriksaan `applies_to` per-segmen, fitur ini menjadi cara baru
mengirim sesi login user ke pihak ketiga — persis kebocoran yang sudah ditutup
oleh desain `Cookie` saat ini.

### 7.3 Perubahan `dlm-host.py`

Ikuti pola yang sudah ada: satu fungsi `clean_*` per field, masing-masing
mengembalikan `None` kalau cacat, dan **tidak pernah mencetak isinya**.
`tests/dlm_host_test.py` sudah menguji jalur end-to-end lewat
`tests/mock_dlm_server.py` — kasus uji baru tinggal ditambah di sana.

---

## 8. Database, config, dan TUI

### 8.1 Database (hanya Fase 3)

Pola migrasinya sudah mapan — `MIGRATIONS: [(&str, &str); 2]` di `src/db.rs:36`
berisi pasangan (nama kolom, DDL `ALTER TABLE`), dan ada tes yang memastikan DB
lama (`LEGACY_SCHEMA`, `src/db.rs:277`) ter-upgrade tanpa kehilangan riwayat.

Usulan kolom:

| Kolom | Tipe | Alasan |
| --- | --- | --- |
| `kind` | `TEXT NOT NULL DEFAULT 'file'` | membedakan unduhan berkas biasa dari stream; tanpa ini TUI tidak tahu harus menampilkan "segmen 214/890" atau "48%" |
| `manifest_url` | `TEXT NOT NULL DEFAULT ''` | URL playlist asal, untuk retry dan diagnostik |
| `duration_secs` | `REAL NOT NULL DEFAULT 0` | dasar perhitungan progress saat ukuran total tidak diketahui |

Kalau Opsi B dipilih, tambah satu tabel untuk status per segmen
(`stream_segments(task_id, seq, url, size, state)`) — atau hindari tabel baru
dengan menyimpan segmen sebagai berkas part di direktori sidecar (pola
`part_file_path`), yang lebih sederhana dan tahan crash.

**Yang tidak boleh berubah:** tidak ada kolom cookie, dan tes
`schema_never_stores_cookies` harus tetap lulus tanpa disunting.

Menambah kolom `DEFAULT` lewat `ALTER TABLE` **tidak** termasuk breaking change
menurut aturan versi di README (`README.md:378-400`) selama migrasinya otomatis —
jadi ini tetap MINOR, bukan MAJOR.

### 8.2 Config

`src/config.rs` memakai `#[serde(default = "…")]` per field + `sanitize()` yang
mengoreksi nilai tak masuk akal saat load lalu menyimpannya kembali
(`src/config.rs:145-176`). Usulan seksi baru:

```toml
[video]
detect_enabled = true      # content script aktif
overlay_button = true      # tombol di atas player
min_duration_secs = 10     # saring video hiasan / iklan
min_width_px = 200
stream_backend = "ffmpeg"  # Fase 3: "ffmpeg" | "native"
```

Sisi browser tidak membaca `config.toml` (tidak ada jalur untuk itu), jadi
ambang filter dan saklar on/off lebih wajar disimpan di `chrome.storage.sync`
dan diatur dari popup ekstensi. Alternatifnya: DLM mengirim preferensinya lewat
respons socket — tapi itu menambah bolak-balik dan butuh service worker tetap
hidup. **Rekomendasi: preferensi deteksi hidup di ekstensi; `config.toml` hanya
mengatur perilaku sisi DLM** (`stream_backend`, batas segmen paralel). Ini perlu
ditulis eksplisit di README supaya tidak membingungkan: dua tempat pengaturan
untuk satu fitur.

Catatan sesudah M4 (`0.17.0`): "batas segmen paralel" akhirnya tidak
memerlukan key baru. Lebarnya memakai `num_chunks` yang sudah ada, karena
artinya memang sama — "berapa koneksi paralel untuk SATU unduhan" — dan
`Config::sanitize` sudah meng-clamp-nya `1..=32`. `stream_backend` tetap tidak
ada, dan itu permanen: tanpa ffmpeg hanya ada satu backend.

Catatan: header komentar `config.toml` dibangun di `src/config.rs:176` memakai
`crate::VERSION` — jangan menulis nomor versi manual di template.

### 8.3 TUI

- **Status.** `Status::Merging` sudah ada dan dipakai untuk penggabungan part
  chunk. Untuk Fase 3 tambahkan `Status::Muxing` (atau pakai ulang `Merging`
  dengan label berbeda). Perhatikan `Status::from_db` (`src/app.rs:63-79`):
  status aktif yang tertinggal akibat crash dipetakan ke `Queued` supaya
  auto-resume jalan — status baru **wajib** ikut aturan itu, kalau tidak
  unduhan stream yang terputus akan nyangkut selamanya.
- **Progress stream.** Baris tugas menampilkan `[####------] 214/890 segmen`
  alih-alih persen byte, karena total ukuran stream sering tidak diketahui.
  `DownloadTask.progress()` (`src/app.rs:137`) dan `eta_secs()` perlu jalur
  kedua berbasis jumlah segmen.
- **Penanda jenis.** Ikon/penanda kecil (mis. `🎬`) di depan nama berkas. Lebar
  kolom harus tetap aman — `src/ui.rs` sudah punya `truncate()` yang dipakai di
  log (`src/download.rs:491`); pakai itu, jangan asumsikan lebar tetap.
- **Tombol.** Tidak ada tombol baru yang wajib di Fase 1. Daftar tombol sekarang
  ada di `README.md:153-167`; kalau Fase 3 menambah dialog pemilih kualitas,
  tabel itu wajib diperbarui.

---

## 9. Dependensi & pengemasan

Repo ini sudah punya pola "dependensi runtime opsional, fitur mati anggun kalau
tidak ada" — `wl-paste`, `hyprctl`, daemon notifikasi. `ffmpeg` harus masuk
dengan pola yang sama persis:

| Berkas | Perubahan |
| --- | --- |
| `install.sh:130-145` | tambah blok `if have ffmpeg; then info … else warn "ffmpeg tidak ada: unduh stream HLS nonaktif" fi` |
| `packaging/PKGBUILD:30-36` | tambah `'ffmpeg: unduh & gabung stream video (HLS)'` ke `optdepends` |
| `packaging/make-aur.sh` | **wajib dijalankan ulang** — `.SRCINFO` dibangkitkan dari PKGBUILD, dan `.SRCINFO` yang tidak cocok membuat halaman AUR serta yay/paru menampilkan metadata salah |
| `README.md` | seksi baru "Download video", plus daftar paket di bagian Arch |
| `src/diag.rs` | deteksi `ffmpeg` dilaporkan di log `[l]` / panel info `[i]`, seperti dependensi opsional lain |

Kalau Opsi B dipilih dan crate `aes`/`cbc` ditambahkan, `Cargo.lock` ikut
berubah — CI membangun dengan `--locked`, jadi lockfile wajib di-commit.

---

## 10. Rencana tes & CI

### Rust (unit test di dalam modul, mengikuti pola `mod tests` yang sudah ada)

| Tes | Mengunci apa |
| --- | --- |
| `filename_hint_is_used_only_when_no_content_disposition` | urutan prioritas nama berkas |
| `filename_hint_cannot_escape_download_dir` | `../../` → leaf saja |
| `hint_with_control_characters_is_rejected` | injeksi CR/LF (cermin `cookie_with_control_characters_is_rejected`, `src/server.rs:437`) |
| `oversized_hint_is_dropped_but_the_url_survives` | batas panjang |
| `hint_does_not_make_filename_authoritative_for_ranges` | logika `accept_ranges` di `src/download.rs:242` tidak bergeser |
| `legacy_schema_gains_new_columns` | migrasi DB Fase 3 |
| `m3u8_parser_*` (fixture) | master vs media, `#EXT-X-KEY`, `#EXT-X-MAP`, `#EXT-X-BYTERANGE`, discontinuity |

### Browser / host

- `tests/dlm_host_test.py` + `tests/mock_dlm_server.py`: kasus baru untuk
  `filename_hint` (valid, cacat, kepanjangan, mengandung CR/LF).
- **CI wajib diperbarui**: `.github/workflows/ci.yml:137` saat ini hanya
  menjalankan `node --check browser/extension/background.js`. Setiap berkas JS
  baru (`content.js`, `sniffer.js`, `popup.js`) harus ditambahkan ke daftar itu,
  kalau tidak berkas tersebut tidak pernah diperiksa sintaksnya sama sekali.
- Manifest: tambahkan pemeriksaan bahwa setiap berkas yang dirujuk
  `content_scripts`/`web_accessible_resources` benar-benar ada — pola "berkas
  dirujuk tapi tidak pernah dipasang" sudah dijaga untuk PKGBUILD di
  `ci.yml:162+`, jadi ini konsisten dengan semangat CI yang ada.

### Manual (tidak bisa diotomatiskan)

Daftar periksa yang harus dijalankan sebelum rilis, karena tidak ada test
browser otomatis di repo ini:

- [ ] `<video src="….mp4">` statis → tombol muncul, unduhan masuk antrian
- [ ] player yang sumbernya di-set lewat JS setelah load → tombol tetap muncul
- [ ] video di dalam iframe lintas-origin
- [ ] fullscreen → tombol ikut menempel
- [ ] halaman dengan 5 video → hanya satu tombol, pada video yang terlihat
- [ ] iklan/video pendek → tombol tidak muncul
- [ ] `blob:` (HLS) → tidak ada tombol di Fase 1; terdeteksi di Fase 2
- [ ] Firefox dengan `manifest.firefox.json` → perilaku sama

---

## 11. Versi & changelog

Aturan repo (`README.md:378-417`, dijaga `tests/version_check.sh`): fitur baru =
**MINOR**. Selama `MAJOR` masih `0`, fitur baru tetap menaikkan MINOR.

Checklist rilis Fase 1 (`0.11.0` → `0.12.0`):

1. `version` di `Cargo.toml` — sumber kebenaran.
2. Samakan `Cargo.lock` (`cargo update -p dlm --precise <versi>`); CI pakai
   `--locked`.
3. Samakan `version` di `browser/extension/manifest.json` **dan**
   `manifest.firefox.json` — keduanya diperiksa `tests/version_check.sh:49-61`.
4. Entri `## [0.12.0] - <tanggal>` di `CHANGELOG.md` (format Keep a Changelog:
   `Added`, `Changed`, `Fixed`, `Security`).
5. `bash tests/version_check.sh` → harus lulus.

Catatan untuk dokumen ini sendiri: `version_check.sh` hanya memindai `src/*.rs`,
`install.sh`, dan `packaging/*` untuk literal versi — jadi menyebut nomor versi
di `docs/` aman dan tidak membuat CI merah.

Setiap fase sebaiknya rilis terpisah dengan entri changelog sendiri, bukan satu
rilis besar. Kalau Fase 2 dan Fase 3 digabung (lihat §5.3), gabungkan juga
entrinya.

---

## 12. Urutan kerja

```
M1  Fase 1 — video progresif
    ├─ 1a  manifest + content.js: deteksi <video> (tanpa UI)      → verifikasi lewat log
    ├─ 1b  overlay.css + tombol Shadow DOM + filter gangguan
    ├─ 1c  background.js: onMessage → sendToDLM(+title)
    ├─ 1d  dlm-host.py: clean_filename_hint
    ├─ 1e  Rust: Request.filename_hint → FileInfo → prioritas nama berkas
    ├─ 1f  tes (Rust + Python) + update daftar node --check di CI
    └─ 1g  README + CHANGELOG + bump 0.12.0 + version_check.sh
                                                    └─ RILIS 0.12.0

M2  Fase 2 — sniffing (hanya bila M1 membuktikan kebutuhannya)
    ├─ 2a  sniffer.js: webRequest + klasifikasi + storage.session
    ├─ 2b  fetch manifest untuk bedakan master vs media playlist
    ├─ 2c  popup: daftar stream + pilihan kualitas
    └─ 2d  tandai "terdeteksi saja" kalau Fase 3 belum ada
                                                    └─ RILIS 0.13.0

M3  Fase 3 — HLS  (keputusan: OPSI B MURNI, tanpa ffmpeg)
    ├─ 3a  ✔ putuskan strategi — Opsi B murni; masalah kebocoran cookie §6.1
    │        gugur dengan sendirinya karena tidak ada proses anak
    ├─ 3b  ✔ src/stream.rs: pengenalan + parser M3U8 + pemilihan kualitas + tes
    ├─ 3c  ✔ engine segmen di src/download.rs (probe manifest, part file per
    │        segmen, retry, concat ke .ts/.mp4) + tes end-to-end server lokal
    ├─ 3d  ✔ migrasi DB (kind, manifest_url, duration_secs) + update_stream
    ├─ 3e  ✔ TUI: event StreamProgress + baris detail segmen/durasi
    ├─ 3f  —  install.sh / PKGBUILD optdepends TIDAK disentuh (tidak ada
    │        dependensi runtime baru); make-aur.sh tidak perlu dijalankan
    ├─ 3g  ✔ README (§Unduh stream HLS) + CHANGELOG + bump 0.14.0
    └─ 3h  ✔ panel browser: manifest HLS boleh dikirim (DASH & terenkripsi
             tidak) + judul halaman sebagai filename_hint
                                                    └─ RILIS 0.14.0

M4  — sisa yang sadar ditunda di §6.5
    ├─ 4a  ✔ dekripsi AES-128 — src/aes.rs ditulis sendiri (crate      RILIS 0.18.0
    │      tidak bisa ditambah offline); kunci diambil sekali per URI, dekripsi
    │      mengalir di dalam fetch_segment_once, SAMPLE-AES tetap ditolak
    ├─ 4b  ✔ pemilih kualitas — batas bitrate dari panel sampai ke     RILIS 0.16.0
    │      pick_variant, kualitas terpilih tampil di baris detail TUI
    ├─ 4c  ✔ #EXT-X-BYTERANGE — satu URL, banyak segmen ber-offset     RILIS 0.15.0
    ├─ 4d  ✔ jendela paralel per segmen — selebar `num_chunks`,        RILIS 0.17.0
    │      urutan penggabungan tetap urutan playlist, bukan urutan selesai
    └─ 4e  DASH — hanya masuk akal kalau muxer MP4 sendiri ditulis
```

---

## 13. Risiko & mitigasi

| Risiko | Dampak | Mitigasi |
| --- | --- | --- |
| **Cookie bocor ke proses ffmpeg lewat argv** | Kebocoran sesi login ke user lokal lain | Proxy loopback penyuntik header (§6.1) — jangan pernah taruh cookie di argv |
| **Playlist menyuruh ambil segmen dari host lain** | Cookie terkirim ke pihak ketiga | `Cookie::applies_to` dipanggil **per segmen**, bukan sekali per unduhan |
| Nama berkas dari halaman mengandung traversal | Berkas ditulis di luar `download_dir` | Pakai ulang `sanitize_filename` + tes khusus |
| Field baru memecah protokol line-based | Request palsu masuk antrian | Tolak karakter kontrol sebelum strip; cermin pola `clean_cookie` |
| Tombol overlay merusak tata letak halaman orang | Ekstensi terasa mengganggu, user mematikan | Shadow DOM + filter ukuran/durasi + saklar per-situs |
| `node --check` tidak mencakup berkas JS baru | Syntax error baru ketahuan saat runtime di browser | Perbarui `ci.yml:137` di commit yang sama dengan penambahan berkas |
| User mengirim `.m3u8` ke DLM yang belum bisa stream | Berkas teks playlist tersimpan sebagai "video" | Fase 2 menandai stream "terdeteksi saja" sampai Fase 3 ada (§5.3) |
| ffmpeg tidak terpasang | Fitur Fase 3 diam-diam gagal | Ikuti pola `have wl-paste`: warn saat install, tampilkan di log `[l]`, dan pesan error yang jelas di TUI |
| Ruang lingkup melebar ke YouTube/DRM | Pekerjaan tak berujung | Non-goals tertulis di §2 dan didokumentasikan di README |
| Perubahan manifest memicu peringatan permission | User kaget / curiga | Jelaskan di README seperti bagian Cookie yang sudah ada |
| Ekstensi di-load unpacked → perubahan butuh reload manual | Uji coba terasa lambat, bug lolos | Checklist manual §10 dijalankan sebelum tiap rilis |

**Catatan hukum/ToS.** Mengunduh dari layanan streaming umumnya melanggar ToS
layanan tersebut. Repo ini berlisensi MIT dan keputusan pemakaian ada di tangan
user, tapi batasnya sebaiknya dinyatakan terbuka di README — termasuk bahwa DRM
tidak didukung dan tidak akan didukung.

---

## 14. Pertanyaan terbuka

Seluruh butir di bagian ini sudah terjawab. Enam yang pertama terjawab sebelum
M3 dikerjakan; butir 7 sampai 10 adalah pekerjaan M4, dan hasilnya dicatat di
masing-masing butir supaya dugaan yang meleset ikut terbaca.

1. **Opsi A (delegasi ffmpeg) atau Opsi B (engine segmen asli)?** — **dijawab:
   Opsi B murni** (keputusan owner, 2026-11-28). Tidak ada `ffmpeg` di runtime,
   tidak ada `optdepends`, tidak ada remux opsional, dan masalah kebocoran
   cookie lewat argv (§6.1) gugur karena tidak ada proses anak. Konsekuensi yang
   diterima: keluaran `.ts`/`.mp4` hasil concat, bukan MP4 progressive.
2. **DASH masuk ruang lingkup atau tidak?** — **tidak.** Ditolak di probe dengan
   pesan yang menyebut alasannya (track terpisah, wajib di-mux). Masuk M4 hanya
   kalau muxer MP4 sendiri diputuskan ditulis.
3. **Fase 2 dirilis terpisah atau digabung Fase 3?** — **terpisah**, dengan
   label "terdeteksi saja" (0.13.0), lalu tombol kirimnya dibuka di 0.14.0.
4. **Overlay default aktif atau mati?** — **aktif** dengan saklar per-situs, dan
   tetap tidak pernah mengunduh tanpa klik (precedent `clipboard_auto_add`).
5. **Perlu popup/panel khusus, atau cukup badge + notifikasi?** — **perlu
   panel**: `popup.html` + `popup.js` sejak 0.13.0, karena ringkasan manifest
   (segmen, durasi, enkripsi, kualitas) tidak muat di badge maupun notifikasi.
6. **Apakah `kind`/`duration_secs` dikirim sejak Fase 1?** — **tidak perlu.**
   Protokol socket ternyata tidak berubah sama sekali di Fase 3: yang dikirim
   browser tetap `{url, referer, cookie, filename_hint}`, dan jenis stream
   dikenali DLM sendiri dari jawabannya server. Kolom `kind`/`manifest_url`/
   `duration_secs` hanya ada di `downloads.db`.

Butir 7 sampai 10 adalah pekerjaan M4; keempatnya sekarang terjawab:

7. **AES-128** — ✔ dikerjakan di M4 (`0.18.0`) tanpa crate baru. `src/aes.rs`
   menulis AES-128 lengkap (ekspansi kunci, ronde maju untuk round-trip tes,
   ronde inversi untuk produksi) plus CBC dan pemeriksaan PKCS#7, diuji terhadap
   vektor FIPS-197/SP 800-38A dan fixture yang dibangkitkan pycryptodome. Dua
   perkiraan di atas meleset. Ukurannya: "~200 baris" jadi 763 baris — 400
   baris di luar `mod tests` (termasuk paro cipher maju yang hanya dikompilasi
   untuk tes) dan 363 baris tes — karena hampir separuh pekerjaannya adalah
   membuktikan dirinya benar: tabel yang dihitung dari definisinya, vektor
   terbitan, dan pasangan round-trip. Arahnya: rencana "setengah AES"
   (dekripsi CBC disusun dari cipher maju) ternyata keliru, karena dekripsi CBC
   membutuhkan cipher INVERS (§6.5). Panel sekarang menawarkan tombol kirim
   untuk `AES-128` dan tetap menyembunyikannya untuk metode lain.
8. **Pemilih kualitas** — ✔ dikerjakan di M4 (`0.16.0`). Jalur angkanya ternyata
   memang satu-satunya yang kurang, dan dugaan di atas terbukti: protokol socket
   diperluas secara aditif (`max_bandwidth`, §7.1) tanpa mengubah satu pun
   perilaku lama. Bentuknya BATAS bitrate, bukan indeks variant — lihat alasan
   lengkapnya di §6.5. Yang di luar dugaan: yang paling perlu dijaga justru
   arti angka 0. "Tidak ada key" berarti kualitas terbaik, sedangkan
   `max_bandwidth: 0` berarti "tidak ada variant yang cukup murah" dan
   `pick_variant` menjawabnya dengan kualitas TERENDAH (ia memang tidak pernah
   menolak). Jadi ketiga lapisan — popup, background/host, dan `src/server.rs` —
   membuang 0, nilai negatif, pecahan, dan angka di atas 2 Gbps sebelum angka
   itu sempat menjadi pilihan yang tidak dimaksudkan siapa pun. Kolom
   `max_bandwidth` di SQLite memakai 0 untuk "tidak ada", dan `ceiling_or_none`
   di `src/app.rs` yang menerjemahkannya balik; tanpa itu seluruh riwayat lama
   diam-diam turun ke kualitas terendah sesudah upgrade.
9. **Jendela unduhan paralel** — ✔ dikerjakan di M4 (`0.17.0`), dan dugaannya
   tepat: format berkas di disk sudah mendukung paralel, yang kurang hanya
   penjadwalannya, jadi tidak ada satu pun jaminan yang perlu ditulis ulang.
   Lebarnya memakai `num_chunks` dan bukan key baru, karena artinya memang sama
   ("berapa koneksi paralel untuk SATU unduhan") dan clamp-nya sudah ada.
   Jebakan yang tidak terduga justru di pustakanya: `buffer_unordered(0)` tidak
   pernah menghasilkan item sama sekali, jadi jendela nol bukan "satu per satu"
   melainkan unduhan yang menggantung selamanya tanpa error. `segment_window()`
   menutup jalan itu, karena `Config` memang meng-clamp `num_chunks` tapi
   `Downloader` bisa dibangun dari angka mana pun. Yang juga perlu diuji bukan
   hasilnya — berkas yang benar bentuknya sama saja apakah segmennya diambil
   satu per satu atau bertiga — melainkan konkurensinya, jadi server uji belajar
   menahan jawaban dan melaporkan puncak request yang dilayani bersamaan
   (`serve_holding` → `TestServer`). Seluruh tes stream yang sudah ada tetap
   berjalan di jendela 1, jadi artinya tidak berubah walau jalur kodenya sama.
10. **`#EXT-X-BYTERANGE`** — ✔ dikerjakan di M4 (`0.15.0`), dan separuh
    kekhawatiran di atas ternyata tidak perlu: penanda resume TIDAK butuh
    offset. Setiap segmen tetap menempati satu berkas sendiri di direktori
    kerja (`seg-00000`, `seg-00001`, …) yang isinya byte dari rentang itu,
    bukan seluruh berkas, jadi aturan "berkas tanpa akhiran `.part` = segmen
    utuh" berlaku apa adanya. Yang benar-benar dibutuhkan hanya tiga hal:
    membaca rentang saat parse (termasuk bentuk tanpa offset, yang artinya
    "lanjutkan dari ujung segmen sebelumnya" dan hanya sah untuk URI yang
    sama), header `Range` per segmen, dan penolakan terang-terangan kalau
    server membalas 200 — karena 200 berisi SELURUH berkas, dan menyimpannya
    berarti satu berkas besar ditulis sekali per segmen.

---

## Lampiran: peta berkas yang berubah per fase

**Ketiga kolom sudah dikerjakan** (rilis `0.12.0`, `0.13.0`, `0.14.0`):
✔ = selesai, ✏️ = diubah, ➕ = berkas baru, — = tidak tersentuh. Catatan
penyimpangannya ada di §4.6 (F1), §5.5 (F2), dan §6.5 (F3). M4 menyentuh empat
hal: `0.15.0` (`#EXT-X-BYTERANGE`) hanya mengubah `src/stream.rs` dan
`src/download.rs` tanpa berkas baru dan tanpa perubahan protokol; `0.16.0`
(pemilih kualitas) menambah field `max_bandwidth` di protokol socket dan
menyentuh `src/{server,app,db,stats,ui,download,stream}.rs`,
`browser/extension/{popup.js,popup.html,background.js}`, `browser/dlm-host.py`,
dan keempat berkas tes yang sudah ada (`sniffer_logic_test.js`,
`extension_logic_test.js`, `dlm_host_test.py`, `mock_dlm_server.py`); `0.17.0`
(jendela paralel) hanya mengubah `src/download.rs` — produksinya sekaligus
harness tesnya — karena format berkas di disk, protokol socket, dan browser
tidak perlu ikut berubah; `0.18.0` (dekripsi AES-128) menambah SATU berkas
sumber baru, `src/aes.rs`, dan mengubah `src/{main,stream,download,app}.rs`
plus `browser/extension/{popup.js,popup.html}` dan `tests/sniffer_logic_test.js`
— protokol socket, skema DB, format berkas di disk, `install.sh`, dan
`packaging/*` tidak tersentuh. Tiga yang pertama tanpa berkas baru.

| Berkas | F1 | F2 | F3 |
| --- | :-: | :-: | :-: |
| `src/stream.rs` | — | — | ✔ ➕ |
| `src/aes.rs` | — | — | — (➕ di M4 `0.18.0`, bukan di F3) |
| `src/download.rs` | ✔ ✏️ | — | ✔ ✏️ |
| `src/app.rs` | ✔ ✏️ | — | ✔ ✏️ |
| `src/db.rs` | — | — | ✔ ✏️ |
| `src/ui.rs` | — | — | ✔ ✏️ |
| `src/main.rs` | — | — | ✔ ✏️ (`mod stream;`) |
| `src/stats.rs` | — | — | ✔ ✏️ (tidak direncanakan: field `DbTask` baru) |
| `src/server.rs` | ✔ ✏️ | — | — (protokol tidak berubah) |
| `src/config.rs` | — | — | — (§6.5: belum ada yang perlu dikonfigurasi) |
| `src/diag.rs` | — | — | — |
| `browser/extension/popup.html` + `popup.js` | — | ✔ ➕ | ✔ ✏️ |
| `browser/extension/manifest.json` | ✔ ✏️ | ✔ ✏️ | ✔ ✏️ (versi saja) |
| `browser/extension/manifest.firefox.json` | ✔ ✏️ | ✔ ✏️ | ✔ ✏️ (versi saja) |
| `browser/extension/content.js` | ✔ ➕ | ✔ ✏️ | — |
| `browser/extension/background.js` | ✔ ✏️ | ✔ ✏️ | — |
| `browser/extension/sniffer.js` | — | ✔ ➕ | — |
| ~~`browser/extension/overlay.css`~~ | ✔ dibatalkan (§4.6) | — | — |
| `browser/dlm-host.py` | ✔ ✏️ | — | — (payload tidak berubah) |
| `tests/sniffer_logic_test.js` | — | ✔ ➕ | ✔ ✏️ |
| `tests/extension_files_check.sh` | ✔ ➕ | ✔ ✏️ | — |
| `tests/extension_logic_test.js` | ✔ ➕ | — | — |
| `tests/dlm_host_test.py`, `tests/mock_dlm_server.py` | ✔ ✏️ | — | — |
| `.github/workflows/ci.yml` | ✔ ✏️ | ✔ ✏️ | — (tidak ada berkas tes baru) |
| `install.sh`, `packaging/PKGBUILD` | — | — | — (Opsi B murni: tanpa `optdepends`) |
| `README.md`, `CHANGELOG.md`, `Cargo.toml`, `Cargo.lock` | ✔ ✏️ | ✔ ✏️ | ✔ ✏️ |

Tiga hal yang layak dicatat dari kolom F3 dan dari M4:

- **`install.sh`/PKGBUILD tidak tersentuh sama sekali** — itu konsekuensi
  langsung Opsi B murni. Rencana §12 langkah 3f (`optdepends: ffmpeg` +
  `make-aur.sh`) dibatalkan, dan paket AUR tidak perlu dibangun ulang.
- **Protokol socket dan `dlm-host.py` tidak berubah.** Rencana §14 poin 6
  mengantisipasi perlu mengirim `kind`/`duration_secs` dari browser; ternyata
  tidak perlu, karena DLM mengenali jenis stream dari jawaban server sendiri.
  Satu lapangan protokol yang tidak jadi ditambah adalah satu permukaan yang
  tidak perlu dijaga selamanya. (Catatan ini hanya berlaku untuk F3: `0.16.0`
  menambah satu field, `max_bandwidth`, dan `dlm-host.py` ikut menyaringnya —
  §7.1.)
- **`0.18.0` menambah satu berkas sumber tanpa mengubah protokol socket maupun
  format berkas di disk.** AES-128 dikerjakan seluruhnya di dalam proses yang
  sudah ada, jadi yang berubah di sisi browser hanya kalimatnya: `AES-128`
  pindah dari "tombol kirim disembunyikan" menjadi "boleh dikirim", dan
  `popup.js` menyaring metode kunci dengan aturan yang sama persis seperti
  `KeyMethod::is_supported` di `src/stream.rs`. Keduanya memang harus setuju —
  tombol di panel menjanjikan apa yang akan dilakukan DLM, dan janji yang
  berbeda dari kenyataan hanya menghasilkan baris error yang membingungkan.
