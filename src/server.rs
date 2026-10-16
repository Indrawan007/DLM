use std::fs::{DirBuilder, Permissions};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// Largest request accepted from a client (one JSON line).
const MAX_REQUEST_BYTES: u64 = 8192;

/// Socket location. Must match `browser/dlm-host.py`:
/// `DLM_SOCKET`, then `$XDG_RUNTIME_DIR/dlm.sock`, then `$XDG_CACHE_HOME/dlm/dlm.sock`.
pub fn socket_path() -> PathBuf {
    if let Some(path) = std::env::var_os("DLM_SOCKET").filter(|value| !value.is_empty()) {
        return PathBuf::from(path);
    }
    if let Some(runtime_dir) = dirs::runtime_dir() {
        return runtime_dir.join("dlm.sock");
    }
    dirs::cache_dir()
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("dlm")
        .join("dlm.sock")
}

/// Spawn the Unix socket server.
/// Accepts one JSON line per connection: {"url": "https://...", "filename": "optional"}
/// (a bare URL line is also accepted). Each accepted URL is sent to `tx`.
/// The listener stops and removes its socket file when `cancel` fires.
pub fn spawn_socket_server(tx: mpsc::Sender<String>, cancel: CancellationToken) -> JoinHandle<()> {
    tokio::spawn(async move {
        let path = socket_path();

        if let Some(parent) = path.parent() {
            // Owner-only directory, in case it has to be created (e.g. under ~/.cache).
            if let Err(error) = DirBuilder::new().recursive(true).mode(0o700).create(parent) {
                eprintln!("  ⚠ Gagal membuat direktori socket {}: {}", parent.display(), error);
                return;
            }
        }

        // Another live DLM instance owns the socket: don't steal it.
        if UnixStream::connect(&path).is_ok() {
            eprintln!(
                "  ⚠ Socket {} sudah dipakai instance DLM lain; browser bridge dinonaktifkan.",
                path.display()
            );
            return;
        }
        // Remove a stale socket left behind by a crashed instance.
        let _ = std::fs::remove_file(&path);

        let listener = match UnixListener::bind(&path) {
            Ok(listener) => listener,
            Err(error) => {
                eprintln!("  ⚠ Gagal bind socket {}: {}", path.display(), error);
                return;
            }
        };
        // Only the owner may send URLs through the socket.
        if let Err(error) = std::fs::set_permissions(&path, Permissions::from_mode(0o600)) {
            eprintln!("  ⚠ Gagal mengatur izin socket {}: {}", path.display(), error);
        }

        eprintln!("  🌐 Socket server: {}", path.display());

        loop {
            let accepted: std::io::Result<(tokio::net::UnixStream, tokio::net::unix::SocketAddr)> = tokio::select! {
                _ = cancel.cancelled() => break,
                accepted = listener.accept() => accepted,
            };
            let (stream, _) = match accepted {
                Ok(connection) => connection,
                Err(_) => {
                    // Avoid a busy loop when accept keeps failing (e.g. fd exhaustion).
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            };

            let tx = tx.clone();
            tokio::spawn(async move {
                let (reader, mut writer) = stream.into_split();
                let mut buf_reader = BufReader::new(reader.take(MAX_REQUEST_BYTES));
                let mut line = String::new();

                let response: &[u8] = match buf_reader.read_line(&mut line).await {
                    Ok(0) => return,
                    Ok(_) if !line.ends_with('\n') && line.len() as u64 >= MAX_REQUEST_BYTES => {
                        b"{\"status\":\"error\",\"msg\":\"request too large\"}\n"
                    }
                    Ok(_) => match extract_url_from_json(line.trim()) {
                        Some(url) if url.starts_with("http://") || url.starts_with("https://") => {
                            if tx.send(url).await.is_ok() {
                                b"{\"status\":\"ok\"}\n"
                            } else {
                                b"{\"status\":\"error\",\"msg\":\"DLM is shutting down\"}\n"
                            }
                        }
                        Some(_) => b"{\"status\":\"error\",\"msg\":\"invalid url\"}\n",
                        None => b"{\"status\":\"error\",\"msg\":\"no url\"}\n",
                    },
                    Err(_) => b"{\"status\":\"error\",\"msg\":\"invalid request\"}\n",
                };
                let _ = writer.write_all(response).await;
            });
        }

        drop(listener);
        let _ = std::fs::remove_file(&path);
    })
}

/// Extract the "url" field from a JSON object, or accept a bare URL line.
fn extract_url_from_json(input: &str) -> Option<String> {
    if !input.starts_with('{') {
        return input.starts_with("http").then(|| input.to_string());
    }
    let value: serde_json::Value = serde_json::from_str(input).ok()?;
    value.get("url")?.as_str().map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_url_from_json_and_plain_lines() {
        assert_eq!(
            extract_url_from_json(r#"{"url":"https://example.com/a.zip"}"#).as_deref(),
            Some("https://example.com/a.zip")
        );
        assert_eq!(
            extract_url_from_json(r#"{"filename":"x","url": "https:\/\/example.com\/b"}"#).as_deref(),
            Some("https://example.com/b")
        );
        assert_eq!(extract_url_from_json("https://example.com").as_deref(), Some("https://example.com"));
        assert_eq!(extract_url_from_json(r#"{"name":"nope"}"#), None);
        assert_eq!(extract_url_from_json("{not json"), None);
    }
}
