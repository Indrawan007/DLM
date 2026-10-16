#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
CONFIG_HOME=${XDG_CONFIG_HOME:-"$HOME/.config"}
DLM_DIR="$CONFIG_HOME/dlm"
FF_DIR="$HOME/.mozilla/native-messaging-hosts"
CHROME_DIR="$CONFIG_HOME/google-chrome/NativeMessagingHosts"
CHROMIUM_DIR="$CONFIG_HOME/chromium/NativeMessagingHosts"
# Helium (Chromium-based) keeps its profile under net.imput.helium on Linux.
HELIUM_DIR="$CONFIG_HOME/net.imput.helium/NativeMessagingHosts"
HOST_PATH="$DLM_DIR/dlm-host.sh"

mkdir -p "$DLM_DIR" "$FF_DIR" "$CHROME_DIR" "$CHROMIUM_DIR" "$HELIUM_DIR"
install -m 755 "$SCRIPT_DIR/dlm-host.sh" "$DLM_DIR/dlm-host.sh"
install -m 755 "$SCRIPT_DIR/dlm-host.py" "$DLM_DIR/dlm-host.py"

CHROME_ID=${DLM_CHROME_EXTENSION_ID:-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa}
if [[ ! "$CHROME_ID" =~ ^[a-p]{32}$ ]]; then
    echo "DLM_CHROME_EXTENSION_ID harus berupa ID extension Chrome 32 karakter (a-p)." >&2
    exit 2
fi

python3 - \
    "$SCRIPT_DIR/manifest.json" \
    "$SCRIPT_DIR/manifest-firefox.json" \
    "$HOST_PATH" \
    "$CHROME_ID" \
    "$FF_DIR" \
    "$CHROME_DIR" \
    "$CHROMIUM_DIR" "$HELIUM_DIR" <<'PY'
import json
import pathlib
import sys

chrome_template, firefox_template, host_path, chrome_id, *directories = sys.argv[1:]
host_path = str(pathlib.Path(host_path).resolve())

chrome_manifest = json.loads(pathlib.Path(chrome_template).read_text(encoding="utf-8"))
chrome_manifest["path"] = host_path
chrome_manifest["allowed_origins"] = [f"chrome-extension://{chrome_id}/"]

firefox_manifest = json.loads(pathlib.Path(firefox_template).read_text(encoding="utf-8"))
firefox_manifest["path"] = host_path

for index, directory in enumerate(directories):
    target = pathlib.Path(directory) / "com.dlm.downloader.json"
    target.parent.mkdir(parents=True, exist_ok=True)
    manifest = firefox_manifest if index == 0 else chrome_manifest
    target.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    target.chmod(0o644)
PY

printf '\n✅ Integrasi native messaging DLM terpasang.\n'
printf '\nLangkah berikutnya:\n'
printf '  • Chrome/Chromium/Helium: load unpacked dari %s/extension, lalu salin ID extension.\n' "$SCRIPT_DIR"
printf '    Jalankan ulang installer: DLM_CHROME_EXTENSION_ID=<ID> %s/install.sh\n' "$SCRIPT_DIR"
printf '  • Firefox: load sementara %s/extension/firefox/manifest.json dari about:debugging.\n' "$SCRIPT_DIR"
printf '  • Restart DLM dan browser setelah manifest host terpasang.\n'
printf '  • Klik kanan tautan → Download with DLM.\n'
