use std::path::{Path, PathBuf};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::sync::mpsc;

use crate::diag;
use crate::download::{clean_user_agent, Cookie, FilenameHint};

/// Batas panjang satu baris request, dalam byte.
///
/// Ini batas ALOKASI (dipakai `BufReader::take`), bukan batas URL: satu baris
/// sekarang bisa memuat URL + `referer` + `cookie`, dan cookie sesi bisa
/// berukuran puluhan kilobyte. Tiap field punya batasnya sendiri di bawah.
const MAX_LINE: usize = 65_536;

/// Batas panjang URL, dalam byte. Selaras dengan `browser/dlm-host.py`.
const MAX_URL: usize = 8_192;

/// Batas panjang `Referer`, dalam byte.
const MAX_REFERER: usize = 8_192;

/// Batas bitrate tertinggi yang masih masuk akal sebagai pilihan user, dalam
/// bit/detik (2 Gbps).
///
/// Angka di atas ini hampir pasti salah kirim — Mbps tertulis sebagai bps,
/// atau timestamp — dan menerimanya membuat log menyebut batas yang tidak
/// membatasi apa pun, sambil menyembunyikan bahwa pilihannya tidak sampai.
const MAX_BANDWIDTH_LIMIT: u64 = 2_000_000_000;

/// Timeout per koneksi. Klien yang connect lalu diam tidak boleh menumpuk
/// task zombie.
const CONNECTION_TIMEOUT_SECS: u64 = 10;

/// Satu permintaan yang diterima dari native messaging host browser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub url: String,
    /// Halaman asal link (`info.pageUrl` di ekstensi). Diteruskan sebagai
    /// header `Referer` karena banyak situs menolak request tanpa itu.
    /// `None` kalau browser tidak mengirimnya atau isinya bukan http(s).
    pub referer: Option<String>,
    /// Header `Cookie` (sesi login user) untuk situs yang menolak request
    /// tanpa autentikasi. `None` kalau browser tidak mengirimnya atau isinya
    /// ditolak `Cookie::for_url`. Tidak pernah dipersisten ke SQLite.
    pub cookie: Option<Cookie>,
    /// Nama berkas usulan dari halaman asal unduhan — biasanya judul halaman
    /// tempat video diputar, karena URL video dari CDN sering hanya berisi
    /// token (`…/a1b2c3d4?token=…`). `None` kalau browser tidak mengirimnya
    /// atau isinya ditolak `FilenameHint::parse`. Dipakai HANYA kalau server
    /// tidak menyebut nama sendiri lewat `Content-Disposition`.
    pub filename_hint: Option<FilenameHint>,
    /// Batas bitrate pilihan user untuk stream HLS, dalam bit/detik. `None`
    /// berarti "kualitas terbaik" — dan itu juga hasilnya kalau angkanya
    /// dikirim tapi tidak bisa dipakai (0, negatif, bukan bilangan bulat, atau
    /// di atas `MAX_BANDWIDTH_LIMIT`).
    ///
    /// Hanya berpengaruh pada master playlist: berkas tunggal tidak punya
    /// tangga kualitas, dan media playlist langsung sudah satu kualitas.
    pub max_bandwidth: Option<u64>,
    /// `User-Agent` browser pengirim (opsional, disaring `clean_user_agent`).
    /// Hanya dipakai bila `config.forward_browser_user_agent = true`.
    pub user_agent: Option<String>,
}

/// Hasil parsing satu baris request.
#[derive(Debug, PartialEq, Eq)]
pub enum ParsedLine {
    /// URL valid, siap diteruskan ke antrian unduh.
    Valid(Request),
    /// Ada field `url` tapi skemanya bukan http/https.
    InvalidScheme,
    /// Tidak ada URL sama sekali (JSON rusak, key hilang, atau teks bebas).
    NoUrl,
    /// URL-nya ada tapi lebih panjang dari `MAX_URL`.
    TooLarge,
}

/// Path default socket — hanya di direktori milik user (XDG_RUNTIME_DIR / XDG_CACHE_HOME).
///
/// Versi lama fallback ke `/tmp/dlm.sock` yang world-writable → rentan symlink attack:
/// user lain bisa bikin symlink `/tmp/dlm.sock → /victim/file` atau spoof socket.
/// Sekarang fallback ke `~/.cache/dlm.sock` (0700) yang aman.
pub fn socket_path() -> PathBuf {
    if let Some(path) = std::env::var_os("DLM_SOCKET_PATH") {
        return PathBuf::from(path);
    }
    if let Some(dir) = dirs::runtime_dir() {
        return dir.join("dlm.sock");
    }
    if let Some(dir) = dirs::cache_dir() {
        return dir.join("dlm.sock");
    }
    // dirs::cache_dir sudah cover XDG_CACHE_HOME dan ~/.cache, tapi jaga-jaga
    // untuk env HOME="/" yang bikin dirs::cache_dir = None.
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    home.join(".cache").join("dlm.sock")
}

/// Bind + jalankan server di path default.
///
/// Mengembalikan path HANYA kalau instance ini yang berhasil bind. `app.rs`
/// memakainya untuk memutuskan apakah socket boleh dihapus saat keluar —
/// tanpa itu instance kedua akan menghapus socket milik instance pertama.
pub fn spawn_socket_server(tx: mpsc::Sender<Request>) -> Option<PathBuf> {
    let path = socket_path();
    match bind_socket(&path) {
        Ok(listener) => {
            write_discovery_file(&path);
            diag::log(format!("🌐 Socket server: {}", path.display()));
            serve_with(listener, tx);
            Some(path)
        }
        Err(reason) => {
            diag::log(reason);
            None
        }
    }
}

/// Bind + jalankan server di path tertentu.
///
/// Path-nya dioper eksplisit (bukan dibaca dari env di dalam task) supaya
/// perilakunya bisa diuji tanpa menyentuh environment proses. Sengaja TIDAK
/// menulis file discovery: test tidak boleh menimpa `socket.path` milik DLM
/// yang sedang benar-benar dipakai user.
#[cfg(test)]
pub fn serve_on(path: PathBuf, tx: mpsc::Sender<Request>) {
    match bind_socket(&path) {
        Ok(listener) => serve_with(listener, tx),
        Err(reason) => diag::log(reason),
    }
}

fn bind_socket(path: &Path) -> Result<UnixListener, String> {
    if let Some(parent) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            return Err(format!(
                "⚠ Gagal membuat folder socket {}: {}",
                parent.display(),
                e
            ));
        }
        // Pastikan hanya owner yang bisa akses bila folder dibuat khusus untuk DLM.
        // Jangan mengubah izin direktori bersama seperti ~/.cache atau /tmp.
        #[cfg(unix)]
        if parent.file_name() == Some(std::ffi::OsStr::new("dlm")) {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }

    // Socket yang masih bisa dihubungi berarti instance DLM lain sedang
    // berjalan. Versi lama langsung menghapus file socket itu dan merebut
    // path-nya: instance pertama tetap hidup tapi tidak lagi terjangkau
    // browser, dan saat instance kedua keluar file discovery-nya ikut
    // terhapus. Sekarang instance kedua mengalah.
    if socket_is_alive(path) {
        return Err(format!(
            "⚠ DLM lain sudah mendengarkan di {} — socket tidak diambil alih",
            path.display()
        ));
    }

    // Socket mati/basi (sisa crash): aman dibersihkan. Cek symlink dulu agar
    // tidak mengikuti tautan ke file milik proses lain.
    #[cfg(unix)]
    {
        if let Ok(meta) = std::fs::symlink_metadata(path) {
            if meta.file_type().is_symlink() {
                diag::log(format!(
                    "⚠ Socket path adalah symlink, dihapus: {}",
                    path.display()
                ));
            }
        }
    }
    let _ = std::fs::remove_file(path);

    let listener = UnixListener::bind(path)
        .map_err(|e| format!("⚠ Gagal bind socket {}: {}", path.display(), e))?;
    // Kunci izin file socket itu sendiri agar tetap owner-only meski
    // DLM_SOCKET_PATH diarahkan ke direktori bersama.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
            drop(listener);
            let _ = std::fs::remove_file(path);
            return Err(format!(
                "⚠ Gagal mengatur izin socket {}: {}",
                path.display(),
                e
            ));
        }
    }
    Ok(listener)
}

/// Masih adakah proses yang mendengarkan di path ini?
fn socket_is_alive(path: &Path) -> bool {
    std::os::unix::net::UnixStream::connect(path).is_ok()
}

/// Tulis path socket ke file penemuan agar native host (browser) bisa
/// menemukan socket meskipun env XDG di lingkungan browser berbeda.
fn write_discovery_file(path: &Path) {
    if let Some(cfg) = dirs::config_dir() {
        let disc_dir = cfg.join("dlm");
        let _ = std::fs::create_dir_all(&disc_dir);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&disc_dir, std::fs::Permissions::from_mode(0o700));
        }
        let disc_path = disc_dir.join("socket.path");
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        if let Ok(mut file) = opts.open(&disc_path) {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
            }
            let _ = std::io::Write::write_all(&mut file, path.display().to_string().as_bytes());
        }
    }
}

fn serve_with(listener: UnixListener, tx: mpsc::Sender<Request>) {
    tokio::spawn(async move {
        loop {
            let (stream, _) = match listener.accept().await {
                Ok(s) => s,
                Err(_) => continue,
            };

            let tx = tx.clone();
            tokio::spawn(async move {
                let (reader, mut writer) = stream.into_split();
                let buf_reader = BufReader::new(reader);
                let mut line = String::new();

                // `take()` membatasi ALOKASI, bukan hanya memeriksa setelah
                // seluruh baris terbaca: versi lama membaca baris sepanjang
                // apa pun ke memori dulu, baru menolaknya, jadi satu klien
                // nakal bisa memaksa alokasi tak terbatas.
                let read_result = tokio::time::timeout(
                    std::time::Duration::from_secs(CONNECTION_TIMEOUT_SECS),
                    buf_reader.take((MAX_LINE + 1) as u64).read_line(&mut line),
                )
                .await;

                if matches!(read_result, Ok(Ok(_))) {
                    let response: &[u8] = if line.len() > MAX_LINE {
                        b"{\"status\":\"error\",\"msg\":\"url too long\"}\n"
                    } else {
                        match parse_request(line.trim()) {
                            ParsedLine::Valid(request) => {
                                let _ = tx.send(request).await;
                                b"{\"status\":\"ok\"}\n"
                            }
                            ParsedLine::InvalidScheme => {
                                b"{\"status\":\"error\",\"msg\":\"invalid url\"}\n"
                            }
                            ParsedLine::NoUrl => b"{\"status\":\"error\",\"msg\":\"no url\"}\n",
                            ParsedLine::TooLarge => {
                                b"{\"status\":\"error\",\"msg\":\"url too long\"}\n"
                            }
                        }
                    };
                    let _ = writer.write_all(response).await;
                    let _ = writer.flush().await;
                }
            });
        }
    });
}

/// Parse satu baris request: JSON `{"url":…, "referer":…, "cookie":…}` atau URL polos.
///
/// Pakai serde_json, bukan mencari substring `"url"` — parser naif bisa
/// diinjeksi lewat value yang mengandung substring itu (mis.
/// `{"foo":"\"url\":\"https://evil.com\"","url":"https://baik.com"}`).
/// URL polos tetap didukung supaya `echo https://... | socat ...` jalan.
fn parse_request(line: &str) -> ParsedLine {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return ParsedLine::NoUrl;
    }

    if trimmed.starts_with('{') {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            return ParsedLine::NoUrl;
        };
        let Some(raw_url) = value.get("url").and_then(|field| field.as_str()) else {
            return ParsedLine::NoUrl;
        };
        let url = raw_url.trim();
        if raw_url.chars().any(char::is_control) || !is_http_url(url) {
            return ParsedLine::InvalidScheme;
        }
        if url.len() > MAX_URL {
            return ParsedLine::TooLarge;
        }
        // Referer yang bukan http(s) atau mengandung karakter kontrol dibuang,
        // bukan membuat seluruh request ditolak: unduhannya sendiri tetap sah.
        let referer = value
            .get("referer")
            .and_then(|field| field.as_str())
            .filter(|value| !value.chars().any(char::is_control) && is_http_url(value))
            .map(|value| value.trim())
            .filter(|value| value.len() <= MAX_REFERER)
            .map(str::to_string);
        // Cookie diperlakukan sama: kalau cacat, dibuang — unduhannya tetap
        // jalan, hanya saja tanpa sesi login. `Cookie::for_url` menolak
        // karakter kontrol supaya protokol satu-baris ini tidak bisa dipecah
        // menjadi dua request (injeksi), sekaligus mengikat cookie ke origin
        // URL pada request ini. Pengikat itu yang membuatnya tidak ikut
        // terkirim ke host lain setelah redirect.
        let cookie = value
            .get("cookie")
            .and_then(|field| field.as_str())
            .and_then(|raw| Cookie::for_url(raw, url));
        // Nama berkas usulan diperlakukan sama: kalau cacat, DIBUANG dan bukan
        // membuat request ditolak. Namanya lalu jatuh kembali ke turunan URL —
        // jelek, tapi unduhannya tetap jalan. `FilenameHint::parse` yang
        // menyaring karakter kontrol (protokol ini satu baris per request) dan
        // membuang komponen path (halaman jahat bisa mengusulkan `../../x`).
        let filename_hint = value
            .get("filename_hint")
            .and_then(|field| field.as_str())
            .and_then(FilenameHint::parse);
        // Batas bitrate diperlakukan sama: nilai yang tidak bisa dipakai
        // DIBUANG, bukan membuat seluruh permintaan ditolak. Kehilangan batas
        // kualitas berarti user dapat kualitas terbaik — jauh lebih ringan
        // daripada kehilangan unduhannya. `as_u64` menolak pecahan dan angka
        // negatif, jadi tidak ada jalan bagi nilai aneh sampai ke pemilihan.
        let max_bandwidth = value
            .get("max_bandwidth")
            .and_then(|field| field.as_u64())
            .filter(|limit| *limit > 0 && *limit <= MAX_BANDWIDTH_LIMIT);
        // User-Agent browser opsional: nilai cacat (CR/LF, kosong, >512 byte)
        // dibuang tanpa menggagalkan permintaan unduhan.
        let user_agent = value
            .get("user_agent")
            .and_then(|field| field.as_str())
            .and_then(clean_user_agent);
        return ParsedLine::Valid(Request {
            url: url.to_string(),
            referer,
            cookie,
            filename_hint,
            max_bandwidth,
            user_agent,
        });
    }

    if is_http_url(trimmed) && !trimmed.chars().any(char::is_control) {
        if trimmed.len() > MAX_URL {
            return ParsedLine::TooLarge;
        }
        return ParsedLine::Valid(Request {
            url: trimmed.to_string(),
            referer: None,
            cookie: None,
            filename_hint: None,
            max_bandwidth: None,
            user_agent: None,
        });
    }

    ParsedLine::NoUrl
}

fn is_http_url(value: &str) -> bool {
    let value = value.trim();
    value
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://"))
        || value
            .get(..8)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"))
}

#[cfg(test)]
mod tests {
    use super::{
        parse_request, serve_on, socket_is_alive, socket_path, ParsedLine, Request,
        MAX_BANDWIDTH_LIMIT, MAX_LINE, MAX_URL,
    };
    // Diimpor langsung dari crate, bukan lewat `super`, supaya asal tipenya
    // terlihat: Cookie memang milik lapisan HTTP (download), server hanya
    // meneruskannya.
    use crate::download::{Cookie, FilenameHint, MAX_COOKIE_LEN, MAX_HINT_LEN};
    use std::path::Path;
    use std::sync::{Mutex, OnceLock};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixStream;
    use tokio::sync::mpsc;

    /// Test berjalan paralel dan `socket_path()` membaca env, jadi akses ke
    /// env dikunci agar tidak saling menimpa.
    fn env_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    fn request(url: &str) -> ParsedLine {
        ParsedLine::Valid(Request {
            url: url.to_string(),
            referer: None,
            cookie: None,
            filename_hint: None,
            max_bandwidth: None,
            user_agent: None,
        })
    }

    #[test]
    fn parses_url_from_json_and_plain_text() {
        assert_eq!(
            parse_request(r#"{"url":"https://example.com/a.zip"}"#),
            request("https://example.com/a.zip")
        );
        assert_eq!(
            parse_request(r#"{ "url" : "https://example.com/b" }"#),
            request("https://example.com/b")
        );
        assert_eq!(
            parse_request("https://example.com/plain"),
            request("https://example.com/plain")
        );
        assert_eq!(parse_request(r#"{"foo":"bar"}"#), ParsedLine::NoUrl);
        assert_eq!(parse_request("bukan url"), ParsedLine::NoUrl);
        assert_eq!(parse_request(""), ParsedLine::NoUrl);
        assert_eq!(parse_request("{json rusak"), ParsedLine::NoUrl);
    }

    #[test]
    fn rejects_injection_via_fake_url_substring() {
        // Value mengandung substring `"url"` — parser lama akan salah ambil evil.com
        let evil = r#"{"foo":"\"url\":\"https://evil.com\"", "url":"https://baik.com"}"#;
        assert_eq!(
            parse_request(evil),
            request("https://baik.com"),
            "harus ambil key url yang benar, bukan substring di value"
        );
        // Escaped quote di URL harus di-unescape oleh serde_json
        let esc = r#"{"url":"https://example.com/file%20a\"b"}"#;
        assert_eq!(
            parse_request(esc),
            request("https://example.com/file%20a\"b")
        );
        // Tipe url bukan string → NoUrl
        assert_eq!(parse_request(r#"{"url":123}"#), ParsedLine::NoUrl);
        // Plain http tanpa https juga ok, tapi selain itu tolak
        assert_eq!(
            parse_request("http://example.com/plain"),
            request("http://example.com/plain")
        );
        assert_eq!(parse_request("ftp://example.com/file"), ParsedLine::NoUrl);
        assert_eq!(
            parse_request(r#"{"url":"ftp://example.com/file"}"#),
            ParsedLine::InvalidScheme
        );
        assert_eq!(
            parse_request(r#"{"url":"https://example.com/a\r\nb"}"#),
            ParsedLine::InvalidScheme
        );
        assert_eq!(
            parse_request(r#"{"url":"https://cdn.test/f.iso","referer":"https://x.test/a\r\nb"}"#),
            request("https://cdn.test/f.iso")
        );
    }

    #[test]
    fn referer_is_forwarded_only_when_it_is_an_http_url() {
        let parsed = parse_request(
            r#"{"url":"https://cdn.test/f.iso","referer":"https://situs.test/halaman"}"#,
        );
        assert_eq!(
            parsed,
            ParsedLine::Valid(Request {
                url: "https://cdn.test/f.iso".into(),
                referer: Some("https://situs.test/halaman".into()),
                cookie: None,
                filename_hint: None,
                max_bandwidth: None,
                user_agent: None,
            })
        );

        // Referer aneh dibuang, URL-nya tetap diterima.
        for referer in [
            "about:blank",
            "chrome-extension://abc",
            "file:///etc/passwd",
            "",
        ] {
            let line = format!(r#"{{"url":"https://cdn.test/f","referer":"{referer}"}}"#);
            assert_eq!(
                parse_request(&line),
                request("https://cdn.test/f"),
                "referer {referer:?} harus diabaikan"
            );
        }

        // Referer bukan string diabaikan.
        assert_eq!(
            parse_request(r#"{"url":"https://cdn.test/f","referer":42}"#),
            request("https://cdn.test/f")
        );
    }

    #[test]
    fn cookie_is_forwarded_when_valid() {
        assert_eq!(
            parse_request(r#"{"url":"https://cdn.test/f.iso","cookie":"sess=abc; tema=gelap"}"#),
            ParsedLine::Valid(Request {
                url: "https://cdn.test/f.iso".into(),
                referer: None,
                cookie: Cookie::for_url("sess=abc; tema=gelap", "https://cdn.test/f.iso"),
                filename_hint: None,
                max_bandwidth: None,
                user_agent: None,
            })
        );
    }

    #[test]
    fn malformed_cookie_is_dropped_but_the_url_survives() {
        for line in [
            r#"{"url":"https://cdn.test/f","cookie":42}"#,
            r#"{"url":"https://cdn.test/f","cookie":null}"#,
            r#"{"url":"https://cdn.test/f","cookie":""}"#,
            r#"{"url":"https://cdn.test/f","cookie":"   "}"#,
        ] {
            assert_eq!(
                parse_request(line),
                request("https://cdn.test/f"),
                "cookie di {line} harus dibuang"
            );
        }
    }

    #[test]
    fn cookie_with_control_characters_is_rejected() {
        // Socket DLM memakai protokol satu baris per request: CR/LF di dalam
        // cookie akan memecah request menjadi dua dan membuka jalan untuk
        // menyuntik URL lain ke antrian unduh.
        for raw in [
            "sess=abc\n{\"url\":\"https://evil.test/x\"}",
            "sess=abc\r",
            "sess=abc\u{0}",
            "sess=abc\u{7f}",
        ] {
            assert_eq!(
                Cookie::for_url(raw, "https://cdn.test/f"),
                None,
                "{raw:?} harus ditolak"
            );
        }
        // Lewat JSON (newline ter-escape) juga tetap ditolak.
        assert_eq!(
            parse_request(r#"{"url":"https://cdn.test/f","cookie":"a=b\nc=d"}"#),
            request("https://cdn.test/f")
        );
    }

    #[test]
    fn oversized_cookie_is_rejected_at_the_boundary() {
        assert!(Cookie::for_url(&"s".repeat(MAX_COOKIE_LEN), "https://cdn.test/f").is_some());
        assert_eq!(
            Cookie::for_url(&"s".repeat(MAX_COOKIE_LEN + 1), "https://cdn.test/f"),
            None
        );
        let line = format!(
            r#"{{"url":"https://cdn.test/f","cookie":"{}"}}"#,
            "s".repeat(MAX_COOKIE_LEN + 1)
        );
        assert_eq!(parse_request(&line), request("https://cdn.test/f"));
    }

    #[test]
    fn filename_hint_is_forwarded_when_valid() {
        let line = r#"{"url":"https://cdn.test/v","filename_hint":"Judul Video di Halaman"}"#;
        assert_eq!(
            parse_request(line),
            ParsedLine::Valid(Request {
                url: "https://cdn.test/v".into(),
                referer: None,
                cookie: None,
                filename_hint: FilenameHint::parse("Judul Video di Halaman"),
                max_bandwidth: None,
                user_agent: None,
            })
        );
        // URL polos tidak pernah membawa hint.
        assert_eq!(
            parse_request("https://cdn.test/v"),
            request("https://cdn.test/v")
        );
    }

    #[test]
    fn malformed_filename_hint_is_dropped_but_the_url_survives() {
        // Hint yang cacat tidak boleh membuat unduhannya ditolak: namanya
        // tinggal jatuh kembali ke turunan URL.
        for line in [
            r#"{"url":"https://cdn.test/f","filename_hint":42}"#,
            r#"{"url":"https://cdn.test/f","filename_hint":null}"#,
            r#"{"url":"https://cdn.test/f","filename_hint":""}"#,
            r#"{"url":"https://cdn.test/f","filename_hint":"   "}"#,
            r#"{"url":"https://cdn.test/f","filename_hint":"."}"#,
        ] {
            assert_eq!(
                parse_request(line),
                request("https://cdn.test/f"),
                "hint di {line} harus dibuang"
            );
        }
    }

    #[test]
    fn filename_hint_with_control_characters_is_rejected() {
        // Alasan yang sama dengan cookie: socket DLM memakai protokol satu
        // baris per request, jadi CR/LF di dalam hint memecah satu request
        // menjadi dua dan membuka jalan menyuntik URL lain ke antrian unduh.
        for line in [
            r#"{"url":"https://cdn.test/f","filename_hint":"a\r\nb"}"#,
            r#"{"url":"https://cdn.test/f","filename_hint":"\r"}"#,
            r#"{"url":"https://cdn.test/f","filename_hint":"a\tb"}"#,
        ] {
            assert_eq!(
                parse_request(line),
                request("https://cdn.test/f"),
                "hint di {line} harus dibuang"
            );
        }
    }

    #[test]
    fn a_bandwidth_ceiling_is_forwarded_to_the_queue() {
        // Panel browser mengirim SATU angka sesudah user memilih kualitas.
        // Kalau angka ini hilang di socket, unduhannya tetap jalan — hanya
        // saja berkualitas penuh, dan user tidak pernah diberi tahu bahwa
        // pilihannya tidak dipakai.
        let line = r#"{"url":"https://cdn.test/v.m3u8","max_bandwidth":1500000}"#;
        let ceiling = match parse_request(line) {
            ParsedLine::Valid(request) => request.max_bandwidth,
            other => panic!("request harus valid: {other:?}"),
        };
        assert_eq!(ceiling, Some(1_500_000));
        // URL polos (dialog, clipboard, `dlm <url>`) tidak membawa batas.
        let polos = match request("https://cdn.test/v.m3u8") {
            ParsedLine::Valid(req) => req.max_bandwidth,
            other => panic!("URL polos harus valid: {other:?}"),
        };
        assert_eq!(polos, None);
    }

    #[test]
    fn an_unusable_bandwidth_ceiling_is_dropped_but_the_url_survives() {
        // Setiap nilai ini bisa datang dari halaman yang salah menghitung atau
        // dari host yang meneruskan apa adanya. Semuanya dibuang: tanpa batas
        // berarti kualitas terbaik, bukan unduhan yang gagal.
        let values = ["0", "-1", "1.5", "\"1500000\"", "null", "5000000000"];
        for value in values {
            let line = format!(r#"{{"url":"https://cdn.test/f.iso","max_bandwidth":{value}}}"#);
            let parsed = parse_request(&line);
            assert_eq!(parsed, request("https://cdn.test/f.iso"), "{value}");
        }
    }

    #[test]
    fn the_bandwidth_ceiling_has_an_upper_bound() {
        let pas =
            format!(r#"{{"url":"https://cdn.test/f.iso","max_bandwidth":{MAX_BANDWIDTH_LIMIT}}}"#);
        let ceiling = match parse_request(&pas) {
            ParsedLine::Valid(request) => request.max_bandwidth,
            other => panic!("batas atas harus diterima: {other:?}"),
        };
        assert_eq!(ceiling, Some(MAX_BANDWIDTH_LIMIT));

        let lebih = format!(
            r#"{{"url":"https://cdn.test/f.iso","max_bandwidth":{}}}"#,
            MAX_BANDWIDTH_LIMIT + 1
        );
        let parsed = parse_request(&lebih);
        assert_eq!(parsed, request("https://cdn.test/f.iso"));
    }

    #[test]
    fn oversized_filename_hint_is_dropped() {
        let pas = format!(
            r#"{{"url":"https://cdn.test/f","filename_hint":"{}"}}"#,
            "a".repeat(MAX_HINT_LEN)
        );
        assert!(matches!(parse_request(&pas), ParsedLine::Valid(_)));
        let lebih = format!(
            r#"{{"url":"https://cdn.test/f","filename_hint":"{}"}}"#,
            "a".repeat(MAX_HINT_LEN + 1)
        );
        assert_eq!(parse_request(&lebih), request("https://cdn.test/f"));
    }

    #[test]
    fn oversized_url_is_rejected() {
        let plain = format!("https://cdn.test/{}", "a".repeat(MAX_URL));
        assert_eq!(parse_request(&plain), ParsedLine::TooLarge);
        let json = format!(
            r#"{{"url":"{}"}}"#,
            "https://cdn.test/x?".to_string() + &"a".repeat(MAX_URL)
        );
        assert_eq!(parse_request(&json), ParsedLine::TooLarge);
        // Di bawah batas masih diterima.
        assert!(matches!(
            parse_request(&format!("https://cdn.test/{}", "a".repeat(64))),
            ParsedLine::Valid(_)
        ));
    }

    #[test]
    fn cookie_debug_never_leaks_the_value() {
        let cookie = Cookie::for_url("sessionid=RAHASIA-USER", "https://cdn.test/f").unwrap();
        let rendered = format!("{cookie:?}");
        assert!(
            !rendered.contains("RAHASIA"),
            "bocor lewat Debug: {rendered}"
        );
        assert!(rendered.contains("disensor"), "Debug: {rendered}");

        // Request menurunkan Debug ke Cookie, jadi ikut tersensor.
        let request = Request {
            url: "https://cdn.test/f".into(),
            referer: None,
            cookie: Some(cookie),
            filename_hint: None,
            max_bandwidth: None,
            user_agent: None,
        };
        assert!(!format!("{request:?}").contains("RAHASIA"));
    }

    #[test]
    fn request_line_may_now_carry_a_large_cookie() {
        // Dulu satu baris dibatasi 8192 byte total, jadi URL + cookie sesi yang
        // wajar bisa membuat seluruh request ditolak. Sekarang batas barisnya
        // longgar dan tiap field dijaga terpisah.
        let line = format!(
            r#"{{"url":"https://cdn.test/f","cookie":"{}"}}"#,
            "k=v; ".repeat(4_000)
        );
        assert!(line.len() > 8_192, "test-nya harus lewat dari batas lama");
        assert!(line.len() <= MAX_LINE);
        assert!(matches!(parse_request(&line), ParsedLine::Valid(_)));
    }

    #[test]
    fn socket_path_honours_env_override() {
        let _guard = env_lock().lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("DLM_SOCKET_PATH", "/tmp/dlm-socket-path-test.sock");
        let got = socket_path();
        std::env::remove_var("DLM_SOCKET_PATH");
        assert_eq!(got.to_string_lossy(), "/tmp/dlm-socket-path-test.sock");
    }

    /// Balasan server untuk satu baris request.
    async fn ask(path: &Path, payload: &str) -> String {
        let mut stream = UnixStream::connect(path).await.unwrap();
        stream.write_all(payload.as_bytes()).await.unwrap();
        stream.write_all(b"\n").await.unwrap();
        stream.flush().await.unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).await.unwrap();
        line
    }

    fn temp_socket(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("dlm-server-{tag}-{}.sock", std::process::id()))
    }

    #[tokio::test]
    async fn accepts_valid_urls_and_rejects_the_rest() {
        let path = temp_socket("main");
        let (tx, mut rx) = mpsc::channel::<Request>(8);
        serve_on(path.clone(), tx);

        // Bind terjadi sinkron di serve_on, jadi socket sudah pasti siap.
        assert!(socket_is_alive(&path));

        let ok = ask(&path, r#"{"url":"https://example.com/file.iso"}"#).await;
        assert!(ok.contains("\"ok\""), "respons: {ok}");
        assert_eq!(
            rx.recv().await.unwrap(),
            Request {
                url: "https://example.com/file.iso".into(),
                referer: None,
                cookie: None,
                filename_hint: None,
                max_bandwidth: None,
                user_agent: None,
            }
        );

        // Referer dari browser ikut diteruskan.
        let with_referer = ask(
            &path,
            r#"{"url":"https://example.com/f.zip","referer":"https://situs.test/page"}"#,
        )
        .await;
        assert!(with_referer.contains("\"ok\""), "respons: {with_referer}");
        assert_eq!(
            rx.recv().await.unwrap(),
            Request {
                url: "https://example.com/f.zip".into(),
                referer: Some("https://situs.test/page".into()),
                cookie: None,
                filename_hint: None,
                max_bandwidth: None,
                user_agent: None,
            }
        );

        let bad_scheme = ask(&path, r#"{"url":"ftp://example.com/file"}"#).await;
        assert!(bad_scheme.contains("invalid url"), "respons: {bad_scheme}");

        let no_url = ask(&path, r#"{"foo":"bar"}"#).await;
        assert!(no_url.contains("no url"), "respons: {no_url}");

        // URL melebihi batas MAX_URL ditolak dan TIDAK diteruskan.
        let long_url = format!("https://example.com/{}", "a".repeat(9000));
        let too_long = ask(&path, &long_url).await;
        assert!(too_long.contains("url too long"), "respons: {too_long}");

        // Data raksasa TANPA newline juga harus ditolak, dan tidak boleh
        // membuat server menggantung (batas alokasi lewat `take`). Harus lebih
        // besar dari MAX_LINE supaya yang terpicu adalah batas barisnya.
        let no_newline = "b".repeat(MAX_LINE + 4_096);
        let mut stream = UnixStream::connect(&path).await.unwrap();
        stream.write_all(no_newline.as_bytes()).await.unwrap();
        stream.shutdown().await.unwrap();
        let mut response = String::new();
        BufReader::new(stream)
            .read_line(&mut response)
            .await
            .unwrap();
        assert!(response.contains("url too long"), "respons: {response}");

        // URL polos tanpa JSON juga diterima (dipakai `echo url | socat ...`).
        let plain = ask(&path, "https://example.com/plain.bin").await;
        assert!(plain.contains("\"ok\""), "respons: {plain}");
        assert_eq!(
            rx.recv().await.unwrap(),
            Request {
                url: "https://example.com/plain.bin".into(),
                referer: None,
                cookie: None,
                filename_hint: None,
                max_bandwidth: None,
                user_agent: None,
            }
        );

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn a_live_socket_is_not_stolen_by_a_second_server() {
        let path = temp_socket("steal");
        let (tx, mut rx) = mpsc::channel::<Request>(4);
        serve_on(path.clone(), tx);
        assert!(socket_is_alive(&path));

        // Instance kedua harus mengalah. Keduanya akan membalas "ok" kalau
        // ditanya, jadi pembedanya adalah channel MANA yang menerima URL-nya.
        let (tx2, mut rx2) = mpsc::channel::<Request>(4);
        serve_on(path.clone(), tx2);
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        let response = ask(&path, r#"{"url":"https://example.com/masih-hidup"}"#).await;
        assert!(response.contains("\"ok\""), "respons: {response}");

        let first = tokio::time::timeout(std::time::Duration::from_millis(500), rx.recv()).await;
        assert!(
            matches!(first, Ok(Some(_))),
            "URL harus masuk ke instance PERTAMA, bukan yang merebut socket"
        );
        assert!(
            rx2.try_recv().is_err(),
            "instance kedua tidak boleh menerima apa pun"
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn parses_optional_user_agent_and_drops_invalid_values() {
        let ua = "Mozilla/5.0 (X11; Linux x86_64) Gecko/20100101 Firefox/135.0";
        let ok = parse_request(&format!(
            r#"{{"url":"https://a.test/f.bin","user_agent":"{ua}"}}"#
        ));
        assert_eq!(
            ok,
            ParsedLine::Valid(Request {
                url: "https://a.test/f.bin".into(),
                referer: None,
                cookie: None,
                filename_hint: None,
                max_bandwidth: None,
                user_agent: Some(ua.into()),
            })
        );
        for bad in [
            r#"{"url":"https://a.test/f.bin","user_agent":"bad\r\nInject: 1"}"#,
            r#"{"url":"https://a.test/f.bin","user_agent":"   "}"#,
            r#"{"url":"https://a.test/f.bin","user_agent":123}"#,
        ] {
            assert_eq!(parse_request(bad), request("https://a.test/f.bin"));
        }
    }

    #[test]
    fn json_url_is_trimmed_and_scheme_is_case_insensitive() {
        assert_eq!(
            parse_request(r#"{"url":"  HTTPS://example.com/file.bin  "}"#),
            request("HTTPS://example.com/file.bin")
        );
        assert_eq!(
            parse_request(r#"{"url":"HTTP://example.com/plain"}"#),
            request("HTTP://example.com/plain")
        );
        assert_eq!(
            parse_request(r#"{"url":" https://example.com/\u0000bad "}"#),
            ParsedLine::InvalidScheme
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bound_socket_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("dlm-sock-mode-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let sock = dir.join("test.sock");
        let (tx, _rx) = mpsc::channel(4);
        serve_on(sock.clone(), tx);
        let sock_mode = std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
        let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(sock_mode, 0o600);
        // Folder non-"dlm" tidak boleh diubah paksa izinnya oleh bind_socket.
        assert_eq!(dir_mode, 0o755);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
