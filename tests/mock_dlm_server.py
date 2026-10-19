"""Mock DLM TUI: meniru protokol Unix socket di src/server.rs (line-based JSON)."""
import os, socket, sys, threading

path = sys.argv[1]
try: os.unlink(path)
except FileNotFoundError: pass
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(path); srv.listen(5)
print("MOCK_LISTENING", path, flush=True)

def handle(c):
    f = c.makefile("rwb")
    line = f.readline()
    if line:
        s = line.decode().strip()
        # logika sama dengan extract_url_from_json di src/server.rs
        url = None
        if s.startswith("{"):
            k = s.find('"url"')
            if k >= 0:
                after = s[k+5:]
                col = after.find(":")
                if col >= 0:
                    rest = after[col+1:].strip()
                    q = rest.find('"')
                    if q >= 0:
                        tail = rest[q+1:]
                        e = tail.find('"')
                        if e >= 0: url = tail[:e]
        elif s.startswith("http"):
            url = s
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
