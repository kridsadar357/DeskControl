use std::collections::{HashMap, HashSet};
use std::net::UdpSocket;
use std::path::{Path, PathBuf};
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
use crate::tray::TrayAction;
use crate::updater::{
    check_for_updates, download_and_schedule_self_update, UpdateCheckResult, UpdateInfo,
    CURRENT_VERSION,
};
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

    // Windows paths first, then macOS system fonts (SF Pro, Thonburi UI, SF Mono).
    let has_segoe = load_font(
        &mut fonts,
        "win_segoe",
        &[
            r"C:\Windows\Fonts\segoeui.ttf",
            "/System/Library/Fonts/SFNS.ttf",
            "/System/Library/Fonts/HelveticaNeue.ttc",
        ],
    );
    let has_thai = load_font(
        &mut fonts,
        "win_thai",
        &[
            r"C:\Windows\Fonts\LeelawUI.ttf",
            r"C:\Windows\Fonts\tahoma.ttf",
            // Tahoma first: egui has no Thai shaping, and Thonburi's standalone vowel /
            // tone-mark glyphs carry dotted circles (◌), while Tahoma's stack correctly.
            "/System/Library/Fonts/Supplemental/Tahoma.ttf",
            "/System/Library/Fonts/ThonburiUI.ttc",
        ],
    );
    let has_mono = load_font(
        &mut fonts,
        "win_mono",
        &[
            r"C:\Windows\Fonts\CascadiaMono.ttf",
            r"C:\Windows\Fonts\consola.ttf",
            "/System/Library/Fonts/SFNSMono.ttf",
            "/System/Library/Fonts/Menlo.ttc",
        ],
    );
    // Fallback for symbols such as the status dot (●) that UI fonts may lack.
    let has_symbols = load_font(
        &mut fonts,
        "sym_fallback",
        &[
            r"C:\Windows\Fonts\seguisym.ttf",
            "/System/Library/Fonts/Apple Symbols.ttf",
        ],
    );

    if let Some(prop) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
        if has_thai {
            prop.insert(0, "win_thai".to_owned());
        }
        if has_segoe {
            prop.insert(0, "win_segoe".to_owned());
        }
        if has_symbols {
            prop.push("sym_fallback".to_owned());
        }
    }
    if let Some(mono) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
        if has_thai {
            mono.insert(0, "win_thai".to_owned());
        }
        if has_mono {
            mono.insert(0, "win_mono".to_owned());
        }
        if has_symbols {
            mono.push("sym_fallback".to_owned());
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
    // Always dark: egui otherwise follows the OS appearance and would mix light
    // widgets (white text fields, grey buttons) into this dark theme.
    ctx.options_mut(|o| o.theme_preference = egui::ThemePreference::Dark);
    ctx.set_style_of(egui::Theme::Dark, style);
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    Network,
    Security,
    Streaming,
    Service,
    Updates,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RecentFilter {
    All,
    Favorites,
}

fn status_pill(
    ui: &mut egui::Ui,
    text: &str,
    dot_color: egui::Color32,
    text_color: egui::Color32,
    bg_color: egui::Color32,
    border_color: egui::Color32,
) {
    egui::Frame::NONE
        .fill(bg_color)
        .stroke(egui::Stroke::new(1.0, border_color))
        .corner_radius(egui::CornerRadius::same(14))
        .inner_margin(egui::Margin::symmetric(10, 4))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(egui::RichText::new("●").size(10.0).color(dot_color));
                ui.label(egui::RichText::new(text).size(12.5).strong().color(text_color));
            });
        });
}

fn format_chat_time(timestamp_ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(timestamp_ms as i64)
        .map(|dt| dt.with_timezone(&chrono::Local).format("%H:%M").to_string())
        .unwrap_or_default()
}

const CHAT_PANEL_W: f32 = 350.0;
const CHAT_LIST_H: f32 = 320.0;

/// Fixed-size chat body shared by host and viewer chat windows.
/// Uses constant widths (never `available_width`) so the egui window cannot
/// feed its own size back into its content and grow every frame.
fn render_chat_panel(
    ui: &mut egui::Ui,
    messages: &[ChatMessage],
    own_name: &str,
    draft: &mut String,
    scroll_salt: &str,
    list_h: f32,
) -> Option<String> {
    ui.set_min_width(CHAT_PANEL_W);
    ui.set_max_width(CHAT_PANEL_W);
    egui::ScrollArea::vertical()
        .id_salt(scroll_salt)
        .auto_shrink([false, false])
        .min_scrolled_height(list_h)
        .max_height(list_h)
        .max_width(CHAT_PANEL_W)
        .stick_to_bottom(true)
        .show(ui, |ui| {
            ui.set_width(CHAT_PANEL_W - 14.0);
            render_chat_messages(ui, messages, own_name);
        });
    ui.add_space(6.0);
    ui.separator();
    ui.add_space(6.0);
    let mut send_text = None;
    ui.horizontal(|ui| {
        let resp = ui.add_sized(
            [CHAT_PANEL_W - 80.0, 30.0],
            egui::TextEdit::singleline(draft)
                    .margin(egui::Margin::symmetric(10, 7)).hint_text("Type a message..."),
        );
        let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let send_btn = egui::Button::new(
            egui::RichText::new("Send").strong().color(egui::Color32::WHITE),
        )
        .fill(egui::Color32::from_rgb(37, 99, 235));
        if (ui.add_sized([70.0, 30.0], send_btn).clicked() || enter) && !draft.trim().is_empty() {
            send_text = Some(draft.trim().to_string());
            draft.clear();
            resp.request_focus();
        }
    });
    send_text
}

fn render_chat_messages(ui: &mut egui::Ui, messages: &[ChatMessage], own_name: &str) {
    if messages.is_empty() {
        ui.add_space(24.0);
        ui.vertical_centered(|ui| {
            ui.weak("No messages yet. Say hello!");
        });
        return;
    }

    let max_bubble_w = (CHAT_PANEL_W - 14.0) * 0.78;
    for m in messages {
        let is_own = m.sender_name == own_name;
        let time_str = format_chat_time(m.timestamp_ms);
        let align = if is_own {
            egui::Align::Max
        } else {
            egui::Align::Min
        };
        ui.with_layout(egui::Layout::top_down(align), |ui| {
            ui.set_max_width(max_bubble_w);
            let bg = if is_own {
                egui::Color32::from_rgb(29, 78, 216)
            } else {
                egui::Color32::from_rgb(31, 41, 55)
            };
            let stroke = if is_own {
                egui::Stroke::NONE
            } else {
                egui::Stroke::new(1.0, egui::Color32::from_rgb(55, 65, 81))
            };
            egui::Frame::NONE
                .fill(bg)
                .stroke(stroke)
                .corner_radius(egui::CornerRadius::same(10))
                .inner_margin(egui::Margin::symmetric(10, 7))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(&m.sender_name)
                                .small()
                                .strong()
                                .color(if is_own {
                                    egui::Color32::from_rgb(191, 219, 254)
                                } else {
                                    egui::Color32::from_rgb(156, 163, 175)
                                }),
                        );
                        if !time_str.is_empty() {
                            ui.label(
                                egui::RichText::new(time_str)
                                    .small()
                                    .color(if is_own {
                                        egui::Color32::from_rgb(147, 197, 253)
                                    } else {
                                        egui::Color32::from_rgb(107, 114, 128)
                                    }),
                            );
                        }
                    });
                    ui.label(egui::RichText::new(&m.text).color(egui::Color32::WHITE));
                });
        });
        ui.add_space(6.0);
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
    fullscreen: bool,
    scale_one_to_one: bool,
    quality_preset: QualityPreset,

    // Shared session ("watch together")
    share: Option<rdesk_core::protocol::ShareState>,
    share_code: Option<String>,
    show_share: bool,
}

impl ViewerSessionState {
    /// This tab joined someone else's shared session (we are a member, not the owner).
    fn is_share_member(&self) -> bool {
        self.share.as_ref().map(|s| s.you != 0).unwrap_or(false)
    }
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
    egui_ctx: egui::Context,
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
    editing_mac_for: Option<PeerId>,
    mac_draft: String,
    recent_filter: RecentFilter,
    recent_search: String,
    online_peers: HashSet<PeerId>,
    last_presence_check: Instant,
    wol_status: Option<(String, Instant)>,

    // Settings dialog
    show_settings: bool,
    settings_tab: SettingsTab,
    settings_relay_url: String,
    settings_direct_port: String,
    settings_device_name: String,
    settings_require_otp: bool,
    settings_unattended_enabled: bool,
    settings_unattended_trusted_only: bool,
    settings_require_consent_unattended: bool,
    settings_trusted_id_input: String,
    settings_new_password: String,
    settings_totp_verify: String,
    settings_check_updates: bool,
    settings_update_url: String,
    settings_webhook_url: String,
    settings_status: Option<String>,
    account_user_input: String,
    account_pass_input: String,
    account_tx: mpsc::UnboundedSender<
        Result<(Option<String>, Option<String>, Vec<serde_json::Value>, String), String>,
    >,
    account_rx: mpsc::UnboundedReceiver<
        Result<(Option<String>, Option<String>, Vec<serde_json::Value>, String), String>,
    >,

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
    consent_trust_peer: HashSet<u64>,
    active_host_sessions: Vec<ActiveHostSessionInfo>,
    host_chats: HashMap<u64, Vec<ChatMessage>>,
    host_chat_drafts: HashMap<u64, String>,
    host_chat_unread: HashMap<u64, usize>,
    open_host_chat: Option<u64>,
    /// Session whose chat panel is shown or still sliding out.
    host_chat_last_sid: Option<u64>,
    host_next_chat_id: u64,
    /// Incoming/outgoing file notifications shown top-right on the host.
    host_transfers: Vec<HostTransferCard>,
    /// Bottom edge of the transfer card stack (last frame), so the chat panel fits below it.
    host_cards_bottom: f32,

    // Viewer session state (multi-tab)
    viewer_sessions: Vec<ViewerSessionState>,
    active_viewer_tab: Option<usize>,
    pending_reconnect: Option<PendingReconnect>,
    service_status_cache: Option<(Instant, bool, bool)>,
    service_active: bool,
    service_ipc_tx: mpsc::UnboundedSender<HostEvent>,
    service_ipc_rx: mpsc::UnboundedReceiver<HostEvent>,
    service_ipc_cmd_tx: Option<mpsc::UnboundedSender<crate::service::HostAgentCmdMsg>>,
    service_ipc_task: Option<tokio::task::JoinHandle<()>>,
    tray_rx: Option<std_mpsc::Receiver<TrayAction>>,
    allow_quit: bool,
    /// Started by autostart with --background: hide on the first frame.
    pub start_hidden: bool,
    autostart_enabled: bool,
    autostart_status: Option<String>,
    self_update_tx: mpsc::UnboundedSender<Result<bool, String>>,
    self_update_rx: mpsc::UnboundedReceiver<Result<bool, String>>,
    self_updating: bool,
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
        let (self_update_tx, self_update_rx) = mpsc::unbounded_channel();
        let (service_ipc_tx, service_ipc_rx) = mpsc::unbounded_channel();
        let (account_tx, account_rx) = mpsc::unbounded_channel();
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

        let account_user_input = config.account_username.clone().unwrap_or_default();
        Self {
            rt,
            egui_ctx: ctx,
            settings_relay_url: config.relay_url.clone(),
            settings_direct_port: config.direct_tcp_port.to_string(),
            settings_device_name: config.device_name.clone(),
            settings_require_otp: config.require_otp_for_attended,
            settings_unattended_enabled: config.unattended_enabled,
            settings_unattended_trusted_only: config.unattended_trusted_only,
            settings_require_consent_unattended: config.require_consent_for_unattended,
            settings_trusted_id_input: String::new(),
            settings_check_updates: config.check_updates,
            settings_update_url: config.update_manifest_url.clone(),
            settings_webhook_url: config.webhook_url.clone().unwrap_or_default(),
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
            editing_mac_for: None,
            mac_draft: String::new(),
            recent_filter: RecentFilter::All,
            recent_search: String::new(),
            online_peers: HashSet::new(),
            last_presence_check: Instant::now() - Duration::from_secs(30),
            wol_status: None,
            show_settings: false,
            settings_tab: SettingsTab::Network,
            settings_new_password: String::new(),
            settings_totp_verify: String::new(),
            settings_status: None,
            account_user_input,
            account_pass_input: String::new(),
            account_tx,
            account_rx,
            update_tx,
            update_rx,
            update_available: None,
            update_dismissed: false,
            show_release_notes: false,
            update_check_status: None,
            update_checking: false,
            pending_consents: Vec::new(),
            consent_permissions: HashMap::new(),
            consent_trust_peer: HashSet::new(),
            active_host_sessions: Vec::new(),
            host_chats: HashMap::new(),
            host_chat_drafts: HashMap::new(),
            host_chat_unread: HashMap::new(),
            open_host_chat: None,
            host_chat_last_sid: None,
            host_next_chat_id: 1,
            host_transfers: Vec::new(),
            host_cards_bottom: 0.0,
            viewer_sessions: Vec::new(),
            active_viewer_tab: None,
            pending_reconnect: None,
            service_status_cache: None,
            service_active: false,
            service_ipc_tx,
            service_ipc_rx,
            service_ipc_cmd_tx: None,
            service_ipc_task: None,
            tray_rx: None,
            allow_quit: false,
            start_hidden: false,
            autostart_enabled: crate::autostart::is_enabled(),
            autostart_status: None,
            self_update_tx,
            self_update_rx,
            self_updating: false,
        }
    }

    pub fn set_tray_and_service(
        &mut self,
        tray_rx: std_mpsc::Receiver<TrayAction>,
        service_active: bool,
    ) {
        self.tray_rx = Some(tray_rx);
        self.service_active = service_active;
        self.sync_service_ipc();
    }

    fn sync_service_ipc(&mut self) {
        if self.service_active {
            if self.service_ipc_task.is_some() {
                return;
            }
            let (cmd_tx, mut cmd_rx) =
                mpsc::unbounded_channel::<crate::service::HostAgentCmdMsg>();
            let ev_tx = self.service_ipc_tx.clone();
            let ctx_c = self.egui_ctx.clone();
            let handle = self.rt.spawn(async move {
                use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
                use tokio::net::TcpStream;
                loop {
                    if let Ok(stream) = TcpStream::connect(crate::service::HOST_AGENT_IPC_ADDR).await
                    {
                        let (read_half, mut write_half) = stream.into_split();
                        let mut lines = BufReader::new(read_half).lines();
                        loop {
                            tokio::select! {
                                line_res = lines.next_line() => {
                                    match line_res {
                                        Ok(Some(line)) => {
                                            if let Ok(msg) = serde_json::from_str::<crate::service::HostAgentEventMsg>(&line) {
                                                let ev = match msg {
                                                    crate::service::HostAgentEventMsg::ConsentRequested(r) => {
                                                        crate::tray::restore_main_window();
                                                        HostEvent::ConsentRequested(r)
                                                    }
                                                    crate::service::HostAgentEventMsg::SessionStarted(info) => {
                                                        crate::tray::restore_main_window();
                                                        HostEvent::SessionStarted(info)
                                                    }
                                                    crate::service::HostAgentEventMsg::SessionEnded { session_id, reason } => HostEvent::SessionEnded { session_id, reason },
                                                    crate::service::HostAgentEventMsg::Chat { session_id, chat } => HostEvent::SessionMessage {
                                                        session_id,
                                                        msg: SessionMessage::Chat(chat),
                                                    },
                                                    crate::service::HostAgentEventMsg::File { session_id, msg } => HostEvent::SessionMessage {
                                                        session_id,
                                                        msg: SessionMessage::File(msg),
                                                    },
                                                };
                                                if ev_tx.send(ev).is_err() {
                                                    return;
                                                }
                                                ctx_c.request_repaint();
                                            }
                                        }
                                        _ => break,
                                    }
                                }
                                cmd_opt = cmd_rx.recv() => {
                                    let Some(cmd) = cmd_opt else { return; };
                                    if let Ok(mut json) = serde_json::to_string(&cmd) {
                                        json.push('\n');
                                        if write_half.write_all(json.as_bytes()).await.is_err() {
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            });
            self.service_ipc_cmd_tx = Some(cmd_tx);
            self.service_ipc_task = Some(handle);
        } else {
            if let Some(h) = self.service_ipc_task.take() {
                h.abort();
            }
            self.service_ipc_cmd_tx = None;
        }
    }

    fn handle_host_event(&mut self, ev: HostEvent, ctx: &egui::Context) {
        match ev {
            HostEvent::RelayStatusChanged(st) => {
                self.relay_status = st;
                self.last_presence_check = Instant::now() - Duration::from_secs(10);
            }
            HostEvent::ServiceHostMode(active) => {
                self.service_active = active;
                self.sync_service_ipc();
            }
            HostEvent::PeersStatus(online) => {
                self.online_peers = online.into_iter().collect();
            }
            HostEvent::OtpRotated(new_otp) => {
                self.otp = new_otp;
            }
            HostEvent::ConsentRequested(req) => {
                if !self
                    .pending_consents
                    .iter()
                    .any(|r| r.session_id == req.session_id)
                {
                    self.consent_permissions
                        .insert(req.session_id, req.requested_permissions);
                    self.pending_consents.push(req);
                    ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                        egui::UserAttentionType::Informational,
                    ));
                }
            }
            HostEvent::SessionStarted(info) => {
                if !self
                    .active_host_sessions
                    .iter()
                    .any(|s| s.session_id == info.session_id)
                {
                    self.active_host_sessions.push(info);
                }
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
                for t in self.host_transfers.iter_mut().filter(|t| t.session_id == session_id) {
                    if matches!(t.state, TransferCardState::Receiving | TransferCardState::Verifying(_)) {
                        t.finish(TransferCardState::Failed("connection closed".into()));
                    }
                }
            }
            HostEvent::SessionMessage { session_id, msg } => match msg {
                SessionMessage::Chat(c) => {
                    let list = self.host_chats.entry(session_id).or_default();
                    let already = list.iter().any(|m| {
                        m.id == c.id
                            && m.sender_name == c.sender_name
                            && m.timestamp_ms == c.timestamp_ms
                    });
                    if !already {
                        list.push(c);
                        // A new message slides the chat panel in (bottom-right).
                        self.open_host_chat = Some(session_id);
                        self.host_chat_unread.insert(session_id, 0);
                    }
                }
                SessionMessage::File(fm) => self.on_host_file_event(session_id, fm),
                _ => {}
            },
        }
    }

    pub fn set_initial_remote_id(&mut self, id: String) {
        self.remote_id_input = id;
    }

    fn drain_events(&mut self, ctx: &egui::Context) {
        while let Ok(res) = self.account_rx.try_recv() {
            match res {
                Ok((tok, uname, devices, msg)) => {
                    if let Some(t) = tok {
                        self.config.account_token = Some(t);
                    }
                    if let Some(u) = uname {
                        self.config.account_username = Some(u);
                    }
                    for d in devices {
                        if let Some(pid_str) = d.get("peer_id").and_then(|v| v.as_str()) {
                            if let Ok(pid) = pid_str.parse::<PeerId>() {
                                let alias = d.get("alias").and_then(|v| v.as_str()).map(String::from);
                                let fp = d.get("fingerprint").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(String::from);
                                let mac = d.get("mac_address").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(String::from);
                                if let Some(existing) = self.config.recent_peers.iter_mut().find(|p| p.peer_id == pid) {
                                    if let Some(a) = alias.filter(|s| !s.trim().is_empty()) {
                                        existing.alias = a;
                                    }
                                    if fp.is_some() {
                                        existing.fingerprint = fp;
                                    }
                                    if mac.is_some() {
                                        existing.mac_address = mac;
                                    }
                                } else {
                                    self.config.recent_peers.push(rdesk_core::config::RecentPeer {
                                        peer_id: pid,
                                        alias: alias.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| pid.to_string()),
                                        fingerprint: fp,
                                        last_connected: None,
                                        favorite: false,
                                        mac_address: mac,
                                    });
                                }
                            }
                        }
                    }
                    let _ = save_config(&self.data_dir, &self.config);
                    self.settings_status = Some(msg);
                }
                Err(e) => {
                    self.settings_status = Some(e);
                }
            }
        }

        while let Ok(res) = self.self_update_rx.try_recv() {
            self.self_updating = false;
            match res {
                Ok(true) => {
                    self.allow_quit = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                Ok(false) => {
                    if let Some(info) = &self.update_available {
                        let _ = webbrowser::open(&info.download_url);
                    }
                    self.update_check_status =
                        Some("Opened download page in browser.".into());
                }
                Err(e) => {
                    self.update_check_status = Some(format!("Update failed: {e}"));
                }
            }
        }

        if matches!(self.relay_status, RelayStatus::Online { .. })
            && !self.config.recent_peers.is_empty()
            && self.last_presence_check.elapsed() >= Duration::from_secs(10)
        {
            self.last_presence_check = Instant::now();
            let ids: Vec<PeerId> = self
                .config
                .recent_peers
                .iter()
                .take(64)
                .map(|p| p.peer_id)
                .collect();
            self.net.check_peers(ids);
        }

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
            self.handle_host_event(ev, ctx);
        }
        while let Ok(ev) = self.service_ipc_rx.try_recv() {
            self.handle_host_event(ev, ctx);
        }

        while let Ok(ev) = self.viewer_rx.try_recv() {
            match ev {
                ViewerEvent::Connecting { target_id, stage } => {
                    self.connect_error = None;
                    if let Some(idx) = self
                        .viewer_sessions
                        .iter()
                        .position(|s| s.target_id == target_id && !s.connected)
                    {
                        self.viewer_sessions[idx].status_text = stage;
                        self.active_viewer_tab = Some(idx);
                    } else {
                        let init_local_dir = default_download_dir().to_string_lossy().to_string();
                        let (ldir, lentries, _) = list_directory(Some(&init_local_dir));
                        self.viewer_sessions.push(ViewerSessionState {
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
                            fullscreen: false,
                            scale_one_to_one: false,
                            quality_preset: self.config.quality_preset,
                            share: None,
                            share_code: None,
                            show_share: false,
                        });
                        self.active_viewer_tab = Some(self.viewer_sessions.len() - 1);
                    }
                }
                ViewerEvent::WaitingHostConsent {
                    session_id,
                    peer,
                    transport,
                } => {
                    if let Some(vs) = self
                        .viewer_sessions
                        .iter_mut()
                        .find(|s| s.session_id == Some(session_id) || (s.session_id.is_none() && s.target_id == peer.peer_id))
                    {
                        vs.session_id = Some(session_id);
                        vs.peer = Some(peer);
                        vs.transport = Some(transport);
                        vs.waiting_consent = true;
                        vs.status_text = if looks_like_share_code(&self.remote_password_input) {
                            "Waiting for the session owner to let you in...".into()
                        } else {
                            "Waiting for remote user to accept...".into()
                        };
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
                    if let Some(vs) = self
                        .viewer_sessions
                        .iter_mut()
                        .find(|s| s.session_id == Some(session_id) || (s.session_id.is_none() && s.target_id == peer.peer_id))
                    {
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
                    if let Some(vs) = self
                        .viewer_sessions
                        .iter_mut()
                        .find(|s| s.session_id == Some(session_id))
                    {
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
                            SessionMessage::ShareInfo { share_code } => {
                                vs.share_code = Some(share_code);
                                vs.show_share = true;
                            }
                            SessionMessage::ShareJoinRequest { .. } => {
                                // Pending people show up in the next ShareState; make sure the owner sees it.
                                vs.show_share = true;
                            }
                            SessionMessage::ShareState(st) => {
                                if !st.active {
                                    vs.share = None;
                                    vs.share_code = None;
                                } else {
                                    if st.you != 0 {
                                        // Members may only send input while they hold control.
                                        let has_control = st.controller == Some(st.you);
                                        if !has_control && !vs.view_only {
                                            vs.mouse_buttons_down = 0;
                                            vs.prev_ctrl = false;
                                            vs.prev_alt = false;
                                            vs.prev_shift = false;
                                        }
                                        vs.view_only = !has_control;
                                    }
                                    vs.share = Some(st);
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
                ViewerEvent::Disconnected { session_id, reason } => {
                    if let Some(sid) = session_id {
                        if let Some(pos) = self
                            .viewer_sessions
                            .iter()
                            .position(|s| s.session_id == Some(sid))
                        {
                            self.viewer_sessions.remove(pos);
                        }
                    } else if let Some(pos) = self
                        .viewer_sessions
                        .iter()
                        .position(|s| s.session_id.is_none() && !s.connected)
                    {
                        self.viewer_sessions.remove(pos);
                    }
                    if self.viewer_sessions.is_empty() {
                        self.active_viewer_tab = None;
                    } else if let Some(idx) = self.active_viewer_tab {
                        if idx >= self.viewer_sessions.len() {
                            self.active_viewer_tab = Some(self.viewer_sessions.len() - 1);
                        }
                    }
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

        // Drain decoded video frames onto GPU texture & update telemetry window for all tabs
        for (tab_idx, vs) in self.viewer_sessions.iter_mut().enumerate() {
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
                            format!("remote_screen_{}_{}", vs.target_id.0, tab_idx),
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
        if let Some(idx) = self
            .viewer_sessions
            .iter()
            .position(|s| s.target_id == target_id)
        {
            self.active_viewer_tab = Some(idx);
            return;
        }
        let mode = if looks_like_share_code(&self.remote_password_input) {
            AuthMode::ShareJoin
        } else if self.use_unattended_auth {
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
                    .fill(egui::Color32::from_rgb(120, 24, 30))
                    .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(185, 50, 58)))
                    .inner_margin(egui::Margin::symmetric(14, 8)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    status_pill(
                        ui,
                        &format!("LIVE HOST SESSION ({})", self.active_host_sessions.len()),
                        egui::Color32::from_rgb(252, 165, 165),
                        egui::Color32::WHITE,
                        egui::Color32::from_rgb(153, 27, 27),
                        egui::Color32::from_rgb(220, 38, 38),
                    );
                    if let Some(first) = self.active_host_sessions.first() {
                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new(format!(
                                "{} ({})  ·  {}  ·  SAS {}",
                                first.client_name, first.peer_id, first.transport, first.session_sas
                            ))
                            .color(egui::Color32::from_rgb(254, 226, 226)),
                        )
                        .on_hover_text(format!("Peer Fingerprint: {}", first.fingerprint));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let btn = egui::Button::new(
                            egui::RichText::new("Disconnect Everyone")
                                .strong()
                                .color(egui::Color32::WHITE),
                        )
                        .fill(egui::Color32::from_rgb(220, 38, 38));
                        if ui.add_sized([158.0, 28.0], btn).clicked() {
                            if self.service_active {
                                if let Some(tx) = &self.service_ipc_cmd_tx {
                                    let _ = tx.send(crate::service::HostAgentCmdMsg::DisconnectAll);
                                }
                            } else {
                                self.net.disconnect_all_host_sessions();
                            }
                        }
                        if let Some(first) = self.active_host_sessions.first() {
                            let unread = self
                                .host_chat_unread
                                .get(&first.session_id)
                                .copied()
                                .unwrap_or(0);
                            let chat_lbl = if unread > 0 {
                                format!("Chat ({unread})")
                            } else {
                                "Chat".into()
                            };
                            let chat_btn = egui::Button::new(
                                egui::RichText::new(chat_lbl).color(egui::Color32::WHITE),
                            )
                            .fill(egui::Color32::from_rgb(80, 20, 26));
                            if ui.add_sized([78.0, 28.0], chat_btn).clicked() {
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

    fn peer_label(&self, session_id: u64) -> String {
        self.active_host_sessions
            .iter()
            .find(|s| s.session_id == session_id)
            .map(|s| s.client_name.clone())
            .unwrap_or_else(|| "Remote viewer".into())
    }

    fn on_host_file_event(&mut self, session_id: u64, fm: rdesk_core::protocol::FileMessage) {
        use rdesk_core::protocol::FileMessage;
        let peer = self.peer_label(session_id);
        fn find(
            v: &mut [HostTransferCard],
            session_id: u64,
            tid: u64,
        ) -> Option<&mut HostTransferCard> {
            v.iter_mut()
                .find(|t| t.session_id == session_id && t.transfer_id == tid && !t.outgoing)
        }
        match fm {
            FileMessage::Offer { transfer_id, target_path, file_name, total_size, start_offset, .. } => {
                self.host_transfers.retain(|t| !(t.session_id == session_id && t.transfer_id == transfer_id && !t.outgoing));
                self.host_transfers.push(HostTransferCard {
                    session_id,
                    transfer_id,
                    peer,
                    file_name: crate::files::sanitize_filename(&file_name),
                    total: total_size,
                    received: start_offset,
                    target: crate::files::resolve_target_path(&target_path),
                    outgoing: false,
                    state: TransferCardState::Receiving,
                    created: Instant::now(),
                    finished: None,
                });
            }
            FileMessage::ChunkAck { transfer_id, acked_offset } => {
                if let Some(t) = find(&mut self.host_transfers, session_id, transfer_id) {
                    t.received = acked_offset.min(t.total);
                }
            }
            FileMessage::Complete { transfer_id, .. } => {
                if let Some(t) = find(&mut self.host_transfers, session_id, transfer_id) {
                    t.received = t.total;
                    t.state = TransferCardState::Verifying(Instant::now());
                }
            }
            FileMessage::Cancel { transfer_id, reason } => {
                if let Some(t) = find(&mut self.host_transfers, session_id, transfer_id) {
                    t.finish(TransferCardState::Failed(reason));
                }
            }
            FileMessage::DownloadRequest { transfer_id, remote_path, .. } => {
                let path = PathBuf::from(&remote_path);
                let total = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or(remote_path);
                let mut card = HostTransferCard {
                    session_id,
                    transfer_id,
                    peer,
                    file_name: name,
                    total,
                    received: total,
                    target: path,
                    outgoing: true,
                    state: TransferCardState::Done,
                    created: Instant::now(),
                    finished: None,
                };
                card.finished = Some(Instant::now());
                self.host_transfers.push(card);
            }
            _ => {}
        }
        // Keep the stack short: drop the oldest finished cards first.
        while self.host_transfers.len() > 4 {
            let idx = self
                .host_transfers
                .iter()
                .position(|t| t.finished.is_some())
                .unwrap_or(0);
            self.host_transfers.remove(idx);
        }
    }

    /// Top-right stack of file transfer cards ("Phone is sending you photo.jpg").
    fn render_host_transfer_cards(&mut self, ctx: &egui::Context) {
        // Resolve verification: the host renames *.rdeskpart → target once the SHA-256 matches.
        for t in self.host_transfers.iter_mut() {
            if let TransferCardState::Verifying(since) = t.state {
                let mut part = t.target.as_os_str().to_os_string();
                part.push(".rdeskpart");
                if t.target.exists() && !Path::new(&part).exists() {
                    t.finish(TransferCardState::Done);
                } else if since.elapsed() > Duration::from_secs(8) {
                    t.finish(TransferCardState::Failed("file check failed (checksum mismatch)".into()));
                }
            }
        }
        // Finished cards fade away on their own after a while.
        self.host_transfers
            .retain(|t| t.finished.map_or(true, |f| f.elapsed() < Duration::from_secs(45)));
        self.host_cards_bottom = 0.0;
        if self.host_transfers.is_empty() {
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(250));

        let mut y = ctx.available_rect().top() + 70.0;
        let mut dismiss: Option<usize> = None;
        let mut hovered_any = false;
        // Newest card on top; each card is its own Area so it can slide in independently.
        for (i, t) in self.host_transfers.iter().enumerate().rev() {
            let slide = slide_offset(ctx, t.created, TRANSFER_CARD_W + 24.0);
            let area = egui::Area::new(egui::Id::new(("host_transfer_card", t.session_id, t.transfer_id, t.outgoing)))
                .order(egui::Order::Foreground)
                .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-16.0 + slide, y))
                .show(ctx, |ui| {
                    floating_frame().show(ui, |ui| {
                        ui.set_width(TRANSFER_CARD_W - 28.0);
                        if render_transfer_card(ui, t) {
                            dismiss = Some(i);
                        }
                    });
                });
            hovered_any |= area.response.contains_pointer();
            y += area.response.rect.height() + 10.0;
        }
        self.host_cards_bottom = y;
        // Hovering keeps finished cards on screen.
        if hovered_any {
            for t in self.host_transfers.iter_mut() {
                if t.finished.is_some() {
                    t.finished = Some(Instant::now());
                }
            }
        }
        if let Some(i) = dismiss {
            self.host_transfers.remove(i);
        }
    }

    /// Bottom-right chat panel that slides in from the right when a message arrives.
    fn render_host_chat_window(&mut self, ctx: &egui::Context) {
        if let Some(sid) = self.open_host_chat {
            self.host_chat_last_sid = Some(sid);
        }
        let Some(sid) = self.host_chat_last_sid else {
            return;
        };
        let open = self.open_host_chat.is_some();
        let t = ctx.animate_bool_with_time(egui::Id::new("host_chat_slide"), open, 0.22);
        if t <= 0.0 {
            if !open {
                self.host_chat_last_sid = None;
            }
            return;
        }
        // Ease-out cubic slide from beyond the right edge.
        let eased = 1.0 - (1.0 - t).powi(3);
        let panel_w = CHAT_PANEL_W + 28.0;
        let dx = (1.0 - eased) * (panel_w + 24.0);

        // Fit the message list into the space below the file cards (header + input ≈ 120 px).
        let screen = ctx.screen_rect();
        let top_limit = self.host_cards_bottom.max(ctx.available_rect().top() + 70.0);
        let chat_list_h = (screen.bottom() - 16.0 - top_limit - 160.0).clamp(100.0, CHAT_LIST_H);
        let mut send_text: Option<String> = None;
        let mut close = false;
        let peer = self.peer_label(sid);
        let peer_id = self
            .active_host_sessions
            .iter()
            .find(|s| s.session_id == sid)
            .map(|s| s.peer_id.to_string());
        egui::Area::new(egui::Id::new("host_chat_panel"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-16.0 + dx, -16.0))
            .show(ctx, |ui| {
                floating_frame().show(ui, |ui| {
                    ui.set_width(CHAT_PANEL_W);
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("●").color(egui::Color32::from_rgb(52, 211, 153)));
                        ui.vertical(|ui| {
                            ui.label(egui::RichText::new(format!("Chat · {peer}")).strong());
                            if let Some(id) = &peer_id {
                                ui.label(egui::RichText::new(id).small().weak());
                            }
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(egui::Button::new(egui::RichText::new("×").size(18.0)).frame(false))
                                .on_hover_text("Hide chat")
                                .clicked()
                            {
                                close = true;
                            }
                        });
                    });
                    ui.add_space(4.0);
                    let msgs = self.host_chats.get(&sid).map(|v| v.as_slice()).unwrap_or(&[]);
                    let draft = self.host_chat_drafts.entry(sid).or_default();
                    send_text = render_chat_panel(ui, msgs, &self.config.device_name, draft, "host_chat_scroll", chat_list_h);
                });
            });
        if t < 1.0 {
            ctx.request_repaint();
        }
        if let Some(txt) = send_text {
            let chat = ChatMessage {
                id: self.host_next_chat_id,
                sender_name: self.config.device_name.clone(),
                text: txt,
                timestamp_ms: chrono::Utc::now().timestamp_millis() as u64,
            };
            self.host_next_chat_id += 1;
            self.host_chats.entry(sid).or_default().push(chat.clone());
            if self.service_active {
                if let Some(tx) = &self.service_ipc_cmd_tx {
                    let _ = tx.send(crate::service::HostAgentCmdMsg::SendChat {
                        session_id: sid,
                        chat,
                    });
                }
            } else {
                self.net.send_host_message(sid, SessionMessage::Chat(chat));
            }
        }
        if close {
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
                ui.set_width(420.0);
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            egui::RichText::new(&req.client_name)
                                .size(19.0)
                                .strong()
                                .color(egui::Color32::WHITE),
                        );
                        ui.label(
                            egui::RichText::new(format!("DeskControl ID: {}", req.peer_id))
                                .monospace()
                                .color(egui::Color32::from_rgb(148, 163, 184)),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if req.otp_verified {
                            status_pill(
                                ui,
                                "OTP Verified",
                                egui::Color32::from_rgb(74, 222, 128),
                                egui::Color32::from_rgb(187, 247, 208),
                                egui::Color32::from_rgb(20, 50, 35),
                                egui::Color32::from_rgb(34, 120, 72),
                            );
                        } else {
                            status_pill(
                                ui,
                                "Manual Approval",
                                egui::Color32::from_rgb(251, 191, 36),
                                egui::Color32::from_rgb(254, 240, 138),
                                egui::Color32::from_rgb(55, 42, 16),
                                egui::Color32::from_rgb(146, 98, 22),
                            );
                        }
                    });
                });

                ui.add_space(10.0);
                egui::Frame::NONE
                    .fill(egui::Color32::from_rgb(15, 23, 42))
                    .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(37, 99, 235)))
                    .corner_radius(egui::CornerRadius::same(10))
                    .inner_margin(egui::Margin::symmetric(12, 10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            egui::RichText::new("END-TO-END SECURITY VERIFICATION")
                                .small()
                                .strong()
                                .color(egui::Color32::from_rgb(96, 165, 250)),
                        );
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.label("Session SAS:");
                            ui.label(
                                egui::RichText::new(&req.session_sas)
                                    .size(16.0)
                                    .strong()
                                    .monospace()
                                    .color(egui::Color32::WHITE),
                            );
                        });
                        ui.label(
                            egui::RichText::new(format!("Fingerprint: {}", req.fingerprint))
                                .small()
                                .monospace()
                                .color(egui::Color32::from_rgb(148, 163, 184)),
                        );
                    });

                ui.add_space(10.0);
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        egui::RichText::new("GRANTED PERMISSIONS")
                            .small()
                            .strong()
                            .color(egui::Color32::from_rgb(139, 148, 158)),
                    );
                    ui.add_space(4.0);
                    let perms = self
                        .consent_permissions
                        .entry(req.session_id)
                        .or_insert(req.requested_permissions);
                    ui.checkbox(&mut perms.allow_input, "Allow mouse and keyboard control");
                    ui.checkbox(&mut perms.allow_clipboard, "Allow clipboard sync");
                    ui.checkbox(&mut perms.allow_file_transfer, "Allow file transfer");
                    ui.checkbox(&mut perms.allow_audio, "Allow audio streaming");
                    ui.add_space(6.0);
                    let mut trust_now = self.consent_trust_peer.contains(&req.session_id);
                    if ui
                        .checkbox(
                            &mut trust_now,
                            format!("Trust {} for unattended access", req.peer_id),
                        )
                        .changed()
                    {
                        if trust_now {
                            self.consent_trust_peer.insert(req.session_id);
                        } else {
                            self.consent_trust_peer.remove(&req.session_id);
                        }
                    }
                });

                ui.add_space(12.0);
                ui.columns(2, |cols| {
                    let accept_btn = egui::Button::new(
                        egui::RichText::new("Accept Connection")
                            .strong()
                            .color(egui::Color32::WHITE),
                    )
                    .fill(egui::Color32::from_rgb(22, 163, 74));
                    if cols[0]
                        .add_sized([cols[0].available_width(), 36.0], accept_btn)
                        .clicked()
                    {
                        accepted = true;
                    }
                    let deny_btn = egui::Button::new(
                        egui::RichText::new("Deny")
                            .strong()
                            .color(egui::Color32::WHITE),
                    )
                    .fill(egui::Color32::from_rgb(220, 38, 38));
                    if cols[1]
                        .add_sized([cols[1].available_width(), 36.0], deny_btn)
                        .clicked()
                    {
                        denied = true;
                    }
                });
            });

        if accepted {
            let perms = self
                .consent_permissions
                .remove(&req.session_id)
                .unwrap_or(req.requested_permissions);
            if self.consent_trust_peer.remove(&req.session_id)
                && !self.config.trusted_peers.contains(&req.peer_id)
            {
                self.config.trusted_peers.push(req.peer_id);
                let _ = save_config(&self.data_dir, &self.config);
                self.net.update_config(self.config.clone());
            }
            self.pending_consents.remove(0);
            if self.service_active {
                if let Some(tx) = &self.service_ipc_cmd_tx {
                    let _ = tx.send(crate::service::HostAgentCmdMsg::RespondConsent {
                        session_id: req.session_id,
                        decision: ConsentDecision::Accept(perms),
                    });
                }
            } else {
                self.net
                    .respond_consent(req.session_id, ConsentDecision::Accept(perms));
            }
        } else if denied {
            self.consent_permissions.remove(&req.session_id);
            self.consent_trust_peer.remove(&req.session_id);
            self.pending_consents.remove(0);
            let decision = ConsentDecision::Deny("rejected by host user".into());
            if self.service_active {
                if let Some(tx) = &self.service_ipc_cmd_tx {
                    let _ = tx.send(crate::service::HostAgentCmdMsg::RespondConsent {
                        session_id: req.session_id,
                        decision,
                    });
                }
            } else {
                self.net.respond_consent(req.session_id, decision);
            }
        }
    }

    fn render_settings_window(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            return;
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.show_settings = false;
            return;
        }
        let screen = ctx.screen_rect();

        // Dimmed backdrop that also swallows clicks to the app underneath.
        egui::Area::new(egui::Id::new("settings_backdrop"))
            .order(egui::Order::Middle)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let resp = ui.allocate_rect(screen, egui::Sense::click());
                ui.painter().rect_filled(screen, 0.0, egui::Color32::from_black_alpha(150));
                if resp.clicked() {
                    self.show_settings = false;
                }
            });

        // Scales with the window: ~92% of it, clamped to a comfortable range.
        let size = egui::vec2(
            (screen.width() * 0.92).clamp(SETTINGS_MIN.x.min(screen.width() - 16.0), SETTINGS_MAX.x),
            (screen.height() * 0.92).clamp(SETTINGS_MIN.y.min(screen.height() - 16.0), SETTINGS_MAX.y),
        );
        let rect = egui::Rect::from_center_size(screen.center(), size);
        // Narrower tab menu on small windows leaves more room for the content.
        let sidebar_w = if size.x >= 760.0 { SETTINGS_SIDEBAR_W } else { 168.0 };

        let tabs: [(SettingsTab, &str, &str, &str); 5] = [
            (SettingsTab::Network, "⇄", "Network", "Device name, relay server, direct LAN port and account sync."),
            (SettingsTab::Security, "◈", "Security", "One-time passwords, unattended access, trusted peers and 2FA."),
            (SettingsTab::Streaming, "▶", "Streaming", "Video quality, frame rate and bandwidth for hosted sessions."),
            (SettingsTab::Service, "⚙", "Startup & Service", "Start at sign-in, and the background service for unattended access."),
            (SettingsTab::Updates, "↻", "Updates", "Check for and install new DeskControl versions."),
        ];

        egui::Area::new(egui::Id::new("settings_panel"))
            .order(egui::Order::Foreground)
            .fixed_pos(rect.min)
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(egui::Color32::from_rgb(17, 21, 28))
                    .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(48, 60, 82)))
                    .corner_radius(egui::CornerRadius::same(16))
                    .shadow(egui::Shadow {
                        offset: [0, 16],
                        blur: 40,
                        spread: 0,
                        color: egui::Color32::from_black_alpha(160),
                    })
                    .show(ui, |ui| {
                        ui.set_min_size(size);
                        ui.set_max_size(size);
                        ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                        ui.horizontal_top(|ui| {
                            // ── Sidebar (tab menu) ───────────────────────────────
                            ui.allocate_ui_with_layout(
                                egui::vec2(sidebar_w, size.y),
                                egui::Layout::top_down(egui::Align::Min),
                                |ui| {
                                    let r = egui::Rect::from_min_size(ui.max_rect().min, egui::vec2(sidebar_w, size.y));
                                    ui.painter().rect_filled(
                                        r,
                                        egui::CornerRadius { nw: 16, sw: 16, ne: 0, se: 0 },
                                        egui::Color32::from_rgb(13, 17, 23),
                                    );
                                    ui.painter().vline(
                                        r.right(),
                                        r.y_range(),
                                        egui::Stroke::new(1.0, egui::Color32::from_rgb(38, 48, 66)),
                                    );
                                    egui::Frame::NONE
                                        .inner_margin(egui::Margin { left: 12, right: 12, top: 18, bottom: 16 })
                                        .show(ui, |ui| {
                                            ui.set_width(sidebar_w - 24.0);
                                            ui.set_height(size.y - 34.0);
                                            ui.spacing_mut().item_spacing.y = 4.0;
                                            ui.label(egui::RichText::new("Settings").size(20.0).strong());
                                            ui.add_space(14.0);
                                            for (tab, icon, label, _) in tabs {
                                                if settings_nav_item(ui, icon, label, self.settings_tab == tab).clicked() {
                                                    self.settings_tab = tab;
                                                }
                                            }
                                            ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                                                ui.label(
                                                    egui::RichText::new(format!("DeskControl v{}", env!("CARGO_PKG_VERSION")))
                                                        .small()
                                                        .weak(),
                                                );
                                            });
                                        });
                                },
                            );

                            // ── Content (scrolls) ────────────────────────────────
                            let content_w = size.x - sidebar_w;
                            ui.allocate_ui_with_layout(
                                egui::vec2(content_w, size.y),
                                egui::Layout::top_down(egui::Align::Min),
                                |ui| {
                                    egui::Frame::NONE
                                        .inner_margin(egui::Margin { left: 24, right: 20, top: 18, bottom: 14 })
                                        .show(ui, |ui| {
                                            let inner_w = content_w - 44.0;
                                            ui.set_width(inner_w);
                                            ui.set_height(size.y - 32.0);
                                            ui.spacing_mut().item_spacing = egui::vec2(10.0, 8.0);
                                            let (_, _, title, desc) = tabs
                                                .iter()
                                                .find(|t| t.0 == self.settings_tab)
                                                .copied()
                                                .unwrap_or(tabs[0]);
                                            ui.horizontal(|ui| {
                                                ui.label(egui::RichText::new(title).size(22.0).strong());
                                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                                    if ui
                                                        .add(egui::Button::new(egui::RichText::new("×").size(20.0)).frame(false))
                                                        .on_hover_text("Close (Esc)")
                                                        .clicked()
                                                    {
                                                        self.show_settings = false;
                                                    }
                                                });
                                            });
                                            ui.add(egui::Label::new(egui::RichText::new(desc).weak()).wrap());
                                            ui.add_space(6.0);

                                            // Everything between header and footer scrolls.
                                            let footer_h = 62.0;
                                            let body_h = (ui.available_height() - footer_h).max(60.0);
                                            // `both`: wide rows scroll inside the tab instead of
                                            // stretching the panel past the window edge.
                                            egui::ScrollArea::both()
                                                .id_salt("settings_tab_scroll")
                                                .auto_shrink([false, false])
                                                .max_height(body_h)
                                                .min_scrolled_height(body_h)
                                                .max_width(inner_w)
                                                .show(ui, |ui| {
                                                    ui.set_min_width(inner_w - 14.0);
                                                    self.render_settings_tab_body(ui, ctx);
                                                    ui.add_space(8.0);
                                                });

                                            ui.add_space(4.0);
                                            ui.separator();
                                            ui.add_space(6.0);
                                            ui.horizontal(|ui| {
                                                if let Some(msg) = &self.settings_status {
                                                    let color = if msg.to_lowercase().contains("error") {
                                                        egui::Color32::from_rgb(248, 113, 113)
                                                    } else {
                                                        egui::Color32::from_rgb(74, 222, 128)
                                                    };
                                                    ui.colored_label(color, msg);
                                                }
                                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                                    ui.spacing_mut().item_spacing.x = 8.0;
                                                    let save_btn = egui::Button::new(
                                                        egui::RichText::new("Save Settings").strong().color(egui::Color32::WHITE),
                                                    )
                                                    .fill(egui::Color32::from_rgb(37, 99, 235));
                                                    if ui.add_sized([128.0, 34.0], save_btn).clicked() {
                                                        self.save_settings();
                                                    }
                                                    if ui.add_sized([84.0, 34.0], egui::Button::new("Close")).clicked() {
                                                        self.show_settings = false;
                                                    }
                                                });
                                            });
                                        });
                                },
                            );
                        });
                    });
            });
    }

    fn save_settings(&mut self) {
            self.config.relay_url = self.settings_relay_url.trim().to_string();
            if let Ok(port) = self.settings_direct_port.trim().parse::<u16>() {
                self.config.direct_tcp_port = port;
            }
            if !self.settings_device_name.trim().is_empty() {
                self.config.device_name =
                    self.settings_device_name.trim().to_string();
            }
            self.config.require_otp_for_attended = self.settings_require_otp;
            self.config.unattended_enabled = self.settings_unattended_enabled;
            self.config.unattended_trusted_only = self.settings_unattended_trusted_only;
            self.config.require_consent_for_unattended =
                self.settings_require_consent_unattended;
            self.config.check_updates = self.settings_check_updates;
            self.config.update_manifest_url =
                self.settings_update_url.trim().to_string();
            let wh = self.settings_webhook_url.trim().to_string();
            self.config.webhook_url = if wh.is_empty() { None } else { Some(wh) };

            let mut err = None;
            if !self.settings_new_password.is_empty() {
                if self.settings_new_password.chars().count() < 8 {
                    err = Some(
                        "Unattended password must be at least 8 characters."
                            .to_string(),
                    );
                } else {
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
            }
            if let Some(e) = err {
                self.settings_status = Some(e);
            } else if let Err(e) = save_config(&self.data_dir, &self.config) {
                self.settings_status = Some(format!("Save error: {e}"));
            } else {
                self.net.update_config(self.config.clone());
                self.settings_status = Some("Saved.".into());
                // The Windows service hosts this PC with its own copy of the
                // config; without a sync, unattended/password changes only
                // reach the GUI and remote peers get "unattended access disabled".
                #[cfg(windows)]
                if is_service_installed_and_running().0 {
                    self.service_status_cache = None;
                    self.settings_status = Some(
                        match launch_elevated_service_action(true, &self.data_dir) {
                            Ok(()) => "Saved. Syncing to the DeskControl service - accept the UAC prompt.".into(),
                            Err(e) => format!("Saved, but the service was NOT updated ({e}). Use Service > Install / Sync Service."),
                        },
                    );
                }
            }
    }

    fn render_settings_tab_body(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        match self.settings_tab {
            SettingsTab::Network => {
                ui.label(
                    egui::RichText::new("IDENTITY & NETWORK")
                        .small()
                        .strong()
                        .color(egui::Color32::from_rgb(139, 148, 158)),
                );
                ui.add_space(8.0);

                ui.label("Device Display Name");
                ui.add_sized(
                    [ui.available_width(), 30.0],
                    egui::TextEdit::singleline(&mut self.settings_device_name)
        .margin(egui::Margin::symmetric(10, 7)),
                );
                ui.add_space(10.0);

                ui.label("Rendezvous Relay WebSocket URL (ws:// or wss://)");
                ui.add_sized(
                    [ui.available_width(), 30.0],
                    egui::TextEdit::singleline(&mut self.settings_relay_url)
        .margin(egui::Margin::symmetric(10, 7)),
                );
                ui.label(
                    egui::RichText::new(
                        "Used for NAT traversal and peer discovery when peers are not on the same LAN.",
                    )
                    .small()
                    .color(egui::Color32::from_rgb(139, 148, 158)),
                );
                ui.add_space(10.0);

                ui.horizontal(|ui| {
                    ui.label("Direct LAN TCP Port:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.settings_direct_port)
        .margin(egui::Margin::symmetric(10, 7))
                            .desired_width(90.0),
                    );
                });
                ui.add_space(12.0);
                ui.separator();
                ui.add_space(8.0);
                ui.label(
                    egui::RichText::new("ACCOUNT & CENTRAL ADDRESS BOOK SYNC")
                        .small()
                        .strong()
                        .color(egui::Color32::from_rgb(139, 148, 158)),
                );
                ui.add_space(6.0);
                if let (Some(tok), Some(uname)) = (
                    self.config.account_token.clone(),
                    self.config.account_username.clone(),
                ) {
                    ui.horizontal(|ui| {
                        ui.label(format!("Signed in as: {uname}"));
                        if ui.button("Sync Address Book").clicked() {
                            let base = crate::audit::relay_ws_to_http_base(&self.settings_relay_url);
                            let peers_snap = self.config.recent_peers.clone();
                            let my_id = self.identity.peer_id.compact();
                            let my_name = self.config.device_name.clone();
                            let my_fp = self.identity.fingerprint();
                            let tx = self.account_tx.clone();
                            let ctx_c = ctx.clone();
                            self.rt.spawn(async move {
                                // Upload this device + local recent peers, then fetch merged list
                                let _ = crate::audit::http_json_call(
                                    "POST",
                                    &format!("{base}/api/devices"),
                                    Some(&tok),
                                    Some(&serde_json::json!({
                                        "peer_id": my_id,
                                        "alias": my_name,
                                        "mac_address": "",
                                        "fingerprint": my_fp
                                    }).to_string()),
                                ).await;
                                for p in peers_snap {
                                    let _ = crate::audit::http_json_call(
                                        "POST",
                                        &format!("{base}/api/devices"),
                                        Some(&tok),
                                        Some(&serde_json::json!({
                                            "peer_id": p.peer_id.compact(),
                                            "alias": p.alias,
                                            "mac_address": p.mac_address.unwrap_or_default(),
                                            "fingerprint": p.fingerprint.unwrap_or_default()
                                        }).to_string()),
                                    ).await;
                                }
                                match crate::audit::http_json_call("GET", &format!("{base}/api/devices"), Some(&tok), None).await {
                                    Ok((200, val)) => {
                                        let devs = val.get("devices").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                                        let n = devs.len();
                                        let _ = tx.send(Ok((None, None, devs, format!("Synced {n} devices from account."))));
                                    }
                                    Ok((_, val)) => {
                                        let err = val.get("error").and_then(|v| v.as_str()).unwrap_or("Sync failed").to_string();
                                        let _ = tx.send(Err(err));
                                    }
                                    Err(e) => { let _ = tx.send(Err(format!("Sync error: {e}"))); }
                                }
                                ctx_c.request_repaint();
                            });
                        }
                        if ui.button("Logout").clicked() {
                            self.config.account_token = None;
                            self.config.account_username = None;
                            let _ = save_config(&self.data_dir, &self.config);
                            self.settings_status = Some("Logged out.".into());
                        }
                    });
                } else {
                    ui.horizontal(|ui| {
                        ui.add_sized([150.0, 28.0], egui::TextEdit::singleline(&mut self.account_user_input)
        .margin(egui::Margin::symmetric(10, 7)).hint_text("Username"));
                        ui.add_sized([150.0, 28.0], egui::TextEdit::singleline(&mut self.account_pass_input)
        .margin(egui::Margin::symmetric(10, 7)).password(true).hint_text("Password"));
                        for (lbl, ep) in [("Login", "/api/login"), ("Register", "/api/register")] {
                            if ui.button(lbl).clicked() {
                                let base = crate::audit::relay_ws_to_http_base(&self.settings_relay_url);
                                let u = self.account_user_input.trim().to_string();
                                let p = self.account_pass_input.clone();
                                let tx = self.account_tx.clone();
                                let ctx_c = ctx.clone();
                                self.rt.spawn(async move {
                                    let body = serde_json::json!({ "username": u, "password": p }).to_string();
                                    match crate::audit::http_json_call("POST", &format!("{base}{ep}"), None, Some(&body)).await {
                                        Ok((200, val)) => {
                                            let tok = val.get("token").and_then(|v| v.as_str()).map(String::from);
                                            let uname = val.get("username").and_then(|v| v.as_str()).map(String::from);
                                            let devs = val.get("devices").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                                            let _ = tx.send(Ok((tok, uname, devs, format!("{lbl} succeeded!"))));
                                        }
                                        Ok((_, val)) => {
                                            let err = val.get("error").and_then(|v| v.as_str()).unwrap_or("Auth failed").to_string();
                                            let _ = tx.send(Err(err));
                                        }
                                        Err(e) => { let _ = tx.send(Err(format!("Auth error: {e}"))); }
                                    }
                                    ctx_c.request_repaint();
                                });
                            }
                        }
                    });
                }
            }

            SettingsTab::Security => {
                ui.label(
                    egui::RichText::new("ACCESS & AUTHENTICATION")
                        .small()
                        .strong()
                        .color(egui::Color32::from_rgb(139, 148, 158)),
                );
                ui.add_space(8.0);
                ui.checkbox(
                    &mut self.settings_require_otp,
                    "Require One-Time Password for attended connections",
                );
                ui.add_space(6.0);
                ui.checkbox(
                    &mut self.settings_unattended_enabled,
                    "Enable unattended access with permanent password",
                );
                ui.add_space(4.0);
                ui.checkbox(
                    &mut self.settings_unattended_trusted_only,
                    "Only allow Trusted Peers for unattended access",
                );
                ui.add_space(4.0);
                ui.checkbox(
                    &mut self.settings_require_consent_unattended,
                    "Require desktop Accept confirmation even for unattended",
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(format!(
                        "Trusted Peers: {}",
                        self.config.trusted_peers.len()
                    ));
                    ui.add_sized(
                        [130.0, 26.0],
                        egui::TextEdit::singleline(&mut self.settings_trusted_id_input)
        .margin(egui::Margin::symmetric(10, 7))
                            .hint_text("Peer ID to trust"),
                    );
                    if ui.button("Add Trust").clicked() {
                        if let Ok(pid) = self.settings_trusted_id_input.trim().parse::<PeerId>() {
                            if !self.config.trusted_peers.contains(&pid) {
                                self.config.trusted_peers.push(pid);
                            }
                            self.settings_trusted_id_input.clear();
                            self.settings_status = Some(format!("Trusted {pid}"));
                        } else {
                            self.settings_status = Some("Invalid Peer ID.".into());
                        }
                    }
                    if !self.config.trusted_peers.is_empty() && ui.button("Clear").clicked() {
                        self.config.trusted_peers.clear();
                        self.settings_status = Some("Cleared trusted peers.".into());
                    }
                });
                ui.add_space(12.0);
                ui.label(if self.config.unattended_password_hash.is_some() {
                    "Permanent Unattended Password (currently configured)"
                } else {
                    "Set Permanent Unattended Password (Argon2id)"
                });
                ui.add_sized(
                    [ui.available_width(), 30.0],
                    egui::TextEdit::singleline(&mut self.settings_new_password)
        .margin(egui::Margin::symmetric(10, 7))
                        .password(true)
                        .hint_text("Leave blank to keep existing password"),
                );
                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new("2FA AUTHENTICATOR (TOTP FOR UNATTENDED)")
                        .small()
                        .strong()
                        .color(egui::Color32::from_rgb(139, 148, 158)),
                );
                ui.add_space(4.0);
                if self.config.totp_enabled {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("2FA Enabled (Google/Microsoft Authenticator)")
                                .color(egui::Color32::from_rgb(74, 222, 128)),
                        );
                        if ui.button("Disable 2FA").clicked() {
                            self.config.totp_enabled = false;
                            self.config.totp_secret = None;
                            let _ = save_config(&self.data_dir, &self.config);
                            self.net.update_config(self.config.clone());
                            self.settings_status = Some("2FA disabled.".into());
                        }
                    });
                } else if let Some(sec) = self.config.totp_secret.clone() {
                    ui.horizontal(|ui| {
                        ui.label(format!("Secret: {sec}"));
                        if ui.button("Copy").clicked() {
                            ui.ctx().copy_text(sec.clone());
                            self.settings_status = Some("Copied 2FA secret.".into());
                        }
                        if ui.button("Open QR").clicked() {
                            let uri = rdesk_core::crypto::totp_otpauth_uri(&self.config.device_name, &sec);
                            let encoded: String = url::form_urlencoded::byte_serialize(uri.as_bytes()).collect();
                            let _ = webbrowser::open(&format!("https://api.qrserver.com/v1/create-qr-code/?size=220x220&data={encoded}"));
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.add_sized([140.0, 26.0], egui::TextEdit::singleline(&mut self.settings_totp_verify)
        .margin(egui::Margin::symmetric(10, 7)).hint_text("6-digit code"));
                        if ui.button("Verify & Enable 2FA").clicked() {
                            if rdesk_core::crypto::verify_totp(&sec, &self.settings_totp_verify) {
                                self.config.totp_enabled = true;
                                self.settings_totp_verify.clear();
                                let _ = save_config(&self.data_dir, &self.config);
                                self.net.update_config(self.config.clone());
                                self.settings_status = Some("2FA enabled!".into());
                            } else {
                                self.settings_status = Some("Invalid 6-digit TOTP code.".into());
                            }
                        }
                    });
                } else if ui.button("Setup 2FA (Generate Secret)").clicked() {
                    self.config.totp_secret = Some(rdesk_core::crypto::generate_totp_secret());
                    self.settings_status = Some("Scan QR or add secret in Authenticator, then verify.".into());
                }
                ui.add_space(10.0);
                ui.label("Security Alert Webhook URL (Discord / Telegram / Slack)");
                ui.add_sized(
                    [ui.available_width(), 30.0],
                    egui::TextEdit::singleline(&mut self.settings_webhook_url)
        .margin(egui::Margin::symmetric(10, 7))
                        .hint_text("https://discord.com/api/webhooks/... or https://api.telegram.org/bot.../sendMessage?chat_id=..."),
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("Test Webhook").clicked() {
                        let url = self.settings_webhook_url.trim().to_string();
                        if url.is_empty() {
                            self.settings_status = Some("Enter a Webhook URL first.".into());
                        } else {
                            let url_c = url.clone();
                            self.rt.spawn(async move {
                                let _ = crate::audit::send_webhook_alert(
                                    &url_c,
                                    "TestAlert",
                                    "Test notification from DeskControl",
                                )
                                .await;
                            });
                            self.settings_status = Some("Test webhook sent.".into());
                        }
                    }
                    if ui.button("Open Audit Log").clicked() {
                        let path = crate::audit::audit_log_path();
                        if !path.exists() {
                            crate::audit::append_audit_log("AuditLog", "Opened log file");
                        }
                        let _ = webbrowser::open(&format!("file:///{}", path.display()));
                    }
                });
                ui.add_space(8.0);
                ui.label(
                    egui::RichText::new(format!(
                        "Device Fingerprint: {}",
                        self.identity.fingerprint()
                    ))
                    .small()
                    .monospace()
                    .color(egui::Color32::from_rgb(139, 148, 158)),
                );
            }

            SettingsTab::Streaming => {
                ui.label(
                    egui::RichText::new("VIDEO & QUALITY PRESET")
                        .small()
                        .strong()
                        .color(egui::Color32::from_rgb(139, 148, 158)),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.label("Default Quality Preset:");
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
                ui.add_space(12.0);
                ui.label(
                    egui::RichText::new(
                        "Capture Engine: DXGI Desktop Duplication (multi-monitor)\n\
                         Codec Pipeline: Hardware/OpenH264 with lossless fallback\n\
                         Input & Clipboard: Unicode Thai/EN + bidirectional sync",
                    )
                    .small()
                    .color(egui::Color32::from_rgb(156, 163, 175)),
                );
            }

            SettingsTab::Service => {
                ui.label(
                    egui::RichText::new("STARTUP")
                        .small()
                        .strong()
                        .color(egui::Color32::from_rgb(139, 148, 158)),
                );
                ui.add_space(8.0);
                if crate::autostart::supported() {
                    let label = if cfg!(windows) {
                        "Start DeskControl when I sign in to Windows (runs in the tray)"
                    } else {
                        "Open DeskControl when I log in to this Mac"
                    };
                    if ui.checkbox(&mut self.autostart_enabled, label).changed() {
                        let want = self.autostart_enabled;
                        match crate::autostart::set_enabled(want) {
                            Ok(()) => {
                                self.autostart_status = Some(
                                    if want { "Start at sign-in: on" } else { "Start at sign-in: off" }.into(),
                                );
                                if !self.config.autostart_initialized {
                                    self.config.autostart_initialized = true;
                                    let _ = save_config(&self.data_dir, &self.config);
                                }
                            }
                            Err(e) => {
                                self.autostart_enabled = crate::autostart::is_enabled();
                                self.autostart_status = Some(format!("Could not change start at sign-in: {e:#}"));
                            }
                        }
                    }
                    if let Some(st) = &self.autostart_status {
                        ui.weak(st);
                    }
                } else {
                    ui.weak("Start at sign-in is not available on this platform.");
                }
                ui.add_space(16.0);
                ui.label(
                    egui::RichText::new("WINDOWS UNATTENDED SERVICE")
                        .small()
                        .strong()
                        .color(egui::Color32::from_rgb(139, 148, 158)),
                );
                ui.add_space(8.0);
                #[cfg(windows)]
                {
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
                    ui.horizontal(|ui| {
                        if installed && running {
                            status_pill(
                                ui,
                                "Installed & Running (Pre-login active)",
                                egui::Color32::from_rgb(74, 222, 128),
                                egui::Color32::from_rgb(187, 247, 208),
                                egui::Color32::from_rgb(20, 50, 35),
                                egui::Color32::from_rgb(34, 120, 72),
                            );
                        } else if installed {
                            status_pill(
                                ui,
                                "Installed (Stopped)",
                                egui::Color32::from_rgb(251, 191, 36),
                                egui::Color32::from_rgb(254, 240, 138),
                                egui::Color32::from_rgb(55, 42, 16),
                                egui::Color32::from_rgb(146, 98, 22),
                            );
                        } else {
                            status_pill(
                                ui,
                                "Not Installed",
                                egui::Color32::from_rgb(156, 163, 175),
                                egui::Color32::from_rgb(209, 213, 219),
                                egui::Color32::from_rgb(31, 41, 55),
                                egui::Color32::from_rgb(55, 65, 81),
                            );
                        }
                    });
                    ui.add_space(10.0);
                    ui.label(
                        egui::RichText::new(
                            "Installing the background service lets you access this PC from the Windows lock screen, login screen, and UAC prompts.",
                        )
                        .small()
                        .color(egui::Color32::from_rgb(156, 163, 175)),
                    );
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if ui
                            .button("Install / Sync Service (Admin)")
                            .on_hover_text("Installs DeskControl Windows service and syncs your ID & password config")
                            .clicked()
                        {
                            let _ = save_config(&self.data_dir, &self.config);
                            self.net.set_viewer_only_relay(true);
                            match launch_elevated_service_action(true, &self.data_dir) {
                                Ok(()) => {
                                    self.service_status_cache = None;
                                    self.settings_status = Some(
                                        "Service installation triggered (accept UAC prompt).".into(),
                                    );
                                }
                                Err(e) => {
                                    self.settings_status =
                                        Some(format!("Service install error: {e}"));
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
                #[cfg(not(windows))]
                {
                    ui.weak("Windows Service management is only available on Windows.");
                }
            }

            SettingsTab::Updates => {
                ui.label(
                    egui::RichText::new("SOFTWARE UPDATES")
                        .small()
                        .strong()
                        .color(egui::Color32::from_rgb(139, 148, 158)),
                );
                ui.add_space(8.0);
                ui.label(format!("Installed Version: v{}", env!("CARGO_PKG_VERSION")));
                ui.add_space(6.0);
                ui.checkbox(
                    &mut self.settings_check_updates,
                    "Automatically check for new DeskControl versions on startup",
                );
                ui.add_space(10.0);
                ui.label("Update Manifest / GitHub Releases API URL");
                ui.add_sized(
                    [ui.available_width(), 30.0],
                    egui::TextEdit::singleline(&mut self.settings_update_url)
        .margin(egui::Margin::symmetric(10, 7)),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let check_btn = ui.add_enabled(
                        !self.update_checking,
                        egui::Button::new(if self.update_checking {
                            "Checking..."
                        } else {
                            "Check for Updates Now"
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
            }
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
                let container_w = ui.available_width().min(1120.0);
                let side_pad = ((ui.available_width() - container_w) * 0.5).max(0.0);
                ui.horizontal(|outer| {
                    if side_pad > 0.0 {
                        outer.add_space(side_pad);
                    }
                    outer.vertical(|ui| {
                        ui.set_width(container_w);

                        // Top Brand & Relay Status Header
                        ui.horizontal(|ui| {
                            if let Some(logo) = &self.logo_texture {
                                ui.add(egui::Image::from_texture((
                                    logo.id(),
                                    egui::vec2(38.0, 38.0),
                                )));
                            }
                            ui.add_space(4.0);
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
                                ui.label(
                                    egui::RichText::new(format!(
                                        "Encrypted Remote Desktop  ·  {}",
                                        self.config.device_name
                                    ))
                                    .small()
                                    .color(egui::Color32::from_rgb(139, 148, 158)),
                                );
                            });

                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let exit_btn = egui::Button::new(
                                    egui::RichText::new("Exit")
                                        .small()
                                        .color(egui::Color32::from_rgb(248, 113, 113)),
                                )
                                .fill(egui::Color32::from_rgb(40, 22, 26));
                                if ui
                                    .add_sized([54.0, 30.0], exit_btn)
                                    .on_hover_text("Quit DeskControl completely (closing window minimizes to tray)")
                                    .clicked()
                                {
                                    self.allow_quit = true;
                                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                                }
                                let settings_btn = egui::Button::new("Settings")
                                    .fill(egui::Color32::from_rgb(30, 36, 48));
                                if ui.add_sized([84.0, 30.0], settings_btn).clicked() {
                                    self.settings_status = None;
                                    self.show_settings = true;
                                }
                                if !self.viewer_sessions.is_empty() {
                                    let back_btn = egui::Button::new(
                                        egui::RichText::new(format!(
                                            "Sessions ({})",
                                            self.viewer_sessions.len()
                                        ))
                                        .strong()
                                        .color(egui::Color32::WHITE),
                                    )
                                    .fill(egui::Color32::from_rgb(37, 99, 235));
                                    if ui.add_sized([108.0, 30.0], back_btn).clicked() {
                                        self.active_viewer_tab = Some(0);
                                    }
                                }
                                if self.pending_reconnect.is_some()
                                    && ui.button("Cancel Reconnect").clicked()
                                {
                                    self.pending_reconnect = None;
                                    self.connect_error = Some("Auto-reconnect cancelled.".into());
                                }
                                if self.service_active {
                                    ui.scope(|ui| {
                                        status_pill(
                                            ui,
                                            "Service Host",
                                            egui::Color32::from_rgb(52, 211, 153),
                                            egui::Color32::from_rgb(167, 243, 208),
                                            egui::Color32::from_rgb(16, 42, 34),
                                            egui::Color32::from_rgb(30, 90, 68),
                                        );
                                    })
                                    .response
                                    .on_hover_text(
                                        "Windows Service is hosting your DeskControl ID in background",
                                    );
                                }
                                match &self.relay_status {
                                    RelayStatus::Online { observed_addr } => {
                                        let label = if self.service_active {
                                            "Viewer Ready"
                                        } else {
                                            "Ready"
                                        };
                                        let tip = observed_addr
                                            .map(|a| format!("Connected via relay ({a})"))
                                            .unwrap_or_else(|| "Connected to relay".into());
                                        ui.scope(|ui| {
                                            status_pill(
                                                ui,
                                                label,
                                                egui::Color32::from_rgb(52, 211, 153),
                                                egui::Color32::from_rgb(167, 243, 208),
                                                egui::Color32::from_rgb(16, 42, 34),
                                                egui::Color32::from_rgb(30, 90, 68),
                                            );
                                        })
                                        .response
                                        .on_hover_text(tip);
                                    }
                                    RelayStatus::Connecting => {
                                        status_pill(
                                            ui,
                                            "Connecting...",
                                            egui::Color32::from_rgb(251, 191, 36),
                                            egui::Color32::from_rgb(254, 240, 138),
                                            egui::Color32::from_rgb(48, 38, 16),
                                            egui::Color32::from_rgb(120, 88, 22),
                                        );
                                    }
                                    RelayStatus::Disconnected => {
                                        status_pill(
                                            ui,
                                            "Offline",
                                            egui::Color32::from_rgb(248, 113, 113),
                                            egui::Color32::from_rgb(254, 202, 202),
                                            egui::Color32::from_rgb(52, 22, 26),
                                            egui::Color32::from_rgb(127, 29, 29),
                                        );
                                    }
                                    RelayStatus::Error(e) => {
                                        ui.scope(|ui| {
                                            status_pill(
                                                ui,
                                                "Relay Error",
                                                egui::Color32::from_rgb(248, 113, 113),
                                                egui::Color32::from_rgb(254, 202, 202),
                                                egui::Color32::from_rgb(52, 22, 26),
                                                egui::Color32::from_rgb(127, 29, 29),
                                            );
                                        })
                                        .response
                                        .on_hover_text(e);
                                    }
                                }
                            });
                        });

                        // Update suggestion banner when a new version is detected
                        if !self.update_dismissed {
                            if let Some(info) = self.update_available.clone() {
                                ui.add_space(12.0);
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
                                                    let inst_btn = egui::Button::new(
                                                        egui::RichText::new(if self.self_updating {
                                                            "Updating..."
                                                        } else {
                                                            "Install Update"
                                                        })
                                                        .strong()
                                                        .color(egui::Color32::WHITE),
                                                    )
                                                    .fill(egui::Color32::from_rgb(22, 163, 74));
                                                    // In-place install only exists for the Windows .exe;
                                                    // other platforms download the installer instead.
                                                    if cfg!(windows)
                                                        && ui
                                                            .add_enabled(!self.self_updating, inst_btn)
                                                            .clicked()
                                                    {
                                                        self.self_updating = true;
                                                        let url = info.download_url.clone();
                                                        let tx = self.self_update_tx.clone();
                                                        let ctx_up = ctx.clone();
                                                        self.rt.spawn(async move {
                                                            let res =
                                                                download_and_schedule_self_update(&url)
                                                                    .await
                                                                    .map_err(|e| e.to_string());
                                                            let _ = tx.send(res);
                                                            ctx_up.request_repaint();
                                                        });
                                                    }
                                                    let dl_btn = egui::Button::new(
                                                        egui::RichText::new("Download")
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
                                ui.set_min_height(192.0);
                                ui.label(
                                    egui::RichText::new("THIS DEVICE · YOUR DESKCONTROL ID")
                                        .small()
                                        .strong()
                                        .color(egui::Color32::from_rgb(139, 148, 158)),
                                );
                                ui.add_space(6.0);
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
                        ui.set_min_height(192.0);
                        ui.label(
                            egui::RichText::new("CONNECT TO REMOTE PC")
                                .small()
                                .strong()
                                .color(egui::Color32::from_rgb(139, 148, 158)),
                        );
                        ui.add_space(6.0);
                        let resp = ui.add_sized(
                            [ui.available_width(), 34.0],
                            egui::TextEdit::singleline(&mut self.remote_id_input)
                    .margin(egui::Margin::symmetric(10, 7))
                                .hint_text("123 456 789")
                                .font(egui::FontId::new(18.0, egui::FontFamily::Monospace)),
                        );
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            ui.add_sized(
                                [(ui.available_width() - 115.0).max(120.0), 30.0],
                                egui::TextEdit::singleline(&mut self.remote_password_input)
                    .margin(egui::Margin::symmetric(10, 7))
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
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("RECENT CONNECTIONS")
                            .small()
                            .strong()
                            .color(egui::Color32::from_rgb(139, 148, 158)),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let fav_active = self.recent_filter == RecentFilter::Favorites;
                        let fav_btn = egui::Button::new(
                            egui::RichText::new("Favorites ★").small().color(if fav_active {
                                egui::Color32::WHITE
                            } else {
                                egui::Color32::from_rgb(160, 174, 192)
                            }),
                        )
                        .fill(if fav_active {
                            egui::Color32::from_rgb(37, 99, 235)
                        } else {
                            egui::Color32::from_rgb(28, 34, 46)
                        });
                        if ui.add(fav_btn).clicked() {
                            self.recent_filter = RecentFilter::Favorites;
                        }

                        let all_active = self.recent_filter == RecentFilter::All;
                        let all_btn = egui::Button::new(
                            egui::RichText::new("All").small().color(if all_active {
                                egui::Color32::WHITE
                            } else {
                                egui::Color32::from_rgb(160, 174, 192)
                            }),
                        )
                        .fill(if all_active {
                            egui::Color32::from_rgb(37, 99, 235)
                        } else {
                            egui::Color32::from_rgb(28, 34, 46)
                        });
                        if ui.add(all_btn).clicked() {
                            self.recent_filter = RecentFilter::All;
                        }

                        ui.add(
                            egui::TextEdit::singleline(&mut self.recent_search)
                    .margin(egui::Margin::symmetric(10, 7))
                                .hint_text("Search alias or ID...")
                                .desired_width(170.0),
                        );
                    });
                });
                ui.add_space(8.0);

                let q = self.recent_search.trim().to_lowercase();
                let filtered_peers: Vec<_> = self
                    .config
                    .recent_peers
                    .iter()
                    .filter(|p| {
                        if self.recent_filter == RecentFilter::Favorites && !p.favorite {
                            return false;
                        }
                        if q.is_empty() {
                            return true;
                        }
                        p.alias.to_lowercase().contains(&q)
                            || p.peer_id.to_string().contains(&q)
                            || p.peer_id.compact().contains(&q)
                    })
                    .cloned()
                    .collect();

                if let Some((msg, at)) = &self.wol_status {
                    if at.elapsed() < Duration::from_secs(4) {
                        ui.colored_label(egui::Color32::from_rgb(96, 165, 250), msg);
                        ui.add_space(4.0);
                    }
                }

                if self.config.recent_peers.is_empty() {
                    card_frame().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.weak("No recent connections yet. Enter a Remote ID above to start a session.");
                    });
                } else if filtered_peers.is_empty() {
                    card_frame().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.weak("No matching peers for the current filter.");
                    });
                } else {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        let mut connect_to: Option<PeerId> = None;
                        let mut toggle_fav: Option<PeerId> = None;
                        let mut save_alias: Option<(PeerId, String)> = None;
                        let mut save_mac: Option<(PeerId, String)> = None;
                        let mut wake_mac: Option<(String, String)> = None;
                        let mut remove_id: Option<PeerId> = None;

                        for peer in &filtered_peers {
                            let is_online = self.online_peers.contains(&peer.peer_id);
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
                    .margin(egui::Margin::symmetric(10, 7))
                                                    .desired_width(180.0),
                                            );
                                            if ui.button("Save").clicked() {
                                                save_alias =
                                                    Some((peer.peer_id, self.alias_draft.clone()));
                                            }
                                            if ui.button("Cancel").clicked() {
                                                self.editing_alias_for = None;
                                            }
                                        } else if self.editing_mac_for == Some(peer.peer_id) {
                                            ui.add(
                                                egui::TextEdit::singleline(&mut self.mac_draft)
                    .margin(egui::Margin::symmetric(10, 7))
                                                    .hint_text("AA:BB:CC:DD:EE:FF")
                                                    .desired_width(160.0),
                                            );
                                            if ui.button("Save MAC").clicked() {
                                                save_mac =
                                                    Some((peer.peer_id, self.mac_draft.clone()));
                                            }
                                            if ui.button("Cancel").clicked() {
                                                self.editing_mac_for = None;
                                            }
                                        } else {
                                            ui.vertical(|ui| {
                                                ui.horizontal(|ui| {
                                                    let dot_col = if is_online {
                                                        egui::Color32::from_rgb(52, 211, 153)
                                                    } else {
                                                        egui::Color32::from_rgb(107, 114, 128)
                                                    };
                                                    ui.label(
                                                        egui::RichText::new("●")
                                                            .size(10.0)
                                                            .color(dot_col),
                                                    )
                                                    .on_hover_text(if is_online {
                                                        "Online on relay"
                                                    } else {
                                                        "Offline"
                                                    });
                                                    ui.strong(&peer.alias);
                                                });
                                                let fp = peer
                                                    .fingerprint
                                                    .as_deref()
                                                    .unwrap_or("unverified");
                                                let mac_info = peer
                                                    .mac_address
                                                    .as_deref()
                                                    .map(|m| format!("  ·  MAC: {m}"))
                                                    .unwrap_or_default();
                                                ui.label(
                                                    egui::RichText::new(format!(
                                                        "{}  ·  FP: {}{}",
                                                        peer.peer_id, fp, mac_info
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
                                                if ui.button("MAC").on_hover_text("Set MAC address for Wake-on-LAN").clicked() {
                                                    self.editing_mac_for = Some(peer.peer_id);
                                                    self.mac_draft = peer
                                                        .mac_address
                                                        .clone()
                                                        .unwrap_or_default();
                                                }
                                                if let Some(mac) = &peer.mac_address {
                                                    if !mac.trim().is_empty()
                                                        && ui
                                                            .button("WoL")
                                                            .on_hover_text("Send Wake-on-LAN magic packet")
                                                            .clicked()
                                                    {
                                                        wake_mac = Some((
                                                            peer.alias.clone(),
                                                            mac.clone(),
                                                        ));
                                                    }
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
                    if let Some((pid, mac)) = save_mac {
                        if let Some(p) = self
                            .config
                            .recent_peers
                            .iter_mut()
                            .find(|p| p.peer_id == pid)
                        {
                            let trimmed = mac.trim().to_string();
                            p.mac_address = if trimmed.is_empty() { None } else { Some(trimmed) };
                        }
                        self.editing_mac_for = None;
                        let _ = save_config(&self.data_dir, &self.config);
                    }
                    if let Some((alias, mac)) = wake_mac {
                        match send_wol_packet(&mac) {
                            Ok(()) => {
                                self.wol_status = Some((
                                    format!("Sent Wake-on-LAN packet to {alias} ({mac})"),
                                    Instant::now(),
                                ));
                            }
                            Err(e) => {
                                self.wol_status = Some((format!("WoL error: {e}"), Instant::now()));
                            }
                        }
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
                });
            });
    }

    fn render_viewer_session(&mut self, ctx: &egui::Context) {
        let mut switch_to_tab: Option<usize> = None;
        let mut close_tab_idx: Option<usize> = None;
        let mut go_home = false;

        let active_fullscreen = self
            .active_viewer_tab
            .and_then(|i| self.viewer_sessions.get(i))
            .map(|s| s.fullscreen)
            .unwrap_or(false);

        if !active_fullscreen {
            egui::TopBottomPanel::top("viewer_tabs_bar")
                .frame(
                    egui::Frame::NONE
                        .fill(egui::Color32::from_rgb(12, 15, 22))
                        .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(30, 38, 52)))
                        .inner_margin(egui::Margin::symmetric(10, 5)),
                )
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        let home_btn = egui::Button::new(
                            egui::RichText::new("+ Home")
                                .small()
                                .strong()
                                .color(egui::Color32::from_rgb(147, 197, 253)),
                        )
                        .fill(egui::Color32::from_rgb(24, 32, 48));
                        if ui
                            .add(home_btn)
                            .on_hover_text("Return to Home / start another session without disconnecting")
                            .clicked()
                        {
                            go_home = true;
                        }
                        ui.separator();
                        for (idx, sess) in self.viewer_sessions.iter().enumerate() {
                            let is_active = self.active_viewer_tab == Some(idx);
                            let dot = if sess.connected { "●" } else { "◐" };
                            let dot_col = if sess.connected {
                                egui::Color32::from_rgb(52, 211, 153)
                            } else {
                                egui::Color32::from_rgb(251, 191, 36)
                            };
                            let title = if sess.host_name.is_empty() {
                                format!("{}", sess.target_id)
                            } else {
                                sess.host_name.clone()
                            };
                            let bg = if is_active {
                                egui::Color32::from_rgb(37, 99, 235)
                            } else {
                                egui::Color32::from_rgb(24, 29, 39)
                            };
                            egui::Frame::NONE
                                .fill(bg)
                                .corner_radius(egui::CornerRadius::same(6))
                                .inner_margin(egui::Margin::symmetric(8, 3))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 5.0;
                                        ui.label(egui::RichText::new(dot).size(10.0).color(dot_col));
                                        if ui
                                            .add(
                                                egui::Label::new(
                                                    egui::RichText::new(&title)
                                                        .small()
                                                        .strong()
                                                        .color(egui::Color32::WHITE),
                                                )
                                                .sense(egui::Sense::click()),
                                            )
                                            .clicked()
                                        {
                                            switch_to_tab = Some(idx);
                                        }
                                        if ui
                                            .add(
                                                egui::Button::new(
                                                    egui::RichText::new("×")
                                                        .small()
                                                        .color(egui::Color32::from_rgb(203, 213, 225)),
                                                )
                                                .frame(false),
                                            )
                                            .clicked()
                                        {
                                            close_tab_idx = Some(idx);
                                        }
                                    });
                                });
                        }
                    });
                });
        }

        if let Some(idx) = switch_to_tab {
            self.active_viewer_tab = Some(idx);
        }
        if let Some(cidx) = close_tab_idx {
            if let Some(sess) = self.viewer_sessions.get(cidx) {
                if let Some(sid) = sess.session_id {
                    self.net.disconnect_viewer(sid);
                }
            }
            self.viewer_sessions.remove(cidx);
            if self.viewer_sessions.is_empty() {
                self.active_viewer_tab = None;
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                return;
            } else if let Some(cur) = self.active_viewer_tab {
                if cur >= self.viewer_sessions.len() {
                    self.active_viewer_tab = Some(self.viewer_sessions.len() - 1);
                }
            }
        }
        if go_home {
            self.active_viewer_tab = None;
            return;
        }

        let Some(tab_idx) = self.active_viewer_tab else {
            return;
        };
        let Some(vs) = self.viewer_sessions.get_mut(tab_idx) else {
            return;
        };

        if ctx.input(|i| i.key_pressed(egui::Key::F11)) {
            vs.fullscreen = !vs.fullscreen;
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(vs.fullscreen));
        }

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
                        .fill(egui::Color32::from_rgba_unmultiplied(18, 22, 30, 244))
                        .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(38, 48, 66)))
                        .inner_margin(egui::Margin::symmetric(14, 7)),
                )
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        let label = if vs.host_name.is_empty() {
                            format!("{}", vs.target_id)
                        } else {
                            format!("{} ({})", vs.host_name, vs.target_id)
                        };
                        ui.label(
                            egui::RichText::new(label)
                                .strong()
                                .color(egui::Color32::WHITE),
                        );

                        // Quality indicator pill
                        let q_color = match (vs.rtt_ms, vs.current_fps) {
                            (Some(rtt), fps) if rtt < 80 && fps >= 15.0 => {
                                egui::Color32::from_rgb(52, 211, 153)
                            }
                            (Some(rtt), fps) if rtt < 180 && fps >= 6.0 => {
                                egui::Color32::from_rgb(251, 191, 36)
                            }
                            _ if vs.connected => egui::Color32::from_rgb(248, 113, 113),
                            _ => egui::Color32::from_rgb(156, 163, 175),
                        };
                        let rtt_str = vs
                            .rtt_ms
                            .map(|r| format!("{r}ms"))
                            .unwrap_or_else(|| "--".into());
                        let trans_str = vs
                            .transport
                            .map(|t| t.to_string())
                            .unwrap_or_else(|| "Connecting".into());
                        status_pill(
                            ui,
                            &format!(
                                "{} · {:.0} fps · {} kbps · {}",
                                rtt_str, vs.current_fps, vs.current_kbps, trans_str
                            ),
                            q_color,
                            egui::Color32::from_rgb(226, 232, 240),
                            egui::Color32::from_rgb(24, 30, 42),
                            egui::Color32::from_rgb(45, 55, 72),
                        );

                        if let Some(peer) = &vs.peer {
                            ui.label(
                                egui::RichText::new(format!("SAS {}", peer.session_sas))
                                    .small()
                                    .monospace()
                                    .color(egui::Color32::from_rgb(147, 197, 253)),
                            )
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

                        let is_member = vs.is_share_member();
                        if ui
                            .add_enabled(!is_member, egui::Checkbox::new(&mut vs.view_only, "View-Only"))
                            .on_disabled_hover_text("The session owner decides who has control")
                            .changed()
                        {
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
                        if vs.connected {
                            let scale_lbl = if vs.scale_one_to_one { "1:1" } else { "Fit" };
                            if ui
                                .button(scale_lbl)
                                .on_hover_text("Toggle Fit-to-Window vs 1:1 Original pixel scaling")
                                .clicked()
                            {
                                vs.scale_one_to_one = !vs.scale_one_to_one;
                            }
                            let fs_lbl = if vs.fullscreen { "Exit Full" } else { "Full" };
                            if ui
                                .button(fs_lbl)
                                .on_hover_text("Toggle Fullscreen (F11)")
                                .clicked()
                            {
                                vs.fullscreen = !vs.fullscreen;
                                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(
                                    vs.fullscreen,
                                ));
                            }
                            let mut q_changed = false;
                            let q_label = match vs.quality_preset {
                                QualityPreset::Auto => "Q: Auto",
                                QualityPreset::High => "Q: High",
                                QualityPreset::Balanced => "Q: Balanced",
                                QualityPreset::LowBandwidth => "Q: Low",
                            };
                            egui::ComboBox::from_id_salt(("viewer_quality", vs.target_id.0))
                                .selected_text(q_label)
                                .width(92.0)
                                .show_ui(ui, |ui| {
                                    q_changed |= ui
                                        .selectable_value(
                                            &mut vs.quality_preset,
                                            QualityPreset::Auto,
                                            "Auto",
                                        )
                                        .changed();
                                    q_changed |= ui
                                        .selectable_value(
                                            &mut vs.quality_preset,
                                            QualityPreset::High,
                                            "High",
                                        )
                                        .changed();
                                    q_changed |= ui
                                        .selectable_value(
                                            &mut vs.quality_preset,
                                            QualityPreset::Balanced,
                                            "Balanced",
                                        )
                                        .changed();
                                    q_changed |= ui
                                        .selectable_value(
                                            &mut vs.quality_preset,
                                            QualityPreset::LowBandwidth,
                                            "Low Bandwidth",
                                        )
                                        .changed();
                                });
                            if q_changed {
                                if let Some(sid) = vs.session_id {
                                    let (kbps, fps) = match vs.quality_preset {
                                        QualityPreset::Auto => (0, 0),
                                        QualityPreset::High => (12000, 60),
                                        QualityPreset::Balanced => (4500, 30),
                                        QualityPreset::LowBandwidth => (1200, 15),
                                    };
                                    self.net.send_viewer_message(
                                        sid,
                                        SessionMessage::QualityFeedback {
                                            rtt_ms: vs.rtt_ms.unwrap_or(0),
                                            decode_fps: vs.current_fps,
                                            target_bitrate_kbps: kbps,
                                            target_fps: fps,
                                        },
                                    );
                                    self.net
                                        .send_viewer_message(sid, SessionMessage::RequestKeyframe);
                                }
                            }
                        }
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
                        if vs.connected {
                            if let Some(st) = vs.share.clone().filter(|st| st.you != 0) {
                                // Member: whose session, who controls, raise hand / hand back.
                                let has_control = st.controller == Some(st.you);
                                let holder = match st.controller {
                                    Some(id) if id == st.you => "You have control".to_string(),
                                    Some(id) => st
                                        .members
                                        .iter()
                                        .find(|m| m.member_id == id)
                                        .map(|m| format!("{} has control", m.name))
                                        .unwrap_or_else(|| "Someone has control".into()),
                                    None => format!("{} has control", st.owner_name),
                                };
                                ui.label(
                                    egui::RichText::new(format!("Shared by {} · {holder}", st.owner_name))
                                        .small()
                                        .color(egui::Color32::from_rgb(147, 197, 253)),
                                );
                                let me_waiting = st
                                    .members
                                    .iter()
                                    .any(|m| m.member_id == st.you && m.wants_control);
                                if let Some(sid) = vs.session_id {
                                    if has_control {
                                        if ui.button("Release control").clicked() {
                                            self.net.send_viewer_message(sid, SessionMessage::ShareReleaseControl);
                                        }
                                    } else if me_waiting {
                                        ui.add_enabled(false, egui::Button::new("Waiting for control…"));
                                    } else if ui.button("Request control").clicked() {
                                        self.net.send_viewer_message(sid, SessionMessage::ShareRequestControl);
                                    }
                                }
                            } else {
                                // Owner: open the share panel (badge = people waiting to join or for control).
                                let waiting = vs
                                    .share
                                    .as_ref()
                                    .map(|st| st.members.iter().filter(|m| !m.admitted || m.wants_control).count())
                                    .unwrap_or(0);
                                let label = match (&vs.share, waiting) {
                                    (Some(_), n) if n > 0 => format!("Shared ({n})"),
                                    (Some(st), _) => format!("Shared · {}", st.members.iter().filter(|m| m.admitted).count()),
                                    (None, _) => "Share".into(),
                                };
                                ui.toggle_value(&mut vs.show_share, label)
                                    .on_hover_text("Let others in your meeting watch or control this session");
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
                    let (rect, canvas_resp) = if vs.scale_one_to_one {
                        let mut out_rect = egui::Rect::NOTHING;
                        let mut out_resp = None;
                        egui::ScrollArea::both()
                            .id_salt(("viewer_scroll_1to1", vs.target_id.0))
                            .show(ui, |ui| {
                                let draw_size = egui::vec2(fw as f32, fh as f32);
                                let (r, resp) =
                                    ui.allocate_exact_size(draw_size, egui::Sense::click_and_drag());
                                ui.painter().image(
                                    tex.id(),
                                    r,
                                    egui::Rect::from_min_max(
                                        egui::pos2(0.0, 0.0),
                                        egui::pos2(1.0, 1.0),
                                    ),
                                    egui::Color32::WHITE,
                                );
                                out_rect = r;
                                out_resp = Some(resp);
                            });
                        (out_rect, out_resp.unwrap())
                    } else {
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
                        (rect, canvas_resp)
                    };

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
                            // On a Mac viewer, Command acts as the remote Ctrl key (⌘C → Ctrl+C).
                            sync_mod(&mut vs.prev_ctrl, mods.ctrl || mods.mac_cmd, 0x11);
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
                                                modifiers.ctrl || modifiers.mac_cmd || modifiers.alt || vs.sticky_win;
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
                                            && !mods.mac_cmd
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
                        card_frame().show(ui, |ui| {
                            ui.set_width(430.0);
                            ui.vertical_centered(|ui| {
                                ui.add_space(6.0);
                                if let Some(logo) = &self.logo_texture {
                                    ui.add(egui::Image::from_texture((
                                        logo.id(),
                                        egui::vec2(48.0, 48.0),
                                    )));
                                    ui.add_space(8.0);
                                }
                                ui.label(
                                    egui::RichText::new(format!("Connecting to {}", vs.target_id))
                                        .size(19.0)
                                        .strong()
                                        .color(egui::Color32::WHITE),
                                );
                                ui.add_space(6.0);
                                ui.label(
                                    egui::RichText::new(&vs.status_text)
                                        .color(egui::Color32::from_rgb(148, 163, 184)),
                                );
                                if let Some(peer) = &vs.peer {
                                    ui.add_space(12.0);
                                    egui::Frame::NONE
                                        .fill(egui::Color32::from_rgb(15, 23, 42))
                                        .stroke(egui::Stroke::new(
                                            1.0,
                                            egui::Color32::from_rgb(37, 99, 235),
                                        ))
                                        .corner_radius(egui::CornerRadius::same(10))
                                        .inner_margin(egui::Margin::symmetric(12, 10))
                                        .show(ui, |ui| {
                                            ui.label(
                                                egui::RichText::new("E2E ENCRYPTED HANDSHAKE")
                                                    .small()
                                                    .strong()
                                                    .color(egui::Color32::from_rgb(96, 165, 250)),
                                            );
                                            ui.add_space(4.0);
                                            ui.label(
                                                egui::RichText::new(format!(
                                                    "SAS: {}",
                                                    peer.session_sas
                                                ))
                                                .strong()
                                                .monospace()
                                                .color(egui::Color32::WHITE),
                                            );
                                            ui.label(
                                                egui::RichText::new(format!(
                                                    "FP: {}",
                                                    peer.fingerprint
                                                ))
                                                .small()
                                                .monospace()
                                                .color(egui::Color32::from_rgb(148, 163, 184)),
                                            );
                                        });
                                }
                                ui.add_space(14.0);
                                let cancel_btn = egui::Button::new(
                                    egui::RichText::new("Cancel Connection")
                                        .strong()
                                        .color(egui::Color32::WHITE),
                                )
                                .fill(egui::Color32::from_rgb(185, 45, 45));
                                if ui.add_sized([170.0, 34.0], cancel_btn).clicked() {
                                    disconnect_clicked = true;
                                }
                            });
                        });
                    });
                }

                // Subtle edge pill when toolbar is auto-hidden
                if !show_toolbar {
                    let pill_w = 136.0;
                    let pill_h = 18.0;
                    let rect = egui::Rect::from_min_size(
                        egui::pos2(
                            ui.max_rect().center().x - pill_w * 0.5,
                            ui.min_rect().top() + 2.0,
                        ),
                        egui::vec2(pill_w, pill_h),
                    );
                    ui.painter().rect_filled(
                        rect,
                        9.0,
                        egui::Color32::from_rgba_unmultiplied(18, 22, 30, 185),
                    );
                    ui.painter().rect_stroke(
                        rect,
                        9.0,
                        egui::Stroke::new(
                            1.0,
                            egui::Color32::from_rgba_unmultiplied(70, 85, 110, 160),
                        ),
                        egui::StrokeKind::Middle,
                    );
                    ui.painter().text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        "DeskControl · Hover",
                        egui::FontId::proportional(11.0),
                        egui::Color32::from_rgba_unmultiplied(203, 213, 225, 200),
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
            egui::Window::new("DeskControl File Transfer")
                .id(egui::Id::new("deskcontrol_file_manager"))
                .open(&mut open)
                .default_width(840.0)
                .default_height(540.0)
                .show(ctx, |ui| {
                    ui.columns(2, |cols| {
                        // Left Pane: Local
                        card_frame().show(&mut cols[0], |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new("LOCAL PC")
                                        .small()
                                        .strong()
                                        .color(egui::Color32::from_rgb(96, 165, 250)),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.button("Refresh").clicked() {
                                            let (d, e, _) = list_directory(Some(&vs.local_dir));
                                            vs.local_dir = d;
                                            vs.local_entries = e;
                                        }
                                        if ui.button("Up").clicked() {
                                            if let Some(p) = parent_directory(&vs.local_dir) {
                                                let (d, e, _) = list_directory(Some(&p));
                                                vs.local_dir = d;
                                                vs.local_entries = e;
                                                vs.local_selected = None;
                                            }
                                        }
                                        if ui.button("Downloads").clicked() {
                                            let dl =
                                                default_download_dir().to_string_lossy().to_string();
                                            let (d, e, _) = list_directory(Some(&dl));
                                            vs.local_dir = d;
                                            vs.local_entries = e;
                                            vs.local_selected = None;
                                        }
                                        if ui.button("Drives").clicked() {
                                            let (d, e, _) = list_directory(None);
                                            vs.local_dir = d;
                                            vs.local_entries = e;
                                            vs.local_selected = None;
                                        }
                                    },
                                );
                            });
                            ui.add_space(4.0);
                            ui.label(
                                egui::RichText::new(if vs.local_dir.is_empty() {
                                    "Computer / Drives"
                                } else {
                                    &vs.local_dir
                                })
                                .small()
                                .monospace()
                                .color(egui::Color32::from_rgb(148, 163, 184)),
                            );
                            ui.separator();
                            let mut open_dir: Option<String> = None;
                            egui::ScrollArea::vertical()
                                .id_salt("local_files_scroll")
                                .max_height(250.0)
                                .show(ui, |ui| {
                                    for (idx, ent) in vs.local_entries.iter().enumerate() {
                                        let kind = if ent.is_dir { "[DIR]" } else { "[FILE]" };
                                        let size_str = if ent.is_dir {
                                            String::new()
                                        } else {
                                            format_size(ent.size)
                                        };
                                        let lbl = if size_str.is_empty() {
                                            format!("{kind}  {}", ent.name)
                                        } else {
                                            format!("{kind}  {}   ({size_str})", ent.name)
                                        };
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
                            ui.add_space(6.0);
                            let can_upload = vs
                                .local_selected
                                .and_then(|i| vs.local_entries.get(i))
                                .map(|e| !e.is_dir)
                                .unwrap_or(false);
                            let up_btn = egui::Button::new(
                                egui::RichText::new("Upload Selected ->")
                                    .strong()
                                    .color(egui::Color32::WHITE),
                            )
                            .fill(egui::Color32::from_rgb(37, 99, 235));
                            if ui
                                .add_enabled(can_upload, up_btn)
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
                        card_frame().show(&mut cols[1], |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new("REMOTE PC")
                                        .small()
                                        .strong()
                                        .color(egui::Color32::from_rgb(52, 211, 153)),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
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
                                                    SessionMessage::File(
                                                        FileMessage::ListDirRequest {
                                                            req_id: rid,
                                                            path: path_opt,
                                                        },
                                                    ),
                                                );
                                            }
                                        }
                                        if ui.button("Up").clicked() {
                                            if let (Some(sid), Some(p)) =
                                                (sid_opt, parent_directory(&vs.remote_dir))
                                            {
                                                let rid = vs.next_list_req_id;
                                                vs.next_list_req_id += 1;
                                                let path_opt =
                                                    if p.is_empty() { None } else { Some(p) };
                                                net.send_viewer_message(
                                                    sid,
                                                    SessionMessage::File(
                                                        FileMessage::ListDirRequest {
                                                            req_id: rid,
                                                            path: path_opt,
                                                        },
                                                    ),
                                                );
                                            }
                                        }
                                        if ui.button("Drives").clicked() {
                                            if let Some(sid) = sid_opt {
                                                let rid = vs.next_list_req_id;
                                                vs.next_list_req_id += 1;
                                                net.send_viewer_message(
                                                    sid,
                                                    SessionMessage::File(
                                                        FileMessage::ListDirRequest {
                                                            req_id: rid,
                                                            path: None,
                                                        },
                                                    ),
                                                );
                                            }
                                        }
                                    },
                                );
                            });
                            ui.add_space(4.0);
                            ui.label(
                                egui::RichText::new(if vs.remote_dir.is_empty() {
                                    "Remote / Drives"
                                } else {
                                    &vs.remote_dir
                                })
                                .small()
                                .monospace()
                                .color(egui::Color32::from_rgb(148, 163, 184)),
                            );
                            if let Some(err) = &vs.remote_dir_error {
                                ui.colored_label(egui::Color32::from_rgb(248, 113, 113), err);
                            }
                            ui.separator();
                            let mut open_rdir: Option<String> = None;
                            egui::ScrollArea::vertical()
                                .id_salt("remote_files_scroll")
                                .max_height(250.0)
                                .show(ui, |ui| {
                                    for (idx, ent) in vs.remote_entries.iter().enumerate() {
                                        let kind = if ent.is_dir { "[DIR]" } else { "[FILE]" };
                                        let size_str = if ent.is_dir {
                                            String::new()
                                        } else {
                                            format_size(ent.size)
                                        };
                                        let lbl = if size_str.is_empty() {
                                            format!("{kind}  {}", ent.name)
                                        } else {
                                            format!("{kind}  {}   ({size_str})", ent.name)
                                        };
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
                            ui.add_space(6.0);
                            let can_download = vs
                                .remote_selected
                                .and_then(|i| vs.remote_entries.get(i))
                                .map(|e| !e.is_dir)
                                .unwrap_or(false);
                            let dl_btn = egui::Button::new(
                                egui::RichText::new("<- Download Selected")
                                    .strong()
                                    .color(egui::Color32::WHITE),
                            )
                            .fill(egui::Color32::from_rgb(22, 163, 74));
                            if ui
                                .add_enabled(can_download, dl_btn)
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

                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new("TRANSFERS")
                            .small()
                            .strong()
                            .color(egui::Color32::from_rgb(139, 148, 158)),
                    );
                    ui.add_space(4.0);
                    let transfers = net.viewer_files().statuses_snapshot();
                    if transfers.is_empty() {
                        ui.weak("No transfers yet. Tip: you can also drag & drop files directly onto the remote screen.");
                    } else {
                        egui::ScrollArea::vertical()
                            .id_salt("transfers_scroll")
                            .max_height(130.0)
                            .show(ui, |ui| {
                                for tr in transfers {
                                    ui.horizontal(|ui| {
                                        let dir_lbl = match tr.direction {
                                            TransferDirection::ViewerToHost => "↑",
                                            TransferDirection::HostToViewer => "↓",
                                        };
                                        ui.strong(format!("{dir_lbl} {}", tr.file_name));
                                        ui.add(
                                            egui::ProgressBar::new(tr.progress_fraction())
                                                .desired_width(200.0)
                                                .show_percentage(),
                                        );
                                        let state_txt = match &tr.state {
                                            TransferState::Hashing => "Hashing...".into(),
                                            TransferState::Active => {
                                                let res = if tr.resumed_from > 0 {
                                                    format!(
                                                        " (resumed from {})",
                                                        format_size(tr.resumed_from)
                                                    )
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
            let title = if vs.host_name.is_empty() {
                format!("Chat · {}", vs.target_id)
            } else {
                format!("Chat · {} ({})", vs.host_name, vs.target_id)
            };
            egui::Window::new(title)
                .id(egui::Id::new("viewer_session_chat_window"))
                .open(&mut open)
                .resizable(false)
                .collapsible(false)
                .default_pos(ctx.screen_rect().right_top() + egui::vec2(-390.0, 70.0))
                .show(ctx, |ui| {
                    send_txt = render_chat_panel(
                        ui,
                        &vs.chat_messages,
                        &self.config.device_name,
                        &mut vs.chat_draft,
                        "viewer_chat_scroll",
                        CHAT_LIST_H,
                    );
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

        // Shared-session panel (owner only)
        if vs.show_share && vs.connected && !vs.is_share_member() {
            let mut open = true;
            let mut out: Vec<SessionMessage> = Vec::new();
            let invite_link = vs.share_code.as_ref().map(|code| {
                format!(
                    "{}/?id={}&share={}",
                    crate::audit::relay_ws_to_http_base(&self.config.relay_url).trim_end_matches('/'),
                    vs.target_id.compact(),
                    code
                )
            });
            egui::Window::new("Share this session")
                .id(egui::Id::new("viewer_share_window"))
                .open(&mut open)
                .resizable(false)
                .collapsible(false)
                .default_width(380.0)
                .default_pos(ctx.screen_rect().right_top() + egui::vec2(-410.0, 70.0))
                .show(ctx, |ui| {
                    ui.set_width(360.0);
                    match (&vs.share, &vs.share_code) {
                        (Some(st), Some(code)) => {
                            ui.label(egui::RichText::new("SHARE CODE").small().strong().weak());
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new(code).size(20.0).monospace().strong());
                                if ui.button("Copy").clicked() {
                                    ui.ctx().copy_text(format!("{} {}", vs.target_id, code));
                                }
                            });
                            if let Some(link) = &invite_link {
                                if ui.button("Copy invite link").on_hover_text(link).clicked() {
                                    ui.ctx().copy_text(link.clone());
                                }
                            }
                            ui.label(
                                egui::RichText::new("People join with Remote ID + this code. You admit each one, and only you can end the session.")
                                    .small()
                                    .weak(),
                            );
                            ui.add_space(6.0);
                            ui.separator();

                            let pending: Vec<_> = st.members.iter().filter(|m| !m.admitted).collect();
                            if !pending.is_empty() {
                                ui.label(egui::RichText::new("WANTS TO JOIN").small().strong().color(egui::Color32::from_rgb(251, 191, 36)));
                                for m in pending {
                                    ui.horizontal(|ui| {
                                        ui.label(format!("{}  ·  {}", m.name, m.peer_id));
                                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                            if ui.button("Deny").clicked() {
                                                out.push(SessionMessage::ShareAdmit { member_id: m.member_id, admit: false });
                                            }
                                            if ui
                                                .add(egui::Button::new(egui::RichText::new("Admit").color(egui::Color32::WHITE)).fill(egui::Color32::from_rgb(37, 99, 235)))
                                                .clicked()
                                            {
                                                out.push(SessionMessage::ShareAdmit { member_id: m.member_id, admit: true });
                                            }
                                        });
                                    });
                                }
                                ui.separator();
                            }

                            let in_control = st.controller;
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new("IN THE SESSION").small().strong().weak());
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if in_control.is_some() && ui.button("Take back control").clicked() {
                                        out.push(SessionMessage::ShareGiveControl { member_id: None });
                                    }
                                });
                            });
                            ui.label(format!(
                                "{} (you, owner){}",
                                st.owner_name,
                                if in_control.is_none() { " · has control" } else { "" }
                            ));
                            for m in st.members.iter().filter(|m| m.admitted) {
                                ui.horizontal(|ui| {
                                    let mut name = egui::RichText::new(&m.name);
                                    if in_control == Some(m.member_id) {
                                        name = name.color(egui::Color32::from_rgb(52, 211, 153)).strong();
                                    }
                                    ui.label(name);
                                    if m.wants_control {
                                        ui.label(egui::RichText::new("wants control").small().color(egui::Color32::from_rgb(251, 191, 36)));
                                    }
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        if ui.small_button("Remove").clicked() {
                                            out.push(SessionMessage::ShareKick { member_id: m.member_id });
                                        }
                                        if in_control != Some(m.member_id) && ui.small_button("Give control").clicked() {
                                            out.push(SessionMessage::ShareGiveControl { member_id: Some(m.member_id) });
                                        }
                                        let mut controller = m.role == rdesk_core::protocol::ShareRole::Controller;
                                        if ui
                                            .checkbox(&mut controller, "Can control")
                                            .on_hover_text("Can take control without asking when nobody else has it")
                                            .changed()
                                        {
                                            out.push(SessionMessage::ShareSetRole {
                                                member_id: m.member_id,
                                                role: if controller {
                                                    rdesk_core::protocol::ShareRole::Controller
                                                } else {
                                                    rdesk_core::protocol::ShareRole::Viewer
                                                },
                                            });
                                        }
                                    });
                                });
                            }
                            ui.add_space(8.0);
                            if ui
                                .add(egui::Button::new(egui::RichText::new("Stop sharing").color(egui::Color32::from_rgb(248, 113, 113))))
                                .on_hover_text("Disconnects everyone you shared with; your own session stays")
                                .clicked()
                            {
                                out.push(SessionMessage::ShareStop);
                            }
                        }
                        _ => {
                            ui.label("Let people in your meeting watch this computer, and hand them the keyboard and mouse when you choose.");
                            ui.add_space(4.0);
                            ui.label(egui::RichText::new("• You admit each person  • Only you can end the session  • Viewers can't use clipboard, files or commands").small().weak());
                            ui.add_space(8.0);
                            if ui
                                .add(egui::Button::new(egui::RichText::new("Start sharing").strong().color(egui::Color32::WHITE)).fill(egui::Color32::from_rgb(37, 99, 235)))
                                .clicked()
                            {
                                out.push(SessionMessage::ShareStart);
                            }
                        }
                    }
                });
            if let Some(sid) = vs.session_id {
                for m in out {
                    self.net.send_viewer_message(sid, m);
                }
            }
            if !open {
                vs.show_share = false;
            }
        }

        if disconnect_clicked {
            self.pending_reconnect = None;
            if let Some(sid) = vs.session_id {
                self.net.disconnect_viewer(sid);
            }
            if vs.fullscreen {
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
            }
            if let Some(idx) = self.active_viewer_tab {
                if idx < self.viewer_sessions.len() {
                    self.viewer_sessions.remove(idx);
                }
            }
            if self.viewer_sessions.is_empty() {
                self.active_viewer_tab = None;
            } else {
                self.active_viewer_tab = Some(0);
            }
        }
    }
}

impl eframe::App for RdeskApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.start_hidden {
            self.start_hidden = false;
            // Windows only: the tray icon brings it back, and consent/session
            // events re-show it (see main.rs). macOS has no tray icon and a
            // minimized window may not process the Accept/Deny prompt, so
            // there the window simply opens at login.
            if cfg!(windows) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            }
        }
        // Close-to-tray only where a tray icon exists (Windows); elsewhere the
        // window would vanish with no way to bring it back.
        if cfg!(windows) && ctx.input(|i| i.viewport().close_requested()) && !self.allow_quit {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }

        let mut tray_actions = Vec::new();
        if let Some(rx) = &self.tray_rx {
            while let Ok(act) = rx.try_recv() {
                tray_actions.push(act);
            }
        }
        for act in tray_actions {
            match act {
                TrayAction::ShowWindow => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    crate::tray::restore_main_window();
                }
                TrayAction::CopyId => {
                    ctx.copy_text(self.identity.peer_id.compact());
                    self.copied_feedback = Some(("id".into(), Instant::now()));
                }
                TrayAction::Exit => {
                    self.allow_quit = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }

        self.drain_events(ctx);

        // Handle Reboot & Reconnect supervisor
        if self.viewer_sessions.is_empty() {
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

        #[cfg(target_os = "macos")]
        render_macos_titlebar(ctx);
        self.render_active_host_banner(ctx);
        self.render_host_transfer_cards(ctx);
        self.render_host_chat_window(ctx);
        self.render_consent_modals(ctx);
        self.render_settings_window(ctx);
        self.render_release_notes_modal(ctx);

        if self.active_viewer_tab.is_some() && !self.viewer_sessions.is_empty() {
            self.render_viewer_session(ctx);
            ctx.request_repaint_after(Duration::from_millis(200));
        } else {
            self.render_main_screen(ctx);
        }
    }
}

/// Unified macOS title bar: the native bar is transparent with content drawn underneath,
/// so this strip keeps the traffic-light buttons clear and stays draggable.
#[cfg(target_os = "macos")]
fn render_macos_titlebar(ctx: &egui::Context) {
    let fill = ctx.style().visuals.panel_fill;
    egui::TopBottomPanel::top("macos_titlebar")
        .exact_height(28.0)
        .show_separator_line(false)
        .frame(egui::Frame::NONE.fill(fill))
        .show(ctx, |ui| {
            let rect = ui.max_rect();
            let resp = ui.interact(rect, ui.id().with("drag"), egui::Sense::click_and_drag());
            if resp.drag_started() {
                ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }
            if resp.double_clicked() {
                let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
            }
        });
}

const TRANSFER_CARD_W: f32 = 340.0;
const SETTINGS_MIN: egui::Vec2 = egui::vec2(600.0, 440.0);
const SETTINGS_MAX: egui::Vec2 = egui::vec2(980.0, 720.0);
const SETTINGS_SIDEBAR_W: f32 = 200.0;

/// Sidebar entry for the Settings tab menu.
fn settings_nav_item(ui: &mut egui::Ui, icon: &str, label: &str, active: bool) -> egui::Response {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 38.0), egui::Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let fill = if active {
        egui::Color32::from_rgb(30, 58, 138)
    } else if resp.hovered() {
        egui::Color32::from_rgb(26, 32, 44)
    } else {
        egui::Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, egui::CornerRadius::same(10), fill);
    if active {
        let bar = egui::Rect::from_min_size(rect.min + egui::vec2(0.0, 9.0), egui::vec2(3.0, 20.0));
        ui.painter().rect_filled(bar, egui::CornerRadius::same(2), egui::Color32::from_rgb(96, 165, 250));
    }
    let fg = if active {
        egui::Color32::WHITE
    } else {
        egui::Color32::from_rgb(160, 174, 192)
    };
    ui.painter().text(
        rect.left_center() + egui::vec2(18.0, 0.0),
        egui::Align2::CENTER_CENTER,
        icon,
        egui::FontId::proportional(16.0),
        if active { egui::Color32::from_rgb(147, 197, 253) } else { fg },
    );
    ui.painter().text(
        rect.left_center() + egui::vec2(36.0, 0.0),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(14.5),
        fg,
    );
    resp
}

#[derive(Debug, Clone, PartialEq)]
enum TransferCardState {
    Receiving,
    /// All bytes received; waiting for the SHA-256 check / rename.
    Verifying(Instant),
    Done,
    Failed(String),
}

struct HostTransferCard {
    session_id: u64,
    transfer_id: u64,
    peer: String,
    file_name: String,
    total: u64,
    received: u64,
    /// Final path on this machine (incoming) or the source path (outgoing download).
    target: PathBuf,
    /// true = the remote viewer is downloading a file from this computer.
    outgoing: bool,
    state: TransferCardState,
    created: Instant,
    finished: Option<Instant>,
}

impl HostTransferCard {
    fn finish(&mut self, state: TransferCardState) {
        self.state = state;
        self.finished = Some(Instant::now());
    }
}

/// Elevated card used for floating host notifications (chat, file transfers).
fn floating_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(egui::Color32::from_rgb(22, 27, 34))
        .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(48, 60, 82)))
        .corner_radius(egui::CornerRadius::same(14))
        .inner_margin(egui::Margin::same(14))
        .shadow(egui::Shadow {
            offset: [0, 10],
            blur: 28,
            spread: 0,
            color: egui::Color32::from_black_alpha(140),
        })
}

/// Horizontal offset for a card sliding in from the right during its first 250 ms.
fn slide_offset(ctx: &egui::Context, created: Instant, distance: f32) -> f32 {
    let t = (created.elapsed().as_secs_f32() / 0.25).min(1.0);
    if t < 1.0 {
        ctx.request_repaint();
    }
    (1.0 - (1.0 - (1.0 - t).powi(3))) * distance
}

/// Draws one transfer card; returns true when the user dismissed it.
fn render_transfer_card(ui: &mut egui::Ui, t: &HostTransferCard) -> bool {
    let mut dismissed = false;
    let (icon, icon_color, headline) = match (&t.state, t.outgoing) {
        (_, true) => ("↑", egui::Color32::from_rgb(251, 191, 36), "Sending file to viewer"),
        (TransferCardState::Receiving, _) => ("↓", egui::Color32::from_rgb(96, 165, 250), "Receiving file"),
        (TransferCardState::Verifying(_), _) => ("↓", egui::Color32::from_rgb(96, 165, 250), "Checking file…"),
        (TransferCardState::Done, _) => ("✓", egui::Color32::from_rgb(52, 211, 153), "File received"),
        (TransferCardState::Failed(_), _) => ("!", egui::Color32::from_rgb(248, 113, 113), "Transfer failed"),
    };
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(34.0, 34.0), egui::Sense::hover());
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(10), icon_color.gamma_multiply(0.18));
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            icon,
            egui::FontId::proportional(18.0),
            icon_color,
        );
        ui.vertical(|ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(headline).small().color(icon_color));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add(egui::Button::new(egui::RichText::new("×").size(18.0)).frame(false)).on_hover_text("Dismiss").clicked() {
                        dismissed = true;
                    }
                });
            });
            ui.add(egui::Label::new(egui::RichText::new(&t.file_name).strong()).truncate());
            let who = if t.outgoing { "to" } else { "from" };
            ui.label(
                egui::RichText::new(format!("{who} {} · {}", t.peer, format_size(t.total)))
                    .small()
                    .weak(),
            );
        });
    });
    match &t.state {
        TransferCardState::Receiving | TransferCardState::Verifying(_) if !t.outgoing => {
            ui.add_space(6.0);
            let frac = if t.total == 0 { 1.0 } else { t.received as f32 / t.total as f32 };
            ui.add(egui::ProgressBar::new(frac).desired_height(6.0).corner_radius(3.0));
            ui.label(
                egui::RichText::new(format!(
                    "{:.0}% · {} of {}",
                    frac * 100.0,
                    format_size(t.received),
                    format_size(t.total)
                ))
                .small()
                .weak(),
            );
        }
        TransferCardState::Failed(reason) => {
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(reason)
                    .small()
                    .color(egui::Color32::from_rgb(248, 113, 113)),
            );
        }
        TransferCardState::Done if !t.outgoing => {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button("Open").clicked() {
                    open_in_file_manager(&t.target, false);
                }
                let reveal = if cfg!(target_os = "macos") {
                    "Show in Finder"
                } else if cfg!(windows) {
                    "Show in Explorer"
                } else {
                    "Show in folder"
                };
                if ui.button(reveal).clicked() {
                    open_in_file_manager(&t.target, true);
                }
            });
        }
        _ => {}
    }
    dismissed
}

/// Opens a file with its default app, or reveals it in Finder / Explorer.
fn open_in_file_manager(path: &Path, reveal: bool) {
    let res = if cfg!(target_os = "macos") {
        let mut c = std::process::Command::new("open");
        if reveal {
            c.arg("-R");
        }
        c.arg(path).spawn()
    } else if cfg!(windows) {
        let mut c = std::process::Command::new("explorer");
        if reveal {
            c.arg(format!("/select,{}", path.display()));
        } else {
            c.arg(path);
        }
        c.spawn()
    } else {
        let target = if reveal { path.parent().unwrap_or(path) } else { path };
        std::process::Command::new("xdg-open").arg(target).spawn()
    };
    if let Err(e) = res {
        tracing::warn!("could not open {}: {e}", path.display());
    }
}

/// True when the password field holds a shared-session code like `DC-7KQ2-M9XA-4HWT`.
fn looks_like_share_code(raw: &str) -> bool {
    let compact: String = raw.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    compact.len() == 14 && compact[..2].eq_ignore_ascii_case("DC")
}

fn send_wol_packet(mac_str: &str) -> Result<(), String> {
    let cleaned: String = mac_str
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .collect();
    if cleaned.len() != 12 {
        return Err("Invalid MAC address (expected 12 hex digits, e.g. AA:BB:CC:DD:EE:FF)".into());
    }
    let mut mac = [0u8; 6];
    for i in 0..6 {
        mac[i] = u8::from_str_radix(&cleaned[i * 2..i * 2 + 2], 16)
            .map_err(|_| "Invalid hex byte in MAC address".to_string())?;
    }
    let mut pkt = Vec::with_capacity(102);
    pkt.extend_from_slice(&[0xFF; 6]);
    for _ in 0..16 {
        pkt.extend_from_slice(&mac);
    }
    let sock = UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
    sock.set_broadcast(true).map_err(|e| e.to_string())?;
    sock.send_to(&pkt, "255.255.255.255:9")
        .map_err(|e| e.to_string())?;
    Ok(())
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
