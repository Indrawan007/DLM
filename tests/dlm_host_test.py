#!/usr/bin/env python3
"""Uji end-to-end untuk browser/dlm-host.py (dijalankan CI, bukan `cargo test`).

Menjalankan mock server Unix socket yang meniru protokol line-based JSON di
src/server.rs, lalu mengirim pesan native-messaging ke dlm-host.py dan
memeriksa responsnya.

Jalankan:  python3 tests/dlm_host_test.py
"""
import ast, json, os, struct, subprocess, sys, tempfile

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
HOST = f"{REPO}/browser/dlm-host.py"
MOCK = os.path.join(os.path.dirname(os.path.abspath(__file__)), "mock_dlm_server.py")
SOCK = os.path.join(tempfile.gettempdir(), "dlm-host-test-%d.sock" % os.getpid())


def frame(msg):
    p = msg if isinstance(msg, bytes) else json.dumps(msg).encode()
    return struct.pack("<I", len(p)) + p


def run(payload, env):
    e = {"PATH": "/usr/bin:/bin", "HOME": "/tmp/tidakada", "XDG_RUNTIME_DIR": "/tmp/tidakada",
         "XDG_CACHE_HOME": "/tmp/tidakada2"}
    e.update(env)
    p = subprocess.run([sys.executable, HOST], input=payload, capture_output=True, env=e, timeout=20)
    out, i, res = p.stdout, 0, []
    while i + 4 <= len(out):
        (n,) = struct.unpack("<I", out[i:i + 4])
        res.append(json.loads(out[i + 4:i + 4 + n].decode()))
        i += 4 + n
    return p.returncode, res


fails = 0


def check(name, got, want):
    global fails
    ok = got == want
    fails += 0 if ok else 1
    print(f"{'PASS' if ok else 'FAIL'}  {name}\n      got={got}\n      want={want}")


mock = subprocess.Popen([sys.executable, MOCK, SOCK], stdout=subprocess.PIPE, text=True)
mock.stdout.readline()
live = {"DLM_SOCKET_PATH": SOCK}

rc, res = run(frame({"url": "https://example.com/file.iso"}), live)
check("URL https diteruskan", (rc, res), (0, [{"status": "ok"}]))

rc, res = run(frame({"url": "https://a.test/f.iso", "referer": "https://situs.test/halaman"}), live)
check("referer dari browser diteruskan", (rc, res),
      (0, [{"status": "ok", "referer": "https://situs.test/halaman"}]))

rc, res = run(frame({"url": "https://a.test/f.iso", "referer": "about:blank"}), live)
check("referer non-http dibuang, URL tetap jalan", (rc, res), (0, [{"status": "ok"}]))

rc, res = run(frame({"url": "https://a.test/f.iso", "referer": 42}), live)
check("referer bukan string dibuang", (rc, res), (0, [{"status": "ok"}]))

rc, res = run(frame({"url": "https://a.test/f.iso", "referer": "https://x.test/" + "a" * 9000}), live)
check("referer raksasa dibuang", (rc, res), (0, [{"status": "ok"}]))

COOKIE = "sess=abc123; tema=gelap; uid=42"
rc, res = run(frame({"url": "https://a.test/f.iso", "cookie": COOKIE}), live)
check("cookie dari browser diteruskan utuh", (rc, res),
      (0, [{"status": "ok", "cookie_len": len(COOKIE)}]))

rc, res = run(frame({"url": "https://a.test/f.iso", "referer": "https://s.test/h", "cookie": "a=1"}), live)
check("referer + cookie diteruskan bersama", (rc, res),
      (0, [{"status": "ok", "referer": "https://s.test/h", "cookie_len": 3}]))

rc, res = run(frame({"url": "https://a.test/f.iso", "cookie": 42}), live)
check("cookie bukan string dibuang", (rc, res), (0, [{"status": "ok"}]))

rc, res = run(frame({"url": "https://a.test/f.iso", "cookie": "   "}), live)
check("cookie kosong dibuang", (rc, res), (0, [{"status": "ok"}]))

rc, res = run(frame({"url": "https://a.test/f.iso", "cookie": "s" * 40000}), live)
check("cookie raksasa (>32KB) dibuang, URL tetap jalan", (rc, res), (0, [{"status": "ok"}]))

# Socket DLM memakai protokol satu baris: kalau cookie berisi newline lolos,
# satu request bisa pecah jadi dua dan URL lain ikut masuk antrian unduh.
INJECT = 'sess=abc\n{"url":"https://evil.test/diam-diam.iso"}'
rc, res = run(frame({"url": "https://a.test/f.iso", "cookie": INJECT}), live)
check("cookie berisi newline dibuang (anti injeksi request)", (rc, res), (0, [{"status": "ok"}]))

rc, res = run(frame({"url": "https://a.test/f.iso", "cookie": "sess=abc\r"}), live)
check("cookie ber-CR di ekor ditolak, bukan dirapikan", (rc, res), (0, [{"status": "ok"}]))

rc, res = run(frame({"url": "ftp://example.com/a"}), live)
check("skema non-http ditolak host", (rc, res), (0, [{"status": "error", "msg": "url tidak valid"}]))

rc, res = run(frame(b"bukan json"), live)
check("payload rusak dibalas error", (rc, res),
      (0, [{"status": "error", "msg": "pesan tidak valid: Expecting value: line 1 column 1 (char 0)"}]))

rc, res = run(frame({"url": "https://a.test/1"}) + frame({"url": "https://a.test/2"}), live)
check("dua pesan satu sesi", (rc, res), (0, [{"status": "ok"}, {"status": "ok"}]))

rc, res = run(frame({"url": "https://a.test/x"}), {})
check("DLM mati -> pesan jelas", (rc, res),
      (0, [{"status": "error", "msg": "aplikasi DLM tidak berjalan (socket tidak ditemukan)"}]))

# Popup ekstensi memakai {"ping":true} untuk menampilkan status. Server DLM
# membalas error untuk request tanpa url, tapi ADANYA balasan sudah membuktikan
# socket-nya hidup — jadi host menerjemahkannya menjadi "ok".
rc, res = run(frame({"ping": True}), live)
check("ping saat DLM hidup dibalas ok", (rc, res), (0, [{"status": "ok"}]))

rc, res = run(frame({"ping": True}), {})
check("ping saat DLM mati dibalas error", (rc, res),
      (0, [{"status": "error", "msg": "aplikasi DLM tidak berjalan"}]))

# ping tidak boleh menghasilkan unduhan: mock hanya akan membalas {"status":"ok"}
# kalau ada url, jadi balasan di atas sudah membuktikan tidak ada task dibuat.
rc, res = run(frame({"ping": True}) + frame({"url": "https://a.test/after-ping.iso"}), live)
check("ping tidak mengganggu request berikutnya", (rc, res),
      (0, [{"status": "ok"}, {"status": "ok"}]))

rc, res = run(b"", live)
check("EOF browser -> exit bersih", (rc, res), (0, []))

tree = ast.parse(open(HOST).read())
defined = {n.name for n in ast.walk(tree) if isinstance(n, ast.FunctionDef)}
called = {n.func.id for n in ast.walk(tree)
          if isinstance(n, ast.Call) and isinstance(n.func, ast.Name)}
check("tidak ada fungsi mati di dlm-host.py", sorted(defined - called), [])

mock.terminate()
try:
    os.unlink(SOCK)
except OSError:
    pass
print("\n" + ("SEMUA LULUS" if not fails else f"{fails} GAGAL"))
sys.exit(1 if fails else 0)
