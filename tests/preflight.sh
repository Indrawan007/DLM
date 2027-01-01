#!/usr/bin/env bash
# Pemeriksaan menyeluruh sebelum commit/rilis — semua yang dijalankan CI,
# dalam satu perintah.
#
# Berguna kalau GitHub Actions tidak bisa dipakai (mis. billing akun), atau
# untuk memeriksa lebih cepat daripada menunggu CI.
#
#   bash tests/preflight.sh              # semua pemeriksaan
#   bash tests/preflight.sh --tanpa-rust # lewati cargo (mis. tanpa toolchain)
#
# Exit 0 hanya kalau SEMUA pemeriksaan lulus.
set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$SCRIPT_DIR/.." || exit 1

SKIP_RUST=0
for arg in "$@"; do
    case "$arg" in
        --tanpa-rust|--no-rust) SKIP_RUST=1 ;;
        -h|--help)
            sed -n '2,12p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
        *)
            echo "Argumen tidak dikenal: $arg" >&2
            exit 2
            ;;
    esac
done

fail=0

# Log satu pemeriksaan. Dibuat dengan mktemp — bukan path tetap di /tmp yang
# mudah diprediksi dan bisa di-symlink user lain — dan dibersihkan saat keluar.
PREFLIGHT_LOG="$(mktemp)"
trap 'rm -f "$PREFLIGHT_LOG"' EXIT

section() { printf '\n\033[1m== %s\033[0m\n' "$1"; }
ok()   { echo "  ✅ $*"; }
bad()  { echo "  ❌ $*"; fail=1; }
skip() { echo "  ⏭  $*"; }

# Jalankan perintah; luluskan/gagalkan satu pemeriksaan.
run() {
    local label="$1"
    shift
    if "$@" >"$PREFLIGHT_LOG" 2>&1; then
        ok "$label"
    else
        bad "$label"
        sed 's/^/       /' "$PREFLIGHT_LOG" | tail -25
    fi
}

# ── 1. Konsistensi versi ────────────────────────────────────────────────────
section "Versi"
run "tests/version_check.sh" bash tests/version_check.sh

# ── 2. Sintaks skrip shell ──────────────────────────────────────────────────
section "Skrip shell"
for f in install.sh browser/install.sh hyprland/dlm.sh tests/version_check.sh \
         tests/extension_files_check.sh tests/launcher_test.sh tests/preflight.sh \
         packaging/PKGBUILD packaging/dlm.install packaging/make-aur.sh; do
    if bash -n "$f" 2>"$PREFLIGHT_LOG"; then
        ok "bash -n $f"
    else
        bad "bash -n $f"
        sed 's/^/       /' "$PREFLIGHT_LOG"
    fi
done
run "tests/launcher_test.sh (launcher Hyprland)" bash tests/launcher_test.sh

# ShellCheck hanya kalau terpasang (CI memasangnya), dan hanya level error:
# kutipan hilang / variabel tak terdefinisi adalah bug, soal gaya biar review.
if command -v shellcheck >/dev/null 2>&1; then
    run "shellcheck -S error (skrip shell)" shellcheck -S error \
        install.sh browser/install.sh hyprland/dlm.sh tests/version_check.sh \
        tests/extension_files_check.sh tests/launcher_test.sh tests/preflight.sh \
        packaging/make-aur.sh
else
    skip "shellcheck tidak ada — hanya bash -n yang diperiksa"
fi

# ── 3. Integrasi browser ────────────────────────────────────────────────────
section "Integrasi browser"
if command -v python3 >/dev/null 2>&1; then
    run "python3 -m py_compile browser/dlm-host.py" python3 -m py_compile browser/dlm-host.py
    run "tests/dlm_host_test.py (E2E native host)" python3 tests/dlm_host_test.py
else
    skip "python3 tidak ada — native host tidak diperiksa"
fi

if command -v node >/dev/null 2>&1; then
    run "tests/extension_files_check.sh (manifest, glob JS, anti-innerHTML)" \
        bash tests/extension_files_check.sh
    run "tests/extension_logic_test.js (logika murni ekstensi)" \
        node tests/extension_logic_test.js
    run "tests/sniffer_logic_test.js (pengendus stream HLS/DASH + panel)" \
        node tests/sniffer_logic_test.js
    run "tests/extension_test.js (perilaku takeover, menu, video)" \
        node tests/extension_test.js
else
    skip "node tidak ada — ekstensi tidak diperiksa"
fi

# ── 4. Manifest JSON valid ──────────────────────────────────────────────────
section "Manifest"
if command -v python3 >/dev/null 2>&1; then
    run "manifest & native host JSON valid" python3 -c '
import json
for f in ("browser/extension/manifest.json",
          "browser/extension/manifest.firefox.json",
          "browser/native-host.chrome.json",
          "browser/native-host.firefox.json"):
    with open(f, encoding="utf-8") as fh:
        json.load(fh)
'
else
    skip "python3 tidak ada — manifest tidak diperiksa"
fi

# ── 5. Paket Arch ───────────────────────────────────────────────────────────
section "Paket Arch"
pkg_ok=1
for field in pkgname pkgver pkgrel pkgdesc arch url license depends makedepends source sha256sums install; do
    grep -qE "^${field}=" packaging/PKGBUILD || { echo "PKGBUILD: field '$field' tidak ada"; pkg_ok=0; }
done
for fn in pkgver prepare build package; do
    grep -qE "^${fn}\(\)" packaging/PKGBUILD || { echo "PKGBUILD: fungsi ${fn}() tidak ada"; pkg_ok=0; }
done
grep -q 'Cargo.toml' packaging/PKGBUILD || { echo "PKGBUILD: pkgver() harus menurunkan versi dari Cargo.toml"; pkg_ok=0; }
grep -qF "license=('MIT')" packaging/PKGBUILD || { echo "PKGBUILD: license harus MIT"; pkg_ok=0; }
for key in Type Name Exec Icon Categories; do
    grep -qE "^${key}=" packaging/dlm.desktop || { echo "dlm.desktop: kunci '$key' tidak ada"; pkg_ok=0; }
done
grep -qF 'usr/share/dlm/browser' packaging/dlm.install || { echo "dlm.install tidak merujuk jalur integrasi browser"; pkg_ok=0; }
for f in LICENSE README.md CHANGELOG.md packaging/dlm.desktop hyprland/dlm.sh \
         browser/install.sh browser/dlm-host.py browser/extension/icons/icon-48.png \
         browser/extension/icons/icon-96.png browser/extension/icons/icon-128.png; do
    [ -f "$f" ] || { echo "berkas '$f' tidak ada padahal dirujuk PKGBUILD"; pkg_ok=0; }
done
for f in install.sh browser/install.sh hyprland/dlm.sh tests/version_check.sh \
         tests/preflight.sh packaging/make-aur.sh; do
    head -1 "$f" | grep -q '^#!' || { echo "$f: tidak punya shebang"; pkg_ok=0; }
    [ -x "$f" ] || { echo "$f: tidak executable — git harus menyimpan mode 100755"; pkg_ok=0; }
done
for f in packaging/PKGBUILD packaging/dlm.install packaging/dlm.desktop; do
    [ ! -x "$f" ] || { echo "$f: seharusnya tidak executable (mode 644)"; pkg_ok=0; }
done
if [ "$pkg_ok" -eq 1 ]; then
    run "packaging/make-aur.sh --stage-only" bash packaging/make-aur.sh --stage-only
    ok "PKGBUILD + dlm.desktop + dlm.install + bundle AUR konsisten"
else
    bad "paket Arch"
fi

# ── 6. Rust ─────────────────────────────────────────────────────────────────
section "Rust"
if [ "$SKIP_RUST" -eq 1 ]; then
    skip "diminta lewat --tanpa-rust"
elif ! command -v cargo >/dev/null 2>&1; then
    skip "cargo tidak ada di PATH — fmt/test/clippy/build tidak diperiksa"
else
    run "cargo fmt --all --check" cargo fmt --all --check
    run "cargo clippy --all-targets -- -D warnings" \
        cargo clippy --all-targets --message-format short -- -D warnings
    # Test memakai socket dan environment global: wajib satu thread.
    run "cargo test -- --test-threads=1" cargo test -- --test-threads=1
    run "cargo build --release --locked" cargo build --release --locked
fi

# ── Ringkasan ───────────────────────────────────────────────────────────────
echo
if [ "$fail" -eq 0 ]; then
    echo "✅ SEMUA PEMERIKSAAN LULUS"
else
    echo "❌ ADA YANG GAGAL — perbaiki dulu sebelum commit/rilis"
fi
exit "$fail"
