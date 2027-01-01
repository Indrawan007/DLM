#!/usr/bin/env bash
# DLM — pemasang integrasi browser (native messaging host)
# Bisa dijalankan dari direktori mana pun.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DLM_DIR="$HOME/.config/dlm"
HOST_PATH="$DLM_DIR/dlm-host.py"
HOST_NAME="com.dlm.downloader"

echo "==> Memasang DLM browser integration…"

# 1. Python 3 wajib ada (dipakai oleh dlm-host.py, pengganti socat)
if ! command -v python3 >/dev/null 2>&1; then
    echo "❌ python3 tidak ditemukan. Install dulu, contoh:"
    echo "     sudo pacman -S python    # Arch"
    echo "     sudo apt install python3 # Debian/Ubuntu"
    exit 1
fi

# 2. Salin host script
mkdir -p "$DLM_DIR"
cp "$SCRIPT_DIR/dlm-host.py" "$HOST_PATH"
chmod +x "$HOST_PATH"
echo "  ✓ host script: $HOST_PATH"

# 3. Pasang native messaging manifest per browser.
#    Placeholder @DLM_HOST_PATH@ diganti dengan path absolut (wajib,
#    $HOME/relative path tidak diterima Chrome maupun Firefox).
install_manifest() {
    local target_dir="$1" template="$2"
    if [ ! -f "$SCRIPT_DIR/$template" ]; then
        echo "  ⚠ template $template tidak ditemukan, lewati"
        return 0
    fi
    mkdir -p "$target_dir"
    # Templating lewat python3 (sudah wajib diperiksa di langkah 1), bukan
    # sed: path yang mengandung `|`, `&`, atau `\` akan merusak substitusi
    # sed. Manifest ditulis ulang sebagai JSON yang sah dengan path final.
    python3 - "$SCRIPT_DIR/$template" "$target_dir/$HOST_NAME.json" "$HOST_PATH" <<'PYEOF'
import json
import sys

template_path, target_path, host_path = sys.argv[1:4]
with open(template_path, encoding="utf-8") as fh:
    manifest = json.load(fh)
manifest["path"] = host_path
with open(target_path, "w", encoding="utf-8") as fh:
    json.dump(manifest, fh, indent=2)
    fh.write("\n")
PYEOF
    echo "  ✓ $target_dir/$HOST_NAME.json"
}

# Firefox — wajib allowed_extensions (bukan allowed_origins)
install_manifest "$HOME/.mozilla/native-messaging-hosts" "native-host.firefox.json"

# Chrome / Chromium — wajib allowed_origins berisi ID ekstensi
install_manifest "$HOME/.config/google-chrome/NativeMessagingHosts" "native-host.chrome.json"
install_manifest "$HOME/.config/chromium/NativeMessagingHosts" "native-host.chrome.json"

# Chromium-family lain — dipasang jika folder browser-nya ada, atau jika
# di situ masih ada manifest DLM lama (basi) yang perlu diganti
for cfg in \
    "$HOME/.config/BraveSoftware/Brave-Browser" \
    "$HOME/.config/microsoft-edge" \
    "$HOME/.config/vivaldi" \
    "$HOME/.config/thorium" \
    "$HOME/.config/net.imput.helium" \
    "$HOME/.config/Helium"; do
    if [ -d "$cfg" ] || [ -f "$cfg/NativeMessagingHosts/$HOST_NAME.json" ]; then
        install_manifest "$cfg/NativeMessagingHosts" "native-host.chrome.json"
    fi
done

# Argumen tambahan: config dir browser lain (mis. fork yang belum dikenal).
# Lihat "Profile Path" di chrome://version, lalu pakai folder induknya.
for cfg in "$@"; do
    install_manifest "$cfg/NativeMessagingHosts" "native-host.chrome.json"
done

EXT_ID="$(grep -oE '[a-p]{32}' "$SCRIPT_DIR/native-host.chrome.json" | head -1)"

echo ""
echo "✅ DLM browser integration terpasang!"
echo ""
echo "Langkah selanjutnya — pasang ekstensi:"
echo ""
echo "  Chrome/Chromium/Brave/Edge/Helium:"
echo "    1. Buka chrome://extensions → aktifkan Developer mode"
echo "    2. Load unpacked → pilih folder: $SCRIPT_DIR/extension"
echo "    3. ID ekstensi harus: $EXT_ID"
echo "       (otomatis benar karena manifest.json punya \"key\" tetap)"
echo ""
echo "  Firefox:"
echo "    1. Buka about:debugging#/runtime/this-firefox"
echo "    2. Load Temporary Add-on… → pilih file:"
echo "       $SCRIPT_DIR/extension/manifest.firefox.json"
echo ""
echo "Cara pakai: jalankan aplikasi DLM, lalu klik tombol download apa pun"
echo "di browser — unduhan otomatis diambil alih DLM (seperti IDM)."
echo "Kalau DLM tidak berjalan, browser yang melanjutkan unduhan seperti biasa."
echo ""
echo "Jalur lain:"
echo "  - Klik kanan link apa pun → 'Download with DLM'."
echo "  - Klik ikon DLM di toolbar untuk mengatur takeover, melihat status DLM,"
echo "    atau mengirim video/stream HLS lengkap dengan pilihan kualitas."
echo ""
echo "Catatan upgrade: reload ekstensi di chrome://extensions (tombol ↻) dan"
echo "terima izin 'downloads' jika diminta browser."
