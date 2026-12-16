#!/bin/bash
# DLM launcher for Hyprland
# Usage: bind = SUPER, D, exec, ~/.config/dlm/dlm.sh
#
# Catatan: versi lama mengecek `$?` setelah `hyprctl ... 2>/dev/null`, yang
# selalu bernilai 0 selama shell-nya hidup — jadi fallback-nya tidak pernah
# jalan. Sekarang kegagalan hyprctl dideteksi dari exit code + output-nya
# (hyprctl menulis pesan error ke stdout, bukan ke exit code).

WIN_CLASS="dlm"
WIN_RULES="[workspace special:dlm float;size 900 550;center]"
TERMINAL="${DLM_TERMINAL:-kitty}"
case "$(basename "$TERMINAL")" in
    foot|footclient) CLASS_FLAG="--app-id" ;;
    *) CLASS_FLAG="--class" ;;
esac

launch_fallback() {
    "$TERMINAL" "$CLASS_FLAG" "$WIN_CLASS" -e dlm &
}

if ! command -v hyprctl >/dev/null 2>&1; then
    launch_fallback
    exit 0
fi

out="$(hyprctl dispatch exec "$WIN_RULES $TERMINAL $CLASS_FLAG $WIN_CLASS -e dlm" 2>&1)"
rc=$?

if [ $rc -ne 0 ] || printf '%s' "$out" | grep -qi 'unknown\|invalid\|error'; then
    launch_fallback
    exit 0
fi

# Dispatch diterima Hyprland. Kalau 1 detik kemudian window-nya belum ada,
# jalankan fallback.
sleep 1
if ! hyprctl -j clients 2>/dev/null | grep -q "\"class\": *\"$WIN_CLASS\""; then
    launch_fallback
fi
