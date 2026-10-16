# DLM Browser Integration

Menghubungkan browser dengan aplikasi desktop **DLM**: klik kanan link apa
saja → **"Download with DLM"** → URL dikirim ke aplikasi DLM lewat Unix
socket, tanpa menyalin manual.

## Cara kerja

```
browser  ──native messaging──▶  dlm-host.py  ──Unix socket──▶  DLM app
(ekstensi)   stdin/stdout        (jembatan)     $XDG_RUNTIME_DIR/dlm.sock
```

- **Ekstensi** (`extension/`) mengirim `{"url": "..."}` ke host dengan
  protokol native messaging (header panjang 4-byte + JSON).
- **Host** (`dlm-host.py`, hanya butuh Python 3 stdlib — tanpa socat)
  meneruskan URL ke socket DLM dan membalas status (`ok`/`error`) ke
  browser, yang ditampilkan sebagai notifikasi.

## Instalasi

```bash
cd browser
./install.sh
```

Script ini otomatis memasang host + manifest ke Firefox, Chrome, Chromium
(dan Brave/Edge/Vivaldi jika terdeteksi), dengan path absolut yang benar
untuk user saat ini.

### Pasang ekstensi

| Browser | Langkah |
|---|---|
| Chrome / Chromium / Brave / Edge / Helium | `chrome://extensions` → Developer mode → **Load unpacked** → pilih folder `extension/` |
| Firefox | `about:debugging#/runtime/this-firefox` → **Load Temporary Add-on…** → pilih `extension/manifest.firefox.json` |

Untuk fork Chromium lain yang tidak dikenali `install.sh`, lihat **Profile
Path** di `chrome://version`, lalu teruskan folder induknya sebagai argumen:

```bash
./install.sh ~/.config/nama-browser
```

### Catatan teknis

- `extension/manifest.json` (Chrome) memakai `"key"` tetap sehingga ID
  ekstensi selalu stabil → cocok dengan `allowed_origins` di
  `native-host.chrome.json`.
- `extension/manifest.firefox.json` memakai `background.scripts` (Firefox
  belum mendukung service worker MV3) dan `browser_specific_settings.gecko.id`
  yang cocok dengan `allowed_extensions` di `native-host.firefox.json`.
- Lokasi socket mengikuti aplikasi: `$DLM_SOCKET_PATH` →
  `$XDG_RUNTIME_DIR/dlm.sock` → `~/.cache/dlm.sock` → `/tmp/dlm.sock`.
- **Helium** mencari host di foldernya sendiri
  (`~/.config/net.imput.helium/NativeMessagingHosts`), dan jika tidak ada
  ia ikut membaca folder milik Google Chrome — karena itu manifest basi
  lama di folder Chrome bisa ikut terbaca; `install.sh` kini memasang ke
  folder Helium secara langsung.

## Testing

Test otomatis host (tanpa perlu browser & aplikasi DLM — memakai mock
socket yang meniru `src/server.rs`):

```bash
cd browser
python3 test_host.py
```

Test integrasi dengan aplikasi DLM sungguhan:

```bash
# Terminal 1 — jalankan aplikasi DLM
cargo run

# Terminal 2 — kirim pesan ke host seperti yang dilakukan browser
cd browser
python3 -c 'import sys,struct,json
m=json.dumps({"url":"https://example.com/file.zip"}).encode()
sys.stdout.buffer.write(struct.pack("<I",len(m))+m)' | ./dlm-host.py | od -c | head
```

URL harus muncul di aplikasi DLM (output `od` menampilkan respons
`{"status":"ok"}` dengan header panjang 4-byte).

Test end-to-end di browser: pasang host (`./install.sh`), load ekstensi,
lalu klik kanan link → "Download with DLM" → muncul notifikasi "Terkirim
ke DLM" dan URL masuk ke aplikasi.

## Troubleshooting

| Gejala | Penyebab umum |
|---|---|
| Notifikasi "aplikasi DLM tidak berjalan" | Jalankan dulu aplikasi DLM-nya |
| "Specified native messaging host not found" | `install.sh` belum dijalankan, atau manifest terpasang di folder browser yang salah |
| "Access to the specified native messaging host is forbidden" | Manifest **basi** dari instalasi lama masih terbaca (isi placeholder `chrome-extension://XXX.../`), atau ID ekstensi tidak cocok dengan `allowed_origins`. Jalankan ulang `./install.sh` (versi baru juga memasang ke folder Helium `~/.config/net.imput.helium`), pastikan ID di halaman `chrome://extensions` = `nolokffffkmahnakmmdffemfjfienmin`, lalu restart browser |
| Di Firefox tidak ada respons | Pastikan memakai `manifest.firefox.json` saat load add-on |

Debug host manual (simulasi framing browser):

```bash
python3 -c 'import sys,struct,json
m=json.dumps({"url":"https://example.com/file.zip"}).encode()
sys.stdout.buffer.write(struct.pack("<I",len(m))+m)' | ./dlm-host.py | od -c | head
```
