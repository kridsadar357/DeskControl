use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use chrono::Utc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, RootCertStore};
use tokio_rustls::TlsConnector;

pub fn audit_log_path() -> PathBuf {
    let dir = rdesk_core::config::default_data_dir(false);
    let _ = std::fs::create_dir_all(&dir);
    dir.join("audit.log")
}

pub fn append_audit_log(event: &str, detail: &str) {
    let path = audit_log_path();
    let ts = Utc::now().format("%Y-%m-%d %H:%M:%S UTC");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "[{ts}] {event}: {detail}");
    }
}

pub fn notify_audit(webhook_url: Option<&str>, event: &str, detail: &str) {
    append_audit_log(event, detail);
    if let Some(url) = webhook_url.map(str::trim).filter(|u| !u.is_empty()) {
        let url_owned = url.to_string();
        let title = event.to_string();
        let body = detail.to_string();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = send_webhook_alert(&url_owned, &title, &body).await;
            });
        }
    }
}

pub async fn send_webhook_alert(webhook_url: &str, event: &str, detail: &str) -> Result<()> {
    let parsed = url::Url::parse(webhook_url.trim())
        .map_err(|e| anyhow!("invalid webhook URL: {e}"))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow!("webhook URL missing host"))?
        .to_string();
    let scheme = parsed.scheme().to_ascii_lowercase();
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| anyhow!("unsupported URL scheme"))?;

    let mut path_and_query = parsed.path().to_string();
    if path_and_query.is_empty() {
        path_and_query = "/".into();
    }
    if let Some(q) = parsed.query() {
        path_and_query.push('?');
        path_and_query.push_str(q);
    }

    let text = format!("[DeskControl] {event}: {detail}");
    let json_body = if host.contains("api.telegram.org") {
        let mut map = serde_json::Map::new();
        map.insert("text".into(), serde_json::Value::String(text));
        if let Some((_, chat_id)) = parsed.query_pairs().find(|(k, _)| k == "chat_id") {
            map.insert(
                "chat_id".into(),
                serde_json::Value::String(chat_id.into_owned()),
            );
        }
        serde_json::Value::Object(map).to_string()
    } else {
        // Compatible with Discord (`content`), Slack/Mattermost/Generic (`text`, `event`, `detail`)
        serde_json::json!({
            "content": text,
            "text": text,
            "event": event,
            "detail": detail,
        })
        .to_string()
    };

    let req = format!(
        "POST {path_and_query} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: DeskControl/0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        json_body.len(),
        json_body
    );

    let tcp = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect((host.as_str(), port)))
        .await
        .map_err(|_| anyhow!("webhook connect timed out"))??;

    let mut resp = Vec::new();
    if scheme == "https" {
        let mut root_store = RootCertStore::empty();
        root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let tls_cfg = ClientConfig::builder()
            .with_root_certificates(root_store)
            .with_no_client_auth();
        let connector = TlsConnector::from(Arc::new(tls_cfg));
        let server_name = ServerName::try_from(host.clone())
            .map_err(|_| anyhow!("invalid TLS host: {host}"))?;
        let mut tls = connector.connect(server_name, tcp).await?;
        tls.write_all(req.as_bytes()).await?;
        let _ = tokio::time::timeout(Duration::from_secs(5), tls.read_to_end(&mut resp)).await;
    } else {
        let mut tcp = tcp;
        tcp.write_all(req.as_bytes()).await?;
        let _ = tokio::time::timeout(Duration::from_secs(5), tcp.read_to_end(&mut resp)).await;
    }

    let head = String::from_utf8_lossy(&resp);
    let status_line = head.lines().next().unwrap_or("");
    let code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    if !(200..300).contains(&code) {
        bail!("webhook returned HTTP {code} ({status_line})");
    }
    Ok(())
}

pub async fn execute_quick_command(command: String) -> (i32, String, String) {
    let trimmed = command.trim().to_string();
    if trimmed.is_empty() {
        return (-1, String::new(), "empty command".into());
    }
    let mut cmd = tokio::process::Command::new("powershell");
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", &trimmed]);
    #[cfg(windows)]
    {
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }

    match tokio::time::timeout(Duration::from_secs(15), cmd.output()).await {
        Ok(Ok(out)) => {
            let mut stdout = String::from_utf8_lossy(&out.stdout).into_owned();
            let mut stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            if stdout.len() > 32_768 {
                stdout.truncate(32_768);
                stdout.push_str("\n... [truncated]");
            }
            if stderr.len() > 16_384 {
                stderr.truncate(16_384);
                stderr.push_str("\n... [truncated]");
            }
            (out.status.code().unwrap_or(0), stdout, stderr)
        }
        Ok(Err(e)) => (-1, String::new(), format!("failed to launch powershell: {e}")),
        Err(_) => (-1, String::new(), "command timed out after 15s".into()),
    }
}

pub async fn capture_and_ocr(
    monitor_index: u32,
    x_norm: f32,
    y_norm: f32,
    w_norm: f32,
    h_norm: f32,
) -> std::result::Result<String, String> {
    let x = x_norm.clamp(0.0, 0.99);
    let y = y_norm.clamp(0.0, 0.99);
    let w = w_norm.clamp(0.02, 1.0 - x);
    let h = h_norm.clamp(0.02, 1.0 - y);

    let script = format!(
        r#"
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$screens = [System.Windows.Forms.Screen]::AllScreens
$idx = [Math]::Min({monitor_index}, $screens.Length - 1)
$b = $screens[$idx].Bounds
$rx = $b.X + [int]($b.Width * {x})
$ry = $b.Y + [int]($b.Height * {y})
$rw = [Math]::Max(16, [int]($b.Width * {w}))
$rh = [Math]::Max(16, [int]($b.Height * {h}))
$bmp = New-Object System.Drawing.Bitmap($rw, $rh)
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.CopyFromScreen($rx, $ry, 0, 0, $bmp.Size)
$g.Dispose()
$tmp = [System.IO.Path]::ChangeExtension([System.IO.Path]::GetTempFileName(), '.png')
$bmp.Save($tmp, [System.Drawing.Imaging.ImageFormat]::Png)
$bmp.Dispose()
try {{
  $null = [Windows.Storage.StorageFile, Windows.Storage, ContentType=WindowsRuntime]
  $null = [Windows.Graphics.Imaging.BitmapDecoder, Windows.Graphics.Imaging, ContentType=WindowsRuntime]
  $null = [Windows.Media.Ocr.OcrEngine, Windows.Foundation, ContentType=WindowsRuntime]
  $asTask = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {{ $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.IsGenericMethod }} | Select-Object -First 1)
  function Await($op, $t) {{ $m = $asTask.MakeGenericMethod($t); $task = $m.Invoke($null, @($op)); $task.Wait(); return $task.Result }}
  $file = Await ([Windows.Storage.StorageFile]::GetFileFromPathAsync($tmp)) ([Windows.Storage.StorageFile])
  $stream = Await ($file.OpenAsync([Windows.Storage.FileAccessMode]::Read)) ([Windows.Storage.Streams.IRandomAccessStream])
  $dec = Await ([Windows.Graphics.Imaging.BitmapDecoder]::CreateAsync($stream)) ([Windows.Graphics.Imaging.BitmapDecoder])
  $sbmp = Await ($dec.GetSoftwareBitmapAsync()) ([Windows.Graphics.Imaging.SoftwareBitmap])
  $eng = [Windows.Media.Ocr.OcrEngine]::TryCreateFromUserProfileLanguages()
  $res = Await ($eng.RecognizeAsync($sbmp)) ([Windows.Media.Ocr.OcrResult])
  $stream.Dispose()
  Write-Output $res.Text
}} finally {{
  Remove-Item $tmp -Force -ErrorAction SilentlyContinue
}}
"#
    );

    let (code, stdout, stderr) = execute_quick_command(script).await;
    if code != 0 && stdout.trim().is_empty() {
        return Err(if stderr.trim().is_empty() {
            format!("OCR exited with code {code}")
        } else {
            stderr.trim().to_string()
        });
    }
    Ok(stdout.trim().to_string())
}

pub fn relay_ws_to_http_base(relay_ws: &str) -> String {
    let trimmed = relay_ws.trim().trim_end_matches('/');
    let without_ws = trimmed.strip_suffix("/ws").unwrap_or(trimmed);
    if let Some(rest) = without_ws.strip_prefix("wss://") {
        format!("https://{rest}")
    } else if let Some(rest) = without_ws.strip_prefix("ws://") {
        format!("http://{rest}")
    } else {
        without_ws.to_string()
    }
}

pub async fn http_json_call(
    method: &str,
    full_url: &str,
    bearer: Option<&str>,
    body_json: Option<&str>,
) -> Result<(u16, serde_json::Value)> {
    let parsed = url::Url::parse(full_url.trim())
        .map_err(|e| anyhow!("invalid URL: {e}"))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow!("URL missing host"))?
        .to_string();
    let scheme = parsed.scheme().to_ascii_lowercase();
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| anyhow!("unsupported URL scheme"))?;

    let mut path_and_query = parsed.path().to_string();
    if path_and_query.is_empty() {
        path_and_query = "/".into();
    }
    if let Some(q) = parsed.query() {
        path_and_query.push('?');
        path_and_query.push_str(q);
    }

    let body = body_json.unwrap_or("");
    let auth_hdr = bearer
        .map(|t| format!("Authorization: Bearer {t}\r\n"))
        .unwrap_or_default();
    let ctype_hdr = if body_json.is_some() {
        format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        )
    } else {
        String::new()
    };
    let req = format!(
        "{method} {path_and_query} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: DeskControl/0.1\r\n{auth_hdr}{ctype_hdr}Connection: close\r\n\r\n{body}"
    );

    let tcp = tokio::time::timeout(
        Duration::from_secs(8),
        TcpStream::connect((host.as_str(), port)),
    )
    .await
    .map_err(|_| anyhow!("connect timed out"))??;

    let mut resp = Vec::new();
    if scheme == "https" {
        let mut root_store = RootCertStore::empty();
        root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let tls_cfg = ClientConfig::builder()
            .with_root_certificates(root_store)
            .with_no_client_auth();
        let connector = TlsConnector::from(Arc::new(tls_cfg));
        let server_name = ServerName::try_from(host.clone())
            .map_err(|_| anyhow!("invalid TLS host: {host}"))?;
        let mut tls = connector.connect(server_name, tcp).await?;
        tls.write_all(req.as_bytes()).await?;
        let _ = tokio::time::timeout(Duration::from_secs(8), tls.read_to_end(&mut resp)).await;
    } else {
        let mut tcp = tcp;
        tcp.write_all(req.as_bytes()).await?;
        let _ = tokio::time::timeout(Duration::from_secs(8), tcp.read_to_end(&mut resp)).await;
    }

    let split_pos = resp
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| anyhow!("malformed HTTP response"))?;
    let head = String::from_utf8_lossy(&resp[..split_pos]);
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let body_bytes = &resp[split_pos + 4..];
    let val: serde_json::Value =
        serde_json::from_slice(body_bytes).unwrap_or_else(|_| serde_json::json!({}));
    Ok((status, val))
}
