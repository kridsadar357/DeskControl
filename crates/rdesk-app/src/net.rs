use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use futures_util::{SinkExt, StreamExt};
use rdesk_core::config::AppConfig;
use rdesk_core::crypto::{
    generate_otp, verify_otp, verify_password, AuthRateLimiter, IdentityKeys, NoiseEncryptor,
    NoiseHandshake, NoiseRole, VerifiedPeerInfo,
};
use rdesk_core::protocol::{
    decode_versioned, encode_versioned, AuthMode, AuthStatus, DirectCandidates, MonitorInfo,
    PeerId, RelayMessage, SessionMessage, SessionPermissions, DIRECT_MAGIC, PROTOCOL_VERSION,
    InputEvent, ShareMember, ShareRole, ShareState,
};
use rdesk_core::transport::{build_local_candidates, normalize_relay_ws_url, read_framed, write_framed};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{mpsc, oneshot, RwLock};
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info, warn};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TransportKind {
    DirectLanTcp,
    DirectUdpPunch,
    RelayWss,
}

impl std::fmt::Display for TransportKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DirectLanTcp => write!(f, "Direct LAN (TCP)"),
            Self::DirectUdpPunch => write!(f, "Direct P2P (UDP)"),
            Self::RelayWss => write!(f, "Relay (WSS)"),
        }
    }
}

#[derive(Debug, Clone)]
pub enum RelayStatus {
    Disconnected,
    Connecting,
    Online { observed_addr: Option<SocketAddr> },
    Error(String),
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PendingConsentRequest {
    pub session_id: u64,
    pub peer_id: PeerId,
    pub client_name: String,
    pub fingerprint: String,
    pub session_sas: String,
    pub otp_verified: bool,
    pub requested_permissions: SessionPermissions,
}

#[allow(dead_code)]
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ActiveHostSessionInfo {
    pub session_id: u64,
    pub peer_id: PeerId,
    pub client_name: String,
    pub fingerprint: String,
    pub session_sas: String,
    pub transport: TransportKind,
    pub permissions: SessionPermissions,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub enum ViewerEvent {
    Connecting {
        target_id: PeerId,
        stage: String,
    },
    WaitingHostConsent {
        session_id: u64,
        peer: VerifiedPeerInfo,
        transport: TransportKind,
    },
    Connected {
        session_id: u64,
        peer: VerifiedPeerInfo,
        transport: TransportKind,
        permissions: SessionPermissions,
        monitors: Vec<MonitorInfo>,
        host_name: String,
        host_os: String,
    },
    Message {
        session_id: u64,
        msg: SessionMessage,
    },
    Disconnected {
        session_id: Option<u64>,
        reason: String,
    },
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub enum HostEvent {
    RelayStatusChanged(RelayStatus),
    ServiceHostMode(bool),
    PeersStatus(Vec<PeerId>),
    OtpRotated(String),
    ConsentRequested(PendingConsentRequest),
    SessionStarted(ActiveHostSessionInfo),
    SessionEnded { session_id: u64, reason: String },
    SessionMessage { session_id: u64, msg: SessionMessage },
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum ConsentDecision {
    Accept(SessionPermissions),
    Deny(String),
}

/// Abstract ordered reliable packet link used beneath Noise_XX.
pub struct RawLink {
    pub kind: TransportKind,
    pub tx: mpsc::Sender<Vec<u8>>,
    pub rx: mpsc::Receiver<Vec<u8>>,
}

#[derive(Clone)]
pub struct NetworkEngineHandle {
    cmd_tx: mpsc::Sender<NetCommand>,
    viewer_files: crate::files::FileTransferManager,
}

#[allow(dead_code)]
enum NetCommand {
    UpdateRelayUrl(String),
    RefreshOtp(String),
    UpdateConfig(AppConfig),
    ConnectViewer {
        target_id: PeerId,
        mode: AuthMode,
        password: Option<String>,
        requested_permissions: SessionPermissions,
    },
    SendViewerMessage {
        session_id: u64,
        msg: SessionMessage,
    },
    UploadViewerFile {
        session_id: u64,
        local_path: std::path::PathBuf,
        remote_target_path: String,
    },
    DownloadViewerFile {
        session_id: u64,
        remote_path: String,
        local_target_path: String,
    },
    CancelViewerTransfer {
        session_id: u64,
        transfer_id: u64,
    },
    DisconnectViewer {
        session_id: u64,
    },
    SendHostMessage {
        session_id: u64,
        msg: SessionMessage,
    },
    RespondConsent {
        session_id: u64,
        decision: ConsentDecision,
    },
    DisconnectHostSession {
        session_id: u64,
    },
    DisconnectAllHostSessions,
    CheckPeers(Vec<PeerId>),
    SetViewerOnlyRelay(bool),
}

#[allow(dead_code)]
impl NetworkEngineHandle {
    pub fn update_relay_url(&self, url: String) {
        let _ = self.cmd_tx.try_send(NetCommand::UpdateRelayUrl(url));
    }
    pub fn refresh_otp(&self, otp: String) {
        let _ = self.cmd_tx.try_send(NetCommand::RefreshOtp(otp));
    }
    pub fn update_config(&self, cfg: AppConfig) {
        let _ = self.cmd_tx.try_send(NetCommand::UpdateConfig(cfg));
    }
    pub fn connect_viewer(
        &self,
        target_id: PeerId,
        mode: AuthMode,
        password: Option<String>,
        requested_permissions: SessionPermissions,
    ) {
        let _ = self.cmd_tx.try_send(NetCommand::ConnectViewer {
            target_id,
            mode,
            password,
            requested_permissions,
        });
    }
    pub fn send_viewer_message(&self, session_id: u64, msg: SessionMessage) {
        let _ = self
            .cmd_tx
            .try_send(NetCommand::SendViewerMessage { session_id, msg });
    }
    pub fn viewer_files(&self) -> &crate::files::FileTransferManager {
        &self.viewer_files
    }
    pub fn upload_viewer_file(
        &self,
        session_id: u64,
        local_path: std::path::PathBuf,
        remote_target_path: String,
    ) {
        let _ = self.cmd_tx.try_send(NetCommand::UploadViewerFile {
            session_id,
            local_path,
            remote_target_path,
        });
    }
    pub fn download_viewer_file(
        &self,
        session_id: u64,
        remote_path: String,
        local_target_path: String,
    ) {
        let _ = self.cmd_tx.try_send(NetCommand::DownloadViewerFile {
            session_id,
            remote_path,
            local_target_path,
        });
    }
    pub fn cancel_viewer_transfer(&self, session_id: u64, transfer_id: u64) {
        let _ = self.cmd_tx.try_send(NetCommand::CancelViewerTransfer {
            session_id,
            transfer_id,
        });
    }
    pub fn disconnect_viewer(&self, session_id: u64) {
        let _ = self
            .cmd_tx
            .try_send(NetCommand::DisconnectViewer { session_id });
    }
    pub fn send_host_message(&self, session_id: u64, msg: SessionMessage) {
        let _ = self
            .cmd_tx
            .try_send(NetCommand::SendHostMessage { session_id, msg });
    }
    pub fn respond_consent(&self, session_id: u64, decision: ConsentDecision) {
        let _ = self
            .cmd_tx
            .try_send(NetCommand::RespondConsent { session_id, decision });
    }
    pub fn disconnect_host_session(&self, session_id: u64) {
        let _ = self
            .cmd_tx
            .try_send(NetCommand::DisconnectHostSession { session_id });
    }
    pub fn disconnect_all_host_sessions(&self) {
        let _ = self.cmd_tx.try_send(NetCommand::DisconnectAllHostSessions);
    }
    pub fn check_peers(&self, peer_ids: Vec<PeerId>) {
        let _ = self.cmd_tx.try_send(NetCommand::CheckPeers(peer_ids));
    }
    pub fn set_viewer_only_relay(&self, viewer_only: bool) {
        let _ = self.cmd_tx.try_send(NetCommand::SetViewerOnlyRelay(viewer_only));
    }
}

struct SharedState {
    identity: IdentityKeys,
    relay_identity: RwLock<IdentityKeys>,
    viewer_only_relay: RwLock<bool>,
    config: RwLock<AppConfig>,
    current_otp: RwLock<String>,
    rate_limiter: StdMutex<AuthRateLimiter>,
    relay_tx: RwLock<Option<mpsc::Sender<RelayMessage>>>,
    pending_connects: RwLock<HashMap<u64, oneshot::Sender<Result<ConnectAckInfo>>>>,
    relay_session_rx: RwLock<HashMap<u64, mpsc::Sender<Vec<u8>>>>,
    direct_tcp_pending: RwLock<HashMap<u64, oneshot::Sender<RawLink>>>,
    udp_sessions: RwLock<HashMap<u64, Arc<UdpPunchChannel>>>,
    pending_consents: RwLock<HashMap<u64, oneshot::Sender<ConsentDecision>>>,
    active_host_sessions: RwLock<HashMap<u64, ActiveSessionControl>>,
    /// Shared sessions keyed by the owner's session id.
    share_groups: StdMutex<HashMap<u64, ShareGroup>>,
    active_viewer_sessions: RwLock<HashMap<u64, mpsc::Sender<SessionMessage>>>,
    viewer_files: crate::files::FileTransferManager,
    tcp_port: RwLock<u16>,
    udp_port: RwLock<u16>,
    udp_socket: RwLock<Option<Arc<UdpSocket>>>,
    stun_udp_addr: RwLock<Option<SocketAddr>>,
}

struct ConnectAckInfo {
    session_id: u64,
    direct_candidates: DirectCandidates,
}

struct ShareMemberEntry {
    name: String,
    peer_id: String,
    role: ShareRole,
    admitted: bool,
    wants_control: bool,
    tx: mpsc::Sender<SessionMessage>,
    admit_tx: Option<oneshot::Sender<bool>>,
}

/// One owner session shared with several member sessions. Video is encoded once by the
/// owner's worker and fanned out; members' input reaches the owner's worker only while
/// they hold control. Only the owner (or the host) can end the shared session.
struct ShareGroup {
    code: String,
    owner_name: String,
    owner_tx: mpsc::Sender<SessionMessage>,
    owner_can_input: bool,
    worker: crate::host_session::HostWorkerHandle,
    fanout: crate::host_session::VideoFanout,
    members: BTreeMap<u64, ShareMemberEntry>,
    controller: Option<u64>,
}

impl ShareGroup {
    fn state_for(&self, you: u64) -> ShareState {
        ShareState {
            active: true,
            owner_name: self.owner_name.clone(),
            you,
            controller: self.controller,
            members: self
                .members
                .iter()
                // Members only see who is actually in; the owner also sees pending requests.
                .filter(|(_, m)| you == 0 || m.admitted)
                .map(|(id, m)| ShareMember {
                    member_id: *id,
                    name: m.name.clone(),
                    peer_id: m.peer_id.clone(),
                    role: m.role,
                    admitted: m.admitted,
                    wants_control: m.wants_control,
                })
                .collect(),
        }
    }

    fn broadcast(&self) {
        let _ = self.owner_tx.try_send(SessionMessage::ShareState(self.state_for(0)));
        for (id, m) in &self.members {
            if m.admitted {
                let _ = m.tx.try_send(SessionMessage::ShareState(self.state_for(*id)));
            }
        }
    }

    /// Changes who holds keyboard/mouse; releases held keys so nothing stays pressed.
    fn set_controller(&mut self, who: Option<u64>) {
        if self.controller != who {
            self.worker.send(crate::host_session::HostWorkerCmd::InjectInput(
                InputEvent::ReleaseAllModifiers,
            ));
            self.controller = who;
        }
        if let Some(id) = who {
            if let Some(m) = self.members.get_mut(&id) {
                m.wants_control = false;
            }
        }
    }

    fn remove_member(&mut self, id: u64) {
        self.members.remove(&id);
        if let Ok(mut f) = self.fanout.lock() {
            f.retain(|(sid, _)| *sid != id);
        }
        if self.controller == Some(id) {
            self.set_controller(None);
        }
    }
}

/// Human-friendly share code, e.g. `DC-7KQ2-M9XA-4HWT` (60 bits, no ambiguous characters).
fn generate_share_code() -> String {
    use rand::Rng;
    const ALPHABET: &[u8] = b"23456789ABCDEFGHJKMNPQRSTUVWXYZ";
    let mut rng = rand::thread_rng();
    let mut out = String::from("DC");
    for _ in 0..3 {
        out.push('-');
        for _ in 0..4 {
            out.push(ALPHABET[rng.gen_range(0..ALPHABET.len())] as char);
        }
    }
    out
}

fn normalize_share_code(raw: &str) -> String {
    let compact: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let body = compact.strip_prefix("DC").unwrap_or(&compact);
    if body.len() != 12 {
        return compact;
    }
    format!("DC-{}-{}-{}", &body[0..4], &body[4..8], &body[8..12])
}

fn end_share_member(shared: &SharedState, owner_sid: u64, member_sid: u64) {
    if let Some(g) = shared.share_groups.lock().unwrap().get_mut(&owner_sid) {
        g.remove_member(member_sid);
        g.broadcast();
    }
}

async fn cancel_host_session(shared: &SharedState, session_id: u64, reason: &str) {
    if let Some(ctrl) = shared.active_host_sessions.write().await.get_mut(&session_id) {
        if let Some(tx) = ctrl.cancel_tx.take() {
            let _ = tx.send(reason.to_string());
        }
    }
}

/// Ends a shared session: every member is disconnected.
async fn end_share_group(shared: &SharedState, owner_sid: u64, reason: &str) {
    let group = shared.share_groups.lock().unwrap().remove(&owner_sid);
    if let Some(g) = group {
        if let Ok(mut f) = g.fanout.lock() {
            f.clear();
        }
        g.worker.send(crate::host_session::HostWorkerCmd::InjectInput(
            InputEvent::ReleaseAllModifiers,
        ));
        for (id, m) in g.members {
            if let Some(tx) = m.admit_tx {
                let _ = tx.send(false);
            }
            cancel_host_session(shared, id, reason).await;
        }
        let _ = g.owner_tx.try_send(SessionMessage::ShareState(ShareState {
            active: false,
            owner_name: g.owner_name,
            you: 0,
            controller: None,
            members: Vec::new(),
        }));
    }
}

struct ActiveSessionControl {
    outbound_tx: mpsc::Sender<SessionMessage>,
    cancel_tx: Option<oneshot::Sender<String>>,
}

pub fn spawn_network_engine(
    rt: &tokio::runtime::Handle,
    identity: IdentityKeys,
    initial_config: AppConfig,
    initial_otp: String,
    host_events_tx: mpsc::UnboundedSender<HostEvent>,
    viewer_events_tx: mpsc::UnboundedSender<ViewerEvent>,
    repaint_cb: Arc<dyn Fn() + Send + Sync>,
) -> NetworkEngineHandle {
    spawn_network_engine_with_mode(
        rt,
        identity,
        initial_config,
        initial_otp,
        host_events_tx,
        viewer_events_tx,
        repaint_cb,
        false,
    )
}

pub fn spawn_network_engine_with_mode(
    rt: &tokio::runtime::Handle,
    identity: IdentityKeys,
    initial_config: AppConfig,
    initial_otp: String,
    host_events_tx: mpsc::UnboundedSender<HostEvent>,
    viewer_events_tx: mpsc::UnboundedSender<ViewerEvent>,
    repaint_cb: Arc<dyn Fn() + Send + Sync>,
    viewer_only_relay: bool,
) -> NetworkEngineHandle {
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<NetCommand>(256);
    let viewer_files = crate::files::FileTransferManager::new();
    let relay_identity = if viewer_only_relay {
        IdentityKeys::generate()
    } else {
        identity.clone()
    };

    let shared = Arc::new(SharedState {
        identity,
        relay_identity: RwLock::new(relay_identity),
        viewer_only_relay: RwLock::new(viewer_only_relay),
        config: RwLock::new(initial_config.clone()),
        current_otp: RwLock::new(initial_otp),
        rate_limiter: StdMutex::new(AuthRateLimiter::default()),
        relay_tx: RwLock::new(None),
        pending_connects: RwLock::new(HashMap::new()),
        relay_session_rx: RwLock::new(HashMap::new()),
        direct_tcp_pending: RwLock::new(HashMap::new()),
        udp_sessions: RwLock::new(HashMap::new()),
        pending_consents: RwLock::new(HashMap::new()),
        active_host_sessions: RwLock::new(HashMap::new()),
        share_groups: StdMutex::new(HashMap::new()),
        active_viewer_sessions: RwLock::new(HashMap::new()),
        viewer_files: viewer_files.clone(),
        tcp_port: RwLock::new(0),
        udp_port: RwLock::new(0),
        udp_socket: RwLock::new(None),
        stun_udp_addr: RwLock::new(None),
    });

    rt.spawn(async move {
        // Bind Direct TCP listener (ephemeral port 0 in viewer-only mode so Service keeps preferred_port)
        let preferred_port = if viewer_only_relay {
            0
        } else {
            initial_config.direct_tcp_port
        };
        let tcp_listener = match TcpListener::bind(("0.0.0.0", preferred_port)).await {
            Ok(l) => Some(l),
            Err(_) => TcpListener::bind("0.0.0.0:0").await.ok(),
        };
        if let Some(listener) = tcp_listener {
            if let Ok(addr) = listener.local_addr() {
                *shared.tcp_port.write().await = addr.port();
                info!("Direct TCP listener bound on {addr}");
            }
            let s = Arc::clone(&shared);
            tokio::spawn(async move {
                run_direct_tcp_accept_loop(s, listener).await;
            });
        }

        // Bind UDP socket for STUN/hole-punching
        let udp_socket = match UdpSocket::bind("0.0.0.0:0").await {
            Ok(sock) => {
                let port = sock.local_addr().map(|a| a.port()).unwrap_or(0);
                *shared.udp_port.write().await = port;
                let arc_sock = Arc::new(sock);
                *shared.udp_socket.write().await = Some(Arc::clone(&arc_sock));
                let s = Arc::clone(&shared);
                let sock_rx = Arc::clone(&arc_sock);
                tokio::spawn(async move {
                    run_udp_dispatch_loop(s, sock_rx).await;
                });
                Some(arc_sock)
            }
            Err(e) => {
                warn!("failed to bind UDP socket: {e}");
                None
            }
        };

        // Relay reconnect supervisor
        let (relay_reload_tx, mut relay_reload_rx) = mpsc::channel::<String>(16);
        let s_relay = Arc::clone(&shared);
        let host_tx_relay = host_events_tx.clone();
        let repaint_relay = Arc::clone(&repaint_cb);
        let udp_for_relay = udp_socket.clone();
        tokio::spawn(async move {
            let mut current_url = s_relay.config.read().await.relay_url.clone();
            loop {
                let (stop_tx, stop_rx) = oneshot::channel::<()>();
                let s_conn = Arc::clone(&s_relay);
                let h_tx = host_tx_relay.clone();
                let r_cb = Arc::clone(&repaint_relay);
                let u_sock = udp_for_relay.clone();
                let url_clone = current_url.clone();
                let mut conn_task = tokio::spawn(async move {
                    run_relay_connection(s_conn, url_clone, h_tx, r_cb, u_sock, stop_rx).await;
                });

                tokio::select! {
                    Some(new_url) = relay_reload_rx.recv() => {
                        current_url = new_url;
                        let _ = stop_tx.send(());
                        let _ = (&mut conn_task).await;
                    }
                    _ = &mut conn_task => {
                        tokio::select! {
                            Some(new_url) = relay_reload_rx.recv() => {
                                current_url = new_url;
                            }
                            _ = tokio::time::sleep(Duration::from_secs(3)) => {}
                        }
                    }
                }
            }
        });

        // Dynamic Windows Service watcher (for GUI mode): if Windows Service starts while GUI is open,
        // automatically yield the host PeerId and switch GUI to ephemeral viewer-only relay identity.
        #[cfg(all(windows, not(test)))]
        {
            let is_service_proc = std::env::args().any(|a| a == "--service" || a == "--host-agent");
            if !is_service_proc {
                let s_watch = Arc::clone(&shared);
                let reload_watch = relay_reload_tx.clone();
                let h_tx_watch = host_events_tx.clone();
                let r_cb_watch = Arc::clone(&repaint_cb);
                tokio::spawn(async move {
                    loop {
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        let (_, svc_running) = crate::service::is_service_installed_and_running();
                        let cur_vo = *s_watch.viewer_only_relay.read().await;
                        if svc_running && !cur_vo {
                            *s_watch.viewer_only_relay.write().await = true;
                            *s_watch.relay_identity.write().await = IdentityKeys::generate();
                            let mut map = s_watch.active_host_sessions.write().await;
                            for (_, mut ctrl) in map.drain() {
                                if let Some(cancel) = ctrl.cancel_tx.take() {
                                    let _ = cancel.send("yielded host role to Windows service".into());
                                }
                            }
                            let url = s_watch.config.read().await.relay_url.clone();
                            let _ = reload_watch.send(url).await;
                            let _ = h_tx_watch.send(HostEvent::ServiceHostMode(true));
                            r_cb_watch();
                        } else if !svc_running && cur_vo {
                            *s_watch.viewer_only_relay.write().await = false;
                            *s_watch.relay_identity.write().await = s_watch.identity.clone();
                            let url = s_watch.config.read().await.relay_url.clone();
                            let _ = reload_watch.send(url).await;
                            let _ = h_tx_watch.send(HostEvent::ServiceHostMode(false));
                            r_cb_watch();
                        }
                    }
                });
            }
        }

        let mut next_req_id: u64 = 1;
        while let Some(cmd) = cmd_rx.recv().await {
            match cmd {
                NetCommand::UpdateRelayUrl(url) => {
                    shared.config.write().await.relay_url = url.clone();
                    let _ = relay_reload_tx.send(url).await;
                }
                NetCommand::RefreshOtp(otp) => {
                    *shared.current_otp.write().await = otp;
                }
                NetCommand::UpdateConfig(cfg) => {
                    let old_url = shared.config.read().await.relay_url.clone();
                    let new_url = cfg.relay_url.clone();
                    *shared.config.write().await = cfg;
                    if old_url != new_url {
                        let _ = relay_reload_tx.send(new_url).await;
                    }
                }
                NetCommand::ConnectViewer {
                    target_id,
                    mode,
                    password,
                    requested_permissions,
                } => {
                    let req_id = next_req_id;
                    next_req_id += 1;
                    let s = Arc::clone(&shared);
                    let v_tx = viewer_events_tx.clone();
                    let r_cb = Arc::clone(&repaint_cb);
                    let u_sock = udp_socket.clone();
                    tokio::spawn(async move {
                        run_viewer_connect(
                            s,
                            u_sock,
                            req_id,
                            target_id,
                            mode,
                            password,
                            requested_permissions,
                            v_tx,
                            r_cb,
                        )
                        .await;
                    });
                }
                NetCommand::SendViewerMessage { session_id, msg } => {
                    let tx = shared
                        .active_viewer_sessions
                        .read()
                        .await
                        .get(&session_id)
                        .cloned();
                    if let Some(tx) = tx {
                        let _ = tx.try_send(msg);
                    }
                }
                NetCommand::UploadViewerFile {
                    session_id,
                    local_path,
                    remote_target_path,
                } => {
                    let tx = shared
                        .active_viewer_sessions
                        .read()
                        .await
                        .get(&session_id)
                        .cloned();
                    if let Some(tx) = tx {
                        shared
                            .viewer_files
                            .spawn_upload(local_path, remote_target_path, tx);
                    }
                }
                NetCommand::DownloadViewerFile {
                    session_id,
                    remote_path,
                    local_target_path,
                } => {
                    let tx = shared
                        .active_viewer_sessions
                        .read()
                        .await
                        .get(&session_id)
                        .cloned();
                    if let Some(tx) = tx {
                        shared
                            .viewer_files
                            .request_download(remote_path, local_target_path, &tx);
                    }
                }
                NetCommand::CancelViewerTransfer {
                    session_id,
                    transfer_id,
                } => {
                    let tx = shared
                        .active_viewer_sessions
                        .read()
                        .await
                        .get(&session_id)
                        .cloned();
                    if let Some(tx) = tx {
                        shared.viewer_files.cancel_transfer(transfer_id, &tx);
                    }
                }
                NetCommand::DisconnectViewer { session_id } => {
                    let tx = shared
                        .active_viewer_sessions
                        .write()
                        .await
                        .remove(&session_id);
                    if let Some(tx) = tx {
                        let _ = tx
                            .send(SessionMessage::Disconnect {
                                reason: "viewer disconnected".into(),
                            })
                            .await;
                    }
                    if let Some(relay) = shared.relay_tx.read().await.clone() {
                        let _ = relay
                            .send(RelayMessage::CloseSession {
                                session_id,
                                reason: "viewer disconnected".into(),
                            })
                            .await;
                    }
                }
                NetCommand::SendHostMessage { session_id, msg } => {
                    let tx = shared
                        .active_host_sessions
                        .read()
                        .await
                        .get(&session_id)
                        .map(|c| c.outbound_tx.clone());
                    if let Some(tx) = tx {
                        let _ = tx.try_send(msg);
                    }
                }
                NetCommand::RespondConsent {
                    session_id,
                    decision,
                } => {
                    if let Some(tx) = shared.pending_consents.write().await.remove(&session_id) {
                        let _ = tx.send(decision);
                    }
                }
                NetCommand::DisconnectHostSession { session_id } => {
                    if let Some(mut ctrl) =
                        shared.active_host_sessions.write().await.remove(&session_id)
                    {
                        if let Some(cancel) = ctrl.cancel_tx.take() {
                            let _ = cancel.send("disconnected by host".into());
                        }
                    }
                }
                NetCommand::CheckPeers(peer_ids) => {
                    if !peer_ids.is_empty() {
                        if let Some(relay) = shared.relay_tx.read().await.clone() {
                            let _ = relay.send(RelayMessage::CheckPeers { peer_ids }).await;
                        }
                    }
                }
                NetCommand::SetViewerOnlyRelay(enabled) => {
                    let cur = *shared.viewer_only_relay.read().await;
                    if cur != enabled {
                        *shared.viewer_only_relay.write().await = enabled;
                        *shared.relay_identity.write().await = if enabled {
                            IdentityKeys::generate()
                        } else {
                            shared.identity.clone()
                        };
                        if enabled {
                            let mut map = shared.active_host_sessions.write().await;
                            for (_, mut ctrl) in map.drain() {
                                if let Some(cancel) = ctrl.cancel_tx.take() {
                                    let _ = cancel.send("switched to viewer-only mode".into());
                                }
                            }
                        }
                        let url = shared.config.read().await.relay_url.clone();
                        let _ = relay_reload_tx.send(url).await;
                        let _ = host_events_tx.send(HostEvent::ServiceHostMode(enabled));
                        repaint_cb();
                    }
                }
                NetCommand::DisconnectAllHostSessions => {
                    let mut map = shared.active_host_sessions.write().await;
                    for (_, mut ctrl) in map.drain() {
                        if let Some(cancel) = ctrl.cancel_tx.take() {
                            let _ = cancel.send("disconnected by host (disconnect everyone)".into());
                        }
                    }
                }
            }
        }
    });

    NetworkEngineHandle {
        cmd_tx,
        viewer_files,
    }
}

async fn current_candidates(shared: &SharedState) -> DirectCandidates {
    let tcp_port = *shared.tcp_port.read().await;
    let udp_port = *shared.udp_port.read().await;
    let mut cands = build_local_candidates(tcp_port, udp_port);
    if let Some(stun_addr) = *shared.stun_udp_addr.read().await {
        if !cands.udp_addrs.contains(&stun_addr) {
            cands.udp_addrs.push(stun_addr);
        }
    }
    cands
}

async fn run_relay_connection(
    shared: Arc<SharedState>,
    raw_url: String,
    host_tx: mpsc::UnboundedSender<HostEvent>,
    repaint: Arc<dyn Fn() + Send + Sync>,
    udp_socket: Option<Arc<UdpSocket>>,
    mut stop_rx: oneshot::Receiver<()>,
) {
    let emit_status = |st: RelayStatus| {
        let _ = host_tx.send(HostEvent::RelayStatusChanged(st));
        repaint();
    };
    emit_status(RelayStatus::Connecting);

    let ws_url = match normalize_relay_ws_url(&raw_url) {
        Ok(u) => u,
        Err(e) => {
            emit_status(RelayStatus::Error(format!("invalid relay URL: {e}")));
            return;
        }
    };

    let (ws, _) = match tokio::time::timeout(
        Duration::from_secs(8),
        tokio_tungstenite::connect_async(&ws_url),
    )
    .await
    {
        Ok(Ok(conn)) => conn,
        Ok(Err(e)) => {
            emit_status(RelayStatus::Error(format!("connect failed: {e}")));
            return;
        }
        Err(_) => {
            emit_status(RelayStatus::Error("connect timeout".into()));
            return;
        }
    };

    let (mut sink, mut stream) = ws.split();

    // Wait for challenge
    let Some(Ok(Message::Binary(ch_bin))) = stream.next().await else {
        emit_status(RelayStatus::Error("missing server challenge".into()));
        return;
    };
    let Ok(RelayMessage::ServerChallenge { nonce, udp_port }) = decode_versioned(&ch_bin) else {
        emit_status(RelayStatus::Error("bad challenge frame".into()));
        return;
    };

    // Probe optional UDP STUN reflector on relay host
    if let (Some(uport), Some(sock)) = (udp_port, udp_socket.as_ref()) {
        if let Ok(parsed) = url::Url::parse(&ws_url) {
            if let Some(host_str) = parsed.host_str() {
                if let Ok(mut addrs) = tokio::net::lookup_host((host_str, uport)).await {
                    if let Some(target) = addrs.next() {
                        let _ = sock.send_to(b"RDSKSTUN", target).await;
                    }
                }
            }
        }
    }

    let cands = current_candidates(&shared).await;
    let reg_id = shared.relay_identity.read().await.clone();
    let reg = RelayMessage::RegisterPeer {
        peer_id: reg_id.peer_id,
        id_salt: reg_id.id_salt,
        ed25519_pk: reg_id.ed25519_public,
        x25519_pk: reg_id.x25519_public,
        signature: reg_id.sign_registration(&nonce),
        local_candidates: cands,
    };
    if let Ok(bytes) = encode_versioned(&reg) {
        if sink.send(Message::Binary(bytes.into())).await.is_err() {
            emit_status(RelayStatus::Error("registration send failed".into()));
            return;
        }
    }

    let Some(Ok(Message::Binary(reg_resp))) = stream.next().await else {
        emit_status(RelayStatus::Error("registration response closed".into()));
        return;
    };
    match decode_versioned::<RelayMessage>(&reg_resp) {
        Ok(RelayMessage::Registered { observed_addr, .. }) => {
            emit_status(RelayStatus::Online { observed_addr });
        }
        Ok(RelayMessage::RegistrationError { reason }) => {
            emit_status(RelayStatus::Error(reason));
            return;
        }
        _ => {
            emit_status(RelayStatus::Error("unexpected registration reply".into()));
            return;
        }
    }

    let (out_tx, mut out_rx) = mpsc::channel::<RelayMessage>(1024);
    *shared.relay_tx.write().await = Some(out_tx.clone());

    let writer_task = tokio::spawn(async move {
        let mut ping_interval = tokio::time::interval(Duration::from_secs(20));
        loop {
            tokio::select! {
                Some(msg) = out_rx.recv() => {
                    if let Ok(bytes) = encode_versioned(&msg) {
                        if sink.send(Message::Binary(bytes.into())).await.is_err() {
                            break;
                        }
                    }
                }
                _ = ping_interval.tick() => {
                    let ts_ms = chrono::Utc::now().timestamp_millis() as u64;
                    if let Ok(bytes) = encode_versioned(&RelayMessage::Ping { ts_ms }) {
                        if sink.send(Message::Binary(bytes.into())).await.is_err() {
                            break;
                        }
                    }
                }
            }
        }
    });

    loop {
        tokio::select! {
            _ = &mut stop_rx => {
                break;
            }
            item = stream.next() => {
                match item {
                    Some(Ok(Message::Binary(bin))) => {
                        if let Ok(msg) = decode_versioned::<RelayMessage>(&bin) {
                            handle_relay_inbound(&shared, &out_tx, msg, &host_tx, &repaint).await;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(e)) => {
                        debug!("relay stream error: {e}");
                        break;
                    }
                    _ => {}
                }
            }
        }
    }

    *shared.relay_tx.write().await = None;
    writer_task.abort();
    emit_status(RelayStatus::Disconnected);
}

async fn handle_relay_inbound(
    shared: &Arc<SharedState>,
    relay_tx: &mpsc::Sender<RelayMessage>,
    msg: RelayMessage,
    host_tx: &mpsc::UnboundedSender<HostEvent>,
    repaint: &Arc<dyn Fn() + Send + Sync>,
) {
    match msg {
        RelayMessage::ConnectAck {
            request_id,
            session_id,
            direct_candidates,
            ..
        } => {
            if let Some(waiter) = shared.pending_connects.write().await.remove(&request_id) {
                let _ = waiter.send(Ok(ConnectAckInfo {
                    session_id,
                    direct_candidates,
                }));
            }
        }
        RelayMessage::ConnectError { request_id, reason } => {
            if let Some(waiter) = shared.pending_connects.write().await.remove(&request_id) {
                let _ = waiter.send(Err(anyhow!("{reason}")));
            }
        }
        RelayMessage::PeersStatus { online } => {
            let _ = host_tx.send(HostEvent::PeersStatus(online));
            repaint();
        }
        RelayMessage::IncomingConnection {
            session_id,
            from_id,
            direct_candidates,
            ..
        } => {
            let vo = *shared.viewer_only_relay.read().await;
            let allow = !vo && shared.config.read().await.allow_incoming;
            if !allow {
                let _ = relay_tx
                    .send(RelayMessage::CloseSession {
                        session_id,
                        reason: "incoming connections disabled".into(),
                    })
                    .await;
                return;
            }
            let s = Arc::clone(shared);
            let r_tx = relay_tx.clone();
            let h_tx = host_tx.clone();
            let r_cb = Arc::clone(repaint);
            tokio::spawn(async move {
                run_host_incoming_session(s, r_tx, session_id, from_id, direct_candidates, h_tx, r_cb)
                    .await;
            });
        }
        RelayMessage::RelayData { session_id, data } => {
            let tx = shared.relay_session_rx.read().await.get(&session_id).cloned();
            if let Some(tx) = tx {
                let _ = tx.send(data).await;
            }
        }
        RelayMessage::CloseSession { session_id, .. } => {
            shared.relay_session_rx.write().await.remove(&session_id);
            if let Some(mut ctrl) = shared.active_host_sessions.write().await.remove(&session_id) {
                if let Some(cancel) = ctrl.cancel_tx.take() {
                    let _ = cancel.send("remote closed session".into());
                }
            }
        }
        _ => {}
    }
}

async fn run_direct_tcp_accept_loop(shared: Arc<SharedState>, listener: TcpListener) {
    loop {
        let Ok((mut stream, addr)) = listener.accept().await else {
            break;
        };
        let _ = stream.set_nodelay(true);
        let s = Arc::clone(&shared);
        tokio::spawn(async move {
            let mut hdr = [0u8; 18]; // 4 magic + 2 version + 8 session_id + 4 peer_id
            if tokio::time::timeout(Duration::from_secs(3), stream.read_exact(&mut hdr))
                .await
                .is_err()
            {
                return;
            }
            if hdr[0..4] != DIRECT_MAGIC {
                return;
            }
            let ver = u16::from_be_bytes([hdr[4], hdr[5]]);
            if ver != PROTOCOL_VERSION {
                return;
            }
            let session_id = u64::from_be_bytes(hdr[6..14].try_into().unwrap());
            let _peer_id = u32::from_be_bytes(hdr[14..18].try_into().unwrap());
            let waiter = s.direct_tcp_pending.write().await.remove(&session_id);
            if let Some(tx) = waiter {
                debug!("accepted Direct LAN TCP for session {session_id} from {addr}");
                let link = spawn_tcp_raw_link(stream, TransportKind::DirectLanTcp);
                let _ = tx.send(link);
            }
        });
    }
}

fn spawn_tcp_raw_link(stream: TcpStream, kind: TransportKind) -> RawLink {
    let (mut reader, mut writer) = stream.into_split();
    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(512);
    let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>(512);

    tokio::spawn(async move {
        while let Some(pkt) = out_rx.recv().await {
            if write_framed(&mut writer, &pkt).await.is_err() {
                break;
            }
        }
    });
    tokio::spawn(async move {
        while let Ok(pkt) = read_framed(&mut reader).await {
            if in_tx.send(pkt).await.is_err() {
                break;
            }
        }
    });

    RawLink {
        kind,
        tx: out_tx,
        rx: in_rx,
    }
}

fn spawn_relay_raw_link(
    session_id: u64,
    relay_tx: mpsc::Sender<RelayMessage>,
    in_rx: mpsc::Receiver<Vec<u8>>,
) -> RawLink {
    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(512);
    tokio::spawn(async move {
        while let Some(data) = out_rx.recv().await {
            if relay_tx
                .send(RelayMessage::RelayData { session_id, data })
                .await
                .is_err()
            {
                break;
            }
        }
    });
    RawLink {
        kind: TransportKind::RelayWss,
        tx: out_tx,
        rx: in_rx,
    }
}

/// Lightweight reliable sequenced ARQ channel over UDP for hole-punched P2P links.
pub struct UdpPunchChannel {
    session_id: u64,
    peer_addr: RwLock<Option<SocketAddr>>,
    sock: Arc<UdpSocket>,
    punched_tx: StdMutex<Option<oneshot::Sender<SocketAddr>>>,
    inbound_tx: mpsc::Sender<Vec<u8>>,
    ack_notify: tokio::sync::Notify,
    remote_ack: std::sync::atomic::AtomicU32,
    next_expected_seq: StdMutex<u32>,
    ooo_buf: StdMutex<BTreeMap<u32, Vec<u8>>>,
}

impl UdpPunchChannel {
    fn new(
        session_id: u64,
        sock: Arc<UdpSocket>,
        punched_tx: oneshot::Sender<SocketAddr>,
        inbound_tx: mpsc::Sender<Vec<u8>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            session_id,
            peer_addr: RwLock::new(None),
            sock,
            punched_tx: StdMutex::new(Some(punched_tx)),
            inbound_tx,
            ack_notify: tokio::sync::Notify::new(),
            remote_ack: std::sync::atomic::AtomicU32::new(0),
            next_expected_seq: StdMutex::new(1),
            ooo_buf: StdMutex::new(BTreeMap::new()),
        })
    }
}

async fn run_udp_dispatch_loop(shared: Arc<SharedState>, sock: Arc<UdpSocket>) {
    let mut buf = vec![0u8; 65536];
    loop {
        let Ok((n, from)) = sock.recv_from(&mut buf).await else {
            break;
        };
        let pkt = &buf[..n];
        if pkt.starts_with(b"RDSKADDR ") {
            if let Ok(s) = std::str::from_utf8(&pkt[9..]) {
                if let Ok(addr) = s.trim().parse::<SocketAddr>() {
                    *shared.stun_udp_addr.write().await = Some(addr);
                    if let Some(relay_tx) = shared.relay_tx.read().await.clone() {
                        let cands = current_candidates(&shared).await;
                        let _ = relay_tx
                            .send(RelayMessage::UpdateCandidates { candidates: cands })
                            .await;
                    }
                }
            }
            continue;
        }
        if pkt.len() >= 16 && (&pkt[..8] == b"RDSKPNCH" || &pkt[..8] == b"RDSKACK_") {
            let sid = u64::from_be_bytes(pkt[8..16].try_into().unwrap());
            let chan = shared.udp_sessions.read().await.get(&sid).cloned();
            if let Some(chan) = chan {
                *chan.peer_addr.write().await = Some(from);
                if pkt.starts_with(b"RDSKPNCH") {
                    let mut ack = Vec::with_capacity(16);
                    ack.extend_from_slice(b"RDSKACK_");
                    ack.extend_from_slice(&sid.to_be_bytes());
                    let _ = sock.send_to(&ack, from).await;
                }
                if let Some(tx) = chan.punched_tx.lock().unwrap().take() {
                    let _ = tx.send(from);
                }
            }
            continue;
        }
        // Reliable UDP data/ack: [b"RDUP"][sid:8][kind:1 (1=DATA,2=ACK)][seq:4][payload...]
        if pkt.len() >= 17 && &pkt[..4] == b"RDUP" {
            let sid = u64::from_be_bytes(pkt[4..12].try_into().unwrap());
            let kind = pkt[12];
            let seq = u32::from_be_bytes(pkt[13..17].try_into().unwrap());
            let chan = shared.udp_sessions.read().await.get(&sid).cloned();
            if let Some(chan) = chan {
                if kind == 2 {
                    chan.remote_ack
                        .store(seq, std::sync::atomic::Ordering::Release);
                    chan.ack_notify.notify_waiters();
                } else if kind == 1 {
                    let payload = pkt[17..].to_vec();
                    let ready = {
                        let mut expected = chan.next_expected_seq.lock().unwrap();
                        let mut ooo = chan.ooo_buf.lock().unwrap();
                        if seq >= *expected {
                            ooo.entry(seq).or_insert(payload);
                        }
                        let mut out = Vec::new();
                        while let Some(item) = ooo.remove(&*expected) {
                            out.push(item);
                            *expected += 1;
                        }
                        (*expected - 1, out)
                    };
                    let mut ack = Vec::with_capacity(17);
                    ack.extend_from_slice(b"RDUP");
                    ack.extend_from_slice(&sid.to_be_bytes());
                    ack.push(2);
                    ack.extend_from_slice(&ready.0.to_be_bytes());
                    let _ = sock.send_to(&ack, from).await;
                    for item in ready.1 {
                        let _ = chan.inbound_tx.send(item).await;
                    }
                }
            }
        }
    }
}

fn spawn_udp_raw_link(chan: Arc<UdpPunchChannel>, in_rx: mpsc::Receiver<Vec<u8>>) -> RawLink {
    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(512);
    let chan_send = Arc::clone(&chan);
    tokio::spawn(async move {
        let mut seq: u32 = 1;
        while let Some(msg) = out_rx.recv().await {
            // Fragment large Noise packets only if needed? Noise packets are <= 65KB; keep <= 1200B for UDP MTU?
            // Actually send length-prefixed stream chunks or per-frame <= 1200B?
            // Wait: if Noise packet > 1200 bytes (up to 60KB), UDP IP fragmentation works on LAN, or we frame sub-1200B chunks!
            // Keep reliable UDP simple: chunk into [total_parts, part_idx] or send directly if <= 1400? Let's chunk at 1150B so no IP fragmentation!
            let parts: Vec<&[u8]> = if msg.is_empty() {
                vec![&[][..]]
            } else {
                msg.chunks(1150).collect()
            };
            // Wrap each sub-packet with [1B flags: 0x01 first, 0x02 last] and reliable seq
            let total = parts.len();
            for (idx, part) in parts.into_iter().enumerate() {
                let Some(target) = *chan_send.peer_addr.read().await else {
                    return;
                };
                let mut flags = 0u8;
                if idx == 0 {
                    flags |= 0x01;
                }
                if idx + 1 == total {
                    flags |= 0x02;
                }
                let mut wire = Vec::with_capacity(18 + part.len());
                wire.extend_from_slice(b"RDUP");
                wire.extend_from_slice(&chan_send.session_id.to_be_bytes());
                wire.push(1);
                wire.extend_from_slice(&seq.to_be_bytes());
                wire.push(flags);
                wire.extend_from_slice(part);

                for attempt in 0..25 {
                    let _ = chan_send.sock.send_to(&wire, target).await;
                    let acked = chan_send
                        .remote_ack
                        .load(std::sync::atomic::Ordering::Acquire);
                    if acked >= seq {
                        break;
                    }
                    let wait = tokio::time::timeout(
                        Duration::from_millis(25 + attempt * 10),
                        chan_send.ack_notify.notified(),
                    )
                    .await;
                    let acked2 = chan_send
                        .remote_ack
                        .load(std::sync::atomic::Ordering::Acquire);
                    if acked2 >= seq {
                        break;
                    }
                    if wait.is_ok() && attempt > 20 {
                        return;
                    }
                }
                if chan_send
                    .remote_ack
                    .load(std::sync::atomic::Ordering::Acquire)
                    < seq
                {
                    return;
                }
                seq += 1;
            }
        }
    });

    // Reassemble 1150B UDP fragments back into original Noise packets
    let (reasm_tx, reasm_rx) = mpsc::channel::<Vec<u8>>(512);
    tokio::spawn(async move {
        let mut rx = in_rx;
        let mut buf = Vec::new();
        let mut active = false;
        while let Some(chunk) = rx.recv().await {
            if chunk.is_empty() {
                continue;
            }
            let flags = chunk[0];
            let body = &chunk[1..];
            if (flags & 0x01) != 0 {
                buf.clear();
                active = true;
            }
            if active {
                buf.extend_from_slice(body);
                if (flags & 0x02) != 0 {
                    active = false;
                    if reasm_tx.send(std::mem::take(&mut buf)).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    RawLink {
        kind: TransportKind::DirectUdpPunch,
        tx: out_tx,
        rx: reasm_rx,
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_viewer_connect(
    shared: Arc<SharedState>,
    udp_socket: Option<Arc<UdpSocket>>,
    request_id: u64,
    target_id: PeerId,
    mode: AuthMode,
    password: Option<String>,
    requested_permissions: SessionPermissions,
    viewer_tx: mpsc::UnboundedSender<ViewerEvent>,
    repaint: Arc<dyn Fn() + Send + Sync>,
) {
    let emit = |ev: ViewerEvent| {
        let _ = viewer_tx.send(ev);
        repaint();
    };
    emit(ViewerEvent::Connecting {
        target_id,
        stage: "Contacting rendezvous relay...".into(),
    });

    let Some(relay_tx) = shared.relay_tx.read().await.clone() else {
        emit(ViewerEvent::Disconnected {
            session_id: None,
            reason: "Not connected to rendezvous relay".into(),
        });
        return;
    };

    let (ack_tx, ack_rx) = oneshot::channel();
    shared
        .pending_connects
        .write()
        .await
        .insert(request_id, ack_tx);

    let local_cands = current_candidates(&shared).await;
    if relay_tx
        .send(RelayMessage::ConnectRequest {
            request_id,
            target_id,
            direct_candidates: local_cands,
        })
        .await
        .is_err()
    {
        shared.pending_connects.write().await.remove(&request_id);
        emit(ViewerEvent::Disconnected {
            session_id: None,
            reason: "Relay channel closed".into(),
        });
        return;
    }

    let ack = match tokio::time::timeout(Duration::from_secs(10), ack_rx).await {
        Ok(Ok(Ok(a))) => a,
        Ok(Ok(Err(e))) => {
            emit(ViewerEvent::Disconnected {
                session_id: None,
                reason: e.to_string(),
            });
            return;
        }
        _ => {
            shared.pending_connects.write().await.remove(&request_id);
            emit(ViewerEvent::Disconnected {
                session_id: None,
                reason: "Timed out waiting for peer lookup".into(),
            });
            return;
        }
    };

    let session_id = ack.session_id;
    let (relay_in_tx, relay_in_rx) = mpsc::channel::<Vec<u8>>(512);
    shared
        .relay_session_rx
        .write()
        .await
        .insert(session_id, relay_in_tx);

    emit(ViewerEvent::Connecting {
        target_id,
        stage: "Trying direct LAN / UDP hole-punch...".into(),
    });

    // Try Direct LAN TCP first, then UDP hole-punching, else fallback to Relay
    let mut chosen_link: Option<RawLink> = None;

    // 1. Try Direct LAN TCP candidates in parallel
    if !ack.direct_candidates.tcp_addrs.is_empty() {
        let my_id = shared.relay_identity.read().await.peer_id.0;
        let mut futs = Vec::new();
        for addr in ack.direct_candidates.tcp_addrs.iter().copied() {
            futs.push(tokio::spawn(async move {
                let mut stream =
                    tokio::time::timeout(Duration::from_millis(650), TcpStream::connect(addr))
                        .await
                        .ok()?
                        .ok()?;
                let _ = stream.set_nodelay(true);
                let mut hdr = [0u8; 18];
                hdr[0..4].copy_from_slice(&DIRECT_MAGIC);
                hdr[4..6].copy_from_slice(&PROTOCOL_VERSION.to_be_bytes());
                hdr[6..14].copy_from_slice(&session_id.to_be_bytes());
                hdr[14..18].copy_from_slice(&my_id.to_be_bytes());
                stream.write_all(&hdr).await.ok()?;
                Some(spawn_tcp_raw_link(stream, TransportKind::DirectLanTcp))
            }));
        }
        for fut in futs {
            if let Ok(Some(link)) = fut.await {
                chosen_link = Some(link);
                break;
            }
        }
    }

    // 2. Try UDP hole-punching if Direct TCP did not succeed
    if chosen_link.is_none() {
        if let (Some(sock), false) = (
            udp_socket.as_ref(),
            ack.direct_candidates.udp_addrs.is_empty(),
        ) {
            let (punched_tx, punched_rx) = oneshot::channel();
            let (udp_in_tx, udp_in_rx) = mpsc::channel(512);
            let chan = UdpPunchChannel::new(session_id, Arc::clone(sock), punched_tx, udp_in_tx);
            shared
                .udp_sessions
                .write()
                .await
                .insert(session_id, Arc::clone(&chan));

            let mut punch_pkt = Vec::with_capacity(16);
            punch_pkt.extend_from_slice(b"RDSKPNCH");
            punch_pkt.extend_from_slice(&session_id.to_be_bytes());
            for _ in 0..8 {
                for addr in &ack.direct_candidates.udp_addrs {
                    let _ = sock.send_to(&punch_pkt, addr).await;
                }
                tokio::time::sleep(Duration::from_millis(60)).await;
            }
            if tokio::time::timeout(Duration::from_millis(250), punched_rx)
                .await
                .is_ok()
            {
                chosen_link = Some(spawn_udp_raw_link(chan, udp_in_rx));
            } else {
                shared.udp_sessions.write().await.remove(&session_id);
            }
        }
    }

    // 3. Fallback to Relay WebSocket
    let mut link = match chosen_link {
        Some(direct) => direct,
        None => spawn_relay_raw_link(session_id, relay_tx.clone(), relay_in_rx),
    };
    let transport = link.kind;

    emit(ViewerEvent::Connecting {
        target_id,
        stage: format!("E2E Noise handshake over {transport}..."),
    });

    // Execute Noise_XX initiator handshake
    let initiator_id = shared.relay_identity.read().await.clone();
    let mut hs = match NoiseHandshake::new(
        NoiseRole::Initiator,
        initiator_id,
        Some(target_id),
    ) {
        Ok(h) => h,
        Err(e) => {
            emit(ViewerEvent::Disconnected {
                session_id: Some(session_id),
                reason: format!("Noise init failed: {e}"),
            });
            return;
        }
    };

    let Ok(msg1) = hs.initiator_write_msg1() else {
        return;
    };
    if link.tx.send(msg1).await.is_err() {
        emit(ViewerEvent::Disconnected {
            session_id: Some(session_id),
            reason: "Failed sending Noise msg1".into(),
        });
        return;
    }

    let Some(msg2) = tokio::time::timeout(Duration::from_secs(10), link.rx.recv())
        .await
        .ok()
        .flatten()
    else {
        emit(ViewerEvent::Disconnected {
            session_id: Some(session_id),
            reason: "Handshake timeout awaiting host".into(),
        });
        return;
    };

    let msg3 = match hs.initiator_process_msg2_and_write_msg3(&msg2) {
        Ok(m) => m,
        Err(e) => {
            emit(ViewerEvent::Disconnected {
                session_id: Some(session_id),
                reason: format!("Peer verification failed: {e}"),
            });
            return;
        }
    };
    if link.tx.send(msg3).await.is_err() {
        return;
    }

    let Ok((channel, peer_info)) = hs.into_channel() else {
        return;
    };
    let (enc, mut dec) = channel.split();

    // Send encrypted AuthRequest
    let client_name = shared.config.read().await.device_name.clone();
    let (clean_pw, parsed_totp) = match password {
        Some(raw) => {
            if let Some((p, t)) = raw.split_once('|') {
                (Some(p.to_string()), Some(t.trim().to_string()))
            } else {
                (Some(raw), None)
            }
        }
        None => (None, None),
    };
    let auth_req = SessionMessage::AuthRequest {
        mode,
        password: clean_pw,
        client_name,
        requested_permissions,
        totp_code: parsed_totp,
    };
    if send_encrypted(&enc, &link.tx, &auth_req).await.is_err() {
        emit(ViewerEvent::Disconnected {
            session_id: Some(session_id),
            reason: "Failed sending auth request".into(),
        });
        return;
    }

    // Spawn outbound forwarder once accepted (actually spawn immediately for pings/messages)
    let (out_msg_tx, mut out_msg_rx) = mpsc::channel::<SessionMessage>(256);
    shared
        .active_viewer_sessions
        .write()
        .await
        .insert(session_id, out_msg_tx.clone());

    let link_tx = link.tx.clone();
    let enc_clone = enc.clone();
    let out_task = tokio::spawn(async move {
        while let Some(m) = out_msg_rx.recv().await {
            if send_encrypted(&enc_clone, &link_tx, &m).await.is_err() {
                break;
            }
        }
    });

    // Receive loop
    let mut connected_emitted = false;
    let mut viewer_perms = SessionPermissions::default();
    let mut disconnect_reason = "Session closed".to_string();
    while let Some(pkt) = link.rx.recv().await {
        match dec.decrypt_packet(&pkt) {
            Ok(Some(plain)) => match decode_versioned::<SessionMessage>(&plain) {
                Ok(SessionMessage::AuthStatusUpdate {
                    status,
                    permissions,
                    monitors,
                    host_name,
                    host_os,
                }) => match status {
                    AuthStatus::WaitingHostConsent => {
                        emit(ViewerEvent::WaitingHostConsent {
                            session_id,
                            peer: peer_info.clone(),
                            transport,
                        });
                    }
                    AuthStatus::Accepted => {
                        connected_emitted = true;
                        viewer_perms = permissions;
                        emit(ViewerEvent::Connected {
                            session_id,
                            peer: peer_info.clone(),
                            transport,
                            permissions,
                            monitors,
                            host_name,
                            host_os,
                        });
                    }
                    AuthStatus::Denied(reason) => {
                        disconnect_reason = format!("Denied by host: {reason}");
                        break;
                    }
                    AuthStatus::InvalidCredentials { retry_after_secs } => {
                        disconnect_reason =
                            format!("Invalid password (retry after {retry_after_secs}s)");
                        break;
                    }
                    AuthStatus::RateLimited { retry_after_secs } => {
                        disconnect_reason =
                            format!("Rate limited by host; try again in {retry_after_secs}s");
                        break;
                    }
                    AuthStatus::TotpRequired => {
                        disconnect_reason =
                            "Host requires 2FA code (enter as password|123456)".into();
                        break;
                    }
                },
                Ok(SessionMessage::Disconnect { reason }) => {
                    disconnect_reason = reason;
                    break;
                }
                Ok(SessionMessage::File(fm)) => {
                    if connected_emitted {
                        if matches!(fm, rdesk_core::protocol::FileMessage::ListDirResponse { .. }) {
                            emit(ViewerEvent::Message {
                                session_id,
                                msg: SessionMessage::File(fm),
                            });
                        } else {
                            shared.viewer_files.handle_message(
                                fm,
                                viewer_perms.allow_file_transfer,
                                out_msg_tx.clone(),
                            );
                            repaint();
                        }
                    }
                }
                Ok(other) => {
                    if connected_emitted {
                        emit(ViewerEvent::Message {
                            session_id,
                            msg: other,
                        });
                    }
                }
                Err(e) => {
                    disconnect_reason = format!("Protocol decode error: {e}");
                    break;
                }
            },
            Ok(None) => {}
            Err(e) => {
                disconnect_reason = format!("E2E decryption error: {e}");
                break;
            }
        }
    }

    out_task.abort();
    shared.active_viewer_sessions.write().await.remove(&session_id);
    shared.relay_session_rx.write().await.remove(&session_id);
    shared.udp_sessions.write().await.remove(&session_id);
    emit(ViewerEvent::Disconnected {
        session_id: Some(session_id),
        reason: disconnect_reason,
    });
}

async fn run_host_incoming_session(
    shared: Arc<SharedState>,
    relay_tx: mpsc::Sender<RelayMessage>,
    session_id: u64,
    from_id: PeerId,
    direct_candidates: DirectCandidates,
    host_tx: mpsc::UnboundedSender<HostEvent>,
    repaint: Arc<dyn Fn() + Send + Sync>,
) {
    let (relay_in_tx, mut relay_in_rx) = mpsc::channel::<Vec<u8>>(512);
    shared
        .relay_session_rx
        .write()
        .await
        .insert(session_id, relay_in_tx);

    let (tcp_tx, mut tcp_rx) = oneshot::channel::<RawLink>();
    shared
        .direct_tcp_pending
        .write()
        .await
        .insert(session_id, tcp_tx);

    // Prepare UDP punch listener & send probes back to viewer
    let mut udp_punched_rx_opt: Option<oneshot::Receiver<SocketAddr>> = None;
    let mut udp_in_rx_opt: Option<mpsc::Receiver<Vec<u8>>> = None;
    let mut udp_chan_opt: Option<Arc<UdpPunchChannel>> = None;
    if let (Some(sock), false) = (
        shared.udp_socket.read().await.clone(),
        direct_candidates.udp_addrs.is_empty(),
    ) {
        let (punched_tx, punched_rx) = oneshot::channel();
        let (udp_in_tx, udp_in_rx) = mpsc::channel(512);
        let chan = UdpPunchChannel::new(session_id, Arc::clone(&sock), punched_tx, udp_in_tx);
        shared
            .udp_sessions
            .write()
            .await
            .insert(session_id, Arc::clone(&chan));
        let mut punch_pkt = Vec::with_capacity(16);
        punch_pkt.extend_from_slice(b"RDSKPNCH");
        punch_pkt.extend_from_slice(&session_id.to_be_bytes());
        for addr in &direct_candidates.udp_addrs {
            let _ = sock.send_to(&punch_pkt, addr).await;
        }
        udp_punched_rx_opt = Some(punched_rx);
        udp_in_rx_opt = Some(udp_in_rx);
        udp_chan_opt = Some(chan);
    }

    // Race: wait for first Noise msg1 on Direct TCP, Direct UDP, OR RelayData
    let udp_punch_wait = async {
        if let Some(rx) = udp_punched_rx_opt {
            if rx.await.is_ok() {
                if let (Some(chan), Some(in_rx)) = (udp_chan_opt.take(), udp_in_rx_opt.take()) {
                    return Some(spawn_udp_raw_link(chan, in_rx));
                }
            }
        }
        std::future::pending::<Option<RawLink>>().await
    };

    let (mut link, first_msg1) = tokio::select! {
        Ok(mut tcp_link) = &mut tcp_rx => {
            shared.relay_session_rx.write().await.remove(&session_id);
            shared.udp_sessions.write().await.remove(&session_id);
            let Some(m1) = tokio::time::timeout(Duration::from_secs(10), tcp_link.rx.recv()).await.ok().flatten() else {
                return;
            };
            (tcp_link, m1)
        }
        Some(mut udp_link) = udp_punch_wait => {
            shared.direct_tcp_pending.write().await.remove(&session_id);
            shared.relay_session_rx.write().await.remove(&session_id);
            let Some(m1) = tokio::time::timeout(Duration::from_secs(10), udp_link.rx.recv()).await.ok().flatten() else {
                shared.udp_sessions.write().await.remove(&session_id);
                return;
            };
            (udp_link, m1)
        }
        Some(m1) = relay_in_rx.recv() => {
            shared.direct_tcp_pending.write().await.remove(&session_id);
            shared.udp_sessions.write().await.remove(&session_id);
            (spawn_relay_raw_link(session_id, relay_tx.clone(), relay_in_rx), m1)
        }
        _ = tokio::time::sleep(Duration::from_secs(12)) => {
            shared.direct_tcp_pending.write().await.remove(&session_id);
            shared.relay_session_rx.write().await.remove(&session_id);
            shared.udp_sessions.write().await.remove(&session_id);
            return;
        }
    };
    let transport = link.kind;

    let mut hs = match NoiseHandshake::new(
        NoiseRole::Responder,
        shared.identity.clone(),
        Some(from_id),
    ) {
        Ok(h) => h,
        Err(_) => return,
    };

    let Ok(msg2) = hs.responder_process_msg1_and_write_msg2(&first_msg1) else {
        return;
    };
    if link.tx.send(msg2).await.is_err() {
        return;
    }

    let Some(msg3) = tokio::time::timeout(Duration::from_secs(10), link.rx.recv())
        .await
        .ok()
        .flatten()
    else {
        return;
    };
    if hs.responder_process_msg3(&msg3).is_err() {
        return;
    }

    let Ok((channel, peer_info)) = hs.into_channel() else {
        return;
    };
    let (enc, mut dec) = channel.split();

    // Receive AuthRequest inside encrypted tunnel
    let auth_msg = loop {
        let Some(pkt) = tokio::time::timeout(Duration::from_secs(10), link.rx.recv())
            .await
            .ok()
            .flatten()
        else {
            return;
        };
        match dec.decrypt_packet(&pkt) {
            Ok(Some(plain)) => {
                if let Ok(m) = decode_versioned::<SessionMessage>(&plain) {
                    break m;
                } else {
                    return;
                }
            }
            Ok(None) => continue,
            Err(_) => return,
        }
    };

    let SessionMessage::AuthRequest {
        mode,
        password,
        client_name,
        requested_permissions,
        totp_code,
    } = auth_msg
    else {
        return;
    };

    let rl_key = peer_info.peer_id.compact();
    let rl_check = shared.rate_limiter.lock().unwrap().check_allowed(&rl_key);
    if let Err(wait_secs) = rl_check {
        let _ = send_encrypted(
            &enc,
            &link.tx,
            &SessionMessage::AuthStatusUpdate {
                status: AuthStatus::RateLimited {
                    retry_after_secs: wait_secs,
                },
                permissions: requested_permissions,
                monitors: Vec::new(),
                host_name: String::new(),
                host_os: "windows".into(),
            },
        )
        .await;
        return;
    }

    let cfg = shared.config.read().await.clone();
    let current_otp = shared.current_otp.read().await.clone();
    let host_name = cfg.device_name.clone();
    let host_os = std::env::consts::OS.to_string();

    if matches!(mode, AuthMode::ShareJoin) {
        // ── Shared-session member: admitted by the owner, never by the host's own policy ──
        let code = normalize_share_code(password.as_deref().unwrap_or(""));
        let owner_sid = shared
            .share_groups
            .lock()
            .unwrap()
            .iter()
            .find(|(_, g)| g.code == code)
            .map(|(sid, _)| *sid);
        let Some(owner_sid) = owner_sid else {
            let wait = shared
                .rate_limiter
                .lock()
                .unwrap()
                .record_failure(&rl_key)
                .unwrap_or(2);
            let _ = send_encrypted(
                &enc,
                &link.tx,
                &SessionMessage::AuthStatusUpdate {
                    status: AuthStatus::InvalidCredentials { retry_after_secs: wait },
                    permissions: requested_permissions,
                    monitors: Vec::new(),
                    host_name,
                    host_os,
                },
            )
            .await;
            return;
        };
        let _ = send_encrypted(
            &enc,
            &link.tx,
            &SessionMessage::AuthStatusUpdate {
                status: AuthStatus::WaitingHostConsent,
                permissions: requested_permissions,
                monitors: Vec::new(),
                host_name: host_name.clone(),
                host_os: host_os.clone(),
            },
        )
        .await;

        let (out_msg_tx, mut out_msg_rx) = mpsc::channel::<SessionMessage>(256);
        let (admit_tx, admit_rx) = oneshot::channel::<bool>();
        let owner_name = {
            let mut groups = shared.share_groups.lock().unwrap();
            let Some(g) = groups.get_mut(&owner_sid) else { return };
            g.members.insert(
                session_id,
                ShareMemberEntry {
                    name: client_name.clone(),
                    peer_id: peer_info.peer_id.compact(),
                    role: ShareRole::Viewer,
                    admitted: false,
                    wants_control: false,
                    tx: out_msg_tx.clone(),
                    admit_tx: Some(admit_tx),
                },
            );
            let _ = g.owner_tx.try_send(SessionMessage::ShareJoinRequest {
                member_id: session_id,
                name: client_name.clone(),
                peer_id: peer_info.peer_id.compact(),
            });
            g.broadcast();
            g.owner_name.clone()
        };

        let admitted = tokio::time::timeout(Duration::from_secs(120), admit_rx)
            .await
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or(false);
        let attach = {
            let mut groups = shared.share_groups.lock().unwrap();
            match groups.get_mut(&owner_sid) {
                Some(g) if admitted => {
                    if let Some(m) = g.members.get_mut(&session_id) {
                        m.admitted = true;
                    }
                    if let Ok(mut f) = g.fanout.lock() {
                        f.push((session_id, out_msg_tx.clone()));
                    }
                    g.worker.send(crate::host_session::HostWorkerCmd::RequestKeyframe);
                    g.broadcast();
                    Some(g.worker.clone())
                }
                Some(g) => {
                    g.remove_member(session_id);
                    g.broadcast();
                    None
                }
                None => None,
            }
        };
        let Some(owner_worker) = attach else {
            let _ = send_encrypted(
                &enc,
                &link.tx,
                &SessionMessage::AuthStatusUpdate {
                    status: AuthStatus::Denied("the session owner did not let you in".into()),
                    permissions: requested_permissions,
                    monitors: Vec::new(),
                    host_name,
                    host_os,
                },
            )
            .await;
            return;
        };
        shared.rate_limiter.lock().unwrap().record_success(&rl_key);
        crate::audit::notify_audit(
            cfg.webhook_url.as_deref(),
            "ShareJoined",
            &format!("{} ({}) joined {}'s shared session", client_name, peer_info.peer_id, owner_name),
        );

        // Members watch and, when handed control, use keyboard/mouse. Nothing else.
        let member_perms = SessionPermissions {
            allow_input: true,
            allow_clipboard: false,
            allow_file_transfer: false,
            allow_audio: false,
        };
        if send_encrypted(
            &enc,
            &link.tx,
            &SessionMessage::AuthStatusUpdate {
                status: AuthStatus::Accepted,
                permissions: member_perms,
                monitors: crate::host_session::host_monitors(),
                host_name,
                host_os,
            },
        )
        .await
        .is_err()
        {
            end_share_member(&shared, owner_sid, session_id);
            return;
        }
        if let Some(g) = shared.share_groups.lock().unwrap().get(&owner_sid) {
            let _ = out_msg_tx.try_send(SessionMessage::ShareState(g.state_for(session_id)));
        }

        let (cancel_tx, mut cancel_rx) = oneshot::channel::<String>();
        shared.active_host_sessions.write().await.insert(
            session_id,
            ActiveSessionControl {
                outbound_tx: out_msg_tx.clone(),
                cancel_tx: Some(cancel_tx),
            },
        );
        let _ = host_tx.send(HostEvent::SessionStarted(ActiveHostSessionInfo {
            session_id,
            peer_id: peer_info.peer_id,
            client_name: format!("{client_name} (shared by {owner_name})"),
            fingerprint: peer_info.fingerprint,
            session_sas: peer_info.session_sas,
            transport,
            permissions: member_perms,
        }));
        repaint();

        let enc_out = enc.clone();
        let link_tx_out = link.tx.clone();
        let out_task = tokio::spawn(async move {
            while let Some(msg) = out_msg_rx.recv().await {
                if send_encrypted(&enc_out, &link_tx_out, &msg).await.is_err() {
                    break;
                }
            }
        });

        let holds_control = |shared: &SharedState| {
            shared
                .share_groups
                .lock()
                .unwrap()
                .get(&owner_sid)
                .map(|g| g.controller == Some(session_id))
                .unwrap_or(false)
        };
        let mut last_kf_req = std::time::Instant::now() - Duration::from_secs(5);
        let mut end_reason = "left the shared session".to_string();
        loop {
            tokio::select! {
                res = &mut cancel_rx => {
                    if let Ok(r) = res {
                        end_reason = r;
                    }
                    let _ = out_msg_tx.send(SessionMessage::Disconnect { reason: end_reason.clone() }).await;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    break;
                }
                maybe_pkt = link.rx.recv() => {
                    let Some(pkt) = maybe_pkt else { break };
                    let msg = match dec.decrypt_packet(&pkt) {
                        Ok(Some(plain)) => match decode_versioned::<SessionMessage>(&plain) {
                            Ok(m) => m,
                            Err(e) => {
                                end_reason = format!("protocol error: {e}");
                                break;
                            }
                        },
                        Ok(None) => continue,
                        Err(e) => {
                            end_reason = format!("decrypt error: {e}");
                            break;
                        }
                    };
                    match msg {
                        SessionMessage::Ping { ts_ms } => {
                            let _ = out_msg_tx.try_send(SessionMessage::Pong { ts_ms });
                        }
                        SessionMessage::RequestKeyframe => {
                            if last_kf_req.elapsed() >= Duration::from_millis(800) {
                                last_kf_req = std::time::Instant::now();
                                owner_worker.send(crate::host_session::HostWorkerCmd::RequestKeyframe);
                            }
                        }
                        SessionMessage::Input(ev) => {
                            if holds_control(&shared) {
                                owner_worker.send(crate::host_session::HostWorkerCmd::InjectInput(ev));
                            }
                        }
                        SessionMessage::SelectMonitor { monitor_index } => {
                            if holds_control(&shared) {
                                owner_worker.send(crate::host_session::HostWorkerCmd::SelectMonitor(monitor_index));
                            }
                        }
                        SessionMessage::ShareRequestControl => {
                            if let Some(g) = shared.share_groups.lock().unwrap().get_mut(&owner_sid) {
                                let is_controller = g.members.get(&session_id).map(|m| m.role) == Some(ShareRole::Controller);
                                if is_controller && g.controller.is_none() && g.owner_can_input {
                                    g.set_controller(Some(session_id));
                                } else if let Some(m) = g.members.get_mut(&session_id) {
                                    m.wants_control = true;
                                }
                                g.broadcast();
                            }
                        }
                        SessionMessage::ShareReleaseControl => {
                            if let Some(g) = shared.share_groups.lock().unwrap().get_mut(&owner_sid) {
                                if g.controller == Some(session_id) {
                                    g.set_controller(None);
                                }
                                if let Some(m) = g.members.get_mut(&session_id) {
                                    m.wants_control = false;
                                }
                                g.broadcast();
                            }
                        }
                        // A member's Disconnect only means "I leave"; the session belongs to the owner.
                        SessionMessage::Disconnect { .. } => break,
                        // Clipboard, files, commands, OCR, lock/reboot, etc. are owner-only.
                        _ => {}
                    }
                }
            }
        }

        end_share_member(&shared, owner_sid, session_id);
        out_task.abort();
        shared.active_host_sessions.write().await.remove(&session_id);
        shared.relay_session_rx.write().await.remove(&session_id);
        shared.udp_sessions.write().await.remove(&session_id);
        let _ = relay_tx
            .send(RelayMessage::CloseSession { session_id, reason: end_reason.clone() })
            .await;
        let _ = host_tx.send(HostEvent::SessionEnded { session_id, reason: end_reason });
        repaint();
        return;
    }

    let granted_permissions = match mode {
        AuthMode::Unattended => {
            if !cfg.unattended_enabled {
                let _ = send_encrypted(
                    &enc,
                    &link.tx,
                    &SessionMessage::AuthStatusUpdate {
                        status: AuthStatus::Denied("unattended access disabled on host".into()),
                        permissions: requested_permissions,
                        monitors: Vec::new(),
                        host_name,
                        host_os,
                    },
                )
                .await;
                return;
            }
            let valid = cfg
                .unattended_password_hash
                .as_deref()
                .zip(password.as_deref())
                .map(|(h, p)| verify_password(p, h))
                .unwrap_or(false);
            if !valid {
                crate::audit::notify_audit(
                    cfg.webhook_url.as_deref(),
                    "AuthFailed",
                    &format!("Invalid unattended password from {} ({})", client_name, peer_info.peer_id),
                );
                let wait = shared
                    .rate_limiter
                    .lock()
                    .unwrap()
                    .record_failure(&rl_key)
                    .unwrap_or(2);
                let _ = send_encrypted(
                    &enc,
                    &link.tx,
                    &SessionMessage::AuthStatusUpdate {
                        status: AuthStatus::InvalidCredentials {
                            retry_after_secs: wait,
                        },
                        permissions: requested_permissions,
                        monitors: Vec::new(),
                        host_name,
                        host_os,
                    },
                )
                .await;
                return;
            }
            if cfg.totp_enabled {
                let supplied_code = match totp_code {
                    Some(c) if !c.trim().is_empty() => Some(c),
                    _ => {
                        // Interactive 2FA challenge after password succeeds
                        let _ = send_encrypted(
                            &enc,
                            &link.tx,
                            &SessionMessage::AuthStatusUpdate {
                                status: AuthStatus::TotpRequired,
                                permissions: requested_permissions,
                                monitors: Vec::new(),
                                host_name: host_name.clone(),
                                host_os: host_os.clone(),
                            },
                        )
                        .await;

                        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
                        let mut received_code: Option<String> = None;
                        loop {
                            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
                            if rem.is_zero() {
                                break;
                            }
                            match tokio::time::timeout(rem, link.rx.recv()).await {
                                Ok(Some(pkt)) => {
                                    if let Ok(Some(plain)) = dec.decrypt_packet(&pkt) {
                                        match decode_versioned::<SessionMessage>(&plain) {
                                            Ok(SessionMessage::TotpResponse { code }) => {
                                                received_code = Some(code);
                                                break;
                                            }
                                            Ok(SessionMessage::Disconnect { .. }) => return,
                                            _ => {}
                                        }
                                    }
                                }
                                _ => break,
                            }
                        }
                        received_code
                    }
                };
                let totp_ok = cfg
                    .totp_secret
                    .as_deref()
                    .zip(supplied_code.as_deref())
                    .map(|(sec, code)| rdesk_core::crypto::verify_totp(sec, code))
                    .unwrap_or(false);
                if !totp_ok {
                    crate::audit::notify_audit(
                        cfg.webhook_url.as_deref(),
                        "TotpFailed",
                        &format!("Invalid/missing 2FA TOTP code from {} ({})", client_name, peer_info.peer_id),
                    );
                    let wait = shared
                        .rate_limiter
                        .lock()
                        .unwrap()
                        .record_failure(&rl_key)
                        .unwrap_or(2);
                    let _ = send_encrypted(
                        &enc,
                        &link.tx,
                        &SessionMessage::AuthStatusUpdate {
                            status: AuthStatus::Denied(
                                "2FA authenticator code required or invalid".into(),
                            ),
                            permissions: requested_permissions,
                            monitors: Vec::new(),
                            host_name,
                            host_os,
                        },
                    )
                    .await;
                    let _ = wait;
                    return;
                }
            }
            shared.rate_limiter.lock().unwrap().record_success(&rl_key);
            if cfg.unattended_trusted_only && !cfg.trusted_peers.contains(&peer_info.peer_id) {
                crate::audit::notify_audit(
                    cfg.webhook_url.as_deref(),
                    "UntrustedUnattendedDenied",
                    &format!(
                        "Blocked untrusted {} ({}) on unattended login",
                        client_name, peer_info.peer_id
                    ),
                );
                let _ = send_encrypted(
                    &enc,
                    &link.tx,
                    &SessionMessage::AuthStatusUpdate {
                        status: AuthStatus::Denied("peer ID is not in trusted allowlist".into()),
                        permissions: requested_permissions,
                        monitors: Vec::new(),
                        host_name,
                        host_os,
                    },
                )
                .await;
                return;
            }
            if cfg.require_consent_for_unattended {
                let _ = send_encrypted(
                    &enc,
                    &link.tx,
                    &SessionMessage::AuthStatusUpdate {
                        status: AuthStatus::WaitingHostConsent,
                        permissions: requested_permissions,
                        monitors: Vec::new(),
                        host_name: host_name.clone(),
                        host_os: host_os.clone(),
                    },
                )
                .await;

                let (dec_tx, dec_rx) = oneshot::channel();
                shared
                    .pending_consents
                    .write()
                    .await
                    .insert(session_id, dec_tx);

                let _ = host_tx.send(HostEvent::ConsentRequested(PendingConsentRequest {
                    session_id,
                    peer_id: peer_info.peer_id,
                    client_name: client_name.clone(),
                    fingerprint: peer_info.fingerprint.clone(),
                    session_sas: peer_info.session_sas.clone(),
                    otp_verified: true,
                    requested_permissions,
                }));
                repaint();

                let decision = tokio::time::timeout(Duration::from_secs(60), dec_rx)
                    .await
                    .ok()
                    .and_then(|r| r.ok())
                    .unwrap_or_else(|| ConsentDecision::Deny("unattended approval timed out".into()));
                shared.pending_consents.write().await.remove(&session_id);

                match decision {
                    ConsentDecision::Accept(perms) => perms,
                    ConsentDecision::Deny(reason) => {
                        crate::audit::notify_audit(
                            cfg.webhook_url.as_deref(),
                            "AuthDenied",
                            &format!("Denied {} ({}): {}", client_name, peer_info.peer_id, reason),
                        );
                        let _ = send_encrypted(
                            &enc,
                            &link.tx,
                            &SessionMessage::AuthStatusUpdate {
                                status: AuthStatus::Denied(reason),
                                permissions: requested_permissions,
                                monitors: Vec::new(),
                                host_name,
                                host_os,
                            },
                        )
                        .await;
                        return;
                    }
                }
            } else {
                requested_permissions
            }
        }
        // Handled (and returned) above.
        AuthMode::ShareJoin => return,
        AuthMode::Attended => {
            let otp_verified = if cfg.require_otp_for_attended {
                let ok = password
                    .as_deref()
                    .map(|p| verify_otp(p, &current_otp))
                    .unwrap_or(false);
                if !ok {
                    let wait = shared
                        .rate_limiter
                        .lock()
                        .unwrap()
                        .record_failure(&rl_key)
                        .unwrap_or(2);
                    let _ = send_encrypted(
                        &enc,
                        &link.tx,
                        &SessionMessage::AuthStatusUpdate {
                            status: AuthStatus::InvalidCredentials {
                                retry_after_secs: wait,
                            },
                            permissions: requested_permissions,
                            monitors: Vec::new(),
                            host_name,
                            host_os,
                        },
                    )
                    .await;
                    return;
                }
                shared.rate_limiter.lock().unwrap().record_success(&rl_key);
                true
            } else {
                password
                    .as_deref()
                    .map(|p| verify_otp(p, &current_otp))
                    .unwrap_or(false)
            };

            // Security requirement: host MUST show visible Accept/Deny prompt for every attended connection.
            let _ = send_encrypted(
                &enc,
                &link.tx,
                &SessionMessage::AuthStatusUpdate {
                    status: AuthStatus::WaitingHostConsent,
                    permissions: requested_permissions,
                    monitors: Vec::new(),
                    host_name: host_name.clone(),
                    host_os: host_os.clone(),
                },
            )
            .await;

            let (dec_tx, dec_rx) = oneshot::channel();
            shared
                .pending_consents
                .write()
                .await
                .insert(session_id, dec_tx);

            let _ = host_tx.send(HostEvent::ConsentRequested(PendingConsentRequest {
                session_id,
                peer_id: peer_info.peer_id,
                client_name: client_name.clone(),
                fingerprint: peer_info.fingerprint.clone(),
                session_sas: peer_info.session_sas.clone(),
                otp_verified,
                requested_permissions,
            }));
            repaint();

            // Wait for user decision (while ignoring harmless pings or handling disconnect)
            let decision = {
                let timeout = tokio::time::sleep(Duration::from_secs(60));
                tokio::pin!(timeout);
                let mut dec_rx = dec_rx;
                loop {
                    tokio::select! {
                        res = &mut dec_rx => {
                            break match res {
                                Ok(d) => d,
                                Err(_) => ConsentDecision::Deny("consent request cancelled".into()),
                            };
                        }
                        _ = &mut timeout => {
                            break ConsentDecision::Deny("consent request timed out".into());
                        }
                        maybe_pkt = link.rx.recv() => {
                            match maybe_pkt {
                                None => {
                                    shared.pending_consents.write().await.remove(&session_id);
                                    return;
                                }
                                Some(pkt) => {
                                    if let Ok(Some(plain)) = dec.decrypt_packet(&pkt) {
                                        if let Ok(SessionMessage::Disconnect { .. }) = decode_versioned::<SessionMessage>(&plain) {
                                            shared.pending_consents.write().await.remove(&session_id);
                                            return;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            };
            shared.pending_consents.write().await.remove(&session_id);

            match decision {
                ConsentDecision::Accept(perms) => perms,
                ConsentDecision::Deny(reason) => {
                    crate::audit::notify_audit(
                        cfg.webhook_url.as_deref(),
                        "AuthDenied",
                        &format!("Denied {} ({}): {}", client_name, peer_info.peer_id, reason),
                    );
                    let _ = send_encrypted(
                        &enc,
                        &link.tx,
                        &SessionMessage::AuthStatusUpdate {
                            status: AuthStatus::Denied(reason),
                            permissions: requested_permissions,
                            monitors: Vec::new(),
                            host_name,
                            host_os,
                        },
                    )
                    .await;
                    return;
                }
            }
        }
    };

    // Rotate OTP after an accepted OTP session for safety
    crate::audit::notify_audit(
        cfg.webhook_url.as_deref(),
        "SessionAccepted",
        &format!("{} ({}) connected via {}", client_name, peer_info.peer_id, transport),
    );
    let new_otp = generate_otp();
    *shared.current_otp.write().await = new_otp.clone();
    let _ = host_tx.send(HostEvent::OtpRotated(new_otp));

    // Send AuthStatusUpdate::Accepted with real enumerated monitors
    let monitors = crate::host_session::host_monitors();
    if send_encrypted(
        &enc,
        &link.tx,
        &SessionMessage::AuthStatusUpdate {
            status: AuthStatus::Accepted,
            permissions: granted_permissions,
            monitors,
            host_name,
            host_os,
        },
    )
    .await
    .is_err()
    {
        return;
    }

    let (out_msg_tx, mut out_msg_rx) = mpsc::channel::<SessionMessage>(256);
    let (cancel_tx, mut cancel_rx) = oneshot::channel::<String>();

    let worker = crate::host_session::HostSessionWorker::start(
        cfg.clone(),
        granted_permissions,
        out_msg_tx.clone(),
    );
    let host_files = crate::files::FileTransferManager::new();
    // Bytes received per incoming transfer + when progress was last reported to the UI.
    let mut file_progress: HashMap<u64, (u64, std::time::Instant)> = HashMap::new();

    shared.active_host_sessions.write().await.insert(
        session_id,
        ActiveSessionControl {
            outbound_tx: out_msg_tx.clone(),
            cancel_tx: Some(cancel_tx),
        },
    );

    let audit_peer_desc = format!("{} ({})", client_name, peer_info.peer_id);
    let owner_display_name = client_name.clone();
    let _ = host_tx.send(HostEvent::SessionStarted(ActiveHostSessionInfo {
        session_id,
        peer_id: peer_info.peer_id,
        client_name,
        fingerprint: peer_info.fingerprint,
        session_sas: peer_info.session_sas,
        transport,
        permissions: granted_permissions,
    }));
    repaint();

    let enc_out = enc.clone();
    let link_tx_out = link.tx.clone();
    let out_task = tokio::spawn(async move {
        while let Some(msg) = out_msg_rx.recv().await {
            if send_encrypted(&enc_out, &link_tx_out, &msg).await.is_err() {
                break;
            }
        }
    });

    let mut end_reason = "session ended".to_string();
    loop {
        tokio::select! {
            res = &mut cancel_rx => {
                if let Ok(r) = res {
                    end_reason = r;
                }
                let _ = out_msg_tx.send(SessionMessage::Disconnect { reason: end_reason.clone() }).await;
                tokio::time::sleep(Duration::from_millis(50)).await;
                break;
            }
            maybe_pkt = link.rx.recv() => {
                let Some(pkt) = maybe_pkt else {
                    break;
                };
                match dec.decrypt_packet(&pkt) {
                    Ok(Some(plain)) => match decode_versioned::<SessionMessage>(&plain) {
                        Ok(SessionMessage::Ping { ts_ms }) => {
                            let _ = out_msg_tx.try_send(SessionMessage::Pong { ts_ms });
                        }
                        Ok(SessionMessage::SelectMonitor { monitor_index }) => {
                            worker.send(crate::host_session::HostWorkerCmd::SelectMonitor(monitor_index));
                        }
                        Ok(SessionMessage::RequestKeyframe) => {
                            worker.send(crate::host_session::HostWorkerCmd::RequestKeyframe);
                        }
                        Ok(SessionMessage::QualityFeedback {
                            rtt_ms,
                            decode_fps,
                            target_bitrate_kbps,
                            target_fps,
                        }) => {
                            worker.send(crate::host_session::HostWorkerCmd::QualityFeedback {
                                rtt_ms,
                                decode_fps,
                                target_bitrate_kbps,
                                target_fps,
                            });
                        }
                        Ok(SessionMessage::Input(ev)) => {
                            worker.send(crate::host_session::HostWorkerCmd::InjectInput(ev));
                        }
                        Ok(SessionMessage::SendCtrlAltDel) => {
                            worker.send(crate::host_session::HostWorkerCmd::SendCtrlAltDel);
                        }
                        Ok(SessionMessage::SetBlockRemoteInput(b)) => {
                            worker.send(crate::host_session::HostWorkerCmd::SetBlockRemoteInput(b));
                        }
                        Ok(SessionMessage::SetBlankScreen(b)) => {
                            worker.send(crate::host_session::HostWorkerCmd::SetBlankScreen(b));
                        }
                        Ok(SessionMessage::LockHostScreen) => {
                            worker.send(crate::host_session::HostWorkerCmd::LockWorkstation);
                        }
                        Ok(SessionMessage::RebootAndReconnect) => {
                            worker.send(crate::host_session::HostWorkerCmd::RebootAndReconnect);
                        }
                        Ok(SessionMessage::AudioToggle { enabled }) => {
                            worker.send(crate::host_session::HostWorkerCmd::AudioToggle(enabled));
                        }
                        Ok(SessionMessage::SetViewOnly(_)) => {}
                        Ok(SessionMessage::Clipboard(cb)) => {
                            worker.send(crate::host_session::HostWorkerCmd::ApplyRemoteClipboard(cb));
                        }
                        Ok(SessionMessage::File(fm)) => {
                            if granted_permissions.allow_file_transfer {
                                if let Some(ui_msg) = file_event_for_ui(&fm, &mut file_progress) {
                                    let _ = host_tx.send(HostEvent::SessionMessage {
                                        session_id,
                                        msg: SessionMessage::File(ui_msg),
                                    });
                                    repaint();
                                }
                            }
                            host_files.handle_message(
                                fm,
                                granted_permissions.allow_file_transfer,
                                out_msg_tx.clone(),
                            );
                        }
                        Ok(SessionMessage::ExecCommand { req_id, command }) => {
                            let tx_out = out_msg_tx.clone();
                            let wh = cfg.webhook_url.clone();
                            let peer_desc = audit_peer_desc.clone();
                            if !granted_permissions.allow_input {
                                let _ = tx_out.try_send(SessionMessage::ExecCommandOutput {
                                    req_id,
                                    stdout: String::new(),
                                    stderr: String::new(),
                                    exit_code: -1,
                                    error: Some("command execution requires input permission".into()),
                                });
                            } else {
                                crate::audit::notify_audit(
                                    wh.as_deref(),
                                    "ExecCommand",
                                    &format!("{peer_desc}: {command}"),
                                );
                                tokio::spawn(async move {
                                    let (exit_code, stdout, stderr) =
                                        crate::audit::execute_quick_command(command).await;
                                    let _ = tx_out
                                        .send(SessionMessage::ExecCommandOutput {
                                            req_id,
                                            stdout,
                                            stderr,
                                            exit_code,
                                            error: None,
                                        })
                                        .await;
                                });
                            }
                        }
                        Ok(SessionMessage::OcrRequest {
                            req_id,
                            monitor_index,
                            x_norm,
                            y_norm,
                            w_norm,
                            h_norm,
                        }) => {
                            let tx_out = out_msg_tx.clone();
                            tokio::spawn(async move {
                                let res = crate::audit::capture_and_ocr(
                                    monitor_index,
                                    x_norm,
                                    y_norm,
                                    w_norm,
                                    h_norm,
                                )
                                .await;
                                let msg = match res {
                                    Ok(text) => SessionMessage::OcrResult {
                                        req_id,
                                        text,
                                        error: None,
                                    },
                                    Err(e) => SessionMessage::OcrResult {
                                        req_id,
                                        text: String::new(),
                                        error: Some(e),
                                    },
                                };
                                let _ = tx_out.send(msg).await;
                            });
                        }
                        Ok(SessionMessage::ShareStart) => {
                            let code = {
                                let mut groups = shared.share_groups.lock().unwrap();
                                if let Some(g) = groups.get(&session_id) {
                                    g.code.clone()
                                } else {
                                    let code = generate_share_code();
                                    groups.insert(
                                        session_id,
                                        ShareGroup {
                                            code: code.clone(),
                                            owner_name: owner_display_name.clone(),
                                            owner_tx: out_msg_tx.clone(),
                                            owner_can_input: granted_permissions.allow_input,
                                            worker: worker.handle(),
                                            fanout: worker.fanout(),
                                            members: BTreeMap::new(),
                                            controller: None,
                                        },
                                    );
                                    crate::audit::notify_audit(
                                        cfg.webhook_url.as_deref(),
                                        "ShareStarted",
                                        &format!("{audit_peer_desc} started sharing their session"),
                                    );
                                    code
                                }
                            };
                            let _ = out_msg_tx.try_send(SessionMessage::ShareInfo { share_code: code });
                            if let Some(g) = shared.share_groups.lock().unwrap().get(&session_id) {
                                g.broadcast();
                            }
                        }
                        Ok(SessionMessage::ShareStop) => {
                            end_share_group(&shared, session_id, "the owner stopped sharing").await;
                        }
                        Ok(SessionMessage::ShareAdmit { member_id, admit }) => {
                            let mut groups = shared.share_groups.lock().unwrap();
                            if let Some(g) = groups.get_mut(&session_id) {
                                if let Some(tx) = g.members.get_mut(&member_id).and_then(|m| m.admit_tx.take()) {
                                    let _ = tx.send(admit);
                                }
                            }
                        }
                        Ok(SessionMessage::ShareSetRole { member_id, role }) => {
                            if let Some(g) = shared.share_groups.lock().unwrap().get_mut(&session_id) {
                                if let Some(m) = g.members.get_mut(&member_id) {
                                    m.role = role;
                                }
                                if role == ShareRole::Viewer && g.controller == Some(member_id) {
                                    g.set_controller(None);
                                }
                                g.broadcast();
                            }
                        }
                        Ok(SessionMessage::ShareGiveControl { member_id }) => {
                            if let Some(g) = shared.share_groups.lock().unwrap().get_mut(&session_id) {
                                let valid = member_id
                                    .map(|id| g.members.get(&id).map(|m| m.admitted).unwrap_or(false))
                                    .unwrap_or(true);
                                // Members can never get more than the owner was granted.
                                if valid && (member_id.is_none() || g.owner_can_input) {
                                    g.set_controller(member_id);
                                }
                                g.broadcast();
                            }
                        }
                        Ok(SessionMessage::ShareKick { member_id }) => {
                            let is_member = shared
                                .share_groups
                                .lock()
                                .unwrap()
                                .get(&session_id)
                                .map(|g| g.members.contains_key(&member_id))
                                .unwrap_or(false);
                            if is_member {
                                if let Some(tx) = shared
                                    .share_groups
                                    .lock()
                                    .unwrap()
                                    .get_mut(&session_id)
                                    .and_then(|g| g.members.get_mut(&member_id))
                                    .and_then(|m| m.admit_tx.take())
                                {
                                    let _ = tx.send(false);
                                }
                                cancel_host_session(&shared, member_id, "removed by the session owner").await;
                            }
                        }
                        Ok(SessionMessage::Disconnect { reason }) => {
                            end_reason = reason;
                            break;
                        }
                        Ok(other) => {
                            let _ = host_tx.send(HostEvent::SessionMessage { session_id, msg: other });
                            repaint();
                        }
                        Err(e) => {
                            end_reason = format!("protocol error: {e}");
                            break;
                        }
                    },
                    Ok(None) => {}
                    Err(e) => {
                        end_reason = format!("decrypt error: {e}");
                        break;
                    }
                }
            }
        }
    }

    // The owner leaving ends the shared session for everyone.
    end_share_group(&shared, session_id, "the session owner disconnected").await;
    drop(worker);
    out_task.abort();
    shared.active_host_sessions.write().await.remove(&session_id);
    shared.relay_session_rx.write().await.remove(&session_id);
    shared.udp_sessions.write().await.remove(&session_id);
    let _ = relay_tx
        .send(RelayMessage::CloseSession {
            session_id,
            reason: end_reason.clone(),
        })
        .await;
    let _ = host_tx.send(HostEvent::SessionEnded {
        session_id,
        reason: end_reason,
    });
    repaint();
}

async fn send_encrypted(
    enc: &NoiseEncryptor,
    tx: &mpsc::Sender<Vec<u8>>,
    msg: &SessionMessage,
) -> Result<()> {
    let packets = enc.encrypt_message(msg).context("noise encrypt")?;
    for p in packets {
        tx.send(p)
            .await
            .map_err(|_| anyhow!("transport send channel closed"))?;
    }
    Ok(())
}

/// Lightweight file-transfer notifications for the host UI ("someone is sending you X").
/// Chunk payloads are never forwarded; progress is reported as `ChunkAck` at most ~4×/s.
fn file_event_for_ui(
    fm: &rdesk_core::protocol::FileMessage,
    progress: &mut HashMap<u64, (u64, std::time::Instant)>,
) -> Option<rdesk_core::protocol::FileMessage> {
    use rdesk_core::protocol::{FileMessage, TransferDirection};
    match fm {
        FileMessage::Offer { transfer_id, direction: TransferDirection::ViewerToHost, start_offset, .. } => {
            progress.insert(*transfer_id, (*start_offset, std::time::Instant::now()));
            Some(fm.clone())
        }
        FileMessage::Chunk { transfer_id, offset, data } => {
            let entry = progress.get_mut(transfer_id)?;
            entry.0 = entry.0.max(offset + data.len() as u64);
            if entry.1.elapsed() >= Duration::from_millis(250) {
                entry.1 = std::time::Instant::now();
                Some(FileMessage::ChunkAck { transfer_id: *transfer_id, acked_offset: entry.0 })
            } else {
                None
            }
        }
        FileMessage::Complete { transfer_id, .. } => {
            let received = progress.remove(transfer_id).map(|p| p.0);
            received.map(|_| fm.clone())
        }
        FileMessage::Cancel { transfer_id, .. } => {
            progress.remove(transfer_id);
            Some(fm.clone())
        }
        FileMessage::DownloadRequest { .. } => Some(fm.clone()),
        _ => None,
    }
}

#[cfg(test)]
mod file_ui_event_tests {
    use super::*;
    use rdesk_core::protocol::{FileMessage, TransferDirection};

    #[test]
    fn forwards_offer_progress_complete_but_never_chunk_payloads() {
        let mut prog = HashMap::new();
        let offer = FileMessage::Offer {
            transfer_id: 7,
            direction: TransferDirection::ViewerToHost,
            target_path: "a.png".into(),
            file_name: "a.png".into(),
            total_size: 100,
            sha256: [0; 32],
            start_offset: 0,
        };
        assert!(matches!(file_event_for_ui(&offer, &mut prog), Some(FileMessage::Offer { .. })));
        // Make the next chunk eligible for a progress report.
        prog.get_mut(&7).unwrap().1 -= Duration::from_secs(1);
        let chunk = FileMessage::Chunk { transfer_id: 7, offset: 0, data: vec![0; 60] };
        assert!(matches!(
            file_event_for_ui(&chunk, &mut prog),
            Some(FileMessage::ChunkAck { transfer_id: 7, acked_offset: 60 })
        ));
        // Throttled: an immediate second chunk produces no UI event.
        let chunk2 = FileMessage::Chunk { transfer_id: 7, offset: 60, data: vec![0; 40] };
        assert!(file_event_for_ui(&chunk2, &mut prog).is_none());
        let done = FileMessage::Complete { transfer_id: 7, sha256: [0; 32] };
        assert!(matches!(file_event_for_ui(&done, &mut prog), Some(FileMessage::Complete { .. })));
        // Unknown transfers (e.g. host→viewer acks) are ignored.
        assert!(file_event_for_ui(&FileMessage::ChunkAck { transfer_id: 9, acked_offset: 1 }, &mut prog).is_none());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rdesk_relay::RelayServer;
    use tokio::net::TcpListener;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn engine_connects_e2e_verifies_otp_consent_and_disconnect_all() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let relay_addr = listener.local_addr().unwrap();
        let server = RelayServer::new(None);
        tokio::spawn(async move {
            let _ = server.run_with_listener(listener).await;
        });

        let relay_url = format!("ws://{relay_addr}/ws");
        let rt = tokio::runtime::Handle::current();

        let host_id = IdentityKeys::generate();
        let viewer_id = IdentityKeys::generate();

        let mut host_cfg = AppConfig::default();
        host_cfg.relay_url = relay_url.clone();
        host_cfg.direct_tcp_port = 0;

        let mut viewer_cfg = AppConfig::default();
        viewer_cfg.relay_url = relay_url;
        viewer_cfg.direct_tcp_port = 0;

        let (h_ev_tx, mut h_ev_rx) = mpsc::unbounded_channel();
        let (h_v_tx, _) = mpsc::unbounded_channel();
        let (v_h_tx, mut v_h_rx) = mpsc::unbounded_channel();
        let (v_ev_tx, mut v_ev_rx) = mpsc::unbounded_channel();

        let host_otp = "TEST1234".to_string();
        let host_handle = spawn_network_engine(
            &rt,
            host_id.clone(),
            host_cfg,
            host_otp.clone(),
            h_ev_tx,
            h_v_tx,
            Arc::new(|| {}),
        );
        let viewer_handle = spawn_network_engine(
            &rt,
            viewer_id.clone(),
            viewer_cfg,
            "UNUSED99".into(),
            v_h_tx,
            v_ev_tx,
            Arc::new(|| {}),
        );

        // Wait until both peers are Online on the relay
        async fn wait_online(rx: &mut mpsc::UnboundedReceiver<HostEvent>) {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            loop {
                let ev = tokio::time::timeout_at(deadline, rx.recv())
                    .await
                    .expect("timeout waiting online")
                    .expect("channel closed");
                if matches!(ev, HostEvent::RelayStatusChanged(RelayStatus::Online { .. })) {
                    break;
                }
            }
        }
        wait_online(&mut h_ev_rx).await;
        wait_online(&mut v_h_rx).await;

        // Viewer connects with valid OTP
        viewer_handle.connect_viewer(
            host_id.peer_id,
            AuthMode::Attended,
            Some(host_otp),
            SessionPermissions::default(),
        );

        // Host must receive ConsentRequested
        let consent_req = loop {
            let ev = tokio::time::timeout(Duration::from_secs(8), h_ev_rx.recv())
                .await
                .unwrap()
                .unwrap();
            if let HostEvent::ConsentRequested(req) = ev {
                assert_eq!(req.peer_id, viewer_id.peer_id);
                assert!(req.otp_verified);
                break req;
            }
        };

        // Accept consent
        host_handle.respond_consent(
            consent_req.session_id,
            ConsentDecision::Accept(SessionPermissions::default()),
        );

        // Viewer should receive Connected
        let viewer_sid = loop {
            let ev = tokio::time::timeout(Duration::from_secs(8), v_ev_rx.recv())
                .await
                .unwrap()
                .unwrap();
            if let ViewerEvent::Connected { session_id, peer, .. } = ev {
                assert_eq!(peer.peer_id, host_id.peer_id);
                break session_id;
            }
        };

        // Host tests Disconnect Everyone
        host_handle.disconnect_all_host_sessions();

        let ended_reason = loop {
            let ev = tokio::time::timeout(Duration::from_secs(8), v_ev_rx.recv())
                .await
                .unwrap()
                .unwrap();
            if let ViewerEvent::Disconnected { session_id, reason } = ev {
                assert_eq!(session_id, Some(viewer_sid));
                break reason;
            }
        };
        assert!(ended_reason.contains("disconnect everyone"));
    }

    /// Manual test harness (never runs in CI): a host on a local relay that auto-accepts
    /// consent, for clicking through the PWA by hand.
    ///   RDESK_HARNESS_RELAY=ws://127.0.0.1:7480/ws cargo test -p rdesk-app --release \
    ///     manual_share_host_harness -- --ignored --nocapture
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore]
    async fn manual_share_host_harness() {
        let relay_url = std::env::var("RDESK_HARNESS_RELAY").expect("set RDESK_HARNESS_RELAY");
        let rt = tokio::runtime::Handle::current();
        let host_id = IdentityKeys::generate();
        let mut cfg = AppConfig::default();
        cfg.relay_url = relay_url;
        cfg.direct_tcp_port = 0;
        cfg.device_name = "Harness Host".into();
        let (h_ev_tx, mut h_ev_rx) = mpsc::unbounded_channel();
        let (h_v_tx, _) = mpsc::unbounded_channel();
        let host = spawn_network_engine(&rt, host_id.clone(), cfg, "HARNESS1".into(), h_ev_tx, h_v_tx, Arc::new(|| {}));
        println!("HARNESS host id={} otp=HARNESS1", host_id.peer_id.compact());
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1800);
        while let Ok(Some(ev)) = tokio::time::timeout_at(deadline, h_ev_rx.recv()).await {
            match ev {
                HostEvent::ConsentRequested(r) => {
                    println!("HARNESS accept {} ({})", r.client_name, r.peer_id);
                    host.respond_consent(r.session_id, ConsentDecision::Accept(SessionPermissions::default()));
                }
                HostEvent::SessionStarted(i) => println!("HARNESS started {} {}", i.session_id, i.client_name),
                HostEvent::SessionEnded { session_id, reason } => println!("HARNESS ended {session_id}: {reason}"),
                HostEvent::OtpRotated(_) => {}
                other => println!("HARNESS {other:?}"),
            }
        }
    }

    /// Shared session: owner shares, a member joins with the code and must be admitted,
    /// gets control only when the owner hands it over, a wrong code is refused, and the
    /// owner leaving ends the session for the member.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn shared_session_owner_admits_controls_and_ends() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let relay_addr = listener.local_addr().unwrap();
        let server = RelayServer::new(None);
        tokio::spawn(async move {
            let _ = server.run_with_listener(listener).await;
        });
        let relay_url = format!("ws://{relay_addr}/ws");
        let rt = tokio::runtime::Handle::current();

        let cfg_for = |url: &str| {
            let mut c = AppConfig::default();
            c.relay_url = url.to_string();
            c.direct_tcp_port = 0;
            c
        };
        let host_id = IdentityKeys::generate();
        let (h_ev_tx, mut h_ev_rx) = mpsc::unbounded_channel();
        let (h_v_tx, _) = mpsc::unbounded_channel();
        let host = spawn_network_engine(&rt, host_id.clone(), cfg_for(&relay_url), "TEST1234".into(), h_ev_tx, h_v_tx, Arc::new(|| {}));

        let mut viewer = |name: &str| {
            let (h_tx, h_rx) = mpsc::unbounded_channel();
            let (v_tx, v_rx) = mpsc::unbounded_channel();
            let mut cfg = cfg_for(&relay_url);
            cfg.device_name = name.into();
            let h = spawn_network_engine(&rt, IdentityKeys::generate(), cfg, "UNUSED99".into(), h_tx, v_tx, Arc::new(|| {}));
            (h, h_rx, v_rx)
        };
        let (owner, mut owner_h, mut owner_v) = viewer("Owner A");
        let (member, mut member_h, mut member_v) = viewer("Member B");
        let (stranger, mut stranger_h, mut stranger_v) = viewer("Stranger");

        async fn wait_online(rx: &mut mpsc::UnboundedReceiver<HostEvent>) {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            loop {
                let ev = tokio::time::timeout_at(deadline, rx.recv()).await.expect("online").expect("closed");
                if matches!(ev, HostEvent::RelayStatusChanged(RelayStatus::Online { .. })) {
                    break;
                }
            }
        }
        wait_online(&mut h_ev_rx).await;
        wait_online(&mut owner_h).await;
        wait_online(&mut member_h).await;
        wait_online(&mut stranger_h).await;

        async fn next_msg<T>(
            rx: &mut mpsc::UnboundedReceiver<ViewerEvent>,
            what: &str,
            mut pick: impl FnMut(&ViewerEvent) -> Option<T>,
        ) -> T {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            loop {
                let ev = tokio::time::timeout_at(deadline, rx.recv())
                    .await
                    .unwrap_or_else(|_| panic!("timeout waiting for {what}"))
                    .expect("closed");
                if let Some(v) = pick(&ev) {
                    return v;
                }
            }
        }

        // 1. Owner connects normally (OTP + host consent).
        owner.connect_viewer(host_id.peer_id, AuthMode::Attended, Some("TEST1234".into()), SessionPermissions::default());
        let req = loop {
            if let Some(HostEvent::ConsentRequested(r)) = tokio::time::timeout(Duration::from_secs(8), h_ev_rx.recv()).await.unwrap() {
                break r;
            }
        };
        host.respond_consent(req.session_id, ConsentDecision::Accept(SessionPermissions::default()));
        let owner_sid = next_msg(&mut owner_v, "owner connected", |e| match e {
            ViewerEvent::Connected { session_id, .. } => Some(*session_id),
            _ => None,
        })
        .await;

        // 2. Owner starts sharing and gets a code.
        owner.send_viewer_message(owner_sid, SessionMessage::ShareStart);
        let code = next_msg(&mut owner_v, "share code", |e| match e {
            ViewerEvent::Message { msg: SessionMessage::ShareInfo { share_code }, .. } => Some(share_code.clone()),
            _ => None,
        })
        .await;
        assert!(code.starts_with("DC-") && code.len() == 17, "{code}");

        // 3. A wrong code is refused without bothering the owner.
        stranger.connect_viewer(host_id.peer_id, AuthMode::ShareJoin, Some("DC-AAAA-BBBB-CCCC".into()), SessionPermissions::default());
        next_msg(&mut stranger_v, "stranger refused", |e| matches!(e, ViewerEvent::Disconnected { .. }).then_some(())).await;

        // 4. Member joins with the code (lower-case / no dashes still works); owner admits.
        let sloppy = code.to_lowercase().replace('-', "");
        member.connect_viewer(host_id.peer_id, AuthMode::ShareJoin, Some(sloppy), SessionPermissions::default());
        let member_id = next_msg(&mut owner_v, "join request", |e| match e {
            ViewerEvent::Message { msg: SessionMessage::ShareJoinRequest { member_id, name, .. }, .. } => {
                assert_eq!(name, "Member B");
                Some(*member_id)
            }
            _ => None,
        })
        .await;
        owner.send_viewer_message(owner_sid, SessionMessage::ShareAdmit { member_id, admit: true });
        let (member_sid, perms) = next_msg(&mut member_v, "member connected", |e| match e {
            ViewerEvent::Connected { session_id, permissions, .. } => Some((*session_id, *permissions)),
            _ => None,
        })
        .await;
        assert!(!perms.allow_clipboard && !perms.allow_file_transfer, "members get no clipboard/files");
        next_msg(&mut member_v, "member roster", |e| match e {
            ViewerEvent::Message { msg: SessionMessage::ShareState(st), .. }
                if st.you == member_id && st.controller.is_none() && st.owner_name == "Owner A" => Some(()),
            _ => None,
        })
        .await;

        // 5. A Viewer asking for control only raises a hand; the owner then hands it over.
        member.send_viewer_message(member_sid, SessionMessage::ShareRequestControl);
        next_msg(&mut owner_v, "hand raised", |e| match e {
            ViewerEvent::Message { msg: SessionMessage::ShareState(st), .. }
                if st.controller.is_none() && st.members.iter().any(|m| m.member_id == member_id && m.wants_control) => Some(()),
            _ => None,
        })
        .await;
        owner.send_viewer_message(owner_sid, SessionMessage::ShareGiveControl { member_id: Some(member_id) });
        next_msg(&mut member_v, "member has control", |e| match e {
            ViewerEvent::Message { msg: SessionMessage::ShareState(st), .. } if st.controller == Some(member_id) => Some(()),
            _ => None,
        })
        .await;

        // 6. A member's Disconnect would only make them leave; here the OWNER leaves,
        //    which must end the shared session for the member too.
        owner.disconnect_viewer(owner_sid);
        let reason = next_msg(&mut member_v, "member disconnected", |e| match e {
            ViewerEvent::Disconnected { reason, .. } => Some(reason.clone()),
            _ => None,
        })
        .await;
        assert!(reason.contains("owner"), "{reason}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unattended_argon2_auth_and_rate_limit_enforced() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let relay_addr = listener.local_addr().unwrap();
        let server = RelayServer::new(None);
        tokio::spawn(async move {
            let _ = server.run_with_listener(listener).await;
        });

        let relay_url = format!("ws://{relay_addr}/ws");
        let rt = tokio::runtime::Handle::current();

        let host_id = IdentityKeys::generate();
        let viewer_id = IdentityKeys::generate();

        let mut host_cfg = AppConfig::default();
        host_cfg.relay_url = relay_url.clone();
        host_cfg.direct_tcp_port = 0;
        host_cfg.unattended_enabled = true;
        host_cfg.unattended_password_hash =
            Some(rdesk_core::crypto::hash_password("PermanentPass#42").unwrap());

        let mut viewer_cfg = AppConfig::default();
        viewer_cfg.relay_url = relay_url;
        viewer_cfg.direct_tcp_port = 0;

        let (h_ev_tx, mut h_ev_rx) = mpsc::unbounded_channel();
        let (h_v_tx, _) = mpsc::unbounded_channel();
        let (v_h_tx, mut v_h_rx) = mpsc::unbounded_channel();
        let (v_ev_tx, mut v_ev_rx) = mpsc::unbounded_channel();

        let host_handle = spawn_network_engine(
            &rt,
            host_id.clone(),
            host_cfg,
            "UNUSED01".into(),
            h_ev_tx,
            h_v_tx,
            Arc::new(|| {}),
        );
        let viewer_handle = spawn_network_engine(
            &rt,
            viewer_id.clone(),
            viewer_cfg,
            "UNUSED02".into(),
            v_h_tx,
            v_ev_tx,
            Arc::new(|| {}),
        );

        async fn wait_online(rx: &mut mpsc::UnboundedReceiver<HostEvent>) {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            loop {
                let ev = tokio::time::timeout_at(deadline, rx.recv())
                    .await
                    .expect("timeout waiting online")
                    .expect("channel closed");
                if matches!(ev, HostEvent::RelayStatusChanged(RelayStatus::Online { .. })) {
                    break;
                }
            }
        }
        wait_online(&mut h_ev_rx).await;
        wait_online(&mut v_h_rx).await;

        // Wrong password 5 times triggers rate limiting on the 6th attempt
        for attempt in 0..6 {
            viewer_handle.connect_viewer(
                host_id.peer_id,
                AuthMode::Unattended,
                Some("wrong-pass".into()),
                SessionPermissions::default(),
            );
            let reason = loop {
                let ev = tokio::time::timeout(Duration::from_secs(8), v_ev_rx.recv())
                    .await
                    .unwrap()
                    .unwrap();
                if let ViewerEvent::Disconnected { reason, .. } = ev {
                    break reason;
                }
            };
            if attempt < 5 {
                assert!(reason.contains("Invalid password"), "got: {reason}");
            } else {
                assert!(reason.contains("Rate limited"), "expected rate limit, got: {reason}");
            }
        }

        // Wait — clear rate limit isn't needed for a fresh viewer, or test valid unattended on a fresh viewer ID!
        let viewer2_id = IdentityKeys::generate();
        let mut viewer2_cfg = AppConfig::default();
        viewer2_cfg.relay_url = format!("ws://{relay_addr}/ws");
        viewer2_cfg.direct_tcp_port = 0;
        let (v2_h_tx, mut v2_h_rx) = mpsc::unbounded_channel();
        let (v2_ev_tx, mut v2_ev_rx) = mpsc::unbounded_channel();
        let viewer2_handle = spawn_network_engine(
            &rt,
            viewer2_id,
            viewer2_cfg,
            "UNUSED03".into(),
            v2_h_tx,
            v2_ev_tx,
            Arc::new(|| {}),
        );
        wait_online(&mut v2_h_rx).await;

        viewer2_handle.connect_viewer(
            host_id.peer_id,
            AuthMode::Unattended,
            Some("PermanentPass#42".into()),
            SessionPermissions::default(),
        );

        let connected_sid = loop {
            let ev = tokio::time::timeout(Duration::from_secs(8), v2_ev_rx.recv())
                .await
                .unwrap()
                .unwrap();
            if let ViewerEvent::Connected { session_id, .. } = ev {
                break session_id;
            }
        };
        assert!(connected_sid > 0);
        host_handle.disconnect_all_host_sessions();
    }
}
