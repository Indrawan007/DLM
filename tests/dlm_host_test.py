#!/usr/bin/env python3
"""Uji end-to-end untuk browser/dlm-host.py (dijalankan CI, bukan `cargo test`).

Menjalankan mock server Unix socket yang meniru protokol line-based JSON di
src/server.rs, lalu mengirim pesan native-messaging ke dlm-host.py dan
memeriksa responsnya.

Jalankan:  python3 tests/dlm_host_test.py
"""
import ast, json, os, shutil, struct, subprocess, sys, tempfile, time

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

rc, res = run(frame({"url": "https://a.test/f.iso", "referer": "https://x.test/a\r\nb"}), live)
check("referer dengan CR/LF dibuang", (rc, res), (0, [{"status": "ok"}]))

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

HINT = "Belajar Rust — Episode 3"
rc, res = run(frame({"url": "https://a.test/v", "filename_hint": HINT}), live)
check("nama berkas usulan diteruskan utuh", (rc, res),
      (0, [{"status": "ok", "filename_hint": HINT}]))

rc, res = run(frame({"url": "https://a.test/v", "referer": "https://s.test/h",
                     "cookie": "a=1", "filename_hint": "Klip"}), live)
check("referer + cookie + filename_hint diteruskan bersama", (rc, res),
      (0, [{"status": "ok", "referer": "https://s.test/h", "cookie_len": 3,
            "filename_hint": "Klip"}]))

rc, res = run(frame({"url": "https://a.test/v", "filename_hint": 42}), live)
check("filename_hint bukan string dibuang", (rc, res), (0, [{"status": "ok"}]))

rc, res = run(frame({"url": "https://a.test/v", "filename_hint": "   "}), live)
check("filename_hint kosong dibuang", (rc, res), (0, [{"status": "ok"}]))

# Batasnya BYTE UTF-8, sama seperti MAX_HINT_LEN di Rust: 100 karakter emoji
# hanya 100 char tapi 400 byte, dan harus ditolak.
rc, res = run(frame({"url": "https://a.test/v", "filename_hint": "🎬" * 100}), live)
check("filename_hint >256 byte dibuang walau jumlah karakternya kecil", (rc, res),
      (0, [{"status": "ok"}]))

rc, res = run(frame({"url": "https://a.test/v", "filename_hint": "a" * 256}), live)
check("filename_hint tepat 256 byte masih diterima", (rc, res),
      (0, [{"status": "ok", "filename_hint": "a" * 256}]))

# Alasan yang sama dengan cookie: satu baris per request, jadi newline di
# dalam hint bisa memecah request dan menyelundupkan URL kedua.
rc, res = run(frame({"url": "https://a.test/v",
                     "filename_hint": 'a\n{"url":"https://evil.test/x"}'}), live)
check("filename_hint berisi newline dibuang (anti injeksi request)", (rc, res),
      (0, [{"status": "ok"}]))

rc, res = run(frame({"url": "https://a.test/v", "filename_hint": "judul\r"}), live)
check("filename_hint ber-CR ditolak, bukan dirapikan", (rc, res), (0, [{"status": "ok"}]))

# Host SENGAJA meneruskan traversal apa adanya; yang memotongnya adalah DLM
# (sanitize_filename di src/download.rs). Mock di sini meniru DLM, jadi gema
# yang kembali adalah bentuk akhirnya. Aturan potongnya sendiri dijaga unit
# test Rust `filename_hint_keeps_only_the_last_path_component`.
# Batas bitrate pilihan user dari panel (M4 butir 4b). Angka ini satu-satunya
# jalur kualitas dari browser ke DLM: kalau hilang di host, unduhannya tetap
# jalan — hanya saja selalu berkualitas penuh, dan user tidak pernah diberi tahu
# bahwa pilihannya tidak dipakai.
rc, res = run(frame({"url": "https://a.test/v.m3u8", "max_bandwidth": 1500000}), live)
check("batas bitrate dari panel diteruskan", (rc, res),
      (0, [{"status": "ok", "max_bandwidth": 1500000}]))

rc, res = run(frame({"url": "https://a.test/v.m3u8", "max_bandwidth": 2000000000}), live)
check("batas atas persis masih diterima", (rc, res),
      (0, [{"status": "ok", "max_bandwidth": 2000000000}]))

rc, res = run(frame({"url": "https://a.test/v.m3u8", "referer": "https://situs.test/nonton",
                     "filename_hint": "Judul", "max_bandwidth": 800000}), live)
check("batas bitrate ikut bersama referer dan nama usulan", (rc, res),
      (0, [{"status": "ok", "referer": "https://situs.test/nonton",
            "filename_hint": "Judul", "max_bandwidth": 800000}]))

# 0 bukan "tidak memilih": bagi DLM itu batas yang tidak bisa dipenuhi variant
# mana pun, dan hasilnya kualitas TERENDAH. Jadi host tidak meneruskannya.
rc, res = run(frame({"url": "https://a.test/v.m3u8", "max_bandwidth": 0}), live)
check("batas 0 dibuang, bukan diteruskan", (rc, res), (0, [{"status": "ok"}]))

for junk in (-1, 1.5, "1500000", None, True, 5_000_000_000, [], {"a": 1}):
    rc, res = run(frame({"url": "https://a.test/v.m3u8", "max_bandwidth": junk}), live)
    check(f"batas tidak masuk akal dibuang: {junk!r}", (rc, res), (0, [{"status": "ok"}]))

# Pecahan yang sebenarnya bulat datang wajar dari JavaScript (tidak punya tipe
# bilangan bulat), jadi host membulatkannya dan DLM menerima satu bilangan bulat.
rc, res = run(frame({"url": "https://a.test/v.m3u8", "max_bandwidth": 1500000.0}), live)
check("pecahan bulat dibulatkan, bukan dibuang", (rc, res),
      (0, [{"status": "ok", "max_bandwidth": 1500000}]))

for bad in (float("inf"), float("-inf"), float("nan")):
    rc, res = run(frame({"url": "https://a.test/v", "max_bandwidth": bad}), live)
    check(f"bitrate non-finite {bad!r} dibuang tanpa mematikan host", (rc, res),
          (0, [{"status": "ok"}]))

rc, res = run(frame({"url": "https://a.test/v", "filename_hint": "\ud800"}), live)
check("surrogate pada filename_hint dibuang tanpa mematikan host", (rc, res),
      (0, [{"status": "ok"}]))

rc, res = run(frame({"url": "https://a.test/\ud800"}), live)
check("surrogate pada URL ditolak tanpa mematikan host", (rc, res),
      (0, [{"status": "error", "msg": "url tidak valid"}]))

rc, res = run(frame({"url": "https://a.test/v", "filename_hint": "../../.bashrc"}), live)
check("path traversal dipotong jadi nama polos oleh DLM", (rc, res),
      (0, [{"status": "ok", "filename_hint": ".bashrc"}]))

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

ua_ok = "Mozilla/5.0 (X11; Linux x86_64) Gecko/20100101 Firefox/135.0"
rc, res = run(frame({"url": "https://a.test/ua", "user_agent": ua_ok}), live)
check("user_agent sah diteruskan ke DLM", (rc, res),
      (0, [{"status": "ok", "user_agent": ua_ok}]))

for label, bad_ua in [
    ("CR/LF", "Mozilla/5.0\r\nInject: 1"),
    ("kosong", "   "),
    ("oversized", "A" * 513),
    ("bukan string", 123),
]:
    rc, res = run(frame({"url": "https://a.test/ua-bad", "user_agent": bad_ua}), live)
    check(f"user_agent cacat ({label}) dibuang tapi URL tetap diterima", (rc, res),
          (0, [{"status": "ok"}]))

rc, res = run(frame({"ping": True}), {})
check("ping saat DLM mati dibalas error", (rc, res),
      (0, [{"status": "error", "msg": "aplikasi DLM tidak berjalan"}]))

rc, res = run(frame({"ping": True}) + frame({"url": "https://a.test/setelah-ping"}), live)
check("ping diikuti URL dalam sesi yang sama", (rc, res),
      (0, [{"status": "ok"}, {"status": "ok"}]))

rc, res = run(frame({"url": "https://a.test/f.iso", "takeover": True}), live)
check("takeover diteruskan ke DLM", (rc, res), (0, [{"status": "ok", "takeover": True}]))

rc, res = run(frame({"url": "https://a.test/f.iso", "takeover": "ya"}), live)
check("takeover bukan boolean dibuang", (rc, res), (0, [{"status": "ok"}]))

# Takeover dijawab sesudah DLM memeriksa URL-nya. Host yang menyerah duluan
# membuat browser melanjutkan unduhan yang sebentar lagi diterima DLM juga.
rc, res = run(frame({"url": "https://a.test/probe-lama", "takeover": True}), live)
check("takeover menunggu probe yang lama", (rc, res),
      (0, [{"status": "ok", "takeover": True}]))

# Kandidat kedua menunjuk socket yang sama. Mencobanya sesudah request pertama
# terkirim berarti DLM menerima URL yang sama dua kali.
cache = tempfile.mkdtemp()
os.symlink(SOCK, os.path.join(cache, "dlm.sock"))
start = time.monotonic()
rc, res = run(frame({"url": "https://a.test/probe-lama"}), {**live, "XDG_CACHE_HOME": cache})
check("timeout sesudah terkirim tidak dicoba ke socket lain",
      (rc, res, time.monotonic() - start < 8),
      (0, [{"status": "error", "msg": "aplikasi DLM tidak merespons (timeout)"}], True))
shutil.rmtree(cache)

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
