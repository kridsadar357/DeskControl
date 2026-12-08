use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc as std_mpsc;
use std::time::{Duration, Instant};

use eframe::egui;
use rdesk_core::config::{save_config, AppConfig, QualityPreset};
use rdesk_core::crypto::{generate_otp, hash_password, IdentityKeys, VerifiedPeerInfo};
use rdesk_core::protocol::{
    AuthMode, InputEvent, MonitorInfo, MouseButtonKind, PeerId, SessionMessage, SessionPermissions,
    VideoFramePacket,
};
use tokio::sync::mpsc;

use crate::codec::{DecodedRgbaFrame, VideoDecoder};
use crate::input::{egui_key_to_vk, filter_printable_text, is_non_text_key};
use crate::net::{
    ActiveHostSessionInfo, ConsentDecision, HostEvent, NetworkEngineHandle, PendingConsentRequest,
    RelayStatus, TransportKind, ViewerEvent,
};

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
}

pub struct RdeskApp {
    data_dir: PathBuf,
    identity: IdentityKeys,
    config: AppConfig,
    net: NetworkEngineHandle,
    host_rx: mpsc::UnboundedReceiver<HostEvent>,
    viewer_rx: mpsc::UnboundedReceiver<ViewerEvent>,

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
    settings_status: Option<String>,

    // Host security state
    pending_consents: Vec<PendingConsentRequest>,
    consent_permissions: HashMap<u64, SessionPermissions>,
    active_host_sessions: Vec<ActiveHostSessionInfo>,

    // Viewer session state
    viewer_session: Option<ViewerSessionState>,
}

impl RdeskApp {
    pub fn new(
        data_dir: PathBuf,
        identity: IdentityKeys,
        config: AppConfig,
        otp: String,
        net: NetworkEngineHandle,
        host_rx: mpsc::UnboundedReceiver<HostEvent>,
        viewer_rx: mpsc::UnboundedReceiver<ViewerEvent>,
    ) -> Self {
        Self {
            settings_relay_url: config.relay_url.clone(),
            settings_direct_port: config.direct_tcp_port.to_string(),
            settings_device_name: config.device_name.clone(),
            settings_require_otp: config.require_otp_for_attended,
            settings_unattended_enabled: config.unattended_enabled,
            data_dir,
            identity,
            config,
            net,
            host_rx,
            viewer_rx,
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
            pending_consents: Vec::new(),
            consent_permissions: HashMap::new(),
            active_host_sessions: Vec::new(),
            viewer_session: None,
        }
    }

    fn drain_events(&mut self, ctx: &egui::Context) {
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
                }
                HostEvent::SessionMessage { .. } => {}
            }
        }

        while let Ok(ev) = self.viewer_rx.try_recv() {
            match ev {
                ViewerEvent::Connecting { target_id, stage } => {
                    self.connect_error = None;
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
                    }
                    self.net
                        .send_viewer_message(session_id, SessionMessage::RequestKeyframe);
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
                                _ => {}
                            }
                        }
                    }
                }
                ViewerEvent::Disconnected { reason, .. } => {
                    self.viewer_session = None;
                    self.connect_error = Some(reason);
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
                        );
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
                    });
                });
            });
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

    fn render_main_screen(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.set_max_width(820.0);
            ui.horizontal(|ui| {
                ui.heading(egui::RichText::new("rdesk").size(24.0).strong());
                ui.add_space(12.0);
                match &self.relay_status {
                    RelayStatus::Online { observed_addr } => {
                        let tip = observed_addr
                            .map(|a| format!("Connected via relay ({a})"))
                            .unwrap_or_else(|| "Connected to relay".into());
                        ui.colored_label(egui::Color32::from_rgb(80, 210, 120), "● Ready")
                            .on_hover_text(tip);
                    }
                    RelayStatus::Connecting => {
                        ui.colored_label(egui::Color32::from_rgb(230, 190, 80), "● Connecting...");
                    }
                    RelayStatus::Disconnected => {
                        ui.colored_label(egui::Color32::from_rgb(220, 90, 90), "● Offline");
                    }
                    RelayStatus::Error(e) => {
                        ui.colored_label(egui::Color32::from_rgb(220, 90, 90), "● Relay Error")
                            .on_hover_text(e);
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Settings").clicked() {
                        self.settings_status = None;
                        self.show_settings = true;
                    }
                });
            });

            ui.add_space(12.0);
            ui.columns(2, |cols| {
                cols[0].group(|ui| {
                    ui.set_min_height(155.0);
                    ui.label(egui::RichText::new("Your ID").weak());
                    ui.horizontal(|ui| {
                        let id_text = self.identity.peer_id.to_string();
                        ui.label(
                            egui::RichText::new(&id_text)
                                .size(26.0)
                                .strong()
                                .monospace(),
                        );
                        if ui.button("Copy").clicked() {
                            ui.ctx().copy_text(self.identity.peer_id.compact());
                        }
                    });
                    ui.monospace(format!("Fingerprint: {}", self.identity.fingerprint()));

                    ui.add_space(10.0);
                    ui.label(egui::RichText::new("One-Time Password").weak());
                    ui.horizontal(|ui| {
                        let display = if self.show_otp {
                            self.otp.clone()
                        } else {
                            "••••••••".to_string()
                        };
                        ui.label(
                            egui::RichText::new(display)
                                .size(18.0)
                                .strong()
                                .monospace(),
                        );
                        if ui.button("Refresh").clicked() {
                            self.otp = generate_otp();
                            self.net.refresh_otp(self.otp.clone());
                        }
                        if ui.button("Copy").clicked() {
                            ui.ctx().copy_text(self.otp.clone());
                        }
                        if ui
                            .button(if self.show_otp { "Hide" } else { "Show" })
                            .clicked()
                        {
                            self.show_otp = !self.show_otp;
                        }
                    });
                });

                cols[1].group(|ui| {
                    ui.set_min_height(155.0);
                    ui.label(egui::RichText::new("Remote ID").weak());
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.remote_id_input)
                            .hint_text("123 456 789")
                            .font(egui::TextStyle::Monospace)
                            .desired_width(f32::INFINITY),
                    );
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.remote_password_input)
                                .password(true)
                                .hint_text("Password (OTP or unattended)")
                                .desired_width(210.0),
                        );
                        ui.checkbox(&mut self.use_unattended_auth, "Unattended");
                    });
                    ui.add_space(8.0);
                    let enter_pressed =
                        resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    let connect_clicked = ui
                        .add_sized([130.0, 30.0], egui::Button::new("Connect"))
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
                        ui.colored_label(egui::Color32::from_rgb(235, 100, 100), err);
                    }
                });
            });

            ui.add_space(14.0);
            ui.label(egui::RichText::new("Recent Connections").size(16.0).strong());
            ui.add_space(4.0);

            if self.config.recent_peers.is_empty() {
                ui.weak("No recent connections yet.");
            } else {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    let mut connect_to: Option<PeerId> = None;
                    let mut toggle_fav: Option<PeerId> = None;
                    let mut save_alias: Option<(PeerId, String)> = None;
                    let mut remove_id: Option<PeerId> = None;

                    for peer in &self.config.recent_peers {
                        ui.group(|ui| {
                            ui.horizontal(|ui| {
                                let star = if peer.favorite { "★" } else { "☆" };
                                if ui.button(star).clicked() {
                                    toggle_fav = Some(peer.peer_id);
                                }
                                if self.editing_alias_for == Some(peer.peer_id) {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.alias_draft)
                                            .desired_width(180.0),
                                    );
                                    if ui.button("Save").clicked() {
                                        save_alias = Some((peer.peer_id, self.alias_draft.clone()));
                                    }
                                    if ui.button("Cancel").clicked() {
                                        self.editing_alias_for = None;
                                    }
                                } else {
                                    ui.vertical(|ui| {
                                        ui.strong(&peer.alias);
                                        let fp =
                                            peer.fingerprint.as_deref().unwrap_or("unverified");
                                        ui.monospace(format!("{}  |  FP: {}", peer.peer_id, fp));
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
                                        if ui.button("Connect").clicked() {
                                            connect_to = Some(peer.peer_id);
                                        }
                                    },
                                );
                            });
                        });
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
            });

        if disconnect_clicked {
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
        self.render_active_host_banner(ctx);
        self.render_consent_modals(ctx);
        self.render_settings_window(ctx);

        if self.viewer_session.is_some() {
            self.render_viewer_session(ctx);
            ctx.request_repaint_after(Duration::from_millis(200));
        } else {
            self.render_main_screen(ctx);
        }
    }
}
