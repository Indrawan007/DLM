use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::sync::mpsc;
use std::path::PathBuf;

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

/// Spawn Unix socket server.
/// Menerima JSON: {"url": "https://...", "filename": "optional"}
/// Mengirim URL yang diterima ke channel.
pub fn spawn_socket_server(tx: mpsc::Sender<String>) {
    let path = socket_path();
    serve_on(path, tx);
}

/// Jalankan server di path tertentu.
///
/// Path-nya dioper eksplisit (bukan dibaca dari env di dalam task) supaya
/// perilakunya bisa diuji tanpa menyentuh environment proses.
pub fn serve_on(path: PathBuf, tx: mpsc::Sender<String>) {
    tokio::spawn(async move {
        if let Some(parent) = path.parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                eprintln!("  ⚠ Gagal membuat folder socket {}: {}", parent.display(), e);
                return;
            }
            // Pastikan hanya owner yang bisa akses (hindari world-readable di /tmp lama)
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
        }

        // Hapus socket lama jika ada — cek symlink agar tidak follow ke file victim
        #[cfg(unix)]
        {
            if let Ok(meta) = std::fs::symlink_metadata(&path) {
                if meta.file_type().is_symlink() {
                    eprintln!("  ⚠ Socket path adalah symlink, hapus symlink: {}", path.display());
                }
            }
        }
        let _ = std::fs::remove_file(&path);

        let listener = match UnixListener::bind(&path) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("  ⚠ Gagal bind socket {}: {}", path.display(), e);
                return;
            }
        };

        eprintln!("  🌐 Socket server: {}", path.display());

        // Tulis path socket ke file penemuan agar native host (browser)
        // bisa menemukan socket meskipun env XDG berbeda.
        if let Some(cfg) = dirs::config_dir() {
            let disc_dir = cfg.join("dlm");
            let _ = std::fs::create_dir_all(&disc_dir);
            let _ = std::fs::write(disc_dir.join("socket.path"), path.display().to_string());
        }

        loop {
            let (stream, _) = match listener.accept().await {
                Ok(s) => s,
                Err(_) => continue,
            };

            let tx = tx.clone();
            tokio::spawn(async move {
                let (reader, mut writer) = stream.into_split();
                let mut buf_reader = BufReader::new(reader);
                let mut line = String::new();

                // Timeout per koneksi: versi lama menggantung selamanya
                // pada klien yang connect tapi tidak mengirim apa-apa,
                // menumpuk task zombie. Batas 8192 mencegah URL raksasa
                // diteruskan ke DB/downloader (native host sendiri sudah
                // membatasi pesan browser 1 MB).
                let read_result = tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    buf_reader.read_line(&mut line),
                )
                .await;
                if matches!(read_result, Ok(Ok(_))) {
                    let response: &[u8] = if line.len() > 8192 {
                        b"{\"status\":\"error\",\"msg\":\"url too long\"}\n"
                    } else {
                        match extract_url_from_json(line.trim()) {
                            Some(url)
                                if url.starts_with("http://")
                                    || url.starts_with("https://") =>
                            {
                                let _ = tx.send(url).await;
                                b"{\"status\":\"ok\"}\n"
                            }
                            Some(_) => b"{\"status\":\"error\",\"msg\":\"invalid url\"}\n",
                            None => b"{\"status\":\"error\",\"msg\":\"no url\"}\n",
                        }
                    };
                    let _ = writer.write_all(response).await;
                    let _ = writer.flush().await;
                }
            });
        }
    });
}

/// Extract URL dari JSON — pakai serde_json agar escaped quote dan duplicate key aman.
///
/// Versi lama pakai `find("\"url\"")` → bisa diinjeksi lewat value yang mengandung
/// substring `"url"` (mis. `{"foo":"\"url\":\"https://evil.com\"","url":"https://baik.com"}`).
/// Sekarang parsing proper, dan plain URL tetap didukung (`echo https://... | socat`).
fn extract_url_from_json(json: &str) -> Option<String> {
    let trimmed = json.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('{') {
        let v: serde_json::Value = serde_json::from_str(trimmed).ok()?;
        let url = v.get("url")?.as_str()?;
        Some(url.to_string())
    } else if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        Some(trimmed.to_string())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{extract_url_from_json, serve_on, socket_path};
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

    #[test]
    fn parses_url_from_json_and_plain_text() {
        assert_eq!(
            extract_url_from_json(r#"{"url":"https://example.com/a.zip"}"#).as_deref(),
            Some("https://example.com/a.zip")
        );
        assert_eq!(
            extract_url_from_json(r#"{ "url" : "https://example.com/b" }"#).as_deref(),
            Some("https://example.com/b")
        );
        assert_eq!(
            extract_url_from_json("https://example.com/plain").as_deref(),
            Some("https://example.com/plain")
        );
        assert_eq!(extract_url_from_json(r#"{"foo":"bar"}"#), None);
        assert_eq!(extract_url_from_json("bukan url"), None);
        assert_eq!(extract_url_from_json(""), None);
    }

    #[test]
    fn rejects_injection_via_fake_url_substring() {
        // Value mengandung substring `"url"` — parser lama akan salah ambil evil.com
        let evil = r#"{"foo":"\"url\":\"https://evil.com\"", "url":"https://baik.com"}"#;
        assert_eq!(
            extract_url_from_json(evil).as_deref(),
            Some("https://baik.com"),
            "harus ambil key url yang benar, bukan substring di value"
        );
        // Escaped quote di URL harus di-unescape oleh serde_json
        let esc = r#"{"url":"https://example.com/file%20a\"b"}"#;
        assert_eq!(
            extract_url_from_json(esc).as_deref(),
            Some("https://example.com/file%20a\"b")
        );
        // Tipe url bukan string → None
        assert_eq!(extract_url_from_json(r#"{"url":123}"#), None);
        // Plain http tanpa https juga ok, tapi selain itu tolak
        assert_eq!(
            extract_url_from_json("http://example.com/plain").as_deref(),
            Some("http://example.com/plain")
        );
        assert_eq!(extract_url_from_json("ftp://example.com/file"), None);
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

    #[tokio::test]
    async fn accepts_valid_urls_and_rejects_the_rest() {
        let path = std::env::temp_dir().join(format!("dlm-server-test-{}.sock", std::process::id()));
        let (tx, mut rx) = mpsc::channel::<String>(8);
        serve_on(path.clone(), tx);

        // Tunggu sampai socket-nya benar-benar mendengarkan.
        for _ in 0..150 {
            if UnixStream::connect(&path).await.is_ok() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }

        let ok = ask(&path, r#"{"url":"https://example.com/file.iso"}"#).await;
        assert!(ok.contains("\"ok\""), "respons: {ok}");
        assert_eq!(rx.recv().await.unwrap(), "https://example.com/file.iso");

        let bad_scheme = ask(&path, r#"{"url":"ftp://example.com/file"}"#).await;
        assert!(bad_scheme.contains("invalid url"), "respons: {bad_scheme}");

        let no_url = ask(&path, r#"{"foo":"bar"}"#).await;
        assert!(no_url.contains("no url"), "respons: {no_url}");

        // Baris melebihi batas 8192 byte ditolak dan TIDAK diteruskan
        // (kalau diteruskan, recv() untuk URL polos di bawah akan
        // menerima URL raksasa ini duluan dan testnya gagal).
        let long_url = format!("https://example.com/{}", "a".repeat(9000));
        let too_long = ask(&path, &long_url).await;
        assert!(too_long.contains("url too long"), "respons: {too_long}");

        // URL polos tanpa JSON juga diterima (dipakai `echo url | socat ...`).
        let plain = ask(&path, "https://example.com/plain.bin").await;
        assert!(plain.contains("\"ok\""), "respons: {plain}");
        assert_eq!(rx.recv().await.unwrap(), "https://example.com/plain.bin");
    }
}
