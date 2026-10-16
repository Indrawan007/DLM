#!/usr/bin/env bash
# Launch DLM in a Kitty window on the configured Hyprland workspace.
# Usage: bind = SUPER, D, exec, ~/.config/dlm/dlm.sh
set -u

if ! command -v kitty >/dev/null 2>&1; then
    echo "DLM launcher requires kitty." >&2
    exit 1
fi

config_home=${XDG_CONFIG_HOME:-"$HOME/.config"}
config_file="$config_home/dlm/config.toml"
workspace="special:dlm"
window_size="900 550"
float_window=true

if [[ -f "$config_file" ]]; then
    read_config_value() {
        awk -F' = ' -v key="$1" '
            /^\[hyprland\]$/ { in_hyprland = 1; next }
            /^\[/ { in_hyprland = 0 }
            in_hyprland && $1 == key {
                value = $2
                gsub(/"/, "", value)
                print value
                exit
            }
        ' "$config_file"
    }
    workspace=$(read_config_value workspace || true)
    window_size=$(read_config_value window_size || true)
    float_window=$(read_config_value float_window || true)
    workspace=${workspace:-special:dlm}
    window_size=${window_size:-"900 550"}
    float_window=${float_window:-true}
fi

if [[ ! "$workspace" =~ ^[[:alnum:]_.:-]+$ ]]; then
    workspace="special:dlm"
fi
read -r width height <<< "$window_size"
if [[ ! "$width" =~ ^[0-9]{1,5}$ || ! "$height" =~ ^[0-9]{1,5}$ ]]; then
    width=900
    height=550
else
    width=$((10#$width))
    height=$((10#$height))
    if (( width < 1 || height < 1 )); then
        width=900
        height=550
    fi
fi

if command -v hyprctl >/dev/null 2>&1; then
    dispatch="[workspace $workspace"
    if [[ "$float_window" == "true" ]]; then
        dispatch+=";float"
    fi
    dispatch+=";size $width $height;center]"
    if hyprctl dispatch exec "$dispatch kitty --class dlm -e dlm" 2>/dev/null; then
        exit 0
    fi
fi

exec kitty --class dlm -e dlm
