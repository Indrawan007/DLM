#!/usr/bin/env bash
# Rakit bundle siap-push untuk AUR dari packaging/.
#
# Repo AUR (ssh://aur@aur.archlinux.org/dlm-git.git) hanya memuat tiga berkas:
# PKGBUILD, dlm.install, dan .SRCINFO. Sumber kode TIDAK ikut diunggah — AUR
# mengambilnya dari GitHub saat build. Ketiganya dibangkitkan dari repo ini,
# bukan ditulis dua kali, jadi bundle-nya tidak di-commit (lihat
# packaging/aur/.gitignore). Kalau ikut di-commit, akan ada dua PKGBUILD yang
# bisa saling berbeda tanpa ketahuan.
#
# Pakai:
#   bash packaging/make-aur.sh              bundle lengkap (butuh makepkg/mksrcinfo)
#   bash packaging/make-aur.sh --stage-only tanpa .SRCINFO, untuk CI/mesin non-Arch
#
# .SRCINFO sengaja tidak pernah ditulis tangan. Ia turunan mekanis dari
# PKGBUILD, dan .SRCINFO yang tidak cocok membuat halaman AUR serta yay/paru
# menampilkan metadata yang salah. Kalau tool pembangkitnya tidak ada, skrip
# ini berhenti dan memberi tahu cara memasangnya.
set -euo pipefail

die() { echo "make-aur: $*" >&2; exit 1; }
warn() { echo "make-aur: $*" >&2; }

cd "$(dirname "${BASH_SOURCE[0]}")/.." || die "tidak bisa masuk ke root repo"
out="$PWD/packaging/aur"
stage_only=0

case "${1:-}" in
    "") ;;
    --stage-only)
        stage_only=1
        ;;
    -h|--help)
        # Cetak blok komentar pembuka sampai baris non-komentar pertama.
        awk 'NR>1 && /^#/ { sub(/^# ?/, ""); print; next } NR>1 { exit }' \
            "${BASH_SOURCE[0]}"
        exit 0
        ;;
    *)
        die "argumen tidak dikenal: $1 (yang ada: --stage-only, --help)"
        ;;
esac

for f in packaging/PKGBUILD packaging/dlm.install; do
    [ -f "$f" ] || die "$f tidak ada"
done

# ── nomor versi: Cargo.toml satu-satunya sumber kebenaran ─────────────────
base=$(sed -nE 's/^version = "([^"]+)".*/\1/p' Cargo.toml | head -1)
[ -n "$base" ] || die "tidak menemukan baris 'version = ...' di Cargo.toml"

# ── Maintainer wajib diisi sebelum paket diajukan ─────────────────────────
maint=$(grep -m1 '^# Maintainer:' packaging/PKGBUILD || true)
[ -n "$maint" ] || die "packaging/PKGBUILD tidak punya baris '# Maintainer:'"
case "$maint" in
    *"<"*">"*|*"@example"*|*"TODO"*)
        if [ "$stage_only" -eq 1 ]; then
            warn "baris Maintainer masih placeholder — isi dulu sebelum push ke AUR"
        else
            die "baris Maintainer masih placeholder:
       $maint
     AUR mencatat siapa yang bertanggung jawab atas sebuah paket dan TU
     mengontak orang itu kalau paketnya bermasalah, jadi isi dulu
     packaging/PKGBUILD dengan nama dan email Anda."
        fi
        ;;
esac

# ── rakit bundle ─────────────────────────────────────────────────────────
mkdir -p "$out"
# Bersihkan sisa bundle lama; .gitignore milik repo, jadi dipertahankan.
find "$out" -mindepth 1 -maxdepth 1 ! -name .gitignore -exec rm -rf {} +
cp packaging/PKGBUILD "$out/PKGBUILD"
cp packaging/dlm.install "$out/dlm.install"

# pkgver() baru berjalan saat build, sedangkan .SRCINFO dibangkitkan dari nilai
# yang DIDEKLARASIKAN. Tanpa penulisan ulang ini, halaman AUR dan `yay -Ss dlm`
# menampilkan placeholder. Versinya diambil dari Cargo.toml di atas, jadi repo
# ini tetap bebas literal versi (dijaga tests/version_check.sh).
if grep -q '^pkgver=0\.r0\.g0$' "$out/PKGBUILD"; then
    sed -i "s/^pkgver=0\.r0\.g0\$/pkgver=${base}.r0.g0/" "$out/PKGBUILD"
else
    die "baris pkgver di packaging/PKGBUILD bukan placeholder yang dikenal —
     periksa manual sebelum bundle ini di-push ke AUR"
fi
grep -qF "pkgver=${base}.r0.g0" "$out/PKGBUILD" || die "penulisan ulang pkgver gagal"
bash -n "$out/PKGBUILD" || die "PKGBUILD hasil staging tidak lolos bash -n"

# ── .SRCINFO ─────────────────────────────────────────────────────────────
if [ "$stage_only" -eq 1 ]; then
    warn "--stage-only: .SRCINFO dilewati. Bundle ini JANGAN di-push ke AUR."
else
    if command -v makepkg >/dev/null 2>&1; then
        ( cd "$out" && makepkg --printsrcinfo >.SRCINFO )
    elif command -v mksrcinfo >/dev/null 2>&1; then
        ( cd "$out" && mksrcinfo >.SRCINFO )
    else
        die "butuh makepkg (pacman) atau mksrcinfo (pacman-contrib) untuk
     membangkitkan .SRCINFO. Jalankan skrip ini di Arch Linux, atau pasang
     dulu:  sudo pacman -S --needed pacman-contrib"
    fi
    [ -s "$out/.SRCINFO" ] || die ".SRCINFO kosong"
    for want in "pkgname = dlm-git" "pkgver = ${base}.r0.g0" "install = dlm.install"; do
        grep -qF "$want" "$out/.SRCINFO" || die ".SRCINFO tidak memuat '$want'"
    done
fi

# ── langkah pengajuan ────────────────────────────────────────────────────
echo "Bundle AUR di packaging/aur/:"
ls -1 "$out" | sed 's/^/    /'

srcinfo_cp=""
srcinfo_add=""
if [ "$stage_only" -eq 0 ]; then
    srcinfo_cp="
    cp packaging/aur/.SRCINFO /tmp/dlm-aur/"
    srcinfo_add=" .SRCINFO"
fi

cat <<EOF

Mengajukan / memperbarui di AUR. Butuh SSH key yang sudah diunggah ke akun
AUR Anda — uji dulu dengan:  ssh aur@aur.archlinux.org

    # clone repo paketnya (AUR menyediakan repo kosong untuk nama baru):
    git clone ssh://aur@aur.archlinux.org/dlm-git.git /tmp/dlm-aur

    cp packaging/aur/PKGBUILD packaging/aur/dlm.install /tmp/dlm-aur/${srcinfo_cp}
    cd /tmp/dlm-aur
    git add PKGBUILD dlm.install${srcinfo_add}
    git commit -m "dlm-git: ${base}"
    git push

Sebelum push pertama, pastikan namanya belum dipakai orang lain:
https://aur.archlinux.org/packages/dlm-git

Sesudah itu pengguna bisa memasang dengan:  yay -S dlm-git  (atau paru -S).
Setiap kali PKGBUILD berubah, .SRCINFO wajib dibangkitkan ulang — jalankan
skrip ini lagi, jangan menyunting .SRCINFO dengan tangan.
EOF
