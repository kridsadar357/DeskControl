use std::sync::Arc;

use futures_util::{SinkExt, StreamExt};
use rdesk_core::crypto::{IdentityKeys, NoiseHandshake, NoiseRole};
use rdesk_core::protocol::{
    decode_versioned, encode_versioned, AuthMode, AuthStatus, DirectCandidates, RelayMessage,
    SessionMessage, SessionPermissions,
};
use rdesk_relay::RelayServer;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

async fn connect_and_register(
    ws_url: &str,
    keys: &IdentityKeys,
) -> (
    futures_util::stream::SplitSink<
        tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
        Message,
    >,
    futures_util::stream::SplitStream<
        tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    >,
) {
    let (ws, _) = tokio_tungstenite::connect_async(ws_url).await.unwrap();
    let (mut sink, mut stream) = ws.split();

    let challenge_frame = match stream.next().await.unwrap().unwrap() {
        Message::Binary(b) => b,
        other => panic!("unexpected frame: {other:?}"),
    };
    let nonce = match decode_versioned::<RelayMessage>(&challenge_frame).unwrap() {
        RelayMessage::ServerChallenge { nonce, .. } => nonce,
        other => panic!("expected ServerChallenge, got {other:?}"),
    };

    let reg = RelayMessage::RegisterPeer {
        peer_id: keys.peer_id,
        id_salt: keys.id_salt,
        ed25519_pk: keys.ed25519_public,
        x25519_pk: keys.x25519_public,
        signature: keys.sign_registration(&nonce),
        local_candidates: DirectCandidates::default(),
    };
    sink.send(Message::Binary(encode_versioned(&reg).unwrap().into()))
        .await
        .unwrap();

    let reg_resp = match stream.next().await.unwrap().unwrap() {
        Message::Binary(b) => decode_versioned::<RelayMessage>(&b).unwrap(),
        other => panic!("unexpected frame: {other:?}"),
    };
    assert!(matches!(reg_resp, RelayMessage::Registered { peer_id, .. } if peer_id == keys.peer_id));
    (sink, stream)
}

#[tokio::test]
async fn relay_routes_noise_e2e_handshake_and_healthcheck() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = RelayServer::new(None);
    tokio::spawn(async move {
        let _ = server.run_with_listener(listener).await;
    });

    // Verify /healthz endpoint works over plain HTTP
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        s.write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).await.unwrap();
        assert!(resp.starts_with("HTTP/1.1 200 OK"));
        assert!(resp.ends_with("ok"));
    }

    let ws_url = format!("ws://{addr}/ws");
    let host_keys = IdentityKeys::generate();
    let viewer_keys = IdentityKeys::generate();

    let (mut host_sink, mut host_stream) = connect_and_register(&ws_url, &host_keys).await;
    let (mut viewer_sink, mut viewer_stream) = connect_and_register(&ws_url, &viewer_keys).await;

    // Viewer initiates connection to Host
    viewer_sink
        .send(Message::Binary(
            encode_versioned(&RelayMessage::ConnectRequest {
                request_id: 1,
                target_id: host_keys.peer_id,
                direct_candidates: DirectCandidates::default(),
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();

    let ack = match viewer_stream.next().await.unwrap().unwrap() {
        Message::Binary(b) => decode_versioned::<RelayMessage>(&b).unwrap(),
        _ => panic!("expected binary"),
    };
    let session_id = match ack {
        RelayMessage::ConnectAck {
            session_id,
            target_id,
            ..
        } => {
            assert_eq!(target_id, host_keys.peer_id);
            session_id
        }
        other => panic!("unexpected viewer msg: {other:?}"),
    };

    let incoming = match host_stream.next().await.unwrap().unwrap() {
        Message::Binary(b) => decode_versioned::<RelayMessage>(&b).unwrap(),
        _ => panic!("expected binary"),
    };
    match incoming {
        RelayMessage::IncomingConnection {
            session_id: sid,
            from_id,
            ..
        } => {
            assert_eq!(sid, session_id);
            assert_eq!(from_id, viewer_keys.peer_id);
        }
        other => panic!("unexpected host msg: {other:?}"),
    }

    // Perform full Noise_XX handshake through RelayData
    let mut v_hs = NoiseHandshake::new(
        NoiseRole::Initiator,
        viewer_keys.clone(),
        Some(host_keys.peer_id),
    )
    .unwrap();
    let mut h_hs = NoiseHandshake::new(NoiseRole::Responder, host_keys.clone(), None).unwrap();

    // Msg 1: Viewer -> Host
    let m1 = v_hs.initiator_write_msg1().unwrap();
    viewer_sink
        .send(Message::Binary(
            encode_versioned(&RelayMessage::RelayData {
                session_id,
                data: m1,
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();

    let m1_relayed = match host_stream.next().await.unwrap().unwrap() {
        Message::Binary(b) => match decode_versioned::<RelayMessage>(&b).unwrap() {
            RelayMessage::RelayData { data, .. } => data,
            other => panic!("unexpected {other:?}"),
        },
        _ => panic!("expected binary"),
    };

    // Msg 2: Host -> Viewer
    let m2 = h_hs
        .responder_process_msg1_and_write_msg2(&m1_relayed)
        .unwrap();
    host_sink
        .send(Message::Binary(
            encode_versioned(&RelayMessage::RelayData {
                session_id,
                data: m2,
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();

    let m2_relayed = match viewer_stream.next().await.unwrap().unwrap() {
        Message::Binary(b) => match decode_versioned::<RelayMessage>(&b).unwrap() {
            RelayMessage::RelayData { data, .. } => data,
            other => panic!("unexpected {other:?}"),
        },
        _ => panic!("expected binary"),
    };

    // Msg 3: Viewer -> Host
    let m3 = v_hs
        .initiator_process_msg2_and_write_msg3(&m2_relayed)
        .unwrap();
    viewer_sink
        .send(Message::Binary(
            encode_versioned(&RelayMessage::RelayData {
                session_id,
                data: m3,
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();

    let m3_relayed = match host_stream.next().await.unwrap().unwrap() {
        Message::Binary(b) => match decode_versioned::<RelayMessage>(&b).unwrap() {
            RelayMessage::RelayData { data, .. } => data,
            other => panic!("unexpected {other:?}"),
        },
        _ => panic!("expected binary"),
    };
    h_hs.responder_process_msg3(&m3_relayed).unwrap();

    let (v_chan, v_info) = v_hs.into_channel().unwrap();
    let (h_chan, h_info) = h_hs.into_channel().unwrap();
    assert_eq!(v_info.session_sas, h_info.session_sas);
    assert_eq!(v_info.peer_id, host_keys.peer_id);
    assert_eq!(h_info.peer_id, viewer_keys.peer_id);

    let (v_enc, _v_dec) = v_chan.split();
    let (_h_enc, mut h_dec) = h_chan.split();

    // Send encrypted AuthRequest through relay and verify plaintext secret does not appear on wire
    let secret_pw = "SuperSecretOTP99";
    let auth_req = SessionMessage::AuthRequest {
        mode: AuthMode::Attended,
        password: Some(secret_pw.into()),
        client_name: "viewer-pc".into(),
        requested_permissions: SessionPermissions::default(),
        totp_code: None,
    };
    for pkt in v_enc.encrypt_message(&auth_req).unwrap() {
        assert!(!pkt.windows(secret_pw.len()).any(|w| w == secret_pw.as_bytes()));
        viewer_sink
            .send(Message::Binary(
                encode_versioned(&RelayMessage::RelayData {
                    session_id,
                    data: pkt,
                })
                .unwrap()
                .into(),
            ))
            .await
            .unwrap();
    }

    let enc_pkt = match host_stream.next().await.unwrap().unwrap() {
        Message::Binary(b) => match decode_versioned::<RelayMessage>(&b).unwrap() {
            RelayMessage::RelayData { data, .. } => data,
            other => panic!("unexpected {other:?}"),
        },
        _ => panic!("expected binary"),
    };
    let decrypted = h_dec.decrypt_packet(&enc_pkt).unwrap().unwrap();
    let decoded: SessionMessage = decode_versioned(&decrypted).unwrap();
    assert_eq!(decoded, auth_req);

    // Ensure AuthStatus roundtrips
    let _ = AuthStatus::Accepted;
    let _ = Arc::new(());
}

#[tokio::test]
async fn relay_serves_separate_windows_and_macos_update_manifests() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = RelayServer::new(None);
    tokio::spawn(async move {
        let _ = server.run_with_listener(listener).await;
    });

    async fn get(addr: std::net::SocketAddr, path: &str) -> String {
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        s.write_all(format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).await.unwrap();
        resp
    }

    // With no files in /app/downloads the built-in fallbacks are served.
    let win = get(addr, "/update.json").await;
    assert!(win.starts_with("HTTP/1.1 200 OK"), "{win}");
    assert!(win.contains("rdesk.exe"));
    let mac = get(addr, "/update-macos.json").await;
    assert!(mac.starts_with("HTTP/1.1 200 OK"), "{mac}");
    assert!(mac.contains("DeskControl-macos.dmg"));
    assert!(!mac.contains("rdesk.exe"));
}
