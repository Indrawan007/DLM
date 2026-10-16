# DLM

DLM is a terminal download manager for Linux, written in Rust. It supports queued downloads, resumable single-stream and HTTP range downloads, SQLite history, desktop notifications, Wayland clipboard monitoring, a local Unix-socket browser bridge, and optional Hyprland window handling.

## Build and run

```sh
cargo build --release
./target/release/dlm
```

URLs can also be queued at launch:

```sh
dlm https://example.org/archive.zip https://example.org/file.iso
```

Use `dlm --help` for the command-line summary.

## Keyboard controls

| Key | Action |
| --- | --- |
| `a` | Add an HTTP(S) URL |
| `↑` / `↓`, `j` / `k` | Select a task |
| `p` | Pause or resume a task |
| `r` | Retry a failed task |
| `d` | Remove a task (downloaded files are kept) |
| `s` | Show download statistics |
| `i` | Show configuration |
| `q`, `Esc`, `Ctrl-C` | Quit |

## Files and configuration

- Configuration: `${XDG_CONFIG_HOME:-~/.config}/dlm/config.toml`
- Download history: `${XDG_CONFIG_HOME:-~/.config}/dlm/dlm.db`
- Downloads: the configured `download_dir` (default: `~/Downloads/dlm`)
- Browser socket: `$DLM_SOCKET` if set; otherwise `$XDG_RUNTIME_DIR/dlm.sock`; when no runtime directory is set, DLM uses `${XDG_CACHE_HOME:-~/.cache}/dlm/dlm.sock`. The socket is owner-only (`0600`).

The application creates a default configuration on first launch. `max_concurrent` and `num_chunks` are normalized to safe ranges. The legacy `bandwidth_limit_mbps` setting is interpreted as **MiB/s**; `0` means unlimited. The configured limit is shared across concurrent downloads.

Failed downloads (network errors, server errors, or workers that stop unexpectedly) are retried automatically: `max_retries` (default `3`, `0` disables) attempts with exponential backoff starting at `retry_delay_secs` (default `5`, capped at 300 s). Pausing or removing a task never triggers a retry. Pressing `r` retries immediately and resets the counter. Automatic retries are not restored after restarting DLM; press `r` on tasks that stayed in error.

Clipboard monitoring requires `wl-paste` from `wl-clipboard`. It can be disabled with `clipboard_monitor = false`. Desktop notifications can be disabled with `notifications = false`.

## Browser extension

The extension sends links from the context menu to DLM using the browser's native-messaging protocol; it does not intercept normal browser downloads.

1. Load the unpacked Chromium extension from `browser/extension` (Chrome, Chromium, Helium: `chrome://extensions`) or the Firefox extension from `browser/extension/firefox/manifest.json` (`about:debugging` → *This Firefox* → *Load Temporary Add-on*).
2. For Chrome/Chromium, copy the extension ID shown by the browser and install the native host with that ID:

   ```sh
   DLM_CHROME_EXTENSION_ID=<32-character-extension-id> ./browser/install.sh
   ```

   The installer registers the host for Chrome, Chromium, and Helium (`~/.config/net.imput.helium`). Helium users must set the ID shown by Helium:

   ```sh
   ```

   If the ID is omitted, the installer writes a placeholder host origin; rerun it with the real ID before using the extension.
3. Restart DLM and the browser, then right-click a link and choose **Download with DLM**.

The installer also registers the Firefox native host. It uses Python 3 and the local Unix socket; `socat` is not required. The Firefox extension ID is `dlm@dlm.local`.

## Hyprland

Enable `[hyprland].enabled = true` in the configuration to apply the configured window rules. `hyprland/dlm.sh` is an optional launcher for a Kitty terminal window on the `special:dlm` workspace.
