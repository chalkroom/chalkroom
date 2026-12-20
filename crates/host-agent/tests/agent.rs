//! chalkroom-host over real WebSockets, with the recording injector.

use futures_util::{SinkExt, StreamExt};
use host_agent::engine::Engine;
use host_agent::inject::mock::{Injected, Recorder, Recording};
use host_agent::{router, start, AgentConfig, AgentState};
use protocol::tunnel::{Frame, FrameKind, STREAM_WINDOW};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use protocol::{
    pair_ack_matches, pair_proof, resume_ack_matches, resume_proof, AgentToTab, DomCode, InputEvent, PointerMode,
    RefuseReason, TabToAgent, AGENT_PROTOCOL_VERSION,
};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;
const ORIGIN: &str = "https://chat.example.com";

struct Harness {
    addr: SocketAddr,
    log: Recording,
    state: Arc<AgentState>,
}

/// An app built for one site (`CHALKROOM_HOST_ORIGINS`).
async fn start_agent(fixed_code: Option<&str>) -> Harness {
    start_agent_for(fixed_code, vec![ORIGIN.into()]).await
}

/// `origins` empty: the app as people download it, open to the first site that pairs.
async fn start_agent_for(fixed_code: Option<&str>, origins: Vec<String>) -> Harness {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let recorder = Recorder::new(4);
    let log = recorder.log.clone();
    let engine = Engine::new(Box::new(recorder), Box::new(Vec::new), None, Duration::from_millis(300));
    let cfg = AgentConfig {
        port: addr.port(),
        allowed_origins: origins,
        pre_auth_timeout: Duration::from_millis(500),
        bad_code_delay: Duration::from_millis(10),
        test_api: true,
        ..AgentConfig::default()
    };
    let (status_tx, _status_rx) = tokio::sync::mpsc::unbounded_channel();
    std::mem::forget(_status_rx);
    let agent = start(cfg, engine, fixed_code.map(String::from), Some(log.clone()), status_tx);
    let app = router(agent.state.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Harness { addr, log, state: agent.state }
}

async fn connect_with(addr: SocketAddr, origin: Option<&str>, host: Option<&str>) -> Result<Ws, String> {
    let mut req = format!("ws://{addr}/").into_client_request().unwrap();
    if let Some(origin) = origin {
        req.headers_mut().insert("Origin", origin.parse().unwrap());
    }
    if let Some(host) = host {
        req.headers_mut().insert("Host", host.parse().unwrap());
    }
    connect_async(req).await.map(|(ws, _)| ws).map_err(|e| e.to_string())
}

async fn connect(addr: SocketAddr) -> Ws {
    connect_with(addr, Some(ORIGIN), None).await.expect("connect")
}

async fn send(ws: &mut Ws, msg: &TabToAgent) {
    ws.send(Message::Text(serde_json::to_string(msg).unwrap().into())).await.unwrap();
}

/// Next message from the app; `None` once the socket is closed. Panics after 3 s.
async fn recv(ws: &mut Ws) -> Option<AgentToTab> {
    loop {
        let msg = tokio::time::timeout(Duration::from_secs(3), ws.next()).await.expect("timed out");
        match msg {
            Some(Ok(Message::Text(text))) => return Some(serde_json::from_str(&text).unwrap()),
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            _ => return None,
        }
    }
}

async fn challenge(ws: &mut Ws) -> String {
    match recv(ws).await {
        Some(AgentToTab::Challenge { v, nonce, .. }) => {
            assert_eq!(v, AGENT_PROTOCOL_VERSION);
            nonce
        }
        other => panic!("expected a challenge, got {other:?}"),
    }
}

/// Pair with `code`; returns the session token.
async fn pair(ws: &mut Ws, code: &str) -> String {
    let nonce = challenge(ws).await;
    send(ws, &TabToAgent::Hello { v: AGENT_PROTOCOL_VERSION, client_nonce: "tab-nonce".into(), proof: pair_proof(code, &nonce, "tab-nonce") }).await;
    match recv(ws).await {
        Some(AgentToTab::Paired { proof, token, caps }) => {
            assert!(pair_ack_matches(code, "tab-nonce", &nonce, &proof), "the app proves it knows the code");
            assert!(caps.mouse_keyboard);
            token
        }
        other => panic!("expected Paired, got {other:?}"),
    }
}

async fn recorded(log: &Recording, expected: usize) -> Vec<Injected> {
    for _ in 0..100 {
        let events = log.lock().unwrap().clone();
        if events.len() >= expected {
            return events;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    log.lock().unwrap().clone()
}

fn key(code: DomCode, down: bool) -> InputEvent {
    InputEvent::Key { code, down, repeat: false }
}

#[tokio::test]
async fn pairs_and_injects_only_granted_input() {
    let h = start_agent(Some("TEST0000")).await;
    let mut ws = connect(h.addr).await;
    pair(&mut ws, "test-0000").await;
    send(&mut ws, &TabToAgent::Input { who: 1, ev: vec![key(DomCode::KeyA, true)] }).await;
    send(&mut ws, &TabToAgent::Control { who: 1, name: "Bo · 3fa2".into(), kbm: Some(PointerMode::Desktop), pad: None }).await;
    send(&mut ws, &TabToAgent::Input { who: 1, ev: vec![key(DomCode::KeyB, true), key(DomCode::KeyB, false)] }).await;
    send(&mut ws, &TabToAgent::Input { who: 2, ev: vec![key(DomCode::KeyC, true)] }).await;
    let events = recorded(&h.log, 2).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(events, vec![Injected::Key { code: DomCode::KeyB, down: true }, Injected::Key { code: DomCode::KeyB, down: false }]);
    assert_eq!(h.log.lock().unwrap().len(), 2, "nothing from members without a grant");
}

#[tokio::test]
async fn refuses_other_origins_and_hosts() {
    let h = start_agent(Some("TEST0000")).await;
    assert!(connect_with(h.addr, None, None).await.is_err(), "no Origin");
    assert!(connect_with(h.addr, Some("null"), None).await.is_err());
    assert!(connect_with(h.addr, Some("https://evil.example"), None).await.is_err());
    let rebinding = format!("evil.example:{}", h.addr.port());
    assert!(connect_with(h.addr, Some(ORIGIN), Some(&rebinding)).await.is_err(), "DNS rebinding");
    let localhost = format!("localhost:{}", h.addr.port());
    assert!(connect_with(h.addr, Some(ORIGIN), Some(&localhost)).await.is_ok());
}

async fn try_code(addr: SocketAddr, origin: &str, code: &str) -> Option<AgentToTab> {
    let mut ws = connect_with(addr, Some(origin), None).await.expect("connect");
    let nonce = challenge(&mut ws).await;
    send(&mut ws, &TabToAgent::Hello { v: AGENT_PROTOCOL_VERSION, client_nonce: "c".into(), proof: pair_proof(code, &nonce, "c") }).await;
    recv(&mut ws).await
}

#[tokio::test]
async fn wrong_codes_pause_pairing_for_that_site() {
    let h = start_agent(None).await;
    let code = h.state.pairing_code().unwrap();
    for attempt in 0..5 {
        let mut ws = connect(h.addr).await;
        let nonce = challenge(&mut ws).await;
        send(&mut ws, &TabToAgent::Hello { v: AGENT_PROTOCOL_VERSION, client_nonce: "c".into(), proof: pair_proof("WRONG000", &nonce, "c") }).await;
        let expected = if attempt < 4 { RefuseReason::BadCode } else { RefuseReason::Locked { retry_secs: 30 } };
        assert_eq!(recv(&mut ws).await, Some(AgentToTab::Refused { reason: expected }));
        assert_eq!(recv(&mut ws).await, None, "closed after refusing");
    }
    assert!(matches!(try_code(h.addr, ORIGIN, &code).await, Some(AgentToTab::Refused { reason: RefuseReason::Locked { .. } })));
}

#[tokio::test]
async fn without_a_built_in_site_the_first_to_pair_is_the_only_one() {
    let h = start_agent_for(None, Vec::new()).await;
    let code = h.state.pairing_code().unwrap();
    let evil = "https://evil.example";
    // Never without a web origin, whatever the list.
    assert!(connect_with(h.addr, None, None).await.is_err(), "no Origin");
    assert!(connect_with(h.addr, Some("null"), None).await.is_err());
    assert!(connect_with(h.addr, Some("chrome-extension://abcdefgh"), None).await.is_err());
    // A page that guesses pauses itself; the code the user reads stays good for their site.
    for attempt in 0..5 {
        let refused = try_code(h.addr, evil, "WRONG000").await;
        let expected = if attempt < 4 { RefuseReason::BadCode } else { RefuseReason::Locked { retry_secs: 30 } };
        assert_eq!(refused, Some(AgentToTab::Refused { reason: expected }));
    }
    assert_eq!(h.state.pairing_code().unwrap(), code);
    let mut ws = connect(h.addr).await;
    pair(&mut ws, &code).await;
    // From now on no other site gets as far as a challenge, even after this tab is gone.
    assert!(connect_with(h.addr, Some(evil), None).await.is_err());
    assert!(connect_with(h.addr, Some("http://127.0.0.1:3333"), None).await.is_err());
    send(&mut ws, &TabToAgent::Bye).await;
    while recv(&mut ws).await.is_some() {}
    assert!(connect_with(h.addr, Some(evil), None).await.is_err());
    let next = h.state.pairing_code().unwrap();
    let mut again = connect(h.addr).await;
    pair(&mut again, &next).await;
}

#[tokio::test]
async fn one_session_at_a_time_and_version_checked() {
    let h = start_agent(Some("TEST0000")).await;
    let mut first = connect(h.addr).await;
    pair(&mut first, "TEST0000").await;
    let mut second = connect(h.addr).await;
    let nonce = challenge(&mut second).await;
    send(&mut second, &TabToAgent::Hello { v: AGENT_PROTOCOL_VERSION, client_nonce: "c".into(), proof: pair_proof("TEST0000", &nonce, "c") }).await;
    assert_eq!(recv(&mut second).await, Some(AgentToTab::Refused { reason: RefuseReason::Busy }));

    let mut old = connect(h.addr).await;
    challenge(&mut old).await;
    send(&mut old, &TabToAgent::Hello { v: 999, client_nonce: "c".into(), proof: "p".into() }).await;
    assert_eq!(recv(&mut old).await, Some(AgentToTab::Refused { reason: RefuseReason::Version { agent_v: AGENT_PROTOCOL_VERSION } }));
}

#[tokio::test]
async fn sockets_must_pair_first_and_quickly() {
    let h = start_agent(Some("TEST0000")).await;
    let mut early = connect(h.addr).await;
    challenge(&mut early).await;
    send(&mut early, &TabToAgent::Input { who: 1, ev: vec![key(DomCode::KeyA, true)] }).await;
    assert_eq!(recv(&mut early).await, None, "input before pairing closes the socket");

    let mut silent = connect(h.addr).await;
    challenge(&mut silent).await;
    assert_eq!(recv(&mut silent).await, Some(AgentToTab::Refused { reason: RefuseReason::Timeout }));
    assert!(h.log.lock().unwrap().is_empty());
}

#[tokio::test]
async fn losing_the_tab_releases_everything_and_resume_keeps_the_grants() {
    let h = start_agent(Some("TEST0000")).await;
    let mut ws = connect(h.addr).await;
    let token = pair(&mut ws, "TEST0000").await;
    send(&mut ws, &TabToAgent::Control { who: 1, name: "Bo".into(), kbm: Some(PointerMode::Desktop), pad: None }).await;
    send(&mut ws, &TabToAgent::Input { who: 1, ev: vec![key(DomCode::ShiftLeft, true)] }).await;
    recorded(&h.log, 1).await;
    drop(ws);
    let events = recorded(&h.log, 2).await;
    assert_eq!(events[1], Injected::Key { code: DomCode::ShiftLeft, down: false }, "released when the tab went away");

    let mut again = connect(h.addr).await;
    let nonce = challenge(&mut again).await;
    send(&mut again, &TabToAgent::Resume { v: AGENT_PROTOCOL_VERSION, client_nonce: "c2".into(), proof: resume_proof(&token, &nonce, "c2") }).await;
    match recv(&mut again).await {
        Some(AgentToTab::Resumed { proof, .. }) => assert!(resume_ack_matches(&token, "c2", &nonce, &proof)),
        other => panic!("expected Resumed, got {other:?}"),
    }
    send(&mut again, &TabToAgent::Input { who: 1, ev: vec![key(DomCode::KeyX, true)] }).await;
    assert_eq!(recorded(&h.log, 3).await[2], Injected::Key { code: DomCode::KeyX, down: true });

    let mut forged = connect(h.addr).await;
    let nonce = challenge(&mut forged).await;
    send(&mut forged, &TabToAgent::Resume { v: AGENT_PROTOCOL_VERSION, client_nonce: "c".into(), proof: resume_proof("guess", &nonce, "c") }).await;
    assert_eq!(recv(&mut forged).await, Some(AgentToTab::Refused { reason: RefuseReason::BadToken }));
}

#[tokio::test]
async fn a_reloaded_tab_can_pair_again_right_away() {
    let h = start_agent(None).await;
    let first = h.state.pairing_code().unwrap();
    let mut ws = connect(h.addr).await;
    pair(&mut ws, &first).await;
    assert_eq!(h.state.pairing_code(), None, "no code while a tab is connected");
    drop(ws);
    let mut next_code = None;
    for _ in 0..50 {
        next_code = h.state.pairing_code();
        if next_code.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mut reloaded = connect(h.addr).await;
    pair(&mut reloaded, &next_code.expect("a new code once the tab is gone")).await;
}

#[tokio::test]
async fn stopping_on_the_host_ends_the_session() {
    let h = start_agent(Some("TEST0000")).await;
    let mut ws = connect(h.addr).await;
    pair(&mut ws, "TEST0000").await;
    send(&mut ws, &TabToAgent::Control { who: 1, name: "Bo".into(), kbm: Some(PointerMode::Desktop), pad: None }).await;
    send(&mut ws, &TabToAgent::Input { who: 1, ev: vec![key(DomCode::KeyA, true)] }).await;
    recorded(&h.log, 1).await;
    h.state.stop("test");
    assert_eq!(recv(&mut ws).await, Some(AgentToTab::Stopped { reason: "test".into() }));
    assert_eq!(recv(&mut ws).await, None);
    assert_eq!(recorded(&h.log, 2).await[1], Injected::Key { code: DomCode::KeyA, down: false });
    // A new pairing works right away.
    let mut next = connect(h.addr).await;
    pair(&mut next, "TEST0000").await;
}

#[tokio::test]
async fn bye_ends_the_session_and_oversized_frames_close_it() {
    let h = start_agent(Some("TEST0000")).await;
    let mut ws = connect(h.addr).await;
    pair(&mut ws, "TEST0000").await;
    send(&mut ws, &TabToAgent::Bye).await;
    assert_eq!(recv(&mut ws).await, None);
    let mut next = connect(h.addr).await;
    pair(&mut next, "TEST0000").await;
    let _ = next.send(Message::Text("x".repeat(64 * 1024).into())).await;
    let ended = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match next.next().await {
                None | Some(Err(_)) | Some(Ok(Message::Close(_))) => return true,
                _ => continue,
            }
        }
    })
    .await;
    assert_eq!(ended, Ok(true));
}

#[tokio::test]
async fn health_and_test_endpoints() {
    let h = start_agent(Some("TEST0000")).await;
    let mut stream = TcpStream::connect(h.addr).await.unwrap();
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    stream
        .write_all(format!("GET /__test/events HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n", h.addr.port()).as_bytes())
        .await
        .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.ends_with("[]"), "{response}");
}

// ---- Forwarded services ------------------------------------------------------------------

/// A TCP service that sends back whatever it gets.
async fn echo_service() -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buffer = [0u8; 4096];
                while let Ok(n) = socket.read(&mut buffer).await {
                    if n == 0 || socket.write_all(&buffer[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    addr
}

async fn send_frame(ws: &mut Ws, chan: u32, frame: Frame) {
    ws.send(Message::Binary(frame.encode_agent(chan).into())).await.unwrap();
}

/// Next tunnel frame from the app (text messages are skipped); `None` on close or after 2 s.
async fn recv_frame(ws: &mut Ws) -> Option<(u32, Frame)> {
    recv_frame_within(ws, Duration::from_secs(2)).await
}

async fn recv_frame_within(ws: &mut Ws, patience: Duration) -> Option<(u32, Frame)> {
    loop {
        match tokio::time::timeout(patience, ws.next()).await {
            Ok(Some(Ok(Message::Binary(bytes)))) => return Frame::decode_agent(&bytes),
            Ok(Some(Ok(Message::Text(_) | Message::Ping(_) | Message::Pong(_)))) => continue,
            _ => return None,
        }
    }
}

/// Data frames of `stream` until `len` bytes arrived, confirming them as a tab would pass on.
async fn recv_data(ws: &mut Ws, chan: u32, stream: u32, len: usize) -> Vec<u8> {
    let mut data = Vec::new();
    while data.len() < len {
        match recv_frame(ws).await {
            Some((c, frame)) if c == chan && frame.stream == stream && frame.kind == FrameKind::Data => {
                send_frame(ws, chan, Frame::window(stream, frame.payload.len() as u32)).await;
                data.extend_from_slice(&frame.payload);
            }
            Some((_, frame)) if frame.kind == FrameKind::Window => continue,
            other => panic!("expected data, got {other:?}"),
        }
    }
    data
}

#[tokio::test]
async fn forwards_streams_only_to_the_address_the_tab_named() {
    let h = start_agent(Some("TEST0000")).await;
    let service = echo_service().await.to_string();
    let mut ws = connect(h.addr).await;
    pair(&mut ws, "TEST0000").await;
    // Only a plain host:port is taken: nothing that would need interpreting.
    for (chan, bad) in ["", "localhost", "http://127.0.0.1:80", "127.0.0.1:80/x", "user@127.0.0.1:80", " 127.0.0.1:80", "127.0.0.1:0"].into_iter().enumerate() {
        send(&mut ws, &TabToAgent::Forward { chan: 20 + chan as u32, target: bad.into() }).await;
        assert_eq!(recv(&mut ws).await, Some(AgentToTab::ChanClosed { chan: 20 + chan as u32 }), "{bad}");
    }
    // Frames on a chan nobody set up go nowhere.
    send_frame(&mut ws, 5, Frame::open(1)).await;

    send(&mut ws, &TabToAgent::Forward { chan: 1, target: service.clone() }).await;
    send_frame(&mut ws, 1, Frame::open(7)).await;
    send_frame(&mut ws, 1, Frame::data(7, b"hello ")).await;
    send_frame(&mut ws, 1, Frame::data(7, b"service")).await;
    assert_eq!(recv_data(&mut ws, 1, 7, 13).await, b"hello service");
    assert_eq!(h.state.tunnels.open_streams(), 1);

    // Two streams stay apart; closing one leaves the other.
    send_frame(&mut ws, 1, Frame::open(8)).await;
    send_frame(&mut ws, 1, Frame::data(8, b"other")).await;
    assert_eq!(recv_data(&mut ws, 1, 8, 5).await, b"other");
    send_frame(&mut ws, 1, Frame::close(7)).await;
    send_frame(&mut ws, 1, Frame::data(8, b"!")).await;
    assert_eq!(recv_data(&mut ws, 1, 8, 1).await, b"!");
    assert_eq!(h.state.tunnels.open_streams(), 1);

    // Closing the chan ends what is left.
    send(&mut ws, &TabToAgent::CloseChan { chan: 1 }).await;
    send_frame(&mut ws, 1, Frame::data(8, b"late")).await;
    assert_eq!(recv_frame(&mut ws).await, None, "nothing comes back on a closed chan");
    assert_eq!(h.state.tunnels.open_streams(), 0);
}

#[tokio::test]
async fn a_service_that_refuses_the_connection_closes_the_stream() {
    // A port nothing listens on.
    let free = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
    let h = start_agent(Some("TEST0000")).await;
    let service = free.to_string();
    let mut ws = connect(h.addr).await;
    pair(&mut ws, "TEST0000").await;
    send(&mut ws, &TabToAgent::Forward { chan: 1, target: service.clone() }).await;
    send_frame(&mut ws, 1, Frame::open(3)).await;
    // Windows tries a closed loopback port for about two seconds before it reports the refusal.
    assert_eq!(recv_frame_within(&mut ws, Duration::from_secs(8)).await, Some((1, Frame::close(3))));
    assert_eq!(h.state.tunnels.open_streams(), 0);
}

#[tokio::test]
async fn a_stream_that_overruns_its_window_is_closed() {
    // A service that never reads.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            held.push(socket);
        }
    });
    let h = start_agent(Some("TEST0000")).await;
    let service = addr.to_string();
    let mut ws = connect(h.addr).await;
    pair(&mut ws, "TEST0000").await;
    send(&mut ws, &TabToAgent::Forward { chan: 1, target: service.clone() }).await;
    send_frame(&mut ws, 1, Frame::open(1)).await;
    let chunk = vec![0u8; 8 * 1024];
    let mut closed = false;
    // Far more than the window, never confirmed by the app (the service doesn't read).
    for _ in 0..(STREAM_WINDOW as usize / chunk.len()) * 40 {
        send_frame(&mut ws, 1, Frame::data(1, &chunk)).await;
    }
    while let Some((_, frame)) = recv_frame(&mut ws).await {
        if frame.kind == FrameKind::Close {
            closed = true;
            break;
        }
    }
    assert!(closed, "the app ends a stream whose sender ignores the window");
    assert_eq!(h.state.tunnels.open_streams(), 0);
}

#[tokio::test]
async fn two_apps_carry_a_connection_end_to_end() {
    // The sharer's app forwards the service; the viewer's app listens on a loopback port.
    let sharer = start_agent(Some("TEST0000")).await;
    let service = echo_service().await.to_string();
    let viewer = start_agent(Some("TEST0000")).await;
    let mut sharer_ws = connect(sharer.addr).await;
    pair(&mut sharer_ws, "TEST0000").await;
    let mut viewer_ws = connect(viewer.addr).await;
    pair(&mut viewer_ws, "TEST0000").await;
    send(&mut sharer_ws, &TabToAgent::Forward { chan: 4, target: service.clone() }).await;
    send(&mut viewer_ws, &TabToAgent::Listen { chan: 2 }).await;
    let port = match recv(&mut viewer_ws).await {
        Some(AgentToTab::Listening { chan: 2, port }) => port,
        other => panic!("expected Listening, got {other:?}"),
    };

    // What the two tabs and the link between them do: pass frames on, chan to chan.
    tokio::spawn(async move {
        loop {
            tokio::select! {
                msg = viewer_ws.next() => match msg {
                    Some(Ok(Message::Binary(bytes))) => {
                        let (_, frame) = Frame::decode_agent(&bytes).unwrap();
                        sharer_ws.send(Message::Binary(frame.encode_agent(4).into())).await.unwrap();
                    }
                    Some(Ok(_)) => {}
                    _ => return,
                },
                msg = sharer_ws.next() => match msg {
                    Some(Ok(Message::Binary(bytes))) => {
                        let (_, frame) = Frame::decode_agent(&bytes).unwrap();
                        viewer_ws.send(Message::Binary(frame.encode_agent(2).into())).await.unwrap();
                    }
                    Some(Ok(_)) => {}
                    _ => return,
                },
            }
        }
    });

    // Several megabytes each way: more than many windows, byte-exact.
    let payload: Vec<u8> = (0..3_000_000u32).map(|i| (i.wrapping_mul(31) >> 3) as u8).collect();
    let client = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let (mut read_half, mut write_half) = client.into_split();
    let sent = payload.clone();
    let writer = tokio::spawn(async move {
        write_half.write_all(&sent).await.unwrap();
        write_half
    });
    let mut back = vec![0u8; payload.len()];
    tokio::time::timeout(Duration::from_secs(20), read_half.read_exact(&mut back)).await.expect("echo in time").unwrap();
    assert!(back == payload, "what comes back is what was sent");
    assert_eq!((sharer.state.tunnels.open_streams(), viewer.state.tunnels.open_streams()), (1, 1));

    // The client hangs up: both ends let go.
    drop(writer.await.unwrap());
    drop(read_half);
    for _ in 0..100 {
        if sharer.state.tunnels.open_streams() + viewer.state.tunnels.open_streams() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!((sharer.state.tunnels.open_streams(), viewer.state.tunnels.open_streams()), (0, 0));
}

#[tokio::test]
async fn stopping_or_losing_the_tab_closes_every_forwarded_connection() {
    let h = start_agent(Some("TEST0000")).await;
    let service = echo_service().await.to_string();
    let mut ws = connect(h.addr).await;
    pair(&mut ws, "TEST0000").await;
    send(&mut ws, &TabToAgent::Listen { chan: 1 }).await;
    let port = match recv(&mut ws).await {
        Some(AgentToTab::Listening { port, .. }) => port,
        other => panic!("expected Listening, got {other:?}"),
    };
    let mut client = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    assert_eq!(recv_frame(&mut ws).await.map(|(chan, frame)| (chan, frame.kind)), Some((1, FrameKind::Open)));
    assert_eq!(h.state.tunnels.open_streams(), 1);

    // The stop shortcut (or Enter, Ctrl+C...): the connection ends and the port is gone.
    h.state.stop("test");
    assert_eq!(h.state.tunnels.open_streams(), 0);
    let mut byte = [0u8; 1];
    let read = tokio::time::timeout(Duration::from_secs(2), client.read(&mut byte)).await.expect("closed in time");
    assert!(matches!(read, Ok(0) | Err(_)), "the local connection is closed");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err(), "nothing listens any more");

    // A tab whose socket drops takes its connections with it.
    let mut ws = connect(h.addr).await;
    let code = h.state.pairing_code().expect("a code for the next pairing");
    pair(&mut ws, &code).await;
    send(&mut ws, &TabToAgent::Forward { chan: 1, target: service.clone() }).await;
    send_frame(&mut ws, 1, Frame::open(1)).await;
    send_frame(&mut ws, 1, Frame::data(1, b"x")).await;
    assert_eq!(recv_data(&mut ws, 1, 1, 1).await, b"x");
    drop(ws);
    for _ in 0..100 {
        if h.state.tunnels.open_streams() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(h.state.tunnels.open_streams(), 0);
}
