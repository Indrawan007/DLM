#!/usr/bin/env bash
# Uji hyprland/dlm.sh dengan `hyprctl` dan terminal tiruan.
#
# Yang dijaga: opsi class yang benar per terminal, baik lewat `hyprctl dispatch`
# maupun lewat fallback. Terminal yang menerima opsi asing langsung keluar,
# sehingga tombolnya terasa mati tanpa pesan apa pun.
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
fail=0

# `hyprctl`: daftar window kosong sampai ada dispatch exec yang diterima.
cat > "$TMP/hyprctl" <<'STUB'
#!/usr/bin/env bash
if [ "$1" = "-j" ]; then
    if [ -e "$DLM_TEST_DIR/terbuka" ]; then echo '[{"class": "dlm"}]'; else echo '[]'; fi
elif [ "$DLM_TEST_MODE" = "tolak" ]; then
    echo "Invalid dispatcher"
else
    printf '%s\n' "$3" > "$DLM_TEST_DIR/perintah"
    touch "$DLM_TEST_DIR/terbuka"
    echo ok
fi
STUB
for name in kitty alacritty foot footclient; do
    cat > "$TMP/$name" <<'STUB'
#!/usr/bin/env bash
printf '%s\n' "$*" > "$DLM_TEST_DIR/argumen.tmp"
mv "$DLM_TEST_DIR/argumen.tmp" "$DLM_TEST_DIR/argumen"
STUB
done
chmod +x "$TMP"/*

check() {
    local label="$1" expected="$2" actual="$3"
    if [ "$expected" = "$actual" ]; then
        echo "✅ $label"
    else
        echo "❌ $label"
        echo "   diharapkan: $expected"
        echo "   didapat   : $actual"
        fail=1
    fi
}

launch() {
    rm -f "$TMP/terbuka" "$TMP/perintah" "$TMP/argumen"
    DLM_TEST_DIR="$TMP" DLM_TEST_MODE="$1" DLM_TERMINAL="$2" PATH="$TMP:$PATH" \
        bash "$ROOT/hyprland/dlm.sh"
}

for case in "kitty --class" "alacritty --class" "foot --app-id" \
            "footclient --app-id" "$TMP/foot --app-id"; do
    terminal="${case% *}"
    flag="${case##* }"
    name="$(basename "$terminal")"

    launch terima "$terminal"
    check "$name lewat hyprctl memakai $flag" \
        "[workspace special:dlm float;size 900 550;center] $terminal $flag dlm -e dlm" \
        "$(cat "$TMP/perintah" 2>/dev/null)"

    launch tolak "$terminal"
    # Fallback jalan di latar belakang; tunggu sampai argumennya tertulis.
    for _ in $(seq 50); do [ -e "$TMP/argumen" ] && break; sleep 0.1; done
    check "$name lewat fallback memakai $flag" "$flag dlm -e dlm" \
        "$(cat "$TMP/argumen" 2>/dev/null)"
done

exit "$fail"
