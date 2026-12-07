use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::Result;
use rdesk_relay::{run_udp_reflector, RelayServer};
use tokio::net::{TcpListener, UdpSocket};
use tracing::info;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let bind_addr: SocketAddr = std::env::var("RDESK_RELAY_BIND")
        .unwrap_or_else(|_| "0.0.0.0:7480".to_string())
        .parse()?;

    let udp_bind = std::env::var("RDESK_UDP_BIND").ok();
    let mut udp_port = None;
    if let Some(addr_str) = udp_bind.filter(|s| !s.trim().is_empty()) {
        let addr: SocketAddr = addr_str.parse()?;
        let sock = Arc::new(UdpSocket::bind(addr).await?);
        udp_port = Some(sock.local_addr()?.port());
        info!("rdesk-relay UDP rendezvous listening on {addr}");
        tokio::spawn(async move {
            let _ = run_udp_reflector(sock).await;
        });
    }

    let listener = TcpListener::bind(bind_addr).await?;
    RelayServer::new(udp_port)
        .run_with_listener(listener)
        .await
}
