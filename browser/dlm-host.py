#!/usr/bin/env python3
"""DLM Native Messaging Host.

Jembatan antara browser (Chrome/Firefox) dan aplikasi DLM:
- Dari browser  : protokol native messaging = 4-byte length (little-endian)
                  diikuti payload JSON, via stdin/stdout.
- Ke aplikasi   : Unix socket DLM, protokol line-based (1 baris JSON,
                  dibalas 1 baris JSON), sama seperti src/server.rs.

Tanpa dependensi eksternal (hanya Python 3 stdlib, menggantikan socat).
"""

import json
import os
import socket
import struct
import sys

MAX_MESSAGE = 1024 * 1024  # 1 MB, batas keamanan ukuran pesan browser
TIMEOUT = 5                # detik, timeout koneksi ke socket DLM


def socket_path():
    """Samakan prioritas dengan socket_path() di src/server.rs."""
    override = os.environ.get("DLM_SOCKET_PATH")
    if override:
        return override
    runtime = os.environ.get("XDG_RUNTIME_DIR")
    if runtime:
        return os.path.join(runtime, "dlm.sock")
    cache = os.environ.get("XDG_CACHE_HOME")
    if not cache:
        home = os.path.expanduser("~")
        if home and home != "/":
            cache = os.path.join(home, ".cache")
    if cache:
        return os.path.join(cache, "dlm.sock")
    return "/tmp/dlm.sock"


def read_message():
    """Baca satu pesan native messaging dari browser.

    Return None jika browser menutup koneksi (EOF normal).
    """
    header = sys.stdin.buffer.read(4)
    if not header:
        return None  # EOF — browser menutup port, keluar dengan bersih
    if len(header) < 4:
        return None
    (length,) = struct.unpack("<I", header)
    if length > MAX_MESSAGE:
        raise ValueError("pesan melebihi %d byte" % MAX_MESSAGE)
    payload = sys.stdin.buffer.read(length)
    if len(payload) < length:
        return None
    return json.loads(payload.decode("utf-8"))


def send_message(obj):
    """Kirim satu pesan native messaging ke browser."""
    data = json.dumps(obj).encode("utf-8")
    sys.stdout.buffer.write(struct.pack("<I", len(data)))
    sys.stdout.buffer.write(data)
    sys.stdout.buffer.flush()


def forward_to_dlm(url):
    """Kirim URL ke aplikasi DLM via Unix socket, kembalikan responsnya."""
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sock.settimeout(TIMEOUT)
    try:
        sock.connect(socket_path())
        request = (json.dumps({"url": url}) + "\n").encode("utf-8")
        sock.sendall(request)
        reader = sock.makefile("rb")
        line = reader.readline(64 * 1024)
        if not line:
            return {"status": "error", "msg": "DLM tidak mengirim respons"}
        response = json.loads(line.decode("utf-8", "replace").strip())
        return response if isinstance(response, dict) else {"status": "ok"}
    finally:
        sock.close()


def describe_os_error(e):
    if isinstance(e, FileNotFoundError):
        return "aplikasi DLM tidak berjalan (socket tidak ditemukan)"
    if isinstance(e, ConnectionRefusedError):
        return "aplikasi DLM tidak merespons (koneksi ditolak)"
    if isinstance(e, socket.timeout):
        return "aplikasi DLM tidak merespons (timeout)"
    return str(e)


def main():
    while True:
        try:
            message = read_message()
        except (ValueError, json.JSONDecodeError) as e:
            send_message({"status": "error", "msg": "pesan tidak valid: %s" % e})
            continue
        except Exception as e:  # jangan sampai host mati tanpa respons
            send_message({"status": "error", "msg": str(e)})
            continue

        if message is None:
            break  # browser menutup koneksi

        url = message.get("url", "") if isinstance(message, dict) else ""
        if not isinstance(url, str) or not url.startswith(("http://", "https://")):
            send_message({"status": "error", "msg": "url tidak valid"})
            continue

        try:
            send_message(forward_to_dlm(url))
        except Exception as e:
            send_message({"status": "error", "msg": describe_os_error(e)})


if __name__ == "__main__":
    main()
