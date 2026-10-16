#!/bin/bash
set -euo pipefail

# Build from the repository root no matter where the script is invoked from.
cd -- "$(dirname -- "${BASH_SOURCE[0]}")"

if ! command -v cargo >/dev/null 2>&1; then
    echo "cargo tidak ditemukan. Install Rust terlebih dahulu: https://rustup.rs" >&2
    exit 1
fi

echo "🔨 Building DLM v0.6.0 (release)..."
cargo build --release

BINARY="target/release/dlm"
INSTALL_DIR="/usr/local/bin"
CONFIG_DIR="$HOME/.config/dlm"

echo "📦 Installing binary..."
sudo cp "$BINARY" "$INSTALL_DIR/dlm"
sudo chmod +x "$INSTALL_DIR/dlm"

echo "📁 Creating config directory..."
mkdir -p "$CONFIG_DIR"

# Buat config default jika belum ada
if [ ! -f "$CONFIG_DIR/config.toml" ]; then
    cat > "$CONFIG_DIR/config.toml" << 'EOF'
# DLM v0.6 Configuration

download_dir = "~/Downloads/dlm"
max_concurrent = 2
num_chunks = 4
bandwidth_limit_mbps = 0.0
notifications = true
clipboard_monitor = true
socket_server = true
user_agent = "dlm/0.6"

[theme]
header = "Cyan"
accent = "Magenta"
progress = "#4488FF"
progress_bg = "DarkGray"
success = "#44FF44"
error = "Red"
warning = "Yellow"
info = "Cyan"
muted = "DarkGray"
selected_bg = "Blue"

[hyprland]
enabled = true
workspace = "special:dlm"
float_window = true
window_size = "900 550"
EOF
    echo "✅ Config dibuat: $CONFIG_DIR/config.toml"
fi

# Buat download directory
mkdir -p "$HOME/Downloads/dlm"

# Setup Hyprland keybinding (opsional)
HYPRLAND_CONF="$HOME/.config/hypr/hyprland.conf"
if [ -f "$HYPRLAND_CONF" ]; then
    if ! grep -q "dlm" "$HYPRLAND_CONF" 2>/dev/null; then
        cat >> "$HYPRLAND_CONF" << 'EOF'

# DLM Download Manager
bind = SUPER, D, exec, kitty --class dlm -e dlm
windowrulev2 = float, class:^(dlm)$
windowrulev2 = size 900 550, class:^(dlm)$
windowrulev2 = center, class:^(dlm)$
EOF
        echo "🖥️  Hyprland keybinding ditambahkan (SUPER+D)"
    fi
fi

# Install optional dependencies
echo ""
echo "📋 Optional dependencies:"
echo "   wl-clipboard  → clipboard monitor"
echo "   dunst/mako    → desktop notifications"
echo ""
if command -v pacman >/dev/null 2>&1; then
    read -p "Install optional deps dengan pacman? [y/N] " -n 1 -r
    echo
    if [[ $REPLY =~ ^[Yy]$ ]]; then
        sudo pacman -S --needed wl-clipboard dunst
    fi
else
    echo "pacman tidak ditemukan; install wl-clipboard dan dunst/mako dengan package manager Anda."
fi

echo ""
echo "✅ DLM v0.6.0 installed successfully!"
echo ""
echo "Usage:"
echo "  dlm                    → buka TUI"
echo "  SUPER+D (Hyprland)     → buka di floating window"
echo ""
echo "Config: $CONFIG_DIR/config.toml"
echo "Data:   $CONFIG_DIR/dlm.db"
