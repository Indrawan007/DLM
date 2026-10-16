use std::os::unix::fs::PermissionsExt;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

const MAX_CLIPBOARD_BYTES: usize = 8 * 1024;

/// Polls the Wayland text clipboard and emits each newly copied HTTP(S) URL
/// once. Polling avoids the line-framing and child-process lifetime issues of
/// piping `wl-paste --watch` output into the TUI.
pub fn spawn_clipboard_monitor(
    tx: mpsc::Sender<String>,
    cancel: CancellationToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        if !wl_paste_available() {
            eprintln!("  ⚠ wl-paste tidak ditemukan. Clipboard monitor dinonaktifkan.");
            eprintln!("    Install: sudo pacman -S wl-clipboard");
            return;
        }

        let mut last_value: Option<String> = None;

        loop {
            // Explicit annotations: rust-analyzer cannot always infer the
            // output type of tokio::select! and reports bogus mismatches.
            let value: Option<String> = tokio::select! {
                _ = cancel.cancelled() => break,
                value = read_clipboard_text() => value,
            };

            if let Some(value) = value {
                if last_value.as_deref() != Some(value.as_str()) {
                    let candidate: String = value.clone();
                    last_value = Some(value);
                    if is_http_url(&candidate) && tx.send(candidate).await.is_err() {
                        break;
                    }
                }
            }

            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(Duration::from_millis(750)) => {}
            }
        }
    })
}

async fn read_clipboard_text() -> Option<String> {
    let mut child = Command::new("wl-paste")
        .args(["--no-newline", "--type", "text/plain"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let mut limited = stdout.take((MAX_CLIPBOARD_BYTES + 1) as u64);
    let mut bytes = Vec::new();

    let read_result = timeout(Duration::from_secs(2), limited.read_to_end(&mut bytes)).await;
    if !matches!(read_result, Ok(Ok(_))) || bytes.len() > MAX_CLIPBOARD_BYTES {
        let _ = child.kill().await;
        return None;
    }
    if !child.wait().await.ok()?.success() {
        return None;
    }
    String::from_utf8(bytes)
        .ok()
        .map(|value| value.trim().to_string())
}

fn wl_paste_available() -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|directory| {
        std::fs::metadata(directory.join("wl-paste"))
            .map(|metadata| {
                metadata.is_file() && (metadata.permissions().mode() & 0o111) != 0
            })
            .unwrap_or(false)
    })
}

fn is_http_url(value: &str) -> bool {
    url::Url::parse(value)
        .map(|url| matches!(url.scheme(), "http" | "https") && url.host_str().is_some())
        .unwrap_or(false)
}
