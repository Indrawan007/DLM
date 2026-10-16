#!/bin/bash
# DLM launcher for Hyprland
# Usage: bind = SUPER, D, exec, ~/.config/dlm/dlm.sh

# Move to special workspace (scratchpad)
hyprctl dispatch exec "[workspace special:dlm float;size 900 550;center] \
    kitty --class dlm -e dlm" 2>/dev/null

# Fallback jika hyprctl gagal
if [ $? -ne 0 ]; then
    kitty --class dlm -e dlm &
fi
