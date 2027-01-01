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
# DLM_TERMINAL harus satu nama binary atau path-nya, tanpa argumen/spasi:
# jalur hyprctl mengirimnya sebagai bagian dari satu string perintah
# compositor, sedangkan fallback mengutipnya sebagai satu binary — nilai
# berargumen akan berperilaku berbeda (dan membingungkan) di kedua jalur.
case "$TERMINAL" in
    ""|*[!A-Za-z0-9_./-]*)
        echo "DLM: DLM_TERMINAL tidak valid ('$TERMINAL'), memakai kitty" >&2
        TERMINAL="kitty"
        ;;
esac
# foot menamai opsinya lain dan langsung keluar kalau diberi `--class`.
case "${TERMINAL##*/}" in
    foot|footclient) CLASS_FLAG="--app-id" ;;
    *) CLASS_FLAG="--class" ;;
esac

launch_fallback() {
    "$TERMINAL" "$CLASS_FLAG" "$WIN_CLASS" -e dlm &
}

window_exists() {
    hyprctl -j clients 2>/dev/null | grep -q "\"class\": *\"$WIN_CLASS\""
}

if ! command -v hyprctl >/dev/null 2>&1; then
    launch_fallback
    exit 0
fi

# DLM hanya boleh berjalan satu kali (kunci ~/.config/dlm/dlm.lock), jadi tombol
# yang ditekan lagi membawa window yang sudah ada ke depan.
if window_exists; then
    hyprctl dispatch focuswindow "class:^($WIN_CLASS)\$" >/dev/null 2>&1
    exit 0
fi

out="$(hyprctl dispatch exec "$WIN_RULES $TERMINAL $CLASS_FLAG $WIN_CLASS -e dlm" 2>&1)"
rc=$?

if [ $rc -ne 0 ] || printf '%s' "$out" | grep -qi 'unknown\|invalid\|error'; then
    launch_fallback
    exit 0
fi

# Dispatch diterima Hyprland. Terminal bisa butuh beberapa detik saat sistem
# sibuk; fallback baru dijalankan kalau window-nya tetap belum ada.
for _ in 1 2 3 4 5 6 7 8 9 10; do
    sleep 0.5
    if window_exists; then
        exit 0
    fi
done
launch_fallback
