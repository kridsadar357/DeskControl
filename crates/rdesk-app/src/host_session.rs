use std::sync::mpsc as std_mpsc;
use std::time::{Duration, Instant};

use rdesk_core::config::{AppConfig, QualityPreset};
use rdesk_core::protocol::{
    ClipboardPayload, InputEvent, MonitorInfo, SessionMessage, SessionPermissions, VideoFramePacket,
};
use tokio::sync::mpsc;

use crate::audio::HostAudioCapture;
use crate::capture::{enumerate_monitors, CaptureResult, ScreenCapturer};
use crate::clipboard::ClipboardSyncHandle;
use crate::codec::VideoEncoder;
use crate::controls::{lock_workstation, reboot_machine, HostSessionControls};
use crate::input::{trigger_ctrl_alt_del, InputInjector};

pub enum HostWorkerCmd {
    SelectMonitor(u32),
    RequestKeyframe,
    QualityFeedback {
        rtt_ms: u32,
        decode_fps: f32,
        target_bitrate_kbps: u32,
        target_fps: u32,
    },
    InjectInput(InputEvent),
    ApplyRemoteClipboard(ClipboardPayload),
    SetBlockRemoteInput(bool),
    SetBlankScreen(bool),
    LockWorkstation,
    RebootAndReconnect,
    AudioToggle(bool),
    SendCtrlAltDel,
    Stop,
}

/// Extra sessions (shared-session members) that receive copies of every encoded video frame.
pub type VideoFanout = std::sync::Arc<std::sync::Mutex<Vec<(u64, mpsc::Sender<SessionMessage>)>>>;

/// Cloneable command handle to a running worker (used by shared-session members).
#[derive(Clone)]
pub struct HostWorkerHandle(std_mpsc::Sender<HostWorkerCmd>);

impl HostWorkerHandle {
    pub fn send(&self, cmd: HostWorkerCmd) {
        let _ = self.0.send(cmd);
    }
}

pub struct HostSessionWorker {
    cmd_tx: std_mpsc::Sender<HostWorkerCmd>,
    clipboard: Option<ClipboardSyncHandle>,
    audio: Option<HostAudioCapture>,
    fanout: VideoFanout,
}

impl HostSessionWorker {
    pub fn start(
        cfg: AppConfig,
        permissions: SessionPermissions,
        outbound_tx: mpsc::Sender<SessionMessage>,
    ) -> Self {
        let clipboard = if permissions.allow_clipboard {
            let cb_out = outbound_tx.clone();
            Some(ClipboardSyncHandle::start(move |payload| {
                let _ = cb_out.try_send(SessionMessage::Clipboard(payload));
            }))
        } else {
            None
        };
        let audio = if permissions.allow_audio {
            let aud_out = outbound_tx.clone();
            Some(HostAudioCapture::start(cfg.audio_enabled, move |pkt| {
                if aud_out.capacity() > 16 {
                    let _ = aud_out.try_send(SessionMessage::Audio(pkt));
                }
            }))
        } else {
            None
        };
        let (cmd_tx, cmd_rx) = std_mpsc::channel::<HostWorkerCmd>();
        let (input_tx, input_rx) = std_mpsc::channel::<HostWorkerCmd>();
        let tx_clone = cmd_tx.clone();
        std::thread::Builder::new()
            .name("rdesk-host-input".into())
            .spawn(move || {
                let mut injector = InputInjector::default();
                let mut monitors = enumerate_monitors();
                while let Ok(cmd) = input_rx.recv() {
                    match cmd {
                        HostWorkerCmd::InjectInput(ev) => {
                            if permissions.allow_input {
                                injector.inject(&ev, &monitors);
                            }
                        }
                        HostWorkerCmd::ApplyRemoteClipboard(_) => {}
                        HostWorkerCmd::SendCtrlAltDel => {
                            if permissions.allow_input {
                                if let Err(e) = trigger_ctrl_alt_del() {
                                    tracing::warn!("SendSAS failed (requires service/elevated SAS policy): {e:#}");
                                }
                            }
                        }
                        HostWorkerCmd::SelectMonitor(_) => {
                            monitors = enumerate_monitors();
                        }
                        HostWorkerCmd::Stop => {
                            injector.release_all_keys();
                            break;
                        }
                        _ => {}
                    }
                }
            })
            .expect("spawn input thread");

        let _ = tx_clone;
        let (bridge_tx, bridge_rx) = std_mpsc::channel::<HostWorkerCmd>();
        let stream_tx = cmd_tx.clone();
        let clipboard_apply = clipboard.clone();
        let audio_en_flag = audio.as_ref().map(|a| a);
        let _ = audio_en_flag;
        let audio_ctl_tx = std_mpsc::channel::<bool>();
        let (aud_toggle_tx, aud_toggle_rx) = (audio_ctl_tx.0, audio_ctl_tx.1);
        if let Some(ref a) = audio {
            // Keep audio toggle forwarded cleanly via dedicated AtomicBool inside HostAudioCapture?
            // Actually HostAudioCapture::set_enabled uses AtomicBool, so wrap or share? Let's move `audio` or keep a control clone!
            let _ = a;
        }
        drop(aud_toggle_rx);
        drop(aud_toggle_tx);
        std::thread::Builder::new()
            .name("rdesk-host-cmd-router".into())
            .spawn(move || {
                let mut controls = HostSessionControls::default();
                while let Ok(cmd) = bridge_rx.recv() {
                    match cmd {
                        HostWorkerCmd::InjectInput(_) | HostWorkerCmd::SendCtrlAltDel => {
                            let _ = input_tx.send(cmd);
                        }
                        HostWorkerCmd::ApplyRemoteClipboard(payload) => {
                            if permissions.allow_clipboard {
                                if let Some(cb) = &clipboard_apply {
                                    cb.apply_remote(&payload);
                                }
                            }
                        }
                        HostWorkerCmd::SetBlockRemoteInput(block) => {
                            if permissions.allow_input {
                                controls.set_block_remote_input(block);
                            }
                        }
                        HostWorkerCmd::SetBlankScreen(blank) => {
                            controls.set_blank_screen(blank);
                        }
                        HostWorkerCmd::LockWorkstation => {
                            if permissions.allow_input {
                                if let Err(e) = lock_workstation() {
                                    tracing::warn!("LockWorkStation failed: {e:#}");
                                }
                            }
                        }
                        HostWorkerCmd::RebootAndReconnect => {
                            if permissions.allow_input {
                                if let Err(e) = reboot_machine() {
                                    tracing::warn!("Reboot failed: {e:#}");
                                }
                            }
                        }
                        HostWorkerCmd::AudioToggle(_) => {}
                        HostWorkerCmd::SelectMonitor(idx) => {
                            let _ = input_tx.send(HostWorkerCmd::SelectMonitor(idx));
                            let _ = stream_tx.send(HostWorkerCmd::SelectMonitor(idx));
                        }
                        HostWorkerCmd::Stop => {
                            let _ = input_tx.send(HostWorkerCmd::Stop);
                            let _ = stream_tx.send(HostWorkerCmd::Stop);
                            drop(controls);
                            break;
                        }
                        other => {
                            let _ = stream_tx.send(other);
                        }
                    }
                }
            })
            .expect("spawn cmd router thread");

        let fanout: VideoFanout = Default::default();
        let fanout_loop = fanout.clone();
        std::thread::Builder::new()
            .name("rdesk-host-stream".into())
            .spawn(move || {
                run_capture_encode_loop(cfg, outbound_tx, cmd_rx, fanout_loop);
            })
            .expect("spawn capture thread");
        Self {
            cmd_tx: bridge_tx,
            clipboard,
            audio,
            fanout,
        }
    }

    pub fn handle(&self) -> HostWorkerHandle {
        HostWorkerHandle(self.cmd_tx.clone())
    }

    pub fn fanout(&self) -> VideoFanout {
        self.fanout.clone()
    }

    pub fn send(&self, cmd: HostWorkerCmd) {
        if let HostWorkerCmd::AudioToggle(enabled) = cmd {
            if let Some(a) = &self.audio {
                a.set_enabled(enabled);
            }
            return;
        }
        let _ = self.cmd_tx.send(cmd);
    }
}

impl Drop for HostSessionWorker {
    fn drop(&mut self) {
        if let Some(cb) = &self.clipboard {
            cb.stop();
        }
        if let Some(a) = &self.audio {
            a.stop();
        }
        let _ = self.cmd_tx.send(HostWorkerCmd::Stop);
    }
}

pub fn host_monitors() -> Vec<MonitorInfo> {
    enumerate_monitors()
}

fn preset_limits(cfg: &AppConfig) -> (u32, u32, u32, u32) {
    // (max_fps, max_kbps, min_fps, min_kbps)
    match cfg.quality_preset {
        QualityPreset::High => (60, 8000, 20, 1500),
        QualityPreset::Balanced => (30, 3500, 12, 800),
        QualityPreset::LowBandwidth => (15, 1200, 8, 350),
        QualityPreset::Auto => (cfg.target_fps.clamp(15, 60), cfg.target_bitrate_kbps.clamp(1000, 10000), 10, 400),
    }
}

/// Periodic host video pipeline statistics (logged at info level every 5 s).
struct LoopStats {
    since: Instant,
    captures: u32,
    frames: u32,
    bytes: u64,
    capture: Duration,
    encode: Duration,
    queue_full: u32,
    send_fail: u32,
}

impl LoopStats {
    fn new() -> Self {
        Self {
            since: Instant::now(),
            captures: 0,
            frames: 0,
            bytes: 0,
            capture: Duration::ZERO,
            encode: Duration::ZERO,
            queue_full: 0,
            send_fail: 0,
        }
    }

    fn maybe_log(&mut self, cur_fps: u32, cur_kbps: u32) {
        let secs = self.since.elapsed().as_secs_f32();
        if secs < 5.0 {
            return;
        }
        let per = |d: Duration, n: u32| d.as_secs_f32() * 1000.0 / n.max(1) as f32;
        tracing::info!(
            "host video: sent {:.1} fps, {:.0} kbps | capture {:.1} ms ({} calls) encode {:.1} ms | target {} fps {} kbps | queue_full {} send_fail {}",
            self.frames as f32 / secs,
            self.bytes as f32 * 8.0 / 1000.0 / secs,
            per(self.capture, self.captures),
            self.captures,
            per(self.encode, self.frames),
            cur_fps,
            cur_kbps,
            self.queue_full,
            self.send_fail,
        );
        *self = Self::new();
    }
}

fn run_capture_encode_loop(
    cfg: AppConfig,
    outbound_tx: mpsc::Sender<SessionMessage>,
    cmd_rx: std_mpsc::Receiver<HostWorkerCmd>,
    fanout: VideoFanout,
) {
    let mut last_member_kf = Instant::now() - Duration::from_secs(10);
    let mut capturer = match ScreenCapturer::new(0) {
        Ok(c) => c,
        Err(e) => {
            tracing::error!("screen capturer init failed: {e:#}");
            return;
        }
    };

    let (max_fps, max_kbps, min_fps, min_kbps) = preset_limits(&cfg);
    let mut cur_fps = max_fps;
    let mut cur_kbps = max_kbps;
    let mut encoder: Option<VideoEncoder> = None;
    let mut active_monitor = 0u32;
    let mut seq = 0u64;
    let mut sent_initial = false;
    let mut need_keyframe = true;
    let mut last_drop_at = Instant::now() - Duration::from_secs(10);
    let mut last_ramp_at = Instant::now();
    let mut stats = LoopStats::new();

    loop {
        let frame_start = Instant::now();
        stats.maybe_log(cur_fps, cur_kbps);

        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                HostWorkerCmd::Stop => return,
                HostWorkerCmd::SelectMonitor(idx) => {
                    active_monitor = idx;
                    capturer.select_monitor(idx);
                    sent_initial = false;
                    need_keyframe = true;
                    if let Some(enc) = encoder.as_mut() {
                        enc.force_keyframe();
                    }
                }
                HostWorkerCmd::RequestKeyframe => {
                    need_keyframe = true;
                    if let Some(enc) = encoder.as_mut() {
                        enc.force_keyframe();
                    }
                }
                HostWorkerCmd::QualityFeedback {
                    rtt_ms,
                    decode_fps,
                    target_bitrate_kbps,
                    target_fps,
                } => {
                    if rtt_ms > 180 || (decode_fps > 0.1 && decode_fps < (cur_fps as f32 * 0.6)) {
                        cur_kbps = ((cur_kbps * 4) / 5).max(min_kbps);
                        cur_fps = cur_fps.saturating_sub(4).max(min_fps);
                        last_drop_at = Instant::now();
                    } else if target_bitrate_kbps > 0 && target_fps > 0 {
                        cur_kbps = target_bitrate_kbps.clamp(min_kbps, max_kbps);
                        cur_fps = target_fps.clamp(min_fps, max_fps);
                    }
                    if let Some(enc) = encoder.as_mut() {
                        enc.update_rate(cur_fps, cur_kbps);
                    }
                }
                HostWorkerCmd::InjectInput(_)
                | HostWorkerCmd::ApplyRemoteClipboard(_)
                | HostWorkerCmd::SetBlockRemoteInput(_)
                | HostWorkerCmd::SetBlankScreen(_)
                | HostWorkerCmd::LockWorkstation
                | HostWorkerCmd::RebootAndReconnect
                | HostWorkerCmd::AudioToggle(_)
                | HostWorkerCmd::SendCtrlAltDel => {}
            }
        }

        let interval = Duration::from_millis((1000 / cur_fps.max(1)) as u64);
        let cap_timeout = (interval.as_millis() as u32).clamp(16, 60);

        let cap_start = Instant::now();
        let cap_res = capturer.capture_frame(cap_timeout);
        stats.capture += cap_start.elapsed();
        stats.captures += 1;
        let maybe_frame = match cap_res {
            Ok(CaptureResult::Frame(f)) => Some(f),
            Ok(CaptureResult::Unchanged) => {
                if !sent_initial || need_keyframe {
                    capturer.last_frame().cloned()
                } else {
                    None
                }
            }
            Err(e) => {
                tracing::warn!("capture error: {e:#}");
                std::thread::sleep(Duration::from_millis(100));
                None
            }
        };

        if let Some(frame) = maybe_frame {
            // Reserve 16 slots in outbound_tx for control/input/pong/chat
            if outbound_tx.capacity() <= 16 {
                stats.queue_full += 1;
                cur_kbps = ((cur_kbps * 3) / 4).max(min_kbps);
                cur_fps = cur_fps.saturating_sub(4).max(min_fps);
                last_drop_at = Instant::now();
                if let Some(enc) = encoder.as_mut() {
                    enc.update_rate(cur_fps, cur_kbps);
                    enc.force_keyframe();
                }
                std::thread::sleep(interval);
                continue;
            }

            if encoder.is_none() {
                match VideoEncoder::new(frame.width, frame.height, cur_fps, cur_kbps) {
                    Ok(enc) => {
                        tracing::info!("host video encoder active: {}", enc.backend_name());
                        encoder = Some(enc);
                    }
                    Err(e) => {
                        tracing::error!("video encoder init error: {e:#}");
                        return;
                    }
                }
            }

            if let Some(enc) = encoder.as_mut() {
                if need_keyframe {
                    enc.force_keyframe();
                    need_keyframe = false;
                }
                let enc_start = Instant::now();
                let enc_res = enc.encode_bgra(&frame.bgra, frame.width, frame.height);
                stats.encode += enc_start.elapsed();
                match enc_res {
                    Ok(Some(chunk)) => {
                        stats.frames += 1;
                        stats.bytes += chunk.data.len() as u64;
                        seq += 1;
                        sent_initial = true;
                        let ts_ms = chrono::Utc::now().timestamp_millis() as u64;
                        let pkt = VideoFramePacket {
                            monitor_index: active_monitor,
                            width: chunk.width,
                            height: chunk.height,
                            codec: chunk.codec,
                            is_keyframe: chunk.is_keyframe,
                            timestamp_ms: ts_ms,
                            seq,
                            data: chunk.data,
                        };
                        // Shared-session members get the same encoded frame (encode once).
                        let members = fanout.lock().map(|m| m.clone()).unwrap_or_default();
                        if !members.is_empty() {
                            let mut member_dropped = false;
                            for (_, tx) in &members {
                                if tx.capacity() <= 16
                                    || tx.try_send(SessionMessage::VideoFrame(pkt.clone())).is_err()
                                {
                                    member_dropped = true;
                                }
                            }
                            // A member that missed a frame can't decode until the next keyframe.
                            if member_dropped && last_member_kf.elapsed() >= Duration::from_secs(1) {
                                last_member_kf = Instant::now();
                                need_keyframe = true;
                            }
                        }
                        if outbound_tx.try_send(SessionMessage::VideoFrame(pkt)).is_err() {
                            stats.send_fail += 1;
                            cur_kbps = ((cur_kbps * 3) / 4).max(min_kbps);
                            cur_fps = cur_fps.saturating_sub(4).max(min_fps);
                            last_drop_at = Instant::now();
                            enc.update_rate(cur_fps, cur_kbps);
                            enc.force_keyframe();
                        } else if last_drop_at.elapsed() >= Duration::from_secs(3)
                            && last_ramp_at.elapsed() >= Duration::from_secs(2)
                        {
                            cur_kbps = ((cur_kbps * 115) / 100).min(max_kbps);
                            cur_fps = (cur_fps + 2).min(max_fps);
                            last_ramp_at = Instant::now();
                            enc.update_rate(cur_fps, cur_kbps);
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        tracing::warn!("encode frame error: {e:#}");
                    }
                }
            }
        }

        let elapsed = frame_start.elapsed();
        if elapsed < interval {
            std::thread::sleep(interval - elapsed);
        }
    }
}
