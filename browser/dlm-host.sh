#!/bin/sh
# Native messaging manifests point here; the Python host implements the
# browser's 4-byte length-prefixed stdin/stdout protocol.
set -eu
SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
exec python3 "$SCRIPT_DIR/dlm-host.py"

