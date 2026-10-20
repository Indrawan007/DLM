"""Mock DLM TUI: meniru protokol Unix socket di src/server.rs (line-based JSON)."""
import json, os, socket, sys, threading

path = sys.argv[1]
try: os.unlink(path)
except FileNotFoundError: pass
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(path); srv.listen(5)
print("MOCK_LISTENING", path, flush=True)

def extract_url(s):
    """Sama dengan extract_url_from_json di src/server.rs.

    Versi lama mock ini mencari substring '"url"' secara manual — parser
    naif yang justru sudah dibuang dari server.rs karena bisa diinjeksi
    lewat value JSON lain. Mock harus meniru parser aslinya (json.loads),
    kalau tidak test E2E bisa lulus padahal perilaku aslinya berbeda.
    """
    s = s.strip()
    if not s:
        return None
    if s.startswith("{"):
        try:
            data = json.loads(s)
        except ValueError:
            return None
        url = data.get("url") if isinstance(data, dict) else None
        return url if isinstance(url, str) else None
    if s.startswith(("http://", "https://")):
        return s
    return None

def handle(c):
    f = c.makefile("rwb")
    line = f.readline()
    if line:
        if len(line) > 8192:
            f.write(b'{"status":"error","msg":"url too long"}\n')
        else:
            url = extract_url(line.decode())
            if url and url.startswith(("http://", "https://")):
                f.write(b'{"status":"ok"}\n')
            elif url:
                f.write(b'{"status":"error","msg":"invalid url"}\n')
            else:
                f.write(b'{"status":"error","msg":"no url"}\n')
        f.flush()
    c.close()

while True:
    conn, _ = srv.accept()
    threading.Thread(target=handle, args=(conn,), daemon=True).start()
