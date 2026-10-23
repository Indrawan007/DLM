"""Mock DLM TUI: meniru protokol Unix socket di src/server.rs (line-based JSON)."""
import json, os, socket, sys, threading

path = sys.argv[1]
try: os.unlink(path)
except FileNotFoundError: pass
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(path); srv.listen(5)
print("MOCK_LISTENING", path, flush=True)


def parse_request(s):
    """Sama dengan `parse_request` di src/server.rs: kembalikan (url, referer).

    Mock ini harus meniru parser aslinya (json.loads), bukan mencari substring
    '"url"' secara manual — parser naif seperti itu justru sudah dibuang dari
    server.rs karena bisa diinjeksi lewat value JSON lain. Kalau mock-nya
    berbeda, test E2E bisa lulus padahal perilaku aslinya lain.

    Referer yang bukan http(s) dibuang, tapi URL-nya tetap diterima: unduhannya
    sendiri sah, hanya header Referer-nya yang tidak berguna.
    """
    s = s.strip()
    if not s:
        return None, None
    if s.startswith("{"):
        try:
            data = json.loads(s)
        except ValueError:
            return None, None
        if not isinstance(data, dict):
            return None, None
        url = data.get("url")
        url = url if isinstance(url, str) else None
        referer = data.get("referer")
        if isinstance(referer, str) and referer.strip().startswith(("http://", "https://")):
            referer = referer.strip()
        else:
            referer = None
        return url, referer
    if s.startswith(("http://", "https://")):
        return s, None
    return None, None


def handle(c):
    f = c.makefile("rwb")
    line = f.readline()
    if line:
        if len(line) > 8192:
            reply = {"status": "error", "msg": "url too long"}
        else:
            url, referer = parse_request(line.decode())
            if url and url.startswith(("http://", "https://")):
                reply = {"status": "ok"}
                # Gema referer supaya test E2E bisa memastikan native host
                # benar-benar meneruskannya, bukan membuangnya diam-diam.
                if referer:
                    reply["referer"] = referer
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
