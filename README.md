# DLM

Download manager TUI (Rust + ratatui) dengan integrasi browser (ekstensi) dan Hyprland.

## Prasyarat (Arch Linux)

```bash
sudo pacman -S --needed base-devel rust cargo kitty wl-clipboard python
# Opsional: notifikasi desktop
sudo pacman -S --needed libnotify
```

## Build

```bash
cd DLM
cargo build --release
```

Binary hasil build: `target/release/dlm`.

## Install binary

```bash
mkdir -p ~/.local/bin
cp target/release/dlm ~/.local/bin/dlm
chmod +x ~/.local/bin/dlm
# Pastikan ~/.local/bin ada di PATH (biasanya sudah)
```

## Konfigurasi

Saat pertama dijalankan, DLM membuat `~/.config/dlm/config.toml`.
Edit sesuai kebutuhan (direktori download, jumlah chunk, dll).

## Integrasi browser (ekstensi)

```bash
cd browser
./install.sh
```

Lalu pasang ekstensi:
- Chrome/Chromium/Brave/Edge: `chrome://extensions` → Developer mode → Load unpacked → pilih folder `browser/extension`.
- Firefox: `about:debugging` → Load Temporary Add-on → pilih `browser/extension/manifest.firefox.json`.

Jalankan DLM, lalu klik kanan link di browser → "Download with DLM".

## Integrasi Hyprland

1. Salin launcher:
   ```bash
   mkdir -p ~/.config/dlm
   cp hyprland/dlm.sh ~/.config/dlm/dlm.sh
   chmod +x ~/.config/dlm/dlm.sh
   ```

2. Tambahkan keybind di `~/.config/hypr/hyprland.conf`:
   ```conf
   bind = SUPER, D, exec, ~/.config/dlm/dlm.sh
   ```

3. Reload Hyprland:
   ```bash
   hyprctl reload
   ```

Sekarang tekan `Super + D` untuk membuka DLM di special workspace.

## Penggunaan (TUI)

- `a` tambah URL
- `↑/↓` atau `j/k` navigasi
- `p` pause/resume
- `r` retry
- `d` hapus
- `c` hapus yang selesai
- `s` statistik
- `i` info config
- `q` / `Esc` keluar
