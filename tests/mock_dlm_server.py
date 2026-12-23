"""Mock DLM TUI: meniru protokol Unix socket di src/server.rs (line-based JSON)."""
import json, os, socket, sys, threading
import time

# Batas-batas ini HARUS sama dengan src/server.rs dan src/download.rs. Kalau
# melenceng, test E2E bisa lulus padahal server aslinya menolak request itu.
MAX_LINE = 65536     # src/server.rs  MAX_LINE  (batas alokasi satu baris)
MAX_URL = 8192       # src/server.rs  MAX_URL
MAX_REFERER = 8192   # src/server.rs  MAX_REFERER
MAX_COOKIE = 32768   # src/download.rs MAX_COOKIE_LEN
MAX_HINT = 256       # src/download.rs MAX_HINT_LEN
MAX_BANDWIDTH = 2_000_000_000   # src/server.rs MAX_BANDWIDTH_LIMIT
MAX_USER_AGENT = 512            # src/download.rs MAX_USER_AGENT_LEN

path = sys.argv[1]
try: os.unlink(path)
except FileNotFoundError: pass
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(path); srv.listen(5)
print("MOCK_LISTENING", path, flush=True)


def clean_cookie(value):
    """Meniru `Cookie::parse` di src/download.rs."""
    if not isinstance(value, str):
        return None
    if any(ord(c) < 0x20 or ord(c) == 0x7F for c in value):
        return None
    value = value.strip()
    if not value or len(value.encode("utf-8")) > MAX_COOKIE:
        return None
    return value


def clean_filename_hint(value):
    """Meniru `FilenameHint::parse` + `sanitize_filename` di src/download.rs.

    Urutannya harus sama: karakter kontrol dan panjang diperiksa pada nilai
    MENTAH, baru komponen path terakhir diambil. Kebalikannya akan menerima
    nilai yang DLM asli tolak, dan test E2E jadi membuktikan hal yang salah.

    Yang SENGAJA tidak ditiru: pemotongan ke 200 byte oleh `truncate_filename`.
    Mock ini hanya perlu menolak apa yang DLM tolak; kalau test butuh
    memastikan pemotongan, itu urusan unit test Rust.
    """
    if not isinstance(value, str):
        return None
    if any(ord(c) < 0x20 or 0x7F <= ord(c) <= 0x9F for c in value):
        return None
    if len(value.encode("utf-8")) > MAX_HINT:
        return None
    leaf = value.strip().replace("\\", "/").rsplit("/", 1)[-1].strip()
    if not leaf or leaf in (".", ".."):
        return None
    return leaf


def clean_max_bandwidth(value):
    """Meniru `as_u64()` + filter di src/server.rs.

    serde_json hanya memberi u64 untuk bilangan bulat non-negatif yang muat,
    jadi di Rust `1.5`, `"1500000"`, `-1`, dan `true` semuanya jadi None.
    Di Python `isinstance(True, int)` benar, jadi bool ditolak eksplisit.
    """
    if isinstance(value, bool) or not isinstance(value, int):
        return None
    if value <= 0 or value > MAX_BANDWIDTH:
        return None
    return value


def clean_user_agent(value):
    """Meniru `clean_user_agent` di src/download.rs."""
    if not isinstance(value, str):
        return None
    if any(ord(c) < 0x20 or 0x7F <= ord(c) <= 0x9F for c in value):
        return None
    value = value.strip()
    if not value or len(value.encode("utf-8")) > MAX_USER_AGENT:
        return None
    return value


def parse_request(s):
    """Sama dengan `parse_request` di src/server.rs.

    Kembalikan (url, referer, cookie, filename_hint, max_bandwidth).

    Mock ini harus meniru parser aslinya (json.loads), bukan mencari substring
    '"url"' secara manual — parser naif seperti itu justru sudah dibuang dari
    server.rs karena bisa diinjeksi lewat value JSON lain. Kalau mock-nya
    berbeda, test E2E bisa lulus padahal perilaku aslinya lain.

    Referer yang bukan http(s), cookie yang cacat, dan nama berkas usulan yang
    cacat semuanya dibuang, tapi URL-nya tetap diterima: unduhannya sendiri
    sah, hanya tambahan dari browser yang tidak bisa dipakai.
    """
    s = s.strip()
    if not s:
        return None, None, None, None, None, None
    if s.startswith("{"):
        try:
            data = json.loads(s)
        except ValueError:
            return None, None, None, None, None, None
        if not isinstance(data, dict):
            return None, None, None, None, None, None
        url = data.get("url")
        url = url if isinstance(url, str) else None
        referer = data.get("referer")
        if (
            isinstance(referer, str)
            and not any(ord(c) < 0x20 or 0x7F <= ord(c) <= 0x9F for c in referer)
            and referer.strip().startswith(("http://", "https://"))
        ):
            referer = referer.strip()
            if len(referer.encode("utf-8")) > MAX_REFERER:
                referer = None
        else:
            referer = None
        return (
            url,
            referer,
            clean_cookie(data.get("cookie")),
            clean_filename_hint(data.get("filename_hint")),
            clean_max_bandwidth(data.get("max_bandwidth")),
            clean_user_agent(data.get("user_agent")),
        )
    if s.startswith(("http://", "https://")):
        return s, None, None, None, None, None
    return None, None, None, None, None, None


def handle(c):
    f = c.makefile("rwb")
    # readline(size) meniru `BufReader::take(MAX_LINE + 1)` di server.rs:
    # alokasi dibatasi SEBELUM panjangnya diperiksa, bukan sesudah.
    line = f.readline(MAX_LINE + 1)
    if line:
        if len(line) > MAX_LINE:
            reply = {"status": "error", "msg": "url too long"}
        else:
            url, referer, cookie, hint, ceiling, user_agent = parse_request(line.decode())
            if url and url.startswith(("http://", "https://")):
                if len(url.encode("utf-8")) > MAX_URL:
                    reply = {"status": "error", "msg": "url too long"}
                else:
                    reply = {"status": "ok"}
                    # Gema referer supaya test E2E bisa memastikan native host
                    # benar-benar meneruskannya, bukan membuangnya diam-diam.
                    if referer:
                        reply["referer"] = referer
                    # Cookie sengaja digema PANJANGNYA saja, bukan isinya:
                    # panjang sudah cukup membuktikan header itu sampai utuh,
                    # dan test tidak boleh terbiasa mencetak nilai sesi.
                    if cookie:
                        reply["cookie_len"] = len(cookie)
                    # Nama berkas usulan BUKAN rahasia (isinya judul halaman),
                    # jadi digema utuh — termasuk bentuk akhirnya setelah
                    # komponen path dibuang, supaya traversal ikut teruji.
                    if hint:
                        reply["filename_hint"] = hint
                    # Batas bitrate digema apa adanya: test E2E harus bisa
                    # memastikan angka pilihan user sampai ke DLM, bukan hilang
                    # di native host.
                    if ceiling:
                        reply["max_bandwidth"] = ceiling
                    if user_agent:
                        reply["user_agent"] = user_agent
                    if b'"takeover": true' in line:
                        reply["takeover"] = True
                    # Probe yang lama: lebih dari TIMEOUT, kurang dari
                    # TAKEOVER_TIMEOUT di dlm-host.py.
                    if url.endswith("/probe-lama"):
                        time.sleep(6)
            elif url:
                reply = {"status": "error", "msg": "invalid url"}
            else:
                reply = {"status": "error", "msg": "no url"}
        f.write((json.dumps(reply) + "\n").encode("utf-8"))
        f.flush()
    c.close()


while True:
    conn, _ = srv.accept()
    threading.Thread(target=handle, args=(conn,), daemon=True).start()
