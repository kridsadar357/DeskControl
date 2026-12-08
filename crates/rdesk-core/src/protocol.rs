use std::fmt;
use std::net::SocketAddr;
use std::str::FromStr;

use bincode::Options;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use thiserror::Error;

pub const PROTOCOL_VERSION: u16 = 1;
pub const MAX_FRAME_SIZE: usize = 16 * 1024 * 1024;
pub const DIRECT_MAGIC: [u8; 4] = *b"RDSK";

#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("frame too short")]
    FrameTooShort,
    #[error("frame exceeds maximum size ({0} bytes)")]
    FrameTooLarge(usize),
    #[error("unsupported protocol version {got} (expected {expected})")]
    UnsupportedVersion { got: u16, expected: u16 },
    #[error("serialization error: {0}")]
    Serialization(#[from] bincode::Error),
    #[error("invalid peer id: {0}")]
    InvalidPeerId(String),
}

/// 9-digit peer identifier in range 100_000_000..=999_999_999.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PeerId(pub u32);

impl PeerId {
    pub const MIN: u32 = 100_000_000;
    pub const MAX: u32 = 999_999_999;

    pub fn new(raw: u32) -> Result<Self, ProtocolError> {
        if (Self::MIN..=Self::MAX).contains(&raw) {
            Ok(Self(raw))
        } else {
            Err(ProtocolError::InvalidPeerId(raw.to_string()))
        }
    }

    pub fn compact(&self) -> String {
        format!("{:09}", self.0)
    }
}

impl fmt::Display for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = format!("{:09}", self.0);
        write!(f, "{} {} {}", &s[0..3], &s[3..6], &s[6..9])
    }
}

impl FromStr for PeerId {
    type Err = ProtocolError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let digits: String = s.chars().filter(|c| !c.is_whitespace() && *c != '-').collect();
        if digits.len() != 9 || !digits.chars().all(|c| c.is_ascii_digit()) {
            return Err(ProtocolError::InvalidPeerId(s.to_string()));
        }
        let val: u32 = digits
            .parse()
            .map_err(|_| ProtocolError::InvalidPeerId(s.to_string()))?;
        Self::new(val)
    }
}

fn bincode_options() -> impl Options {
    bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .with_limit(MAX_FRAME_SIZE as u64)
}

/// Encodes any message with a 2-byte big-endian version header followed by bounded bincode payload.
pub fn encode_versioned<T: Serialize>(msg: &T) -> Result<Vec<u8>, ProtocolError> {
    let payload = bincode_options().serialize(msg)?;
    if payload.len() + 2 > MAX_FRAME_SIZE {
        return Err(ProtocolError::FrameTooLarge(payload.len() + 2));
    }
    let mut out = Vec::with_capacity(2 + payload.len());
    out.extend_from_slice(&PROTOCOL_VERSION.to_be_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

/// Decodes a version-prefixed message, validating protocol version and max frame size.
pub fn decode_versioned<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, ProtocolError> {
    if bytes.len() < 2 {
        return Err(ProtocolError::FrameTooShort);
    }
    if bytes.len() > MAX_FRAME_SIZE {
        return Err(ProtocolError::FrameTooLarge(bytes.len()));
    }
    let got = u16::from_be_bytes([bytes[0], bytes[1]]);
    if got != PROTOCOL_VERSION {
        return Err(ProtocolError::UnsupportedVersion {
            got,
            expected: PROTOCOL_VERSION,
        });
    }
    let msg = bincode_options().deserialize(&bytes[2..])?;
    Ok(msg)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DirectCandidates {
    pub tcp_addrs: Vec<SocketAddr>,
    pub udp_addrs: Vec<SocketAddr>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum RelayErrorReason {
    PeerOffline,
    PeerBusy,
    Unauthorized(String),
    InvalidTarget,
    Internal(String),
}

impl fmt::Display for RelayErrorReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PeerOffline => write!(f, "target peer is offline"),
            Self::PeerBusy => write!(f, "target peer is busy"),
            Self::Unauthorized(s) => write!(f, "unauthorized: {s}"),
            Self::InvalidTarget => write!(f, "invalid target peer"),
            Self::Internal(s) => write!(f, "relay internal error: {s}"),
        }
    }
}

/// Messages exchanged with the rendezvous/relay server.
/// Note: The relay never sees decrypted screen frames, inputs, passwords, or session payloads.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum RelayMessage {
    ServerChallenge {
        nonce: [u8; 32],
        udp_port: Option<u16>,
    },
    RegisterPeer {
        peer_id: PeerId,
        id_salt: u32,
        ed25519_pk: [u8; 32],
        x25519_pk: [u8; 32],
        signature: Vec<u8>,
        local_candidates: DirectCandidates,
    },
    Registered {
        peer_id: PeerId,
        observed_addr: Option<SocketAddr>,
    },
    RegistrationError {
        reason: String,
    },
    UpdateCandidates {
        candidates: DirectCandidates,
    },
    ConnectRequest {
        request_id: u64,
        target_id: PeerId,
        direct_candidates: DirectCandidates,
    },
    IncomingConnection {
        request_id: u64,
        session_id: u64,
        from_id: PeerId,
        from_ed25519_pk: [u8; 32],
        direct_candidates: DirectCandidates,
    },
    ConnectAck {
        request_id: u64,
        session_id: u64,
        target_id: PeerId,
        target_ed25519_pk: [u8; 32],
        direct_candidates: DirectCandidates,
    },
    SignalCandidates {
        session_id: u64,
        direct_candidates: DirectCandidates,
    },
    ConnectError {
        request_id: u64,
        reason: RelayErrorReason,
    },
    /// Opaque end-to-end encrypted Noise handshake or transport bytes.
    RelayData {
        session_id: u64,
        data: Vec<u8>,
    },
    CloseSession {
        session_id: u64,
        reason: String,
    },
    Ping {
        ts_ms: u64,
    },
    Pong {
        ts_ms: u64,
    },
    CheckPeers {
        peer_ids: Vec<PeerId>,
    },
    PeersStatus {
        online: Vec<PeerId>,
    },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum AuthMode {
    Attended,
    Unattended,
    /// Join someone else's shared session with a share code (owner must admit).
    ShareJoin,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionPermissions {
    pub allow_input: bool,
    pub allow_clipboard: bool,
    pub allow_file_transfer: bool,
    pub allow_audio: bool,
}

impl Default for SessionPermissions {
    fn default() -> Self {
        Self {
            allow_input: true,
            allow_clipboard: true,
            allow_file_transfer: true,
            allow_audio: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum AuthStatus {
    WaitingHostConsent,
    Accepted,
    Denied(String),
    InvalidCredentials { retry_after_secs: u32 },
    RateLimited { retry_after_secs: u32 },
    TotpRequired,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MonitorInfo {
    pub index: u32,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub is_primary: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum VideoCodec {
    H264AnnexB,
    Vp8,
    BgraZstd,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VideoFramePacket {
    pub monitor_index: u32,
    pub width: u32,
    pub height: u32,
    pub codec: VideoCodec,
    pub is_keyframe: bool,
    pub timestamp_ms: u64,
    pub seq: u64,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum MouseButtonKind {
    Left,
    Right,
    Middle,
    X1,
    X2,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum KeyCode {
    Char(u32),
    VirtualKey { vk: u16, scan: u16, extended: bool },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum InputEvent {
    MouseMove {
        x_norm: f32,
        y_norm: f32,
        monitor_index: u32,
    },
    MouseButton {
        button: MouseButtonKind,
        pressed: bool,
        x_norm: f32,
        y_norm: f32,
        monitor_index: u32,
    },
    MouseWheel {
        delta_x: i32,
        delta_y: i32,
    },
    Key {
        vk: u16,
        scan_code: u16,
        extended: bool,
        pressed: bool,
    },
    UnicodeText {
        text: String,
    },
    ReleaseAllModifiers,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum ClipboardPayload {
    Text {
        seq: u64,
        text: String,
    },
    ImagePng {
        seq: u64,
        width: u32,
        height: u32,
        png_bytes: Vec<u8>,
    },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum TransferDirection {
    ViewerToHost,
    HostToViewer,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileEntry {
    pub name: String,
    pub full_path: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified_unix_secs: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum FileMessage {
    ListDirRequest {
        req_id: u64,
        path: Option<String>,
    },
    ListDirResponse {
        req_id: u64,
        current_path: String,
        entries: Vec<FileEntry>,
        error: Option<String>,
    },
    QueryResume {
        transfer_id: u64,
        direction: TransferDirection,
        target_path: String,
        total_size: u64,
        sha256: [u8; 32],
    },
    ResumeStatus {
        transfer_id: u64,
        existing_offset: u64,
        accepted: bool,
        error: Option<String>,
    },
    Offer {
        transfer_id: u64,
        direction: TransferDirection,
        target_path: String,
        file_name: String,
        total_size: u64,
        sha256: [u8; 32],
        start_offset: u64,
    },
    DownloadRequest {
        transfer_id: u64,
        remote_path: String,
        local_target_path: String,
    },
    Chunk {
        transfer_id: u64,
        offset: u64,
        data: Vec<u8>,
    },
    ChunkAck {
        transfer_id: u64,
        acked_offset: u64,
    },
    Complete {
        transfer_id: u64,
        sha256: [u8; 32],
    },
    Cancel {
        transfer_id: u64,
        reason: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatMessage {
    pub id: u64,
    pub sender_name: String,
    pub text: String,
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AudioPacket {
    pub sample_rate: u32,
    pub channels: u16,
    pub timestamp_ms: u64,
    pub data_zstd: Vec<u8>,
}

/// Messages exchanged strictly inside the E2E Noise-encrypted tunnel.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum SessionMessage {
    AuthRequest {
        mode: AuthMode,
        password: Option<String>,
        client_name: String,
        requested_permissions: SessionPermissions,
        totp_code: Option<String>,
    },
    AuthStatusUpdate {
        status: AuthStatus,
        permissions: SessionPermissions,
        monitors: Vec<MonitorInfo>,
        host_name: String,
        host_os: String,
    },
    Ping {
        ts_ms: u64,
    },
    Pong {
        ts_ms: u64,
    },
    SelectMonitor {
        monitor_index: u32,
    },
    RequestKeyframe,
    QualityFeedback {
        rtt_ms: u32,
        decode_fps: f32,
        target_bitrate_kbps: u32,
        target_fps: u32,
    },
    SetViewOnly(bool),
    SetBlockRemoteInput(bool),
    SetBlankScreen(bool),
    LockHostScreen,
    RebootAndReconnect,
    SendCtrlAltDel,
    AudioToggle {
        enabled: bool,
    },
    PermissionsUpdated(SessionPermissions),
    Disconnect {
        reason: String,
    },
    VideoFrame(VideoFramePacket),
    Input(InputEvent),
    Clipboard(ClipboardPayload),
    File(FileMessage),
    Chat(ChatMessage),
    Audio(AudioPacket),
    ExecCommand {
        req_id: u64,
        command: String,
    },
    ExecCommandOutput {
        req_id: u64,
        stdout: String,
        stderr: String,
        exit_code: i32,
        error: Option<String>,
    },
    OcrRequest {
        req_id: u64,
        monitor_index: u32,
        x_norm: f32,
        y_norm: f32,
        w_norm: f32,
        h_norm: f32,
    },
    OcrResult {
        req_id: u64,
        text: String,
        error: Option<String>,
    },
    TotpResponse {
        code: String,
    },

    // ── Shared session ("watch together"): one owner session, many member sessions ──
    // Appended at the end so older peers keep their existing variant indices.
    /// Owner → host: start sharing this session (host replies `ShareInfo`).
    ShareStart,
    /// Owner → host: stop sharing; all members are disconnected.
    ShareStop,
    /// Host → owner: code others use to join (`AuthMode::ShareJoin`).
    ShareInfo {
        share_code: String,
    },
    /// Host → owner: a member asks to join; answer with `ShareAdmit`.
    ShareJoinRequest {
        member_id: u64,
        name: String,
        peer_id: String,
    },
    /// Owner → host.
    ShareAdmit {
        member_id: u64,
        admit: bool,
    },
    /// Owner → host: Viewer (watch only) or Controller (may take control when free).
    ShareSetRole {
        member_id: u64,
        role: ShareRole,
    },
    /// Owner → host: hand keyboard/mouse to a member; `None` takes it back.
    ShareGiveControl {
        member_id: Option<u64>,
    },
    /// Owner → host: remove a member.
    ShareKick {
        member_id: u64,
    },
    /// Member → host: ask for keyboard/mouse (granted at once for Controllers when free).
    ShareRequestControl,
    /// Member → host: hand keyboard/mouse back.
    ShareReleaseControl,
    /// Host → owner and members: current roster and who controls.
    ShareState(ShareState),
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum ShareRole {
    Viewer,
    Controller,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ShareMember {
    pub member_id: u64,
    pub name: String,
    pub peer_id: String,
    pub role: ShareRole,
    pub admitted: bool,
    pub wants_control: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ShareState {
    pub active: bool,
    pub owner_name: String,
    /// The receiver's own member id (0 = the receiver is the owner).
    pub you: u64,
    /// Member holding keyboard/mouse (`None` = only the owner).
    pub controller: Option<u64>,
    pub members: Vec<ShareMember>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_id_roundtrip_and_formatting() {
        let id = PeerId::new(123456789).unwrap();
        assert_eq!(id.to_string(), "123 456 789");
        assert_eq!(id.compact(), "123456789");
        assert_eq!("123 456 789".parse::<PeerId>().unwrap(), id);
        assert_eq!("123-456-789".parse::<PeerId>().unwrap(), id);
        assert_eq!("123456789".parse::<PeerId>().unwrap(), id);
        assert!("012345678".parse::<PeerId>().is_err());
        assert!("12345".parse::<PeerId>().is_err());
    }

    #[test]
    fn versioned_framing_checks_version_and_roundtrips() {
        let msg = SessionMessage::Ping { ts_ms: 42_000 };
        let mut encoded = encode_versioned(&msg).unwrap();
        let decoded: SessionMessage = decode_versioned(&encoded).unwrap();
        assert_eq!(decoded, msg);

        // Corrupt version header to 99
        encoded[0] = 0;
        encoded[1] = 99;
        let err = decode_versioned::<SessionMessage>(&encoded).unwrap_err();
        assert!(matches!(
            err,
            ProtocolError::UnsupportedVersion {
                got: 99,
                expected: PROTOCOL_VERSION
            }
        ));
    }

    #[test]
    fn relay_message_roundtrips() {
        let msg = RelayMessage::RelayData {
            session_id: 77,
            data: vec![1, 2, 3, 4],
        };
        let encoded = encode_versioned(&msg).unwrap();
        let decoded: RelayMessage = decode_versioned(&encoded).unwrap();
        assert_eq!(decoded, msg);
    }
}

#[cfg(test)]
mod share_wire_fixture {
    use super::*;

    /// Prints the bincode bytes of a ShareState (used to cross-check the PWA codec) and
    /// decodes PWA-encoded messages passed in via RDESK_JS_HEX.
    #[test]
    #[ignore]
    fn share_wire_cross_check() {
        let st = SessionMessage::ShareState(ShareState {
            active: true,
            owner_name: "Owner ก".into(),
            you: 42,
            controller: Some(7),
            members: vec![ShareMember {
                member_id: 7,
                name: "บี".into(),
                peer_id: "123456789".into(),
                role: ShareRole::Controller,
                admitted: true,
                wants_control: false,
            }],
        });
        let bytes = encode_versioned(&st).unwrap();
        println!("RUST_HEX={}", bytes.iter().map(|b| format!("{b:02x}")).collect::<String>());
        if let Ok(hexes) = std::env::var("RDESK_JS_HEX") {
            for h in hexes.split(',') {
                let raw: Vec<u8> = (0..h.len()).step_by(2).map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap()).collect();
                let m: SessionMessage = decode_versioned(&raw).unwrap();
                println!("DECODED={m:?}");
            }
        }
    }
}
