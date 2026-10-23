"""Mock DLM TUI: meniru protokol Unix socket di src/server.rs (line-based JSON)."""
import json, os, socket, sys, threading

# Batas-batas ini HARUS sama dengan src/server.rs dan src/download.rs. Kalau
# melenceng, test E2E bisa lulus padahal server aslinya menolak request itu.
MAX_LINE = 65536     # src/server.rs  MAX_LINE  (batas alokasi satu baris)
MAX_URL = 8192       # src/server.rs  MAX_URL
MAX_REFERER = 8192   # src/server.rs  MAX_REFERER
MAX_COOKIE = 32768   # src/download.rs MAX_COOKIE_LEN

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
    value = value.strip()
    if not value or len(value) > MAX_COOKIE:
        return None
    if any(ord(c) < 0x20 or ord(c) == 0x7F for c in value):
        return None
    return value


def parse_request(s):
    """Sama dengan `parse_request` di src/server.rs: kembalikan (url, referer, cookie).

    Mock ini harus meniru parser aslinya (json.loads), bukan mencari substring
    '"url"' secara manual — parser naif seperti itu justru sudah dibuang dari
    server.rs karena bisa diinjeksi lewat value JSON lain. Kalau mock-nya
    berbeda, test E2E bisa lulus padahal perilaku aslinya lain.

    Referer yang bukan http(s) dan cookie yang cacat dibuang, tapi URL-nya
    tetap diterima: unduhannya sendiri sah, hanya header tambahannya yang
    tidak bisa dipakai.
    """
    s = s.strip()
    if not s:
        return None, None, None
    if s.startswith("{"):
        try:
            data = json.loads(s)
        except ValueError:
            return None, None, None
        if not isinstance(data, dict):
            return None, None, None
        url = data.get("url")
        url = url if isinstance(url, str) else None
        referer = data.get("referer")
        if isinstance(referer, str) and referer.strip().startswith(("http://", "https://")):
            referer = referer.strip()
            if len(referer) > MAX_REFERER:
                referer = None
        else:
            referer = None
        return url, referer, clean_cookie(data.get("cookie"))
    if s.startswith(("http://", "https://")):
        return s, None, None
    return None, None, None


def handle(c):
    f = c.makefile("rwb")
    # readline(size) meniru `BufReader::take(MAX_LINE + 1)` di server.rs:
    # alokasi dibatasi SEBELUM panjangnya diperiksa, bukan sesudah.
    line = f.readline(MAX_LINE + 1)
    if line:
        if len(line) > MAX_LINE:
            reply = {"status": "error", "msg": "url too long"}
        else:
            url, referer, cookie = parse_request(line.decode())
            if url and url.startswith(("http://", "https://")):
                if len(url) > MAX_URL:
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
