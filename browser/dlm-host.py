#!/usr/bin/env python3
"""Chrome/Firefox native-messaging host for DLM."""

import json
import os
import socket
import struct
import sys
from pathlib import Path
from urllib.parse import urlsplit

MAX_MESSAGE_BYTES = 1024 * 1024
MAX_SOCKET_RESPONSE_BYTES = 8192
HOST_NAME = "com.dlm.downloader"


def read_exact(stream, size):
    chunks = []
    remaining = size
    while remaining:
        chunk = stream.read(remaining)
        if not chunk:
            return None
        chunks.append(chunk)
        remaining -= len(chunk)
    return b"".join(chunks)


def read_message():
    header = read_exact(sys.stdin.buffer, 4)
    if header is None:
        return None
    length = int.from_bytes(header, byteorder=sys.byteorder, signed=False)
    if length > MAX_MESSAGE_BYTES:
        return {"_error": "native message too large"}
    payload = read_exact(sys.stdin.buffer, length)
    if payload is None:
        return {"_error": "truncated native message"}
    try:
        value = json.loads(payload.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError):
        return {"_error": "invalid JSON message"}
    return value


def write_message(value):
    payload = json.dumps(value, separators=(",", ":")).encode("utf-8")
    sys.stdout.buffer.write(len(payload).to_bytes(4, byteorder=sys.byteorder, signed=False))
    sys.stdout.buffer.write(payload)
    sys.stdout.buffer.flush()


def socket_path():
    override = os.environ.get("DLM_SOCKET")
    if override:
        return Path(override)
    runtime_dir = os.environ.get("XDG_RUNTIME_DIR")
    if runtime_dir:
        return Path(runtime_dir) / "dlm.sock"
    cache_dir = os.environ.get("XDG_CACHE_HOME")
    if cache_dir:
        base = Path(cache_dir)
    else:
        base = Path.home() / ".cache"
    return base / "dlm" / "dlm.sock"


def is_http_url(value):
    if not isinstance(value, str) or len(value) > 8192:
        return False
    try:
        parsed = urlsplit(value)
    except ValueError:
        return False
    return parsed.scheme.lower() in ("http", "https") and bool(parsed.netloc)


def send_to_dlm(url):
    path = socket_path()
    request = json.dumps({"url": url}, separators=(",", ":")).encode("utf-8") + b"\n"
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as connection:
        connection.settimeout(5)
        connection.connect(str(path))
        connection.sendall(request)
        connection.shutdown(socket.SHUT_WR)
        response = bytearray()
        while len(response) <= MAX_SOCKET_RESPONSE_BYTES:
            chunk = connection.recv(4096)
            if not chunk:
                break
            response.extend(chunk)
        if len(response) > MAX_SOCKET_RESPONSE_BYTES:
            raise ValueError("socket response too large")
    return json.loads(response.decode("utf-8"))


def handle_message(message):
    if not isinstance(message, dict):
        return {"status": "error", "msg": "message must be a JSON object"}
    if "_error" in message:
        return {"status": "error", "msg": message["_error"]}
    url = message.get("url")
    if not is_http_url(url):
        return {"status": "error", "msg": "invalid HTTP(S) URL"}
    try:
        response = send_to_dlm(url)
        if not isinstance(response, dict):
            return {"status": "error", "msg": "invalid response from DLM"}
        return response
    except (OSError, TimeoutError, ValueError, json.JSONDecodeError) as error:
        return {"status": "error", "msg": str(error)}


def main():
    message = read_message()
    if message is None:
        return 0
    try:
        response = handle_message(message)
    except Exception as error:  # never exit silently: the extension needs an answer
        print(f"{HOST_NAME}: unexpected error: {error!r}", file=sys.stderr)
        response = {"status": "error", "msg": f"native host error: {error}"}
    try:
        write_message(response)
    except (BrokenPipeError, OSError) as error:
        print(f"{HOST_NAME}: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
