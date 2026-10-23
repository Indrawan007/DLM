#!/usr/bin/env bash
# Cek konsistensi versi aplikasi.
#
# Standar penomoran: Semantic Versioning 2.0.0 (https://semver.org)
#
#   MAJOR.MINOR.PATCH
#     PATCH (+0.0.1) : perbaikan bug, kompatibel ke belakang
#     MINOR (+0.1.0) : fitur baru / perbaikan perilaku, kompatibel ke belakang
#     MAJOR (+1.0.0) : perubahan yang merusak kompatibilitas — format config,
#                      skema DB tanpa migrasi, argumen CLI, atau protokol socket
#
# Selama MAJOR masih 0 (fase pengembangan awal), aturan yang sama dipakai satu
# tingkat lebih longgar sesuai anjuran SemVer: fitur baru menaikkan MINOR,
# perbaikan bug menaikkan PATCH.
#
# Sumber kebenaran: `version` di Cargo.toml. Kode Rust tidak boleh menulis
# nomor versi secara hardcode — pakai `crate::VERSION` (dari env! CARGO_PKG_VERSION).
#
# Dipanggil CI (job "Konsistensi versi") dan bisa dijalankan lokal:
#     bash tests/version_check.sh
set -uo pipefail

fail=0
err() { echo "❌ $*"; fail=1; }
ok()  { echo "✅ $*"; }

# ── 1. versi di Cargo.toml (sumber kebenaran) ─────────────────────────────
cargo_version=$(grep -m1 '^version = ' Cargo.toml | sed -E 's/^version = "([^"]+)".*/\1/')
if [ -z "$cargo_version" ]; then
    err "Cargo.toml: baris 'version = \"...\"' tidak ditemukan"
    echo
    echo "GAGAL"
    exit 1
fi
if ! echo "$cargo_version" | grep -qE '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$'; then
    err "Cargo.toml: '$cargo_version' bukan SemVer yang sah (harus MAJOR.MINOR.PATCH)"
else
    ok "Cargo.toml: $cargo_version (SemVer sah)"
fi

# ── 2. Cargo.lock harus sinkron (CI build pakai --locked) ─────────────────
lock_version=$(awk '/^name = "dlm"$/{getline; print}' Cargo.lock | sed -E 's/version = "([^"]+)".*/\1/')
if [ "$lock_version" = "$cargo_version" ]; then
    ok "Cargo.lock: $lock_version"
else
    err "Cargo.lock: '$lock_version' != Cargo.toml '$cargo_version' (CI build --locked akan gagal)"
fi

# ── 3. manifest ekstensi browser harus ikut naik ─────────────────────────
for f in browser/extension/manifest.json browser/extension/manifest.firefox.json; do
    if [ ! -f "$f" ]; then
        err "$f tidak ada"
        continue
    fi
    v=$(grep -m1 '"version"' "$f" | sed -E 's/.*"version"[[:space:]]*:[[:space:]]*"([^"]+)".*/\1/')
    if [ "$v" = "$cargo_version" ]; then
        ok "$f: $v"
    else
        err "$f: '$v' != Cargo.toml '$cargo_version'"
    fi
done

# ── 4. kode Rust tidak boleh hardcode nomor versi ────────────────────────
# Yang dicari: literal seperti "DLM v0.6" atau "dlm/0.6". Komentar sejarah
# (mis. "same as v0.5") sengaja tidak dicocokkan oleh pola ini.
# Komentar dibuang lebih dulu supaya catatan sejarah ("dulu v0.6") tidak
# dianggap pelanggaran — yang dijaga adalah literal di dalam KODE.
hardcode=$(awk '{ line=$0; sub(/\/\/.*/, "", line) }
                line ~ /DLM v[0-9]|dlm\/[0-9]/ { printf "%s:%d:%s\n", FILENAME, FNR, $0 }' \
           src/*.rs)
if [ -z "$hardcode" ]; then
    ok "src/*.rs: tidak ada versi hardcode (memakai crate::VERSION)"
else
    err "src/*.rs masih menulis versi hardcode:"
    echo "$hardcode" | sed 's/^/      /'
fi

# ── 5. CHANGELOG harus punya entri untuk versi ini ───────────────────────
if [ ! -f CHANGELOG.md ]; then
    err "CHANGELOG.md tidak ada"
elif grep -qF "## [$cargo_version]" CHANGELOG.md; then
    ok "CHANGELOG.md: entri [$cargo_version] ada"
else
    err "CHANGELOG.md belum punya entri '## [$cargo_version]' — tiap rilis wajib dicatat"
fi

# ── 6. berkas pengemasan tidak boleh menulis versi hardcode ───────────────
# install.sh dan packaging/ menurunkan versi dari Cargo.toml: install.sh lewat
# `dlm --version`, PKGBUILD lewat pkgver(). Literal x.y.z di situ akan basi
# setiap kali versi naik — persis masalah yang dijaga pada src/*.rs di atas.
pkg_files="install.sh packaging/PKGBUILD packaging/dlm.desktop packaging/dlm.install
           packaging/make-aur.sh"
pkg_missing=""
for f in $pkg_files; do
    [ -f "$f" ] || pkg_missing="$pkg_missing $f"
done
if [ -n "$pkg_missing" ]; then
    err "berkas pengemasan tidak ada:$pkg_missing"
else
    pkg_hardcode=$(grep -nE '[0-9]+\.[0-9]+\.[0-9]+' $pkg_files || true)
    if [ -z "$pkg_hardcode" ]; then
        ok "install.sh + packaging/: tidak ada versi hardcode (diturunkan dari Cargo.toml)"
    else
        err "berkas pengemasan menulis versi hardcode:"
        echo "$pkg_hardcode" | sed 's/^/      /'
    fi
fi

echo
if [ "$fail" -eq 0 ]; then
    echo "SEMUA LULUS (versi $cargo_version konsisten)"
else
    echo "ADA YANG GAGAL — samakan semua tempat dengan versi di Cargo.toml"
fi
exit "$fail"
