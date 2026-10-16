#!/usr/bin/env python3
"""Test otomatis untuk dlm-host.py (tanpa perlu browser & aplikasi DLM).

Memakai mock Unix socket server yang meniru protokol src/server.rs
(line-based JSON), dan berbicara dengan host memakai framing native
messaging seperti yang dilakukan Chrome/Firefox.

Jalankan:  python3 test_host.py
"""

import json
import os
import socket
import struct
import subprocess
import sys
import threading

sys.dont_write_bytecode = True  # jangan tinggalkan __pycache__

BASE_DIR = os.path.dirname(os.path.abspath(__file__))
HOST = os.path.join(BASE_DIR, "dlm-host.py")
SOCK = "/tmp/dlm-test.sock"

os.environ["DLM_SOCKET_PATH"] = SOCK


def framed(obj):
    """Encode pesan seperti browser: 4-byte LE length + JSON."""
    data = json.dumps(obj).encode()
    return struct.pack("<I", len(data)) + data


def read_reply(proc):
    header = proc.stdout.read(4)
    assert header and len(header) == 4, "host tidak membalas dengan framing 4-byte"
    (length,) = struct.unpack("<I", header)
    return json.loads(proc.stdout.read(length))


def start_server(reply=b'{"status":"ok"}\n', seen=None):
    """Mock server yang meniru src/server.rs (baca 1 baris, balas 1 baris)."""
    try:
        os.unlink(SOCK)
    except FileNotFoundError:
        pass
    srv = socket.socket(socket.AF_UNIX)
    srv.bind(SOCK)
    srv.listen(4)
    stop = threading.Event()

    def loop():
        srv.settimeout(0.2)
        while not stop.is_set():
            try:
                conn, _ = srv.accept()
            except socket.timeout:
                continue
            line = conn.makefile("rb").readline()
            if seen is not None:
                seen.append(line.decode().strip())
            conn.sendall(reply)
            conn.close()

    threading.Thread(target=loop, daemon=True).start()
    return srv, stop


def spawn():
    return subprocess.Popen([sys.executable, HOST],
                            stdin=subprocess.PIPE, stdout=subprocess.PIPE)


def main():
    # 1. Alur sukses: framing benar, JSON diteruskan line-based, respons balik
    seen = []
    srv, stop = start_server(seen=seen)
    p = spawn()
    p.stdin.write(framed({"url": "https://example.com/file.zip"}))
    p.stdin.flush()
    r = read_reply(p)
    assert r == {"status": "ok"}, r
    assert seen and json.loads(seen[0])["url"] == "https://example.com/file.zip"
    assert seen[0].endswith("}") and "\n" not in seen[0], "payload harus 1 baris"
    print("PASS 1: pesan diteruskan ke socket & respons ber-framing benar ->", r)

    # 2. Port persisten + validasi URL
    p.stdin.write(framed({"url": "https://example.com/a.iso"}))
    p.stdin.flush()
    p.stdin.write(framed({"url": "ftp://nope"}))
    p.stdin.flush()
    assert read_reply(p) == {"status": "ok"}
    r = read_reply(p)
    assert r["status"] == "error" and "url" in r["msg"], r
    print("PASS 2: multi-pesan 1 sesi OK; URL non-http ditolak ->", r)

    # 3. Keluar bersih saat browser menutup port
    p.stdin.close()
    p.wait(timeout=5)
    assert p.returncode == 0, p.returncode
    print("PASS 3: host exit 0 saat koneksi browser ditutup")
    stop.set()
    srv.close()

    # 4. Aplikasi DLM tidak berjalan -> error terstruktur, bukan crash
    try:
        os.unlink(SOCK)
    except FileNotFoundError:
        pass
    p = spawn()
    p.stdin.write(framed({"url": "https://example.com/x"}))
    p.stdin.flush()
    r = read_reply(p)
    assert r["status"] == "error" and "tidak berjalan" in r["msg"], r
    print("PASS 4: error terstruktur saat socket tidak ada ->", r)
    p.stdin.close()

    # 5. Respons error dari aplikasi DLM diteruskan apa adanya
    srv, stop = start_server(reply=b'{"status":"error","msg":"invalid url"}\n')
    p = spawn()
    p.stdin.write(framed({"url": "https://example.com/y"}))
    p.stdin.flush()
    r = read_reply(p)
    assert r == {"status": "error", "msg": "invalid url"}, r
    print("PASS 5: respons error DLM diteruskan ->", r)
    p.stdin.close()
    stop.set()
    srv.close()

    # 6. Fallback lokasi socket mengikuti server.rs
    env = dict(os.environ)
    for k in ("DLM_SOCKET_PATH", "XDG_RUNTIME_DIR", "XDG_CACHE_HOME"):
        env.pop(k, None)
    out = subprocess.run(
        [sys.executable, "-c",
         "import sys; sys.dont_write_bytecode=True; sys.path.insert(0, %r);"
         "from importlib.machinery import SourceFileLoader;"
         "m = SourceFileLoader('h', %r).load_module();"
         "print(m.socket_path())" % (BASE_DIR, HOST)],
        env=env, capture_output=True, text=True)
    expected = os.path.join(os.path.expanduser("~"), ".cache", "dlm.sock")
    assert out.stdout.strip() == expected, out.stdout
    print("PASS 6: fallback socket path =", out.stdout.strip())

    print("\nSEMUA TEST LULUS ✅")


if __name__ == "__main__":
    main()
