#!/usr/bin/env bash
# DLM — pemasang aplikasi: build dari sumber, pasang binary + launcher + entri
# desktop, lalu jalankan pemasang integrasi browser.
#
# Bisa dijalankan dari direktori mana pun.
#
#   ./install.sh                build + pasang ke ~/.local (tanpa sudo)
#   ./install.sh --system       pasang ke /usr/local (memakai sudo)
#   ./install.sh --prefix DIR   pasang ke DIR/bin dan DIR/share
#   ./install.sh --no-browser   lewati integrasi browser
#   ./install.sh --no-launcher  lewati launcher + entri .desktop
#   ./install.sh --uninstall    hapus berkas yang dipasang skrip ini
#   ./install.sh --help
#
# Kalau Anda lebih suka paket Arch, lihat packaging/PKGBUILD (makepkg -si).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PREFIX="$HOME/.local"
WITH_BROWSER=1
WITH_LAUNCHER=1
DO_UNINSTALL=0

die()  { echo "❌ $*" >&2; exit 1; }
info() { echo "  ✓ $*"; }
warn() { echo "  ⚠ $*"; }
have() { command -v "$1" >/dev/null 2>&1; }

usage() {
    cat <<'EOF'
Pemasang DLM (build dari sumber).

Pemakaian: ./install.sh [opsi]

  --prefix DIR    pasang ke DIR/bin dan DIR/share (default: ~/.local)
  --system        sama dengan --prefix /usr/local (memakai sudo bila perlu)
  --no-browser    lewati pemasangan integrasi browser
  --no-launcher   lewati dlm-launcher, entri .desktop, dan ikon
  --uninstall     hapus berkas yang dipasang skrip ini (data di
                  ~/.config/dlm TIDAK dihapus)
  -h, --help      tampilkan bantuan ini

Dependensi build: cargo/rustc dan sebuah C compiler (rusqlite memakai fitur
'bundled', jadi SQLite di-compile dari sumber). TLS memakai rustls, sehingga
OpenSSL tidak dibutuhkan.

Dependensi runtime semuanya opsional; yang hilang hanya mematikan fiturnya dan
dicatat di log diagnostik [l] dalam aplikasi: python (integrasi browser),
wl-clipboard (monitor clipboard Wayland), hyprctl (window rule Hyprland), dan
sebuah daemon notifikasi (mako/dunst/swaync — Hyprland tidak membawanya).
EOF
}

while [ $# -gt 0 ]; do
    case "$1" in
        --prefix)
            [ $# -ge 2 ] || die "--prefix butuh nilai"
            PREFIX="$2"; shift 2 ;;
        --prefix=*)   PREFIX="${1#*=}"; shift ;;
        --system)     PREFIX="/usr/local"; shift ;;
        --no-browser) WITH_BROWSER=0; shift ;;
        --no-launcher) WITH_LAUNCHER=0; shift ;;
        --uninstall)  DO_UNINSTALL=1; shift ;;
        -h|--help)    usage; exit 0 ;;
        *)            echo "Argumen tidak dikenal: $1" >&2; usage >&2; exit 2 ;;
    esac
done
[ -n "$PREFIX" ] || die "--prefix butuh nilai"

BIN_DIR="$PREFIX/bin"
SHARE_DIR="$PREFIX/share"
LAUNCHER="$BIN_DIR/dlm-launcher"
DESKTOP="$SHARE_DIR/applications/dlm.desktop"
ICONS=(
    "$SHARE_DIR/icons/hicolor/48x48/apps/dlm.png"
    "$SHARE_DIR/icons/hicolor/96x96/apps/dlm.png"
    "$SHARE_DIR/icons/hicolor/128x128/apps/dlm.png"
)

# sudo hanya dipakai kalau direktori tujuannya memang tidak bisa dibuat/ditulis
# oleh user ini. Uji `-w` saja tidak cukup: ~/.local sering belum ada pada
# instalasi baru, dan `[ ! -w direktori-yang-belum-ada ]` selalu benar — skrip
# jadi meminta sudo untuk lokasi yang sebenarnya milik user.
NEED_SUDO=0
if ! mkdir -p "$BIN_DIR" 2>/dev/null || [ ! -w "$BIN_DIR" ]; then
    NEED_SUDO=1
fi
run() {
    if [ "$NEED_SUDO" -eq 1 ]; then sudo "$@"; else "$@"; fi
}

# ── uninstall ───────────────────────────────────────────────────────────────
if [ "$DO_UNINSTALL" -eq 1 ]; then
    echo "==> Menghapus DLM dari $PREFIX"
    [ "$NEED_SUDO" -eq 1 ] && echo "  (memakai sudo: $PREFIX tidak bisa ditulis user ini)"
    for f in "$BIN_DIR/dlm" "$LAUNCHER" "$DESKTOP" "${ICONS[@]}"; do
        if [ -e "$f" ]; then run rm -f "$f"; info "hapus $f"; fi
    done
    cat <<'EOF'

Tidak dihapus (data Anda sendiri):
  ~/.config/dlm/    config.toml, dlm.db (riwayat), dlm-host.py, dlm.sh
  berkas hasil unduhan di direktori yang Anda pilih

Bersih total:  rm -rf ~/.config/dlm
Integrasi browser dihapus manual: buang com.dlm.downloader.json dari folder
NativeMessagingHosts (Chromium-family) dan native-messaging-hosts (Firefox)
tiap browser, lalu lepas ekstensinya dari browser.
EOF
    exit 0
fi

echo "==> DLM installer"
echo "  sumber : $SCRIPT_DIR"
echo "  tujuan : $PREFIX"
[ "$NEED_SUDO" -eq 1 ] && echo "  (memakai sudo: $PREFIX tidak bisa ditulis user ini)"

# ── dependensi build ────────────────────────────────────────────────────────
echo "==> Memeriksa dependensi build"
have cargo || die "cargo tidak ditemukan. Pasang toolchain Rust:
     sudo pacman -S rust base-devel        # Arch
     sudo apt install cargo build-essential # Debian/Ubuntu"
have cc || die "C compiler (cc) tidak ditemukan, padahal rusqlite memakai fitur
   'bundled' (SQLite di-compile dari sumber saat build):
     sudo pacman -S base-devel              # Arch
     sudo apt install build-essential       # Debian/Ubuntu"
info "cargo $(cargo --version | awk '{print $2}')"
info "C compiler: $(command -v cc)"

# ── dependensi runtime (opsional: yang hilang hanya mematikan fiturnya) ─────
echo "==> Memeriksa dependensi runtime (semuanya opsional)"
if have python3; then
    info "python3 — dibutuhkan integrasi browser"
else
    warn "python3 tidak ada: integrasi browser tidak bisa dipasang (sudo pacman -S python)"
fi
if have wl-paste; then
    info "wl-paste — monitor clipboard Wayland"
else
    warn "wl-paste tidak ada: monitor clipboard nonaktif (sudo pacman -S wl-clipboard)"
fi
if have hyprctl; then
    info "hyprctl — window rule + scratchpad Hyprland"
else
    warn "hyprctl tidak ada: DLM jalan sebagai TUI biasa, bagian [hyprland] dilewati"
fi
# Daemon notifikasi: Hyprland dan banyak compositor minimal tidak membawanya.
if pgrep -f 'mako|dunst|swaync|fnott' >/dev/null 2>&1; then
    info "daemon notifikasi sedang berjalan"
elif have mako || have dunst || have swaync || have fnott; then
    warn "daemon notifikasi terpasang tapi tidak berjalan — tanpa itu notifikasi gagal dan dicatat di log [l]"
else
    warn "tidak ada daemon notifikasi (mako/dunst/swaync): notifikasi desktop akan gagal, penyebabnya dicatat di log [l]"
fi

# ── build ───────────────────────────────────────────────────────────────────
echo "==> cargo build --release --locked"
cd "$SCRIPT_DIR"
cargo build --release --locked
BIN="$SCRIPT_DIR/target/release/dlm"
[ -f "$BIN" ] || die "build selesai tapi $BIN tidak ada"
info "binary: $BIN"

# ── pasang ──────────────────────────────────────────────────────────────────
echo "==> Memasang ke $PREFIX"
run install -Dm755 "$BIN" "$BIN_DIR/dlm"
info "$BIN_DIR/dlm"

if [ "$WITH_LAUNCHER" -eq 1 ]; then
    run install -Dm755 "$SCRIPT_DIR/hyprland/dlm.sh" "$LAUNCHER"
    info "$LAUNCHER (dipakai entri .desktop dan keybind compositor)"

    # Salinan untuk keybind yang sudah terdokumentasi sebelumnya; keduanya
    # berasal dari berkas repo yang sama, jadi tidak akan berbeda isi.
    mkdir -p "$HOME/.config/dlm"
    install -m755 "$SCRIPT_DIR/hyprland/dlm.sh" "$HOME/.config/dlm/dlm.sh"
    info "$HOME/.config/dlm/dlm.sh"

    run install -Dm644 "$SCRIPT_DIR/packaging/dlm.desktop" "$DESKTOP"
    info "$DESKTOP"
    for size in 48 96 128; do
        run install -Dm644 "$SCRIPT_DIR/browser/extension/icons/icon-$size.png" \
            "$SHARE_DIR/icons/hicolor/${size}x${size}/apps/dlm.png"
    done
    info "ikon hicolor 48/96/128"
fi

if [ "$WITH_BROWSER" -eq 1 ]; then
    echo "==> Integrasi browser"
    bash "$SCRIPT_DIR/browser/install.sh"
else
    echo "==> Integrasi browser dilewati (--no-browser)"
    warn "pasang nanti dengan:  bash $SCRIPT_DIR/browser/install.sh"
fi

# ── verifikasi ──────────────────────────────────────────────────────────────
echo "==> Verifikasi"
VER="$("$BIN_DIR/dlm" --version 2>/dev/null || true)"
[ -n "$VER" ] || die "binary terpasang tapi gagal mencetak versi: $BIN_DIR/dlm --version"
info "$VER"

case ":$PATH:" in
    *":$BIN_DIR:"*) ;;
    *) warn "$BIN_DIR tidak ada di PATH. Tambahkan ke ~/.bashrc:
       export PATH=\"$BIN_DIR:\$PATH\"" ;;
esac

# Binary lama yang membayangi adalah penyebab umum "kok versinya tidak naik".
OTHER="$(command -v dlm 2>/dev/null || true)"
if [ -n "$OTHER" ] && [ "$OTHER" != "$BIN_DIR/dlm" ]; then
    OTHER_VER="$("$OTHER" --version 2>/dev/null || echo 'versi tidak diketahui')"
    warn "ada dlm lain yang lebih dulu ketemu di PATH: $OTHER ($OTHER_VER)
     Perintah 'dlm' akan menjalankan yang itu, bukan $BIN_DIR/dlm.
     Hapus yang lama, atau pastikan $BIN_DIR mendahului direktorinya di PATH."
fi

cat <<EOF

✅ Selesai — $VER terpasang di $PREFIX

Jalankan:
  dlm              di terminal yang sudah terbuka
  dlm-launcher     membuka terminal sendiri (untuk keybind compositor)

Keybind Hyprland (hyprland.conf):
  bind = SUPER, D, exec, dlm-launcher

Di dalam aplikasi: [a] tambah URL · [p] pause · [r] retry · [l] log diagnostik
                   [i] info konfigurasi · [s] statistik · [q] keluar

Config dan riwayat: ~/.config/dlm/ (di-upgrade otomatis, jangan dihapus)
EOF
