#!/usr/bin/env bash
# Cek konsistensi berkas ekstensi browser.
#
# Dua manifest (Chrome MV3 dan Firefox MV2) dirawat dengan tangan, jadi mudah
# melenceng: berkas baru dirujuk di satu manifest saja, permission baru lupa
# ditambahkan di sisi Firefox, atau nama berkas salah ketik — dan semuanya baru
# ketahuan saat ekstensi gagal dimuat di browser, bukan saat CI jalan.
#
# Skrip ini juga menutup celah yang ditinggalkan `node --check`: pemeriksaan
# sintaks di CI dulu hanya menyebut background.js secara eksplisit, jadi berkas
# JS baru tidak pernah diperiksa sama sekali sampai ada yang mengingatnya.
#
# Dipanggil CI (job "Browser integration") dan bisa dijalankan lokal:
#     bash tests/extension_files_check.sh
set -uo pipefail

fail=0
err() { echo "❌ $*"; fail=1; }
ok()  { echo "✅ $*"; }

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
EXT="$ROOT/browser/extension"

for manifest in "$EXT/manifest.json" "$EXT/manifest.firefox.json"; do
    if [ ! -f "$manifest" ]; then
        err "manifest tidak ada: $manifest"
        echo
        echo "GAGAL"
        exit 1
    fi
done

# ── 1. setiap berkas yang dirujuk manifest harus benar-benar ada ──────────
# Nama berkas di manifest tidak diverifikasi browser sampai ekstensi dimuat,
# jadi salah ketik di sini baru terasa sebagai tombol yang tidak pernah muncul.
if python3 - "$EXT" <<'PY'
import json
import os
import sys

ext = sys.argv[1]
missing = []
checked = 0

for name in ("manifest.json", "manifest.firefox.json"):
    with open(os.path.join(ext, name), encoding="utf-8") as handle:
        manifest = json.load(handle)

    refs = []
    for script in manifest.get("content_scripts", []):
        refs += script.get("js", []) + script.get("css", [])
    background = manifest.get("background", {})
    refs += background.get("scripts", [])
    if background.get("service_worker"):
        refs.append(background["service_worker"])
    for group in manifest.get("web_accessible_resources", []):
        if isinstance(group, dict):
            refs += group.get("resources", [])
    refs += list(manifest.get("icons", {}).values())
    # MV3 memakai "action", MV2 memakai "browser_action".
    action = manifest.get("action") or manifest.get("browser_action") or {}
    refs += list((action.get("default_icon") or {}).values())

    for ref in refs:
        # Pola glob (mis. "icons/*.png") tidak bisa diperiksa sebagai path.
        if "*" in ref:
            continue
        checked += 1
        if not os.path.exists(os.path.join(ext, ref)):
            missing.append("%s merujuk %s yang tidak ada" % (name, ref))

for item in missing:
    print("   " + item)
print("   %d rujukan berkas diperiksa" % checked)
sys.exit(1 if missing else 0)
PY
then
    ok "semua berkas yang dirujuk manifest ada"
else
    err "ada berkas yang dirujuk manifest tapi tidak ada"
fi

# ── 2. kedua manifest harus meminta hak dan script yang sama ──────────────
# Chrome MV3 memisahkan host permission ke "host_permissions"; Firefox MV2
# menaruh semuanya di "permissions". Setelah digabungkan, isinya harus sama —
# kalau tidak, fitur yang jalan di Chrome diam-diam mati di Firefox.
if python3 - "$EXT" <<'PY'
import json
import os
import sys

ext = sys.argv[1]


def load(name):
    with open(os.path.join(ext, name), encoding="utf-8") as handle:
        return json.load(handle)


chrome = load("manifest.json")
firefox = load("manifest.firefox.json")

problems = []

chrome_perms = sorted(set(chrome.get("permissions", [])) | set(chrome.get("host_permissions", [])))
firefox_perms = sorted(set(firefox.get("permissions", [])))
if chrome_perms != firefox_perms:
    problems.append(
        "permission berbeda:\n      Chrome : %s\n      Firefox: %s"
        % (", ".join(chrome_perms), ", ".join(firefox_perms))
    )


def scripts(manifest):
    found = []
    for entry in manifest.get("content_scripts", []):
        found += entry.get("js", []) + entry.get("css", [])
    background = manifest.get("background", {})
    found += background.get("scripts", [])
    if background.get("service_worker"):
        found.append(background["service_worker"])
    return sorted(found)


if scripts(chrome) != scripts(firefox):
    problems.append(
        "script berbeda:\n      Chrome : %s\n      Firefox: %s"
        % (", ".join(scripts(chrome)), ", ".join(scripts(firefox)))
    )

for item in problems:
    print("   " + item)
sys.exit(1 if problems else 0)
PY
then
    ok "manifest Chrome dan Firefox meminta hak + script yang sama"
else
    err "manifest Chrome dan Firefox melenceng satu sama lain"
fi

# ── 3. setiap berkas JS ekstensi dan test diperiksa sintaksnya ────────────
# Sengaja memakai glob, bukan daftar nama: berkas baru ikut terperiksa tanpa
# perlu ada yang ingat memperbarui CI.
if command -v node >/dev/null 2>&1; then
    js_files=$(find "$EXT" "$ROOT/tests" -name '*.js' -type f | sort)
    syntax_fail=0
    for file in $js_files; do
        if ! node --check "$file" >/dev/null 2>&1; then
            err "sintaks JS gagal: ${file#"$ROOT"/}"
            node --check "$file" || true
            syntax_fail=1
        fi
    done
    if [ "$syntax_fail" -eq 0 ]; then
        ok "$(echo "$js_files" | wc -l | tr -d ' ') berkas JS lolos node --check"
    fi
else
    err "node tidak ada — sintaks JS tidak bisa diperiksa"
fi

echo
if [ "$fail" -eq 0 ]; then
    echo "SEMUA LULUS (ekstensi browser konsisten)"
else
    echo "ADA YANG GAGAL"
fi
exit "$fail"
