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
