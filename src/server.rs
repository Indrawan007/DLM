use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::sync::mpsc;
use std::path::PathBuf;

/// Path default socket
pub fn socket_path() -> PathBuf {
    if let Some(path) = std::env::var_os("DLM_SOCKET_PATH") {
        return PathBuf::from(path);
    }
    let dir = dirs::runtime_dir()
        .or_else(dirs::cache_dir)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    dir.join("dlm.sock")
}

/// Spawn Unix socket server.
/// Menerima JSON: {"url": "https://...", "filename": "optional"}
/// Mengirim URL yang diterima ke channel.
pub fn spawn_socket_server(tx: mpsc::Sender<String>) {
    tokio::spawn(async move {
        let path = socket_path();

        if let Some(parent) = path.parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                eprintln!("  ⚠ Gagal membuat folder socket {}: {}", parent.display(), e);
                return;
            }
        }

        // Hapus socket lama jika ada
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

                if buf_reader.read_line(&mut line).await.is_ok() {
                    let trimmed = line.trim();

                    // Parse JSON sederhana
                    let url = extract_url_from_json(trimmed);

                    if let Some(url) = url {
                        if url.starts_with("http://") || url.starts_with("https://") {
                            let _ = tx.send(url).await;
                            let _ = writer
                                .write_all(b"{\"status\":\"ok\"}\n")
                                .await;
                            let _ = writer.flush().await;
                        } else {
                            let _ = writer
                                .write_all(b"{\"status\":\"error\",\"msg\":\"invalid url\"}\n")
                                .await;
                            let _ = writer.flush().await;
                        }
                    } else {
                        let _ = writer
                            .write_all(b"{\"status\":\"error\",\"msg\":\"no url\"}\n")
                            .await;
                        let _ = writer.flush().await;
                    }
                }
            });
        }
    });
}

/// Extract URL dari JSON sederhana tanpa dependency tambahan
fn extract_url_from_json(json: &str) -> Option<String> {
    // Cari "url" : "..."
    let json = json.trim();
    if !json.starts_with('{') {
        // Mungkin plain URL
        if json.starts_with("http") {
            return Some(json.to_string());
        }
        return None;
    }

    // Simple parsing: cari "url":"..." atau "url": "..."
    let url_key = json.find("\"url\"")?;
    let after_key = &json[url_key + 5..];
    let colon = after_key.find(':')?;
    let after_colon = after_key[colon + 1..].trim();
    let quote_start = after_colon.find('"')?;
    let rest = &after_colon[quote_start + 1..];
    let quote_end = rest.find('"')?;
    Some(rest[..quote_end].to_string())
}

#[cfg(test)]
mod tests {
    use super::{extract_url_from_json, socket_path, spawn_socket_server};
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
    fn socket_path_honours_env_override() {
        let _guard = env_lock().lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("DLM_SOCKET_PATH", "/tmp/dlm-socket-path-test.sock");
        let got = socket_path();
        std::env::remove_var("DLM_SOCKET_PATH");
        assert_eq!(got.to_string_lossy(), "/tmp/dlm-socket-path-test.sock");
    }

    /// Balasan server untuk satu baris request. Path socket dioper eksplisit
    /// supaya test ini tidak terpengaruh perubahan env dari test lain.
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
        let _guard = env_lock().lock().unwrap_or_else(|e| e.into_inner());
        let path = std::env::temp_dir().join(format!("dlm-server-test-{}.sock", std::process::id()));
        std::env::set_var("DLM_SOCKET_PATH", &path);

        let (tx, mut rx) = mpsc::channel::<String>(8);
        spawn_socket_server(tx);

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

        // URL polos tanpa JSON juga diterima (dipakai `echo url | socat ...`).
        let plain = ask(&path, "https://example.com/plain.bin").await;
        assert!(plain.contains("\"ok\""), "respons: {plain}");
        assert_eq!(rx.recv().await.unwrap(), "https://example.com/plain.bin");

        std::env::remove_var("DLM_SOCKET_PATH");
    }
}
