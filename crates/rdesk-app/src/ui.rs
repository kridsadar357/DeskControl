use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc as std_mpsc;
use std::time::{Duration, Instant};

use eframe::egui;
use rdesk_core::config::{save_config, AppConfig, QualityPreset};
use rdesk_core::crypto::{generate_otp, hash_password, IdentityKeys, VerifiedPeerInfo};
use rdesk_core::protocol::{
    AuthMode, ChatMessage, FileEntry, FileMessage, InputEvent, MonitorInfo, MouseButtonKind,
    PeerId, SessionMessage, SessionPermissions, TransferDirection, VideoFramePacket,
};
use tokio::sync::mpsc;

use crate::audio::ViewerAudioPlayer;
use crate::clipboard::ClipboardSyncHandle;
use crate::codec::{DecodedRgbaFrame, VideoDecoder};
use crate::files::{
    default_download_dir, list_directory, parent_directory, sanitize_filename, TransferState,
};
use crate::input::{egui_key_to_vk, filter_printable_text, is_non_text_key};
use crate::service::{is_service_installed_and_running, launch_elevated_service_action};
use crate::updater::{check_for_updates, UpdateCheckResult, UpdateInfo, CURRENT_VERSION};
use crate::net::{
    ActiveHostSessionInfo, ConsentDecision, HostEvent, NetworkEngineHandle, PendingConsentRequest,
    RelayStatus, TransportKind, ViewerEvent,
};

pub fn configure_fonts_and_theme(ctx: &egui::Context) {
    // 1. Load crisp Windows native UI + Thai + Monospace fonts
    let mut fonts = egui::FontDefinitions::default();
    let load_font = |fonts: &mut egui::FontDefinitions, key: &str, paths: &[&str]| -> bool {
        for p in paths {
            if let Ok(bytes) = std::fs::read(p) {
                fonts
                    .font_data
                    .insert(key.to_owned(), std::sync::Arc::new(egui::FontData::from_owned(bytes)));
                return true;
            }
        }
        false
    };

    let has_segoe = load_font(&mut fonts, "win_segoe", &[r"C:\Windows\Fonts\segoeui.ttf"]);
    let has_thai = load_font(
        &mut fonts,
        "win_thai",
        &[r"C:\Windows\Fonts\LeelawUI.ttf", r"C:\Windows\Fonts\tahoma.ttf"],
    );
    let has_mono = load_font(
        &mut fonts,
        "win_mono",
        &[r"C:\Windows\Fonts\CascadiaMono.ttf", r"C:\Windows\Fonts\consola.ttf"],
    );

    if let Some(prop) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
        if has_thai {
            prop.insert(0, "win_thai".to_owned());
        }
        if has_segoe {
            prop.insert(0, "win_segoe".to_owned());
        }
    }
    if let Some(mono) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
        if has_thai {
            mono.insert(0, "win_thai".to_owned());
        }
        if has_mono {
            mono.insert(0, "win_mono".to_owned());
        }
    }
    ctx.set_fonts(fonts);

    // 2. Refined dark slate + electric blue/cyan studio theme
    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(10.0, 8.0);
    style.spacing.button_padding = egui::vec2(12.0, 6.0);
    style.spacing.window_margin = egui::Margin::same(16);
    style.spacing.menu_margin = egui::Margin::same(10);
    style.spacing.interact_size.y = 28.0;

    style.text_styles.insert(
        egui::TextStyle::Heading,
        egui::FontId::new(20.0, egui::FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Body,
        egui::FontId::new(14.5, egui::FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Button,
        egui::FontId::new(14.0, egui::FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Monospace,
        egui::FontId::new(13.5, egui::FontFamily::Monospace),
    );
    style.text_styles.insert(
        egui::TextStyle::Small,
        egui::FontId::new(12.0, egui::FontFamily::Proportional),
    );

    let mut vis = egui::Visuals::dark();
    vis.panel_fill = egui::Color32::from_rgb(13, 17, 23);
    vis.window_fill = egui::Color32::from_rgb(22, 27, 34);
    vis.extreme_bg_color = egui::Color32::from_rgb(9, 13, 19);
    vis.faint_bg_color = egui::Color32::from_rgb(26, 32, 44);
    vis.window_corner_radius = egui::CornerRadius::same(12);
    vis.menu_corner_radius = egui::CornerRadius::same(10);
    vis.window_stroke = egui::Stroke::new(1.0, egui::Color32::from_rgb(42, 52, 69));
    vis.selection.bg_fill = egui::Color32::from_rgb(37, 99, 235);
    vis.selection.stroke = egui::Stroke::new(1.0, egui::Color32::from_rgb(96, 165, 250));

    vis.widgets.noninteractive.bg_fill = egui::Color32::from_rgb(22, 27, 34);
    vis.widgets.noninteractive.bg_stroke =
        egui::Stroke::new(1.0, egui::Color32::from_rgb(38, 48, 66));
    vis.widgets.noninteractive.fg_stroke =
        egui::Stroke::new(1.0, egui::Color32::from_rgb(230, 237, 243));
    vis.widgets.noninteractive.corner_radius = egui::CornerRadius::same(8);

    vis.widgets.inactive.bg_fill = egui::Color32::from_rgb(30, 38, 51);
    vis.widgets.inactive.weak_bg_fill = egui::Color32::from_rgb(30, 38, 51);
    vis.widgets.inactive.bg_stroke =
        egui::Stroke::new(1.0, egui::Color32::from_rgb(48, 60, 82));
    vis.widgets.inactive.fg_stroke =
        egui::Stroke::new(1.0, egui::Color32::from_rgb(226, 232, 240));
    vis.widgets.inactive.corner_radius = egui::CornerRadius::same(8);

    vis.widgets.hovered.bg_fill = egui::Color32::from_rgb(40, 52, 71);
    vis.widgets.hovered.weak_bg_fill = egui::Color32::from_rgb(40, 52, 71);
    vis.widgets.hovered.bg_stroke =
        egui::Stroke::new(1.0, egui::Color32::from_rgb(75, 98, 134));
    vis.widgets.hovered.fg_stroke = egui::Stroke::new(1.0, egui::Color32::WHITE);
    vis.widgets.hovered.corner_radius = egui::CornerRadius::same(8);

    vis.widgets.active.bg_fill = egui::Color32::from_rgb(37, 99, 235);
    vis.widgets.active.weak_bg_fill = egui::Color32::from_rgb(37, 99, 235);
    vis.widgets.active.bg_stroke =
        egui::Stroke::new(1.0, egui::Color32::from_rgb(96, 165, 250));
    vis.widgets.active.fg_stroke = egui::Stroke::new(1.0, egui::Color32::WHITE);
    vis.widgets.active.corner_radius = egui::CornerRadius::same(8);

    style.visuals = vis;
    ctx.set_style(style);
}

fn card_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(egui::Color32::from_rgb(22, 27, 34))
        .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(38, 48, 66)))
        .corner_radius(egui::CornerRadius::same(12))
        .inner_margin(egui::Margin::same(18))
}

struct ViewerVideoPipe {
    pkt_tx: std_mpsc::Sender<VideoFramePacket>,
    frame_rx: std_mpsc::Receiver<DecodedRgbaFrame>,
}

impl ViewerVideoPipe {
    fn spawn(ctx: egui::Context) -> Self {
        let (pkt_tx, pkt_rx) = std_mpsc::channel::<VideoFramePacket>();
        let (frame_tx, frame_rx) = std_mpsc::channel::<DecodedRgbaFrame>();
        std::thread::Builder::new()
            .name("rdesk-viewer-decode".into())
            .spawn(move || {
                let mut decoder = match VideoDecoder::new() {
                    Ok(d) => d,
                    Err(e) => {
                        tracing::error!("video decoder init failed: {e:#}");
                        return;
                    }
                };
                while let Ok(pkt) = pkt_rx.recv() {
                    match decoder.decode(pkt.codec, pkt.width, pkt.height, &pkt.data) {
                        Ok(Some(decoded)) => {
                            let _ = frame_tx.send(decoded);
                            ctx.request_repaint();
                        }
                        Ok(None) => {}
                        Err(e) => {
                            tracing::debug!("decode frame skipped: {e:#}");
                        }
                    }
                }
            })
            .expect("spawn decoder thread");
        Self { pkt_tx, frame_rx }
    }
}

pub struct ViewerSessionState {
    pub session_id: Option<u64>,
    pub target_id: PeerId,
    pub status_text: String,
    pub waiting_consent: bool,
    pub connected: bool,
    pub peer: Option<VerifiedPeerInfo>,
    pub transport: Option<TransportKind>,
    pub permissions: SessionPermissions,
    pub monitors: Vec<MonitorInfo>,
    pub active_monitor: u32,
    pub host_name: String,
    pub host_os: String,
    pub rtt_ms: Option<u32>,
    pub last_ping_sent: Instant,
    pub toolbar_pinned: bool,
    pub last_top_hover: Instant,
    pub view_only: bool,

    // M2 video & quality telemetry
    video_pipe: Option<ViewerVideoPipe>,
    screen_texture: Option<egui::TextureHandle>,
    frame_size: Option<[u32; 2]>,
    rx_bytes_accum: u64,
    decoded_frames_accum: u32,
    stats_window_start: Instant,
    current_fps: f32,
    current_kbps: u32,

    // M3 input state
    last_mouse_sent: Instant,
    last_mouse_pos: Option<[f32; 2]>,
    mouse_buttons_down: u8,
    prev_ctrl: bool,
    prev_alt: bool,
    prev_shift: bool,
    sticky_win: bool,

    // M4 clipboard, file manager, and chat
    clipboard: Option<ClipboardSyncHandle>,
    show_file_manager: bool,
    local_dir: String,
    local_entries: Vec<FileEntry>,
    local_selected: Option<usize>,
    remote_dir: String,
    remote_entries: Vec<FileEntry>,
    remote_selected: Option<usize>,
    remote_dir_error: Option<String>,
    next_list_req_id: u64,
    show_chat: bool,
    chat_messages: Vec<ChatMessage>,
    chat_draft: String,
    chat_unread: usize,
    next_chat_id: u64,

    // M5 audio and session controls
    audio_enabled: bool,
    audio_player: Option<ViewerAudioPlayer>,
    block_remote_input: bool,
    blank_remote_screen: bool,
}

pub struct PendingReconnect {
    target_id: PeerId,
    mode: AuthMode,
    password: Option<String>,
    started_at: Instant,
    next_attempt_at: Instant,
}

pub struct RdeskApp {
    rt: tokio::runtime::Handle,
    data_dir: PathBuf,
    identity: IdentityKeys,
    config: AppConfig,
    net: NetworkEngineHandle,
    host_rx: mpsc::UnboundedReceiver<HostEvent>,
    viewer_rx: mpsc::UnboundedReceiver<ViewerEvent>,
    logo_texture: Option<egui::TextureHandle>,
    copied_feedback: Option<(String, Instant)>,

    // Home screen state
    otp: String,
    show_otp: bool,
    remote_id_input: String,
    remote_password_input: String,
    use_unattended_auth: bool,
    connect_error: Option<String>,
    relay_status: RelayStatus,

    // Address book / recent alias editing
    editing_alias_for: Option<PeerId>,
    alias_draft: String,

    // Settings dialog
    show_settings: bool,
    settings_relay_url: String,
    settings_direct_port: String,
    settings_device_name: String,
    settings_require_otp: bool,
    settings_unattended_enabled: bool,
    settings_new_password: String,
    settings_check_updates: bool,
    settings_update_url: String,
    settings_status: Option<String>,

    // Update checker state
    update_tx: mpsc::UnboundedSender<(bool, UpdateCheckResult)>,
    update_rx: mpsc::UnboundedReceiver<(bool, UpdateCheckResult)>,
    update_available: Option<UpdateInfo>,
    update_dismissed: bool,
    show_release_notes: bool,
    update_check_status: Option<String>,
    update_checking: bool,

    // Host security state
    pending_consents: Vec<PendingConsentRequest>,
    consent_permissions: HashMap<u64, SessionPermissions>,
    active_host_sessions: Vec<ActiveHostSessionInfo>,
    host_chats: HashMap<u64, Vec<ChatMessage>>,
    host_chat_drafts: HashMap<u64, String>,
    host_chat_unread: HashMap<u64, usize>,
    open_host_chat: Option<u64>,
    host_next_chat_id: u64,

    // Viewer session state
    viewer_session: Option<ViewerSessionState>,
    pending_reconnect: Option<PendingReconnect>,
    service_status_cache: Option<(Instant, bool, bool)>,
}

impl RdeskApp {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        rt: tokio::runtime::Handle,
        data_dir: PathBuf,
        identity: IdentityKeys,
        config: AppConfig,
        otp: String,
        net: NetworkEngineHandle,
        host_rx: mpsc::UnboundedReceiver<HostEvent>,
        viewer_rx: mpsc::UnboundedReceiver<ViewerEvent>,
        ctx: egui::Context,
    ) -> Self {
        let logo_texture = image::load_from_memory(crate::LOGO_PNG_BYTES)
            .ok()
            .map(|img| {
                let rgba = img.to_rgba8();
                let size = [rgba.width() as usize, rgba.height() as usize];
                let color_img = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
                ctx.load_texture("deskcontrol_logo", color_img, egui::TextureOptions::LINEAR)
            });

        let (update_tx, update_rx) = mpsc::unbounded_channel();
        if config.check_updates {
            let url = config.update_manifest_url.clone();
            let tx = update_tx.clone();
            let ctx_up = ctx.clone();
            rt.spawn(async move {
                let res = check_for_updates(&url).await;
                let _ = tx.send((false, res));
                ctx_up.request_repaint();
            });
        }

        Self {
            rt,
            settings_relay_url: config.relay_url.clone(),
            settings_direct_port: config.direct_tcp_port.to_string(),
            settings_device_name: config.device_name.clone(),
            settings_require_otp: config.require_otp_for_attended,
            settings_unattended_enabled: config.unattended_enabled,
            settings_check_updates: config.check_updates,
            settings_update_url: config.update_manifest_url.clone(),
            data_dir,
            identity,
            config,
            net,
            host_rx,
            viewer_rx,
            logo_texture,
            copied_feedback: None,
            otp,
            show_otp: true,
            remote_id_input: String::new(),
            remote_password_input: String::new(),
            use_unattended_auth: false,
            connect_error: None,
            relay_status: RelayStatus::Connecting,
            editing_alias_for: None,
            alias_draft: String::new(),
            show_settings: false,
            settings_new_password: String::new(),
            settings_status: None,
            update_tx,
            update_rx,
            update_available: None,
            update_dismissed: false,
            show_release_notes: false,
            update_check_status: None,
            update_checking: false,
            pending_consents: Vec::new(),
            consent_permissions: HashMap::new(),
            active_host_sessions: Vec::new(),
            host_chats: HashMap::new(),
            host_chat_drafts: HashMap::new(),
            host_chat_unread: HashMap::new(),
            open_host_chat: None,
            host_next_chat_id: 1,
            viewer_session: None,
            pending_reconnect: None,
            service_status_cache: None,
        }
    }

    pub fn set_initial_remote_id(&mut self, id: String) {
        self.remote_id_input = id;
    }

    fn drain_events(&mut self, ctx: &egui::Context) {
        while let Ok((manual, res)) = self.update_rx.try_recv() {
            self.update_checking = false;
            match res {
                UpdateCheckResult::Available(info) => {
                    self.update_check_status = Some(format!("Update available: v{}", info.version));
                    self.update_available = Some(info);
                    self.update_dismissed = false;
                }
                UpdateCheckResult::UpToDate => {
                    if manual {
                        self.update_check_status =
                            Some(format!("You are on the latest version (v{CURRENT_VERSION})."));
                    }
                }
                UpdateCheckResult::Error(e) => {
                    if manual {
                        self.update_check_status = Some(e);
                    }
                }
            }
        }

        while let Ok(ev) = self.host_rx.try_recv() {
            match ev {
                HostEvent::RelayStatusChanged(st) => {
                    self.relay_status = st;
                }
                HostEvent::OtpRotated(new_otp) => {
                    self.otp = new_otp;
                }
                HostEvent::ConsentRequested(req) => {
                    self.consent_permissions
                        .insert(req.session_id, req.requested_permissions);
                    self.pending_consents.push(req);
                    ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                        egui::UserAttentionType::Informational,
                    ));
                }
                HostEvent::SessionStarted(info) => {
                    self.active_host_sessions.push(info);
                }
                HostEvent::SessionEnded { session_id, .. } => {
                    self.active_host_sessions
                        .retain(|s| s.session_id != session_id);
                    self.pending_consents
                        .retain(|r| r.session_id != session_id);
                    self.consent_permissions.remove(&session_id);
                    self.host_chats.remove(&session_id);
                    self.host_chat_drafts.remove(&session_id);
                    self.host_chat_unread.remove(&session_id);
                    if self.open_host_chat == Some(session_id) {
                        self.open_host_chat = None;
                    }
                }
                HostEvent::SessionMessage { session_id, msg } => {
                    if let SessionMessage::Chat(c) = msg {
                        self.host_chats.entry(session_id).or_default().push(c);
                        if self.open_host_chat != Some(session_id) {
                            *self.host_chat_unread.entry(session_id).or_insert(0) += 1;
                        }
                    }
                }
            }
        }

        while let Ok(ev) = self.viewer_rx.try_recv() {
            match ev {
                ViewerEvent::Connecting { target_id, stage } => {
                    self.connect_error = None;
                    let init_local_dir = default_download_dir().to_string_lossy().to_string();
                    let (ldir, lentries, _) = list_directory(Some(&init_local_dir));
                    self.viewer_session = Some(ViewerSessionState {
                        session_id: None,
                        target_id,
                        status_text: stage,
                        waiting_consent: false,
                        connected: false,
                        peer: None,
                        transport: None,
                        permissions: SessionPermissions::default(),
                        monitors: Vec::new(),
                        active_monitor: 0,
                        host_name: String::new(),
                        host_os: String::new(),
                        rtt_ms: None,
                        last_ping_sent: Instant::now(),
                        toolbar_pinned: false,
                        last_top_hover: Instant::now(),
                        view_only: true,
                        video_pipe: None,
                        screen_texture: None,
                        frame_size: None,
                        rx_bytes_accum: 0,
                        decoded_frames_accum: 0,
                        stats_window_start: Instant::now(),
                        current_fps: 0.0,
                        current_kbps: 0,
                        last_mouse_sent: Instant::now(),
                        last_mouse_pos: None,
                        mouse_buttons_down: 0,
                        prev_ctrl: false,
                        prev_alt: false,
                        prev_shift: false,
                        sticky_win: false,
                        clipboard: None,
                        show_file_manager: false,
                        local_dir: ldir,
                        local_entries: lentries,
                        local_selected: None,
                        remote_dir: String::new(),
                        remote_entries: Vec::new(),
                        remote_selected: None,
                        remote_dir_error: None,
                        next_list_req_id: 1,
                        show_chat: false,
                        chat_messages: Vec::new(),
                        chat_draft: String::new(),
                        chat_unread: 0,
                        next_chat_id: 1,
                        audio_enabled: self.config.audio_enabled,
                        audio_player: None,
                        block_remote_input: false,
                        blank_remote_screen: false,
                    });
                }
                ViewerEvent::WaitingHostConsent {
                    session_id,
                    peer,
                    transport,
                } => {
                    if let Some(vs) = &mut self.viewer_session {
                        vs.session_id = Some(session_id);
                        vs.peer = Some(peer);
                        vs.transport = Some(transport);
                        vs.waiting_consent = true;
                        vs.status_text = "Waiting for remote user to accept...".into();
                    }
                }
                ViewerEvent::Connected {
                    session_id,
                    peer,
                    transport,
                    permissions,
                    monitors,
                    host_name,
                    host_os,
                } => {
                    self.pending_reconnect = None;
                    self.config.record_recent(
                        peer.peer_id,
                        Some(host_name.clone()),
                        Some(peer.fingerprint.clone()),
                    );
                    let _ = save_config(&self.data_dir, &self.config);
                    if let Some(vs) = &mut self.viewer_session {
                        vs.session_id = Some(session_id);
                        vs.peer = Some(peer);
                        vs.transport = Some(transport);
                        vs.waiting_consent = false;
                        vs.connected = true;
                        vs.permissions = permissions;
                        vs.view_only = !permissions.allow_input;
                        vs.active_monitor = monitors
                            .iter()
                            .find(|m| m.is_primary)
                            .map(|m| m.index)
                            .unwrap_or(0);
                        vs.monitors = monitors;
                        vs.host_name = host_name;
                        vs.host_os = host_os;
                        vs.status_text = "Waiting for initial video keyframe...".into();
                        vs.last_top_hover = Instant::now();
                        vs.stats_window_start = Instant::now();
                        vs.video_pipe = Some(ViewerVideoPipe::spawn(ctx.clone()));
                        if permissions.allow_clipboard {
                            let net_cb = self.net.clone();
                            vs.clipboard = Some(ClipboardSyncHandle::start(move |payload| {
                                net_cb.send_viewer_message(
                                    session_id,
                                    SessionMessage::Clipboard(payload),
                                );
                            }));
                        }
                        if vs.audio_enabled && permissions.allow_audio {
                            vs.audio_player = Some(ViewerAudioPlayer::start());
                            self.net.send_viewer_message(
                                session_id,
                                SessionMessage::AudioToggle { enabled: true },
                            );
                        }
                    }
                    self.net
                        .send_viewer_message(session_id, SessionMessage::RequestKeyframe);
                    if permissions.allow_file_transfer {
                        self.net.send_viewer_message(
                            session_id,
                            SessionMessage::File(FileMessage::ListDirRequest {
                                req_id: 1,
                                path: None,
                            }),
                        );
                    }
                }
                ViewerEvent::Message { session_id, msg } => {
                    if let Some(vs) = &mut self.viewer_session {
                        if vs.session_id == Some(session_id) {
                            match msg {
                                SessionMessage::Pong { ts_ms } => {
                                    let now = chrono::Utc::now().timestamp_millis() as u64;
                                    vs.rtt_ms = Some(now.saturating_sub(ts_ms) as u32);
                                }
                                SessionMessage::VideoFrame(pkt) => {
                                    vs.rx_bytes_accum += pkt.data.len() as u64;
                                    if let Some(pipe) = &vs.video_pipe {
                                        let _ = pipe.pkt_tx.send(pkt);
                                    }
                                }
                                SessionMessage::Clipboard(payload) => {
                                    if vs.permissions.allow_clipboard {
                                        if let Some(cb) = &vs.clipboard {
                                            cb.apply_remote(&payload);
                                        }
                                    }
                                }
                                SessionMessage::File(FileMessage::ListDirResponse {
                                    current_path,
                                    entries,
                                    error,
                                    ..
                                }) => {
                                    vs.remote_dir = current_path;
                                    vs.remote_entries = entries;
                                    vs.remote_selected = None;
                                    vs.remote_dir_error = error;
                                }
                                SessionMessage::Chat(c) => {
                                    vs.chat_messages.push(c);
                                    if !vs.show_chat {
                                        vs.chat_unread += 1;
                                    }
                                }
                                SessionMessage::Audio(pkt) => {
                                    if vs.audio_enabled && vs.permissions.allow_audio {
                                        if let Some(player) = &vs.audio_player {
                                            player.enqueue(pkt);
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                ViewerEvent::Disconnected { reason, .. } => {
                    self.viewer_session = None;
                    if let Some(pr) = &mut self.pending_reconnect {
                        pr.next_attempt_at = Instant::now() + Duration::from_secs(3);
                        self.connect_error = Some(format!(
                            "Waiting for {} to finish rebooting...",
                            pr.target_id
                        ));
                    } else {
                        self.connect_error = Some(reason);
                    }
                }
            }
        }

        // Drain decoded video frames onto GPU texture & update telemetry window
        if let Some(vs) = &mut self.viewer_session {
            let mut latest: Option<DecodedRgbaFrame> = None;
            if let Some(pipe) = &vs.video_pipe {
                while let Ok(frame) = pipe.frame_rx.try_recv() {
                    vs.decoded_frames_accum += 1;
                    latest = Some(frame);
                }
            }
            if let Some(frame) = latest {
                let w = frame.width as usize;
                let h = frame.height as usize;
                let image = egui::ColorImage::from_rgba_unmultiplied([w, h], &frame.rgba);
                match &mut vs.screen_texture {
                    Some(tex) => tex.set(image, egui::TextureOptions::LINEAR),
                    None => {
                        vs.screen_texture = Some(ctx.load_texture(
                            "remote_screen",
                            image,
                            egui::TextureOptions::LINEAR,
                        ));
                    }
                }
                vs.frame_size = Some([frame.width, frame.height]);
            }

            let elapsed = vs.stats_window_start.elapsed();
            if elapsed >= Duration::from_secs(1) {
                let secs = elapsed.as_secs_f32().max(0.001);
                vs.current_fps = vs.decoded_frames_accum as f32 / secs;
                vs.current_kbps = ((vs.rx_bytes_accum as f32 * 8.0) / (secs * 1000.0)) as u32;
                vs.decoded_frames_accum = 0;
                vs.rx_bytes_accum = 0;
                vs.stats_window_start = Instant::now();

                if vs.connected {
                    if let Some(sid) = vs.session_id {
                        self.net.send_viewer_message(
                            sid,
                            SessionMessage::QualityFeedback {
                                rtt_ms: vs.rtt_ms.unwrap_or(0),
                                decode_fps: vs.current_fps,
                                target_bitrate_kbps: 0,
                                target_fps: 0,
                            },
                        );
                    }
                }
            }
        }
    }

    fn start_connect(&mut self, target_id: PeerId) {
        let mode = if self.use_unattended_auth {
            AuthMode::Unattended
        } else {
            AuthMode::Attended
        };
        let pw = if self.remote_password_input.trim().is_empty() {
            None
        } else {
            Some(self.remote_password_input.trim().to_string())
        };
        self.connect_error = None;
        self.net
            .connect_viewer(target_id, mode, pw, SessionPermissions::default());
    }

    fn render_active_host_banner(&mut self, ctx: &egui::Context) {
        if self.active_host_sessions.is_empty() {
            return;
        }
        egui::TopBottomPanel::top("host_active_security_banner")
            .frame(
                egui::Frame::NONE
                    .fill(egui::Color32::from_rgb(135, 32, 32))
                    .inner_margin(egui::Margin::symmetric(12, 8)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!(
                            "ACTIVE REMOTE SESSION ({})",
                            self.active_host_sessions.len()
                        ))
                        .strong()
                        .color(egui::Color32::WHITE),
                    );
                    if let Some(first) = self.active_host_sessions.first() {
                        ui.label(
                            egui::RichText::new(format!(
                                "Peer: {} ({}) | {} | SAS {}",
                                first.peer_id, first.client_name, first.transport, first.session_sas
                            ))
                            .color(egui::Color32::from_rgb(255, 225, 225)),
                        )
                        .on_hover_text(format!("Peer Fingerprint: {}", first.fingerprint));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let btn = egui::Button::new(
                            egui::RichText::new("Disconnect Everyone")
                                .strong()
                                .color(egui::Color32::WHITE),
                        )
                        .fill(egui::Color32::from_rgb(200, 35, 35));
                        if ui.add(btn).clicked() {
                            self.net.disconnect_all_host_sessions();
                        }
                        if let Some(first) = self.active_host_sessions.first() {
                            let unread = self.host_chat_unread.get(&first.session_id).copied().unwrap_or(0);
                            let chat_lbl = if unread > 0 {
                                format!("Chat ({unread})")
                            } else {
                                "Chat".into()
                            };
                            if ui.button(chat_lbl).clicked() {
                                if self.open_host_chat == Some(first.session_id) {
                                    self.open_host_chat = None;
                                } else {
                                    self.open_host_chat = Some(first.session_id);
                                    self.host_chat_unread.insert(first.session_id, 0);
                                }
                            }
                        }
                    });
                });
            });
    }

    fn render_host_chat_window(&mut self, ctx: &egui::Context) {
        let Some(sid) = self.open_host_chat else {
            return;
        };
        let mut open = true;
        let mut send_text: Option<String> = None;
        egui::Window::new("Host Session Chat")
            .open(&mut open)
            .default_width(340.0)
            .default_height(320.0)
            .show(ctx, |ui| {
                let msgs = self.host_chats.get(&sid).map(|v| v.as_slice()).unwrap_or(&[]);
                egui::ScrollArea::vertical()
                    .max_height(220.0)
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        for m in msgs {
                            ui.horizontal_wrapped(|ui| {
                                ui.strong(format!("{}:", m.sender_name));
                                ui.label(&m.text);
                            });
                        }
                    });
                ui.separator();
                let draft = self.host_chat_drafts.entry(sid).or_default();
                ui.horizontal(|ui| {
                    let resp = ui.add(
                        egui::TextEdit::singleline(draft)
                            .hint_text("Type a message...")
                            .desired_width(230.0),
                    );
                    let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if (ui.button("Send").clicked() || enter) && !draft.trim().is_empty() {
                        send_text = Some(draft.trim().to_string());
                        draft.clear();
                    }
                });
            });
        if let Some(txt) = send_text {
            let chat = ChatMessage {
                id: self.host_next_chat_id,
                sender_name: self.config.device_name.clone(),
                text: txt,
                timestamp_ms: chrono::Utc::now().timestamp_millis() as u64,
            };
            self.host_next_chat_id += 1;
            self.host_chats.entry(sid).or_default().push(chat.clone());
            self.net.send_host_message(sid, SessionMessage::Chat(chat));
        }
        if !open {
            self.open_host_chat = None;
        }
    }

    fn render_consent_modals(&mut self, ctx: &egui::Context) {
        let Some(req) = self.pending_consents.first().cloned() else {
            return;
        };
        let mut accepted = false;
        let mut denied = false;
        egui::Window::new("Incoming Remote Connection")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_min_width(360.0);
                ui.label(
                    egui::RichText::new(format!("Peer ID: {}", req.peer_id))
                        .size(18.0)
                        .strong(),
                );
                ui.label(format!("Device: {}", req.client_name));
                ui.monospace(format!("Fingerprint: {}", req.fingerprint));
                ui.monospace(format!("Session Code (SAS): {}", req.session_sas));
                if req.otp_verified {
                    ui.colored_label(
                        egui::Color32::from_rgb(90, 210, 120),
                        "One-time password verified",
                    );
                } else {
                    ui.colored_label(
                        egui::Color32::from_rgb(245, 190, 80),
                        "No password verified (interactive request)",
                    );
                }
                ui.separator();
                ui.label(egui::RichText::new("Granted Permissions:").strong());
                let perms = self
                    .consent_permissions
                    .entry(req.session_id)
                    .or_insert(req.requested_permissions);
                ui.checkbox(&mut perms.allow_input, "Allow mouse and keyboard control");
                ui.checkbox(&mut perms.allow_clipboard, "Allow clipboard sync");
                ui.checkbox(&mut perms.allow_file_transfer, "Allow file transfer");
                ui.checkbox(&mut perms.allow_audio, "Allow audio streaming");

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let accept_btn = egui::Button::new(
                        egui::RichText::new("Accept").strong().color(egui::Color32::WHITE),
                    )
                    .fill(egui::Color32::from_rgb(35, 140, 75));
                    if ui.add_sized([165.0, 32.0], accept_btn).clicked() {
                        accepted = true;
                    }
                    let deny_btn = egui::Button::new(
                        egui::RichText::new("Deny").strong().color(egui::Color32::WHITE),
                    )
                    .fill(egui::Color32::from_rgb(175, 45, 45));
                    if ui.add_sized([165.0, 32.0], deny_btn).clicked() {
                        denied = true;
                    }
                });
            });

        if accepted {
            let perms = self
                .consent_permissions
                .remove(&req.session_id)
                .unwrap_or(req.requested_permissions);
            self.pending_consents.remove(0);
            self.net
                .respond_consent(req.session_id, ConsentDecision::Accept(perms));
        } else if denied {
            self.consent_permissions.remove(&req.session_id);
            self.pending_consents.remove(0);
            self.net.respond_consent(
                req.session_id,
                ConsentDecision::Deny("rejected by host user".into()),
            );
        }
    }

    fn render_settings_window(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            return;
        }
        let mut open = true;
        egui::Window::new("Settings")
            .open(&mut open)
            .resizable(false)
            .default_width(420.0)
            .show(ctx, |ui| {
                ui.heading("Network");
                ui.label("Rendezvous Relay WebSocket URL (ws:// or wss://):");
                ui.text_edit_singleline(&mut self.settings_relay_url);

                ui.horizontal(|ui| {
                    ui.label("Direct LAN TCP Port:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.settings_direct_port)
                            .desired_width(80.0),
                    );
                });

                ui.horizontal(|ui| {
                    ui.label("Device Name:");
                    ui.text_edit_singleline(&mut self.settings_device_name);
                });

                ui.separator();
                ui.heading("Security & Unattended Access");
                ui.checkbox(
                    &mut self.settings_require_otp,
                    "Require One-Time Password for attended connections",
                );
                ui.checkbox(
                    &mut self.settings_unattended_enabled,
                    "Enable unattended access with permanent password",
                );
                ui.horizontal(|ui| {
                    ui.label("Set Permanent Password:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.settings_new_password)
                            .password(true)
                            .hint_text("Leave blank to keep existing"),
                    );
                });

                ui.separator();
                ui.heading("Streaming");
                ui.horizontal(|ui| {
                    ui.label("Quality:");
                    egui::ComboBox::from_id_salt("quality_preset")
                        .selected_text(format!("{:?}", self.config.quality_preset))
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.config.quality_preset,
                                QualityPreset::Auto,
                                "Auto",
                            );
                            ui.selectable_value(
                                &mut self.config.quality_preset,
                                QualityPreset::High,
                                "High",
                            );
                            ui.selectable_value(
                                &mut self.config.quality_preset,
                                QualityPreset::Balanced,
                                "Balanced",
                            );
                            ui.selectable_value(
                                &mut self.config.quality_preset,
                                QualityPreset::LowBandwidth,
                                "LowBandwidth",
                            );
                        });
                });

                #[cfg(windows)]
                {
                    ui.separator();
                    ui.heading("Windows Unattended Service");
                    let need_refresh = self
                        .service_status_cache
                        .map(|(t, _, _)| t.elapsed() >= Duration::from_secs(2))
                        .unwrap_or(true);
                    if need_refresh {
                        let (inst, run) = is_service_installed_and_running();
                        self.service_status_cache = Some((Instant::now(), inst, run));
                    }
                    let (_, installed, running) = self
                        .service_status_cache
                        .unwrap_or((Instant::now(), false, false));
                    let st_txt = if installed && running {
                        "Status: Installed & Running (pre-login access active)"
                    } else if installed {
                        "Status: Installed (Stopped)"
                    } else {
                        "Status: Not Installed"
                    };
                    ui.label(st_txt);
                    ui.horizontal(|ui| {
                        if ui
                            .button("Install / Sync Service (Admin)")
                            .on_hover_text("Installs rdesk Windows service and copies your ID & password config")
                            .clicked()
                        {
                            let _ = save_config(&self.data_dir, &self.config);
                            match launch_elevated_service_action(true, &self.data_dir) {
                                Ok(()) => {
                                    self.service_status_cache = None;
                                    self.settings_status = Some(
                                        "Service installation triggered (accept UAC prompt).".into(),
                                    );
                                }
                                Err(e) => {
                                    self.settings_status = Some(format!("Service install error: {e}"));
                                }
                            }
                        }
                        if installed && ui.button("Uninstall Service (Admin)").clicked() {
                            match launch_elevated_service_action(false, &self.data_dir) {
                                Ok(()) => {
                                    self.service_status_cache = None;
                                    self.settings_status =
                                        Some("Service uninstall triggered.".into());
                                }
                                Err(e) => {
                                    self.settings_status =
                                        Some(format!("Service uninstall error: {e}"));
                                }
                            }
                        }
                    });
                }

                ui.separator();
                ui.heading("Updates");
                ui.checkbox(
                    &mut self.settings_check_updates,
                    "Automatically check for new DeskControl versions",
                );
                ui.label("Update Manifest URL:");
                ui.text_edit_singleline(&mut self.settings_update_url);
                ui.horizontal(|ui| {
                    let check_btn = ui.add_enabled(
                        !self.update_checking,
                        egui::Button::new(if self.update_checking {
                            "Checking..."
                        } else {
                            "Check for Updates"
                        }),
                    );
                    if check_btn.clicked() {
                        self.update_checking = true;
                        self.update_check_status = Some("Checking...".into());
                        let url = self.settings_update_url.trim().to_string();
                        let tx = self.update_tx.clone();
                        let ctx_up = ctx.clone();
                        self.rt.spawn(async move {
                            let res = check_for_updates(&url).await;
                            let _ = tx.send((true, res));
                            ctx_up.request_repaint();
                        });
                    }
                    if let Some(st) = &self.update_check_status {
                        ui.label(st);
                    }
                });

                if let Some(msg) = &self.settings_status {
                    ui.colored_label(egui::Color32::from_rgb(100, 220, 140), msg);
                }

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Save Settings").clicked() {
                        self.config.relay_url = self.settings_relay_url.trim().to_string();
                        if let Ok(port) = self.settings_direct_port.trim().parse::<u16>() {
                            self.config.direct_tcp_port = port;
                        }
                        if !self.settings_device_name.trim().is_empty() {
                            self.config.device_name = self.settings_device_name.trim().to_string();
                        }
                        self.config.require_otp_for_attended = self.settings_require_otp;
                        self.config.unattended_enabled = self.settings_unattended_enabled;
                        self.config.check_updates = self.settings_check_updates;
                        self.config.update_manifest_url =
                            self.settings_update_url.trim().to_string();

                        let mut err = None;
                        if !self.settings_new_password.is_empty() {
                            match hash_password(&self.settings_new_password) {
                                Ok(h) => {
                                    self.config.unattended_password_hash = Some(h);
                                    self.settings_new_password.clear();
                                }
                                Err(e) => {
                                    err = Some(format!("Password hash error: {e}"));
                                }
                            }
                        }
                        if let Some(e) = err {
                            self.settings_status = Some(e);
                        } else if let Err(e) = save_config(&self.data_dir, &self.config) {
                            self.settings_status = Some(format!("Save error: {e}"));
                        } else {
                            self.net.update_config(self.config.clone());
                            self.settings_status = Some("Saved.".into());
                        }
                    }
                    if ui.button("Close").clicked() {
                        self.show_settings = false;
                    }
                });
            });
        if !open {
            self.show_settings = false;
        }
    }

    fn render_release_notes_modal(&mut self, ctx: &egui::Context) {
        if !self.show_release_notes {
            return;
        }
        let Some(info) = self.update_available.clone() else {
            self.show_release_notes = false;
            return;
        };
        let mut open = true;
        egui::Window::new(format!("DeskControl v{} Available", info.version))
            .open(&mut open)
            .resizable(false)
            .default_width(440.0)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(
                    egui::RichText::new(format!(
                        "New version v{} (current v{})",
                        info.version, CURRENT_VERSION
                    ))
                    .strong(),
                );
                if let Some(pub_at) = &info.published_at {
                    ui.weak(format!("Published: {pub_at}"));
                }
                ui.add_space(6.0);
                egui::ScrollArea::vertical()
                    .max_height(200.0)
                    .show(ui, |ui| {
                        ui.label(&info.notes);
                    });
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let dl = egui::Button::new(
                        egui::RichText::new("Download Update")
                            .strong()
                            .color(egui::Color32::WHITE),
                    )
                    .fill(egui::Color32::from_rgb(37, 99, 235));
                    if ui.add(dl).clicked() {
                        let _ = webbrowser::open(&info.download_url);
                    }
                    if ui.button("Later").clicked() {
                        self.show_release_notes = false;
                    }
                });
            });
        if !open {
            self.show_release_notes = false;
        }
    }

    fn render_main_screen(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(egui::Color32::from_rgb(13, 17, 23))
                    .inner_margin(egui::Margin::symmetric(24, 20)),
            )
            .show(ctx, |ui| {
                ui.set_max_width(880.0);
                ui.horizontal(|ui| {
                    if let Some(logo) = &self.logo_texture {
                        ui.add(egui::Image::from_texture((logo.id(), egui::vec2(34.0, 34.0))));
                    }
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new("DeskControl")
                                    .size(22.0)
                                    .strong()
                                    .color(egui::Color32::WHITE),
                            );
                            ui.label(
                                egui::RichText::new(format!("v{CURRENT_VERSION}"))
                                    .small()
                                    .color(egui::Color32::from_rgb(139, 148, 158)),
                            );
                        });
                        match &self.relay_status {
                            RelayStatus::Online { observed_addr } => {
                                let tip = observed_addr
                                    .map(|a| format!("Connected via relay ({a})"))
                                    .unwrap_or_else(|| "Connected to relay".into());
                                ui.colored_label(
                                    egui::Color32::from_rgb(52, 211, 153),
                                    "● Ready for connections",
                                )
                                .on_hover_text(tip);
                            }
                            RelayStatus::Connecting => {
                                ui.colored_label(
                                    egui::Color32::from_rgb(251, 191, 36),
                                    "● Connecting to relay...",
                                );
                            }
                            RelayStatus::Disconnected => {
                                ui.colored_label(
                                    egui::Color32::from_rgb(248, 113, 113),
                                    "● Offline",
                                );
                            }
                            RelayStatus::Error(e) => {
                                ui.colored_label(
                                    egui::Color32::from_rgb(248, 113, 113),
                                    "● Relay Error (hover for details)",
                                )
                                .on_hover_text(e);
                            }
                        }
                    });

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Settings").clicked() {
                            self.settings_status = None;
                            self.show_settings = true;
                        }
                        if self.pending_reconnect.is_some()
                            && ui.button("Cancel Reconnect").clicked()
                        {
                            self.pending_reconnect = None;
                            self.connect_error = Some("Auto-reconnect cancelled.".into());
                        }
                    });
                });

                // Update suggestion banner when a new version is detected
                if !self.update_dismissed {
                    if let Some(info) = self.update_available.clone() {
                        ui.add_space(10.0);
                        egui::Frame::NONE
                            .fill(egui::Color32::from_rgb(23, 37, 68))
                            .stroke(egui::Stroke::new(
                                1.0,
                                egui::Color32::from_rgb(56, 189, 248),
                            ))
                            .corner_radius(egui::CornerRadius::same(10))
                            .inner_margin(egui::Margin::symmetric(14, 10))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "New version available: DeskControl v{} (current v{CURRENT_VERSION})",
                                            info.version
                                        ))
                                        .strong()
                                        .color(egui::Color32::from_rgb(224, 242, 254)),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui.button("Dismiss").clicked() {
                                                self.update_dismissed = true;
                                            }
                                            let dl_btn = egui::Button::new(
                                                egui::RichText::new("Download")
                                                    .strong()
                                                    .color(egui::Color32::WHITE),
                                            )
                                            .fill(egui::Color32::from_rgb(37, 99, 235));
                                            if ui.add(dl_btn).clicked() {
                                                let _ = webbrowser::open(&info.download_url);
                                            }
                                            if ui.button("What's New").clicked() {
                                                self.show_release_notes = true;
                                            }
                                        },
                                    );
                                });
                            });
                    }
                }

                ui.add_space(16.0);
                ui.columns(2, |cols| {
                    card_frame().show(&mut cols[0], |ui| {
                        ui.set_min_height(172.0);
                        ui.label(
                            egui::RichText::new("YOUR ID")
                                .small()
                                .strong()
                                .color(egui::Color32::from_rgb(139, 148, 158)),
                        );
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            let id_text = self.identity.peer_id.to_string();
                            ui.label(
                                egui::RichText::new(&id_text)
                                    .size(28.0)
                                    .strong()
                                    .monospace()
                                    .color(egui::Color32::from_rgb(96, 165, 250)),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    let copied_id = self
                                        .copied_feedback
                                        .as_ref()
                                        .map(|(k, t)| {
                                            k == "id" && t.elapsed() < Duration::from_secs(2)
                                        })
                                        .unwrap_or(false);
                                    if ui
                                        .button(if copied_id { "Copied" } else { "Copy" })
                                        .clicked()
                                    {
                                        ui.ctx().copy_text(self.identity.peer_id.compact());
                                        self.copied_feedback =
                                            Some(("id".into(), Instant::now()));
                                    }
                                },
                            );
                        });
                        ui.label(
                            egui::RichText::new(format!(
                                "Fingerprint: {}",
                                self.identity.fingerprint()
                            ))
                            .small()
                            .monospace()
                            .color(egui::Color32::from_rgb(139, 148, 158)),
                        );

                        ui.add_space(12.0);
                        ui.separator();
                        ui.add_space(8.0);
                        ui.label(
                            egui::RichText::new("ONE-TIME PASSWORD")
                                .small()
                                .strong()
                                .color(egui::Color32::from_rgb(139, 148, 158)),
                        );
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            let display = if self.show_otp {
                                self.otp.clone()
                            } else {
                                "••••••••".to_string()
                            };
                            ui.label(
                                egui::RichText::new(display)
                                    .size(19.0)
                                    .strong()
                                    .monospace()
                                    .color(egui::Color32::WHITE),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .button(if self.show_otp { "Hide" } else { "Show" })
                                        .clicked()
                                    {
                                        self.show_otp = !self.show_otp;
                                    }
                                    let copied_otp = self
                                        .copied_feedback
                                        .as_ref()
                                        .map(|(k, t)| {
                                            k == "otp" && t.elapsed() < Duration::from_secs(2)
                                        })
                                        .unwrap_or(false);
                                    if ui
                                        .button(if copied_otp { "Copied" } else { "Copy" })
                                        .clicked()
                                    {
                                        ui.ctx().copy_text(self.otp.clone());
                                        self.copied_feedback =
                                            Some(("otp".into(), Instant::now()));
                                    }
                                    if ui.button("Refresh").clicked() {
                                        self.otp = generate_otp();
                                        self.net.refresh_otp(self.otp.clone());
                                    }
                                },
                            );
                        });
                    });

                    card_frame().show(&mut cols[1], |ui| {
                        ui.set_min_height(172.0);
                        ui.label(
                            egui::RichText::new("REMOTE ID")
                                .small()
                                .strong()
                                .color(egui::Color32::from_rgb(139, 148, 158)),
                        );
                        ui.add_space(4.0);
                        let resp = ui.add_sized(
                            [ui.available_width(), 34.0],
                            egui::TextEdit::singleline(&mut self.remote_id_input)
                                .hint_text("123 456 789")
                                .font(egui::FontId::new(18.0, egui::FontFamily::Monospace)),
                        );
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            ui.add_sized(
                                [(ui.available_width() - 115.0).max(120.0), 30.0],
                                egui::TextEdit::singleline(&mut self.remote_password_input)
                                    .password(true)
                                    .hint_text("Password (OTP or unattended)"),
                            );
                            ui.checkbox(&mut self.use_unattended_auth, "Unattended");
                        });
                        ui.add_space(14.0);
                        let enter_pressed =
                            resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        let connect_btn = egui::Button::new(
                            egui::RichText::new("Connect")
                                .size(15.0)
                                .strong()
                                .color(egui::Color32::WHITE),
                        )
                        .fill(egui::Color32::from_rgb(37, 99, 235));
                        let connect_clicked = ui
                            .add_sized([ui.available_width(), 36.0], connect_btn)
                            .clicked();
                        if connect_clicked || enter_pressed {
                            match self.remote_id_input.parse::<PeerId>() {
                                Ok(pid) => self.start_connect(pid),
                                Err(_) => {
                                    self.connect_error = Some(
                                        "Enter a valid 9-digit Remote ID (100000000 - 999999999)"
                                            .into(),
                                    );
                                }
                            }
                        }
                        if let Some(err) = &self.connect_error {
                            ui.add_space(4.0);
                            ui.colored_label(egui::Color32::from_rgb(248, 113, 113), err);
                        }
                    });
                });

                ui.add_space(18.0);
                ui.label(
                    egui::RichText::new("RECENT CONNECTIONS")
                        .small()
                        .strong()
                        .color(egui::Color32::from_rgb(139, 148, 158)),
                );
                ui.add_space(6.0);

                if self.config.recent_peers.is_empty() {
                    card_frame().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.weak("No recent connections yet. Enter a Remote ID above to start a session.");
                    });
                } else {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        let mut connect_to: Option<PeerId> = None;
                        let mut toggle_fav: Option<PeerId> = None;
                        let mut save_alias: Option<(PeerId, String)> = None;
                        let mut remove_id: Option<PeerId> = None;

                        for peer in &self.config.recent_peers {
                            egui::Frame::NONE
                                .fill(egui::Color32::from_rgb(22, 27, 34))
                                .stroke(egui::Stroke::new(
                                    1.0,
                                    egui::Color32::from_rgb(38, 48, 66),
                                ))
                                .corner_radius(egui::CornerRadius::same(10))
                                .inner_margin(egui::Margin::symmetric(14, 10))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        let star = if peer.favorite { "★" } else { "☆" };
                                        let star_color = if peer.favorite {
                                            egui::Color32::from_rgb(251, 191, 36)
                                        } else {
                                            egui::Color32::from_rgb(139, 148, 158)
                                        };
                                        if ui
                                            .button(egui::RichText::new(star).color(star_color))
                                            .clicked()
                                        {
                                            toggle_fav = Some(peer.peer_id);
                                        }
                                        if self.editing_alias_for == Some(peer.peer_id) {
                                            ui.add(
                                                egui::TextEdit::singleline(&mut self.alias_draft)
                                                    .desired_width(180.0),
                                            );
                                            if ui.button("Save").clicked() {
                                                save_alias =
                                                    Some((peer.peer_id, self.alias_draft.clone()));
                                            }
                                            if ui.button("Cancel").clicked() {
                                                self.editing_alias_for = None;
                                            }
                                        } else {
                                            ui.vertical(|ui| {
                                                ui.strong(&peer.alias);
                                                let fp = peer
                                                    .fingerprint
                                                    .as_deref()
                                                    .unwrap_or("unverified");
                                                ui.label(
                                                    egui::RichText::new(format!(
                                                        "{}  ·  FP: {}",
                                                        peer.peer_id, fp
                                                    ))
                                                    .small()
                                                    .monospace()
                                                    .color(egui::Color32::from_rgb(139, 148, 158)),
                                                );
                                            });
                                        }
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if ui.button("Remove").clicked() {
                                                    remove_id = Some(peer.peer_id);
                                                }
                                                if ui.button("Rename").clicked() {
                                                    self.editing_alias_for = Some(peer.peer_id);
                                                    self.alias_draft = peer.alias.clone();
                                                }
                                                let cbtn = egui::Button::new(
                                                    egui::RichText::new("Connect")
                                                        .color(egui::Color32::WHITE),
                                                )
                                                .fill(egui::Color32::from_rgb(37, 99, 235));
                                                if ui.add(cbtn).clicked() {
                                                    connect_to = Some(peer.peer_id);
                                                }
                                            },
                                        );
                                    });
                                });
                            ui.add_space(6.0);
                        }

                    if let Some(pid) = toggle_fav {
                        if let Some(p) = self
                            .config
                            .recent_peers
                            .iter_mut()
                            .find(|p| p.peer_id == pid)
                        {
                            p.favorite = !p.favorite;
                        }
                        let _ = save_config(&self.data_dir, &self.config);
                    }
                    if let Some((pid, alias)) = save_alias {
                        if let Some(p) = self
                            .config
                            .recent_peers
                            .iter_mut()
                            .find(|p| p.peer_id == pid)
                        {
                            if !alias.trim().is_empty() {
                                p.alias = alias.trim().to_string();
                            }
                        }
                        self.editing_alias_for = None;
                        let _ = save_config(&self.data_dir, &self.config);
                    }
                    if let Some(pid) = remove_id {
                        self.config.recent_peers.retain(|p| p.peer_id != pid);
                        let _ = save_config(&self.data_dir, &self.config);
                    }
                    if let Some(pid) = connect_to {
                        self.remote_id_input = pid.to_string();
                        self.start_connect(pid);
                    }
                });
            }
        });
    }

    fn render_viewer_session(&mut self, ctx: &egui::Context) {
        let Some(vs) = &mut self.viewer_session else {
            return;
        };

        // Periodic RTT ping
        if vs.connected && vs.last_ping_sent.elapsed() >= Duration::from_secs(2) {
            if let Some(sid) = vs.session_id {
                let ts_ms = chrono::Utc::now().timestamp_millis() as u64;
                self.net
                    .send_viewer_message(sid, SessionMessage::Ping { ts_ms });
                vs.last_ping_sent = Instant::now();
            }
        }

        // Reveal slim auto-hiding toolbar when cursor enters top 44px strip
        if let Some(pos) = ctx.input(|i| i.pointer.hover_pos()) {
            if pos.y <= 44.0 {
                vs.last_top_hover = Instant::now();
            }
        }
        let show_toolbar = !vs.connected
            || vs.toolbar_pinned
            || vs.last_top_hover.elapsed() < Duration::from_millis(2500);

        let mut disconnect_clicked = false;
        let mut selected_monitor_change: Option<u32> = None;

        if show_toolbar {
            egui::TopBottomPanel::top("viewer_session_toolbar")
                .frame(
                    egui::Frame::NONE
                        .fill(egui::Color32::from_rgba_unmultiplied(22, 26, 34, 238))
                        .inner_margin(egui::Margin::symmetric(10, 6)),
                )
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        let label = if vs.host_name.is_empty() {
                            format!("{}", vs.target_id)
                        } else {
                            format!("{} ({})", vs.host_name, vs.target_id)
                        };
                        ui.strong(label);

                        // Quality indicator
                        let q_color = match (vs.rtt_ms, vs.current_fps) {
                            (Some(rtt), fps) if rtt < 80 && fps >= 15.0 => {
                                egui::Color32::from_rgb(80, 220, 120)
                            }
                            (Some(rtt), fps) if rtt < 180 && fps >= 6.0 => {
                                egui::Color32::from_rgb(240, 195, 75)
                            }
                            _ if vs.connected => egui::Color32::from_rgb(235, 95, 95),
                            _ => egui::Color32::GRAY,
                        };
                        let rtt_str = vs
                            .rtt_ms
                            .map(|r| format!("{r}ms"))
                            .unwrap_or_else(|| "--".into());
                        let trans_str = vs
                            .transport
                            .map(|t| t.to_string())
                            .unwrap_or_else(|| "Connecting".into());
                        ui.colored_label(
                            q_color,
                            format!(
                                "● {} | {:.0} fps | {} kbps | {}",
                                rtt_str, vs.current_fps, vs.current_kbps, trans_str
                            ),
                        );

                        if let Some(peer) = &vs.peer {
                            ui.monospace(format!("SAS {}", peer.session_sas))
                                .on_hover_text(format!("Identity Fingerprint: {}", peer.fingerprint));
                        }

                        if !vs.monitors.is_empty() {
                            let cur_label = vs
                                .monitors
                                .iter()
                                .find(|m| m.index == vs.active_monitor)
                                .map(|m| format!("Mon {} ({}x{})", m.index + 1, m.width, m.height))
                                .unwrap_or_else(|| format!("Mon {}", vs.active_monitor + 1));
                            egui::ComboBox::from_id_salt("monitor_select")
                                .selected_text(cur_label)
                                .show_ui(ui, |ui| {
                                    for m in &vs.monitors {
                                        let txt = format!(
                                            "Monitor {} ({}x{})",
                                            m.index + 1,
                                            m.width,
                                            m.height
                                        );
                                        if ui
                                            .selectable_label(vs.active_monitor == m.index, txt)
                                            .clicked()
                                        {
                                            selected_monitor_change = Some(m.index);
                                        }
                                    }
                                });
                        }

                        if ui.checkbox(&mut vs.view_only, "View-Only").changed() {
                            if vs.view_only {
                                vs.prev_ctrl = false;
                                vs.prev_alt = false;
                                vs.prev_shift = false;
                                vs.sticky_win = false;
                                vs.mouse_buttons_down = 0;
                                if let Some(sid) = vs.session_id {
                                    self.net.send_viewer_message(
                                        sid,
                                        SessionMessage::Input(InputEvent::ReleaseAllModifiers),
                                    );
                                }
                            }
                        }
                        if !vs.view_only && vs.permissions.allow_input && vs.connected {
                            if ui.button("Win").on_hover_text("Send Windows key").clicked() {
                                if let Some(sid) = vs.session_id {
                                    self.net.send_viewer_message(
                                        sid,
                                        SessionMessage::Input(InputEvent::Key {
                                            vk: 0x5B,
                                            scan_code: 0,
                                            extended: true,
                                            pressed: true,
                                        }),
                                    );
                                    self.net.send_viewer_message(
                                        sid,
                                        SessionMessage::Input(InputEvent::Key {
                                            vk: 0x5B,
                                            scan_code: 0,
                                            extended: true,
                                            pressed: false,
                                        }),
                                    );
                                }
                            }
                            ui.toggle_value(&mut vs.sticky_win, "Win+")
                                .on_hover_text("Hold Win for next key (e.g. Win+R, Win+Space)");
                            if ui
                                .button("Ctrl+Alt+Del")
                                .on_hover_text("Request Secure Attention Sequence (requires service/SAS policy)")
                                .clicked()
                            {
                                if let Some(sid) = vs.session_id {
                                    self.net
                                        .send_viewer_message(sid, SessionMessage::SendCtrlAltDel);
                                }
                            }
                        }
                        ui.checkbox(&mut vs.toolbar_pinned, "Pin");
                        if vs.connected && vs.permissions.allow_file_transfer {
                            ui.toggle_value(&mut vs.show_file_manager, "Files");
                        }
                        if vs.connected && vs.permissions.allow_audio {
                            if ui.toggle_value(&mut vs.audio_enabled, "Audio").changed() {
                                if vs.audio_enabled {
                                    vs.audio_player = Some(ViewerAudioPlayer::start());
                                } else {
                                    vs.audio_player = None;
                                }
                                if let Some(sid) = vs.session_id {
                                    self.net.send_viewer_message(
                                        sid,
                                        SessionMessage::AudioToggle {
                                            enabled: vs.audio_enabled,
                                        },
                                    );
                                }
                            }
                        }
                        if vs.connected {
                            ui.menu_button("Actions", |ui| {
                                if ui
                                    .checkbox(&mut vs.block_remote_input, "Block Remote User Input")
                                    .changed()
                                {
                                    if let Some(sid) = vs.session_id {
                                        self.net.send_viewer_message(
                                            sid,
                                            SessionMessage::SetBlockRemoteInput(
                                                vs.block_remote_input,
                                            ),
                                        );
                                    }
                                }
                                if ui
                                    .checkbox(&mut vs.blank_remote_screen, "Blank Remote Screen")
                                    .changed()
                                {
                                    if let Some(sid) = vs.session_id {
                                        self.net.send_viewer_message(
                                            sid,
                                            SessionMessage::SetBlankScreen(vs.blank_remote_screen),
                                        );
                                    }
                                }
                                if ui.button("Lock Remote PC").clicked() {
                                    if let Some(sid) = vs.session_id {
                                        self.net
                                            .send_viewer_message(sid, SessionMessage::LockHostScreen);
                                    }
                                    ui.close_menu();
                                }
                                if ui.button("Reboot & Reconnect").clicked() {
                                    if let Some(sid) = vs.session_id {
                                        let mode = if self.use_unattended_auth {
                                            AuthMode::Unattended
                                        } else {
                                            AuthMode::Attended
                                        };
                                        let pw = if self.remote_password_input.trim().is_empty() {
                                            None
                                        } else {
                                            Some(self.remote_password_input.trim().to_string())
                                        };
                                        self.pending_reconnect = Some(PendingReconnect {
                                            target_id: vs.target_id,
                                            mode,
                                            password: pw,
                                            started_at: Instant::now(),
                                            next_attempt_at: Instant::now() + Duration::from_secs(10),
                                        });
                                        self.net.send_viewer_message(
                                            sid,
                                            SessionMessage::RebootAndReconnect,
                                        );
                                    }
                                    ui.close_menu();
                                }
                            });
                        }
                        if vs.connected {
                            let chat_lbl = if vs.chat_unread > 0 {
                                format!("Chat ({})", vs.chat_unread)
                            } else {
                                "Chat".into()
                            };
                            if ui.toggle_value(&mut vs.show_chat, chat_lbl).clicked() && vs.show_chat {
                                vs.chat_unread = 0;
                            }
                        }

                        ui.with_layout(
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                if ui
                                    .add(
                                        egui::Button::new("Disconnect")
                                            .fill(egui::Color32::from_rgb(175, 45, 45)),
                                    )
                                    .clicked()
                                {
                                    disconnect_clicked = true;
                                }
                            },
                        );
                    });
                });
        }

        if let Some(new_mon) = selected_monitor_change {
            if vs.active_monitor != new_mon {
                vs.active_monitor = new_mon;
                if let Some(sid) = vs.session_id {
                    self.net
                        .send_viewer_message(sid, SessionMessage::SelectMonitor { monitor_index: new_mon });
                }
            }
        }

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(egui::Color32::from_rgb(10, 12, 16)))
            .show(ctx, |ui| {
                if let (Some(tex), Some([fw, fh])) = (&vs.screen_texture, vs.frame_size) {
                    let avail = ui.available_size();
                    let scale = (avail.x / fw as f32).min(avail.y / fh as f32).max(0.01);
                    let draw_size = egui::vec2(fw as f32 * scale, fh as f32 * scale);
                    let pad_x = ((avail.x - draw_size.x) * 0.5).max(0.0);
                    let pad_y = ((avail.y - draw_size.y) * 0.5).max(0.0);
                    let top_left = ui.min_rect().min + egui::vec2(pad_x, pad_y);
                    let rect = egui::Rect::from_min_size(top_left, draw_size);
                    let canvas_resp = ui.allocate_rect(rect, egui::Sense::click_and_drag());
                    ui.painter().image(
                        tex.id(),
                        rect,
                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        egui::Color32::WHITE,
                    );

                    if canvas_resp.clicked() || canvas_resp.drag_started() || canvas_resp.secondary_clicked() {
                        canvas_resp.request_focus();
                    }

                    let allow_remote_ctrl = vs.connected && !vs.view_only && vs.permissions.allow_input;
                    if allow_remote_ctrl && canvas_resp.has_focus() {
                        ui.memory_mut(|m| {
                            m.set_focus_lock_filter(
                                canvas_resp.id,
                                egui::EventFilter {
                                    tab: true,
                                    horizontal_arrows: true,
                                    vertical_arrows: true,
                                    escape: true,
                                },
                            );
                        });
                    }

                    if allow_remote_ctrl {
                        if let Some(sid) = vs.session_id {
                            let events = ctx.input(|i| i.events.clone());
                            let mods = ctx.input(|i| i.modifiers);
                            let focused = ctx.input(|i| i.focused);

                            if !focused && (vs.prev_ctrl || vs.prev_alt || vs.prev_shift) {
                                vs.prev_ctrl = false;
                                vs.prev_alt = false;
                                vs.prev_shift = false;
                                self.net.send_viewer_message(
                                    sid,
                                    SessionMessage::Input(InputEvent::ReleaseAllModifiers),
                                );
                            }

                            // Sync Ctrl/Alt/Shift transitions before key events
                            let sync_mod = |prev: &mut bool, cur: bool, vk: u16| {
                                if *prev != cur {
                                    *prev = cur;
                                    self.net.send_viewer_message(
                                        sid,
                                        SessionMessage::Input(InputEvent::Key {
                                            vk,
                                            scan_code: 0,
                                            extended: false,
                                            pressed: cur,
                                        }),
                                    );
                                }
                            };
                            sync_mod(&mut vs.prev_ctrl, mods.ctrl, 0x11);
                            sync_mod(&mut vs.prev_alt, mods.alt, 0x12);
                            sync_mod(&mut vs.prev_shift, mods.shift, 0x10);

                            let norm_in_rect = |pos: egui::Pos2| -> [f32; 2] {
                                [
                                    ((pos.x - rect.min.x) / rect.width().max(1.0)).clamp(0.0, 1.0),
                                    ((pos.y - rect.min.y) / rect.height().max(1.0)).clamp(0.0, 1.0),
                                ]
                            };

                            for ev in events {
                                match ev {
                                    egui::Event::PointerMoved(pos) => {
                                        if rect.contains(pos)
                                            && vs.last_mouse_sent.elapsed() >= Duration::from_millis(8)
                                        {
                                            let [xn, yn] = norm_in_rect(pos);
                                            let moved_enough = vs
                                                .last_mouse_pos
                                                .map(|[px, py]| {
                                                    (px - xn).abs() > 0.0004 || (py - yn).abs() > 0.0004
                                                })
                                                .unwrap_or(true);
                                            if moved_enough {
                                                vs.last_mouse_pos = Some([xn, yn]);
                                                vs.last_mouse_sent = Instant::now();
                                                self.net.send_viewer_message(
                                                    sid,
                                                    SessionMessage::Input(InputEvent::MouseMove {
                                                        x_norm: xn,
                                                        y_norm: yn,
                                                        monitor_index: vs.active_monitor,
                                                    }),
                                                );
                                            }
                                        }
                                    }
                                    egui::Event::PointerButton {
                                        pos,
                                        button,
                                        pressed,
                                        ..
                                    } => {
                                        let btn_bit = match button {
                                            egui::PointerButton::Primary => 1u8 << 0,
                                            egui::PointerButton::Secondary => 1u8 << 1,
                                            egui::PointerButton::Middle => 1u8 << 2,
                                            egui::PointerButton::Extra1 => 1u8 << 3,
                                            egui::PointerButton::Extra2 => 1u8 << 4,
                                        };
                                        let should_send = if pressed {
                                            if rect.contains(pos) {
                                                vs.mouse_buttons_down |= btn_bit;
                                                true
                                            } else {
                                                false
                                            }
                                        } else if (vs.mouse_buttons_down & btn_bit) != 0 {
                                            vs.mouse_buttons_down &= !btn_bit;
                                            true
                                        } else {
                                            false
                                        };
                                        if should_send {
                                            let [xn, yn] = norm_in_rect(pos);
                                            let kind = match button {
                                                egui::PointerButton::Primary => MouseButtonKind::Left,
                                                egui::PointerButton::Secondary => MouseButtonKind::Right,
                                                egui::PointerButton::Middle => MouseButtonKind::Middle,
                                                egui::PointerButton::Extra1 => MouseButtonKind::X1,
                                                egui::PointerButton::Extra2 => MouseButtonKind::X2,
                                            };
                                            self.net.send_viewer_message(
                                                sid,
                                                SessionMessage::Input(InputEvent::MouseButton {
                                                    button: kind,
                                                    pressed,
                                                    x_norm: xn,
                                                    y_norm: yn,
                                                    monitor_index: vs.active_monitor,
                                                }),
                                            );
                                        }
                                    }
                                    egui::Event::MouseWheel { unit, delta, .. } => {
                                        if canvas_resp.hovered() {
                                            let scale_w = match unit {
                                                egui::MouseWheelUnit::Line => 120.0,
                                                egui::MouseWheelUnit::Page => 360.0,
                                                egui::MouseWheelUnit::Point => 2.5,
                                            };
                                            let dx = (delta.x * scale_w).round() as i32;
                                            let dy = (delta.y * scale_w).round() as i32;
                                            if dx != 0 || dy != 0 {
                                                self.net.send_viewer_message(
                                                    sid,
                                                    SessionMessage::Input(InputEvent::MouseWheel {
                                                        delta_x: dx,
                                                        delta_y: dy,
                                                    }),
                                                );
                                            }
                                        }
                                    }
                                    egui::Event::Copy => {
                                        if canvas_resp.has_focus() {
                                            self.net.send_viewer_message(
                                                sid,
                                                SessionMessage::Input(InputEvent::Key {
                                                    vk: 0x43,
                                                    scan_code: 0,
                                                    extended: false,
                                                    pressed: true,
                                                }),
                                            );
                                        }
                                    }
                                    egui::Event::Cut => {
                                        if canvas_resp.has_focus() {
                                            self.net.send_viewer_message(
                                                sid,
                                                SessionMessage::Input(InputEvent::Key {
                                                    vk: 0x58,
                                                    scan_code: 0,
                                                    extended: false,
                                                    pressed: true,
                                                }),
                                            );
                                        }
                                    }
                                    egui::Event::Paste(_) => {
                                        if canvas_resp.has_focus() {
                                            self.net.send_viewer_message(
                                                sid,
                                                SessionMessage::Input(InputEvent::Key {
                                                    vk: 0x56,
                                                    scan_code: 0,
                                                    extended: false,
                                                    pressed: true,
                                                }),
                                            );
                                        }
                                    }
                                    egui::Event::Key {
                                        key,
                                        pressed,
                                        modifiers,
                                        ..
                                    } => {
                                        if canvas_resp.has_focus() {
                                            let shortcut_held =
                                                modifiers.ctrl || modifiers.alt || vs.sticky_win;
                                            if shortcut_held || is_non_text_key(key) {
                                                if let Some((vk, extended)) = egui_key_to_vk(key) {
                                                    if vs.sticky_win && pressed {
                                                        self.net.send_viewer_message(
                                                            sid,
                                                            SessionMessage::Input(InputEvent::Key {
                                                                vk: 0x5B,
                                                                scan_code: 0,
                                                                extended: true,
                                                                pressed: true,
                                                            }),
                                                        );
                                                        self.net.send_viewer_message(
                                                            sid,
                                                            SessionMessage::Input(InputEvent::Key {
                                                                vk,
                                                                scan_code: 0,
                                                                extended,
                                                                pressed: true,
                                                            }),
                                                        );
                                                        self.net.send_viewer_message(
                                                            sid,
                                                            SessionMessage::Input(InputEvent::Key {
                                                                vk,
                                                                scan_code: 0,
                                                                extended,
                                                                pressed: false,
                                                            }),
                                                        );
                                                        self.net.send_viewer_message(
                                                            sid,
                                                            SessionMessage::Input(InputEvent::Key {
                                                                vk: 0x5B,
                                                                scan_code: 0,
                                                                extended: true,
                                                                pressed: false,
                                                            }),
                                                        );
                                                        vs.sticky_win = false;
                                                    } else {
                                                        self.net.send_viewer_message(
                                                            sid,
                                                            SessionMessage::Input(InputEvent::Key {
                                                                vk,
                                                                scan_code: 0,
                                                                extended,
                                                                pressed,
                                                            }),
                                                        );
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    egui::Event::Text(txt) => {
                                        if canvas_resp.has_focus()
                                            && !mods.ctrl
                                            && !mods.alt
                                            && !vs.sticky_win
                                        {
                                            let clean = filter_printable_text(&txt);
                                            if !clean.is_empty() {
                                                self.net.send_viewer_message(
                                                    sid,
                                                    SessionMessage::Input(InputEvent::UnicodeText {
                                                        text: clean,
                                                    }),
                                                );
                                            }
                                        }
                                    }
                                    egui::Event::WindowFocused(false) => {
                                        vs.prev_ctrl = false;
                                        vs.prev_alt = false;
                                        vs.prev_shift = false;
                                        self.net.send_viewer_message(
                                            sid,
                                            SessionMessage::Input(InputEvent::ReleaseAllModifiers),
                                        );
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                } else {
                    ui.centered_and_justified(|ui| {
                        ui.vertical_centered(|ui| {
                            ui.add_space(60.0);
                            ui.heading(
                                egui::RichText::new(&vs.status_text)
                                    .size(20.0)
                                    .color(egui::Color32::WHITE),
                            );
                            if let Some(peer) = &vs.peer {
                                ui.add_space(8.0);
                                ui.monospace(format!(
                                    "E2E Verified | Peer FP: {} | SAS: {}",
                                    peer.fingerprint, peer.session_sas
                                ));
                            }
                        });
                    });
                }

                // Subtle edge hint when toolbar is auto-hidden
                if !show_toolbar {
                    let rect = egui::Rect::from_min_size(
                        egui::pos2(ui.max_rect().center().x - 60.0, ui.min_rect().top()),
                        egui::vec2(120.0, 6.0),
                    );
                    ui.painter().rect_filled(
                        rect,
                        3.0,
                        egui::Color32::from_rgba_unmultiplied(180, 195, 220, 90),
                    );
                }

                // Drag-and-drop hover overlay
                let hovering_files = ctx.input(|i| !i.raw.hovered_files.is_empty());
                if hovering_files && vs.connected && vs.permissions.allow_file_transfer {
                    let r = ui.max_rect();
                    ui.painter().rect_filled(
                        r,
                        0.0,
                        egui::Color32::from_rgba_unmultiplied(20, 60, 110, 140),
                    );
                    ui.painter().text(
                        r.center(),
                        egui::Align2::CENTER_CENTER,
                        "Drop files here to upload to remote PC",
                        egui::FontId::proportional(22.0),
                        egui::Color32::WHITE,
                    );
                }
            });

        // Handle dropped files anywhere on active session window
        if vs.connected && vs.permissions.allow_file_transfer {
            let dropped = ctx.input(|i| i.raw.dropped_files.clone());
            if !dropped.is_empty() {
                if let Some(sid) = vs.session_id {
                    for df in dropped {
                        if let Some(local_path) = df.path {
                            if local_path.is_file() {
                                let name = local_path
                                    .file_name()
                                    .map(|s| s.to_string_lossy().to_string())
                                    .unwrap_or_else(|| "file.bin".into());
                                let remote_target = if vs.remote_dir.is_empty() {
                                    sanitize_filename(&name)
                                } else {
                                    PathBuf::from(&vs.remote_dir)
                                        .join(sanitize_filename(&name))
                                        .to_string_lossy()
                                        .to_string()
                                };
                                self.net
                                    .upload_viewer_file(sid, local_path, remote_target);
                                vs.show_file_manager = true;
                            }
                        }
                    }
                }
            }
        }

        // Two-pane File Manager window
        if vs.show_file_manager && vs.connected {
            let mut open = true;
            let sid_opt = vs.session_id;
            let net = self.net.clone();
            egui::Window::new("File Transfer")
                .open(&mut open)
                .default_width(740.0)
                .default_height(480.0)
                .show(ctx, |ui| {
                    ui.columns(2, |cols| {
                        // Left Pane: Local
                        cols[0].group(|ui| {
                            ui.strong("Local PC");
                            ui.horizontal(|ui| {
                                if ui.button("Drives").clicked() {
                                    let (d, e, _) = list_directory(None);
                                    vs.local_dir = d;
                                    vs.local_entries = e;
                                    vs.local_selected = None;
                                }
                                if ui.button("Downloads").clicked() {
                                    let dl = default_download_dir().to_string_lossy().to_string();
                                    let (d, e, _) = list_directory(Some(&dl));
                                    vs.local_dir = d;
                                    vs.local_entries = e;
                                    vs.local_selected = None;
                                }
                                if ui.button("Up").clicked() {
                                    if let Some(p) = parent_directory(&vs.local_dir) {
                                        let (d, e, _) = list_directory(Some(&p));
                                        vs.local_dir = d;
                                        vs.local_entries = e;
                                        vs.local_selected = None;
                                    }
                                }
                                if ui.button("Refresh").clicked() {
                                    let (d, e, _) = list_directory(Some(&vs.local_dir));
                                    vs.local_dir = d;
                                    vs.local_entries = e;
                                }
                            });
                            ui.monospace(if vs.local_dir.is_empty() {
                                "Computer / Drives"
                            } else {
                                &vs.local_dir
                            });
                            let mut open_dir: Option<String> = None;
                            egui::ScrollArea::vertical()
                                .id_salt("local_files_scroll")
                                .max_height(220.0)
                                .show(ui, |ui| {
                                    for (idx, ent) in vs.local_entries.iter().enumerate() {
                                        let prefix = if ent.is_dir { "[DIR]" } else { "     " };
                                        let size_str = if ent.is_dir {
                                            String::new()
                                        } else {
                                            format_size(ent.size)
                                        };
                                        let lbl = format!("{prefix} {}  {size_str}", ent.name);
                                        let sel = vs.local_selected == Some(idx);
                                        let resp = ui.selectable_label(sel, lbl);
                                        if resp.clicked() {
                                            vs.local_selected = Some(idx);
                                        }
                                        if resp.double_clicked() && ent.is_dir {
                                            open_dir = Some(ent.full_path.clone());
                                        }
                                    }
                                });
                            if let Some(d_path) = open_dir {
                                let (d, e, _) = list_directory(Some(&d_path));
                                vs.local_dir = d;
                                vs.local_entries = e;
                                vs.local_selected = None;
                            }
                            let can_upload = vs
                                .local_selected
                                .and_then(|i| vs.local_entries.get(i))
                                .map(|e| !e.is_dir)
                                .unwrap_or(false);
                            if ui
                                .add_enabled(can_upload, egui::Button::new("Upload ->"))
                                .clicked()
                            {
                                if let (Some(sid), Some(idx)) = (sid_opt, vs.local_selected) {
                                    if let Some(ent) = vs.local_entries.get(idx) {
                                        let remote_target = if vs.remote_dir.is_empty() {
                                            sanitize_filename(&ent.name)
                                        } else {
                                            PathBuf::from(&vs.remote_dir)
                                                .join(sanitize_filename(&ent.name))
                                                .to_string_lossy()
                                                .to_string()
                                        };
                                        net.upload_viewer_file(
                                            sid,
                                            PathBuf::from(&ent.full_path),
                                            remote_target,
                                        );
                                    }
                                }
                            }
                        });

                        // Right Pane: Remote
                        cols[1].group(|ui| {
                            ui.strong("Remote PC");
                            ui.horizontal(|ui| {
                                if ui.button("Drives").clicked() {
                                    if let Some(sid) = sid_opt {
                                        let rid = vs.next_list_req_id;
                                        vs.next_list_req_id += 1;
                                        net.send_viewer_message(
                                            sid,
                                            SessionMessage::File(FileMessage::ListDirRequest {
                                                req_id: rid,
                                                path: None,
                                            }),
                                        );
                                    }
                                }
                                if ui.button("Up").clicked() {
                                    if let (Some(sid), Some(p)) =
                                        (sid_opt, parent_directory(&vs.remote_dir))
                                    {
                                        let rid = vs.next_list_req_id;
                                        vs.next_list_req_id += 1;
                                        let path_opt = if p.is_empty() { None } else { Some(p) };
                                        net.send_viewer_message(
                                            sid,
                                            SessionMessage::File(FileMessage::ListDirRequest {
                                                req_id: rid,
                                                path: path_opt,
                                            }),
                                        );
                                    }
                                }
                                if ui.button("Refresh").clicked() {
                                    if let Some(sid) = sid_opt {
                                        let rid = vs.next_list_req_id;
                                        vs.next_list_req_id += 1;
                                        let path_opt = if vs.remote_dir.is_empty() {
                                            None
                                        } else {
                                            Some(vs.remote_dir.clone())
                                        };
                                        net.send_viewer_message(
                                            sid,
                                            SessionMessage::File(FileMessage::ListDirRequest {
                                                req_id: rid,
                                                path: path_opt,
                                            }),
                                        );
                                    }
                                }
                            });
                            ui.monospace(if vs.remote_dir.is_empty() {
                                "Remote / Drives"
                            } else {
                                &vs.remote_dir
                            });
                            if let Some(err) = &vs.remote_dir_error {
                                ui.colored_label(egui::Color32::from_rgb(235, 100, 100), err);
                            }
                            let mut open_rdir: Option<String> = None;
                            egui::ScrollArea::vertical()
                                .id_salt("remote_files_scroll")
                                .max_height(220.0)
                                .show(ui, |ui| {
                                    for (idx, ent) in vs.remote_entries.iter().enumerate() {
                                        let prefix = if ent.is_dir { "[DIR]" } else { "     " };
                                        let size_str = if ent.is_dir {
                                            String::new()
                                        } else {
                                            format_size(ent.size)
                                        };
                                        let lbl = format!("{prefix} {}  {size_str}", ent.name);
                                        let sel = vs.remote_selected == Some(idx);
                                        let resp = ui.selectable_label(sel, lbl);
                                        if resp.clicked() {
                                            vs.remote_selected = Some(idx);
                                        }
                                        if resp.double_clicked() && ent.is_dir {
                                            open_rdir = Some(ent.full_path.clone());
                                        }
                                    }
                                });
                            if let Some(rpath) = open_rdir {
                                if let Some(sid) = sid_opt {
                                    let rid = vs.next_list_req_id;
                                    vs.next_list_req_id += 1;
                                    net.send_viewer_message(
                                        sid,
                                        SessionMessage::File(FileMessage::ListDirRequest {
                                            req_id: rid,
                                            path: Some(rpath),
                                        }),
                                    );
                                }
                            }
                            let can_download = vs
                                .remote_selected
                                .and_then(|i| vs.remote_entries.get(i))
                                .map(|e| !e.is_dir)
                                .unwrap_or(false);
                            if ui
                                .add_enabled(can_download, egui::Button::new("<- Download"))
                                .clicked()
                            {
                                if let (Some(sid), Some(idx)) = (sid_opt, vs.remote_selected) {
                                    if let Some(ent) = vs.remote_entries.get(idx) {
                                        let local_dir = if vs.local_dir.is_empty() {
                                            default_download_dir()
                                        } else {
                                            PathBuf::from(&vs.local_dir)
                                        };
                                        let local_target = local_dir
                                            .join(sanitize_filename(&ent.name))
                                            .to_string_lossy()
                                            .to_string();
                                        net.download_viewer_file(
                                            sid,
                                            ent.full_path.clone(),
                                            local_target,
                                        );
                                    }
                                }
                            }
                        });
                    });

                    ui.separator();
                    ui.strong("Transfers");
                    let transfers = net.viewer_files().statuses_snapshot();
                    if transfers.is_empty() {
                        ui.weak("No transfers yet. Tip: you can also drag & drop files onto the remote screen.");
                    } else {
                        egui::ScrollArea::vertical()
                            .id_salt("transfers_scroll")
                            .max_height(140.0)
                            .show(ui, |ui| {
                                for tr in transfers {
                                    ui.horizontal(|ui| {
                                        let dir_lbl = match tr.direction {
                                            TransferDirection::ViewerToHost => "↑",
                                            TransferDirection::HostToViewer => "↓",
                                        };
                                        ui.label(format!("{dir_lbl} {}", tr.file_name));
                                        ui.add(
                                            egui::ProgressBar::new(tr.progress_fraction())
                                                .desired_width(180.0)
                                                .show_percentage(),
                                        );
                                        let state_txt = match &tr.state {
                                            TransferState::Hashing => "Hashing...".into(),
                                            TransferState::Active => {
                                                let res = if tr.resumed_from > 0 {
                                                    format!(" (resumed from {})", format_size(tr.resumed_from))
                                                } else {
                                                    String::new()
                                                };
                                                format!("{}/s{res}", format_size(tr.speed_bps))
                                            }
                                            TransferState::Completed => "Completed".into(),
                                            TransferState::Cancelled(r) => format!("Cancelled: {r}"),
                                            TransferState::Failed(r) => format!("Failed: {r}"),
                                        };
                                        ui.label(state_txt);
                                        if matches!(
                                            tr.state,
                                            TransferState::Active | TransferState::Hashing
                                        ) {
                                            if let Some(sid) = sid_opt {
                                                if ui.button("Cancel").clicked() {
                                                    net.cancel_viewer_transfer(sid, tr.transfer_id);
                                                }
                                            }
                                        }
                                    });
                                }
                            });
                    }
                });
            if !open {
                vs.show_file_manager = false;
            }
        }

        // In-session Chat window
        if vs.show_chat && vs.connected {
            let mut open = true;
            let mut send_txt: Option<String> = None;
            egui::Window::new("Session Chat")
                .open(&mut open)
                .default_width(340.0)
                .default_height(320.0)
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("viewer_chat_scroll")
                        .max_height(220.0)
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            for m in &vs.chat_messages {
                                ui.horizontal_wrapped(|ui| {
                                    ui.strong(format!("{}:", m.sender_name));
                                    ui.label(&m.text);
                                });
                            }
                        });
                    ui.separator();
                    ui.horizontal(|ui| {
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut vs.chat_draft)
                                .hint_text("Type a message...")
                                .desired_width(230.0),
                        );
                        let enter =
                            resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        if (ui.button("Send").clicked() || enter)
                            && !vs.chat_draft.trim().is_empty()
                        {
                            send_txt = Some(vs.chat_draft.trim().to_string());
                            vs.chat_draft.clear();
                        }
                    });
                });
            if let Some(txt) = send_txt {
                if let Some(sid) = vs.session_id {
                    let msg = ChatMessage {
                        id: vs.next_chat_id,
                        sender_name: self.config.device_name.clone(),
                        text: txt,
                        timestamp_ms: chrono::Utc::now().timestamp_millis() as u64,
                    };
                    vs.next_chat_id += 1;
                    vs.chat_messages.push(msg.clone());
                    self.net
                        .send_viewer_message(sid, SessionMessage::Chat(msg));
                }
            }
            if !open {
                vs.show_chat = false;
            }
        }

        if disconnect_clicked {
            self.pending_reconnect = None;
            if let Some(sid) = vs.session_id {
                self.net.disconnect_viewer(sid);
            }
            self.viewer_session = None;
        }
    }
}

impl eframe::App for RdeskApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_events(ctx);

        // Handle Reboot & Reconnect supervisor
        if self.viewer_session.is_none() {
            if let Some(pr) = &mut self.pending_reconnect {
                if pr.started_at.elapsed() > Duration::from_secs(180) {
                    self.connect_error = Some("Timed out waiting for remote PC after reboot.".into());
                    self.pending_reconnect = None;
                } else if Instant::now() >= pr.next_attempt_at {
                    let target = pr.target_id;
                    let mode = pr.mode;
                    let pw = pr.password.clone();
                    pr.next_attempt_at = Instant::now() + Duration::from_secs(4);
                    self.net.connect_viewer(
                        target,
                        mode,
                        pw,
                        SessionPermissions::default(),
                    );
                } else {
                    ctx.request_repaint_after(Duration::from_millis(500));
                }
            }
        }

        self.render_active_host_banner(ctx);
        self.render_host_chat_window(ctx);
        self.render_consent_modals(ctx);
        self.render_settings_window(ctx);
        self.render_release_notes_modal(ctx);

        if self.viewer_session.is_some() {
            self.render_viewer_session(ctx);
            ctx.request_repaint_after(Duration::from_millis(200));
        } else {
            self.render_main_screen(ctx);
        }
    }
}

fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}
