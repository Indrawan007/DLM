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
section() { printf '\n\033[1m== %s\033[0m\n' "$1"; }
ok()   { echo "  ✅ $*"; }
bad()  { echo "  ❌ $*"; fail=1; }
skip() { echo "  ⏭  $*"; }

# Jalankan perintah; luluskan/gagalkan satu pemeriksaan.
run() {
    local label="$1"
    shift
    if "$@" >/tmp/dlm-preflight.log 2>&1; then
        ok "$label"
    else
        bad "$label"
        sed 's/^/       /' /tmp/dlm-preflight.log | tail -25
    fi
}

# ── 1. Konsistensi versi ────────────────────────────────────────────────────
section "Versi"
run "tests/version_check.sh" bash tests/version_check.sh

# ── 2. Sintaks skrip shell ──────────────────────────────────────────────────
section "Skrip shell"
for f in install.sh browser/install.sh hyprland/dlm.sh tests/version_check.sh \
         tests/preflight.sh packaging/PKGBUILD packaging/dlm.install; do
    if bash -n "$f" 2>/tmp/dlm-preflight.log; then
        ok "bash -n $f"
    else
        bad "bash -n $f"
        sed 's/^/       /' /tmp/dlm-preflight.log
    fi
done

# ── 3. Integrasi browser ────────────────────────────────────────────────────
section "Integrasi browser"
if command -v python3 >/dev/null 2>&1; then
    run "python3 -m py_compile browser/dlm-host.py" python3 -m py_compile browser/dlm-host.py
    run "tests/dlm_host_test.py (E2E native host)" python3 tests/dlm_host_test.py
else
    skip "python3 tidak ada — native host tidak diperiksa"
fi

if command -v node >/dev/null 2>&1; then
    run "node --check background.js" node --check browser/extension/background.js
    run "node --check popup.js" node --check browser/extension/popup.js
    run "tests/extension_test.js (perilaku takeover)" node tests/extension_test.js
else
    skip "node tidak ada — ekstensi tidak diperiksa"
fi

# ── 4. Manifest ─────────────────────────────────────────────────────────────
section "Manifest"
manifest_fail=$(python3 - <<'PY'
import json, os, sys

EXT = "browser/extension"
failed = False
files = ["browser/extension/manifest.json", "browser/extension/manifest.firefox.json",
         "browser/native-host.chrome.json", "browser/native-host.firefox.json"]
for path in files:
    try:
        with open(path) as fh:
            data = json.load(fh)
    except Exception as e:
        print(f"{path}: JSON tidak valid: {e}")
        failed = True
        continue
    # Berkas yang dirujuk manifest harus benar-benar ada, kalau tidak browser
    # menolak memuat ekstensinya ("Could not load popup").
    if path.startswith(EXT):
        refs = []
        background = data.get("background", {})
        worker = background.get("service_worker")
        if worker:
            refs.append(worker)
        refs.extend(background.get("scripts", []))
        for key in ("action", "browser_action"):
            block = data.get(key) or {}
            if block.get("default_popup"):
                refs.append(block["default_popup"])
            refs.extend((block.get("default_icon") or {}).values())
        refs.extend((data.get("icons") or {}).values())
        for ref in refs:
            if ref and not os.path.isfile(os.path.join(EXT, ref)):
                print(f"{path}: merujuk '{ref}' yang tidak ada")
                failed = True
sys.exit(1 if failed else 0)
PY
)
if [ $? -eq 0 ] && [ -z "$manifest_fail" ]; then
    ok "manifest JSON valid + semua berkas yang dirujuk ada"
else
    bad "manifest"
    printf '%s\n' "$manifest_fail" | sed 's/^/       /'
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
for f in install.sh browser/install.sh hyprland/dlm.sh tests/version_check.sh tests/preflight.sh; do
    head -1 "$f" | grep -q '^#!' || { echo "$f: tidak punya shebang"; pkg_ok=0; }
    [ -x "$f" ] || { echo "$f: tidak executable — git harus menyimpan mode 100755"; pkg_ok=0; }
done
if [ "$pkg_ok" -eq 1 ]; then ok "PKGBUILD + dlm.desktop + dlm.install konsisten"; else bad "paket Arch"; fi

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
