#!/bin/bash
# DLM Native Messaging Host
# Membaca JSON dari stdin (browser), forward ke Unix socket

SOCKET="${XDG_RUNTIME_DIR:-/tmp}/dlm.sock"

while read -r length; do
    # Chrome/Firefox kirim 4-byte length header (native endian)
    # Untuk simplicity, baca line-based
    read -r message
    if [ -n "$message" ]; then
        echo "$message" | socat - UNIX-CONNECT:"$SOCKET" 2>/dev/null
    fi
done
