# DLM

Download manager berbasis terminal (TUI) untuk Linux, ditulis dalam Rust.

- Multi-connection per file (HTTP `Range`), otomatis turun ke single-stream kalau server tidak mendukung.
- Resume setelah pause/restart (part file `.part.N`). Unduhan yang sedang aktif saat aplikasi tertutup dilanjutkan otomatis; yang sengaja di-pause tetap paused.
- Nama file yang tabrakan otomatis diberi akhiran ` (1)`, ` (2)`, dst. agar tidak saling menimpa.
- Antrian unduhan dengan batas konkurensi + pembatas bandwidth.
- Persisten di SQLite — riwayat unduhan tetap ada setelah aplikasi ditutup.
- Integrasi browser (Chrome/Chromium/Brave/Edge/Firefox) lewat native messaging.
- Monitor clipboard (Wayland, `wl-paste --watch`).
- Notifikasi desktop, statistik, dan tema yang bisa dikonfigurasi.

## Build & jalankan

```sh
cargo build --release
./target/release/dlm
```

## Tombol

| Tombol | Fungsi |
| --- | --- |
| `a` | Tambah URL |
| `↑` `↓` / `k` `j` | Pindah pilihan |
| `p` | Pause / lanjutkan |
| `r` | Ulangi unduhan yang gagal |
| `d` | Hapus item terpilih |
| `c` | Bersihkan item selesai dari daftar (file di disk tetap ada) |
| `s` | Statistik |
| `i` | Info konfigurasi |
| `q` / `Esc` | Keluar |

## Konfigurasi

`~/.config/dlm/config.toml` (dibuat otomatis saat pertama kali jalan):

```toml
download_dir = "~/Downloads/dlm"
max_concurrent = 2       # minimal 1; nilai 0 otomatis diperbaiki
num_chunks = 4           # dibatasi 1..=32
bandwidth_limit_mbps = 0 # 0 = tanpa batas
notifications = true
clipboard_monitor = true # pantau clipboard
clipboard_auto_add = false # true = URL hasil copy langsung masuk antrian
socket_server = true     # socket untuk ekstensi browser
user_agent = "dlm/0.6"
```

Nilai yang tidak masuk akal (mis. `max_concurrent = 0`) dikoreksi otomatis saat
load, supaya antrian tidak pernah macet.

Riwayat unduhan disimpan di `~/.config/dlm/dlm.db`.

## Integrasi browser

```sh
./browser/install.sh
```

Skrip itu memasang native messaging host (`~/.config/dlm/dlm-host.py`) dan
manifest untuk Firefox, Chrome, Chromium, serta fork Chromium yang terdeteksi.
Setelah itu load ekstensinya:

- **Chrome/Chromium/Brave/Edge**: `chrome://extensions` → Developer mode → *Load unpacked* → pilih `browser/extension`.
- **Firefox**: `about:debugging` → *Load Temporary Add-on* → pilih `browser/extension/manifest.firefox.json`.

Cara pakai: jalankan DLM, lalu klik kanan link di browser → **Download with DLM**.

Alurnya: ekstensi → native messaging (stdio) → `dlm-host.py` → Unix socket
(`~/.cache/dlm.sock`, path sebenarnya dicatat di `~/.config/dlm/socket.path`) →
TUI DLM.

## Hyprland

```sh
cp hyprland/dlm.sh ~/.config/dlm/
chmod +x ~/.config/dlm/dlm.sh
# hyprland.conf
bind = SUPER, D, exec, ~/.config/dlm/dlm.sh
```

DLM terbuka sebagai scratchpad (`special:dlm`). Terminal default `kitty`, bisa
diganti lewat variabel `DLM_TERMINAL`.

## Pengembangan

```sh
cargo test                       # unit test Rust
python3 tests/dlm_host_test.py   # uji end-to-end native messaging host
```

CI (`.github/workflows/ci.yml`) menjalankan `cargo fmt --check`,
`cargo clippy -D warnings`, `cargo test`, build release, plus pemeriksaan
integrasi browser.
