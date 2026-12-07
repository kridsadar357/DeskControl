use std::net::{IpAddr, SocketAddr, UdpSocket};

use anyhow::{bail, Context, Result};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::protocol::MAX_FRAME_SIZE;

/// Writes a 4-byte big-endian length-prefixed frame.
pub async fn write_framed<W: AsyncWrite + Unpin>(writer: &mut W, data: &[u8]) -> Result<()> {
    if data.len() > MAX_FRAME_SIZE {
        bail!("frame exceeds max size: {}", data.len());
    }
    let len = data.len() as u32;
    writer.write_all(&len.to_be_bytes()).await?;
    writer.write_all(data).await?;
    Ok(())
}

/// Reads a 4-byte big-endian length-prefixed frame.
pub async fn read_framed<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Vec<u8>> {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > MAX_FRAME_SIZE {
        bail!("incoming frame exceeds max size: {len}");
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    Ok(buf)
}

/// Best-effort discovery of non-loopback LAN IPv4 addresses on this machine.
pub fn discover_local_ips() -> Vec<IpAddr> {
    let mut ips = Vec::new();
    // Connect UDP socket to a public IP (no packet sent) to learn primary outbound interface IP.
    for target in ["1.1.1.1:80", "8.8.8.8:80", "192.168.1.1:80", "10.0.0.1:80"] {
        if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
            if sock.connect(target).is_ok() {
                if let Ok(local) = sock.local_addr() {
                    let ip = local.ip();
                    if !ip.is_loopback() && !ip.is_unspecified() && !ips.contains(&ip) {
                        ips.push(ip);
                    }
                }
            }
        }
    }
    ips
}

/// Builds candidate direct TCP/UDP socket addresses from local interface IPs.
pub fn build_local_candidates(tcp_port: u16, udp_port: u16) -> crate::protocol::DirectCandidates {
    let ips = discover_local_ips();
    let mut tcp_addrs = Vec::new();
    let mut udp_addrs = Vec::new();
    for ip in ips {
        if tcp_port != 0 {
            tcp_addrs.push(SocketAddr::new(ip, tcp_port));
        }
        if udp_port != 0 {
            udp_addrs.push(SocketAddr::new(ip, udp_port));
        }
    }
    crate::protocol::DirectCandidates {
        tcp_addrs,
        udp_addrs,
    }
}

/// Normalizes user-entered relay URL to a WebSocket endpoint (`ws://` or `wss://`).
pub fn normalize_relay_ws_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("relay URL is empty");
    }
    let parsed = url::Url::parse(trimmed).context("invalid relay URL")?;
    match parsed.scheme() {
        "ws" | "wss" => Ok(parsed.to_string()),
        "http" => {
            let mut u = parsed;
            let _ = u.set_scheme("ws");
            if u.path() == "/" || u.path().is_empty() {
                u.set_path("/ws");
            }
            Ok(u.to_string())
        }
        "https" => {
            let mut u = parsed;
            let _ = u.set_scheme("wss");
            if u.path() == "/" || u.path().is_empty() {
                u.set_path("/ws");
            }
            Ok(u.to_string())
        }
        other => bail!("unsupported relay URL scheme: {other}"),
    }
}
