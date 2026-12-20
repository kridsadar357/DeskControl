pub mod auth;

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use futures_util::{SinkExt, StreamExt};
use rand::RngCore;
use rdesk_core::crypto::verify_registration;
use rdesk_core::protocol::{
    decode_versioned, encode_versioned, DirectCandidates, PeerId, RelayErrorReason, RelayMessage,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{mpsc, RwLock};
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info, warn};

const PEER_CHANNEL_CAPACITY: usize = 1024;
const SEND_TIMEOUT: Duration = Duration::from_secs(10);

struct PeerEntry {
    conn_id: u64,
    ed25519_pk: [u8; 32],
    candidates: DirectCandidates,
    tx: mpsc::Sender<Vec<u8>>,
    sessions: HashSet<u64>,
}

struct SessionEntry {
    peer_a: PeerId,
    peer_b: PeerId,
}

#[derive(Default)]
struct RelayRegistry {
    peers: HashMap<PeerId, PeerEntry>,
    sessions: HashMap<u64, SessionEntry>,
}

#[derive(Clone)]
pub struct RelayServer {
    state: Arc<RwLock<RelayRegistry>>,
    accounts: Arc<auth::AccountStore>,
    next_conn_id: Arc<AtomicU64>,
    next_session_id: Arc<AtomicU64>,
    udp_port: Option<u16>,
}

impl RelayServer {
    pub fn new(udp_port: Option<u16>) -> Self {
        Self {
            state: Arc::new(RwLock::new(RelayRegistry::default())),
            accounts: Arc::new(auth::AccountStore::load_from_env()),
            next_conn_id: Arc::new(AtomicU64::new(1)),
            next_session_id: Arc::new(AtomicU64::new(1)),
            udp_port,
        }
    }

    pub async fn run_with_listener(self, listener: TcpListener) -> Result<()> {
        let local_addr = listener.local_addr()?;
        info!("rdesk-relay listening on ws://{local_addr}");
        loop {
            let (stream, remote_addr) = listener.accept().await?;
            let _ = stream.set_nodelay(true);
            let server = self.clone();
            tokio::spawn(async move {
                if let Err(e) = server.handle_tcp(stream, remote_addr).await {
                    debug!("connection {remote_addr} ended: {e:#}");
                }
            });
        }
    }

    async fn handle_tcp(self, mut stream: TcpStream, remote_addr: SocketAddr) -> Result<()> {
        let mut peek_buf = [0u8; 1024];
        let n = tokio::time::timeout(Duration::from_secs(5), stream.peek(&mut peek_buf))
            .await
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or(0);
        let head = String::from_utf8_lossy(&peek_buf[..n]);
        let head_lower = head.to_ascii_lowercase();
        if (head.starts_with("GET /healthz") || head.starts_with("HEAD /healthz"))
            && !head_lower.contains("upgrade: websocket")
        {
            // Drain the peeked request so closing the socket does not send a TCP RST
            // (BSD/macOS reset connections closed with unread receive data).
            let mut sink = vec![0u8; n];
            let _ = tokio::io::AsyncReadExt::read(&mut stream, &mut sink).await;
            let resp = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
            stream.write_all(resp).await?;
            stream.shutdown().await?;
            return Ok(());
        }

        if !head_lower.contains("upgrade: websocket")
            && (head.starts_with("GET /api/")
                || head.starts_with("POST /api/")
                || head.starts_with("DELETE /api/")
                || head.starts_with("OPTIONS /api/"))
        {
            return self.handle_api_http(&mut stream).await;
        }

        if head.starts_with("GET ") && !head_lower.contains("upgrade: websocket") {
            // Consume the peeked request so closing after the response doesn't send a TCP RST.
            let mut sink = vec![0u8; n];
            let _ = tokio::io::AsyncReadExt::read(&mut stream, &mut sink).await;
            let req_path = head
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/")
                .split('?')
                .next()
                .unwrap_or("/");
            // Per-platform update manifests: Windows keeps /update.json (installed copies
            // already poll it); macOS uses /update-macos.json.
            let manifest = match req_path {
                "/update.json" => Some((
                    "/app/downloads/update.json",
                    &br#"{"version":"0.1.1","notes":"DeskControl v0.1.1","download_url":"https://rdesk-relay.riki-api.online/downloads/rdesk.exe"}"#[..],
                )),
                "/update-macos.json" => Some((
                    "/app/downloads/update-macos.json",
                    &br#"{"version":"0.1.1","notes":"DeskControl v0.1.1 for macOS","download_url":"https://rdesk-relay.riki-api.online/downloads/DeskControl-macos.dmg"}"#[..],
                )),
                _ => None,
            };
            if let Some((file, fallback)) = manifest {
                let bytes = match tokio::fs::read(file).await {
                    Ok(b) => b,
                    Err(_) => fallback.to_vec(),
                };
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store, no-cache, must-revalidate\r\nConnection: close\r\n\r\n",
                    bytes.len()
                );
                stream.write_all(hdr.as_bytes()).await?;
                stream.write_all(&bytes).await?;
                stream.shutdown().await?;
                return Ok(());
            }
            if let Some(fname) = req_path.strip_prefix("/downloads/") {
                if !fname.is_empty() && !fname.contains('/') && !fname.contains('\\') && !fname.contains("..") {
                    let fpath = std::path::Path::new("/app/downloads").join(fname);
                    if let Ok(bytes) = tokio::fs::read(&fpath).await {
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nContent-Disposition: attachment; filename=\"{fname}\"\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
                            bytes.len()
                        );
                        stream.write_all(hdr.as_bytes()).await?;
                        stream.write_all(&bytes).await?;
                        stream.shutdown().await?;
                        return Ok(());
                    }
                }
            }
            if let Some((ctype, body)) = serve_pwa_asset(req_path) {
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store, no-cache, must-revalidate\r\nPragma: no-cache\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(hdr.as_bytes()).await?;
                stream.write_all(body).await?;
                stream.shutdown().await?;
                return Ok(());
            }
            let not_found = b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nNot Found";
            stream.write_all(not_found).await?;
            stream.shutdown().await?;
            return Ok(());
        }

        let mut forwarded_ip: Option<IpAddr> = None;
        let ws_stream = tokio_tungstenite::accept_hdr_async(stream, |req: &Request, resp: Response| {
            if let Some(cf) = req.headers().get("cf-connecting-ip").and_then(|v| v.to_str().ok()) {
                if let Ok(ip) = cf.trim().parse::<IpAddr>() {
                    forwarded_ip = Some(ip);
                }
            } else if let Some(xff) = req.headers().get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
                if let Some(first) = xff.split(',').next() {
                    if let Ok(ip) = first.trim().parse::<IpAddr>() {
                        forwarded_ip = Some(ip);
                    }
                }
            }
            Ok(resp)
        })
        .await?;

        let observed_addr = SocketAddr::new(forwarded_ip.unwrap_or(remote_addr.ip()), remote_addr.port());
        let (mut ws_sink, mut ws_stream) = ws_stream.split();

        let mut challenge = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut challenge);
        let challenge_bytes = encode_versioned(&RelayMessage::ServerChallenge {
            nonce: challenge,
            udp_port: self.udp_port,
        })?;
        ws_sink.send(Message::Binary(challenge_bytes.into())).await?;

        // Wait for RegisterPeer
        let reg_msg = tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(item) = ws_stream.next().await {
                match item? {
                    Message::Binary(bin) => {
                        let decoded: RelayMessage = decode_versioned(&bin)?;
                        return Ok::<_, anyhow::Error>(Some(decoded));
                    }
                    Message::Ping(p) => {
                        ws_sink.send(Message::Pong(p)).await?;
                    }
                    Message::Close(_) => return Ok(None),
                    _ => {}
                }
            }
            Ok(None)
        })
        .await??;

        let Some(RelayMessage::RegisterPeer {
            peer_id,
            id_salt,
            ed25519_pk,
            x25519_pk,
            signature,
            local_candidates,
        }) = reg_msg
        else {
            let err = encode_versioned(&RelayMessage::RegistrationError {
                reason: "expected RegisterPeer".into(),
            })?;
            let _ = ws_sink.send(Message::Binary(err.into())).await;
            return Ok(());
        };

        if let Err(e) = verify_registration(
            peer_id,
            id_salt,
            &ed25519_pk,
            &x25519_pk,
            &challenge,
            &signature,
        ) {
            warn!("rejected registration of {peer_id} from {observed_addr}: bad signature: {e}");
            let err = encode_versioned(&RelayMessage::RegistrationError {
                reason: format!("signature verification failed: {e}"),
            })?;
            let _ = ws_sink.send(Message::Binary(err.into())).await;
            return Ok(());
        }

        let conn_id = self.next_conn_id.fetch_add(1, Ordering::Relaxed);
        let (tx, mut rx) = mpsc::channel::<Vec<u8>>(PEER_CHANNEL_CAPACITY);

        let replaced_sessions = {
            let mut reg = self.state.write().await;
            if let Some(existing) = reg.peers.get(&peer_id) {
                if existing.ed25519_pk != ed25519_pk {
                    warn!("rejected registration of {peer_id} from {observed_addr}: id collision");
                    let err = encode_versioned(&RelayMessage::RegistrationError {
                        reason: "peer id collision with another public key".into(),
                    })?;
                    let _ = ws_sink.send(Message::Binary(err.into())).await;
                    return Ok(());
                }
            }
            let old_sessions = reg
                .peers
                .remove(&peer_id)
                .map(|old| old.sessions)
                .unwrap_or_default();
            reg.peers.insert(
                peer_id,
                PeerEntry {
                    conn_id,
                    ed25519_pk,
                    candidates: local_candidates,
                    tx,
                    sessions: HashSet::new(),
                },
            );
            old_sessions
        };

        for sid in replaced_sessions {
            self.close_session(sid, "peer reconnected".into(), Some(peer_id))
                .await;
        }

        info!("registered peer {} from {}", peer_id, observed_addr);
        let reg_ok = encode_versioned(&RelayMessage::Registered {
            peer_id,
            observed_addr: Some(observed_addr),
        })?;
        ws_sink.send(Message::Binary(reg_ok.into())).await?;

        let writer_task = tokio::spawn(async move {
            while let Some(frame) = rx.recv().await {
                if ws_sink.send(Message::Binary(frame.into())).await.is_err() {
                    break;
                }
            }
            let _ = ws_sink.close().await;
        });

        while let Some(item) = ws_stream.next().await {
            match item {
                Ok(Message::Binary(bin)) => {
                    match decode_versioned::<RelayMessage>(&bin) {
                        Ok(msg) => {
                            if let Err(e) = self.handle_peer_message(peer_id, conn_id, msg).await {
                                warn!("peer {peer_id} message error: {e:#}");
                                break;
                            }
                        }
                        Err(e) => {
                            warn!("peer {peer_id} sent invalid frame: {e}");
                            break;
                        }
                    }
                }
                Ok(Message::Close(_)) => break,
                Ok(_) => {}
                Err(e) => {
                    debug!("ws error for peer {peer_id}: {e}");
                    break;
                }
            }
        }

        self.unregister_peer(peer_id, conn_id).await;
        writer_task.abort();
        Ok(())
    }

    async fn handle_peer_message(
        &self,
        from_id: PeerId,
        conn_id: u64,
        msg: RelayMessage,
    ) -> Result<()> {
        match msg {
            RelayMessage::UpdateCandidates { candidates } => {
                let mut reg = self.state.write().await;
                if let Some(peer) = reg.peers.get_mut(&from_id) {
                    if peer.conn_id == conn_id {
                        peer.candidates = candidates;
                    }
                }
            }
            RelayMessage::Ping { ts_ms } => {
                let tx = {
                    let reg = self.state.read().await;
                    reg.peers.get(&from_id).map(|p| p.tx.clone())
                };
                if let Some(tx) = tx {
                    let pong = encode_versioned(&RelayMessage::Pong { ts_ms })?;
                    let _ = tx.try_send(pong);
                }
            }
            RelayMessage::CheckPeers { peer_ids } => {
                let (tx, online) = {
                    let reg = self.state.read().await;
                    let tx = reg.peers.get(&from_id).map(|p| p.tx.clone());
                    let online: Vec<PeerId> = peer_ids
                        .into_iter()
                        .take(64)
                        .filter(|pid| reg.peers.contains_key(pid))
                        .collect();
                    (tx, online)
                };
                if let Some(tx) = tx {
                    let reply = encode_versioned(&RelayMessage::PeersStatus { online })?;
                    let _ = tx.try_send(reply);
                }
            }
            RelayMessage::ConnectRequest {
                request_id,
                target_id,
                direct_candidates,
            } => {
                if target_id == from_id {
                    self.send_to_peer(
                        from_id,
                        &RelayMessage::ConnectError {
                            request_id,
                            reason: RelayErrorReason::InvalidTarget,
                        },
                    )
                    .await;
                    return Ok(());
                }

                let setup = {
                    let mut reg = self.state.write().await;
                    let from_pk = match reg.peers.get(&from_id) {
                        Some(p) if p.conn_id == conn_id => p.ed25519_pk,
                        _ => return Ok(()),
                    };
                    let Some((target_pk, target_cands, target_tx)) = reg
                        .peers
                        .get(&target_id)
                        .map(|p| (p.ed25519_pk, p.candidates.clone(), p.tx.clone()))
                    else {
                        drop(reg);
                        info!("connect {from_id} -> {target_id}: target offline");
                        self.send_to_peer(
                            from_id,
                            &RelayMessage::ConnectError {
                                request_id,
                                reason: RelayErrorReason::PeerOffline,
                            },
                        )
                        .await;
                        return Ok(());
                    };
                    let from_tx = reg.peers.get(&from_id).map(|p| p.tx.clone());
                    let session_id = self.next_session_id.fetch_add(1, Ordering::Relaxed);
                    reg.sessions.insert(
                        session_id,
                        SessionEntry {
                            peer_a: from_id,
                            peer_b: target_id,
                        },
                    );
                    if let Some(p) = reg.peers.get_mut(&from_id) {
                        p.sessions.insert(session_id);
                    }
                    if let Some(p) = reg.peers.get_mut(&target_id) {
                        p.sessions.insert(session_id);
                    }
                    (session_id, from_pk, target_pk, target_cands, target_tx, from_tx)
                };

                let (session_id, from_pk, target_pk, target_cands, target_tx, from_tx) = setup;
                info!("connect {from_id} -> {target_id}: session {session_id} opened");
                let incoming_bytes = encode_versioned(&RelayMessage::IncomingConnection {
                    request_id,
                    session_id,
                    from_id,
                    from_ed25519_pk: from_pk,
                    direct_candidates,
                })?;
                let ack_bytes = encode_versioned(&RelayMessage::ConnectAck {
                    request_id,
                    session_id,
                    target_id,
                    target_ed25519_pk: target_pk,
                    direct_candidates: target_cands,
                })?;

                if tokio::time::timeout(SEND_TIMEOUT, target_tx.send(incoming_bytes))
                    .await
                    .is_err()
                {
                    self.close_session(session_id, "target peer send timeout".into(), None)
                        .await;
                    self.send_to_peer(
                        from_id,
                        &RelayMessage::ConnectError {
                            request_id,
                            reason: RelayErrorReason::PeerOffline,
                        },
                    )
                    .await;
                    return Ok(());
                }
                if let Some(ftx) = from_tx {
                    let _ = tokio::time::timeout(SEND_TIMEOUT, ftx.send(ack_bytes)).await;
                }
            }
            RelayMessage::SignalCandidates {
                session_id,
                direct_candidates,
            } => {
                if let Some((_, dst_tx)) = self.lookup_peer_tx(session_id, from_id).await {
                    let bytes = encode_versioned(&RelayMessage::SignalCandidates {
                        session_id,
                        direct_candidates,
                    })?;
                    let _ = tokio::time::timeout(SEND_TIMEOUT, dst_tx.send(bytes)).await;
                }
            }
            RelayMessage::RelayData { session_id, data } => {
                if let Some((dst_id, dst_tx)) = self.lookup_peer_tx(session_id, from_id).await {
                    let bytes = encode_versioned(&RelayMessage::RelayData { session_id, data })?;
                    if tokio::time::timeout(SEND_TIMEOUT, dst_tx.send(bytes))
                        .await
                        .is_err()
                    {
                        warn!("closing stalled session {session_id} toward {dst_id}");
                        self.close_session(session_id, "relay backpressure timeout".into(), None)
                            .await;
                    }
                }
            }
            RelayMessage::CloseSession { session_id, reason } => {
                self.close_session(session_id, reason, Some(from_id)).await;
            }
            _ => {}
        }
        Ok(())
    }

    async fn lookup_peer_tx(
        &self,
        session_id: u64,
        sender: PeerId,
    ) -> Option<(PeerId, mpsc::Sender<Vec<u8>>)> {
        let reg = self.state.read().await;
        let sess = reg.sessions.get(&session_id)?;
        let dst = if sess.peer_a == sender {
            sess.peer_b
        } else if sess.peer_b == sender {
            sess.peer_a
        } else {
            return None;
        };
        let tx = reg.peers.get(&dst)?.tx.clone();
        Some((dst, tx))
    }

    async fn send_to_peer(&self, target: PeerId, msg: &RelayMessage) {
        let tx = {
            let reg = self.state.read().await;
            reg.peers.get(&target).map(|p| p.tx.clone())
        };
        if let Some(tx) = tx {
            if let Ok(bytes) = encode_versioned(msg) {
                let _ = tokio::time::timeout(SEND_TIMEOUT, tx.send(bytes)).await;
            }
        }
    }

    async fn close_session(&self, session_id: u64, reason: String, initiator: Option<PeerId>) {
        let peers_to_notify = {
            let mut reg = self.state.write().await;
            let Some(sess) = reg.sessions.remove(&session_id) else {
                return;
            };
            info!(
                "session {session_id} ({} <-> {}) closed: {reason}",
                sess.peer_a, sess.peer_b
            );
            let mut notify = Vec::new();
            for pid in [sess.peer_a, sess.peer_b] {
                if let Some(p) = reg.peers.get_mut(&pid) {
                    p.sessions.remove(&session_id);
                    if initiator != Some(pid) {
                        notify.push(p.tx.clone());
                    }
                }
            }
            notify
        };
        if let Ok(bytes) = encode_versioned(&RelayMessage::CloseSession { session_id, reason }) {
            for tx in peers_to_notify {
                let _ = tx.try_send(bytes.clone());
            }
        }
    }

    async fn unregister_peer(&self, peer_id: PeerId, conn_id: u64) {
        let sessions = {
            let mut reg = self.state.write().await;
            let matches = reg
                .peers
                .get(&peer_id)
                .map(|p| p.conn_id == conn_id)
                .unwrap_or(false);
            if !matches {
                return;
            }
            reg.peers
                .remove(&peer_id)
                .map(|p| p.sessions)
                .unwrap_or_default()
        };
        info!("unregistered peer {peer_id}");
        for sid in sessions {
            self.close_session(sid, "peer disconnected".into(), Some(peer_id))
                .await;
        }
    }

    async fn handle_api_http(&self, stream: &mut TcpStream) -> Result<()> {
        let mut raw = Vec::with_capacity(4096);
        let mut tmp = [0u8; 2048];
        let header_end;
        loop {
            let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut tmp))
                .await
                .unwrap_or(Ok(0))?;
            if n == 0 {
                return Ok(());
            }
            raw.extend_from_slice(&tmp[..n]);
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = pos + 4;
                break;
            }
            if raw.len() > 32_768 {
                return Ok(());
            }
        }

        let header_str = String::from_utf8_lossy(&raw[..header_end]).to_string();
        let mut lines = header_str.lines();
        let req_line = lines.next().unwrap_or("");
        let mut parts = req_line.split_whitespace();
        let method = parts.next().unwrap_or("");
        let full_target = parts.next().unwrap_or("/");
        let (path, query) = full_target.split_once('?').unwrap_or((full_target, ""));

        let mut content_len = 0usize;
        let mut bearer_token = String::new();
        for l in lines {
            if let Some((k, v)) = l.split_once(':') {
                let kl = k.trim().to_ascii_lowercase();
                if kl == "content-length" {
                    content_len = v.trim().parse::<usize>().unwrap_or(0).min(65_536);
                } else if kl == "authorization" {
                    if let Some(t) = v.trim().strip_prefix("Bearer ").or_else(|| v.trim().strip_prefix("bearer ")) {
                        bearer_token = t.trim().to_string();
                    }
                }
            }
        }

        while raw.len() < header_end + content_len {
            let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut tmp))
                .await
                .unwrap_or(Ok(0))?;
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&tmp[..n]);
        }
        let body = &raw[header_end..(header_end + content_len).min(raw.len())];

        if method == "OPTIONS" {
            let resp = "HTTP/1.1 204 No Content\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, POST, DELETE, OPTIONS\r\nAccess-Control-Allow-Headers: Content-Type, Authorization\r\nConnection: close\r\n\r\n";
            stream.write_all(resp.as_bytes()).await?;
            stream.shutdown().await?;
            return Ok(());
        }

        let (status, json_val) = match (method, path) {
            ("POST", "/api/register") => {
                #[derive(serde::Deserialize)]
                struct Req {
                    username: String,
                    password: String,
                }
                match serde_json::from_slice::<Req>(body) {
                    Ok(r) => match self.accounts.register(&r.username, &r.password).await {
                        Ok((token, username)) => (
                            200,
                            serde_json::json!({ "token": token, "username": username, "devices": [] }),
                        ),
                        Err(e) => (400, serde_json::json!({ "error": e })),
                    },
                    Err(_) => (400, serde_json::json!({ "error": "invalid JSON" })),
                }
            }
            ("POST", "/api/login") => {
                #[derive(serde::Deserialize)]
                struct Req {
                    username: String,
                    password: String,
                }
                match serde_json::from_slice::<Req>(body) {
                    Ok(r) => match self.accounts.login(&r.username, &r.password).await {
                        Ok((token, username, devices)) => (
                            200,
                            serde_json::json!({ "token": token, "username": username, "devices": devices }),
                        ),
                        Err(e) => (401, serde_json::json!({ "error": e })),
                    },
                    Err(_) => (400, serde_json::json!({ "error": "invalid JSON" })),
                }
            }
            ("GET", "/api/devices") => match self.accounts.list_devices(&bearer_token).await {
                Ok((username, devices)) => (
                    200,
                    serde_json::json!({ "username": username, "devices": devices }),
                ),
                Err(e) => (401, serde_json::json!({ "error": e })),
            },
            ("POST", "/api/devices") => {
                match serde_json::from_slice::<auth::SavedDevice>(body) {
                    Ok(dev) => match self.accounts.upsert_device(&bearer_token, dev).await {
                        Ok(devices) => (200, serde_json::json!({ "devices": devices })),
                        Err(e) => (400, serde_json::json!({ "error": e })),
                    },
                    Err(_) => (400, serde_json::json!({ "error": "invalid device JSON" })),
                }
            }
            ("DELETE", "/api/devices") => {
                let peer_id = query
                    .split('&')
                    .find_map(|kv| kv.strip_prefix("peer_id="))
                    .unwrap_or("");
                match self.accounts.delete_device(&bearer_token, peer_id).await {
                    Ok(devices) => (200, serde_json::json!({ "devices": devices })),
                    Err(e) => (400, serde_json::json!({ "error": e })),
                }
            }
            _ => (404, serde_json::json!({ "error": "not found" })),
        };

        let out = json_val.to_string();
        let status_text = match status {
            200 => "200 OK",
            400 => "400 Bad Request",
            401 => "401 Unauthorized",
            _ => "404 Not Found",
        };
        let hdr = format!(
            "HTTP/1.1 {status_text}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
            out.len()
        );
        stream.write_all(hdr.as_bytes()).await?;
        stream.write_all(out.as_bytes()).await?;
        stream.shutdown().await?;
        Ok(())
    }
}

fn serve_pwa_asset(path: &str) -> Option<(&'static str, &'static [u8])> {
    match path {
        "/" | "/index.html" => Some((
            "text/html; charset=utf-8",
            include_bytes!("../../../pwa/index.html"),
        )),
        "/download" | "/download.html" | "/guide" => Some((
            "text/html; charset=utf-8",
            include_bytes!("../../../pwa/download.html"),
        )),
        "/styles.css" => Some((
            "text/css; charset=utf-8",
            include_bytes!("../../../pwa/styles.css"),
        )),
        "/app.js" => Some((
            "application/javascript; charset=utf-8",
            include_bytes!("../../../pwa/app.js"),
        )),
        "/crypto.js" => Some((
            "application/javascript; charset=utf-8",
            include_bytes!("../../../pwa/crypto.js"),
        )),
        "/protocol.js" => Some((
            "application/javascript; charset=utf-8",
            include_bytes!("../../../pwa/protocol.js"),
        )),
        "/manifest.webmanifest" => Some((
            "application/manifest+json; charset=utf-8",
            include_bytes!("../../../pwa/manifest.webmanifest"),
        )),
        "/sw.js" => Some((
            "application/javascript; charset=utf-8",
            include_bytes!("../../../pwa/sw.js"),
        )),
        "/icon-192.png" => Some(("image/png", include_bytes!("../../../pwa/icon-192.png"))),
        "/icon-512.png" => Some(("image/png", include_bytes!("../../../pwa/icon-512.png"))),
        "/beach-bg.jpg" => Some((
            "image/jpeg",
            include_bytes!("../../../pwa/beach-bg.jpg"),
        )),
        _ => None,
    }
}

/// Optional lightweight UDP rendezvous reflector for NAT-mapped UDP address discovery.
pub async fn run_udp_reflector(udp_socket: Arc<UdpSocket>) -> Result<()> {
    let mut buf = [0u8; 512];
    loop {
        let (n, addr) = udp_socket.recv_from(&mut buf).await?;
        if n >= 8 && &buf[..8] == b"RDSKSTUN" {
            let reply = format!("RDSKADDR {}", addr);
            let _ = udp_socket.send_to(reply.as_bytes(), addr).await;
        }
    }
}
