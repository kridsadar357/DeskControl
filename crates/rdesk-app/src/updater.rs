use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, RootCertStore};
use tokio_rustls::TlsConnector;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    pub version: String,
    pub notes: String,
    pub download_url: String,
    pub published_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckResult {
    UpToDate,
    Available(UpdateInfo),
    Error(String),
}

pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((major, minor, patch))
}

pub fn is_newer_version(candidate: &str, current: &str) -> bool {
    match (parse_semver(candidate), parse_semver(current)) {
        (Some(cand), Some(cur)) => cand > cur,
        _ => false,
    }
}

/// Parses either a simple JSON manifest `{ version, notes, download_url }`
/// or a GitHub Releases API response `{ tag_name, body, html_url, published_at }`.
pub fn parse_update_manifest(json_body: &str) -> Result<UpdateInfo> {
    let v: Value = serde_json::from_str(json_body)?;
    let version = v
        .get("version")
        .or_else(|| v.get("tag_name"))
        .and_then(|s| s.as_str())
        .map(|s| s.trim().trim_start_matches(['v', 'V']).to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("missing version/tag_name in update manifest"))?;

    let download_url = v
        .get("download_url")
        .or_else(|| v.get("html_url"))
        .and_then(|s| s.as_str())
        .unwrap_or("https://github.com/tardev/rdesk/releases")
        .to_string();

    let notes = v
        .get("notes")
        .or_else(|| v.get("body"))
        .and_then(|s| s.as_str())
        .unwrap_or("Bug fixes and performance improvements.")
        .to_string();

    let published_at = v
        .get("published_at")
        .and_then(|s| s.as_str())
        .map(|s| s.to_string());

    Ok(UpdateInfo {
        version,
        notes,
        download_url,
        published_at,
    })
}

async fn http_get_text(raw_url: &str) -> Result<String> {
    let parsed = url::Url::parse(raw_url)?;
    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow!("missing host in update URL"))?
        .to_string();
    let is_tls = match parsed.scheme() {
        "https" => true,
        "http" => false,
        other => bail!("unsupported scheme: {other}"),
    };
    let port = parsed.port_or_known_default().unwrap_or(if is_tls { 443 } else { 80 });
    let mut path = parsed.path().to_string();
    if path.is_empty() {
        path = "/".to_string();
    }
    if let Some(q) = parsed.query() {
        path.push('?');
        path.push_str(q);
    }

    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: DeskControl/{CURRENT_VERSION}\r\nAccept: application/json\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n"
    );

    let tcp = tokio::time::timeout(Duration::from_secs(6), TcpStream::connect((host.as_str(), port)))
        .await
        .map_err(|_| anyhow!("connection timeout"))??;

    let mut raw_resp = Vec::new();
    if is_tls {
        let mut root_store = RootCertStore::empty();
        root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let cfg = ClientConfig::builder()
            .with_root_certificates(root_store)
            .with_no_client_auth();
        let connector = TlsConnector::from(Arc::new(cfg));
        let server_name = ServerName::try_from(host.clone())
            .map_err(|_| anyhow!("invalid TLS server name"))?;
        let mut tls = tokio::time::timeout(Duration::from_secs(6), connector.connect(server_name, tcp))
            .await
            .map_err(|_| anyhow!("TLS handshake timeout"))??;
        tls.write_all(req.as_bytes()).await?;
        tokio::time::timeout(Duration::from_secs(6), tls.read_to_end(&mut raw_resp))
            .await
            .map_err(|_| anyhow!("read timeout"))??;
    } else {
        let mut tcp = tcp;
        tcp.write_all(req.as_bytes()).await?;
        tokio::time::timeout(Duration::from_secs(6), tcp.read_to_end(&mut raw_resp))
            .await
            .map_err(|_| anyhow!("read timeout"))??;
    }

    let resp_str = String::from_utf8_lossy(&raw_resp);
    let (head, body) = resp_str
        .split_once("\r\n\r\n")
        .ok_or_else(|| anyhow!("malformed HTTP response"))?;
    let status_line = head.lines().next().unwrap_or("");
    if !status_line.contains(" 200 ") {
        bail!("HTTP status: {status_line}");
    }
    if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        Ok(decode_chunked_body(body))
    } else {
        Ok(body.to_string())
    }
}

fn decode_chunked_body(raw: &str) -> String {
    let mut out = String::new();
    let mut rest = raw;
    loop {
        let Some((len_line, after)) = rest.split_once("\r\n") else {
            break;
        };
        let hex_len = len_line.split(';').next().unwrap_or("").trim();
        let Ok(len) = usize::from_str_radix(hex_len, 16) else {
            break;
        };
        if len == 0 || after.len() < len {
            break;
        }
        out.push_str(&after[..len]);
        rest = after[len..].strip_prefix("\r\n").unwrap_or(&after[len..]);
    }
    if out.is_empty() {
        raw.to_string()
    } else {
        out
    }
}

pub async fn check_for_updates(manifest_url: &str) -> UpdateCheckResult {
    let trimmed = manifest_url.trim();
    if trimmed.is_empty() {
        return UpdateCheckResult::Error("Update URL is empty".into());
    }
    match http_get_text(trimmed).await {
        Ok(body) => match parse_update_manifest(&body) {
            Ok(info) => {
                if is_newer_version(&info.version, CURRENT_VERSION) {
                    UpdateCheckResult::Available(info)
                } else {
                    UpdateCheckResult::UpToDate
                }
            }
            Err(e) => UpdateCheckResult::Error(format!("Manifest parse error: {e}")),
        },
        Err(e) => UpdateCheckResult::Error(format!("Update check failed: {e}")),
    }
}

async fn http_get_bytes_once(raw_url: &str) -> Result<(u16, Option<String>, Vec<u8>)> {
    let parsed = url::Url::parse(raw_url)?;
    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow!("missing host in URL"))?
        .to_string();
    let is_tls = match parsed.scheme() {
        "https" => true,
        "http" => false,
        other => bail!("unsupported scheme: {other}"),
    };
    let port = parsed.port_or_known_default().unwrap_or(if is_tls { 443 } else { 80 });
    let mut path = parsed.path().to_string();
    if path.is_empty() {
        path = "/".to_string();
    }
    if let Some(q) = parsed.query() {
        path.push('?');
        path.push_str(q);
    }

    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: DeskControl/{CURRENT_VERSION}\r\nAccept: */*\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n"
    );

    let tcp = tokio::time::timeout(Duration::from_secs(10), TcpStream::connect((host.as_str(), port)))
        .await
        .map_err(|_| anyhow!("connection timeout"))??;

    let mut raw_resp = Vec::new();
    if is_tls {
        let mut root_store = RootCertStore::empty();
        root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let cfg = ClientConfig::builder()
            .with_root_certificates(root_store)
            .with_no_client_auth();
        let connector = TlsConnector::from(Arc::new(cfg));
        let server_name = ServerName::try_from(host.clone())
            .map_err(|_| anyhow!("invalid TLS server name"))?;
        let mut tls = tokio::time::timeout(Duration::from_secs(10), connector.connect(server_name, tcp))
            .await
            .map_err(|_| anyhow!("TLS handshake timeout"))??;
        tls.write_all(req.as_bytes()).await?;
        tokio::time::timeout(Duration::from_secs(60), tls.read_to_end(&mut raw_resp))
            .await
            .map_err(|_| anyhow!("download timeout"))??;
    } else {
        let mut tcp = tcp;
        tcp.write_all(req.as_bytes()).await?;
        tokio::time::timeout(Duration::from_secs(60), tcp.read_to_end(&mut raw_resp))
            .await
            .map_err(|_| anyhow!("download timeout"))??;
    }

    let split_idx = raw_resp
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| anyhow!("malformed HTTP response"))?;
    let head = String::from_utf8_lossy(&raw_resp[..split_idx]).to_string();
    let body = raw_resp[split_idx + 4..].to_vec();
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let location = head.lines().find_map(|line| {
        let (k, v) = line.split_once(':')?;
        if k.trim().eq_ignore_ascii_case("location") {
            Some(v.trim().to_string())
        } else {
            None
        }
    });
    Ok((status, location, body))
}

pub async fn download_and_schedule_self_update(download_url: &str) -> Result<bool> {
    let mut url = download_url.trim().to_string();
    for _ in 0..4 {
        let (status, loc, body) = http_get_bytes_once(&url).await?;
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            if let Some(next_url) = loc {
                url = next_url;
                continue;
            }
        }
        if status != 200 {
            bail!("HTTP {status}");
        }
        // Only perform in-place binary replacement if payload is a Windows PE executable
        if !body.starts_with(b"MZ") || !cfg!(windows) {
            return Ok(false);
        }
        let current_exe = std::env::current_exe()?;
        let staged = std::env::temp_dir().join("deskcontrol-update.exe");
        std::fs::write(&staged, &body)?;

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            let script = format!(
                "timeout /t 2 /nobreak >nul & move /Y \"{}\" \"{}\" & start \"\" \"{}\"",
                staged.display(),
                current_exe.display(),
                current_exe.display()
            );
            std::process::Command::new("cmd")
                .args(["/C", &script])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()?;
        }
        return Ok(true);
    }
    bail!("too many redirects")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_handles_tags_and_prerelease() {
        assert!(is_newer_version("0.2.0", "0.1.0"));
        assert!(is_newer_version("v0.1.10", "0.1.9"));
        assert!(is_newer_version("1.0.0", "0.9.99"));
        assert!(!is_newer_version("v0.1.0", "0.1.0"));
        assert!(!is_newer_version("0.0.9", "0.1.0"));
    }

    #[test]
    fn parses_github_release_and_custom_manifest() {
        let gh = r#"{"tag_name":"v0.2.5","body":"Added new UI","html_url":"https://example.com/dl","published_at":"2026-12-08T00:00:00Z"}"#;
        let info = parse_update_manifest(gh).unwrap();
        assert_eq!(info.version, "0.2.5");
        assert_eq!(info.notes, "Added new UI");
        assert_eq!(info.download_url, "https://example.com/dl");

        let custom = r#"{"version":"0.3.0","notes":"Faster H.264","download_url":"https://deskcontrol.app/dl"}"#;
        let info2 = parse_update_manifest(custom).unwrap();
        assert_eq!(info2.version, "0.3.0");
        assert_eq!(info2.notes, "Faster H.264");
    }
}
