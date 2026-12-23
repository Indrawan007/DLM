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
import math
import os
import socket
import struct
import sys

MAX_MESSAGE = 1024 * 1024  # 1 MB, batas keamanan ukuran pesan browser
MAX_URL = 8192             # byte, selaras MAX_URL di src/server.rs
MAX_COOKIE = 32768         # byte, selaras MAX_COOKIE_LEN di src/download.rs
MAX_HINT = 256             # byte, selaras MAX_HINT_LEN di src/download.rs
MAX_BANDWIDTH = 2_000_000_000   # bit/detik, selaras MAX_BANDWIDTH_LIMIT di src/server.rs
MAX_USER_AGENT = 512            # byte, selaras MAX_USER_AGENT_LEN di src/download.rs
CONNECT_TIMEOUT = 2        # detik, menyambung ke satu kandidat socket
TIMEOUT = 5                # detik, menunggu balasan DLM
# Detik. Takeover dijawab sesudah DLM memeriksa URL-nya, jadi batas ini harus
# lebih lama dari HANDOFF_TIMEOUT_SECS (src/server.rs) dan lebih singkat dari
# ACK_TIMEOUT_MS (background.js). Urutan itu menjamin hanya satu pihak yang
# akhirnya mengunduh.
TAKEOVER_TIMEOUT = 20


def utf8_byte_length(value):
    """Panjang UTF-8, atau None bila string berisi surrogate yang tak valid."""
    try:
        return len(value.encode("utf-8"))
    except UnicodeEncodeError:
        return None


def is_control_character(value):
    """True kalau `value` mengandung karakter kontrol (kategori Unicode Cc).

    Persis `char::is_control()` di Rust: U+0000-U+001F dan U+007F-U+009F.
    Yang paling berbahaya CR dan LF — socket DLM memakai protokol satu baris
    per request, jadi keduanya bisa memecah satu request menjadi dua dan
    menyelundupkan URL lain ke antrian unduh.
    """
    return any(ord(c) < 0x20 or 0x7F <= ord(c) <= 0x9F for c in value)


def candidate_socket_paths():
    """Daftar kandidat path socket DLM, diurutkan dari yang paling mungkin.

    TUI bisa memakai XDG_RUNTIME_DIR (mis. /run/user/<uid>) atau cache dir,
    dan lingkungan browser (tempat native host dijalankan) kadang tidak
    mewarisi variabel XDG_*. Mencoba semua kandidat membuat koneksi jauh
    lebih andal.
    """
    paths = []
    override = os.environ.get("DLM_SOCKET_PATH")
    if override:
        paths.append(override)

    disc = discovery_socket_path()
    if disc:
        paths.append(disc)

    runtime = os.environ.get("XDG_RUNTIME_DIR")
    if runtime:
        paths.append(os.path.join(runtime, "dlm.sock"))

    # Fallback umum untuk session desktop (meskipun env tidak diwariskan).
    try:
        paths.append("/run/user/%d/dlm.sock" % os.getuid())
    except Exception:
        pass

    cache = os.environ.get("XDG_CACHE_HOME")
    if not cache:
        home = os.path.expanduser("~")
        if home and home != "/":
            cache = os.path.join(home, ".cache")
    if cache:
        paths.append(os.path.join(cache, "dlm.sock"))

    # Tidak lagi fallback ke /tmp/dlm.sock — world-writable rentan symlink attack.
    # Runtime/cache di atas sudah cover semua kasus normal.

    # Hilangkan duplikat sambil mempertahankan urutan.
    seen = set()
    result = []
    for p in paths:
        if p and p not in seen:
            seen.add(p)
            result.append(p)
    return result


def discovery_socket_path():
    """Baca path socket yang ditulis TUI (jika ada)."""
    config = os.environ.get("XDG_CONFIG_HOME")
    if not config:
        home = os.path.expanduser("~")
        if home and home != "/":
            config = os.path.join(home, ".config")
    if not config:
        return None
    p = os.path.join(config, "dlm", "socket.path")
    try:
        with open(p, "r") as f:
            val = f.read().strip()
        if val:
            return val
    except Exception:
        pass
    return None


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


def clean_referer(value):
    """Referer hanya berguna kalau berupa URL http(s).

    `pageUrl` dari browser bisa berupa about:blank, chrome-extension://...,
    atau tidak ada sama sekali. Nilai seperti itu dibuang — bukan membuat
    seluruh request ditolak, karena unduhannya sendiri tetap sah. DLM
    meneruskannya sebagai header Referer; banyak situs menolak request tanpa
    header itu (hotlink protection) walau URL-nya benar.
    """
    if not isinstance(value, str):
        return None
    if is_control_character(value):
        return None
    value = value.strip()
    if not value or (utf8_byte_length(value) is None or utf8_byte_length(value) > MAX_URL):
        return None
    if not value.startswith(("http://", "https://")):
        return None
    return value


def clean_cookie(value):
    """Header Cookie dari ekstensi, atau None kalau tidak bisa dipakai.

    DLM meneruskannya apa adanya sebagai header Cookie saat probe maupun saat
    mengunduh tiap chunk: banyak situs baru mau melayani berkasnya kalau
    request membawa sesi login user.

    Ditolak kalau bukan string, kosong, lebih dari MAX_COOKIE byte, atau
    mengandung karakter kontrol. Yang terakhir itu penting karena socket DLM
    memakai protokol satu baris per request — CR/LF di dalam cookie akan
    memecah satu request menjadi dua dan membuka jalan menyuntik URL lain ke
    antrian unduh.

    Cookie TIDAK pernah ditulis ke log atau ke disk oleh DLM (hanya memori),
    jadi di sini pun nilainya tidak boleh dicetak.
    """
    if not isinstance(value, str):
        return None
    # Karakter kontrol diperiksa SEBELUM strip, meniru Cookie::parse di
    # src/download.rs: "sess=abc\r" harus ditolak, bukan dirapikan jadi sah.
    if is_control_character(value):
        return None
    value = value.strip()
    if not value or (utf8_byte_length(value) is None or utf8_byte_length(value) > MAX_COOKIE):
        return None
    return value


def clean_filename_hint(value):
    """Nama berkas usulan dari halaman asal unduhan, atau None kalau tak terpakai.

    Ekstensi mengirim judul halaman tempat video diputar, karena URL video dari
    CDN sering hanya berisi token (".../a1b2c3d4?token=...") dan nama turunan
    URL itu tidak berarti apa pun bagi user. DLM memakainya HANYA kalau server
    tidak menyebut nama sendiri lewat Content-Disposition.

    Ditolak kalau bukan string, kosong, lebih dari MAX_HINT byte, atau
    mengandung karakter kontrol — alasan terakhir sama dengan cookie: protokol
    socket DLM satu baris per request.

    Panjangnya dihitung dalam BYTE UTF-8, bukan jumlah karakter, supaya
    keputusannya sama dengan `FilenameHint::parse` di Rust (yang memeriksa
    `str::len()`); judul berbahasa non-ASCII bisa punya jauh lebih banyak byte
    daripada karakter. Kalau keduanya tidak setuju, hint lolos di sini lalu
    dibuang diam-diam di DLM.

    Path traversal SENGAJA tidak ditolak di sini: DLM mengambil komponen
    terakhir lewat sanitize_filename (src/download.rs), jadi "../../.bashrc"
    sampai sebagai ".bashrc". Menambah aturan sendiri di sini berarti dua
    lapisan harus sepakat soal apa yang berbahaya — dan yang menjaga
    penulisan berkas tetap lapisan yang benar-benar menulisnya.
    """
    if not isinstance(value, str):
        return None
    if is_control_character(value):
        return None
    value = value.strip()
    if not value or (utf8_byte_length(value) is None or utf8_byte_length(value) > MAX_HINT):
        return None
    return value


def clean_max_bandwidth(value):
    """Batas bitrate pilihan user (bit/detik), atau None kalau tak terpakai.

    Panel browser mengirim satu angka sesudah user memilih kualitas maksimum
    dari master playlist HLS. Hanya bilangan bulat positif sampai MAX_BANDWIDTH
    yang diteruskan; sisanya dibuang DI SINI supaya DLM memakai kualitas
    terbaik, bukan menolak permintaannya — aturan yang sama dengan
    src/server.rs, jadi tidak ada nilai yang lolos di host lalu dibuang
    diam-diam di DLM (atau sebaliknya).

    Boolean ditolak lebih dulu karena di Python `isinstance(True, int)` benar,
    dan batas 1 bit/detik sah bentuknya tapi jelas bukan maksud user. Pecahan
    yang sebenarnya bulat (1500000.0) diterima dan dibulatkan: JavaScript tidak
    punya tipe bilangan bulat, jadi bentuk itu wajar datang dari browser.
    """
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return None
    if isinstance(value, float) and not math.isfinite(value):
        return None
    number = int(value)
    if number != value or number <= 0 or number > MAX_BANDWIDTH:
        return None
    return number


def clean_user_agent(value):
    """User-Agent browser opsional, selaras clean_user_agent di src/download.rs."""
    if not isinstance(value, str):
        return None
    if is_control_character(value):
        return None
    value = value.strip()
    if not value or (utf8_byte_length(value) is None or utf8_byte_length(value) > MAX_USER_AGENT):
        return None
    return value


def forward_to_dlm(url, referer=None, cookie=None, filename_hint=None, max_bandwidth=None, user_agent=None,
                   takeover=False):
    """Kirim URL ke aplikasi DLM via Unix socket, kembalikan responsnya."""
    payload = {"url": url}
    if referer:
        payload["referer"] = referer
    if cookie:
        payload["cookie"] = cookie
    if filename_hint:
        payload["filename_hint"] = filename_hint
    # Tidak dikirim sama sekali kalau None: bagi DLM, tidak ada key berarti
    # "kualitas terbaik", sedangkan 0 berarti "tidak ada kualitas yang cukup
    # murah" dan hasilnya kualitas terendah.
    if max_bandwidth:
        payload["max_bandwidth"] = max_bandwidth
    if user_agent:
        payload["user_agent"] = user_agent
    if takeover:
        payload["takeover"] = True
    last_error = None
    for path in candidate_socket_paths():
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.settimeout(CONNECT_TIMEOUT)
        connected = False
        try:
            sock.connect(path)
            connected = True
            sock.settimeout(TAKEOVER_TIMEOUT if takeover else TIMEOUT)
            request = (json.dumps(payload) + "\n").encode("utf-8")
            sock.sendall(request)
            reader = sock.makefile("rb")
            line = reader.readline(64 * 1024)
            if not line:
                return {"status": "error", "msg": "DLM tidak mengirim respons"}
            response = json.loads(line.decode("utf-8", "replace").strip())
            return response if isinstance(response, dict) else {"status": "ok"}
        except Exception as e:
            last_error = e
            # Sesudah tersambung, request-nya mungkin sudah diterima. Mencoba
            # kandidat berikutnya bisa mengirim URL yang sama dua kali.
            if connected:
                break
        finally:
            try:
                sock.close()
            except Exception:
                pass

    # Tidak ada socket yang bisa dihubungi.
    if isinstance(last_error, FileNotFoundError):
        return {"status": "error", "msg": "aplikasi DLM tidak berjalan (socket tidak ditemukan)"}
    if isinstance(last_error, ConnectionRefusedError):
        return {"status": "error", "msg": "aplikasi DLM tidak merespons (koneksi ditolak)"}
    if isinstance(last_error, socket.timeout):
        return {"status": "error", "msg": "aplikasi DLM tidak merespons (timeout)"}
    return {"status": "error", "msg": str(last_error) if last_error else "socket tidak ditemukan"}


def ping_dlm():
    """Periksa apakah server socket DLM hidup tanpa menambah task.

    Popup ekstensi memanggil ini untuk menampilkan status "DLM aktif / tidak
    berjalan". Server DLM selalu membalas JSON satu baris (meski payload-nya
    tanpa `url` → `{"status":"error","msg":"no url"}` tanpa mencatat log atau
    membuat task), dan ADANYA balasan itulah yang membuktikan proses DLM
    sedang berjalan dan mendengarkan socket — cukup tanpa mengubah protokol
    server.
    """
    for path in candidate_socket_paths():
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.settimeout(min(TIMEOUT, 1.5))
        try:
            sock.connect(path)
            sock.sendall(b"{}\n")
            reader = sock.makefile("rb")
            line = reader.readline(64 * 1024)
            if line:
                return {"status": "ok"}
        except Exception:
            continue
        finally:
            try:
                sock.close()
            except Exception:
                pass
    return {"status": "error", "msg": "aplikasi DLM tidak berjalan"}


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

        if isinstance(message, dict) and message.get("ping") is True:
            try:
                send_message(ping_dlm())
            except Exception as e:
                send_message({"status": "error", "msg": describe_os_error(e)})
            continue

        url = message.get("url", "") if isinstance(message, dict) else ""
        referer = clean_referer(message.get("referer")) if isinstance(message, dict) else None
        cookie = clean_cookie(message.get("cookie")) if isinstance(message, dict) else None
        hint = clean_filename_hint(message.get("filename_hint")) if isinstance(message, dict) else None
        raw_ceiling = message.get("max_bandwidth") if isinstance(message, dict) else None
        ceiling = clean_max_bandwidth(raw_ceiling)
        user_agent = clean_user_agent(message.get("user_agent")) if isinstance(message, dict) else None
        takeover = isinstance(message, dict) and message.get("takeover") is True
        # Batas panjang selaras server (MAX_URL di src/server.rs); tolak di
        # sini dengan pesan yang jelas.
        if (
            not isinstance(url, str)
            or is_control_character(url)
            or utf8_byte_length(url) is None
            or utf8_byte_length(url) > MAX_URL
            or not url.startswith(("http://", "https://"))
        ):
            send_message({"status": "error", "msg": "url tidak valid"})
            continue

        try:
            send_message(forward_to_dlm(url, referer, cookie, hint, ceiling, user_agent, takeover))
        except Exception as e:
            send_message({"status": "error", "msg": describe_os_error(e)})


if __name__ == "__main__":
    main()
