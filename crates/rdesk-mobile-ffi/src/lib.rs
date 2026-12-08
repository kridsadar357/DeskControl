use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use rdesk_core::crypto::{IdentityKeys, NoiseHandshake, NoiseRole};
use rdesk_core::protocol::{
    decode_versioned, encode_versioned, AuthMode, AuthStatus, ChatMessage, DirectCandidates,
    InputEvent, MonitorInfo, MouseButtonKind, PeerId, RelayMessage, SessionMessage,
    SessionPermissions, VideoCodec,
};
use serde::Serialize;
use tokio::sync::{mpsc, oneshot, RwLock};
use tokio_tungstenite::tungstenite::Message;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct RdeskMobileCallbacks {
    pub user_data: *mut c_void,
    pub on_relay_status: Option<extern "C" fn(*mut c_void, bool, *const c_char)>,
    pub on_session_event: Option<extern "C" fn(*mut c_void, *const c_char)>,
    pub on_video_frame: Option<
        extern "C" fn(*mut c_void, u32, u32, u32, bool, u64, *const u8, usize),
    >,
    pub on_chat: Option<extern "C" fn(*mut c_void, *const c_char, *const c_char, u64)>,
    pub on_audio: Option<extern "C" fn(*mut c_void, u32, u16, u64, *const u8, usize)>,
}

unsafe impl Send for RdeskMobileCallbacks {}
unsafe impl Sync for RdeskMobileCallbacks {}

#[derive(Serialize)]
#[serde(tag = "type")]
enum MobileSessionEvent {
    Connecting {
        target_id: u32,
        stage: String,
    },
    WaitingConsent {
        session_id: u64,
        sas: String,
        fingerprint: String,
    },
    Connected {
        session_id: u64,
        host_name: String,
        host_os: String,
        sas: String,
        fingerprint: String,
        monitors: Vec<MonitorInfo>,
    },
    Disconnected {
        reason: String,
    },
    ExecCommandOutput {
        req_id: u64,
        stdout: String,
        stderr: String,
        exit_code: i32,
        error: Option<String>,
    },
    OcrResult {
        req_id: u64,
        text: String,
        error: Option<String>,
    },
}

enum MobileCmd {
    Connect {
        target_id: PeerId,
        mode: AuthMode,
        password: Option<String>,
        client_name: String,
    },
    SendSession(SessionMessage),
    Disconnect,
}

pub struct RdeskMobileHandle {
    _rt: tokio::runtime::Runtime,
    cmd_tx: mpsc::Sender<MobileCmd>,
}

fn cstr_to_string(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(ptr).to_string_lossy().into_owned() }
}

fn emit_relay_status(cb: &RdeskMobileCallbacks, online: bool, msg: &str) {
    if let Some(f) = cb.on_relay_status {
        if let Ok(c) = CString::new(msg) {
            f(cb.user_data, online, c.as_ptr());
        }
    }
}

fn emit_session_event(cb: &RdeskMobileCallbacks, ev: &MobileSessionEvent) {
    if let Some(f) = cb.on_session_event {
        if let Ok(json) = serde_json::to_string(ev) {
            if let Ok(c) = CString::new(json) {
                f(cb.user_data, c.as_ptr());
            }
        }
    }
}

fn emit_chat(cb: &RdeskMobileCallbacks, chat: &ChatMessage) {
    if let Some(f) = cb.on_chat {
        if let (Ok(s), Ok(t)) = (
            CString::new(chat.sender_name.as_str()),
            CString::new(chat.text.as_str()),
        ) {
            f(cb.user_data, s.as_ptr(), t.as_ptr(), chat.timestamp_ms);
        }
    }
}

struct SharedMobile {
    identity: IdentityKeys,
    relay_tx: RwLock<Option<mpsc::Sender<RelayMessage>>>,
    pending_connects: RwLock<HashMap<u64, oneshot::Sender<Result<u64, String>>>>,
    session_rx_map: RwLock<HashMap<u64, mpsc::Sender<Vec<u8>>>>,
    active_session: RwLock<Option<(u64, mpsc::Sender<SessionMessage>)>>,
    client_name: RwLock<String>,
}

async fn run_mobile_engine(
    relay_url: String,
    callbacks: RdeskMobileCallbacks,
    mut cmd_rx: mpsc::Receiver<MobileCmd>,
) {
    let identity = IdentityKeys::generate();
    let shared = Arc::new(SharedMobile {
        identity,
        relay_tx: RwLock::new(None),
        pending_connects: RwLock::new(HashMap::new()),
        session_rx_map: RwLock::new(HashMap::new()),
        active_session: RwLock::new(None),
        client_name: RwLock::new("DeskControl Mobile".into()),
    });

    // Relay reconnect supervisor
    let s_rel = Arc::clone(&shared);
    let url_rel = relay_url.clone();
    tokio::spawn(async move {
        loop {
            run_relay_once(Arc::clone(&s_rel), &url_rel, callbacks).await;
            emit_relay_status(&callbacks, false, "Disconnected, reconnecting...");
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    });

    let mut next_req_id = 1u64;
    while let Some(cmd) = cmd_rx.recv().await {
        match cmd {
            MobileCmd::Connect {
                target_id,
                mode,
                password,
                client_name,
            } => {
                *shared.client_name.write().await = client_name.clone();
                let req_id = next_req_id;
                next_req_id += 1;
                let s = Arc::clone(&shared);
                tokio::spawn(async move {
                    run_mobile_session(s, req_id, target_id, mode, password, client_name, callbacks)
                        .await;
                });
            }
            MobileCmd::SendSession(msg) => {
                if let Some((_sid, tx)) = shared.active_session.read().await.as_ref() {
                    let _ = tx.try_send(msg);
                }
            }
            MobileCmd::Disconnect => {
                if let Some((sid, tx)) = shared.active_session.write().await.take() {
                    let _ = tx
                        .send(SessionMessage::Disconnect {
                            reason: "viewer disconnected".into(),
                        })
                        .await;
                    if let Some(rtx) = shared.relay_tx.read().await.clone() {
                        let _ = rtx
                            .send(RelayMessage::CloseSession {
                                session_id: sid,
                                reason: "viewer disconnected".into(),
                            })
                            .await;
                    }
                    shared.session_rx_map.write().await.remove(&sid);
                }
            }
        }
    }
}

async fn run_relay_once(
    shared: Arc<SharedMobile>,
    relay_url: &str,
    callbacks: RdeskMobileCallbacks,
) {
    emit_relay_status(&callbacks, false, "Connecting to relay...");
    let Ok(Ok((ws_stream, _))) =
        tokio::time::timeout(Duration::from_secs(8), tokio_tungstenite::connect_async(relay_url))
            .await
    else {
        emit_relay_status(&callbacks, false, "Relay connection failed");
        return;
    };

    let (mut sink, mut stream) = ws_stream.split();
    let Some(Ok(Message::Binary(ch_bytes))) = stream.next().await else {
        return;
    };
    let Ok(RelayMessage::ServerChallenge { nonce, .. }) =
        decode_versioned::<RelayMessage>(&ch_bytes)
    else {
        return;
    };

    let reg = RelayMessage::RegisterPeer {
        peer_id: shared.identity.peer_id,
        id_salt: shared.identity.id_salt,
        ed25519_pk: shared.identity.ed25519_public,
        x25519_pk: shared.identity.x25519_public,
        signature: shared.identity.sign_registration(&nonce),
        local_candidates: DirectCandidates::default(),
    };
    let Ok(reg_bytes) = encode_versioned(&reg) else {
        return;
    };
    if sink.send(Message::Binary(reg_bytes.into())).await.is_err() {
        return;
    }

    let Some(Ok(Message::Binary(resp_bytes))) = stream.next().await else {
        return;
    };
    match decode_versioned::<RelayMessage>(&resp_bytes) {
        Ok(RelayMessage::Registered { .. }) => {
            emit_relay_status(
                &callbacks,
                true,
                &format!("Ready ({})", shared.identity.peer_id),
            );
        }
        Ok(RelayMessage::RegistrationError { reason }) => {
            emit_relay_status(&callbacks, false, &reason);
            return;
        }
        _ => return,
    }

    let (out_tx, mut out_rx) = mpsc::channel::<RelayMessage>(1024);
    *shared.relay_tx.write().await = Some(out_tx);

    let writer = tokio::spawn(async move {
        let mut ping = tokio::time::interval(Duration::from_secs(20));
        loop {
            tokio::select! {
                Some(m) = out_rx.recv() => {
                    if let Ok(b) = encode_versioned(&m) {
                        if sink.send(Message::Binary(b.into())).await.is_err() {
                            break;
                        }
                    }
                }
                _ = ping.tick() => {
                    let ts_ms = chrono::Utc::now().timestamp_millis() as u64;
                    if let Ok(b) = encode_versioned(&RelayMessage::Ping { ts_ms }) {
                        if sink.send(Message::Binary(b.into())).await.is_err() {
                            break;
                        }
                    }
                }
            }
        }
    });

    while let Some(item) = stream.next().await {
        match item {
            Ok(Message::Binary(bin)) => {
                if let Ok(msg) = decode_versioned::<RelayMessage>(&bin) {
                    match msg {
                        RelayMessage::ConnectAck {
                            request_id,
                            session_id,
                            ..
                        } => {
                            if let Some(tx) = shared.pending_connects.write().await.remove(&request_id)
                            {
                                let _ = tx.send(Ok(session_id));
                            }
                        }
                        RelayMessage::ConnectError { request_id, reason } => {
                            if let Some(tx) = shared.pending_connects.write().await.remove(&request_id)
                            {
                                let _ = tx.send(Err(reason.to_string()));
                            }
                        }
                        RelayMessage::RelayData { session_id, data } => {
                            if let Some(tx) = shared.session_rx_map.read().await.get(&session_id).cloned()
                            {
                                let _ = tx.send(data).await;
                            }
                        }
                        RelayMessage::CloseSession { session_id, reason } => {
                            shared.session_rx_map.write().await.remove(&session_id);
                            if shared
                                .active_session
                                .read()
                                .await
                                .as_ref()
                                .map(|(s, _)| *s == session_id)
                                .unwrap_or(false)
                            {
                                *shared.active_session.write().await = None;
                                emit_session_event(
                                    &callbacks,
                                    &MobileSessionEvent::Disconnected { reason },
                                );
                            }
                        }
                        _ => {}
                    }
                }
            }
            Ok(Message::Close(_)) | Err(_) => break,
            _ => {}
        }
    }

    *shared.relay_tx.write().await = None;
    writer.abort();
}

async fn run_mobile_session(
    shared: Arc<SharedMobile>,
    req_id: u64,
    target_id: PeerId,
    mode: AuthMode,
    password: Option<String>,
    client_name: String,
    callbacks: RdeskMobileCallbacks,
) {
    emit_session_event(
        &callbacks,
        &MobileSessionEvent::Connecting {
            target_id: target_id.0,
            stage: "Contacting peer via relay...".into(),
        },
    );

    let Some(relay_tx) = shared.relay_tx.read().await.clone() else {
        emit_session_event(
            &callbacks,
            &MobileSessionEvent::Disconnected {
                reason: "Relay offline".into(),
            },
        );
        return;
    };

    let (ack_tx, ack_rx) = oneshot::channel();
    shared.pending_connects.write().await.insert(req_id, ack_tx);
    if relay_tx
        .send(RelayMessage::ConnectRequest {
            request_id: req_id,
            target_id,
            direct_candidates: DirectCandidates::default(),
        })
        .await
        .is_err()
    {
        shared.pending_connects.write().await.remove(&req_id);
        return;
    }

    let session_id = match tokio::time::timeout(Duration::from_secs(10), ack_rx).await {
        Ok(Ok(Ok(sid))) => sid,
        Ok(Ok(Err(reason))) => {
            emit_session_event(&callbacks, &MobileSessionEvent::Disconnected { reason });
            return;
        }
        _ => {
            shared.pending_connects.write().await.remove(&req_id);
            emit_session_event(
                &callbacks,
                &MobileSessionEvent::Disconnected {
                    reason: "Relay connect timeout".into(),
                },
            );
            return;
        }
    };

    let (pkt_tx, mut pkt_rx) = mpsc::channel::<Vec<u8>>(1024);
    shared.session_rx_map.write().await.insert(session_id, pkt_tx);

    // Noise_XX Initiator handshake
    let mut hs = match NoiseHandshake::new(NoiseRole::Initiator, shared.identity.clone(), Some(target_id)) {
        Ok(h) => h,
        Err(e) => {
            emit_session_event(
                &callbacks,
                &MobileSessionEvent::Disconnected {
                    reason: e.to_string(),
                },
            );
            return;
        }
    };
    let Ok(m1) = hs.initiator_write_msg1() else {
        return;
    };
    let _ = relay_tx
        .send(RelayMessage::RelayData {
            session_id,
            data: m1,
        })
        .await;

    let Some(m2) = tokio::time::timeout(Duration::from_secs(10), pkt_rx.recv())
        .await
        .ok()
        .flatten()
    else {
        emit_session_event(
            &callbacks,
            &MobileSessionEvent::Disconnected {
                reason: "Noise handshake timeout".into(),
            },
        );
        return;
    };

    let Ok(m3) = hs.initiator_process_msg2_and_write_msg3(&m2) else {
        emit_session_event(
            &callbacks,
            &MobileSessionEvent::Disconnected {
                reason: "Host identity verification failed".into(),
            },
        );
        return;
    };
    let _ = relay_tx
        .send(RelayMessage::RelayData {
            session_id,
            data: m3,
        })
        .await;

    let Ok((channel, peer_info)) = hs.into_channel() else {
        return;
    };
    let (enc, mut dec) = channel.split();
    let (out_tx, mut out_rx) = mpsc::channel::<SessionMessage>(512);
    *shared.active_session.write().await = Some((session_id, out_tx.clone()));

    let relay_writer = relay_tx.clone();
    let enc_task = tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            if let Ok(plain) = encode_versioned(&msg) {
                if let Ok(pkts) = enc.encrypt_frame(&plain) {
                    for p in pkts {
                        if relay_writer
                            .send(RelayMessage::RelayData {
                                session_id,
                                data: p,
                            })
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                }
            }
        }
    });

    let (clean_pw, totp_code) = match password {
        Some(raw) => {
            if let Some((p, t)) = raw.split_once('|') {
                (Some(p.to_string()), Some(t.trim().to_string()))
            } else {
                (Some(raw), None)
            }
        }
        None => (None, None),
    };
    let _ = out_tx
        .send(SessionMessage::AuthRequest {
            mode,
            password: clean_pw,
            client_name,
            requested_permissions: SessionPermissions::default(),
            totp_code,
        })
        .await;

    while let Some(pkt) = pkt_rx.recv().await {
        let Ok(Some(plain)) = dec.decrypt_packet(&pkt) else {
            continue;
        };
        let Ok(msg) = decode_versioned::<SessionMessage>(&plain) else {
            continue;
        };
        match msg {
            SessionMessage::AuthStatusUpdate {
                status,
                monitors,
                host_name,
                host_os,
                ..
            } => match status {
                AuthStatus::WaitingHostConsent => {
                    emit_session_event(
                        &callbacks,
                        &MobileSessionEvent::WaitingConsent {
                            session_id,
                            sas: peer_info.session_sas.clone(),
                            fingerprint: peer_info.fingerprint.clone(),
                        },
                    );
                }
                AuthStatus::Accepted => {
                    emit_session_event(
                        &callbacks,
                        &MobileSessionEvent::Connected {
                            session_id,
                            host_name,
                            host_os,
                            sas: peer_info.session_sas.clone(),
                            fingerprint: peer_info.fingerprint.clone(),
                            monitors,
                        },
                    );
                    let _ = out_tx.send(SessionMessage::RequestKeyframe).await;
                }
                AuthStatus::Denied(reason) => {
                    emit_session_event(&callbacks, &MobileSessionEvent::Disconnected { reason });
                    break;
                }
                AuthStatus::InvalidCredentials { retry_after_secs } => {
                    emit_session_event(
                        &callbacks,
                        &MobileSessionEvent::Disconnected {
                            reason: format!("Invalid credentials (retry in {retry_after_secs}s)"),
                        },
                    );
                    break;
                }
                AuthStatus::RateLimited { retry_after_secs } => {
                    emit_session_event(
                        &callbacks,
                        &MobileSessionEvent::Disconnected {
                            reason: format!("Rate limited (retry in {retry_after_secs}s)"),
                        },
                    );
                    break;
                }
                AuthStatus::TotpRequired => {
                    emit_session_event(
                        &callbacks,
                        &MobileSessionEvent::Disconnected {
                            reason: "2FA code required (enter in 2FA field)".into(),
                        },
                    );
                    break;
                }
            },
            SessionMessage::VideoFrame(vf) => {
                if vf.codec == VideoCodec::H264AnnexB {
                    if let Some(f) = callbacks.on_video_frame {
                        f(
                            callbacks.user_data,
                            vf.monitor_index,
                            vf.width,
                            vf.height,
                            vf.is_keyframe,
                            vf.timestamp_ms,
                            vf.data.as_ptr(),
                            vf.data.len(),
                        );
                    }
                }
            }
            SessionMessage::Chat(c) => {
                emit_chat(&callbacks, &c);
            }
            SessionMessage::Audio(pkt) => {
                if let Some(f) = callbacks.on_audio {
                    if let Ok(pcm) = zstd::stream::decode_all(pkt.data_zstd.as_slice()) {
                        if !pcm.is_empty() {
                            f(
                                callbacks.user_data,
                                pkt.sample_rate,
                                pkt.channels,
                                pkt.timestamp_ms,
                                pcm.as_ptr(),
                                pcm.len(),
                            );
                        }
                    }
                }
            }
            SessionMessage::ExecCommandOutput {
                req_id,
                stdout,
                stderr,
                exit_code,
                error,
            } => {
                emit_session_event(
                    &callbacks,
                    &MobileSessionEvent::ExecCommandOutput {
                        req_id,
                        stdout,
                        stderr,
                        exit_code,
                        error,
                    },
                );
            }
            SessionMessage::OcrResult {
                req_id,
                text,
                error,
            } => {
                emit_session_event(
                    &callbacks,
                    &MobileSessionEvent::OcrResult {
                        req_id,
                        text,
                        error,
                    },
                );
            }
            SessionMessage::Ping { ts_ms } => {
                let _ = out_tx.try_send(SessionMessage::Pong { ts_ms });
            }
            SessionMessage::Disconnect { reason } => {
                emit_session_event(&callbacks, &MobileSessionEvent::Disconnected { reason });
                break;
            }
            _ => {}
        }
    }

    *shared.active_session.write().await = None;
    shared.session_rx_map.write().await.remove(&session_id);
    enc_task.abort();
}

#[no_mangle]
pub extern "C" fn rdesk_mobile_create(
    relay_url: *const c_char,
    callbacks: RdeskMobileCallbacks,
) -> *mut RdeskMobileHandle {
    let url = cstr_to_string(relay_url);
    // wss:// needs a process-wide rustls CryptoProvider; ignore "already installed".
    let _ = rustls::crypto::ring::default_provider().install_default();
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(_) => return std::ptr::null_mut(),
    };
    let (cmd_tx, cmd_rx) = mpsc::channel(256);
    rt.spawn(async move {
        run_mobile_engine(url, callbacks, cmd_rx).await;
    });
    Box::into_raw(Box::new(RdeskMobileHandle { _rt: rt, cmd_tx }))
}

#[no_mangle]
pub extern "C" fn rdesk_mobile_connect(
    handle: *mut RdeskMobileHandle,
    target_id: u32,
    unattended: bool,
    password: *const c_char,
    client_name: *const c_char,
) {
    if handle.is_null() {
        return;
    }
    let h = unsafe { &*handle };
    let Ok(pid) = PeerId::new(target_id) else {
        return;
    };
    let pw_str = cstr_to_string(password);
    let pw = if pw_str.trim().is_empty() {
        None
    } else {
        Some(pw_str.trim().to_string())
    };
    let cname = cstr_to_string(client_name);
    let _ = h.cmd_tx.try_send(MobileCmd::Connect {
        target_id: pid,
        mode: if unattended {
            AuthMode::Unattended
        } else {
            AuthMode::Attended
        },
        password: pw,
        client_name: if cname.is_empty() {
            "DeskControl Mobile".into()
        } else {
            cname
        },
    });
}

#[no_mangle]
pub extern "C" fn rdesk_mobile_send_mouse_move(
    handle: *mut RdeskMobileHandle,
    x_norm: f32,
    y_norm: f32,
    monitor_index: u32,
) {
    if handle.is_null() {
        return;
    }
    let h = unsafe { &*handle };
    let _ = h.cmd_tx.try_send(MobileCmd::SendSession(SessionMessage::Input(
        InputEvent::MouseMove {
            x_norm,
            y_norm,
            monitor_index,
        },
    )));
}

#[no_mangle]
pub extern "C" fn rdesk_mobile_send_mouse_button(
    handle: *mut RdeskMobileHandle,
    button: u8,
    pressed: bool,
    x_norm: f32,
    y_norm: f32,
    monitor_index: u32,
) {
    if handle.is_null() {
        return;
    }
    let h = unsafe { &*handle };
    let btn = match button {
        1 => MouseButtonKind::Right,
        2 => MouseButtonKind::Middle,
        _ => MouseButtonKind::Left,
    };
    let _ = h.cmd_tx.try_send(MobileCmd::SendSession(SessionMessage::Input(
        InputEvent::MouseButton {
            button: btn,
            pressed,
            x_norm,
            y_norm,
            monitor_index,
        },
    )));
}

#[no_mangle]
pub extern "C" fn rdesk_mobile_send_mouse_wheel(
    handle: *mut RdeskMobileHandle,
    delta_x: i32,
    delta_y: i32,
) {
    if handle.is_null() {
        return;
    }
    let h = unsafe { &*handle };
    let _ = h.cmd_tx.try_send(MobileCmd::SendSession(SessionMessage::Input(
        InputEvent::MouseWheel { delta_x, delta_y },
    )));
}

#[no_mangle]
pub extern "C" fn rdesk_mobile_send_key(
    handle: *mut RdeskMobileHandle,
    vk: u16,
    scan_code: u16,
    extended: bool,
    pressed: bool,
) {
    if handle.is_null() {
        return;
    }
    let h = unsafe { &*handle };
    let _ = h.cmd_tx.try_send(MobileCmd::SendSession(SessionMessage::Input(
        InputEvent::Key {
            vk,
            scan_code,
            extended,
            pressed,
        },
    )));
}

#[no_mangle]
pub extern "C" fn rdesk_mobile_send_unicode_text(
    handle: *mut RdeskMobileHandle,
    text: *const c_char,
) {
    if handle.is_null() {
        return;
    }
    let h = unsafe { &*handle };
    let s = cstr_to_string(text);
    if !s.is_empty() {
        let _ = h.cmd_tx.try_send(MobileCmd::SendSession(SessionMessage::Input(
            InputEvent::UnicodeText { text: s },
        )));
    }
}

#[no_mangle]
pub extern "C" fn rdesk_mobile_send_chat(handle: *mut RdeskMobileHandle, text: *const c_char) {
    if handle.is_null() {
        return;
    }
    let h = unsafe { &*handle };
    let s = cstr_to_string(text);
    if !s.trim().is_empty() {
        let msg = ChatMessage {
            id: chrono::Utc::now().timestamp_millis() as u64,
            sender_name: "Mobile".into(),
            text: s.trim().to_string(),
            timestamp_ms: chrono::Utc::now().timestamp_millis() as u64,
        };
        let _ = h
            .cmd_tx
            .try_send(MobileCmd::SendSession(SessionMessage::Chat(msg)));
    }
}

#[no_mangle]
pub extern "C" fn rdesk_mobile_select_monitor(
    handle: *mut RdeskMobileHandle,
    monitor_index: u32,
) {
    if handle.is_null() {
        return;
    }
    let h = unsafe { &*handle };
    let _ = h
        .cmd_tx
        .try_send(MobileCmd::SendSession(SessionMessage::SelectMonitor {
            monitor_index,
        }));
}

#[no_mangle]
pub extern "C" fn rdesk_mobile_request_keyframe(handle: *mut RdeskMobileHandle) {
    if handle.is_null() {
        return;
    }
    let h = unsafe { &*handle };
    let _ = h
        .cmd_tx
        .try_send(MobileCmd::SendSession(SessionMessage::RequestKeyframe));
}

#[no_mangle]
pub extern "C" fn rdesk_mobile_set_audio(handle: *mut RdeskMobileHandle, enabled: bool) {
    if handle.is_null() {
        return;
    }
    let h = unsafe { &*handle };
    let _ = h
        .cmd_tx
        .try_send(MobileCmd::SendSession(SessionMessage::AudioToggle {
            enabled,
        }));
}

#[no_mangle]
pub extern "C" fn rdesk_mobile_set_blank_screen(handle: *mut RdeskMobileHandle, enabled: bool) {
    if handle.is_null() {
        return;
    }
    let h = unsafe { &*handle };
    let _ = h
        .cmd_tx
        .try_send(MobileCmd::SendSession(SessionMessage::SetBlankScreen(
            enabled,
        )));
}

#[no_mangle]
pub extern "C" fn rdesk_mobile_set_block_input(handle: *mut RdeskMobileHandle, enabled: bool) {
    if handle.is_null() {
        return;
    }
    let h = unsafe { &*handle };
    let _ = h
        .cmd_tx
        .try_send(MobileCmd::SendSession(SessionMessage::SetBlockRemoteInput(
            enabled,
        )));
}

#[no_mangle]
pub extern "C" fn rdesk_mobile_exec_command(
    handle: *mut RdeskMobileHandle,
    req_id: u64,
    command: *const c_char,
) {
    if handle.is_null() {
        return;
    }
    let h = unsafe { &*handle };
    let cmd = cstr_to_string(command);
    let _ = h
        .cmd_tx
        .try_send(MobileCmd::SendSession(SessionMessage::ExecCommand {
            req_id,
            command: cmd,
        }));
}

#[no_mangle]
pub extern "C" fn rdesk_mobile_ocr_request(
    handle: *mut RdeskMobileHandle,
    req_id: u64,
    monitor_index: u32,
) {
    if handle.is_null() {
        return;
    }
    let h = unsafe { &*handle };
    let _ = h
        .cmd_tx
        .try_send(MobileCmd::SendSession(SessionMessage::OcrRequest {
            req_id,
            monitor_index,
            x_norm: 0.0,
            y_norm: 0.0,
            w_norm: 1.0,
            h_norm: 1.0,
        }));
}

#[no_mangle]
pub extern "C" fn rdesk_mobile_disconnect(handle: *mut RdeskMobileHandle) {
    if handle.is_null() {
        return;
    }
    let h = unsafe { &*handle };
    let _ = h.cmd_tx.try_send(MobileCmd::Disconnect);
}

#[no_mangle]
pub extern "C" fn rdesk_mobile_destroy(handle: *mut RdeskMobileHandle) {
    if handle.is_null() {
        return;
    }
    unsafe {
        let boxed = Box::from_raw(handle);
        let _ = boxed.cmd_tx.try_send(MobileCmd::Disconnect);
        drop(boxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tokio::net::TcpListener;

    #[derive(Default)]
    struct TestSink {
        relay_online: bool,
        connected: bool,
        frames: Vec<Vec<u8>>,
    }

    extern "C" fn on_relay(ud: *mut c_void, online: bool, _msg: *const c_char) {
        let st = unsafe { &*(ud as *const Mutex<TestSink>) };
        st.lock().unwrap().relay_online = online;
    }

    extern "C" fn on_ev(ud: *mut c_void, json: *const c_char) {
        let s = unsafe { CStr::from_ptr(json).to_string_lossy() };
        if s.contains("\"Connected\"") {
            let st = unsafe { &*(ud as *const Mutex<TestSink>) };
            st.lock().unwrap().connected = true;
        }
    }

    extern "C" fn on_frame(
        ud: *mut c_void,
        _mon: u32,
        _w: u32,
        _h: u32,
        _kf: bool,
        _ts: u64,
        data: *const u8,
        len: usize,
    ) {
        let slice = unsafe { std::slice::from_raw_parts(data, len) };
        let st = unsafe { &*(ud as *const Mutex<TestSink>) };
        st.lock().unwrap().frames.push(slice.to_vec());
    }

    #[test]
    fn ffi_connects_e2e_over_relay_and_receives_h264_frame() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();

        let (addr, host_id) = rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move {
                rdesk_relay::RelayServer::new(None)
                    .run_with_listener(listener)
                    .await
                    .unwrap();
            });

            let host_keys = IdentityKeys::generate();
            let host_peer_id = host_keys.peer_id;
            let ws_url = format!("ws://{addr}/ws");

            // Minimal simulated host over relay
            tokio::spawn(async move {
                let (ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
                let (mut sink, mut stream) = ws.split();
                let Some(Ok(Message::Binary(ch))) = stream.next().await else {
                    return;
                };
                let RelayMessage::ServerChallenge { nonce, .. } =
                    decode_versioned(&ch).unwrap()
                else {
                    return;
                };
                let reg = encode_versioned(&RelayMessage::RegisterPeer {
                    peer_id: host_keys.peer_id,
                    id_salt: host_keys.id_salt,
                    ed25519_pk: host_keys.ed25519_public,
                    x25519_pk: host_keys.x25519_public,
                    signature: host_keys.sign_registration(&nonce),
                    local_candidates: DirectCandidates::default(),
                })
                .unwrap();
                sink.send(Message::Binary(reg.into())).await.unwrap();
                let _ = stream.next().await;

                let mut hs: Option<NoiseHandshake> = None;
                let mut hs_step = 0u8;
                let mut enc_opt = None;
                let mut dec_opt = None;

                while let Some(Ok(Message::Binary(b))) = stream.next().await {
                    match decode_versioned::<RelayMessage>(&b).unwrap() {
                        RelayMessage::IncomingConnection {
                            session_id,
                            from_id,
                            ..
                        } => {
                            hs = Some(
                                NoiseHandshake::new(
                                    NoiseRole::Responder,
                                    host_keys.clone(),
                                    Some(from_id),
                                )
                                .unwrap(),
                            );
                            hs_step = 0;
                            let _ = session_id;
                        }
                        RelayMessage::RelayData { session_id, data } => {
                            if let Some(mut h) = hs.take() {
                                if hs_step == 0 {
                                    let m2 = h.responder_process_msg1_and_write_msg2(&data).unwrap();
                                    let r = encode_versioned(&RelayMessage::RelayData {
                                        session_id,
                                        data: m2,
                                    })
                                    .unwrap();
                                    sink.send(Message::Binary(r.into())).await.unwrap();
                                    hs_step = 1;
                                    hs = Some(h);
                                    continue;
                                } else {
                                    h.responder_process_msg3(&data).unwrap();
                                    let (ch, _) = h.into_channel().unwrap();
                                    let (e, d) = ch.split();
                                    enc_opt = Some(e);
                                    dec_opt = Some(d);
                                    continue;
                                }
                            }
                            if let (Some(enc), Some(dec)) = (&enc_opt, &mut dec_opt) {
                                if let Some(plain) = dec.decrypt_packet(&data).unwrap() {
                                    if let SessionMessage::AuthRequest { .. } =
                                        decode_versioned(&plain).unwrap()
                                    {
                                        let acc = encode_versioned(&SessionMessage::AuthStatusUpdate {
                                            status: AuthStatus::Accepted,
                                            permissions: SessionPermissions::default(),
                                            monitors: vec![],
                                            host_name: "TestHost".into(),
                                            host_os: "Windows".into(),
                                        })
                                        .unwrap();
                                        for p in enc.encrypt_frame(&acc).unwrap() {
                                            let r = encode_versioned(&RelayMessage::RelayData {
                                                session_id,
                                                data: p,
                                            })
                                            .unwrap();
                                            sink.send(Message::Binary(r.into())).await.unwrap();
                                        }
                                        let vf = encode_versioned(&SessionMessage::VideoFrame(
                                            rdesk_core::protocol::VideoFramePacket {
                                                monitor_index: 0,
                                                width: 1280,
                                                height: 720,
                                                codec: VideoCodec::H264AnnexB,
                                                is_keyframe: true,
                                                timestamp_ms: 1,
                                                seq: 1,
                                                data: vec![0, 0, 0, 1, 0x67, 0x42],
                                            },
                                        ))
                                        .unwrap();
                                        for p in enc.encrypt_frame(&vf).unwrap() {
                                            let r = encode_versioned(&RelayMessage::RelayData {
                                                session_id,
                                                data: p,
                                            })
                                            .unwrap();
                                            sink.send(Message::Binary(r.into())).await.unwrap();
                                        }
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            });

            (addr, host_peer_id)
        });

        let sink_state = Box::new(Mutex::new(TestSink::default()));
        let ud = (&*sink_state as *const Mutex<TestSink>) as *mut c_void;
        let url_c = CString::new(format!("ws://{addr}/ws")).unwrap();
        let handle = rdesk_mobile_create(
            url_c.as_ptr(),
            RdeskMobileCallbacks {
                user_data: ud,
                on_relay_status: Some(on_relay),
                on_session_event: Some(on_ev),
                on_video_frame: Some(on_frame),
                on_chat: None,
                on_audio: None,
            },
        );
        assert!(!handle.is_null());

        for _ in 0..40 {
            if sink_state.lock().unwrap().relay_online {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(sink_state.lock().unwrap().relay_online);

        let pw_c = CString::new("").unwrap();
        let name_c = CString::new("NativeTest").unwrap();
        rdesk_mobile_connect(handle, host_id.0, false, pw_c.as_ptr(), name_c.as_ptr());

        for _ in 0..60 {
            if !sink_state.lock().unwrap().frames.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }

        let guard = sink_state.lock().unwrap();
        assert!(guard.connected);
        assert_eq!(guard.frames.len(), 1);
        assert_eq!(guard.frames[0], vec![0, 0, 0, 1, 0x67, 0x42]);
        drop(guard);

        rdesk_mobile_destroy(handle);
    }
}
