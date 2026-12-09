//! Audio over WebRTC beside `/audio` (CORE-API 11, 2026-11-28) against a real server on ephemeral ports: the test
//! plays the PHONE with a second str0m `Rtc`, makes the offer with an unordered, zero-retransmit "audio" channel,
//! applies the server's answer and drives both sides over real UDP on 127.0.0.1. The server's WebRTC port is always 0
//! (a free one): a test never binds UDP 8844, and the null engine means no audio device is opened.

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use str0m::change::{SdpAnswer, SdpOffer};
use str0m::channel::{ChannelConfig, Reliability};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Input, Output, Rtc};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use wl_core::packet::{self, Header};
use wl_core::types::{Musician, Role, SavedState};
use wl_audio::EngineCommand;
use wl_server::app::{self, AppState};
use wl_server::engine::FakeEngine;
use wl_server::library::LibraryStore;

const WAIT: Duration = Duration::from_secs(5);
/// The phone sends a keepalive `ping` this often, as a real one does (the server drops a socket after 6 s).
const PING_EVERY: Duration = Duration::from_secs(2);

struct Server {
    plain: u16,
    app: Arc<AppState>,
    engine: Arc<FakeEngine>,
}

impl Server {
    fn password(&self) -> String {
        self.app.snapshot().band_password.expect("the server always has a band password")
    }
}

/// A server on 127.0.0.1:<ephemeral>, a temp data folder, the fake engine and one saved musician, "ana"; its WebRTC
/// path binds UDP port 0.
async fn start(dir: &Path) -> Server {
    let mut saved = SavedState::fresh();
    saved.musicians.push(Musician { id: "ana".into(), name: "Ana".into(), role: Role::Musician });
    let library = LibraryStore::open(dir.join("library")).unwrap();
    let engine = Arc::new(FakeEngine::new());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let plain = listener.local_addr().unwrap().port();
    let origins = vec![format!("http://localhost:{plain}"), format!("http://127.0.0.1:{plain}")];
    let app = Arc::new(AppState::new(dir.to_path_buf(), saved, library, engine.clone(), origins));
    app.start_rtc(0);
    let router = app::router(app.clone(), None);
    tokio::spawn(app::serve_plain_listener(router, listener));
    Server { plain, app, engine }
}

/// A `/ws` client on the plain door, as a phone.
struct Client {
    ws: WebSocketStream<TcpStream>,
    next_id: i64,
    seen: VecDeque<Value>,
    last_ping: Instant,
    keepalives: usize,
}

impl Client {
    async fn connect(port: u16) -> Client {
        let tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let url = format!("ws://127.0.0.1:{port}/ws");
        let (ws, _) = tokio_tungstenite::client_async(url, tcp).await.unwrap();
        Client { ws, next_id: 100, seen: VecDeque::new(), last_ping: Instant::now(), keepalives: 0 }
    }

    async fn ping(&mut self) {
        self.keepalives += 1;
        self.last_ping = Instant::now();
        let ping = json!({"v": 1, "type": "ping", "t_client": 0}).to_string();
        self.ws.send(Message::Text(ping.into())).await.unwrap();
    }

    async fn send(&mut self, v: Value) {
        if self.last_ping.elapsed() >= PING_EVERY {
            self.ping().await;
        }
        self.ws.send(Message::Text(v.to_string().into())).await.unwrap();
    }

    /// The next frame that is not an answer to a keepalive `ping`.
    async fn next_frame(&mut self) -> Value {
        loop {
            let frame = timeout(WAIT, self.ws.next()).await.expect("no frame within 5 s");
            let v: Value = match frame {
                Some(Ok(Message::Text(t))) => serde_json::from_str(t.as_str()).unwrap(),
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => panic!("the socket closed, a frame was due"),
                Some(Ok(_)) => continue,
            };
            if v["type"] == "pong" && self.keepalives > 0 {
                self.keepalives -= 1;
                continue;
            }
            return v;
        }
    }

    async fn wait_for(&mut self, want: impl Fn(&Value) -> bool) -> Value {
        if let Some(i) = self.seen.iter().position(&want) {
            return self.seen.remove(i).unwrap();
        }
        loop {
            let v = self.next_frame().await;
            if want(&v) {
                return v;
            }
            self.seen.push_back(v);
        }
    }

    async fn hello(&mut self) -> Value {
        let hello = json!({"v": 1, "type": "hello", "client": {"app": "test", "version": "0", "ua": "test"}});
        self.send(hello).await;
        self.wait_for(|v| v["type"] == "welcome").await
    }

    /// A command with a fresh id: the `ok` or `error` that answers it.
    async fn call(&mut self, mut v: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        v["v"] = json!(1);
        v["id"] = json!(id);
        self.send(v).await;
        self.wait_for(|m| m["re"] == json!(id) && (m["type"] == "ok" || m["type"] == "error")).await
    }
}

/// A joined phone: `hello`, `join` with the band password, and the `state` that follows.
async fn joined(server: &Server) -> Client {
    let (client, _) = joined_with_token(server).await;
    client
}

/// A joined phone and the token its `join` answered with (a takeover needs it).
async fn joined_with_token(server: &Server) -> (Client, String) {
    let password = server.password();
    let mut c = Client::connect(server.plain).await;
    c.hello().await;
    let reply = c.call(json!({"type": "join", "musician_id": "ana", "password": password})).await;
    assert_eq!(reply["type"], "ok", "{reply}");
    let token = reply["token"].as_str().expect("a token").to_string();
    c.wait_for(|v| v["type"] == "state").await;
    (c, token)
}

/// `/audio?ticket=` on the plain door: the socket, or the HTTP status that refused it.
async fn audio(server: &Server, ticket: &str) -> Result<WebSocketStream<MaybeTlsStream<TcpStream>>, u16> {
    let url = format!("ws://127.0.0.1:{}/audio?ticket={ticket}", server.plain);
    match tokio_tungstenite::connect_async(url).await {
        Ok((ws, _)) => Ok(ws),
        Err(tokio_tungstenite::tungstenite::Error::Http(r)) => Err(r.status().as_u16()),
        Err(e) => panic!("/audio: {e}"),
    }
}

/// A new `audio.ticket` for the socket's musician.
async fn ticket(ws: &mut Client) -> String {
    let reply = ws.call(json!({"type": "audio.ticket"})).await;
    assert_eq!(reply["type"], "ok", "{reply}");
    reply["ticket"].as_str().expect("a ticket").to_string()
}

/// The engine's phone commands for this musician, in order: `joined` and `left`.
fn phone_commands(engine: &FakeEngine, musician_id: &str) -> Vec<&'static str> {
    engine
        .sent()
        .into_iter()
        .filter_map(|c| match c {
            EngineCommand::PhoneJoined { musician_id: id } if id == musician_id => Some("joined"),
            EngineCommand::PhoneLeft { musician_id: id } if id == musician_id => Some("left"),
            _ => None,
        })
        .collect()
}

fn code(v: &Value) -> &str {
    assert_eq!(v["type"], "error", "expected an error, got {v}");
    v["code"].as_str().unwrap()
}

/// The test's phone: a str0m `Rtc` on a real UDP socket, its own host candidate, the packets its "audio" channel
/// delivered.
struct PhoneRtc {
    rtc: Rtc,
    udp: UdpSocket,
    addr: SocketAddr,
    /// When str0m wants to be driven again.
    next: Instant,
    /// The "audio" channel opened (the phone saw `ChannelOpen`).
    open: bool,
    packets: Vec<Vec<u8>>,
}

impl PhoneRtc {
    async fn new() -> PhoneRtc {
        let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = udp.local_addr().unwrap();
        let mut rtc = Rtc::new(Instant::now());
        rtc.add_local_candidate(Candidate::host(addr, "udp").unwrap()).unwrap();
        PhoneRtc { rtc, udp, addr, next: Instant::now(), open: false, packets: Vec::new() }
    }

    /// The offer, with the one data channel: "audio", unordered, no retransmits (CORE-API 11).
    fn offer(&mut self) -> (SdpOffer, str0m::change::SdpPendingOffer) {
        let mut change = self.rtc.sdp_api();
        let config = ChannelConfig {
            label: "audio".into(),
            ordered: false,
            reliability: Reliability::MaxRetransmits { retransmits: 0 },
            ..Default::default()
        };
        change.add_channel_with_config(config);
        change.apply().unwrap()
    }

    /// Drains str0m's output: datagrams go out, the events are kept.
    async fn step(&mut self) {
        loop {
            match self.rtc.poll_output().expect("the phone's peer connection") {
                Output::Transmit(t) => {
                    let _ = self.udp.send_to(&t.contents, t.destination).await;
                }
                Output::Timeout(next) => {
                    self.next = next;
                    return;
                }
                Output::Event(str0m::Event::ChannelOpen(..)) => self.open = true,
                Output::Event(str0m::Event::ChannelData(data)) => self.packets.push(data.data),
                Output::Event(_) => {}
            }
        }
    }
}

/// A mix packet as `/audio` sends it (CORE-API section 6): 528 bytes, version 1.
fn mix_packet(seq: u32) -> Bytes {
    let header = Header { flags: 0, frames: 128, seq, capture_us: 1_000 * seq as u64 };
    Bytes::from(packet::encode(&header, &[0u8; 512]).unwrap())
}

/// Drives the phone's peer connection against the server's until it has `want` packets, pushing one mix packet per
/// round trip from `first_seq`; bounded by `limit`.
async fn receive_packets(
    ws: &mut Client,
    phone: &mut PhoneRtc,
    engine: &FakeEngine,
    want: usize,
    limit: Duration,
    first_seq: u32,
) {
    let deadline = Instant::now() + limit;
    let mut buf = vec![0u8; 2048];
    let mut seq = first_seq;
    while phone.packets.len() < want {
        assert!(Instant::now() < deadline, "only {} packets in {:?}", phone.packets.len(), limit);
        if phone.next <= Instant::now() {
            phone.rtc.handle_input(Input::Timeout(Instant::now())).expect("the phone's timeout");
            phone.step().await;
        }
        let left = phone.next.saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
        if let Ok(Ok((n, source))) = timeout(left.min(Duration::from_millis(20)), phone.udp.recv_from(&mut buf)).await {
            let Ok(contents) = (&buf[..n]).try_into() else { continue };
            let destination = phone.addr;
            let input = Input::Receive(Instant::now(), Receive { proto: Protocol::Udp, source, destination, contents });
            if phone.rtc.accepts(&input) {
                phone.rtc.handle_input(input).expect("the phone's datagram");
                phone.step().await;
            }
        }
        if phone.open {
            // The engine's packets for this musician, as the server's driver receives them.
            for _ in 0..4 {
                engine.push_packet("ana", mix_packet(seq));
                seq += 1;
            }
        }
        if ws.last_ping.elapsed() >= PING_EVERY {
            ws.ping().await;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_phone_gets_its_mix_over_a_webrtc_audio_channel() {
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path()).await;
    let mut ws = joined(&server).await;

    let mut phone = PhoneRtc::new().await;
    let (offer, pending) = phone.offer();
    let reply = ws.call(json!({"type": "rtc.offer", "sdp": offer.to_sdp_string()})).await;
    assert_eq!(reply["type"], "ok", "{reply}");
    let answer = SdpAnswer::from_sdp_string(reply["sdp"].as_str().expect("an answer SDP")).expect("a readable answer");
    phone.rtc.sdp_api().accept_answer(pending, answer).expect("the answer applies");

    receive_packets(&mut ws, &mut phone, &server.engine, 50, Duration::from_secs(5), 0).await;

    let audio: Vec<&Vec<u8>> = phone.packets.iter().filter(|p| p.first() == Some(&packet::VERSION)).collect();
    assert!(audio.len() >= 50, "{} audio packets, not 50: {} in all", audio.len(), phone.packets.len());
    assert_eq!(audio[0].len(), 528, "one full packet per message");
    // The same bytes `/audio` sends: sequence numbers rise, none invented.
    let first = u32::from_le_bytes(audio[0][4..8].try_into().unwrap());
    assert!(audio.iter().all(|p| u32::from_le_bytes(p[4..8].try_into().unwrap()) >= first));
    // The channel opening is the start of the path, as `/audio` opening a socket is (CORE-API 11, 2026-11-30).
    assert_eq!(phone_commands(&server.engine, "ana"), vec!["joined"]);
}

/// The offer and its answer, applied to the phone.
async fn offer_answer(ws: &mut Client, phone: &mut PhoneRtc) {
    let (offer, pending) = phone.offer();
    let reply = ws.call(json!({"type": "rtc.offer", "sdp": offer.to_sdp_string()})).await;
    assert_eq!(reply["type"], "ok", "{reply}");
    let answer = SdpAnswer::from_sdp_string(reply["sdp"].as_str().expect("an answer SDP")).expect("a readable answer");
    phone.rtc.sdp_api().accept_answer(pending, answer).expect("the answer applies");
}

/// Drives the phone's peer connection for `span`, pushing mix packets from `first_seq`: whatever it receives is kept.
async fn drive_phone(ws: &mut Client, phone: &mut PhoneRtc, engine: &FakeEngine, span: Duration, first_seq: u32) {
    let deadline = Instant::now() + span;
    let mut buf = vec![0u8; 2048];
    let mut seq = first_seq;
    while Instant::now() < deadline {
        if phone.next <= Instant::now() {
            let _ = phone.rtc.handle_input(Input::Timeout(Instant::now()));
            phone.step().await;
        }
        let left = phone.next.saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
        if let Ok(Ok((n, source))) = timeout(left.min(Duration::from_millis(20)), phone.udp.recv_from(&mut buf)).await {
            let Ok(contents) = (&buf[..n]).try_into() else { continue };
            let destination = phone.addr;
            let input = Input::Receive(Instant::now(), Receive { proto: Protocol::Udp, source, destination, contents });
            if phone.rtc.accepts(&input) {
                let _ = phone.rtc.handle_input(input);
                phone.step().await;
            }
        }
        engine.push_packet("ana", mix_packet(seq));
        seq += 1;
        if ws.last_ping.elapsed() >= PING_EVERY {
            ws.ping().await;
        }
    }
}

/// CORE-API 11 (2026-11-30), safe start: a phone that was never joined before gets its mix only from the moment its
/// channel opens. Nothing is subscribed before, so nothing waits in it, and at the open the engine starts the stream
/// from the safe level (`PhoneJoined`: -20 dB, rising, section 8).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_webrtc_phone_is_joined_at_its_channel_open_and_nothing_before() {
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path()).await;
    let mut ws = joined(&server).await;
    let mut phone = PhoneRtc::new().await;
    offer_answer(&mut ws, &mut phone).await;

    // The peer is accepted; the channel is not open. These packets are dropped by the engine, not held for later.
    for seq in 0..8 {
        server.engine.push_packet("ana", mix_packet(seq));
    }
    assert!(phone_commands(&server.engine, "ana").is_empty(), "the phone joins at its channel open, not at its offer");

    receive_packets(&mut ws, &mut phone, &server.engine, 10, Duration::from_secs(5), 1000).await;

    assert_eq!(phone_commands(&server.engine, "ana"), vec!["joined"], "one safe start, at the open");
    let audio: Vec<&Vec<u8>> = phone.packets.iter().filter(|p| p.first() == Some(&packet::VERSION)).collect();
    let first = u32::from_le_bytes(audio[0][4..8].try_into().unwrap());
    assert!(first >= 1000, "nothing from before the channel opened was waiting in it: seq {first}");
}

/// CORE-API 11 (2026-11-30), one path at a time: `/audio` at full level, then WebRTC, starts from the safe level again
/// (a second `PhoneJoined`) and closes the `/audio` socket, which stays quiet (no `PhoneLeft` for the new path).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_phone_moving_from_slash_audio_to_webrtc_gets_a_second_safe_start() {
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path()).await;
    let mut ws = joined(&server).await;
    let first_ticket = ticket(&mut ws).await;
    let mut audio = audio(&server, &first_ticket).await.expect("a valid ticket opens /audio");
    server.engine.push_packet("ana", mix_packet(0));
    let frame = timeout(WAIT, audio.next()).await.unwrap().unwrap().unwrap();
    assert!(matches!(frame, Message::Binary(_)), "{frame:?}");
    assert_eq!(phone_commands(&server.engine, "ana"), vec!["joined"]);

    let mut phone = PhoneRtc::new().await;
    offer_answer(&mut ws, &mut phone).await;
    receive_packets(&mut ws, &mut phone, &server.engine, 10, Duration::from_secs(5), 0).await;

    assert_eq!(phone_commands(&server.engine, "ana"), vec!["joined", "joined"], "the new path starts from the safe level again");
    let closed = timeout(WAIT, audio.next()).await.expect("the /audio socket closes");
    assert!(closed.is_none() || matches!(closed, Some(Ok(Message::Close(_))) | Some(Err(_))), "{closed:?}");
}

/// CORE-API 11 (2026-11-30), the other way: a new `/audio` socket ends the peer, and every push goes to the socket.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opening_slash_audio_closes_the_webrtc_peer() {
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path()).await;
    let mut ws = joined(&server).await;
    let mut phone = PhoneRtc::new().await;
    offer_answer(&mut ws, &mut phone).await;
    receive_packets(&mut ws, &mut phone, &server.engine, 5, Duration::from_secs(5), 0).await;

    let second_ticket = ticket(&mut ws).await;
    let mut audio = audio(&server, &second_ticket).await.expect("a valid ticket opens /audio");
    server.engine.push_packet("ana", mix_packet(5000));
    let frame = timeout(WAIT, audio.next()).await.unwrap().unwrap().unwrap();
    assert!(matches!(frame, Message::Binary(_)), "{frame:?}");

    // The peer is closed: once the packets already in flight are through, pushed packets reach the socket only.
    drive_phone(&mut ws, &mut phone, &server.engine, Duration::from_millis(400), 6000).await;
    let before = phone.packets.len();
    drive_phone(&mut ws, &mut phone, &server.engine, Duration::from_secs(1), 7000).await;
    assert_eq!(phone.packets.len(), before, "an opened /audio socket ends the peer");
}

/// CORE-API 11 (2026-11-30), the offer bound to the seat: a phone whose seat was taken over gets no stream, and the new
/// holder's `/audio` keeps running. (The seat is read once when the driver accepts and again when the channel opens,
/// so either order of the takeover and the accept ends here.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_phone_that_lost_its_seat_gets_no_stream_and_the_new_holder_keeps_its_audio() {
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path()).await;
    let (mut first, token) = joined_with_token(&server).await;
    let mut phone = PhoneRtc::new().await;
    offer_answer(&mut first, &mut phone).await;
    receive_packets(&mut first, &mut phone, &server.engine, 5, Duration::from_secs(5), 0).await;

    // The seat taken over with its token: the old socket closes and its peer with it.
    let mut second = Client::connect(server.plain).await;
    second.hello().await;
    let reply = second.call(json!({"type": "join", "musician_id": "ana", "token": token})).await;
    assert_eq!(reply["type"], "ok", "{reply}");
    second.wait_for(|v| v["type"] == "state").await;

    let new_ticket = ticket(&mut second).await;
    let mut audio = audio(&server, &new_ticket).await.expect("the new holder's ticket opens /audio");
    server.engine.push_packet("ana", mix_packet(7000));
    let frame = timeout(WAIT, audio.next()).await.unwrap().unwrap().unwrap();
    assert!(matches!(frame, Message::Binary(_)), "{frame:?}");

    let before = {
        // The packets already in flight go through; after that the closed peer is silent.
        drive_phone(&mut second, &mut phone, &server.engine, Duration::from_millis(400), 8000).await;
        phone.packets.len()
    };
    drive_phone(&mut second, &mut phone, &server.engine, Duration::from_secs(1), 9000).await;
    assert_eq!(phone.packets.len(), before, "a phone that lost its seat gets no stream");
}

/// CORE-API 11 (2026-11-30): more than 3 offers in 10 s from one socket is `busy`; a bad SDP counts, and one over
/// 16 KB is refused unread.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn more_than_three_offers_in_ten_seconds_is_busy() {
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path()).await;
    let mut ws = joined(&server).await;
    for _ in 0..2 {
        let reply = ws.call(json!({"type": "rtc.offer", "sdp": "this is not an SDP"})).await;
        assert_eq!(code(&reply), "bad_message", "{reply}");
    }
    let over_long = format!("v=0\r\n{}", "a".repeat(16 * 1024));
    let reply = ws.call(json!({"type": "rtc.offer", "sdp": over_long})).await;
    assert_eq!(code(&reply), "bad_message", "{reply}");
    assert!(reply["message"].as_str().unwrap_or_default().contains("16384"), "{reply}");
    // Both bad offers and the over-long one counted: the fourth in 10 s is `busy`.
    let reply = ws.call(json!({"type": "rtc.offer", "sdp": "this is not an SDP"})).await;
    assert_eq!(code(&reply), "busy", "{reply}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_rtc_offer_from_a_socket_that_never_joined_is_not_allowed() {
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path()).await;
    let mut ws = Client::connect(server.plain).await;
    ws.hello().await;
    let reply = ws.call(json!({"type": "rtc.offer", "sdp": "v=0\r\n"})).await;
    assert_eq!(code(&reply), "not_allowed", "{reply}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_garbage_sdp_is_bad_message() {
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path()).await;
    let mut ws = joined(&server).await;
    let reply = ws.call(json!({"type": "rtc.offer", "sdp": "this is not an SDP"})).await;
    assert_eq!(code(&reply), "bad_message", "{reply}");
}
