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
# Pemeriksaan terakhir menjaga satu aturan render di panel: data yang datang
# dari lalu lintas jaringan tidak boleh disisipkan sebagai HTML.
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
import re
import sys

ext = sys.argv[1]
missing = []
checked = 0


def imported_scripts(worker_path):
    """Berkas yang dimuat service worker MV3 lewat importScripts()."""
    if not os.path.exists(worker_path):
        return []
    with open(worker_path, encoding="utf-8") as handle:
        source = handle.read()
    return re.findall(r"""importScripts\(\s*["']([^"']+)["']""", source)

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
        refs += imported_scripts(os.path.join(ext, background["service_worker"]))
    for group in manifest.get("web_accessible_resources", []):
        if isinstance(group, dict):
            refs += group.get("resources", [])
    refs += list(manifest.get("icons", {}).values())
    # MV3 memakai "action", MV2 memakai "browser_action".
    action = manifest.get("action") or manifest.get("browser_action") or {}
    refs += list((action.get("default_icon") or {}).values())
    if action.get("default_popup"):
        refs.append(action["default_popup"])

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
# kalau tidak, fitur yang jalan di Chrome diam-diam mati di Firefox. Nama,
# deskripsi, dan daftar script (termasuk yang dimuat service worker MV3 lewat
# importScripts) ikut dibandingkan.
if python3 - "$EXT" <<'PY'
import json
import os
import re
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


# Nama dan deskripsi tampil di toko/daftar ekstensi; kalau keduanya melenceng,
# user Chrome dan Firefox membaca penjelasan fitur yang berbeda.
for field in ("name", "description"):
    if chrome.get(field) != firefox.get(field):
        problems.append(
            "%s berbeda:\n      Chrome : %s\n      Firefox: %s"
            % (field, chrome.get(field), firefox.get(field))
        )


def scripts(manifest):
    found = []
    for entry in manifest.get("content_scripts", []):
        found += entry.get("js", []) + entry.get("css", [])
    background = manifest.get("background", {})
    found += background.get("scripts", [])
    if background.get("service_worker"):
        found.append(background["service_worker"])
        # Service worker MV3 hanya boleh menyebut SATU berkas di manifest, jadi
        # berkas tambahan harus dimuat lewat importScripts(). Tanpa dibaca di
        # sini, berkas yang hanya ada di sisi MV3 tidak pernah dibandingkan
        # dengan "scripts" Firefox dan paritas di bawah jadi bohong.
        worker = os.path.join(ext, background["service_worker"])
        if os.path.exists(worker):
            with open(worker, encoding="utf-8") as handle:
                source = handle.read()
            found += re.findall(r"""importScripts\(\s*["']([^"']+)["']""", source)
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

# ── 4. panel tidak boleh menyisipkan HTML dari data halaman ───────────────
# popup.js merender URL, judul, dan Content-Type yang berasal dari lalu lintas
# jaringan — masukan yang tidak tepercaya. Semuanya harus masuk lewat
# textContent/createElement. innerHTML di berkas itu berarti halaman bisa
# menyuntik markup ke dokumen ekstensi (dan CSP MV3 tidak menolong: markup-nya
# bukan script, tapi tetap bisa memalsukan isi panel).
#
# Hanya popup.js yang diperiksa. content.js punya satu innerHTML dengan string
# konstan milik ekstensi sendiri (ikon SVG-nya), yang sudah diberi keterangan
# di tempatnya dan tidak mengandung data halaman.
if python3 - "$EXT" <<'PY'
import os
import re
import sys

ext = sys.argv[1]
dangerous = re.compile(r"\b(innerHTML|outerHTML|insertAdjacentHTML|document\.write)\b")
hits = []
path = os.path.join(ext, "popup.js")

with open(path, encoding="utf-8") as handle:
    for number, line in enumerate(handle, 1):
        stripped = line.strip()
        # Penyebutan di komentar justru menjelaskan kenapa aturannya ada.
        if stripped.startswith("//") or stripped.startswith("*") or stripped.startswith("/*"):
            continue
        if dangerous.search(line):
            hits.append("popup.js:%d: %s" % (number, stripped))

for item in hits:
    print("   " + item)
sys.exit(1 if hits else 0)
PY
then
    ok "popup.js tidak menyisipkan HTML dari data halaman"
else
    err "popup.js memakai innerHTML/insertAdjacentHTML — pakai textContent"
fi

echo
if [ "$fail" -eq 0 ]; then
    echo "SEMUA LULUS (ekstensi browser konsisten)"
else
    echo "ADA YANG GAGAL"
fi
exit "$fail"
