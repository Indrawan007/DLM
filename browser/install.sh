#!/bin/bash
set -e

DLM_DIR="$HOME/.config/dlm"
mkdir -p "$DLM_DIR"

# Copy host script
cp dlm-host.sh "$DLM_DIR/"
chmod +x "$DLM_DIR/dlm-host.sh"

# Install native messaging manifest
# Firefox
FF_DIR="$HOME/.mozilla/native-messaging-hosts"
mkdir -p "$FF_DIR"
cp manifest.json "$FF_DIR/com.dlm.downloader.json"

# Chrome/Chromium
CHROME_DIR="$HOME/.config/google-chrome/NativeMessagingHosts"
mkdir -p "$CHROME_DIR"
cp manifest.json "$CHROME_DIR/com.dlm.downloader.json"

# Chromium
CR_DIR="$HOME/.config/chromium/NativeMessagingHosts"
mkdir -p "$CR_DIR"
cp manifest.json "$CR_DIR/com.dlm.downloader.json"

echo "✅ DLM browser integration installed!"
echo ""
echo "Next steps:"
echo "  1. Install socat: sudo pacman -S socat"
echo "  2. Load extension in browser:"
echo "     Firefox: about:debugging → Load Temporary Add-on → extension/manifest.json"
echo "     Chrome:  chrome://extensions → Load unpacked → extension/"
echo "  3. Right-click any link → 'Download with DLM'"
