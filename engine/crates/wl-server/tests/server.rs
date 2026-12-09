//! Behaviour of the `wedgeless` server over real WebSockets on ephemeral ports (the TLS door and the plain HTTP door),
//! with a FakeEngine and a temp data folder (CORE-API sections 2, 3, 5, 11; ROUTING 2; fixtures from
//! docs/contracts/fixtures).

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::WebSocketStream;
use wl_audio::{DeviceFault, EngineCommand, EngineEvent, Meters, Reply, ReplyRx};
use wl_core::midi::MidiIn;
use wl_core::types::{
    Arrangement, ArrangementBlock, BlockInfo, Device, DeviceErrorReason, DeviceListing, DeviceStatus, Driver,
    ErrorCode, MidiAction, MidiBinding, MidiMatch, MidiMsgType, PadLive, PadSet, RepeatMode, Rejection, SavedState,
    Section, SectionKind, Song, Source, StopWhen, TransportCancel, TransportClick, TransportCmd, TransportInfo,
    TransportRepeat, TransportStop,
};
use wl_server::app::{self, AppState};
use wl_server::engine::{EngineControl, FakeEngine};
use wl_server::library::LibraryStore;
use wl_server::{persist, tls};

const WAIT: Duration = Duration::from_secs(5);
/// The longest `read` waits for one frame: a debug build on a busy machine can take far longer than `WAIT` to render.
const READ_WAIT: Duration = Duration::from_secs(30);

/// How often the test client pings while it waits, as a real client does: the server drops a socket with no ping for
/// 6 s, so a slow run must not lose its own.
const PING_EVERY: Duration = Duration::from_secs(2);

/// A client byte stream: TLS (the HTTPS door) or a bare TCP stream (the plain door).
trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

type Ws = WebSocketStream<Box<dyn Io>>;

struct Server {
    /// The HTTPS door.
    port: u16,
    /// The plain HTTP door.
    plain: u16,
    app: Arc<AppState>,
    engine: Arc<FakeEngine>,
    ca: Vec<u8>,
}

/// A server on 127.0.0.1:<ephemeral> (both doors) over the data folder `dir` (state.json and tls/ there, library in
/// dir/library).
async fn start(dir: &Path) -> Server {
    start_with(dir, FakeEngine::new(), None).await
}

/// `start` with this fake engine and web app folder.
async fn start_with(dir: &Path, engine: FakeEngine, web_dist: Option<PathBuf>) -> Server {
    let fake = Arc::new(engine);
    start_engine(dir, fake.clone(), fake, web_dist, None).await
}

/// `start_with`, with FlexASIO's settings file at `flexasio`: a temp path, so the real file is never touched.
async fn start_with_flexasio(dir: &Path, engine: FakeEngine, flexasio: PathBuf) -> Server {
    let fake = Arc::new(engine);
    start_engine(dir, fake.clone(), fake, None, Some(flexasio)).await
}

/// `start_with` over any engine: `engine` answers the app, `fake` is the fake it wraps (what the tests ask it).
async fn start_engine(
    dir: &Path,
    engine: Arc<dyn EngineControl>,
    fake: Arc<FakeEngine>,
    web_dist: Option<PathBuf>,
    flexasio: Option<PathBuf>,
) -> Server {
    let saved = persist::load(dir).unwrap().unwrap_or_else(SavedState::fresh);
    let library = LibraryStore::open(dir.join("library")).unwrap();
    let material = tls::load_or_create(dir, &["localhost".to_string(), "127.0.0.1".to_string()]).unwrap();
    let ca = material.ca_der.clone();
    let config = tls::server_config(material).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let plain_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let plain = plain_listener.local_addr().unwrap().port();
    let origins = vec![
        format!("https://localhost:{port}"),
        format!("https://127.0.0.1:{port}"),
        format!("http://localhost:{plain}"),
        format!("http://127.0.0.1:{plain}"),
    ];
    let state = AppState::new(dir.to_path_buf(), saved, library, engine, origins);
    let app = Arc::new(match flexasio {
        Some(path) => state.with_flexasio_path(path),
        None => state,
    });
    let router = app::router(app.clone(), web_dist);
    tokio::spawn(app::serve_listener(router.clone(), listener, config));
    tokio::spawn(app::serve_plain_listener(router, plain_listener));
    Server { port, plain, app, engine: fake, ca }
}

/// A fake engine that holds back its answer to one musician's `SetMix` (or one stem's `SetStemLevel`) until the test
/// lets it go, as a slow engine would; every other command is answered at once. Lets a test change another musician's
/// mix, or the same stem again, while one change is still unanswered.
struct HeldEngine {
    fake: Arc<FakeEngine>,
    /// Whose `SetMix` is held (`None`: none is).
    musician: Mutex<Option<String>>,
    /// Whose `SetStemLevel` is held, as (song id, stem id) (`None`: none is).
    stem: Mutex<Option<(String, String)>>,
    /// The answers to the held commands, oldest first.
    answers: Mutex<Vec<oneshot::Sender<Reply>>>,
}

impl HeldEngine {
    fn new() -> Self {
        HeldEngine {
            fake: Arc::new(FakeEngine::new()),
            musician: Mutex::new(None),
            stem: Mutex::new(None),
            answers: Mutex::new(Vec::new()),
        }
    }

    /// Holds back the answers to this musician's mix changes from now on.
    fn hold(&self, musician_id: &str) {
        *self.musician.lock().unwrap() = Some(musician_id.to_string());
    }

    /// Holds back the answers to this stem's level changes from now on.
    fn hold_stem(&self, song_id: &str, stem_id: &str) {
        *self.stem.lock().unwrap() = Some((song_id.to_string(), stem_id.to_string()));
    }

    /// Waits (up to 5 s) until a held command is waiting for its answer.
    async fn wait_held(&self) {
        let t0 = Instant::now();
        while self.answers.lock().unwrap().is_empty() {
            assert!(t0.elapsed() < WAIT, "the engine was never sent the held command");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Stops holding: the commands after this one are answered at once.
    fn release(&self) {
        *self.musician.lock().unwrap() = None;
        *self.stem.lock().unwrap() = None;
    }

    /// Answers every held command: accepted.
    fn accept(&self) {
        for tx in self.answers.lock().unwrap().drain(..) {
            let _ = tx.send(Ok(()));
        }
    }

    /// Answers every held command with this refusal.
    fn refuse(&self, rejection: Rejection) {
        for tx in self.answers.lock().unwrap().drain(..) {
            let _ = tx.send(Err(rejection.clone()));
        }
    }
}

impl EngineControl for HeldEngine {
    fn send(&self, cmd: EngineCommand) -> ReplyRx {
        let held = match &cmd {
            EngineCommand::SetMix { musician_id, .. } => {
                self.musician.lock().unwrap().as_deref() == Some(musician_id.as_str())
            }
            EngineCommand::SetStemLevel { song_id, stem_id, .. } => self
                .stem
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|(song, stem)| song == song_id && stem == stem_id),
            _ => false,
        };
        if held {
            let (tx, rx) = oneshot::channel();
            self.answers.lock().unwrap().push(tx);
            return rx;
        }
        self.fake.send(cmd)
    }
    fn events(&self) -> broadcast::Receiver<EngineEvent> {
        self.fake.events()
    }
    fn phone_audio(&self, musician_id: &str) -> mpsc::Receiver<Bytes> {
        self.fake.phone_audio(musician_id)
    }
    fn transport(&self) -> TransportInfo {
        self.fake.transport()
    }
    fn device(&self) -> DeviceStatus {
        self.fake.device()
    }
    fn devices(&self) -> Result<Vec<DeviceListing>, DeviceFault> {
        self.fake.devices()
    }
    fn selected_device(&self) -> Option<Device> {
        self.fake.selected_device()
    }
}

fn fixture(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../docs/contracts/fixtures").join(name);
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap()
}

fn fixture_lines(name: &str) -> Vec<Value> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../docs/contracts/fixtures").join(name);
    std::fs::read_to_string(&path).unwrap().lines().filter(|l| !l.trim().is_empty()).map(|l| serde_json::from_str(l).unwrap()).collect()
}

impl Server {
    fn origin(&self) -> String {
        format!("https://localhost:{}", self.port)
    }

    /// The desk's origin on the plain door.
    fn plain_origin(&self) -> String {
        format!("http://localhost:{}", self.plain)
    }

    /// The band password the server holds now.
    fn password(&self) -> String {
        self.app.snapshot().band_password.expect("the server always has a band password")
    }

    /// A TLS connection that trusts only this server's CA.
    async fn tls(&self) -> TlsStream<TcpStream> {
        let mut roots = rustls::RootCertStore::empty();
        roots.add(rustls::pki_types::CertificateDer::from(self.ca.clone())).unwrap();
        let config = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let tcp = TcpStream::connect(("127.0.0.1", self.port)).await.unwrap();
        let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
        TlsConnector::from(Arc::new(config)).connect(name, tcp).await.unwrap()
    }

    /// A WebSocket on `path` through the plain door or the HTTPS door.
    async fn connect(&self, plain: bool, path: &str, origin: Option<&str>) -> Result<Ws, tungstenite::Error> {
        let url = if plain { format!("ws://localhost:{}{path}", self.plain) } else { format!("wss://localhost:{}{path}", self.port) };
        let mut req = url.into_client_request().unwrap();
        if let Some(origin) = origin {
            req.headers_mut().insert("origin", HeaderValue::from_str(origin).unwrap());
        }
        let stream: Box<dyn Io> = if plain {
            Box::new(TcpStream::connect(("127.0.0.1", self.plain)).await.unwrap())
        } else {
            Box::new(self.tls().await)
        };
        tokio_tungstenite::client_async(req, stream).await.map(|(ws, _)| ws)
    }

    async fn client(&self, origin: Option<&str>) -> Client {
        Client {
            ws: self.connect(false, "/ws", origin).await.unwrap(),
            next_id: 100,
            seen: VecDeque::new(),
            last_ping: Instant::now(),
            keepalives: 0,
        }
    }

    /// A `/ws` client on the plain HTTP door.
    async fn plain_client(&self, origin: Option<&str>) -> Client {
        Client {
            ws: self.connect(true, "/ws", origin).await.unwrap(),
            next_id: 100,
            seen: VecDeque::new(),
            last_ping: Instant::now(),
            keepalives: 0,
        }
    }

    /// A plain HTTP GET on the plain door: the status and the body.
    async fn plain_get(&self, path: &str) -> (u16, String) {
        let text = self.plain_raw(path).await;
        let status = text.split(' ').nth(1).and_then(|c| c.parse().ok()).unwrap_or_else(|| panic!("no status: {text}"));
        (status, text.split_once("\r\n\r\n").map(|(_, body)| body.to_string()).unwrap_or_default())
    }

    /// A plain HTTP GET on the plain door: the whole response, headers and body.
    async fn plain_raw(&self, path: &str) -> String {
        let (port, path) = (self.plain, path.to_string());
        tokio::task::spawn_blocking(move || {
            use std::io::{Read, Write};
            let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            s.set_read_timeout(Some(WAIT)).unwrap();
            write!(s, "GET {path} HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: close\r\n\r\n").unwrap();
            let mut text = String::new();
            s.read_to_string(&mut text).unwrap();
            text
        })
        .await
        .unwrap()
    }

    /// The desk on this PC: localhost with our own Origin.
    async fn engineer(&self) -> Client {
        let mut c = self.client(Some(&self.origin())).await;
        let welcome = c.hello(None).await;
        assert_eq!(welcome["role"], "engineer", "{welcome}");
        c.next_type("state").await;
        c
    }

    /// A phone joined to `musician_id` with the band password, and its token.
    async fn phone(&self, musician_id: &str) -> (Client, String) {
        let mut c = self.client(None).await;
        c.hello(None).await;
        let ok = c.call(json!({"type": "join", "musician_id": musician_id, "password": self.password()})).await;
        assert_eq!(ok["type"], "ok", "{ok}");
        let token = ok["token"].as_str().unwrap().to_string();
        c.next_type("state").await;
        (c, token)
    }

    /// `/audio?ticket=` on the HTTPS door: the socket, or the HTTP status that refused it.
    async fn audio(&self, ticket: &str) -> Result<Ws, u16> {
        self.audio_on(false, ticket).await
    }

    /// `/audio?ticket=` through the plain door or the HTTPS door.
    async fn audio_on(&self, plain: bool, ticket: &str) -> Result<Ws, u16> {
        match self.connect(plain, &format!("/audio?ticket={ticket}"), None).await {
            Ok(ws) => Ok(ws),
            Err(tungstenite::Error::Http(resp)) => Err(resp.status().as_u16()),
            Err(e) => panic!("/audio: {e}"),
        }
    }

    fn transports(&self) -> Vec<(TransportCmd, String)> {
        self.engine
            .sent()
            .into_iter()
            .filter_map(|c| match c {
                EngineCommand::Transport { cmd, by } => Some((cmd, by)),
                _ => None,
            })
            .collect()
    }

    /// Waits (up to 5 s) until the engine has been sent a command that `want` picks.
    async fn wait_sent(&self, want: impl Fn(&EngineCommand) -> bool) {
        let t0 = Instant::now();
        while !self.engine.sent().iter().any(&want) {
            assert!(t0.elapsed() < WAIT, "the engine never got the command");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

struct Client {
    ws: Ws,
    next_id: i64,
    seen: VecDeque<Value>,
    /// The last keepalive `ping` sent; `send` tops it up so a socket never idles past the server's 6 s timeout.
    last_ping: Instant,
    /// Keepalive pings whose `pong` is still to come; those `pong`s stay out of what the tests see.
    keepalives: usize,
}

impl Client {
    /// A keepalive `ping`, counted so its `pong` is swallowed in `read`.
    async fn ping(&mut self) {
        self.keepalives += 1;
        self.last_ping = Instant::now();
        self.ws.send(Message::Text(json!({"v": 1, "type": "ping", "t_client": 0}).to_string().into())).await.unwrap();
    }

    async fn send(&mut self, v: Value) {
        // A slow run must not lose the socket while it is not reading: a real client pings on its own timer.
        if self.last_ping.elapsed() >= PING_EVERY {
            self.ping().await;
        }
        self.ws.send(Message::Text(v.to_string().into())).await.unwrap();
    }

    /// The next text frame from the socket, or `None` when it closed. While it waits it pings every 2 s, as a real
    /// client does, so a slow run never loses the socket to the server's 6 s timeout; the `pong`s that answer those
    /// pings are kept out.
    async fn read(&mut self) -> Option<Value> {
        let deadline = Instant::now() + READ_WAIT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "no frame within 30 s");
            let frame = tokio::time::timeout(left.min(PING_EVERY), self.ws.next()).await;
            let v: Value = match frame {
                Ok(Some(Ok(Message::Text(t)))) => serde_json::from_str(t.as_str()).unwrap(),
                Ok(Some(Ok(Message::Close(_)))) | Ok(Some(Err(_))) | Ok(None) => return None,
                Ok(Some(Ok(_))) => continue,
                Err(_) => {
                    self.ping().await;
                    continue;
                }
            };
            if v["type"] == "pong" && self.keepalives > 0 {
                self.keepalives -= 1;
                continue;
            }
            return Some(v);
        }
    }

    /// The first frame (already seen or new) that `want` picks; the others are kept for later.
    async fn wait_for(&mut self, want: impl Fn(&Value) -> bool) -> Value {
        if let Some(i) = self.seen.iter().position(&want) {
            return self.seen.remove(i).unwrap();
        }
        loop {
            let v = self.read().await.expect("the socket closed");
            if want(&v) {
                return v;
            }
            self.seen.push_back(v);
        }
    }

    async fn next_type(&mut self, ty: &str) -> Value {
        self.wait_for(|v| v["type"] == ty).await
    }

    /// Sends a command with a fresh id and returns its reply (`ok` or `error`).
    async fn call(&mut self, mut v: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        v["v"] = json!(1);
        v["id"] = json!(id);
        self.send(v).await;
        self.wait_for(|m| m["re"] == json!(id) && (m["type"] == "ok" || m["type"] == "error")).await
    }

    async fn hello(&mut self, token: Option<&str>) -> Value {
        self.send(json!({"v": 1, "type": "hello", "client": {"app": "test", "version": "0", "ua": "test"}, "token": token}))
            .await;
        self.next_type("welcome").await
    }

    /// A `state` sent after now (hello again, as a client does after a seq gap).
    async fn fresh_state(&mut self) -> Value {
        self.send(json!({"v": 1, "type": "hello", "client": {"app": "test", "version": "0", "ua": "test"}})).await;
        loop {
            if self.read().await.expect("the socket closed")["type"] == "welcome" {
                break;
            }
        }
        self.seen.clear();
        self.next_type("state").await
    }

    /// True when the server closes this socket within 10 s.
    async fn closed(&mut self) -> bool {
        loop {
            match tokio::time::timeout(Duration::from_secs(10), self.ws.next()).await {
                Err(_) => return false,
                Ok(Some(Ok(Message::Close(_)))) | Ok(Some(Err(_))) | Ok(None) => return true,
                Ok(Some(Ok(_))) => {}
            }
        }
    }
}

fn code(v: &Value) -> &str {
    assert_eq!(v["type"], "error", "expected an error, got {v}");
    v["code"].as_str().unwrap()
}

fn assert_ok(v: &Value) {
    assert_eq!(v["type"], "ok", "expected ok, got {v}");
}

async fn add(eng: &mut Client, name: &str, role: &str) -> String {
    let r = eng.call(json!({"type": "musician.add", "name": name, "role": role})).await;
    assert_ok(&r);
    r["musician_id"].as_str().unwrap().to_string()
}

fn pedal() -> MidiIn {
    // Default map: channel 16, note 60 = play_or_stop.
    MidiIn::NoteOn { channel: 16, note: 60, velocity: 100 }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_musician_changes_only_its_own_mix() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let ana = add(&mut eng, "Ana", "musician").await;
    let bob = add(&mut eng, "Bob", "musician").await;
    let (mut phone, _) = s.phone(&ana).await;

    let r = phone.call(json!({"type": "set_send", "source": "grp:drums", "db": -3.0})).await;
    assert_ok(&r);
    assert_eq!(r["applied_db"], json!(-3.0));
    let r = phone.call(json!({"type": "set_pan", "source": "grp:drums", "pos": 0.5})).await;
    assert_eq!(r["applied_pos"], json!(0.5));
    let r = phone.call(json!({"type": "mix.set_send", "musician_id": bob, "source": "grp:drums", "db": 5.0})).await;
    assert_eq!(code(&r), "not_allowed");

    let mut stranger = s.client(None).await;
    stranger.hello(None).await;
    let r = stranger.call(json!({"type": "set_send", "source": "grp:drums", "db": 0.0})).await;
    assert_eq!(code(&r), "not_allowed");

    let state = eng.fresh_state().await;
    assert_eq!(state["mixes"][&ana]["sends"]["grp:drums"]["db"], json!(-3.0));
    assert_eq!(state["mixes"][&bob]["sends"]["grp:drums"]["db"], json!(-6.0));
    let drums: Source = "grp:drums".parse().unwrap();
    let sent = s.engine.sent();
    assert!(sent.iter().any(|c| matches!(c, EngineCommand::SetMix { musician_id, mix }
        if *musician_id == ana && mix.sends[&drums].db == Some(-3.0))));
    assert!(!sent.iter().any(|c| matches!(c, EngineCommand::SetMix { musician_id, .. } if *musician_id == bob)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mix_the_engine_refuses_is_not_saved_and_the_client_gets_its_error() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let ana = add(&mut eng, "Ana", "musician").await;

    // The engine refuses the next command (the SetMix): the desk hears why, and the mix keeps the level it played.
    s.engine.reply_next(Err(Rejection::new(ErrorCode::NotFound, "no musician Ana")));
    let r = eng.call(json!({"type": "mix.set_send", "musician_id": ana, "source": "grp:drums", "db": -3.0})).await;
    assert_eq!(code(&r), "not_found");
    let state = eng.fresh_state().await;
    assert_eq!(state["mixes"][&ana]["sends"]["grp:drums"]["db"], json!(-6.0), "the level the engine plays");

    // With the engine answering ok, the same message changes the level.
    let r = eng.call(json!({"type": "mix.set_send", "musician_id": ana, "source": "grp:drums", "db": -3.0})).await;
    assert_ok(&r);
    assert_eq!(r["applied_db"], json!(-3.0));
    let state = eng.fresh_state().await;
    assert_eq!(state["mixes"][&ana]["sends"]["grp:drums"]["db"], json!(-3.0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_mix_leaves_another_musicians_change_alone() {
    let dir = tempfile::tempdir().unwrap();
    let engine = Arc::new(HeldEngine::new());
    let s = start_engine(dir.path(), engine.clone(), engine.fake.clone(), None, None).await;
    let mut eng = s.engineer().await;
    let ana = add(&mut eng, "Ana", "musician").await;
    let bob = add(&mut eng, "Bob", "musician").await;
    let (mut ana_phone, _) = s.phone(&ana).await;
    let (mut bob_phone, _) = s.phone(&bob).await;

    // Ana's change sits in the engine unanswered: the server holds her new level while it waits.
    engine.hold(&ana);
    ana_phone.send(json!({"v": 1, "id": 900, "type": "set_send", "source": "grp:drums", "db": -3.0})).await;
    engine.wait_held().await;

    // While Ana's change is unanswered, Bob changes his own mix, and the engine answers his at once.
    assert_ok(&bob_phone.call(json!({"type": "set_send", "source": "grp:drums", "db": 4.0})).await);

    // The engine refuses Ana's change: her level goes back, Bob's change stays as it is.
    engine.refuse(Rejection::new(ErrorCode::NotFound, "no musician Ana"));
    let r = ana_phone.wait_for(|m| m["re"] == json!(900)).await;
    assert_eq!(code(&r), "not_found");
    let state = eng.fresh_state().await;
    assert_eq!(state["mixes"][&ana]["sends"]["grp:drums"]["db"], json!(-6.0), "Ana's level is back to the one the engine plays");
    assert_eq!(state["mixes"][&bob]["sends"]["grp:drums"]["db"], json!(4.0), "Bob's change survived Ana's refusal");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn leader_commands_need_the_leader_token() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "pins.set", "leader_pin": "482913"})).await);
    let ana = add(&mut eng, "Ana", "leader").await;
    let bob = add(&mut eng, "Bob", "musician").await;

    let (mut leader, _) = s.phone(&ana).await;
    let r = leader.call(json!({"type": "transport.play"})).await;
    assert_eq!(code(&r), "not_allowed");
    let r = leader.call(json!({"type": "pin", "role": "leader", "pin": "000000"})).await;
    assert_eq!(code(&r), "pin_wrong");
    let r = leader.call(json!({"type": "pin", "role": "leader", "pin": "482913"})).await;
    assert_ok(&r);
    let token = r["token"].as_str().unwrap().to_string();
    assert_ok(&leader.call(json!({"type": "transport.play"})).await);
    assert!(s.transports().iter().any(|(cmd, by)| matches!(cmd, TransportCmd::Play(_)) && by == "Ana (leader)"));

    // A musician not marked leader cannot become one with the PIN.
    let (mut musician, _) = s.phone(&bob).await;
    let r = musician.call(json!({"type": "pin", "role": "leader", "pin": "482913"})).await;
    assert_eq!(code(&r), "not_allowed");
    let r = musician.call(json!({"type": "transport.stop", "when": "now"})).await;
    assert_eq!(code(&r), "not_allowed");

    // After a reconnect the leader token restores the leader (and takes the seat over).
    let mut again = s.client(None).await;
    let welcome = again.hello(Some(&token)).await;
    assert_eq!(welcome["role"], "leader");
    assert_eq!(welcome["musician_id"], json!(ana));
    assert_ok(&again.call(json!({"type": "transport.stop", "when": "now"})).await);
    assert!(leader.closed().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pin_for_a_role_with_no_pin_set_answers_pin_not_set() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let ana = add(&mut eng, "Ana", "leader").await;
    let bob = add(&mut eng, "Bob", "musician").await;

    // No PIN set yet: the engineer PIN and the leader PIN are refused with a code that says so.
    let mut remote = s.client(None).await;
    remote.hello(None).await;
    let r = remote.call(json!({"type": "pin", "role": "engineer", "pin": "123456"})).await;
    assert_eq!(code(&r), "pin_not_set", "{r}");
    let (mut leader, _) = s.phone(&ana).await;
    let r = leader.call(json!({"type": "pin", "role": "leader", "pin": "482913"})).await;
    assert_eq!(code(&r), "pin_not_set", "{r}");

    // With a leader PIN set, a musician not marked leader is still not allowed; the leader gets in.
    assert_ok(&eng.call(json!({"type": "pins.set", "leader_pin": "482913"})).await);
    let (mut musician, _) = s.phone(&bob).await;
    let r = musician.call(json!({"type": "pin", "role": "leader", "pin": "482913"})).await;
    assert_eq!(code(&r), "not_allowed", "{r}");
    assert_ok(&leader.call(json!({"type": "pin", "role": "leader", "pin": "482913"})).await);
    // Still no engineer PIN.
    let r = remote.call(json!({"type": "pin", "role": "engineer", "pin": "123456"})).await;
    assert_eq!(code(&r), "pin_not_set", "{r}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stage_lock_blocks_leader_and_midi_but_not_the_engineer() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "pins.set", "leader_pin": "482913"})).await);
    let ana = add(&mut eng, "Ana", "leader").await;
    let (mut leader, _) = s.phone(&ana).await;
    assert_ok(&leader.call(json!({"type": "pin", "role": "leader", "pin": "482913"})).await);

    assert_ok(&eng.call(json!({"type": "stage.lock", "on": true})).await);
    let r = leader.call(json!({"type": "transport.play"})).await;
    assert_eq!(code(&r), "stage_locked");
    let r = leader.call(json!({"type": "tracks.set_group_level", "group": "drums", "db": -3.0})).await;
    assert_eq!(code(&r), "stage_locked");
    // The house mute is stage control too (CORE-API 11, 2026-11-30).
    let r = leader.call(json!({"type": "tracks.set_group_mute", "group": "drums", "on": true})).await;
    assert_eq!(code(&r), "stage_locked", "{r}");
    assert!(
        !s.engine.sent().iter().any(|c| matches!(c, EngineCommand::SetGroupMute(_))),
        "a locked mute reaches no engine"
    );
    // The queue's own commands are stage control too (CORE-API 11, 2026-11-30).
    let r = leader.call(json!({"type": "transport.cancel", "queue_id": 1})).await;
    assert_eq!(code(&r), "stage_locked");
    let r = leader.call(json!({"type": "transport.repeat", "mode": "keep"})).await;
    assert_eq!(code(&r), "stage_locked");
    let r = leader.call(json!({"type": "transport.jump", "section_id": "verse-1", "at": "section_end"})).await;
    assert_eq!(code(&r), "stage_locked");
    // The fade's own commands are stage control too (CORE-API 11, 2026-11-30).
    let r = leader.call(json!({"type": "transport.stop", "when": "fade", "fade_ms": 4500})).await;
    assert_eq!(code(&r), "stage_locked", "a fade length is stage control");
    let r = leader.call(json!({"type": "transport.unfade"})).await;
    assert_eq!(code(&r), "stage_locked", "unfade is stage control");
    // The pad is stage control too (CORE-API 11, 2026-11-30).
    let r = leader.call(json!({"type": "pad.set", "on": true})).await;
    assert_eq!(code(&r), "stage_locked", "{r}");
    assert!(!s.engine.sent().iter().any(|c| matches!(c, EngineCommand::SetPad { .. })), "a locked pad.set reaches no engine");
    // Own-mix messages still work.
    assert_ok(&leader.call(json!({"type": "set_send", "source": "grp:drums", "db": -3.0})).await);
    // The engineer is never locked out.
    assert_ok(&eng.call(json!({"type": "transport.play"})).await);
    assert_eq!(s.transports().len(), 1);

    // MIDI obeys the lock: nothing reaches the engine and the desk gets an alert.
    s.app.midi_input(pedal()).await;
    assert_eq!(s.transports().len(), 1);
    let alert = eng.next_type("alert").await;
    assert!(alert["text"].as_str().unwrap().contains("locked"), "{alert}");

    assert_ok(&eng.call(json!({"type": "stage.lock", "on": false})).await);
    s.app.midi_input(pedal()).await;
    let transports = s.transports();
    assert_eq!(transports.len(), 2);
    assert_eq!(transports[1].1, "MIDI");
    assert_ok(&leader.call(json!({"type": "transport.stop", "when": "now"})).await);
    // And the engineer's repeat and cancel reach the engine as every other transport command does.
    assert_ok(&eng.call(json!({"type": "transport.repeat", "mode": "once", "section_id": "verse-1"})).await);
    assert_ok(&eng.call(json!({"type": "transport.cancel", "queue_id": 4})).await);
    let sent = s.transports();
    let (repeat, cancel) = (&sent[sent.len() - 2].0, &sent[sent.len() - 1].0);
    assert_eq!(
        repeat,
        &TransportCmd::Repeat(TransportRepeat { mode: RepeatMode::Once, section_id: Some("verse-1".into()) })
    );
    assert_eq!(cancel, &TransportCmd::Cancel(TransportCancel { queue_id: 4 }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transport_click_is_stage_control_and_reaches_the_engine_with_its_tempo_and_beats() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "pins.set", "leader_pin": "482913"})).await);
    let ana = add(&mut eng, "Ana", "leader").await;
    let bob = add(&mut eng, "Bob", "musician").await;
    let (mut leader, _) = s.phone(&ana).await;
    assert_ok(&leader.call(json!({"type": "pin", "role": "leader", "pin": "482913"})).await);
    let (mut musician, _) = s.phone(&bob).await;

    // Only the leader and the engineer run the click (CORE-API 11, 2026-11-30 player phase 3).
    let r = musician.call(json!({"type": "transport.click", "on": true})).await;
    assert_eq!(code(&r), "not_allowed", "{r}");
    assert_ok(&eng.call(json!({"type": "stage.lock", "on": true})).await);
    let r = leader.call(json!({"type": "transport.click", "on": true, "bpm": 90, "beats": 6})).await;
    assert_eq!(code(&r), "stage_locked", "{r}");
    assert!(s.transports().is_empty(), "a refused click reaches no engine");

    // The engineer is never locked out, and the engine takes the click as it was sent; stopping it needs nothing else.
    assert_ok(&eng.call(json!({"type": "transport.click", "on": true, "bpm": 90, "beats": 6})).await);
    assert_ok(&eng.call(json!({"type": "stage.lock", "on": false})).await);
    assert_ok(&leader.call(json!({"type": "transport.click", "on": false})).await);
    let sent = s.transports();
    assert_eq!(sent.len(), 2, "{sent:?}");
    let started = TransportClick { on: true, bpm: Some(90.0), beats: Some(6) };
    assert_eq!(sent[0], (TransportCmd::Click(started), "Engineer".to_string()));
    let stopped = TransportClick { on: false, bpm: None, beats: None };
    assert_eq!(sent[1], (TransportCmd::Click(stopped), "Ana (leader)".to_string()));
}

// ---- MIDI learn (CORE-API 11, 2026-11-30) ----

/// MIDI learn's duration for the tests; the 30 s of production would make the suite slow.
const LEARN_MS: u64 = 300;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn while_midi_learn_is_on_a_mapped_pedal_message_is_pushed_and_never_reaches_the_engine() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "midi.learn", "on": true})).await);

    s.app.midi_input(pedal()).await;
    assert_eq!(s.transports().len(), 0, "learning: the pedal runs no action");
    let input = eng.next_type("midi.input").await;
    let note = &input["input"];
    assert_eq!(
        (note["type"].clone(), note["channel"].clone(), note["number"].clone(), note["value"].clone()),
        (json!("note_on"), json!(16), json!(60), json!(100)),
        "{input}"
    );

    // A note with velocity 0 is a note off: never pushed, no action.
    s.app.midi_input(MidiIn::NoteOn { channel: 16, note: 60, velocity: 0 }).await;
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_millis(200) {
        if let Ok(Some(v)) = tokio::time::timeout(Duration::from_millis(50), eng.read()).await {
            assert!(v["type"] != "midi.input" || v["input"]["value"] != json!(0), "a note off was pushed: {v}");
        }
    }
    assert_eq!(s.transports().len(), 0, "the note off ran no action");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_midi_learn_off_the_pedal_acts_again() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "midi.learn", "on": true})).await);
    s.app.midi_input(pedal()).await;
    assert_eq!(s.transports().len(), 0, "learning: the pedal runs no action");

    assert_ok(&eng.call(json!({"type": "midi.learn", "on": false})).await);
    assert_eq!(eng.fresh_state().await["midi"]["learning"], json!(false));
    s.app.midi_input(pedal()).await;
    let transports = s.transports();
    assert_eq!(transports.len(), 1);
    assert_eq!(transports[0].1, "MIDI");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn midi_learn_ends_by_itself_after_its_30_s_and_a_new_on_restarts_the_time() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    s.app.set_midi_learn_ttl(LEARN_MS);
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "midi.learn", "on": true})).await);

    // The delta carries the learning going on.
    eng.wait_for(|v| {
        v["type"] == "delta"
            && v["changes"]
                .as_array()
                .is_some_and(|cs| cs.iter().any(|c| c["path"] == json!(["midi", "learning"]) && c["value"] == json!(true)))
    })
    .await;

    // The 30 s end it: the delta carries it going off, the state shows it.
    tokio::time::sleep(Duration::from_millis(LEARN_MS + 300)).await;
    eng.wait_for(|v| {
        v["type"] == "delta"
            && v["changes"]
                .as_array()
                .is_some_and(|cs| cs.iter().any(|c| c["path"] == json!(["midi", "learning"]) && c["value"] == json!(false)))
    })
    .await;
    assert_eq!(eng.fresh_state().await["midi"]["learning"], json!(false));

    // Switching on again restarts the time: still on past the first window's end, off after the new one.
    assert_ok(&eng.call(json!({"type": "midi.learn", "on": true})).await);
    tokio::time::sleep(Duration::from_millis(LEARN_MS - 100)).await;
    assert_eq!(eng.fresh_state().await["midi"]["learning"], json!(true), "the restart kept it on");
    tokio::time::sleep(Duration::from_millis(LEARN_MS + 400)).await;
    assert_eq!(eng.fresh_state().await["midi"]["learning"], json!(false));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn midi_learn_ends_when_its_socket_closes_and_not_on_another_engineer_socket() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    s.app.set_midi_learn_ttl(LEARN_MS * 100);
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "midi.learn", "on": true})).await);

    // A second engineer socket sees the learning; closing it does not end the learn.
    let mut eng2 = s.engineer().await;
    assert_eq!(eng2.fresh_state().await["midi"]["learning"], json!(true));
    drop(eng2);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(eng.fresh_state().await["midi"]["learning"], json!(true), "the second socket's close keeps it on");

    // Closing the socket that switched it on ends it.
    drop(eng);
    let mut eng3 = s.engineer().await;
    let t0 = Instant::now();
    loop {
        if eng3.fresh_state().await["midi"]["learning"] == json!(false) {
            break;
        }
        assert!(t0.elapsed() < WAIT, "closing the switching socket did not end the learn");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_stage_lock_ends_midi_learn() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "midi.learn", "on": true})).await);
    assert_ok(&eng.call(json!({"type": "stage.lock", "on": true})).await);

    eng.wait_for(|v| {
        v["type"] == "delta"
            && v["changes"].as_array().is_some_and(|cs| {
                cs.iter().any(|c| c["path"] == json!(["midi", "learning"]) && c["value"] == json!(false))
            })
    })
    .await;
    assert_eq!(eng.fresh_state().await["midi"]["learning"], json!(false));
    // MIDI input has leader rights: the pedal is blocked by the lock now, not by the learn.
    s.app.midi_input(pedal()).await;
    assert_eq!(s.transports().len(), 0);
    let alert = eng.next_type("alert").await;
    assert!(alert["text"].as_str().unwrap().contains("locked"), "{alert}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_leader_may_not_switch_midi_learn_on() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "pins.set", "leader_pin": "482913"})).await);
    let ana = add(&mut eng, "Ana", "leader").await;
    let (mut leader, _) = s.phone(&ana).await;
    assert_ok(&leader.call(json!({"type": "pin", "role": "leader", "pin": "482913"})).await);
    let r = leader.call(json!({"type": "midi.learn", "on": true})).await;
    assert_eq!(code(&r), "not_allowed", "{r}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_engineer_state_carries_midi_learning() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_eq!(eng.fresh_state().await["midi"]["learning"], json!(false));
    assert_ok(&eng.call(json!({"type": "midi.learn", "on": true})).await);
    assert_eq!(eng.fresh_state().await["midi"]["learning"], json!(true));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn while_midi_learn_is_on_a_midi_repeat_runs_no_action_and_after_it_the_note_repeats_the_section() {
    // The queue gave MIDI a `transport.repeat` binding (CORE-API 11, 2026-11-30); MIDI learn must push it as
    // `midi.input` and run no action, and after the learn ends the same note must repeat.
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let mut map = wl_core::midi::default_map();
    map.bindings.push(MidiBinding {
        matcher: MidiMatch { kind: MidiMsgType::NoteOn, channel: 16, number: Some(70), min_value: Some(1) },
        action: MidiAction::TransportRepeat(TransportRepeat { mode: RepeatMode::Once, section_id: None }),
    });
    assert_ok(&eng.call(json!({"type": "midi.set", "map": map})).await);

    assert_ok(&eng.call(json!({"type": "midi.learn", "on": true})).await);
    s.app.midi_input(MidiIn::NoteOn { channel: 16, note: 70, velocity: 100 }).await;
    assert_eq!(s.transports().len(), 0, "learning: the repeat runs no action");
    let input = eng.next_type("midi.input").await;
    assert_eq!(
        (input["input"]["type"].clone(), input["input"]["number"].clone(), input["input"]["value"].clone()),
        (json!("note_on"), json!(70), json!(100)),
        "{input}"
    );

    assert_ok(&eng.call(json!({"type": "midi.learn", "on": false})).await);
    s.app.midi_input(MidiIn::NoteOn { channel: 16, note: 70, velocity: 100 }).await;
    let transports = s.transports();
    assert_eq!(transports.len(), 1, "after the learn the note repeats again");
    assert_eq!(
        transports[0].0,
        TransportCmd::Repeat(TransportRepeat { mode: RepeatMode::Once, section_id: None })
    );
    assert_eq!(transports[0].1, "MIDI");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_seat_is_busy_taken_over_with_its_token_and_freed_without_ping() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let ana = add(&mut eng, "Ana", "musician").await;
    let (mut first, token) = s.phone(&ana).await;

    let mut second = s.client(None).await;
    second.hello(None).await;
    let r = second.call(json!({"type": "join", "musician_id": ana, "password": s.password()})).await;
    assert_eq!(code(&r), "busy");

    let mut third = s.client(None).await;
    let connected = Instant::now();
    third.hello(None).await;
    assert_ok(&third.call(json!({"type": "join", "musician_id": ana, "token": token})).await);
    assert!(first.closed().await, "the old socket is closed on takeover");

    // `third` never pings: after 6 s the server drops it and frees the seat.
    assert!(third.closed().await, "a socket without ping is dropped");
    let waited = connected.elapsed();
    assert!(waited >= Duration::from_millis(5900) && waited < Duration::from_secs(9), "dropped after {waited:?}");
    let mut fourth = s.client(None).await;
    fourth.hello(None).await;
    assert_ok(&fourth.call(json!({"type": "join", "musician_id": ana, "password": s.password()})).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn five_wrong_pins_lock_the_address_out() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "pins.set", "engineer_pin": "123456"})).await);

    // A remote engineer with the right PIN gets the desk.
    let mut remote = s.client(None).await;
    assert_eq!(remote.hello(None).await["role"], Value::Null);
    let r = remote.call(json!({"type": "pin", "role": "engineer", "pin": "123456"})).await;
    assert_ok(&r);
    assert!(r["token"].as_str().is_some());
    assert_ok(&remote.call(json!({"type": "musician.add", "name": "Ana"})).await);

    let mut guesser = s.client(None).await;
    guesser.hello(None).await;
    for _ in 0..5 {
        let r = guesser.call(json!({"type": "pin", "role": "engineer", "pin": "000000"})).await;
        assert_eq!(code(&r), "pin_wrong");
    }
    let r = guesser.call(json!({"type": "pin", "role": "engineer", "pin": "123456"})).await;
    assert_eq!(code(&r), "pin_locked", "the right PIN is refused while locked out");
    let r = guesser.call(json!({"type": "musician.add", "name": "Eve"})).await;
    assert_eq!(code(&r), "not_allowed");
    // The lockout is per address, not per socket.
    let mut other = s.client(None).await;
    other.hello(None).await;
    let r = other.call(json!({"type": "pin", "role": "engineer", "pin": "123456"})).await;
    assert_eq!(code(&r), "pin_locked");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_local_engineer_needs_our_own_origin() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;

    let mut no_origin = s.client(None).await;
    assert_eq!(no_origin.hello(None).await["role"], Value::Null);
    let r = no_origin.call(json!({"type": "musician.add", "name": "Ana"})).await;
    assert_eq!(code(&r), "not_allowed");

    let mut foreign = s.client(Some("https://evil.example")).await;
    assert_eq!(foreign.hello(None).await["role"], Value::Null);
    let r = foreign.call(json!({"type": "musician.add", "name": "Ana"})).await;
    assert_eq!(code(&r), "not_allowed");

    let mut desk = s.client(Some(&s.origin())).await;
    assert_eq!(desk.hello(None).await["role"], "engineer");
    let state = desk.next_type("state").await;
    assert!(state["catalog"].is_object() && state["library_groups"].is_array(), "{state}");
    assert_ok(&desk.call(json!({"type": "musician.add", "name": "Ana"})).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audio_needs_a_valid_single_use_ticket() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let ana = add(&mut eng, "Ana", "musician").await;
    let (mut phone, _) = s.phone(&ana).await;

    let mut stranger = s.client(None).await;
    stranger.hello(None).await;
    assert_eq!(code(&stranger.call(json!({"type": "audio.ticket"})).await), "not_allowed");

    let r = phone.call(json!({"type": "audio.ticket"})).await;
    assert_ok(&r);
    let ticket = r["ticket"].as_str().unwrap().to_string();
    assert_eq!(s.audio("t-made-up").await.err(), Some(403));

    let mut audio = s.audio(&ticket).await.expect("a valid ticket opens /audio");
    s.wait_sent(|c| matches!(c, EngineCommand::PhoneJoined { musician_id } if *musician_id == ana)).await;
    s.engine.push_packet(&ana, Bytes::from_static(&[1, 2, 3, 4]));
    let frame = tokio::time::timeout(WAIT, audio.next()).await.unwrap().unwrap().unwrap();
    assert_eq!(frame, Message::Binary(Bytes::from_static(&[1, 2, 3, 4])));

    assert_eq!(s.audio(&ticket).await.err(), Some(403), "a ticket works once");

    // A released seat's unused ticket goes with its tokens (review 13, finding 7).
    let r = phone.call(json!({"type": "audio.ticket"})).await;
    let unused = r["ticket"].as_str().unwrap().to_string();
    assert_ok(&eng.call(json!({"type": "musician.release", "musician_id": ana})).await);
    assert_eq!(s.audio(&unused).await.err(), Some(403), "a released musician's ticket");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn leave_drops_the_musicians_unused_audio_tickets() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let ana = add(&mut eng, "Ana", "musician").await;
    let (mut phone, token) = s.phone(&ana).await;

    let r = phone.call(json!({"type": "audio.ticket"})).await;
    assert_ok(&r);
    let unused = r["ticket"].as_str().unwrap().to_string();

    assert_ok(&phone.call(json!({"type": "leave"})).await);
    // CORE-API 11 (2026-11-30): `leave` drops the musician's unused audio tickets, as `musician.release` does...
    assert_eq!(s.audio(&unused).await.err(), Some(403), "a left musician's ticket");
    // ...and its token stays, so the phone takes its seat back.
    let ok = phone.call(json!({"type": "join", "musician_id": ana, "token": token})).await;
    assert_ok(&ok);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn moving_to_another_seat_ends_the_old_seats_audio_and_drops_its_tickets() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let ana = add(&mut eng, "Ana", "musician").await;
    let bob = add(&mut eng, "Bob", "musician").await;
    for by_hello in [false, true] {
        // Bob's seat is free and his token is good.
        let (mut other, bob_token) = s.phone(&bob).await;
        assert_ok(&other.call(json!({"type": "leave"})).await);
        let (mut phone, _) = s.phone(&ana).await;
        let ticket = |r: Value| r["ticket"].as_str().unwrap().to_string();
        let used = ticket(phone.call(json!({"type": "audio.ticket"})).await);
        let unused = ticket(phone.call(json!({"type": "audio.ticket"})).await);
        let mut audio = s.audio(&used).await.expect("a valid ticket opens /audio");

        if by_hello {
            assert_eq!(phone.hello(Some(&bob_token)).await["musician_id"], json!(bob));
        } else {
            assert_ok(&phone.call(json!({"type": "join", "musician_id": bob, "token": bob_token})).await);
        }
        let closed = tokio::time::timeout(WAIT, audio.next()).await.expect("Ana's stream ends with her seat");
        assert!(matches!(closed, None | Some(Ok(Message::Close(_))) | Some(Err(_))), "by hello {by_hello}: {closed:?}");
        assert_eq!(s.audio(&unused).await.err(), Some(403), "by hello {by_hello}: a ticket of the seat it left");
        assert_ok(&phone.call(json!({"type": "leave"})).await);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_takeover_drops_the_old_phones_unused_audio_ticket() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let ana = add(&mut eng, "Ana", "musician").await;
    for by_hello in [false, true] {
        let (mut old, token) = s.phone(&ana).await;
        let unused = old.call(json!({"type": "audio.ticket"})).await["ticket"].as_str().unwrap().to_string();
        let mut new = s.client(None).await;
        if by_hello {
            assert_eq!(new.hello(Some(&token)).await["musician_id"], json!(ana));
        } else {
            new.hello(None).await;
            assert_ok(&new.call(json!({"type": "join", "musician_id": ana, "token": token})).await);
        }
        assert!(old.closed().await, "by hello {by_hello}: the old phone lost its seat");
        // The new phone's own ticket opens its stream; the old phone's never does.
        let own = new.call(json!({"type": "audio.ticket"})).await["ticket"].as_str().unwrap().to_string();
        assert_eq!(s.audio(&unused).await.err(), Some(403), "by hello {by_hello}: the old phone's ticket");
        assert!(s.audio(&own).await.is_ok(), "by hello {by_hello}: the new phone's ticket");
        assert_ok(&new.call(json!({"type": "leave"})).await);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn click_on_a_house_output_needs_a_server_recorded_confirm() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;

    let r = eng.call(json!({"type": "routing.set", "patch": fixture("patch-needs-confirm.json")})).await;
    assert_eq!(code(&r), "needs_confirm");
    assert_eq!(r["outputs"], json!([9]));
    let token = r["token"].as_str().unwrap().to_string();
    assert!(!s.engine.sent().iter().any(|c| matches!(c, EngineCommand::SetPatch(_))), "nothing applied before the confirm");

    assert_eq!(code(&eng.call(json!({"type": "routing.confirm", "token": "c-wrong"})).await), "not_found");
    assert_ok(&eng.call(json!({"type": "routing.confirm", "token": token})).await);
    s.wait_sent(|c| match c {
        EngineCommand::SetPatch(vp) => vp
            .patch()
            .confirmed
            .as_ref()
            .is_some_and(|list| list.iter().any(|x| x.out == 9 && x.source == Source::Click)),
        _ => false,
    })
    .await;
    let alert = eng.next_type("alert").await;
    assert_eq!(alert["level"], "danger");
    assert!(alert["text"].as_str().unwrap().contains("out 9"), "{alert}");
    assert_eq!(code(&eng.call(json!({"type": "routing.confirm", "token": token})).await), "not_found", "single use");

    let state = eng.fresh_state().await;
    assert_eq!(state["patch"]["confirmed"][0]["out"], json!(9));
    assert_eq!(state["patch"]["confirmed"][0]["source"], "click");

    // A token kept from before another patch was applied is dead (review 13, finding 1): it carries the confirms
    // and the device of the patch in force when it was issued.
    let mut with_guide = fixture("patch-needs-confirm.json");
    with_guide["outputs"].as_array_mut().unwrap().push(json!({"out": 10, "stereo": false, "kind": "house", "source": "guide"}));
    let r = eng.call(json!({"type": "routing.set", "patch": with_guide})).await;
    assert_eq!(code(&r), "needs_confirm");
    assert_eq!(r["outputs"], json!([10]));
    let stale = r["token"].as_str().unwrap().to_string();
    assert_ok(&eng.call(json!({"type": "routing.set", "patch": fixture("patch-valid.json")})).await);
    assert_eq!(code(&eng.call(json!({"type": "routing.confirm", "token": stale})).await), "not_found");
    let last = s.engine.sent().into_iter().rev().find_map(|c| match c {
        EngineCommand::SetPatch(vp) => Some(vp),
        _ => None,
    });
    assert!(!last.unwrap().patch().outputs.iter().any(|o| o.source == Source::Click), "click is not back on the house");
    assert_eq!(eng.fresh_state().await["patch"]["confirmed"], Value::Null);

    let r = eng.call(json!({"type": "routing.set", "patch": fixture("patch-invalid-client-confirmed.json")})).await;
    assert_eq!(code(&r), "bad_message");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reset_mix_restores_the_default_mix() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let ana = add(&mut eng, "Ana", "musician").await;
    let (mut phone, _) = s.phone(&ana).await;

    assert_ok(&phone.call(json!({"type": "set_send", "source": "grp:drums", "db": -3.0})).await);
    assert_ok(&phone.call(json!({"type": "reset_mix"})).await);
    let state = phone.fresh_state().await;
    assert_eq!(state["mix"]["sends"]["grp:drums"]["db"], json!(-6.0), "back to the mix it was created with");
    assert!(state["sources"].as_array().unwrap().iter().any(|x| x["source"] == "grp:drums" && x["name"] == "Drums"));

    assert_ok(&eng.call(json!({"type": "mix.set_send", "musician_id": ana, "source": "grp:bass", "db": 2.0})).await);
    assert_ok(&eng.call(json!({"type": "mix.set_default", "musician_id": ana})).await);
    assert_ok(&phone.call(json!({"type": "set_send", "source": "grp:bass", "db": -30.0})).await);
    assert_ok(&phone.call(json!({"type": "reset_mix"})).await);
    let state = phone.fresh_state().await;
    assert_eq!(state["mix"]["sends"]["grp:bass"]["db"], json!(2.0), "the engineer's saved default");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_reaches_only_the_named_musicians_phone() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let ana = add(&mut eng, "Ana", "musician").await;
    let bob = add(&mut eng, "Bob", "musician").await;
    let (mut ana_phone, _) = s.phone(&ana).await;
    let (mut bob_phone, _) = s.phone(&bob).await;

    let r = eng.call(json!({"type": "message.send", "to": &ana, "text": "  Chorus again  "})).await;
    assert_ok(&r);
    let message_id = r["message_id"].as_str().unwrap().to_string();
    assert!(!message_id.is_empty(), "{r}");
    assert_eq!(r["to"], json!([&ana]), "only the named phone");

    let m = ana_phone.next_type("message").await;
    assert_eq!(m["message_id"], json!(message_id), "{m}");
    assert_eq!(m["from"], "Engineer");
    assert_eq!(m["text"], "Chorus again", "the text is trimmed");

    // Bob's phone was not a target: nothing came for it, though its socket answers commands as usual.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_ok(&bob_phone.call(json!({"type": "set_send", "source": "grp:drums", "db": -3.0})).await);
    assert!(!bob_phone.seen.iter().any(|v| v["type"] == "message"), "{:?}", bob_phone.seen);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_leader_messages_every_phone_but_its_own_even_when_the_stage_is_locked() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "pins.set", "leader_pin": "482913"})).await);
    let ana = add(&mut eng, "Ana", "leader").await;
    let bob = add(&mut eng, "Bob", "musician").await;
    let (mut leader, _) = s.phone(&ana).await;
    assert_ok(&leader.call(json!({"type": "pin", "role": "leader", "pin": "482913"})).await);
    let (mut bob_phone, _) = s.phone(&bob).await;

    // A message is not stage control: the lock does not stop it (CORE-API 11, 2026-11-27 wave 3).
    assert_ok(&eng.call(json!({"type": "stage.lock", "on": true})).await);
    let r = leader.call(json!({"type": "message.send", "to": null, "text": "Watch me"})).await;
    assert_ok(&r);
    assert_eq!(r["to"], json!([&bob]), "every joined phone except the leader's own");

    let m = bob_phone.next_type("message").await;
    assert_eq!(m["message_id"], r["message_id"], "{m}");
    assert_eq!(m["from"], "Ana (leader)");
    assert_eq!(m["text"], "Watch me");

    // The sender's own socket got no message, and neither did the engineer (not a joined phone).
    let r = leader.call(json!({"type": "transport.stop", "when": "now"})).await;
    assert_eq!(code(&r), "stage_locked", "the lock still stops stage control");
    assert!(!leader.seen.iter().any(|v| v["type"] == "message"), "{:?}", leader.seen);
    assert!(!eng.seen.iter().any(|v| v["type"] == "message"), "{:?}", eng.seen);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_leader_or_the_engineer_may_message_the_phones() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let ana = add(&mut eng, "Ana", "musician").await;
    let bob = add(&mut eng, "Bob", "musician").await;
    let (mut ana_phone, _) = s.phone(&ana).await;

    let r = ana_phone.call(json!({"type": "message.send", "to": &bob, "text": "Watch me"})).await;
    assert_eq!(code(&r), "not_allowed", "a musician may not message the phones");

    let mut stranger = s.client(None).await;
    stranger.hello(None).await;
    let r = stranger.call(json!({"type": "message.send", "to": null, "text": "Watch me"})).await;
    assert_eq!(code(&r), "not_allowed", "a socket that is not the engineer or the leader may not either");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_is_1_to_80_characters_and_a_known_musician() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    add(&mut eng, "Ana", "musician").await;

    let r = eng.call(json!({"type": "message.send", "to": null, "text": "   "})).await;
    assert_eq!(code(&r), "out_of_range", "a blank message says nothing");
    let r = eng.call(json!({"type": "message.send", "to": null, "text": "x".repeat(81)})).await;
    assert_eq!(code(&r), "out_of_range", "81 characters are too many");
    assert_ok(&eng.call(json!({"type": "message.send", "to": null, "text": "x".repeat(80)})).await);

    let r = eng.call(json!({"type": "message.send", "to": "nobody", "text": "Watch me"})).await;
    assert_eq!(code(&r), "not_found", "no such musician");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn message_seen_tells_the_socket_that_sent_the_message() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let ana = add(&mut eng, "Ana", "musician").await;
    let bob = add(&mut eng, "Bob", "musician").await;
    let (mut phone, _) = s.phone(&ana).await;
    let (mut other, _) = s.phone(&bob).await;

    let r = eng.call(json!({"type": "message.send", "to": &ana, "text": "Last time"})).await;
    assert_ok(&r);
    let message_id = r["message_id"].as_str().unwrap().to_string();
    assert_eq!(phone.next_type("message").await["message_id"], json!(message_id));

    assert_ok(&phone.call(json!({"type": "message.seen", "message_id": &message_id})).await);
    let seen = eng.next_type("message_seen").await;
    assert_eq!(seen["message_id"], json!(message_id), "{seen}");
    assert_eq!(seen["musician_id"], json!(ana));

    // An old or unknown id is ignored with ok; the sender hears nothing.
    assert_ok(&phone.call(json!({"type": "message.seen", "message_id": "m-old"})).await);
    // A phone that was not a target is ignored too, even with the right id.
    assert_ok(&other.call(json!({"type": "message.seen", "message_id": &message_id})).await);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!eng.seen.iter().any(|v| v["type"] == "message_seen"), "{:?}", eng.seen);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn state_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let ana;
    {
        let s = start(dir.path()).await;
        let mut eng = s.engineer().await;
        ana = add(&mut eng, "Ana", "musician").await;
        assert_ok(&eng.call(json!({"type": "mix.set_send", "musician_id": ana, "source": "grp:bass", "db": 2.0})).await);
        assert_ok(&eng.call(json!({"type": "mix.set_default", "musician_id": ana})).await);
        assert_ok(&eng.call(json!({"type": "mix.set_send", "musician_id": ana, "source": "grp:bass", "db": -12.0})).await);
        assert_ok(&eng.call(json!({"type": "fade_all_ears"})).await);
        assert_ok(&eng.call(json!({"type": "stage.lock", "on": true})).await);
        let r = eng.call(json!({"type": "strip.set_fx_send", "input": 1, "fx": "reverb", "db": -6.0})).await;
        assert_eq!(r["applied_db"], json!(-6.0), "{r}");
        assert_ok(&eng.call(json!({"type": "settings.set", "wifi_name": "Band WiFi"})).await);
        // state.json is written within the 200 ms debounce.
        let bass: Source = "grp:bass".parse().unwrap();
        let t0 = Instant::now();
        loop {
            let saved = persist::load(dir.path()).unwrap();
            let done = saved.is_some_and(|st| {
                st.ears_faded
                    && st.stage_locked
                    && st.mixes.get(&ana).is_some_and(|m| m.sends[&bass].db == Some(-12.0))
                    && st.default_mixes.get(&ana).is_some_and(|m| m.sends[&bass].db == Some(2.0))
                    && st.fx_sends.get(&1).is_some_and(|s| s.reverb == Some(-6.0) && s.delay.is_none())
                    && st.wifi_name.as_deref() == Some("Band WiFi")
            });
            if done {
                break;
            }
            assert!(t0.elapsed() < Duration::from_secs(3), "state.json was not written");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let state = eng.fresh_state().await;
    assert_eq!(state["ears_faded"], true);
    assert_eq!(state["stage_locked"], true);
    assert_eq!(state["musicians"][0]["id"], json!(ana));
    assert_eq!(state["mixes"][&ana]["sends"]["grp:bass"]["db"], json!(-12.0));
    assert_eq!(state["join"]["wifi_name"], "Band WiFi");
    assert_eq!(state["fx_sends"]["1"], json!({"reverb": -6.0, "delay": null}), "the desk shows the saved effect sends");

    let (mut phone, _) = s.phone(&ana).await;
    let state = phone.fresh_state().await;
    assert_eq!(state["ears_faded"], true, "a phone that joins while ears are faded is told so");
    assert_ok(&phone.call(json!({"type": "reset_mix"})).await);
    let state = phone.fresh_state().await;
    assert_eq!(state["mix"]["sends"]["grp:bass"]["db"], json!(2.0), "the default mix survived the restart");
}

/// CORE-API 11 (2026-11-30): `tracks.set_group_mute` is a stage command beside `tracks.set_group_level`; the desk's and
/// the leader's `state` carry `group_mutes` for every library group, `delta` carries a change, and the level is never
/// touched by the mute.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_group_mute_reaches_the_engine_and_the_state_and_the_delta_of_the_desk_and_the_leader() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "pins.set", "leader_pin": "482913"})).await);
    let ana = add(&mut eng, "Ana", "leader").await;
    let bob = add(&mut eng, "Bob", "musician").await;
    let (mut leader, _) = s.phone(&ana).await;
    assert_ok(&leader.call(json!({"type": "pin", "role": "leader", "pin": "482913"})).await);

    // Every library group has a house mute from the start, on the desk and on the leader's phone.
    let state = eng.fresh_state().await;
    let mutes = state["group_mutes"].as_object().unwrap();
    assert_eq!(mutes.len(), 8, "every library group: {mutes:?}");
    assert!(mutes.values().all(|v| *v == json!(false)), "{mutes:?}");
    let state = leader.fresh_state().await;
    assert_eq!(state["group_mutes"].as_object().unwrap().len(), 8, "{state}");
    let (mut phone, _) = s.phone(&bob).await;
    let state = phone.fresh_state().await;
    assert!(state.get("group_mutes").is_none(), "a musician's phone has no house control: {state}");

    let mutes_delta = |v: &Value| {
        let names_mutes = |c: &Value| c["path"] == json!(["group_mutes"]);
        v["type"] == "delta" && v["changes"].as_array().is_some_and(|cs| cs.iter().any(names_mutes))
    };
    let mutes_of = |v: &Value| {
        v["changes"].as_array().unwrap().iter().find(|c| c["path"] == json!(["group_mutes"])).unwrap()["value"].clone()
    };

    assert_ok(&leader.call(json!({"type": "tracks.set_group_mute", "group": "drums", "on": true})).await);
    s.wait_sent(|c| matches!(c, EngineCommand::SetGroupMute(m) if m.group == "drums" && m.on)).await;
    let d = leader.wait_for(mutes_delta).await;
    assert_eq!(mutes_of(&d)["drums"], json!(true), "the leader's delta: {d}");
    let d = eng.wait_for(mutes_delta).await;
    assert_eq!(mutes_of(&d)["drums"], json!(true), "the desk's delta: {d}");

    // The mute never touches the level, in either direction.
    assert_ok(&eng.call(json!({"type": "tracks.set_group_level", "group": "drums", "db": -6.0})).await);
    let state = eng.fresh_state().await;
    assert_eq!(state["group_levels"]["drums"], json!(-6.0), "{state}");
    assert_eq!(state["group_mutes"]["drums"], json!(true), "{state}");
    assert_ok(&eng.call(json!({"type": "tracks.set_group_mute", "group": "drums", "on": false})).await);
    let state = eng.fresh_state().await;
    assert_eq!(state["group_levels"]["drums"], json!(-6.0), "unmuted, the level is the one that was set: {state}");
    assert_eq!(state["group_mutes"]["drums"], json!(false), "{state}");

    // An unknown group is refused as `tracks.set_group_level` refuses it.
    let r = eng.call(json!({"type": "tracks.set_group_mute", "group": "gtr", "on": true})).await;
    assert_eq!(code(&r), "not_found", "{r}");
    let r = leader.call(json!({"type": "tracks.set_group_mute", "group": "gtr", "on": true})).await;
    assert_eq!(code(&r), "not_found", "{r}");
}

/// CORE-API 1 and 11: the mutes are saved and come back after a restart, beside the levels they never changed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_group_mute_and_its_level_survive_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    {
        let s = start(dir.path()).await;
        let mut eng = s.engineer().await;
        assert_ok(&eng.call(json!({"type": "tracks.set_group_level", "group": "bass", "db": -6.0})).await);
        assert_ok(&eng.call(json!({"type": "tracks.set_group_mute", "group": "bass", "on": true})).await);
        let t0 = Instant::now();
        loop {
            let saved = persist::load(dir.path()).unwrap();
            let done = saved.is_some_and(|st| {
                st.group_mutes.get("bass") == Some(&true) && st.group_levels.get("bass") == Some(&Some(-6.0))
            });
            if done {
                break;
            }
            assert!(t0.elapsed() < Duration::from_secs(3), "state.json was not written");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let state = eng.fresh_state().await;
    assert_eq!(state["group_mutes"]["bass"], json!(true), "the mute came back: {state}");
    assert_eq!(state["group_levels"]["bass"], json!(-6.0), "with its level: {state}");
    assert_eq!(state["group_mutes"]["drums"], json!(false), "a group nobody muted is heard: {state}");
}

/// `pad.set` (CORE-API 11, 2026-11-30): the message reaches the engine with its key resolved, the state and the delta
/// carry the pads and the pad, and what is saved keeps the settings but never `on`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pad_set_reaches_the_engine_the_state_and_the_delta_and_saves_without_on() {
    let dir = tempfile::tempdir().unwrap();
    // One pad sound with one key, so the state lists it (the file need not be a WAV for the listing).
    std::fs::create_dir_all(dir.path().join("library/pads/warm")).unwrap();
    std::fs::write(dir.path().join("library/pads/warm/C.wav"), b"not a wav").unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;

    let state = eng.fresh_state().await;
    assert_eq!(state["pads"], json!([{"id": "warm", "keys": ["C"]}]), "{state}");
    assert_eq!(
        state["pad"],
        json!({"on": false, "pad_id": null, "key": "follow", "db": -12.0, "fade_ms": 5000, "now_key": null, "problem": null}),
        "{state}"
    );

    assert_ok(&eng.call(json!({"type": "pad.set", "on": true, "pad_id": "warm", "key": "Bbm", "db": -6})).await);
    s.wait_sent(|c| matches!(c, EngineCommand::SetPad { on: true, key, .. } if key.as_str() == "Bb")).await;
    let pad_of = |v: &Value| {
        v["changes"].as_array().unwrap().iter().find(|c| c["path"] == json!(["pad"])).unwrap()["value"].clone()
    };
    let d = eng
        .wait_for(|v: &Value| {
            v["type"] == "delta" && v["changes"].as_array().is_some_and(|cs| cs.iter().any(|c| c["path"] == json!(["pad"])))
        })
        .await;
    let pad = pad_of(&d);
    assert_eq!(pad["on"], json!(true), "{d}");
    assert_eq!(pad["key"], json!("Bb"), "{d}");
    assert_eq!(pad["db"], json!(-6.0), "{d}");

    // What is saved keeps the settings, never `on`.
    let t0 = Instant::now();
    let saved = loop {
        if let Some(st) = persist::load(dir.path()).unwrap().filter(|st| st.pad.pad_id.as_deref() == Some("warm")) {
            break st;
        }
        assert!(t0.elapsed() < Duration::from_secs(3), "state.json was not written");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let pad_json = serde_json::to_value(&saved.pad).unwrap();
    assert!(pad_json.get("on").is_none(), "on is never saved: {pad_json}");
    assert_eq!(pad_json["pad_id"], json!("warm"), "{pad_json}");
    assert_eq!(pad_json["db"], json!(-6.0), "{pad_json}");

    // A key that names no key, a level over 0 and a fade out of range are refused by the rules.
    for bad in [
        json!({"type": "pad.set", "key": "H"}),
        json!({"type": "pad.set", "db": 3}),
        json!({"type": "pad.set", "fade_ms": 100}),
    ] {
        let r = eng.call(bad).await;
        assert_eq!(code(&r), "out_of_range", "{r}");
    }

    // The engine's answer, the live key and problem, reaches the state.
    s.engine.push_event(EngineEvent::Pad(PadLive { now_key: Some("Bb".into()), problem: Some("no pads group".into()) }));
    let state = eng.fresh_state().await;
    assert_eq!(state["pad"]["now_key"], json!("Bb"), "{state}");
    assert_eq!(state["pad"]["problem"], json!("no pads group"), "{state}");
}

/// `pad.set` takes a sound `state` lists under `pads/`: anything else is refused and the saved sound stays, so
/// `pad_id: ".."` (a WAV outside `pads/`, `pads/../C.wav`) and `.` and a device name reach no folder at all
/// (CORE-API 11, 2026-11-30).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pad_set_refuses_a_pad_id_that_is_not_a_listed_sound() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("library/pads/warm")).unwrap();
    std::fs::write(dir.path().join("library/pads/warm/C.wav"), b"not a wav").unwrap();
    // A file one folder above `pads/`: `..` would read `pads/../C.wav`, which no `pads` list names.
    std::fs::write(dir.path().join("library/C.wav"), b"not a wav").unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "pad.set", "on": true, "pad_id": "warm"})).await);
    s.wait_sent(|c| matches!(c, EngineCommand::SetPad { pad_id: Some(id), .. } if id == "warm")).await;

    // No folder name of them: the unknown ones as the pad sound they are, the ones with a separator as a bad name.
    let bad_ids = [("..", "not_found"), (".", "not_found"), ("nul", "not_found")];
    for (bad, want) in bad_ids.into_iter().chain([("a/b", "out_of_range"), ("C:", "out_of_range")]) {
        let r = eng.call(json!({"type": "pad.set", "pad_id": bad})).await;
        assert_eq!(code(&r), want, "{bad:?}: {r}");
    }
    let state = eng.fresh_state().await;
    assert_eq!(state["pad"]["pad_id"], json!("warm"), "the saved sound is still the one the state lists: {state}");
    assert_eq!(state["pads"], json!([{"id": "warm", "keys": ["C"]}]), "{state}");
    for c in s.engine.sent() {
        if let EngineCommand::SetPad { pad_id, .. } = c {
            assert_eq!(pad_id.as_deref(), Some("warm"), "no other folder reached the engine");
        }
    }
}

/// The pad plays in the stem group `pads`: a library without that group refuses `pad.set` with `not_found`
/// (CORE-API 11, 2026-11-30).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pad_set_without_a_pads_group_is_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "library.set_groups", "groups": [{"id": "drums", "name": "Drums"}]})).await);
    let r = eng.call(json!({"type": "pad.set", "on": true})).await;
    assert_eq!(code(&r), "not_found", "{r}");
    assert!(!s.engine.sent().iter().any(|c| matches!(c, EngineCommand::SetPad { .. })), "nothing reached the engine");
}

/// A MIDI binding runs `pad.set` like a leader's message does (CORE-API 11, 2026-11-30).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_midi_binding_runs_pad_set() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let mut map = wl_core::midi::default_map();
    map.bindings.push(MidiBinding {
        matcher: MidiMatch { kind: MidiMsgType::NoteOn, channel: 16, number: Some(70), min_value: Some(1) },
        action: MidiAction::PadSet(PadSet { on: Some(true), ..Default::default() }),
    });
    assert_ok(&eng.call(json!({"type": "midi.set", "map": map})).await);
    s.app.midi_input(MidiIn::NoteOn { channel: 16, note: 70, velocity: 100 }).await;
    s.wait_sent(|c| matches!(c, EngineCommand::SetPad { on: true, .. })).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_midi_action_outside_its_range_is_refused_like_the_message() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let before = eng.fresh_state().await["group_levels"].clone();
    let mut map = wl_core::midi::default_map();
    let actions = [
        MidiAction::TracksSetGroupLevel(wl_core::types::GroupLevel { group: "drums".into(), db: Some(20.0) }),
        MidiAction::TransportStop(TransportStop { when: StopWhen::Fade, fade_ms: Some(1) }),
    ];
    for (i, action) in actions.iter().enumerate() {
        map.bindings.push(MidiBinding {
            matcher: MidiMatch { kind: MidiMsgType::NoteOn, channel: 16, number: Some(70 + i as u8), min_value: Some(1) },
            action: action.clone(),
        });
    }
    assert_ok(&eng.call(json!({"type": "midi.set", "map": map})).await);
    let sent = s.engine.sent().len();
    for i in 0..actions.len() as u8 {
        s.app.midi_input(MidiIn::NoteOn { channel: 16, note: 70 + i, velocity: 100 }).await;
        let alert = eng.next_type("alert").await;
        assert!(alert["text"].as_str().unwrap().starts_with("MIDI: out_of_range: "), "{alert}");
    }
    assert_eq!(s.engine.sent().len(), sent, "nothing reached the engine");
    assert_eq!(eng.fresh_state().await["group_levels"], before);
}

/// A `pad.set` the rules refuse changes nothing: not one of its fields is saved (a MIDI binding's numbers are only
/// checked when it runs).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_pad_set_changes_no_setting() {
    let dir = tempfile::tempdir().unwrap();
    for sound in ["cold", "warm"] {
        std::fs::create_dir_all(dir.path().join("library/pads").join(sound)).unwrap();
        std::fs::write(dir.path().join("library/pads").join(sound).join("C.wav"), b"not a wav").unwrap();
    }
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "pad.set", "pad_id": "cold", "key": "C", "db": -20, "fade_ms": 700})).await);
    let before = eng.fresh_state().await["pad"].clone();
    let mut map = wl_core::midi::default_map();
    let bad = |pad: PadSet| PadSet { on: Some(true), pad_id: Some("warm".into()), ..pad };
    let actions = [
        bad(PadSet { key: Some("H".into()), ..Default::default() }),
        bad(PadSet { key: Some("D".into()), db: Some(Some(3.0)), ..Default::default() }),
        bad(PadSet { key: Some("D".into()), db: Some(Some(-3.0)), fade_ms: Some(1), ..Default::default() }),
    ];
    for (i, action) in actions.iter().enumerate() {
        map.bindings.push(MidiBinding {
            matcher: MidiMatch { kind: MidiMsgType::NoteOn, channel: 16, number: Some(70 + i as u8), min_value: Some(1) },
            action: MidiAction::PadSet(action.clone()),
        });
    }
    assert_ok(&eng.call(json!({"type": "midi.set", "map": map})).await);
    for i in 0..actions.len() as u8 {
        s.app.midi_input(MidiIn::NoteOn { channel: 16, note: 70 + i, velocity: 100 }).await;
        let alert = eng.next_type("alert").await;
        assert!(alert["text"].as_str().unwrap().starts_with("MIDI: "), "the refusal is an alert: {alert}");
        let state = eng.fresh_state().await;
        assert_eq!(state["pad"], before, "pad.set {i} was refused");
    }
}

/// CORE-API 8 and 11 (2026-11-27 Sunday wave 3): a musician's `state` carries its own hearing-safety settings, so its
/// phone can ramp its own output after a sound gap, and follows the engineer's change by a delta.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_phones_state_carries_its_own_safety_and_follows_the_engineers_change() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let ana = add(&mut eng, "Ana", "musician").await;
    let bob = add(&mut eng, "Bob", "musician").await;
    let (mut phone, _) = s.phone(&ana).await;
    let safety_delta = |v: &Value| {
        v["type"] == "delta"
            && v["changes"].as_array().is_some_and(|c| c.iter().any(|x| x["path"] == json!(["safety"])))
    };
    let safety_of = |v: &Value| {
        v["changes"].as_array().unwrap().iter().find(|c| c["path"] == json!(["safety"])).unwrap()["value"].clone()
    };

    // nothing set for her yet: the defaults, in her own state
    let state = phone.fresh_state().await;
    assert_eq!(
        state["safety"],
        json!({"ceiling_db": -6.0, "safe_start_db": -20.0, "fade_in_ms": 4000}),
        "the phone's state does not carry its own safety settings: {state}"
    );

    // another musician's change leaves her own numbers alone
    assert_ok(&eng.call(json!({"type": "safety.set", "musician_id": bob, "safe_start_db": -30.0})).await);
    let d = phone.wait_for(safety_delta).await;
    assert_eq!(safety_of(&d)["safe_start_db"], json!(-20.0), "Bob's setting leaked into Ana's state: {d}");

    // her own change reaches her phone as a delta, in the same shape
    assert_ok(&eng
        .call(json!({"type": "safety.set", "musician_id": ana, "ceiling_db": -9.0, "safe_start_db": -12.0, "fade_in_ms": 1500}))
        .await);
    let d = phone.wait_for(|v| safety_delta(v) && safety_of(v)["fade_in_ms"] == json!(1500)).await;
    assert_eq!(
        safety_of(&d),
        json!({"ceiling_db": -9.0, "safe_start_db": -12.0, "fade_in_ms": 1500}),
        "the delta is not this musician's own settings: {d}"
    );

    // the engineer's state keeps the whole book
    let state = eng.fresh_state().await;
    assert_eq!(state["safety"]["default"], json!({"ceiling_db": -6.0, "safe_start_db": -20.0, "fade_in_ms": 4000}), "{state}");
    assert_eq!(state["safety"][&ana]["safe_start_db"], json!(-12.0), "{state}");
    assert_eq!(state["safety"][&bob]["safe_start_db"], json!(-30.0), "{state}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bad_and_unknown_messages_keep_the_socket_open() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut c = s.client(None).await;
    c.hello(None).await;

    assert_eq!(code(&c.call(json!({"type": "no.such.thing"})).await), "unknown_type");
    for line in fixture_lines("messages-invalid.jsonl") {
        let id = line["id"].clone();
        c.send(line.clone()).await;
        let reply = c.wait_for(|m| m["type"] == "error" && m["re"] == id).await;
        assert!(reply["code"].as_str().is_some_and(|x| !x.is_empty()), "{} -> {reply}", line["_breaks"]);
    }
    c.send(json!({"v": 1, "type": "ping", "t_client": 5})).await;
    assert_eq!(c.next_type("pong").await["t_client"], json!(5));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delta_seq_rises_by_one_per_socket() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    eng.seen.clear();
    eng.send(json!({"v": 1, "type": "stage.lock", "id": 1, "on": true})).await;
    eng.send(json!({"v": 1, "type": "stage.lock", "id": 2, "on": false})).await;
    let mut seqs = Vec::new();
    let mut values = Vec::new();
    while values.len() < 2 {
        let frame = eng.read().await.expect("the socket closed");
        if frame["type"] != "delta" {
            continue;
        }
        seqs.push(frame["seq"].as_u64().unwrap());
        for ch in frame["changes"].as_array().unwrap() {
            if ch["path"] == json!(["stage_locked"]) {
                values.push(ch["value"].clone());
            }
        }
    }
    assert_eq!(values, vec![json!(true), json!(false)]);
    let expected: Vec<u64> = (1..=seqs.len() as u64).collect();
    assert_eq!(seqs, expected, "seq starts at 1 and rises by 1 on this socket");
}

/// A `device.select` of the ASIO driver FlexASIO, with or without its exclusive mode.
fn flex_device(exclusive: Option<bool>) -> Value {
    let mut d = json!({"driver": "asio", "input_name": "FlexASIO", "output_name": "FlexASIO", "block": 128});
    if let Some(v) = exclusive {
        d["exclusive"] = json!(v);
    }
    d
}

/// How many times the server asked the engine to open a device.
fn device_opens(s: &Server) -> usize {
    s.engine.sent().iter().filter(|c| matches!(c, EngineCommand::SelectDevice(_))).count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_exclusive_change_writes_the_flexasio_file_and_reopens_the_device() {
    // CORE-API 11, 2026-11-27 wave 2 (ROUTING 1): the file first, then a close and reopen of the same device (a reopen
    // goes through safe start, section 8). The file function's own tests are in flexasio.rs.
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("FlexASIO.toml");
    let s = start_with_flexasio(
        dir.path(),
        FakeEngine::with_devices(vec![listing("FlexASIO", 2, 2), listing("Small ASIO", 2, 2)]),
        settings.clone(),
    )
    .await;
    let mut eng = desk_with_devices(&s).await;
    assert_ok(&eng.call(json!({"type": "device.select", "device": flex_device(None)})).await);
    assert!(!settings.exists(), "no exclusive setting: FlexASIO's own file decides, nothing is written");
    let opens = device_opens(&s);

    assert_ok(&eng.call(json!({"type": "device.select", "device": flex_device(Some(true))})).await);
    let text = std::fs::read_to_string(&settings).expect("FlexASIO's settings file is written");
    assert!(text.starts_with("backend = \"Windows WASAPI\"
"), "{text}");
    assert_eq!(text.matches("wasapiExclusiveMode = true
").count(), 2, "[input] and [output]: {text}");
    let state = eng.fresh_state().await;
    assert_eq!(state["patch"]["device"]["exclusive"], json!(true));
    assert_eq!(device_opens(&s), opens + 1, "the same device is closed and reopened, not left running");
    let reopened = s.engine.sent().into_iter().filter(|c| matches!(c, EngineCommand::SelectDevice(d) if d.exclusive == Some(true))).count();
    assert_eq!(reopened, 1, "the device the engine opens carries the new value");
    // The desk learns how each device's exclusive mode is chosen.
    assert_eq!(state["devices"][0]["exclusive"], json!("settable"));
    assert_eq!(state["devices"][1]["exclusive"], json!("driver"), "another ASIO driver decides for itself");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flexasio_file_that_cannot_be_written_leaves_the_patch_and_the_running_device_alone() {
    let dir = tempfile::tempdir().unwrap();
    let unwritable = dir.path().join("FlexASIO.toml");
    std::fs::create_dir_all(&unwritable).unwrap(); // a folder where the file should be: every write fails
    let s = start_with_flexasio(
        dir.path(),
        FakeEngine::with_devices(vec![listing("FlexASIO", 2, 2), listing("Small ASIO", 2, 2)]),
        unwritable,
    )
    .await;
    let mut eng = desk_with_devices(&s).await;
    assert_ok(&eng.call(json!({"type": "device.select", "device": flex_device(None)})).await);
    let in_force = s.engine.selected_device().expect("a device runs");
    let sent = s.engine.sent().len();

    let answer = eng.call(json!({"type": "device.select", "device": flex_device(Some(true))})).await;
    assert_eq!(answer["type"], "error", "{answer}");
    assert_eq!(answer["code"], "device_error", "{answer}");
    assert_eq!(answer["reason"], "open_failed", "{answer}");
    let message = answer["message"].as_str().unwrap();
    assert!(message.contains("could not be written"), "the message says why: {message}");
    assert_eq!(eng.fresh_state().await["patch"]["device"]["exclusive"], json!(null), "the saved patch keeps the old value");
    assert_eq!(s.engine.sent().len(), sent, "the running device was not touched");
    assert_eq!(s.engine.selected_device(), Some(in_force));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_select_that_fails_puts_the_flexasio_file_back_and_reopens_the_old_device() {
    // A failed reopen falls back to the device in force, which is the same FlexASIO driver: it reads the file that was
    // just written, so the file must go back exactly as it was (or the driver comes back in the new mode while the
    // saved patch keeps the old one).
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("FlexASIO.toml");
    std::fs::write(
        &settings,
        "backend = \"Windows ASIO\"\n[input]\nwasapiExclusiveMode = false\n[output]\nwasapiExclusiveMode = false\n",
    )
    .unwrap();
    let s = start_with_flexasio(
        dir.path(),
        FakeEngine::with_devices(vec![listing("FlexASIO", 2, 2), listing("Small ASIO", 2, 2)]),
        settings.clone(),
    )
    .await;
    let mut eng = desk_with_devices(&s).await;
    assert_ok(&eng.call(json!({"type": "device.select", "device": flex_device(Some(false))})).await);
    let before = std::fs::read(&settings).unwrap();
    assert!(String::from_utf8_lossy(&before).contains("wasapiExclusiveMode = false"), "{:?}", String::from_utf8_lossy(&before));

    // The reopen fails, so the engine goes back to the device in force (the same driver, in the old mode).
    let failed = Rejection { reason: Some(DeviceErrorReason::OpenFailed), ..Rejection::new(ErrorCode::DeviceError, "FlexASIO did not open") };
    s.engine.reply_next(Err(failed.clone()));
    let answer = eng.call(json!({"type": "device.select", "device": flex_device(Some(true))})).await;
    assert_eq!(answer["type"], "error", "{answer}");
    assert_eq!(answer["code"], "device_error", "{answer}");
    assert_eq!(answer["message"], json!("FlexASIO did not open"), "the desk gets the original error");
    assert_eq!(eng.fresh_state().await["patch"]["device"]["exclusive"], json!(false), "the saved patch keeps the old value");
    assert_eq!(std::fs::read(&settings).unwrap(), before, "the file is byte-for-byte as it was");
    let asked = s.engine.sent().into_iter().filter(|c| matches!(c, EngineCommand::SelectDevice(d) if d.exclusive == Some(false))).count();
    assert_eq!(asked, 2, "the old device is asked for again after the file went back, so FlexASIO reopens in the old mode");

    // A file that was not there before (the engineer deleted it, the patch kept the mode) is not left behind either.
    std::fs::remove_file(&settings).unwrap();
    s.engine.reply_next(Err(failed));
    let answer = eng.call(json!({"type": "device.select", "device": flex_device(Some(true))})).await;
    assert_eq!(answer["code"], "device_error", "{answer}");
    assert!(!settings.exists(), "the file the write created is removed again");
}

fn listing(name: &str, inputs: u32, outputs: u32) -> DeviceListing {
    DeviceListing { driver: Driver::Asio, name: name.into(), inputs, outputs, rates: vec![48_000] }
}

fn device_json(name: &str) -> Value {
    json!({"driver": "asio", "input_name": name, "output_name": name, "block": 128})
}

/// The desk with both devices listed.
async fn desk_with_devices(s: &Server) -> Client {
    let mut eng = s.engineer().await;
    let t0 = Instant::now();
    while eng.fresh_state().await["devices"].as_array().map_or(0, |d| d.len()) < 2 {
        assert!(t0.elapsed() < WAIT, "the device listing never arrived");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    eng
}

fn out_summary(patch: &Value) -> Vec<(u64, bool, String, String)> {
    patch["outputs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| (o["out"].as_u64().unwrap(), o["stereo"].as_bool().unwrap(), o["kind"].as_str().unwrap().into(), o["source"].as_str().unwrap().into()))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_device_change_fits_the_default_patch_to_the_device_and_the_engine_never_runs_a_device_the_patch_does_not_name() {
    // review 13, finding 6: the engine must never run a device the server's patch does not name. CORE-API 11 (E2E fix
    // wave): the patch is refitted for the device, not refused.
    let dir = tempfile::tempdir().unwrap();
    let s = start_with(dir.path(), FakeEngine::with_devices(vec![listing("Big ASIO", 32, 32), listing("Small ASIO", 2, 2)]), None).await;
    let mut eng = desk_with_devices(&s).await;
    assert_ok(&eng.call(json!({"type": "device.select", "device": device_json("Big ASIO")})).await);
    let state = eng.fresh_state().await;
    let big = out_summary(&state["patch"]);
    assert_eq!(big.len(), 9, "8 groups and listen: {big:?}");
    assert_eq!(big[8], (31, true, "listen".into(), "solo".into()));

    // The routing nobody changed follows the device: the small one gets the house mix on outputs 1-2.
    assert_ok(&eng.call(json!({"type": "device.select", "device": device_json("Small ASIO")})).await);
    let state = eng.fresh_state().await;
    assert_eq!(out_summary(&state["patch"]), vec![(1, true, "house".to_string(), "house".to_string())], "{}", state["patch"]);
    assert_eq!(state["patch"]["device"]["output_name"], "Small ASIO");
    assert_eq!(state["patch"]["inputs"].as_array().unwrap().len(), 2, "only the 2 inputs the device has");
    let switched = s.engine.sent().iter().any(|c| matches!(c, EngineCommand::SelectDevice(d) if d.output_name == "Small ASIO"));
    assert!(switched);
    let last = s.engine.sent().into_iter().rev().find_map(|c| match c {
        EngineCommand::SetPatch(vp) => Some(vp),
        _ => None,
    });
    assert_eq!(last.unwrap().patch().device.output_name, "Small ASIO", "the engine's patch names the device it runs");

    // A routing the engineer changed that no longer fits is refitted too, with a danger alert.
    assert_ok(&eng.call(json!({"type": "device.select", "device": device_json("Big ASIO")})).await);
    let mut patch = eng.fresh_state().await["patch"].clone();
    assert_eq!(out_summary(&patch).len(), 9, "back to the X32 default");
    patch["outputs"].as_array_mut().unwrap()[0]["source"] = json!("click");
    let r = eng.call(json!({"type": "routing.set", "patch": patch})).await;
    assert_eq!(code(&r), "needs_confirm");
    assert_ok(&eng.call(json!({"type": "routing.confirm", "token": r["token"]})).await);
    assert_ok(&eng.call(json!({"type": "device.select", "device": device_json("Small ASIO")})).await);
    let alert = eng.wait_for(|v| v["type"] == "alert" && v["text"].as_str().is_some_and(|t| t.contains("did not fit"))).await;
    assert_eq!(alert["level"], "danger", "{alert}");
    let patch = eng.fresh_state().await["patch"].clone();
    assert_eq!(out_summary(&patch), vec![(1, true, "house".to_string(), "house".to_string())]);
    assert_eq!(patch["confirmed"], Value::Null, "no click on the house after a refit");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_saved_patch_that_does_not_fit_its_device_is_refitted_at_start_with_a_danger_alert() {
    let dir = tempfile::tempdir().unwrap();
    let groups = wl_core::library::default_library().groups;
    let device = wl_core::types::Device { driver: Driver::Asio, input_name: "Small ASIO".into(), output_name: "Small ASIO".into(), block: 128, exclusive: None };
    let mut saved = SavedState::fresh();
    saved.patch = Some(wl_core::routing::default_x32_patch(device, &groups));
    persist::save(dir.path(), &saved).unwrap();
    let s = start_with(dir.path(), FakeEngine::with_devices(vec![listing("Small ASIO", 2, 2)]), None).await;
    let mut eng = s.engineer().await;
    let alert = eng.next_type("alert").await;
    assert_eq!(alert["level"], "danger", "{alert}");
    assert!(alert["text"].as_str().unwrap().contains("2 outputs"), "{alert}");
    let state = eng.fresh_state().await;
    assert_eq!(out_summary(&state["patch"]), vec![(1, true, "house".to_string(), "house".to_string())]);
    s.wait_sent(|c| matches!(c, EngineCommand::SetPatch(vp) if vp.patch().outputs.len() == 1)).await;
    // The refitted patch is saved.
    let t0 = Instant::now();
    while persist::load(dir.path()).unwrap().and_then(|st| st.patch).is_none_or(|p| p.outputs.len() != 1) {
        assert!(t0.elapsed() < Duration::from_secs(3), "state.json was not rewritten");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_routing_that_breaks_a_rule_says_which_one_and_ticking_stereo_takes_the_next_input_into_the_pair() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let ana = add(&mut eng, "Ana", "musician").await;
    assert_ok(&eng.call(json!({"type": "device.select", "device": {"driver": "asio", "input_name": "Fake ASIO", "output_name": "Fake ASIO", "block": 128}})).await);
    let mut patch = eng.fresh_state().await["patch"].clone();
    assert_eq!(patch["inputs"].as_array().unwrap().len(), 16);

    // D3 of the desk test: Stereo on input 1 used to be refused with "confirmed is written by the server only".
    patch["inputs"][0]["stereo"] = json!(true);
    assert_ok(&eng.call(json!({"type": "routing.set", "patch": patch.clone()})).await);
    let state = eng.fresh_state().await;
    let inputs = state["patch"]["inputs"].as_array().unwrap();
    assert_eq!(inputs.len(), 15, "input 2 went into the pair");
    assert_eq!((inputs[0]["in"].clone(), inputs[0]["stereo"].clone(), inputs[1]["in"].clone()), (json!(1), json!(true), json!(3)));
    let sends = state["mixes"][&ana]["sends"].as_object().unwrap();
    assert!(sends.contains_key("in:1") && !sends.contains_key("in:2"), "no send is left for the channel the pair took");
    assert!(state["strips"]["1"].is_object() && state["strips"].get("2").is_none(), "the strips follow the patch's inputs");

    // A rule that is really broken is named.
    let mut bad = state["patch"].clone();
    bad["outputs"].as_array_mut().unwrap().push(json!({"out": 20, "stereo": false, "kind": "monitor", "source": "click"}));
    let r = eng.call(json!({"type": "routing.set", "patch": bad})).await;
    assert_eq!(code(&r), "bad_message");
    let text = r["message"].as_str().unwrap();
    assert!(text.contains("output 20") && !text.contains("confirmed"), "{text}");
    let mut outside = state["patch"].clone();
    outside["outputs"].as_array_mut().unwrap().push(json!({"out": 40, "stereo": false, "kind": "house", "source": "grp:drums"}));
    let r = eng.call(json!({"type": "routing.set", "patch": outside})).await;
    assert_eq!(code(&r), "out_of_range");
    assert!(r["message"].as_str().unwrap().contains("outside the device"), "{r}");
}

// ---- the plain door and the band password (CORE-API 11) ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_phone_needs_the_band_password_unless_it_has_its_musician_token() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let ana = add(&mut eng, "Ana", "musician").await;

    let mut phone = s.plain_client(None).await;
    phone.hello(None).await;
    assert_eq!(code(&phone.call(json!({"type": "join", "musician_id": ana})).await), "password_wrong", "no password");
    let r = phone.call(json!({"type": "join", "musician_id": ana, "password": "wrong99"})).await;
    assert_eq!(code(&r), "password_wrong");
    let r = phone.call(json!({"type": "join", "musician_id": ana, "password": s.password()})).await;
    assert_ok(&r);
    let token = r["token"].as_str().unwrap().to_string();
    assert_eq!(phone.next_type("state").await["musician"]["id"], json!(ana));

    // A reconnect with the musician token needs no password (and takes the seat over).
    let mut again = s.plain_client(None).await;
    again.hello(None).await;
    assert_ok(&again.call(json!({"type": "join", "musician_id": ana, "token": token})).await);
    assert!(phone.closed().await, "the old socket is closed on takeover");

    // A token that is not this musician's live token is no token.
    let mut stranger = s.plain_client(None).await;
    stranger.hello(None).await;
    let r = stranger.call(json!({"type": "join", "musician_id": ana, "token": "k-made-up"})).await;
    assert_eq!(code(&r), "password_wrong");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn five_wrong_band_passwords_lock_the_address_out_of_joins_and_pins() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "pins.set", "engineer_pin": "123456"})).await);
    let ana = add(&mut eng, "Ana", "musician").await;

    let mut guesser = s.plain_client(None).await;
    guesser.hello(None).await;
    for n in 0..5 {
        let r = guesser.call(json!({"type": "join", "musician_id": ana, "password": format!("guess{n}")})).await;
        assert_eq!(code(&r), "password_wrong");
    }
    let r = guesser.call(json!({"type": "join", "musician_id": ana, "password": s.password()})).await;
    assert_eq!(code(&r), "pin_locked", "the right password is refused while locked out");
    // The lockout is the PINs' one, per address.
    let mut other = s.client(None).await;
    other.hello(None).await;
    let r = other.call(json!({"type": "pin", "role": "engineer", "pin": "123456"})).await;
    assert_eq!(code(&r), "pin_locked");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_set_changes_the_band_password_and_the_old_one_fails() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let ana = add(&mut eng, "Ana", "musician").await;
    let old = s.password();
    assert_eq!(eng.fresh_state().await["join"]["band_password"], json!(old));

    assert_eq!(code(&eng.call(json!({"type": "settings.set", "band_password": "  "})).await), "out_of_range");
    assert_ok(&eng.call(json!({"type": "settings.set", "band_password": "river77"})).await);
    assert_eq!(eng.fresh_state().await["join"]["band_password"], "river77");

    let mut phone = s.plain_client(None).await;
    phone.hello(None).await;
    let r = phone.call(json!({"type": "settings.set", "band_password": "mine11"})).await;
    assert_eq!(code(&r), "not_allowed", "only the engineer sets it");
    let r = phone.call(json!({"type": "join", "musician_id": ana, "password": old})).await;
    assert_eq!(code(&r), "password_wrong", "the old password");
    let r = phone.call(json!({"type": "join", "musician_id": ana, "password": " River77 "})).await;
    assert_ok(&r);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_plain_door_serves_the_same_pages_and_sockets() {
    let dir = tempfile::tempdir().unwrap();
    let web = tempfile::tempdir().unwrap();
    std::fs::write(web.path().join("phone.html"), "<title>phone page</title>").unwrap();
    std::fs::write(web.path().join("desk.html"), "<title>desk page</title>").unwrap();
    let s = start_with(dir.path(), FakeEngine::new(), Some(web.path().to_path_buf())).await;
    let (status, body) = s.plain_get("/").await;
    assert_eq!((status, body.contains("phone page")), (200, true), "{body}");
    let (status, body) = s.plain_get("/desk").await;
    assert_eq!((status, body.contains("desk page")), (200, true), "{body}");

    let mut eng = s.engineer().await;
    let ana = add(&mut eng, "Ana", "musician").await;
    let mut phone = s.plain_client(None).await;
    phone.hello(None).await;
    assert_ok(&phone.call(json!({"type": "join", "musician_id": ana, "password": s.password()})).await);
    assert_eq!(phone.next_type("state").await["musician"]["id"], json!(ana));
    let r = phone.call(json!({"type": "set_send", "source": "grp:drums", "db": -3.0})).await;
    assert_eq!(r["applied_db"], json!(-3.0), "{r}");

    let ticket = phone.call(json!({"type": "audio.ticket"})).await["ticket"].as_str().unwrap().to_string();
    let mut audio = s.audio_on(true, &ticket).await.expect("/audio on the plain door");
    s.wait_sent(|c| matches!(c, EngineCommand::PhoneJoined { musician_id } if *musician_id == ana)).await;
    s.engine.push_packet(&ana, Bytes::from_static(&[1, 2, 3, 4]));
    let frame = tokio::time::timeout(WAIT, audio.next()).await.unwrap().unwrap().unwrap();
    assert_eq!(frame, Message::Binary(Bytes::from_static(&[1, 2, 3, 4])));

    // The desk's join card names both doors.
    let join = eng.fresh_state().await["join"].clone();
    assert_eq!(join["http_url"], json!(format!("http://localhost:{}/", s.plain)), "{join}");
    assert_eq!(join["url"], json!(format!("https://localhost:{}/", s.port)), "{join}");
}

/// An old build must not stay on a phone: the two pages are sent with `Cache-Control: no-cache` (CORE-API 11).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_phone_and_desk_pages_are_sent_with_no_cache() {
    let dir = tempfile::tempdir().unwrap();
    let web = tempfile::tempdir().unwrap();
    std::fs::write(web.path().join("phone.html"), "<title>phone page</title>").unwrap();
    std::fs::write(web.path().join("desk.html"), "<title>desk page</title>").unwrap();
    let s = start_with(dir.path(), FakeEngine::new(), Some(web.path().to_path_buf())).await;
    for path in ["/", "/desk"] {
        let text = s.plain_raw(path).await;
        assert!(text.starts_with("HTTP/1.1 200"), "{path}: {text}");
        let cache: Vec<&str> = text.lines().take_while(|l| !l.trim().is_empty()).filter(|l| {
            l.split_once(':').is_some_and(|(name, _)| name.eq_ignore_ascii_case("cache-control"))
        })
        .collect();
        assert_eq!(cache, vec!["cache-control: no-cache"], "{path}: {text}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_local_engineer_on_each_door_needs_that_doors_own_origin() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;

    let mut desk = s.plain_client(Some(&s.plain_origin())).await;
    assert_eq!(desk.hello(None).await["role"], "engineer");
    assert!(desk.next_type("state").await["join"]["band_password"].is_string());
    assert_ok(&desk.call(json!({"type": "musician.add", "name": "Ana"})).await);

    let mut crossed = s.plain_client(Some(&s.origin())).await;
    assert_eq!(crossed.hello(None).await["role"], Value::Null, "the HTTPS origin on the plain door");
    let mut crossed = s.client(Some(&s.plain_origin())).await;
    assert_eq!(crossed.hello(None).await["role"], Value::Null, "the plain origin on the HTTPS door");
    let mut foreign = s.plain_client(Some("http://evil.example")).await;
    assert_eq!(foreign.hello(None).await["role"], Value::Null);
    assert_eq!(code(&foreign.call(json!({"type": "musician.add", "name": "Eve"})).await), "not_allowed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fresh_data_dir_gets_a_generated_band_password_that_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let password;
    {
        let s = start(dir.path()).await;
        let mut eng = s.engineer().await;
        password = eng.fresh_state().await["join"]["band_password"].as_str().unwrap().to_string();
        let (word, digits) = password.split_at(password.len() - 2);
        assert!(!word.is_empty() && word.bytes().all(|b| b.is_ascii_lowercase()), "a lowercase word: {password}");
        assert!(digits.bytes().all(|b| b.is_ascii_digit()), "two digits: {password}");
        // state.json gets it without any other change.
        let t0 = Instant::now();
        while !persist::load(dir.path()).unwrap().is_some_and(|st| st.band_password.as_deref() == Some(password.as_str())) {
            assert!(t0.elapsed() < Duration::from_secs(3), "state.json was not written");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_eq!(eng.fresh_state().await["join"]["band_password"], json!(password));
    let ana = add(&mut eng, "Ana", "musician").await;
    let mut phone = s.plain_client(None).await;
    phone.hello(None).await;
    assert_ok(&phone.call(json!({"type": "join", "musician_id": ana, "password": password})).await);
}

// ---- the E2E fix wave (CORE-API 11) ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fresh_desk_has_default_strips_every_group_level_and_louder_new_mixes() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let state = eng.fresh_state().await;
    assert_eq!(state["strips"], json!({}), "no patch, no inputs yet");
    let levels = state["group_levels"].as_object().unwrap();
    assert_eq!(levels.len(), 8, "every library group has a house level from the start: {levels:?}");
    assert!(levels.values().all(|v| *v == json!(0.0)));

    assert_ok(&eng.call(json!({"type": "device.select", "device": device_json("Fake ASIO")})).await);
    let ana = add(&mut eng, "Ana", "musician").await;
    let state = eng.fresh_state().await;
    for n in 1..=16 {
        let items = state["strips"][n.to_string()]["items"].as_array().unwrap_or_else(|| panic!("no strip for input {n}"));
        assert_eq!(items.len(), 5, "trim, cut, gate, eq, comp");
        // A new input passes unchanged: the desk shows gate and compressor off, as the engine runs them.
        let activity: Vec<&str> = items.iter().map(|i| i["module"]["activity"].as_str().unwrap()).collect();
        assert_eq!(activity, ["active", "active", "bypassed", "active", "bypassed"], "input {n}");
    }
    let mix = &state["mixes"][&ana];
    assert_eq!(mix["master_db"], json!(0.0));
    for source in ["in:1", "grp:drums", "grp:bass", "click", "guide"] {
        assert_eq!(mix["sends"][source]["db"], json!(-6.0), "{source}");
    }
    assert_eq!(mix["sends"]["fx:reverb"]["db"], Value::Null, "the effect returns start off");
    assert!(mix["sends"].get("house").is_none());
    // A changed strip stays the desk's own; the others stay at their defaults.
    assert_ok(&eng.call(json!({"type": "strip.set", "input": 1, "module_id": "cut", "param": "freq", "value": 120.0})).await);
    let state = eng.fresh_state().await;
    assert_eq!(state["strips"].as_object().unwrap().len(), 16);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn solo_set_takes_a_musicians_whole_mix_and_the_engine_hears_it() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let ana = add(&mut eng, "Ana", "musician").await;
    assert_ok(&eng.call(json!({"type": "solo.set", "source": format!("mix:{ana}"), "musician_id": null, "on": true})).await);
    let sent = s.engine.sent();
    assert!(sent.iter().any(|c| matches!(c, EngineCommand::Solo(x) if x.source == Source::Mix(ana.clone()) && x.on)));
    let r = eng.call(json!({"type": "solo.set", "source": "solo", "musician_id": null, "on": true})).await;
    assert_eq!(code(&r), "unknown_source");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_fade_length_default_comes_from_the_show_setting_and_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let ana;
    {
        let s = start(dir.path()).await;
        let mut eng = s.engineer().await;
        assert_eq!(eng.fresh_state().await["player"]["fade_ms"], json!(3000), "the show's default");
        ana = add(&mut eng, "Ana", "leader").await;
        assert_ok(&eng.call(json!({"type": "settings.set", "player": {"fade_ms": 6000}})).await);
        assert_eq!(eng.fresh_state().await["player"]["fade_ms"], json!(6000));
        let r = eng.call(json!({"type": "settings.set", "player": {"fade_ms": 499}})).await;
        assert_eq!(code(&r), "out_of_range", "a fade is 500..15000 ms");

        // A leader's fade names no length: the server fills the show's in before the engine sees it.
        assert_ok(&eng.call(json!({"type": "pins.set", "leader_pin": "482913"})).await);
        let (mut leader, _) = s.phone(&ana).await;
        assert_ok(&leader.call(json!({"type": "pin", "role": "leader", "pin": "482913"})).await);
        assert_ok(&leader.call(json!({"type": "transport.stop", "when": "fade"})).await);
        let sent = s.transports();
        assert_eq!(sent.last().unwrap().0, TransportCmd::Stop(TransportStop { when: StopWhen::Fade, fade_ms: Some(6000) }));
        assert_eq!(leader.fresh_state().await["player"]["fade_ms"], json!(6000), "a leader's state carries it");
        // A length of its own wins.
        assert_ok(&leader.call(json!({"type": "transport.stop", "when": "fade", "fade_ms": 700})).await);
        let sent = s.transports();
        assert_eq!(sent.last().unwrap().0, TransportCmd::Stop(TransportStop { when: StopWhen::Fade, fade_ms: Some(700) }));
        // A leader's socket hears the change as a `delta` (CORE-API 5.4).
        assert_ok(&eng.call(json!({"type": "settings.set", "player": {"fade_ms": 4500}})).await);
        let d = leader.wait_for(|v| v["type"] == "delta" && v["changes"].as_array().is_some_and(|c| c.iter().any(|ch| ch["path"] == json!(["player"])))).await;
        assert_eq!(d["changes"][0]["value"]["fade_ms"], json!(4500), "{d}");
        assert_ok(&eng.call(json!({"type": "settings.set", "player": {"fade_ms": 6000}})).await);
        // state.json is written within the 200 ms debounce.
        let t0 = Instant::now();
        while persist::load(dir.path()).unwrap().is_none_or(|st| st.player.fade_ms != 6000) {
            assert!(t0.elapsed() < Duration::from_secs(3), "state.json was not written");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_eq!(eng.fresh_state().await["player"]["fade_ms"], json!(6000), "the show's fade length came back");
    assert_ok(&eng.call(json!({"type": "transport.stop", "when": "fade"})).await);
    let sent = s.transports();
    assert_eq!(sent.last().unwrap().0, TransportCmd::Stop(TransportStop { when: StopWhen::Fade, fade_ms: Some(6000) }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_spoken_cue_settings_ride_the_state_and_delta_with_the_packs_the_library_offers() {
    // CORE-API 11, 2026-11-30 player phase 5: off by default, engineer only, saved, and the desk's select lists the
    // packs the library folder holds.
    let dir = tempfile::tempdir().unwrap();
    let cues_dir = dir.path().join("library").join("cues");
    std::fs::create_dir_all(cues_dir.join("words")).unwrap();
    std::fs::write(cues_dir.join("words").join("verse.wav"), b"RIFF").unwrap();
    // A folder with no WAV is no pack.
    std::fs::create_dir_all(cues_dir.join("notes")).unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let ana = add(&mut eng, "Ana", "leader").await;
    let state = eng.fresh_state().await;
    assert_eq!(state["cue_packs"], json!(["words"]), "{state}");
    assert_eq!(state["player"]["cues"], json!({"on": false, "pack": null, "db": -6.0}), "off by default");
    // Only the engineer sets the show's player settings (CORE-API 5.3).
    let (mut leader, _) = s.phone(&ana).await;
    let r = leader.call(json!({"type": "settings.set", "player": {"cues": {"on": true, "pack": "words", "db": -6.0}}})).await;
    assert_eq!(code(&r), "not_allowed");
    // The engineer turns them on: the engine is told the pack and its level.
    assert_ok(&eng.call(json!({"type": "settings.set", "player": {"cues": {"on": true, "pack": "words", "db": -6.0}}})).await);
    let sent = s.engine.sent();
    assert!(
        sent.iter().any(|c| matches!(c, EngineCommand::SetCues { on: true, pack: Some(name), db: Some(db) }
            if name == "words" && *db == -6.0)),
        "the engine hears the cues: {sent:?}"
    );
    let state = eng.fresh_state().await;
    assert_eq!(state["player"]["cues"], json!({"on": true, "pack": "words", "db": -6.0}));
    assert_eq!(state["player"]["fade_ms"], json!(3000), "a cues-only message leaves the fade length alone");
    // Ranges: above 0 dB, and a pack that is not a folder name under cues/.
    let r = eng.call(json!({"type": "settings.set", "player": {"cues": {"on": true, "pack": "words", "db": 1.0}}})).await;
    assert_eq!(code(&r), "out_of_range");
    let r = eng.call(json!({"type": "settings.set", "player": {"cues": {"on": true, "pack": "../outside", "db": -6.0}}})).await;
    assert_eq!(code(&r), "out_of_range");
    // A leader's state carries the cues and the packs, and a change reaches it as a `delta` (CORE-API 5.4, 11).
    assert_ok(&eng.call(json!({"type": "pins.set", "leader_pin": "482913"})).await);
    assert_ok(&leader.call(json!({"type": "pin", "role": "leader", "pin": "482913"})).await);
    let st = leader.fresh_state().await;
    assert_eq!(st["cue_packs"], json!(["words"]));
    assert_eq!(st["player"]["cues"]["on"], json!(true));
    assert_ok(&eng.call(json!({"type": "settings.set", "player": {"cues": {"on": false, "pack": "words", "db": -6.0}}})).await);
    let d = leader
        .wait_for(|v| {
            v["type"] == "delta"
                && v["changes"].as_array().is_some_and(|c| c.iter().any(|ch| ch["path"] == json!(["cue_packs"])))
        })
        .await;
    let packs = d["changes"].as_array().unwrap().iter().find(|ch| ch["path"] == json!(["cue_packs"])).unwrap();
    assert_eq!(packs["value"], json!(["words"]), "{d}");
    // The show keeps them: state.json is written within the 200 ms debounce.
    let t0 = Instant::now();
    while persist::load(dir.path()).unwrap().is_none_or(|st| st.player.cues.on) {
        assert!(t0.elapsed() < Duration::from_secs(3), "state.json was not written");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_engineer_picks_the_address_phones_are_sent_to() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let join = eng.fresh_state().await["join"].clone();
    assert!(join["candidates"].is_array(), "{join}");
    assert_ok(&eng.call(json!({"type": "settings.set", "join_host": "10.0.0.8"})).await);
    let join = eng.fresh_state().await["join"].clone();
    assert_eq!(join["http_url"], json!(format!("http://10.0.0.8:{}/", s.plain)), "{join}");
    assert_eq!(join["url"], json!(format!("https://10.0.0.8:{}/", s.port)), "{join}");
    let r = eng.call(json!({"type": "settings.set", "join_host": "http://10.0.0.8:8842/"})).await;
    assert_eq!(code(&r), "out_of_range");
    assert_ok(&eng.call(json!({"type": "settings.set", "join_host": null})).await);
    assert_eq!(eng.fresh_state().await["join"]["http_url"], json!(format!("http://localhost:{}/", s.plain)), "cleared: the best address again");
}

fn tiny_song(id: &str) -> Song {
    use wl_core::types::*;
    Song {
        schema: 1,
        id: id.into(),
        title: id.into(),
        artist: String::new(),
        key: None,
        sample_rate: 48_000,
        length_samples: 480_000,
        first_downbeat_sample: 0,
        tempo_map: vec![TempoEntry { at_sample: 0, bpm: 120.0, ts: TimeSig(4, 4) }],
        stems: Vec::new(),
        sections: Vec::new(),
        midi: SongMidi { program: None },
        source: SongSource { kind: SongSourceKind::Import, from: "test".into(), imported_at: "2026-11-26".into() },
        arrangements: Vec::new(),
    }
}

fn one_song_setlist(id: &str) -> Value {
    json!({"schema": 1, "id": id, "name": id, "items": [{"song_id": "hymn", "count_in_bars": 1, "start_section": null, "transition": "stop", "notes": ""}]})
}

fn select_of(c: &EngineCommand) -> Option<(String, u32, String)> {
    match c {
        EngineCommand::Transport { cmd: TransportCmd::Select(sel), by } => {
            Some((sel.setlist_id.clone(), sel.index.expect("a select by index"), by.clone()))
        }
        _ => None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_old_setlist_without_item_ids_loads_with_i1_and_is_saved_with_them() {
    let dir = tempfile::tempdir().unwrap();
    LibraryStore::open(dir.path().join("library")).unwrap().save_song(&tiny_song("hymn"), None).unwrap();
    let row = |transition: &str| {
        json!({"song_id": "hymn", "count_in_bars": 1, "start_section": null, "transition": transition, "notes": ""})
    };
    // A file from before item ids: rows without an id.
    let old = json!({"schema": 1, "id": "sunday", "name": "Sunday", "items": [row("stop"), row("auto_next")]});
    let file = dir.path().join("library/setlists/sunday.json");
    std::fs::write(&file, serde_json::to_vec_pretty(&old).unwrap()).unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let r = eng.call(json!({"type": "setlist.get", "setlist_id": "sunday"})).await;
    let ids = |r: &Value| -> Vec<Value> {
        r["setlist"]["items"].as_array().unwrap().iter().map(|i| i["id"].clone()).collect()
    };
    assert_eq!(ids(&r), [json!("i1"), json!("i2")], "{r}");

    // The save answers with the list as saved, every id included, and the file on disk has them.
    let mut sent = old.clone();
    sent["name"] = json!("Sunday evening");
    let r = eng.call(json!({"type": "setlist.save", "setlist": sent})).await;
    assert_ok(&r);
    assert_eq!(ids(&r), [json!("i1"), json!("i2")], "{r}");
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("\"id\": \"i1\"") && text.contains("\"id\": \"i2\""), "{text}");
    assert!(text.contains("Sunday evening"), "{text}");

    // The `transport` push and the saved state name the item the same way.
    let info = TransportInfo {
        state: wl_core::types::TransportState::Playing,
        song_id: Some("hymn".into()),
        setlist_id: Some("sunday".into()),
        index: Some(1),
        item_id: Some("i2".into()),
        waiting: true,
        ..Default::default()
    };
    s.engine.set_transport(info.clone());
    s.engine.push_event(EngineEvent::Transport(info));
    let push = eng.next_type("transport").await;
    assert_eq!((push["index"].clone(), push["item_id"].clone()), (json!(1), json!("i2")), "{push}");
    let state = eng.fresh_state().await;
    assert_eq!(state["transport"]["item_id"], json!("i2"));
    // And a start that waits for its audio (CORE-API 11, 2026-11-30).
    assert_eq!((push["waiting"].clone(), state["transport"]["waiting"].clone()), (json!(true), json!(true)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_first_saved_setlist_is_selected_and_the_selection_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    LibraryStore::open(dir.path().join("library")).unwrap().save_song(&tiny_song("hymn"), None).unwrap();
    {
        let s = start(dir.path()).await;
        let mut eng = s.engineer().await;
        assert_ok(&eng.call(json!({"type": "setlist.save", "setlist": one_song_setlist("sunday")})).await);
        s.wait_sent(|c| select_of(c).is_some_and(|(id, index, _)| id == "sunday" && index == 0)).await;

        // With one selected, saving another changes nothing.
        s.engine.set_transport(TransportInfo { setlist_id: Some("sunday".into()), index: Some(0), ..Default::default() });
        assert_ok(&eng.call(json!({"type": "setlist.save", "setlist": one_song_setlist("evening")})).await);
        assert_eq!(s.engine.sent().iter().filter_map(select_of).count(), 1, "the selected setlist stays");

        // The engine moves to another one: that is what comes back.
        s.engine.push_event(EngineEvent::Transport(TransportInfo { setlist_id: Some("evening".into()), index: Some(0), ..Default::default() }));
        let t0 = Instant::now();
        while persist::load(dir.path()).unwrap().is_none_or(|st| st.setlist_id.as_deref() != Some("evening")) {
            assert!(t0.elapsed() < Duration::from_secs(3), "state.json was not written");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    let s = start(dir.path()).await;
    s.wait_sent(|c| select_of(c).is_some_and(|sel| sel == ("evening".into(), 0, "restore".into()))).await;
}

/// CORE-API 11, 2026-11-30: a setlist file that cannot be read is skipped with a warn that names it, the rest of
/// the library loads and the server starts; the same problem again is silent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_broken_setlist_file_is_skipped_with_a_warn_alert_and_the_rest_loads() {
    let dir = tempfile::tempdir().unwrap();
    LibraryStore::open(dir.path().join("library")).unwrap().save_song(&tiny_song("hymn"), None).unwrap();
    let good = dir.path().join("library/setlists/good.json");
    std::fs::write(&good, serde_json::to_vec_pretty(&one_song_setlist("good")).unwrap()).unwrap();
    std::fs::write(dir.path().join("library/setlists/bad.json"), "{ not json").unwrap();

    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let alert = eng.next_type("alert").await;
    assert_eq!(alert["level"], "warn", "{alert}");
    assert!(alert["text"].as_str().unwrap().contains("bad.json"), "{alert}");

    // The good setlist and the song are in the catalog, the broken file is not; `setlist.get` answers its error.
    let catalog = eng.fresh_state().await["catalog"].clone();
    let ids: Vec<&str> = catalog["setlists"].as_array().unwrap().iter().filter_map(|x| x["id"].as_str()).collect();
    assert_eq!(ids, ["good"], "{catalog}");
    let ids: Vec<&str> = catalog["songs"].as_array().unwrap().iter().filter_map(|x| x["id"].as_str()).collect();
    assert_eq!(ids, ["hymn"], "{catalog}");
    assert_eq!(code(&eng.call(json!({"type": "setlist.get", "setlist_id": "bad"})).await), "not_found");

    // A refresh with the file still broken does not repeat the alert.
    assert_ok(&eng.call(json!({"type": "setlist.save", "setlist": one_song_setlist("good")})).await);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!eng.seen.iter().any(|v| v["type"] == "alert"), "the same problem again: {:?}", eng.seen);
}

/// CORE-API 11, 2026-11-30: a song.json that cannot be read is skipped with a warn that names it, the rest of the
/// library loads and the server starts; `song.get` of the broken file answers its error as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_broken_song_json_is_skipped_with_a_warn_alert_and_the_rest_loads() {
    let dir = tempfile::tempdir().unwrap();
    LibraryStore::open(dir.path().join("library")).unwrap().save_song(&tiny_song("hymn"), None).unwrap();
    let bad = dir.path().join("library/songs/bad-song");
    std::fs::create_dir_all(&bad).unwrap();
    std::fs::write(bad.join("song.json"), "{ not json").unwrap();

    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let alert = eng.next_type("alert").await;
    assert_eq!(alert["level"], "warn", "{alert}");
    assert!(alert["text"].as_str().unwrap().contains("bad-song"), "{alert}");
    let catalog = eng.fresh_state().await["catalog"].clone();
    let ids: Vec<&str> = catalog["songs"].as_array().unwrap().iter().filter_map(|x| x["id"].as_str()).collect();
    assert_eq!(ids, ["hymn"], "{catalog}");
    assert_eq!(code(&eng.call(json!({"type": "song.get", "song_id": "bad-song"})).await), "not_found");
}

/// CORE-API 11, 2026-11-30: a song whose tempo map the rules refuse is skipped with a warn that names it; the rest
/// of the library loads and the server starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_song_with_a_refused_tempo_map_is_skipped_with_a_warn_alert_and_the_rest_loads() {
    let dir = tempfile::tempdir().unwrap();
    let lib = LibraryStore::open(dir.path().join("library")).unwrap();
    lib.save_song(&tiny_song("hymn"), None).unwrap();
    let mut refused = tiny_song("badmap");
    refused.tempo_map[0].bpm = 400.0; // outside 20..300 (SONG-PACKAGE 3): the timeline refuses it
    lib.save_song(&refused, None).unwrap();

    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let alert = eng.next_type("alert").await;
    assert_eq!(alert["level"], "warn", "{alert}");
    let text = alert["text"].as_str().unwrap();
    assert!(text.contains("badmap") && text.contains("tempo map refused"), "{alert}");
    let catalog = eng.fresh_state().await["catalog"].clone();
    let ids: Vec<&str> = catalog["songs"].as_array().unwrap().iter().filter_map(|x| x["id"].as_str()).collect();
    assert_eq!(ids, ["hymn"], "{catalog}");
}

/// CORE-API 11, 2026-11-30: a save over an unreadable setlist file first keeps the old one as `bad.bad`, and the
/// saved setlist works afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_save_over_a_broken_setlist_file_keeps_the_old_one_as_bad_and_works_afterwards() {
    let dir = tempfile::tempdir().unwrap();
    LibraryStore::open(dir.path().join("library")).unwrap().save_song(&tiny_song("hymn"), None).unwrap();
    std::fs::write(dir.path().join("library/setlists/bad.json"), "{ not json").unwrap();

    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "setlist.save", "setlist": one_song_setlist("bad")})).await);
    let kept = dir.path().join("library/setlists/bad.bad");
    assert_eq!(std::fs::read_to_string(&kept).unwrap(), "{ not json", "the old file is kept");
    let r = eng.call(json!({"type": "setlist.get", "setlist_id": "bad"})).await;
    assert_eq!(r["setlist"]["id"], "bad", "{r}");
}

/// CORE-API 11, 2026-11-30: a setlist file that is valid JSON but not a readable Setlist (an unknown transition) is
/// kept as `<id>.bad` before a save overwrites it, old bytes intact.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_save_over_a_setlist_file_with_an_unknown_transition_keeps_the_old_one_as_bad() {
    let dir = tempfile::tempdir().unwrap();
    LibraryStore::open(dir.path().join("library")).unwrap().save_song(&tiny_song("hymn"), None).unwrap();
    let old = r#"{"schema":1,"id":"bad","name":"x","items":[{"id":"","song_id":"hymn","count_in_bars":0,"start_section":null,"transition":"someday","notes":""}]}"#;
    std::fs::write(dir.path().join("library/setlists/bad.json"), old).unwrap();

    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "setlist.save", "setlist": one_song_setlist("bad")})).await);
    let kept = dir.path().join("library/setlists/bad.bad");
    assert_eq!(std::fs::read_to_string(&kept).unwrap(), old, "the old file is kept");
}

/// CORE-API 11, 2026-11-30: a file fixed on disk is back at the next refresh with no restart (every save refreshes
/// the catalog), and a file that breaks again after a fix warns the engineers once more.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fixed_setlist_file_comes_back_at_the_next_refresh_and_a_new_break_warns_again() {
    let dir = tempfile::tempdir().unwrap();
    let lib = LibraryStore::open(dir.path().join("library")).unwrap();
    lib.save_song(&tiny_song("hymn"), None).unwrap();
    let good = dir.path().join("library/setlists/good.json");
    std::fs::write(&good, serde_json::to_vec_pretty(&one_song_setlist("good")).unwrap()).unwrap();
    let bad = dir.path().join("library/setlists/bad.json");
    std::fs::write(&bad, "{ not json").unwrap();

    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let _ = eng.next_type("alert").await; // the startup warn
    fn ids(c: &Value) -> Vec<&str> {
        c["setlists"].as_array().unwrap().iter().filter_map(|x| x["id"].as_str()).collect()
    }
    assert!(!ids(&eng.fresh_state().await["catalog"]).contains(&"bad"), "skipped at start");

    // Fixed on disk: back at the next refresh, with no restart.
    std::fs::write(&bad, serde_json::to_vec_pretty(&one_song_setlist("bad")).unwrap()).unwrap();
    assert_ok(&eng.call(json!({"type": "setlist.save", "setlist": one_song_setlist("good")})).await);
    assert!(ids(&eng.fresh_state().await["catalog"]).contains(&"bad"), "back after the refresh");

    // Broken again: the engineers hear about it once more.
    std::fs::write(&bad, "{ still not json").unwrap();
    assert_ok(&eng.call(json!({"type": "setlist.save", "setlist": one_song_setlist("good")})).await);
    let alert = eng.next_type("alert").await;
    assert_eq!(alert["level"], "warn", "{alert}");
    assert!(alert["text"].as_str().unwrap().contains("bad.json"), "{alert}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_phones_meters_include_the_click_the_guide_the_effect_returns_and_a_groups_ears() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let ana = add(&mut eng, "Ana", "musician").await;
    let (mut phone, _) = s.phone(&ana).await;
    let others = [(Source::Click, Some(-12.0)), (Source::Fx(wl_core::types::FxKind::Reverb), Some(-30.0))].into_iter().collect();
    // CORE-API 11 (2026-11-30): a group is metered in the house (after its level and mute) and in the ears; a phone
    // is shown the ears, so a house level never moves a musician's meter.
    let groups = [("drums".to_string(), Some(-6.0))].into_iter().collect();
    let group_sources = [("drums".to_string(), Some(-3.0))].into_iter().collect();
    // The engineer's push also names each stem of the playing song, after its level (`tracks.set_stem`).
    let stems = [("kick".to_string(), Some(-9.0))].into_iter().collect();
    s.engine.push_event(EngineEvent::Meters(Meters { others, groups, group_sources, stems, ..Default::default() }));
    let m = phone.wait_for(|v| v["type"] == "meters" && v["sources"].get("click").is_some()).await;
    assert_eq!(m["sources"]["click"], json!(-12.0), "{m}");
    assert_eq!(m["sources"]["fx:reverb"], json!(-30.0), "{m}");
    assert_eq!(m["sources"]["grp:drums"], json!(-3.0), "a phone's group meter is the ears: {m}");
    // The desk's push carries both, the house and the ears.
    let m = eng.wait_for(|v| v["type"] == "meters" && v["group_sources"].get("drums").is_some()).await;
    assert_eq!(m["groups"]["drums"], json!(-6.0), "{m}");
    assert_eq!(m["group_sources"]["drums"], json!(-3.0), "{m}");
    assert_eq!(m["stems"]["kick"], json!(-9.0), "the desk's stem meters: {m}");
}

/// A folder with one 30 s mono stem at 44.1 kHz (the import has to resample it, which takes a while).
fn slow_import_folder(dir: &Path) -> PathBuf {
    let folder = dir.join("Slow Song 100bpm");
    std::fs::create_dir_all(&folder).unwrap();
    let spec = hound::WavSpec { channels: 1, sample_rate: 44_100, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut w = hound::WavWriter::create(folder.join("Drums.wav"), spec).unwrap();
    for i in 0..44_100 * 30 {
        w.write_sample(((i % 100) as i16 - 50) * 100).unwrap();
    }
    w.finalize().unwrap();
    folder
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_desk_socket_keeps_answering_pings_while_a_song_imports() {
    let dir = tempfile::tempdir().unwrap();
    let folder = slow_import_folder(dir.path());
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "settings.set", "import_roots": [dir.path().to_string_lossy()]})).await);
    eng.send(json!({"v": 1, "type": "song.import", "id": 900, "path": folder.to_string_lossy()})).await;
    eng.send(json!({"v": 1, "type": "ping", "t_client": 1})).await;
    // The pong comes while the import still runs; the import's reply comes later, on the same socket.
    let mut order = Vec::new();
    while order.len() < 2 {
        let v = eng.read().await.expect("the socket closed during the import");
        if v["type"] == "pong" {
            order.push("pong");
        } else if v["re"] == json!(900) {
            assert_eq!(v["type"], "ok", "{v}");
            assert_eq!(v["song"]["stems"][0]["role"], "drums", "{v}");
            order.push("import");
        }
    }
    assert_eq!(order, ["pong", "import"]);
    // A browser's clock has a fraction: that ping counts too (it used to be refused, and the socket dropped after 6 s).
    eng.send(json!({"v": 1, "type": "ping", "t_client": 1795746133401.7998_f64})).await;
    let pong = eng.next_type("pong").await;
    assert_eq!(pong["t_client"], json!(1795746133401.7998_f64), "{pong}");
    assert!(eng.seen.iter().all(|v| v["type"] != "error"), "{:?}", eng.seen);
    // A bad path inside a root still answers with its error, through the same side road.
    let bad = eng.call(json!({"type": "song.import", "path": dir.path().join("nothing-here").to_string_lossy()})).await;
    assert_eq!(code(&bad), "not_found", "{bad}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_desk_socket_keeps_answering_while_a_big_song_saves() {
    let dir = tempfile::tempdir().unwrap();
    // Many stems: the save moves every file and reads the catalog again, which takes a while.
    let names: Vec<String> = (1..=150).map(|i| format!("Drums {i}")).collect();
    let folder = song_folder(dir.path(), "Big Song 100bpm", &names.iter().map(String::as_str).collect::<Vec<_>>());
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "settings.set", "import_roots": [lossy(dir.path())]})).await);
    let imported = eng.call(json!({"type": "song.import", "path": lossy(&folder)})).await;
    assert_ok(&imported);
    eng.send(json!({"v": 1, "type": "song.save", "id": 901, "song": imported["song"]})).await;
    eng.send(json!({"v": 1, "type": "ping", "t_client": 1})).await;
    eng.send(json!({"v": 1, "type": "library.browse", "id": 902})).await;
    // The pong and the other command's reply come while the save still runs; the save's reply comes last.
    let mut order = Vec::new();
    while order.len() < 3 {
        let v = eng.read().await.expect("the socket closed during the save");
        if v["type"] == "pong" {
            order.push("pong");
        } else if v["re"] == json!(902) {
            assert_ok(&v);
            order.push("browse");
        } else if v["re"] == json!(901) {
            assert_ok(&v);
            order.push("save");
        }
    }
    assert_eq!(order.last(), Some(&"save"), "{order:?}");
    assert!(dir.path().join("library/songs/big-song/song.json").is_file());
}

#[tokio::test]
async fn saves_that_run_at_once_all_end_up_in_the_catalog() {
    // Saves run beside the socket (CORE-API 11), so several can finish together; each reads the catalog again, and the
    // last one installed must hold every saved song (one refresh at a time).
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "settings.set", "import_roots": [lossy(dir.path())]})).await);
    let mut drafts = Vec::new();
    for i in 1..=6 {
        let names: Vec<String> = (1..=20).map(|k| format!("Drums {k}")).collect();
        let folder = song_folder(dir.path(), &format!("Song {i} 100bpm"), &names.iter().map(String::as_str).collect::<Vec<_>>());
        let imported = eng.call(json!({"type": "song.import", "path": lossy(&folder)})).await;
        assert_ok(&imported);
        drafts.push(imported["song"].clone());
    }
    for (k, song) in drafts.iter().enumerate() {
        eng.send(json!({"v": 1, "type": "song.save", "id": 700 + k, "song": song})).await;
    }
    let mut replies = 0;
    while replies < drafts.len() {
        let v = eng.read().await.expect("the socket closed during the saves");
        if v["re"].as_i64().is_some_and(|re| (700..700 + drafts.len() as i64).contains(&re)) {
            assert_ok(&v);
            replies += 1;
        }
    }
    let state = eng.fresh_state().await;
    let ids: Vec<&str> = state["catalog"]["songs"].as_array().unwrap().iter().filter_map(|s| s["id"].as_str()).collect();
    for song in &drafts {
        assert!(ids.contains(&song["id"].as_str().unwrap()), "{} is missing from the catalog {ids:?}", song["id"]);
    }
}

/// Each file directly in `dir` with its creation time (a moved file keeps it, a copy gets a new one).
#[cfg(windows)]
fn born(dir: &Path) -> std::collections::BTreeMap<String, std::time::SystemTime> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            (e.file_name().to_string_lossy().into_owned(), e.metadata().unwrap().created().unwrap())
        })
        .collect()
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_save_moves_the_staged_stems_and_leaves_no_copy() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempfile::tempdir().unwrap();
    let folder = song_folder(dir.path(), "Move Song 100bpm", &["Bass", "Drums"]);
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "settings.set", "import_roots": [lossy(dir.path())]})).await);
    let imported = eng.call(json!({"type": "song.import", "path": lossy(&folder)})).await;
    assert_ok(&imported);
    let staged = dir.path().join("library/drafts/move-song/stems");
    let song_stems = dir.path().join("library/songs/move-song/stems");
    let before = born(&staged);
    assert_eq!(before.len(), 2, "{before:?}");

    // Another program holds a staged stem open (no delete sharing): it cannot be moved, so the save fails and
    // copies nothing; the draft keeps its stems.
    let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(staged.join("Bass.wav")).unwrap();
    let r = eng.call(json!({"type": "song.save", "song": imported["song"]})).await;
    assert_eq!(r["type"], "error", "{r}");
    assert!(!song_stems.exists() || born(&song_stems).is_empty(), "a copy was left behind: {:?}", born(&song_stems));
    assert_eq!(born(&staged), before);
    drop(held);

    // Released: the save moves the same files (their creation times are kept) and the draft folder is gone.
    assert_ok(&eng.call(json!({"type": "song.save", "song": imported["song"]})).await);
    assert_eq!(born(&song_stems), before);
    assert!(!dir.path().join("library/drafts/move-song").exists());
}

/// Each file of `dir`: its name, when it was made and how big it is (a stem file that was rewritten shows up).
fn birth_and_size(dir: &Path) -> std::collections::BTreeMap<String, (std::time::SystemTime, u64)> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            (e.file_name().to_string_lossy().into_owned(), (e.metadata().unwrap().created().unwrap(), e.metadata().unwrap().len()))
        })
        .collect()
}

/// A folder `name` under `parent` with two short 48 kHz stems.
fn song_folder(parent: &Path, name: &str, stems: &[&str]) -> PathBuf {
    let folder = parent.join(name);
    std::fs::create_dir_all(&folder).unwrap();
    let spec = hound::WavSpec { channels: 1, sample_rate: 48_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    for stem in stems {
        let mut w = hound::WavWriter::create(folder.join(format!("{stem}.wav")), spec).unwrap();
        for i in 0..4_800 {
            w.write_sample(((i % 100) as i16 - 50) * 100).unwrap();
        }
        w.finalize().unwrap();
    }
    folder
}

fn lossy(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// A canonical path as the server shows it: without Windows' `\\?\` prefix.
fn shown(p: &Path) -> String {
    lossy(p).trim_start_matches(r"\\?\").to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_only_reads_inside_the_import_roots() {
    let dir = tempfile::tempdir().unwrap();
    let folder = song_folder(dir.path(), "Outside Song 100bpm", &["Drums", "Bass"]);
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let r = eng.call(json!({"type": "song.import", "path": lossy(&folder)})).await;
    assert_eq!(code(&r), "not_allowed", "{r}");
    // A path that climbs out of a root is the same.
    let library = dir.path().join("library");
    let r = eng.call(json!({"type": "song.import", "path": format!("{}/../Outside Song 100bpm", lossy(&library))})).await;
    assert_eq!(code(&r), "not_allowed", "{r}");

    let r = eng.call(json!({"type": "settings.set", "import_roots": ["relative/folder"]})).await;
    assert_eq!(code(&r), "bad_message", "{r}");
    let r = eng.call(json!({"type": "settings.set", "import_roots": [lossy(&dir.path().join("nothing"))]})).await;
    assert_eq!(code(&r), "not_found", "{r}");
    // A root typed with forward slashes and a ".." is saved in canonical form, as the folder browser shows paths.
    let typed = format!("{}/library/..", lossy(dir.path()).replace('\\', "/"));
    assert_ok(&eng.call(json!({"type": "settings.set", "import_roots": [typed]})).await);
    let root = shown(&std::fs::canonicalize(dir.path()).unwrap());
    assert_eq!(eng.fresh_state().await["import_roots"], json!([root, lossy(&library)]));
    let r = eng.call(json!({"type": "library.browse"})).await;
    assert_eq!(r["entries"][0]["path"], json!(root), "{r}");
    let r = eng.call(json!({"type": "library.browse", "path": root})).await;
    assert_eq!(r["path"], json!(root), "{r}");
    let paths: Vec<&str> = r["entries"].as_array().unwrap().iter().map(|e| e["path"].as_str().unwrap()).collect();
    assert!(!paths.is_empty() && paths.iter().all(|p| p.starts_with(&root)), "{r}");
    let r = eng.call(json!({"type": "song.import", "path": lossy(&folder)})).await;
    assert_ok(&r);
    assert_eq!(r["song"]["id"], "outside-song");
    assert!(r.get("updates").is_none(), "{r}");
    // The song remembers its folder as a plain path the desk can show (no Windows `\\?\` prefix).
    assert!(!r["song"]["source"]["from"].as_str().unwrap().starts_with(r"\\?\"), "{r}");
    let r = eng.call(json!({"type": "song.import", "path": lossy(&dir.path().join("nothing"))})).await;
    assert_eq!(code(&r), "not_found", "{r}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn library_browse_lists_roots_then_folders_and_zips_with_stem_counts() {
    let dir = tempfile::tempdir().unwrap();
    let music = dir.path().join("music");
    song_folder(&music, "Alpha Song", &["Drums", "Bass"]);
    std::fs::create_dir_all(music.join("zeta")).unwrap();
    std::fs::create_dir_all(music.join(".hidden")).unwrap();
    std::fs::write(music.join("beta.ZIP"), b"not opened").unwrap();
    std::fs::write(music.join("notes.txt"), b"x").unwrap();
    std::fs::create_dir_all(dir.path().join("library").join("extra")).unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "settings.set", "import_roots": [lossy(&music)]})).await);

    let r = eng.call(json!({"type": "library.browse"})).await;
    assert_ok(&r);
    assert_eq!((&r["path"], &r["parent"]), (&Value::Null, &Value::Null), "{r}");
    let names: Vec<&str> = r["entries"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["music", "library"], "{r}");
    assert_eq!(r["entries"][0]["path"], json!(lossy(&music)));

    let r = eng.call(json!({"type": "library.browse", "path": lossy(&music)})).await;
    assert_ok(&r);
    assert!(r["path"].as_str().unwrap().ends_with("music") && r["parent"].is_null(), "{r}");
    let list: Vec<(&str, &str, u64)> =
        r["entries"].as_array().unwrap().iter().map(|e| (e["name"].as_str().unwrap(), e["kind"].as_str().unwrap(), e["stems"].as_u64().unwrap())).collect();
    assert_eq!(list, [("Alpha Song", "folder", 2), ("beta.ZIP", "zip", 0), ("zeta", "folder", 0)], "{r}");
    assert!(!r.to_string().contains("\\\\?\\"), "{r}");

    let shown = r["path"].as_str().unwrap().to_string();
    let inner = r["entries"][0]["path"].as_str().unwrap().to_string();
    let r = eng.call(json!({"type": "library.browse", "path": inner})).await;
    assert_eq!(r["parent"], json!(shown), "{r}");

    // The library folder lists without its own songs, setlists and drafts folders.
    let r = eng.call(json!({"type": "library.browse", "path": lossy(&dir.path().join("library"))})).await;
    let names: Vec<&str> = r["entries"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["extra"], "{r}");

    for bad in [lossy(dir.path()), format!("{}/../library/..", lossy(&music))] {
        let r = eng.call(json!({"type": "library.browse", "path": bad})).await;
        assert_eq!(code(&r), "not_allowed", "{bad}: {r}");
    }
    let r = eng.call(json!({"type": "library.browse", "path": lossy(&music.join("missing"))})).await;
    assert_eq!(code(&r), "not_found", "{r}");
    let r = eng.call(json!({"type": "library.browse", "path": lossy(&music.join("notes.txt"))})).await;
    assert_eq!(code(&r), "not_found", "{r}");

    let ana = add(&mut eng, "Ana", "musician").await;
    let (mut phone, _) = s.phone(&ana).await;
    for msg in [json!({"type": "library.browse"}), json!({"type": "song.delete", "song_id": "hymn"})] {
        let r = phone.call(msg).await;
        assert_eq!(code(&r), "not_allowed", "{r}");
    }
}

/// A ZIP (stored, no compression) of the files directly in `folder`; the reader checks each file's CRC-32.
fn stored_zip(folder: &Path, zip: &Path) {
    fn crc32(data: &[u8]) -> u32 {
        let mut c = !0u32;
        for &b in data {
            c ^= u32::from(b);
            for _ in 0..8 {
                c = if c & 1 == 1 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
            }
        }
        !c
    }
    let (mut out, mut central, mut count) = (Vec::new(), Vec::new(), 0u16);
    for item in std::fs::read_dir(folder).unwrap() {
        let path = item.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let data = std::fs::read(&path).unwrap();
        let (size, offset, name_len) = ((data.len() as u32).to_le_bytes(), (out.len() as u32).to_le_bytes(), (name.len() as u16).to_le_bytes());
        // Version 2.0; no flags, stored, 00:00; 1980-01-01; CRC; both sizes; name length; no extra field.
        let common = [&20u16.to_le_bytes()[..], &[0; 6], &0x21u16.to_le_bytes(), &crc32(&data).to_le_bytes(), &size, &size, &name_len, &[0; 2]].concat();
        out.extend([&0x0403_4b50u32.to_le_bytes()[..], &common, name.as_bytes(), &data].concat());
        // Made by 2.0; then no comment, disk 0, no attributes; where the local header starts.
        central.extend([&0x0201_4b50u32.to_le_bytes()[..], &20u16.to_le_bytes(), &common, &[0; 10], &offset, name.as_bytes()].concat());
        count += 1;
    }
    let (start, len, count) = ((out.len() as u32).to_le_bytes(), (central.len() as u32).to_le_bytes(), count.to_le_bytes());
    out.extend(central);
    // The end record: disk 0 of 0, the entry counts, the directory's size and start, no comment.
    out.extend([&0x0605_4b50u32.to_le_bytes()[..], &[0; 4], &count, &count, &len, &start, &[0; 2]].concat());
    std::fs::write(zip, out).unwrap();
}

/// `(name, song_id)` of each entry `library.browse` lists (`path` null: the roots); a missing field shows as "missing".
async fn browse_marks(eng: &mut Client, path: Value) -> Vec<(String, Value)> {
    let r = eng.call(json!({"type": "library.browse", "path": path})).await;
    assert_ok(&r);
    let entries = r["entries"].as_array().unwrap().iter();
    entries.map(|e| (e["name"].as_str().unwrap().to_string(), e.get("song_id").cloned().unwrap_or(json!("missing")))).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn library_browse_marks_each_folder_or_zip_with_the_saved_song_imported_from_it() {
    let dir = tempfile::tempdir().unwrap();
    let music = dir.path().join("music");
    let kept = song_folder(&music, "Kept Song", &["Drums", "Bass"]);
    song_folder(&music, "Other Song", &["Drums"]);
    let slashed = song_folder(&music, "Slash Song", &["Drums"]);
    let zipped = song_folder(dir.path(), "Zip Song", &["Drums", "Bass"]);
    stored_zip(&zipped, &music.join("Zip Song.zip"));
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "settings.set", "import_roots": [lossy(&music)]})).await);
    let at = json!(lossy(&music));
    let row = |name: &str, id: Value| (name.to_string(), id);

    assert_eq!(browse_marks(&mut eng, Value::Null).await, [row("music", Value::Null), row("library", Value::Null)]);
    // Imported but not saved yet: a draft is not in the library.
    let imported = eng.call(json!({"type": "song.import", "path": lossy(&kept)})).await;
    assert_ok(&imported);
    let unmarked = [row("Kept Song", Value::Null), row("Other Song", Value::Null), row("Slash Song", Value::Null), row("Zip Song.zip", Value::Null)];
    assert_eq!(browse_marks(&mut eng, at.clone()).await, unmarked);
    assert_ok(&eng.call(json!({"type": "song.save", "song": imported["song"]})).await);
    let kept_id = imported["song"]["id"].clone();

    // A path written with forward slashes (in the request and in the saved `source.from`) is the same folder.
    let typed = lossy(&slashed).replace('\\', "/");
    let slash = eng.call(json!({"type": "song.import", "path": typed})).await;
    assert_ok(&slash);
    let mut song = slash["song"].clone();
    song["source"]["from"] = json!(typed);
    assert_ok(&eng.call(json!({"type": "song.save", "song": song})).await);

    let zip = eng.call(json!({"type": "song.import", "path": lossy(&music.join("Zip Song.zip"))})).await;
    assert_ok(&zip);
    assert_ok(&eng.call(json!({"type": "song.save", "song": zip["song"]})).await);

    let (slash_id, zip_id) = (slash["song"]["id"].clone(), zip["song"]["id"].clone());
    assert_eq!(
        browse_marks(&mut eng, at.clone()).await,
        [row("Kept Song", kept_id.clone()), row("Other Song", Value::Null), row("Slash Song", slash_id.clone()), row("Zip Song.zip", zip_id.clone())]
    );

    assert_ok(&eng.call(json!({"type": "song.delete", "song_id": kept_id})).await);
    assert_eq!(
        browse_marks(&mut eng, at).await,
        [row("Kept Song", Value::Null), row("Other Song", Value::Null), row("Slash Song", slash_id), row("Zip Song.zip", zip_id)]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_import_pushes_rising_progress_ending_in_done_before_the_reply() {
    let dir = tempfile::tempdir().unwrap();
    let folder = song_folder(dir.path(), "Push Song 100bpm", &["Drums", "Bass", "Keys"]);
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "settings.set", "import_roots": [lossy(dir.path())]})).await);
    assert_ok(&eng.call(json!({"type": "song.import", "path": lossy(&folder)})).await);
    let pushes: Vec<&Value> = eng.seen.iter().filter(|v| v["type"] == "import").collect();
    assert!(pushes.len() >= 5, "{pushes:?}");
    let first = pushes[0];
    assert_eq!((&first["state"], &first["stem"], &first["total"], &first["percent"]), (&json!("running"), &Value::Null, &json!(3), &json!(0)), "{first}");
    let percents: Vec<u64> = pushes.iter().map(|p| p["percent"].as_u64().unwrap()).collect();
    assert!(percents.windows(2).all(|w| w[0] <= w[1]), "{percents:?}");
    assert!(pushes.iter().any(|p| p["stem"] == "Bass" && p["index"] == 1), "{pushes:?}");
    let last = pushes.last().unwrap();
    assert_eq!((&last["state"], &last["percent"], &last["stem"], &last["path"]), (&json!("done"), &json!(100), &Value::Null, &json!(lossy(&folder))), "{last}");
    assert_eq!(pushes.iter().filter(|p| p["state"] != "running").count(), 1);

    // A long stem: its percent moves while it is converted, at most about 4 pushes a second.
    let long = dir.path().join("Long Song 100bpm");
    std::fs::create_dir_all(&long).unwrap();
    let spec = hound::WavSpec { channels: 2, sample_rate: 44_100, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut w = hound::WavWriter::create(long.join("Keys.wav"), spec).unwrap();
    for i in 0..44_100 * 2 * 20 {
        w.write_sample(((i % 100) as i16 - 50) * 100).unwrap();
    }
    w.finalize().unwrap();
    eng.seen.clear();
    let began = Instant::now();
    assert_ok(&eng.call(json!({"type": "song.import", "path": lossy(&long)})).await);
    let secs = began.elapsed().as_secs_f64();
    let pushes: Vec<&Value> = eng.seen.iter().filter(|v| v["type"] == "import").collect();
    let percents: Vec<u64> = pushes.iter().map(|p| p["percent"].as_u64().unwrap()).collect();
    assert!(percents.windows(2).all(|w| w[0] <= w[1]), "{percents:?}");
    assert!(pushes.iter().any(|p| p["stem"] == "Keys" && p["percent"].as_u64().is_some_and(|x| x > 0 && x < 90)), "{pushes:?}");
    // The first push, the stem start, the padding step and done always go; the others at most 4 a second.
    assert!(pushes.len() as f64 <= 4.0 + 4.0 * secs + 1.0, "{} pushes in {secs:.2} s: {percents:?}", pushes.len());

    // A failed import ends with a failed push.
    let empty = dir.path().join("Empty Song");
    std::fs::create_dir_all(&empty).unwrap();
    eng.seen.clear();
    let r = eng.call(json!({"type": "song.import", "path": lossy(&empty)})).await;
    assert_eq!(code(&r), "not_found", "{r}");
    assert!(eng.seen.iter().any(|v| v["type"] == "import" && v["state"] == "failed"), "{:?}", eng.seen);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn importing_the_same_folder_again_updates_the_saved_song() {
    let dir = tempfile::tempdir().unwrap();
    let folder = song_folder(dir.path(), "Redo Song 100bpm", &["Drums", "Bass"]);
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "settings.set", "import_roots": [lossy(dir.path())]})).await);
    let first = eng.call(json!({"type": "song.import", "path": lossy(&folder)})).await;
    assert_ok(&first);
    let mut song = first["song"].clone();
    song["title"] = json!("Renamed");
    assert_ok(&eng.call(json!({"type": "song.save", "song": song})).await);

    std::fs::remove_file(folder.join("Bass.wav")).unwrap();
    let again = eng.call(json!({"type": "song.import", "path": lossy(&folder)})).await;
    assert_ok(&again);
    assert_eq!((&again["song"]["id"], &again["updates"], &again["song"]["title"]), (&first["song"]["id"], &json!(true), &json!("Renamed")), "{again}");

    // The song is playing: the replacement waits.
    s.engine.set_transport(TransportInfo { state: wl_core::types::TransportState::Playing, song_id: Some("redo-song".into()), ..Default::default() });
    let r = eng.call(json!({"type": "song.save", "song": again["song"]})).await;
    assert_eq!(code(&r), "busy", "{r}");
    s.engine.set_transport(TransportInfo::default());
    assert_ok(&eng.call(json!({"type": "song.save", "song": again["song"]})).await);
    let catalog = eng.fresh_state().await["catalog"].clone();
    let ones: Vec<&Value> = catalog["songs"].as_array().unwrap().iter().filter(|c| c["id"] == "redo-song").collect();
    assert_eq!(ones.len(), 1, "{catalog}");
    let stems = dir.path().join("library/songs/redo-song/stems");
    let files: Vec<String> = std::fs::read_dir(stems).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(files, ["Drums.wav"], "the stem the folder no longer has is gone");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn song_delete_leaves_unloaded_setlists_and_refuses_a_song_in_use() {
    let dir = tempfile::tempdir().unwrap();
    let store = LibraryStore::open(dir.path().join("library")).unwrap();
    for id in ["hymn", "anthem"] {
        store.save_song(&tiny_song(id), None).unwrap();
    }
    let item = |id: &str| json!({"song_id": id, "count_in_bars": 1, "start_section": null, "transition": "stop", "notes": ""});
    let list = |id: &str, songs: &[&str]| json!({"schema": 1, "id": id, "name": id, "items": songs.iter().map(|s| item(s)).collect::<Vec<_>>()});
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    for sl in [list("sunday", &["hymn"]), list("evening", &["anthem"]), list("mixed", &["hymn", "anthem"])] {
        assert_ok(&eng.call(json!({"type": "setlist.save", "setlist": sl})).await);
    }
    s.engine.set_transport(TransportInfo { setlist_id: Some("sunday".into()), index: Some(0), ..Default::default() });

    let r = eng.call(json!({"type": "song.delete", "song_id": "hymn"})).await;
    assert_eq!(code(&r), "busy", "{r}");
    let text = r["message"].as_str().unwrap();
    assert!(text.contains("hymn") && text.contains("sunday") && text.contains("loaded setlist"), "{text}");
    s.engine.set_transport(TransportInfo {
        state: wl_core::types::TransportState::Playing,
        song_id: Some("anthem".into()),
        setlist_id: Some("sunday".into()),
        index: Some(0),
        ..Default::default()
    });
    let r = eng.call(json!({"type": "song.delete", "song_id": "anthem"})).await;
    assert_eq!(code(&r), "busy", "{r}");
    assert!(r["message"].as_str().unwrap().contains("playing"), "{r}");
    let r = eng.call(json!({"type": "song.delete", "song_id": "nope"})).await;
    assert_eq!(code(&r), "not_found", "{r}");

    s.engine.set_transport(TransportInfo { setlist_id: Some("sunday".into()), index: Some(0), ..Default::default() });
    let r = eng.call(json!({"type": "song.delete", "song_id": "anthem"})).await;
    assert_ok(&r);
    let mut names: Vec<String> = r["setlists"].as_array().unwrap().iter().map(|n| n.as_str().unwrap().to_string()).collect();
    names.sort();
    assert_eq!(names, ["evening", "mixed"], "{r}");
    let catalog = eng.fresh_state().await["catalog"].clone();
    let ids: Vec<&str> = catalog["songs"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["hymn"], "{catalog}");
    let mixed = eng.call(json!({"type": "setlist.get", "setlist_id": "mixed"})).await;
    assert_eq!(mixed["setlist"]["items"].as_array().unwrap().len(), 1, "{mixed}");
    assert!(!dir.path().join("library/songs/anthem").exists());
    assert_eq!(code(&eng.call(json!({"type": "song.get", "song_id": "anthem"})).await), "not_found");

    // An unsaved draft goes with its staged stems.
    let folder = song_folder(dir.path(), "Draft Song", &["Drums"]);
    assert_ok(&eng.call(json!({"type": "settings.set", "import_roots": [lossy(dir.path())]})).await);
    assert_ok(&eng.call(json!({"type": "song.import", "path": lossy(&folder)})).await);
    assert!(dir.path().join("library/drafts/draft-song/stems").exists());
    let r = eng.call(json!({"type": "song.delete", "song_id": "draft-song"})).await;
    assert_ok(&r);
    assert_eq!(r["setlists"], json!([]));
    assert!(!dir.path().join("library/drafts/draft-song").exists());
}

/// A folder `name` under `parent` with one 48 kHz mono stem per (name, level, loud frames): the first `frames`
/// samples alternate between `level` and `-level`, the rest are silent (0 = a silent stem).
fn level_folder(parent: &Path, name: &str, stems: &[(&str, f64, u32)]) -> PathBuf {
    let folder = parent.join(name);
    std::fs::create_dir_all(&folder).unwrap();
    let spec = hound::WavSpec { channels: 1, sample_rate: 48_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    for (stem, level, loud) in stems {
        let mut w = hound::WavWriter::create(folder.join(format!("{stem}.wav")), spec).unwrap();
        for i in 0..4_800u32 {
            let v = if i < *loud { (*level * 32_000.0) as i16 } else { 0 };
            w.write_sample(if i % 2 == 0 { v } else { -v }).unwrap();
        }
        w.finalize().unwrap();
    }
    folder
}

/// Imports and saves `folder`; the reply to `song.save`.
async fn save_folder(eng: &mut Client, folder: &Path) -> Value {
    let imported = eng.call(json!({"type": "song.import", "path": lossy(folder)})).await;
    assert_ok(&imported);
    let saved = eng.call(json!({"type": "song.save", "song": imported["song"]})).await;
    assert_ok(&saved);
    saved
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn song_waveform_gives_the_loudest_peak_of_every_slice_and_keeps_it_in_the_song_folder() {
    let dir = tempfile::tempdir().unwrap();
    // Silence, then a loud bass over the song's first half.
    let folder = level_folder(dir.path(), "Wave Song 100bpm", &[("Drums", 0.0, 4_800), ("Bass", 0.9, 2_400)]);
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "settings.set", "import_roots": [lossy(dir.path())]})).await);
    save_folder(&mut eng, &folder).await;

    let r = eng.call(json!({"type": "song.waveform", "song_id": "wave-song"})).await;
    assert_ok(&r);
    let w = &r["waveform"];
    assert_eq!((w["length_samples"].as_u64(), w["bins"].as_u64()), (Some(4_800), Some(1_000)), "{r}");
    let peaks: Vec<u64> = w["peaks"].as_array().unwrap().iter().map(|p| p.as_u64().unwrap()).collect();
    assert_eq!(peaks.len(), 1_000);
    assert!(peaks.iter().all(|p| *p <= 255), "{peaks:?}");
    // The loud bass lifts every slice it plays in (0.9 -> about 224); the silent drums leave the second half at zero.
    assert!(peaks[..500].iter().all(|p| *p >= 200), "{:?}", &peaks[..8]);
    assert!(peaks[500..].iter().all(|p| *p == 0), "{:?}", &peaks[995..]);

    // The second request is answered by the file the first one left in the song folder.
    let file = dir.path().join("library/songs/wave-song/waveform.json");
    assert!(file.is_file());
    std::fs::write(&file, r#"{"length_samples":4800,"bins":1000,"peaks":[7]}"#).unwrap();
    let r = eng.call(json!({"type": "song.waveform", "song_id": "wave-song"})).await;
    assert_ok(&r);
    assert_eq!(r["waveform"]["peaks"], json!([7]), "{r}");
}

/// Puts a silent mono stem of `frames` frames in the place of the saved song's `Bass.wav` (about 1.5 s of work in a
/// debug build at 14 million frames) and takes its stored waveform away.
async fn long_bass(dir: &Path, id: &str, frames: u32) {
    let song = dir.join("library/songs").join(id);
    // The save works the waveform out beside the sockets: it is done first.
    let t0 = Instant::now();
    while !song.join("waveform.json").is_file() && t0.elapsed() < Duration::from_secs(2) {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let data = frames * 4;
    let mut head = b"RIFF".to_vec();
    head.extend_from_slice(&(36 + data).to_le_bytes());
    head.extend_from_slice(b"WAVEfmt ");
    for x in [16u32, 0x0001_0003, 48_000, 48_000 * 4, 0x0020_0004] {
        head.extend_from_slice(&x.to_le_bytes()); // float32, 1 channel
    }
    head.extend_from_slice(b"data");
    head.extend_from_slice(&data.to_le_bytes());
    let wav = std::fs::File::create(song.join("stems/Bass.wav")).unwrap();
    (&wav).write_all(&head).unwrap();
    wav.set_len(44 + data as u64).unwrap();
    let _ = std::fs::remove_file(song.join("waveform.json"));
}

/// A server with the song "long-song" (its one stem `Bass.wav`, loud), saved.
async fn server_with_long_song(dir: &Path) -> (Server, Client, PathBuf) {
    let folder = level_folder(dir, "Long Song 100bpm", &[("Bass", 0.9, 4_800)]);
    let s = start(dir).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "settings.set", "import_roots": [lossy(dir)]})).await);
    save_folder(&mut eng, &folder).await;
    (s, eng, folder)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_saved_songs_waveform_is_worked_out_before_anyone_asks() {
    let dir = tempfile::tempdir().unwrap();
    let (_s, _eng, _) = server_with_long_song(dir.path()).await;
    let t0 = Instant::now();
    while !dir.path().join("library/songs/long-song/waveform.json").is_file() {
        assert!(t0.elapsed() < WAIT, "no waveform.json after the save");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_phones_socket_keeps_answering_while_a_waveform_is_worked_out() {
    let dir = tempfile::tempdir().unwrap();
    let (s, mut eng, _) = server_with_long_song(dir.path()).await;
    let bob = add(&mut eng, "Bob", "musician").await;
    let (mut phone, _) = s.phone(&bob).await;
    long_bass(dir.path(), "long-song", 14_000_000).await;
    // Nine at once: what one phone may have worked out beside its socket has an end.
    for id in 901..=909 {
        phone.send(json!({"v": 1, "type": "song.waveform", "id": id, "song_id": "long-song"})).await;
    }
    phone.send(json!({"v": 1, "type": "ping", "t_client": 1})).await;
    let mut order = Vec::new();
    while order.len() < 10 {
        let v = phone.read().await.expect("the phone's socket closed");
        if v["type"] == "pong" {
            order.push("pong".to_string());
        } else if v["re"].as_i64().is_some_and(|re| (901..=909).contains(&re)) {
            order.push(v["code"].as_str().unwrap_or("ok").to_string());
        }
    }
    let first_ok = order.iter().position(|x| x == "ok").expect("a waveform");
    assert!(order[..first_ok].contains(&"pong".to_string()), "the pong comes while it is worked out: {order:?}");
    assert_eq!(order.iter().filter(|x| *x == "ok").count(), 8, "{order:?}");
    assert_eq!(order.iter().filter(|x| *x == "busy").count(), 1, "{order:?}");
    let state = eng.fresh_state().await;
    let joined = state["musicians"].as_array().unwrap().iter().find(|m| m["id"] == json!(bob)).unwrap()["joined"].clone();
    assert_eq!(joined, json!(true), "the phone kept its seat");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_computation_answers_every_phone_that_asks_for_the_same_waveform() {
    let dir = tempfile::tempdir().unwrap();
    let (s, mut eng, _) = server_with_long_song(dir.path()).await;
    let bob = add(&mut eng, "Bob", "musician").await;
    let (mut phone, _) = s.phone(&bob).await;
    long_bass(dir.path(), "long-song", 14_000_000).await;
    phone.send(json!({"v": 1, "type": "song.waveform", "id": 901, "song_id": "long-song"})).await;
    // It reads the stem now; a second computation would not find it any more.
    tokio::time::sleep(Duration::from_millis(400)).await;
    let stem = dir.path().join("library/songs/long-song/stems/Bass.wav");
    std::fs::rename(&stem, stem.with_extension("moved")).unwrap();
    let r = eng.call(json!({"type": "song.waveform", "song_id": "long-song"})).await;
    assert_ok(&r);
    assert_ok(&phone.wait_for(|v| v["re"] == json!(901)).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waveform_of_the_old_take_is_never_kept_after_a_reimport() {
    let dir = tempfile::tempdir().unwrap();
    let (s, mut eng, folder) = server_with_long_song(dir.path()).await;
    let bob = add(&mut eng, "Bob", "musician").await;
    let (mut phone, _) = s.phone(&bob).await;
    // The old take is silent and long, the folder's is loud and short.
    long_bass(dir.path(), "long-song", 14_000_000).await;
    phone.send(json!({"v": 1, "type": "song.waveform", "id": 901, "song_id": "long-song"})).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    save_folder(&mut eng, &folder).await;
    for v in [eng.call(json!({"type": "song.waveform", "song_id": "long-song"})).await, phone.wait_for(|v| v["re"] == json!(901)).await] {
        assert_ok(&v);
        assert!(v["waveform"]["peaks"].as_array().unwrap().iter().all(|p| p.as_u64().unwrap() > 200), "the new take's: {v}");
    }
    let kept = std::fs::read_to_string(dir.path().join("library/songs/long-song/waveform.json")).unwrap();
    let kept: Value = serde_json::from_str(&kept).unwrap();
    assert!(kept["peaks"].as_array().unwrap().iter().all(|p| p.as_u64().unwrap() > 200), "{kept}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_song_deleted_while_its_waveform_is_worked_out_stays_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let (s, mut eng, _) = server_with_long_song(dir.path()).await;
    let bob = add(&mut eng, "Bob", "musician").await;
    let (mut phone, _) = s.phone(&bob).await;
    long_bass(dir.path(), "long-song", 14_000_000).await;
    phone.send(json!({"v": 1, "type": "song.waveform", "id": 901, "song_id": "long-song"})).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_ok(&eng.call(json!({"type": "song.delete", "song_id": "long-song"})).await);
    assert_eq!(phone.wait_for(|v| v["re"] == json!(901)).await["type"], "error");
    assert!(!dir.path().join("library/songs/long-song").exists(), "nothing of the song is left or comes back");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn click_and_guide_stems_stay_out_of_the_waveform() {
    let dir = tempfile::tempdir().unwrap();
    let folder = level_folder(dir.path(), "Click Song 100bpm", &[("Click", 0.9, 4_800), ("Guide", 0.9, 4_800)]);
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "settings.set", "import_roots": [lossy(dir.path())]})).await);
    save_folder(&mut eng, &folder).await;
    let r = eng.call(json!({"type": "song.waveform", "song_id": "click-song"})).await;
    assert_ok(&r);
    let peaks: Vec<u64> = r["waveform"]["peaks"].as_array().unwrap().iter().map(|p| p.as_u64().unwrap()).collect();
    assert_eq!(peaks.len(), 1_000);
    assert!(peaks.iter().all(|p| *p == 0), "click and guide only: {peaks:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn seek_needs_the_leader_role_and_an_unknown_song_is_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "pins.set", "leader_pin": "482913"})).await);
    let ana = add(&mut eng, "Ana", "leader").await;
    let bob = add(&mut eng, "Bob", "musician").await;
    let r = eng.call(json!({"type": "song.waveform", "song_id": "no-such-song"})).await;
    assert_eq!(code(&r), "not_found", "{r}");

    let (mut leader, _) = s.phone(&ana).await;
    // The leader role comes with the leader PIN; a waveform read no longer needs it (CORE-API 11, 2026-11-27).
    let r = leader.call(json!({"type": "song.waveform", "song_id": "no-such-song"})).await;
    assert_eq!(code(&r), "not_found", "{r}");
    assert_ok(&leader.call(json!({"type": "pin", "role": "leader", "pin": "482913"})).await);
    let r = leader.call(json!({"type": "song.waveform", "song_id": "no-such-song"})).await;
    assert_eq!(code(&r), "not_found", "the leader gets through to the song lookup: {r}");
    assert_ok(&leader.call(json!({"type": "transport.seek", "position": 480_000})).await);
    assert!(
        s.transports()
            .iter()
            .any(|(cmd, by)| matches!(cmd, TransportCmd::Seek(p) if p.position == Some(480_000))
                && by == "Ana (leader)"),
        "the seek reaches the engine"
    );

    let (mut musician, _) = s.phone(&bob).await;
    let r = musician.call(json!({"type": "song.waveform", "song_id": "no-such-song"})).await;
    assert_eq!(code(&r), "not_found", "a joined phone reads the waveform: {r}");
    let r = musician.call(json!({"type": "transport.seek", "position": 0})).await;
    assert_eq!(code(&r), "not_allowed", "{r}");
}

/// The strip on every phone (CORE-API 11, 2026-11-27): a joined plain musician reads a song's waveform; a socket
/// that only said hello does not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_joined_phone_may_read_the_waveform() {
    let dir = tempfile::tempdir().unwrap();
    let folder = level_folder(dir.path(), "Phone Song 100bpm", &[("Bass", 0.9, 4_800)]);
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "settings.set", "import_roots": [lossy(dir.path())]})).await);
    save_folder(&mut eng, &folder).await;
    let bob = add(&mut eng, "Bob", "musician").await;

    let (mut musician, _) = s.phone(&bob).await;
    let r = musician.call(json!({"type": "song.waveform", "song_id": "phone-song"})).await;
    assert_ok(&r);
    assert_eq!(r["waveform"]["bins"], json!(1_000), "{r}");

    let mut guest = s.client(None).await;
    guest.hello(None).await;
    let r = guest.call(json!({"type": "song.waveform", "song_id": "phone-song"})).await;
    assert_eq!(code(&r), "not_allowed", "{r}");
}

/// Reading a waveform is not stage control: the stage lock stops the leader's seek and leaves its read alone
/// (CORE-API 11).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_stage_lock_stops_the_leader_seeking_but_not_reading_a_waveform() {
    let dir = tempfile::tempdir().unwrap();
    let folder = level_folder(dir.path(), "Locked Song 100bpm", &[("Bass", 0.9, 4_800)]);
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "settings.set", "import_roots": [lossy(dir.path())]})).await);
    save_folder(&mut eng, &folder).await;
    assert_ok(&eng.call(json!({"type": "pins.set", "leader_pin": "482913"})).await);
    let ana = add(&mut eng, "Ana", "leader").await;
    let (mut leader, _) = s.phone(&ana).await;
    assert_ok(&leader.call(json!({"type": "pin", "role": "leader", "pin": "482913"})).await);

    assert_ok(&eng.call(json!({"type": "stage.lock", "on": true})).await);
    let r = leader.call(json!({"type": "song.waveform", "song_id": "locked-song"})).await;
    assert_ok(&r);
    assert_eq!(r["waveform"]["bins"], json!(1_000), "{r}");
    let r = leader.call(json!({"type": "transport.seek", "position": 48_000})).await;
    assert_eq!(code(&r), "stage_locked", "{r}");
    // The engineer is never locked out of a read either.
    assert_ok(&eng.call(json!({"type": "song.waveform", "song_id": "locked-song"})).await);
}


/// CORE-API 11 (2026-11-27 Sunday walk, wave 1): a musician's `state` carries `catalog` too, so every joined phone
/// can name the song that plays and its sections (before, only the engineer and a leader had it).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_musicians_state_carries_the_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let folder = level_folder(dir.path(), "Phone Song 100bpm", &[("Bass", 0.9, 4_800)]);
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "settings.set", "import_roots": [lossy(dir.path())]})).await);
    let imported = eng.call(json!({"type": "song.import", "path": lossy(&folder)})).await;
    assert_ok(&imported);
    let mut song = imported["song"].clone();
    let song_id = song["id"].as_str().unwrap().to_string();
    song["sections"] = json!([{"id": "verse-1", "kind": "verse", "label": "Verse 1", "start_sample": 0, "end_sample": 2_400}]);
    assert_ok(&eng.call(json!({"type": "song.save", "song": song})).await);
    let ben = add(&mut eng, "Ben", "musician").await;

    let mut phone = s.client(None).await;
    phone.hello(None).await;
    assert_ok(&phone.call(json!({"type": "join", "musician_id": ben, "password": s.password()})).await);
    let state = phone.next_type("state").await;
    let ids: Vec<&str> = state["catalog"]["songs"].as_array().unwrap().iter().filter_map(|x| x["id"].as_str()).collect();
    assert!(ids.contains(&song_id.as_str()), "the musician's state names the library's songs: {state}");
    // Each section with its times, so a phone shows lengths and progress as the desk does (CORE-API 11, 2026-12-01).
    let song = state["catalog"]["songs"].as_array().unwrap().iter().find(|x| x["id"] == json!(song_id)).unwrap();
    assert_eq!(
        song["sections"],
        json!([{"id": "verse-1", "kind": "verse", "label": "Verse 1", "start_sample": 0, "end_sample": 2_400}]),
        "{state}"
    );
}

/// CORE-API 5.1 `leave` (2026-11-27 Sunday walk, wave 1): a joined musician's seat is freed at once (every client
/// sees `joined: false`, as after a socket drop) and another phone takes it without the token; the socket stays open.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn leave_frees_the_seat_at_once_and_the_socket_stays_open() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let ben = add(&mut eng, "Ben", "musician").await;
    let (mut phone, _) = s.phone(&ben).await;
    eng.seen.clear();

    assert_ok(&phone.call(json!({"type": "leave"})).await);
    // The engineer is pushed the musician list: Ben is not joined any more.
    let frame = eng.wait_for(|v| v["type"] == "delta").await;
    let joined = frame["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["path"] == json!(["musicians"]))
        .map(|c| c["value"].clone())
        .expect("the delta carries the musician list");
    let entry = joined.as_array().unwrap().iter().find(|m| m["id"] == json!(ben)).cloned().expect("Ben is listed");
    assert_eq!(entry["joined"], false, "the seat was freed: {entry}");

    // The socket stays open, unjoined: it answers, and anything but joining is refused.
    phone.send(json!({"v": 1, "type": "ping", "t_client": 7})).await;
    assert_eq!(phone.next_type("pong").await["t_client"], json!(7));
    assert_eq!(code(&phone.call(json!({"type": "set_master", "db": -6.0})).await), "not_allowed");

    // Another phone takes the seat without a token: not busy.
    let mut other = s.client(None).await;
    other.hello(None).await;
    let r = other.call(json!({"type": "join", "musician_id": ben, "password": s.password()})).await;
    assert_ok(&r);
    assert!(r["token"].is_string(), "{r}");
}

/// CORE-API 5.1 `leave`: a socket that has not joined gets `not_allowed` (the seat is nobody's to give back).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn leave_from_a_socket_that_never_joined_is_not_allowed() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut guest = s.client(None).await;
    guest.hello(None).await;
    assert_eq!(code(&guest.call(json!({"type": "leave"})).await), "not_allowed");
    // And after leaving once, a second `leave` has no seat either.
    let mut eng = s.engineer().await;
    let ben = add(&mut eng, "Ben", "musician").await;
    let (mut phone, _) = s.phone(&ben).await;
    assert_ok(&phone.call(json!({"type": "leave"})).await);
    assert_eq!(code(&phone.call(json!({"type": "leave"})).await), "not_allowed");
}

/// CORE-API 5.1 `stats.latency_ms` (2026-11-27 wave 3): the phone's own ear delay reaches the engineer's `stats`
/// push for that phone, and an old phone that omits it still decodes (its entry carries null).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_phones_ear_delay_reaches_the_engineers_stats_push() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let ana = add(&mut eng, "Ana", "musician").await;
    let bob = add(&mut eng, "Bob", "musician").await;
    let (mut ana_phone, _) = s.phone(&ana).await;
    let (mut bob_phone, _) = s.phone(&bob).await;

    let base = json!({"type": "stats", "buffer_ms": 40.0, "target_ms": 45.0, "underruns": 0, "late": 0, "lost": 0,
        "played": 44000, "rtt_ms": 8.0});
    let mut with_delay = base.clone();
    with_delay["output_latency_ms"] = json!(12.0);
    with_delay["latency_ms"] = json!(47.5);
    assert_ok(&ana_phone.call(with_delay).await);
    // An old phone sends no `latency_ms` at all.
    let mut without = base;
    without["output_latency_ms"] = Value::Null;
    assert_ok(&bob_phone.call(without).await);

    let push = eng
        .wait_for(|v| v["type"] == "stats" && v["phones"].as_array().map_or(false, |p| p.len() == 2))
        .await;
    let entry = |id: &str| {
        push["phones"].as_array().unwrap().iter().find(|p| p["musician_id"] == json!(id)).cloned().unwrap()
    };
    assert_eq!(entry(&ana)["latency_ms"], json!(47.5), "{push}");
    assert_eq!(entry(&bob)["latency_ms"], Value::Null, "no figure reported: null, not the old output estimate");
}


// ---- the live stem levels of a song: tracks.set_stem, keep_stems, reset_stems (CORE-API 11, 2026-11-30) ----

/// A library with one saved song, `Stem Song` (`stem-song`): a bass and drums stem. The reply to `song.save`.
async fn stem_song(dir: &Path, eng: &mut Client) -> Value {
    let folder = song_folder(dir, "Stem Song", &["Bass", "Drums"]);
    assert_ok(&eng.call(json!({"type": "settings.set", "import_roots": [lossy(dir)]})).await);
    let imported = eng.call(json!({"type": "song.import", "path": lossy(&folder)})).await;
    assert_ok(&imported);
    let saved = eng.call(json!({"type": "song.save", "song": imported["song"]})).await;
    assert_ok(&saved);
    saved
}

/// The fake engine reporting that this song of this setlist plays.
fn playing(song: &str, setlist: &str, index: u32) -> TransportInfo {
    TransportInfo {
        state: wl_core::types::TransportState::Playing,
        song_id: Some(song.to_string()),
        setlist_id: Some(setlist.to_string()),
        index: Some(index),
        item_id: Some(format!("i{}", index + 1)),
        ..TransportInfo::default()
    }
}

/// Waits for a `delta` that carries `stem_levels` and returns its value.
async fn stem_levels_delta(c: &mut Client) -> Value {
    let names = |v: &Value| v["type"] == "delta" && v["changes"].as_array().is_some_and(|cs| cs.iter().any(|x| x["path"] == json!(["stem_levels"])));
    let d = c.wait_for(names).await;
    d["changes"].as_array().unwrap().iter().find(|c| c["path"] == json!(["stem_levels"])).unwrap()["value"].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn song_save_refuses_a_stem_level_or_pan_outside_its_range() {
    let dir = tempfile::tempdir().unwrap();
    let folder = level_folder(dir.path(), "Range Song 100bpm", &[("Bass", 0.9, 4_800)]);
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "settings.set", "import_roots": [lossy(dir.path())]})).await);
    let imported = eng.call(json!({"type": "song.import", "path": lossy(&folder)})).await;
    assert_ok(&imported);
    let with = |field: &str, value: Value| {
        let mut song = imported["song"].clone();
        song["stems"][0][field] = value;
        json!({"type": "song.save", "song": song})
    };
    for (field, value) in [("default_db", json!(10.5)), ("default_db", json!(1e39)), ("pan", json!(1.1)), ("pan", json!(-1e39))] {
        let r = eng.call(with(field, value.clone())).await;
        assert_eq!(code(&r), "out_of_range", "{field} {value}: {r}");
    }
    // The ends of the ranges are in them; null is silence, and stays in the saved song.
    for (field, value) in [("default_db", json!(10.0)), ("pan", json!(-1.0)), ("default_db", Value::Null)] {
        assert_ok(&eng.call(with(field, value.clone())).await);
        let r = eng.call(json!({"type": "song.get", "song_id": "range-song"})).await;
        assert_eq!(r["song"]["stems"][0][field], value, "{r}");
    }
}

#[tokio::test]
async fn a_stop_the_server_missed_among_the_engines_events_still_reaches_the_desk() {
    // One thread: the server reads no event while the test sends more than the engine's queue holds.
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let song = playing("hymn", "set", 0);
    s.engine.set_transport(song.clone());
    s.engine.push_event(EngineEvent::Transport(song));
    eng.wait_for(|v| v["type"] == "transport" && v["state"] == "playing").await;
    s.engine.set_transport(TransportInfo::default());
    s.engine.push_event(EngineEvent::Transport(TransportInfo::default()));
    for _ in 0..600 {
        s.engine.push_event(EngineEvent::Meters(Meters::default()));
    }
    eng.seen.clear();
    eng.wait_for(|v| v["type"] == "transport" && v["state"] == "stopped").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_leader_cannot_set_a_stem_level_and_the_desk_sees_what_it_set() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "pins.set", "leader_pin": "482913"})).await);
    let ana = add(&mut eng, "Ana", "leader").await;
    let bob = add(&mut eng, "Bob", "musician").await;
    stem_song(dir.path(), &mut eng).await;
    let (mut leader, _) = s.phone(&ana).await;
    assert_ok(&leader.call(json!({"type": "pin", "role": "leader", "pin": "482913"})).await);

    // A stem level is the engineer's: a leader's token, even with the stage lock off, is refused.
    let r = leader.call(json!({"type": "tracks.set_stem", "song_id": "stem-song", "stem_id": "bass", "db": -3.0})).await;
    assert_eq!(code(&r), "not_allowed", "{r}");
    assert!(!s.engine.sent().iter().any(|c| matches!(c, EngineCommand::SetStemLevel { .. })), "nothing reached the engine");

    assert_ok(&eng.call(json!({"type": "tracks.set_stem", "song_id": "stem-song", "stem_id": "bass", "db": -3.0})).await);
    s.wait_sent(|c| matches!(c, EngineCommand::SetStemLevel { stem_id, db, mute, .. } if stem_id == "bass" && *db == Some(-3.0) && !*mute))
        .await;
    let levels = stem_levels_delta(&mut eng).await;
    assert_eq!(levels["stem-song"]["bass"], json!({"db": -3.0, "mute": false}), "the desk's delta: {levels}");
    let state = eng.fresh_state().await;
    assert_eq!(state["stem_levels"]["stem-song"]["bass"]["db"], json!(-3.0), "{state}");
    // A phone hears nothing of the show state, and a state after a reconnect carries it.
    let (mut phone, _) = s.phone(&bob).await;
    let state = phone.fresh_state().await;
    assert!(state.get("stem_levels").is_none(), "a phone has no stem levels: {state}");

    // The mute alone, then both together; a null level is silence.
    assert_ok(&eng.call(json!({"type": "tracks.set_stem", "song_id": "stem-song", "stem_id": "drums", "mute": true})).await);
    let state = eng.fresh_state().await;
    assert_eq!(state["stem_levels"]["stem-song"]["drums"], json!({"db": 0.0, "mute": true}), "{state}");
    assert_ok(&eng.call(json!({"type": "tracks.set_stem", "song_id": "stem-song", "stem_id": "bass", "db": null})).await);
    let state = eng.fresh_state().await;
    assert_eq!(state["stem_levels"]["stem-song"]["bass"], json!({"db": null, "mute": false}), "{state}");

    let r = eng.call(json!({"type": "tracks.set_stem", "song_id": "nope", "stem_id": "bass", "db": 0.0})).await;
    assert_eq!(code(&r), "not_found", "{r}");
    let r = eng.call(json!({"type": "tracks.set_stem", "song_id": "stem-song", "stem_id": "nope", "db": 0.0})).await;
    assert_eq!(code(&r), "not_found", "{r}");
    let r = eng.call(json!({"type": "tracks.set_stem", "song_id": "stem-song", "stem_id": "bass", "db": 12.0})).await;
    assert_eq!(code(&r), "out_of_range", "{r}");
    let r = eng.call(json!({"type": "tracks.set_stem", "song_id": "stem-song", "stem_id": "bass"})).await;
    assert_eq!(code(&r), "bad_message", "{r}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn keep_stems_saves_the_live_levels_into_song_json_without_touching_the_stems_or_stopping_the_song() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    stem_song(dir.path(), &mut eng).await;
    // The song plays: the desk lowers the bass and mutes the drums.
    s.engine.set_transport(playing("stem-song", "set", 0));
    s.engine.push_event(EngineEvent::Transport(playing("stem-song", "set", 0)));
    assert_ok(&eng.call(json!({"type": "tracks.set_stem", "song_id": "stem-song", "stem_id": "bass", "db": -3.0})).await);
    assert_ok(&eng.call(json!({"type": "tracks.set_stem", "song_id": "stem-song", "stem_id": "drums", "mute": true})).await);
    let stems = dir.path().join("library/songs/stem-song/stems");
    let before = birth_and_size(&stems);
    assert_eq!(before.len(), 2, "{before:?}");

    assert_ok(&eng.call(json!({"type": "tracks.keep_stems", "song_id": "stem-song"})).await);

    // The levels are in the song, the stem files are untouched, and the transport was never stopped or moved.
    let text = std::fs::read_to_string(dir.path().join("library/songs/stem-song/song.json")).unwrap();
    let song: Song = serde_json::from_str(&text).unwrap();
    let bass = song.stems.iter().find(|x| x.id == "bass").unwrap();
    let drums = song.stems.iter().find(|x| x.id == "drums").unwrap();
    assert_eq!((bass.default_db, bass.mute), (-3.0, false), "the bass keeps its level");
    assert!(drums.mute, "the drums are saved muted");
    assert_eq!(birth_and_size(&stems), before, "no stem file was touched");
    assert!(!s.engine.sent().iter().any(|c| matches!(c, EngineCommand::Transport { .. })), "no transport command was sent");
    // The song as saved reaches the engine before its live levels are let go, so the mute is never open in between.
    let sent = s.engine.sent();
    let saved = sent.iter().position(|c| {
        matches!(c, EngineCommand::SetCatalog(cat)
            if cat.songs.iter().any(|x| x.song.stems.iter().any(|t| t.id == "drums" && t.mute)))
    });
    let cleared = sent.iter().position(|c| matches!(c, EngineCommand::ClearStemLevels { song_id } if song_id == "stem-song"));
    assert!(saved.is_some() && saved < cleared, "the save first: {saved:?}, then {cleared:?}");
    // The song holds them now: the show state is empty and the desk hears it.
    let state = eng.fresh_state().await;
    assert_eq!(state["stem_levels"], json!({}), "no stem level differs from the song any more: {state}");
    // Nothing to keep: a no-op, not an error.
    assert_ok(&eng.call(json!({"type": "tracks.keep_stems", "song_id": "stem-song"})).await);
    let r = eng.call(json!({"type": "tracks.keep_stems", "song_id": "nope"})).await;
    assert_eq!(code(&r), "not_found", "{r}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reset_stems_drops_the_live_levels_and_the_song_plays_its_own_again() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    stem_song(dir.path(), &mut eng).await;
    s.engine.set_transport(playing("stem-song", "set", 0));
    s.engine.push_event(EngineEvent::Transport(playing("stem-song", "set", 0)));
    assert_ok(&eng.call(json!({"type": "tracks.set_stem", "song_id": "stem-song", "stem_id": "bass", "db": -9.0})).await);
    assert_ok(&eng.call(json!({"type": "tracks.reset_stems", "song_id": "stem-song"})).await);
    s.wait_sent(|c| matches!(c, EngineCommand::ClearStemLevels { song_id } if song_id == "stem-song")).await;
    let state = eng.fresh_state().await;
    assert_eq!(state["stem_levels"], json!({}), "the song's own levels again: {state}");
    // The song's own levels were never written to it.
    let text = std::fs::read_to_string(dir.path().join("library/songs/stem-song/song.json")).unwrap();
    let song: Song = serde_json::from_str(&text).unwrap();
    assert!(song.stems.iter().all(|x| x.default_db == 0.0 && !x.mute), "song.json is as it was");
    let r = eng.call(json!({"type": "tracks.reset_stems", "song_id": "nope"})).await;
    assert_eq!(code(&r), "not_found", "{r}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_songs_stem_levels_go_when_it_is_no_longer_the_playing_ready_or_next_song() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    stem_song(dir.path(), &mut eng).await;
    // A second song and a setlist of the two.
    let folder = song_folder(dir.path(), "Other Song", &["Bass", "Drums"]);
    let imported = eng.call(json!({"type": "song.import", "path": lossy(&folder)})).await;
    assert_ok(&imported);
    assert_ok(&eng.call(json!({"type": "song.save", "song": imported["song"]})).await);
    let list = json!({"schema": 1, "id": "set", "name": "Set", "items": [
        {"id": "i1", "song_id": "stem-song", "count_in_bars": 1, "start_section": null, "transition": "stop", "notes": ""},
        {"id": "i2", "song_id": "other-song", "count_in_bars": 1, "start_section": null, "transition": "stop", "notes": ""},
    ]});
    assert_ok(&eng.call(json!({"type": "setlist.save", "setlist": list})).await);

    // `stem-song` plays and `other-song` is next: both keep their levels.
    s.engine.set_transport(playing("stem-song", "set", 0));
    s.engine.push_event(EngineEvent::Transport(playing("stem-song", "set", 0)));
    assert_ok(&eng.call(json!({"type": "tracks.set_stem", "song_id": "stem-song", "stem_id": "bass", "db": -3.0})).await);
    assert_ok(&eng.call(json!({"type": "tracks.set_stem", "song_id": "other-song", "stem_id": "bass", "db": 3.0})).await);
    let state = eng.fresh_state().await;
    assert_eq!(state["stem_levels"].as_object().unwrap().len(), 2, "{state}");

    // The auto next starts `other-song`: the first song is neither playing nor ready nor next.
    s.engine.set_transport(playing("other-song", "set", 1));
    s.engine.push_event(EngineEvent::Transport(playing("other-song", "set", 1)));
    // The transport push carries the drop, so the next `state` has it.
    let deadline = Instant::now() + WAIT;
    let state = loop {
        let state = eng.fresh_state().await;
        if state["stem_levels"].get("stem-song").is_none() {
            break state;
        }
        assert!(Instant::now() < deadline, "the song that is over never lost its levels: {state}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(state["stem_levels"]["other-song"]["bass"]["db"], json!(3.0), "the playing song keeps its levels: {state}");

    // A song queued as the next one keeps its levels too, also while a jump is the entry `pending` shows.
    assert_ok(&eng.call(json!({"type": "tracks.set_stem", "song_id": "stem-song", "stem_id": "bass", "db": -3.0})).await);
    let (jump, next) = (
        wl_core::types::QueueEntry::Jump { id: 1, by: None, bars_left: Some(1), section_id: "x".into(), at_sample: 48_000 },
        wl_core::types::QueueEntry::NextItem {
            id: 2,
            by: None,
            bars_left: None,
            index: 0,
            item_id: "i1".into(),
            song_id: "stem-song".into(),
        },
    );
    let queued = TransportInfo {
        pending: Some(wl_core::types::Pending::Jump { section_id: "x".into(), at_sample: 48_000 }),
        queue: vec![jump, next],
        ..playing("other-song", "set", 1)
    };
    s.engine.set_transport(queued.clone());
    s.engine.push_event(EngineEvent::Transport(queued));
    eng.wait_for(|v| v["type"] == "transport" && v["queue"].as_array().is_some_and(|q| q.len() == 2)).await;
    let state = eng.fresh_state().await;
    assert_eq!(state["stem_levels"]["stem-song"]["bass"]["db"], json!(-3.0), "the queued song keeps its levels: {state}");

    // A transition makes the old song one audio comes from too: its levels stay until it is gone (CORE-API 11,
    // 2026-11-30).
    assert_ok(&eng.call(json!({"type": "tracks.set_stem", "song_id": "stem-song", "stem_id": "bass", "db": -3.0})).await);
    let crossing = TransportInfo {
        transition: Some(wl_core::types::TransitionInfo {
            kind: wl_core::types::Transition::Crossfade,
            from_song_id: "stem-song".into(),
            ms_left: 2_000,
        }),
        ..playing("other-song", "set", 1)
    };
    s.engine.set_transport(crossing.clone());
    s.engine.push_event(EngineEvent::Transport(crossing));
    let state = eng.fresh_state().await;
    assert_eq!(
        state["stem_levels"]["stem-song"]["bass"]["db"],
        json!(-3.0),
        "the song on its way out keeps its levels: {state}"
    );
    // The transition is over: the old song is neither playing nor next, and its levels go.
    s.engine.set_transport(playing("other-song", "set", 1));
    s.engine.push_event(EngineEvent::Transport(playing("other-song", "set", 1)));
    let deadline = Instant::now() + WAIT;
    loop {
        let state = eng.fresh_state().await;
        if state["stem_levels"].get("stem-song").is_none() {
            break;
        }
        assert!(Instant::now() < deadline, "the song the transition let go never lost its levels: {state}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // The engine forgets them too: the song plays its own levels when it returns (review wave 1, finding 2).
    s.wait_sent(|c| matches!(c, EngineCommand::ClearStemLevels { song_id } if song_id == "stem-song")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stem_the_engine_refuses_leaves_the_show_state_as_the_engine_plays_it() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    stem_song(dir.path(), &mut eng).await;
    s.engine.set_transport(playing("stem-song", "set", 0));
    s.engine.push_event(EngineEvent::Transport(playing("stem-song", "set", 0)));
    assert_ok(&eng.call(json!({"type": "tracks.set_stem", "song_id": "stem-song", "stem_id": "bass", "db": -3.0})).await);
    let state = eng.fresh_state().await;
    assert_eq!(state["stem_levels"]["stem-song"]["bass"]["db"], json!(-3.0), "{state}");

    // The engine answers `out_of_range` (a stem past the song's 64 stem channels): the live level goes back and the
    // desk hears why.
    s.engine.reply_next(Err(Rejection::new(ErrorCode::OutOfRange, "past the song's 64 stem channels")));
    let r = eng.call(json!({"type": "tracks.set_stem", "song_id": "stem-song", "stem_id": "bass", "db": 0.0})).await;
    assert_eq!(code(&r), "out_of_range", "{r}");
    let state = eng.fresh_state().await;
    assert_eq!(state["stem_levels"]["stem-song"]["bass"]["db"], json!(-3.0), "the level the engine plays: {state}");
}

/// A schema 2 row: a transition of its own (`transition_ms`, `end_section`).
fn schema2_setlist(id: &str) -> Value {
    json!({"schema": 1, "id": id, "name": id, "items": [
        {"song_id": "hymn", "count_in_bars": 0, "start_section": null, "transition": "crossfade",
         "transition_ms": 7000, "end_section": null, "notes": "segue"},
        {"song_id": "hymn", "count_in_bars": 0, "start_section": null, "transition": "overlap",
         "transition_ms": 500, "end_section": null, "notes": ""},
    ]})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_setlist_that_uses_a_transition_is_saved_and_loaded_as_schema_2() {
    let dir = tempfile::tempdir().unwrap();
    LibraryStore::open(dir.path().join("library")).unwrap().save_song(&tiny_song("hymn"), None).unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    // Saved as sent with schema 1: the server writes it as 2, since crossfade and transition_ms need it.
    let r = eng.call(json!({"type": "setlist.save", "setlist": schema2_setlist("sunday")})).await;
    assert_ok(&r);
    assert_eq!(r["setlist"]["schema"], json!(2), "{r}");
    assert_eq!(r["setlist"]["items"][0]["transition"], json!("crossfade"), "{r}");
    assert_eq!(r["setlist"]["items"][0]["transition_ms"], json!(7000), "{r}");
    // The file keeps them and `setlist.get` reads them back.
    let text = std::fs::read_to_string(dir.path().join("library/setlists/sunday.json")).unwrap();
    assert!(text.contains("\"transition_ms\": 7000") && text.contains("\"schema\": 2"), "{text}");
    let r = eng.call(json!({"type": "setlist.get", "setlist_id": "sunday"})).await;
    assert_eq!(r["setlist"]["schema"], json!(2), "{r}");
    let items = r["setlist"]["items"].as_array().unwrap();
    assert_eq!((items[0]["transition"].clone(), items[0]["transition_ms"].clone()), (json!("crossfade"), json!(7000)));
    assert_eq!((items[1]["transition"].clone(), items[1]["transition_ms"].clone()), (json!("overlap"), json!(500)));
    let catalog = eng.fresh_state().await["catalog"].clone();
    assert_eq!(catalog["setlists"][0]["id"], json!("sunday"), "{catalog}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_first_upgrade_to_schema_2_keeps_the_schema_1_file_as_v1() {
    let dir = tempfile::tempdir().unwrap();
    let store = LibraryStore::open(dir.path().join("library")).unwrap();
    store.save_song(&tiny_song("hymn"), None).unwrap();
    let mut first = one_song_setlist("sunday");
    first["name"] = json!("Sunday morning");
    store.save_setlist(&serde_json::from_value(first.clone()).unwrap()).unwrap();
    let file = dir.path().join("library/setlists/sunday.json");
    assert!(!dir.path().join("library/setlists/sunday.v1").exists(), "nothing to keep yet");
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "setlist.save", "setlist": schema2_setlist("sunday")})).await);
    // The old schema 1 list is kept, once.
    let kept = std::fs::read_to_string(dir.path().join("library/setlists/sunday.v1")).unwrap();
    assert!(kept.contains("Sunday morning") && kept.contains("\"schema\": 1"), "{kept}");
    let mut second = schema2_setlist("sunday");
    second["name"] = json!("Sunday evening");
    assert_ok(&eng.call(json!({"type": "setlist.save", "setlist": second})).await);
    let kept = std::fs::read_to_string(dir.path().join("library/setlists/sunday.v1")).unwrap();
    assert!(kept.contains("Sunday morning"), "the first schema 1 file stays: {kept}");
    // The `.v1` is not a setlist the library loads or that a save overwrites.
    let catalog = eng.fresh_state().await["catalog"].clone();
    let ids: Vec<&str> = catalog["setlists"].as_array().unwrap().iter().map(|x| x["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["sunday"], "{catalog}");
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("Sunday evening") && text.contains("\"schema\": 2"), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_schema_1_file_that_cannot_be_kept_is_never_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let store = LibraryStore::open(dir.path().join("library")).unwrap();
    store.save_song(&tiny_song("hymn"), None).unwrap();
    let mut first = one_song_setlist("sunday");
    first["name"] = json!("Sunday morning");
    store.save_setlist(&serde_json::from_value(first).unwrap()).unwrap();
    // Something that is not the kept file is in its place: the copy fails.
    std::fs::create_dir(dir.path().join("library/setlists/sunday.v1")).unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let r = eng.call(json!({"type": "setlist.save", "setlist": schema2_setlist("sunday")})).await;
    assert_eq!(code(&r), "bad_message", "{r}");
    assert!(r["message"].as_str().unwrap().contains("sunday.v1"), "the refusal names the file: {r}");
    let text = std::fs::read_to_string(dir.path().join("library/setlists/sunday.json")).unwrap();
    assert!(text.contains("Sunday morning") && text.contains("\"schema\": 1"), "the schema 1 list is as it was: {text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_library_change_during_a_catalog_refresh_ends_with_the_new_librarys_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let store = LibraryStore::open(dir.path().join("library")).unwrap();
    store.save_song(&tiny_song("old-hymn"), None).unwrap();
    // The old library takes long to read: a setlist of 200 000 rows.
    let mut big = String::from(r#"{"schema":1,"id":"big","name":"big","items":["#);
    for i in 0..200_000 {
        let comma = if i == 0 { "" } else { "," };
        big += &format!(r#"{comma}{{"id":"x{i}","song_id":"old-hymn","count_in_bars":0,"start_section":null,"transition":"stop","notes":""}}"#);
    }
    big += "]}";
    let other = dir.path().join("other");
    LibraryStore::open(other.clone()).unwrap().save_song(&tiny_song("new-hymn"), None).unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    std::fs::write(dir.path().join("library/setlists/big.json"), big).unwrap();

    let mut desk = s.engineer().await;
    let save = tokio::spawn(async move {
        let items = json!([{"song_id": "old-hymn", "count_in_bars": 1, "start_section": null, "transition": "stop", "notes": ""}]);
        desk.call(json!({"type": "setlist.save", "setlist": {"schema": 1, "id": "small", "name": "small", "items": items}})).await
    });
    // The list is written: the save reads the old library again.
    let t0 = Instant::now();
    while !dir.path().join("library/setlists/small.json").exists() {
        assert!(t0.elapsed() < WAIT, "the setlist was not written");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    assert_ok(&eng.call(json!({"type": "library.set_path", "path": lossy(&other)})).await);
    assert_ok(&save.await.unwrap());

    let state = eng.fresh_state().await;
    let ids: Vec<&Value> = state["catalog"]["songs"].as_array().unwrap().iter().map(|x| &x["id"]).collect();
    assert_eq!(ids, [&json!("new-hymn")], "the desk shows the new library");
    let sent = s.engine.sent();
    let last = sent.iter().rev().find_map(|c| match c {
        EngineCommand::SetCatalog(cat) => Some(cat.songs.iter().map(|x| x.song.id.clone()).collect::<Vec<_>>()),
        _ => None,
    });
    assert_eq!(last, Some(vec!["new-hymn".to_string()]), "the engine plays the new library");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn song_delete_of_the_outgoing_song_of_a_transition_is_busy() {
    let dir = tempfile::tempdir().unwrap();
    let store = LibraryStore::open(dir.path().join("library")).unwrap();
    for id in ["hymn", "anthem"] {
        store.save_song(&tiny_song(id), None).unwrap();
    }
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    // `hymn` is on its way out while `anthem` plays (CORE-API 11, 2026-11-30).
    s.engine.set_transport(TransportInfo {
        state: wl_core::types::TransportState::Playing,
        song_id: Some("anthem".into()),
        transition: Some(wl_core::types::TransitionInfo {
            kind: wl_core::types::Transition::Crossfade,
            from_song_id: "hymn".into(),
            ms_left: 2_000,
        }),
        ..Default::default()
    });
    let r = eng.call(json!({"type": "song.delete", "song_id": "hymn"})).await;
    assert_eq!(code(&r), "busy", "{r}");
    assert!(r["message"].as_str().unwrap().contains("playing"), "{r}");
    // The playing song is protected the same way.
    let r = eng.call(json!({"type": "song.delete", "song_id": "anthem"})).await;
    assert_eq!(code(&r), "busy", "{r}");
    // The transition ends: both may go.
    s.engine.set_transport(TransportInfo { state: wl_core::types::TransportState::Stopped, ..Default::default() });
    assert_ok(&eng.call(json!({"type": "song.delete", "song_id": "hymn"})).await);
}

// ---- a rendered copy in another key or tempo: song.render_copy, song.render_cancel (CORE-API 11, 2026-11-30
// phase 6) ----

/// Every file under `dir` hashed (the original song must come out byte-identical).
fn render_hash(dir: &Path) -> std::collections::BTreeMap<String, u64> {
    fn walk(dir: &Path, out: &mut std::collections::BTreeMap<String, u64>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(&p, out);
            } else {
                let mut h = std::collections::hash_map::DefaultHasher::new();
                std::hash::Hasher::write(&mut h, &std::fs::read(&p).unwrap());
                out.insert(p.display().to_string(), std::hash::Hasher::finish(&h));
            }
        }
    }
    let mut out = std::collections::BTreeMap::new();
    walk(dir, &mut out);
    out
}

/// A folder of long float32 48 kHz stems (a `secs`-second sine and a quieter one), named so the import reads the
/// tempo.
fn render_folder(parent: &Path, name: &str, secs: f32) -> PathBuf {
    let folder = parent.join(name);
    std::fs::create_dir_all(&folder).unwrap();
    let spec = hound::WavSpec { channels: 1, sample_rate: 48_000, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
    for (stem, hz, amp) in [("Keys", 440.0, 0.5f32), ("Drums", 1000.0, 0.3)] {
        let mut w = hound::WavWriter::create(folder.join(format!("{stem}.wav")), spec).unwrap();
        for i in 0..(48_000.0 * secs) as usize {
            w.write_sample(amp * (2.0 * std::f32::consts::PI * hz * i as f32 / 48_000.0).sin()).unwrap();
        }
        w.finalize().unwrap();
    }
    folder
}

/// The saved song of `render_folder`, imported and saved (the desk's path), then given a key, a pickup first
/// downbeat, two sections and a stem level by a second save. The reply to the first save.
async fn render_song(dir: &Path, eng: &mut Client, secs: f32) -> Value {
    let folder = render_folder(dir, "Render Song 100bpm", secs);
    assert_ok(&eng.call(json!({"type": "settings.set", "import_roots": [lossy(dir)]})).await);
    let imported = eng.call(json!({"type": "song.import", "path": lossy(&folder)})).await;
    assert_ok(&imported);
    let song = imported["song"].clone();
    assert_ok(&eng.call(json!({"type": "song.save", "song": song})).await);
    let got = eng.call(json!({"type": "song.get", "song_id": song["id"]})).await;
    assert_ok(&got);
    let mut song = got["song"].clone();
    song["key"] = json!("G");
    song["first_downbeat_sample"] = json!(48000);
    song["tempo_map"][0]["at_sample"] = json!(48000);
    song["sections"] = json!([
        {"id": "verse", "kind": "verse", "label": "Verse", "start_sample": 48000, "end_sample": (secs * 48_000.0 * 0.75).round() as u64},
        {"id": "chorus", "kind": "chorus", "label": "Chorus", "start_sample": (secs * 48_000.0 * 0.75).round() as u64, "end_sample": song["length_samples"]}
    ]);
    song["stems"][0]["default_db"] = json!(-3.0);
    assert_ok(&eng.call(json!({"type": "song.save", "song": song})).await);
    imported
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn render_copy_makes_a_copy_the_original_stays_byte_identical() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    render_song(dir.path(), &mut eng, 2.0).await;
    // A waveform belongs to the original's stems: it is never copied.
    assert_ok(&eng.call(json!({"type": "song.waveform", "song_id": "render-song"})).await);
    let original = dir.path().join("library/songs/render-song");
    assert!(original.join("waveform.json").is_file());
    let before = render_hash(&original);

    eng.seen.clear();
    let r = eng.call(json!({"type": "song.render_copy", "song_id": "render-song", "semitones": 2.0, "tempo_pct": 95.0})).await;
    assert_ok(&r);
    let new_id = r["song_id"].as_str().unwrap().to_string();
    assert_ne!(new_id, "render-song");
    // The job was reported through the import pushes: rising, done before the reply.
    let pushes: Vec<&Value> = eng.seen.iter().filter(|v| v["type"] == "import").collect();
    assert!(pushes.len() >= 3, "{pushes:?}");
    let first = pushes[0];
    assert_eq!(
        (&first["state"], &first["stem"], &first["total"], &first["percent"], &first["path"]),
        (&json!("running"), &Value::Null, &json!(2), &json!(0), &json!("render-song")),
        "{first}"
    );
    let percents: Vec<u64> = pushes.iter().map(|p| p["percent"].as_u64().unwrap()).collect();
    assert!(percents.windows(2).all(|w| w[0] <= w[1]), "{percents:?}");
    let last = pushes.last().unwrap();
    assert_eq!((&last["state"], &last["percent"], &last["stem"]), (&json!("done"), &json!(100), &Value::Null), "{last}");
    assert_eq!(pushes.iter().filter(|p| p["state"] != "running").count(), 1);

    // The copy is in the catalog (it loads), a normal song with the suffix, the moved key and `source.from`.
    let got = eng.call(json!({"type": "song.get", "song_id": new_id})).await;
    assert_ok(&got);
    let copy = got["song"].clone();
    assert_eq!(&copy["title"], "Render Song (A, 95 bpm)");
    assert_eq!(&copy["key"], "A");
    assert_eq!(&copy["source"]["from"], "render-song");
    assert_eq!(copy["sections"].as_array().map(|a| a.len()), Some(2), "{copy}");
    assert_eq!(copy["stems"][0]["default_db"], json!(-3.0), "the engineer's level kept");
    assert_eq!(copy["length_samples"], json!(((2.0 * 48_000.0f64) * 100.0 / 95.0).round() as u64));
    assert_eq!(copy["first_downbeat_sample"], json!((48000.0f64 * 100.0 / 95.0).round() as u64));
    let state = eng.fresh_state().await;
    assert!(state["catalog"]["songs"].as_array().unwrap().iter().any(|c| c["id"] == json!(new_id)), "{state}");
    // No waveform was copied, and the original is byte-identical afterwards.
    assert!(!dir.path().join("library/songs").join(&new_id).join("waveform.json").exists());
    assert_eq!(render_hash(&original), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn render_copy_is_busy_with_an_import_and_one_job_at_a_time() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "settings.set", "import_roots": [lossy(dir.path())]})).await);
    let slow = slow_import_folder(dir.path());
    eng.send(json!({"v": 1, "type": "song.import", "id": 900, "path": slow.to_string_lossy()})).await;
    eng.next_type("import").await; // the import is running

    let r = eng.call(json!({"type": "song.render_copy", "song_id": "no-song", "semitones": 2.0, "tempo_pct": 95.0})).await;
    assert_eq!(code(&r), "busy", "{r}");
    assert_ok(&eng.call(json!({"type": "song.render_cancel"})).await);
    let r = eng.call(json!({"type": "song.import", "path": lossy(&slow)})).await;
    assert_eq!(code(&r), "busy", "an import waits for the job slot too: {r}");
    let done = eng.wait_for(|v| v["re"] == json!(900)).await;
    assert_ok(&done);

    // With the import over, a render runs and a second one is `busy` until it is done.
    render_song(dir.path(), &mut eng, 12.0).await;
    eng.seen.clear();
    eng.send(json!({"v": 1, "type": "song.render_copy", "id": 901, "song_id": "render-song", "semitones": 2.0, "tempo_pct": 95.0})).await;
    eng.next_type("import").await; // the render is running
    let r = eng.call(json!({"type": "song.render_copy", "song_id": "render-song", "semitones": 2.0, "tempo_pct": 95.0})).await;
    assert_eq!(code(&r), "busy", "{r}");
    let reply = eng.wait_for(|v| v["re"] == json!(901)).await;
    assert_ok(&reply);
    assert!(eng.seen.iter().any(|v| v["type"] == "import" && v["state"] == "done" && v.get("re").is_none()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn render_cancel_stops_the_job_and_removes_what_it_wrote() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    render_song(dir.path(), &mut eng, 20.0).await;
    let drafts = dir.path().join("library/drafts");

    eng.seen.clear();
    eng.send(json!({"v": 1, "type": "song.render_copy", "id": 900, "song_id": "render-song", "semitones": 2.0, "tempo_pct": 95.0})).await;
    eng.next_type("import").await;
    // The draft is on disk while it renders; then the cancel stops it and everything it wrote goes.
    let draft = std::fs::read_dir(&drafts).unwrap().map(|e| e.unwrap().path()).find(|p| p.is_dir()).expect("a draft folder while it renders");
    assert!(draft.join("stems").is_dir());
    assert_ok(&eng.call(json!({"type": "song.render_cancel"})).await);
    let reply = eng.wait_for(|v| v["re"] == json!(900)).await;
    assert_eq!(code(&reply), "busy", "the cancelled render answers its own command: {reply}");
    let deadline = Instant::now() + WAIT;
    while draft.exists() {
        assert!(Instant::now() < deadline, "the draft folder stayed: {}", draft.display());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(eng.seen.iter().any(|v| v["type"] == "import" && v["state"] == "failed"), "{:?}", eng.seen);
    assert!(!dir.path().join("library/songs/render-song-a-95-bpm").exists() && !dir.path().join("library/songs/render-song-a-95-bpm-2").exists());
    // The slot is free again: a fresh render runs.
    assert_ok(&eng.call(json!({"type": "song.render_copy", "song_id": "render-song", "semitones": -1.0, "tempo_pct": 110.0})).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn render_copy_refuses_out_of_range_and_a_leader() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    render_song(dir.path(), &mut eng, 2.0).await;
    for (semitones, tempo_pct) in [(7.0, 100.0), (-7.0, 100.0), (0.0, 74.0), (0.0, 126.0), (0.0, 100.0)] {
        let r = eng.call(json!({"type": "song.render_copy", "song_id": "render-song", "semitones": semitones, "tempo_pct": tempo_pct})).await;
        assert_eq!(code(&r), "out_of_range", "semitones {semitones} tempo {tempo_pct}: {r}");
        assert!(!dir.path().join("library/drafts").read_dir().map(|mut d| d.next().is_some()).unwrap_or(false), "nothing staged");
    }
    let r = eng.call(json!({"type": "song.render_copy", "song_id": "no-song", "semitones": 2.0, "tempo_pct": 95.0})).await;
    assert_eq!(code(&r), "not_found", "{r}");

    assert_ok(&eng.call(json!({"type": "pins.set", "leader_pin": "482913"})).await);
    let ana = add(&mut eng, "Ana", "leader").await;
    let (mut leader, _) = s.phone(&ana).await;
    assert_ok(&leader.call(json!({"type": "pin", "role": "leader", "pin": "482913"})).await);
    let r = leader.call(json!({"type": "song.render_copy", "song_id": "render-song", "semitones": 2.0, "tempo_pct": 95.0})).await;
    assert_eq!(code(&r), "not_allowed", "{r}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_quick_stem_changes_end_with_the_state_the_engine_plays() {
    // A slow engine holds the first change and then refuses it, while a second change of the same stem follows it
    // (review wave 1, finding 3): the show state moves only after the engine accepted, so the two end equal.
    let dir = tempfile::tempdir().unwrap();
    let held = Arc::new(HeldEngine::new());
    let s = start_engine(dir.path(), held.clone(), held.fake.clone(), None, None).await;
    let mut eng = s.engineer().await;
    stem_song(dir.path(), &mut eng).await;
    s.engine.set_transport(playing("stem-song", "set", 0));
    s.engine.push_event(EngineEvent::Transport(playing("stem-song", "set", 0)));
    held.hold_stem("stem-song", "bass");

    let mut desk_a = s.engineer().await;
    let mut desk_b = s.engineer().await;
    let a = tokio::spawn(async move {
        desk_a.call(json!({"type": "tracks.set_stem", "song_id": "stem-song", "stem_id": "bass", "db": -20.0})).await
    });
    held.wait_held().await;
    // The engine has not accepted it yet: the desk does not show it.
    let state = desk_b.fresh_state().await;
    assert!(state["stem_levels"].get("stem-song").is_none(), "an unanswered change is not show state: {state}");
    let b = tokio::spawn(async move {
        desk_b.call(json!({"type": "tracks.set_stem", "song_id": "stem-song", "stem_id": "bass", "mute": true})).await
    });
    // The engine answers the first change and is fast again for the second.
    held.release();
    held.refuse(Rejection::new(ErrorCode::OutOfRange, "past the song's 64 stem channels"));
    let refused = a.await.unwrap();
    assert_eq!(code(&refused), "out_of_range", "{refused}");
    assert_ok(&b.await.unwrap());

    // The state the desk shows is the level of the last change the engine was sent and accepted.
    let state = eng.fresh_state().await;
    let desk = state["stem_levels"].get("stem-song").and_then(|m| m.get("bass")).cloned();
    let engine = s
        .engine
        .sent()
        .iter()
        .rev()
        .find_map(|c| match c {
            EngineCommand::SetStemLevel { stem_id, db, mute, .. } if stem_id == "bass" => Some((*db, *mute)),
            _ => None,
        })
        .expect("the second change reached the engine");
    let own = json!({"db": 0.0, "mute": false});
    let engine = json!({"db": engine.0, "mute": engine.1});
    assert_eq!(desk.unwrap_or(own), engine, "the desk and the engine end equal: {state}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keep_and_reset_wait_for_the_stem_change_the_engine_is_still_answering() {
    let dir = tempfile::tempdir().unwrap();
    let held = Arc::new(HeldEngine::new());
    let s = start_engine(dir.path(), held.clone(), held.fake.clone(), None, None).await;
    let mut eng = s.engineer().await;
    stem_song(dir.path(), &mut eng).await;
    s.engine.set_transport(playing("stem-song", "set", 0));
    s.engine.push_event(EngineEvent::Transport(playing("stem-song", "set", 0)));
    for what in ["tracks.keep_stems", "tracks.reset_stems"] {
        held.hold_stem("stem-song", "bass");
        let (mut desk_a, mut desk_b) = (s.engineer().await, s.engineer().await);
        let mute = tokio::spawn(async move {
            desk_a.call(json!({"type": "tracks.set_stem", "song_id": "stem-song", "stem_id": "bass", "mute": true})).await
        });
        held.wait_held().await;
        let other = tokio::spawn(async move { desk_b.call(json!({"type": what, "song_id": "stem-song"})).await });
        // Long enough for a command that does not wait to be done.
        tokio::time::sleep(Duration::from_millis(300)).await;
        held.release();
        held.accept();
        assert_ok(&mute.await.unwrap());
        assert_ok(&other.await.unwrap());

        // Whichever came last, the desk and the song agree: kept, the mute is in the song; reset, it is nowhere.
        let state = eng.fresh_state().await;
        assert_eq!(state["stem_levels"], json!({}), "{what}: {state}");
        let text = std::fs::read_to_string(dir.path().join("library/songs/stem-song/song.json")).unwrap();
        let mut song: Song = serde_json::from_str(&text).unwrap();
        let bass = song.stems.iter_mut().find(|x| x.id == "bass").unwrap();
        assert_eq!(bass.mute, what == "tracks.keep_stems", "{what}");
        // The next round starts from a song that is not muted.
        bass.mute = false;
        assert_ok(&eng.call(json!({"type": "song.save", "song": song})).await);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_song_that_needs_more_buses_than_a_page_frame_holds_is_refused_at_save() {
    // A group's ears and its house are two buses, so 16 groups and a click need 33, one past the 32 a 64 channel page
    // frame holds (review wave 1, finding 4): `song.save` says so instead of losing stems.
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let groups: Vec<Value> = (0..16).map(|i| json!({"id": format!("g{i}"), "name": format!("G{i}")})).collect();
    assert_ok(&eng.call(json!({"type": "library.set_groups", "groups": groups})).await);
    use wl_core::types::*;
    let mut song = tiny_song("wide-buses");
    for i in 0..16 {
        for house in [true, false] {
            song.stems.push(Stem {
                id: format!("s{i}{}", house as u8),
                file: format!("s{i}{}.wav", house as u8),
                name: format!("S{i}"),
                channels: 2,
                role: Some(StemRole::Drums),
                group: Some(format!("g{i}")),
                default_db: 0.0,
                pan: 0.0,
                house,
                mute: false,
            });
        }
    }
    song.stems.push(Stem {
        id: "click".into(),
        file: "click.wav".into(),
        name: "Click".into(),
        channels: 1,
        role: Some(StemRole::Click),
        group: None,
        default_db: 0.0,
        pan: 0.0,
        house: false,
        mute: false,
    });
    let r = eng.call(json!({"type": "song.save", "song": song})).await;
    assert_eq!(code(&r), "bad_message", "{r}");
    let message = r["message"].as_str().unwrap_or_default().to_string();
    assert!(message.contains("33") && message.contains("32"), "the message names the buses: {message}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_arranged_item_is_saved_as_schema_2_and_its_block_reaches_the_desk() {
    // CORE-API 11, 2026-11-30 player phase 5: a song's arrangements, a row that plays one, and the transport push
    // that says which block plays.
    let dir = tempfile::tempdir().unwrap();
    let mut song = tiny_song("hymn");
    song.sections = vec![Section {
        id: "intro".into(),
        kind: SectionKind::Intro,
        label: "Intro".into(),
        start_sample: 0,
        end_sample: 240_000,
    }];
    song.arrangements = vec![Arrangement {
        id: "short".into(),
        name: "Short".into(),
        blocks: vec![ArrangementBlock {
            id: "b1".into(),
            section_id: "intro".into(),
            from_bar: None,
            to_bar: None,
            early_beats: 0,
        }],
    }];
    LibraryStore::open(dir.path().join("library")).unwrap().save_song(&song, None).unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    let row = |arrangement: &str, end_section: Value| {
        json!({"schema": 1, "id": "sunday", "name": "Sunday", "items": [
            {"song_id": "hymn", "count_in_bars": 1, "start_section": null, "transition": "stop",
             "arrangement_id": arrangement, "end_section": end_section, "notes": ""}]})
    };
    let r = eng.call(json!({"type": "setlist.save", "setlist": row("short", Value::Null)})).await;
    assert_ok(&r);
    assert_eq!(r["setlist"]["schema"], json!(2), "an arrangement_id is a schema 2 value: {r}");
    assert_eq!(r["setlist"]["items"][0]["arrangement_id"], json!("short"));
    let state = eng.fresh_state().await;
    let song = &state["catalog"]["songs"][0];
    assert_eq!(song["arrangements"][0]["id"], json!("short"), "{state}");
    assert_eq!(song["arrangements"][0]["blocks"][0]["id"], json!("b1"));
    assert_eq!(song["arrangements"][0]["blocks"][0]["section_id"], json!("intro"));
    assert_eq!(song["arrangements"][0]["blocks"][0]["length_samples"], json!(240_000));
    // An arrangement the song does not have is not_found, and an item that ends at a section cannot also play one.
    let r = eng.call(json!({"type": "setlist.save", "setlist": row("long", Value::Null)})).await;
    assert_eq!(code(&r), "not_found", "{r}");
    let r = eng.call(json!({"type": "setlist.save", "setlist": row("short", json!("intro"))})).await;
    assert_eq!(code(&r), "bad_message", "{r}");
    // The push says which block plays and where the playhead is in arrangement time.
    let info = TransportInfo {
        state: wl_core::types::TransportState::Playing,
        song_id: Some("hymn".into()),
        block: Some(BlockInfo { id: "b1".into(), index: 0, count: 1 }),
        arr_position: Some(0),
        arr_length: Some(240_000),
        ..Default::default()
    };
    s.engine.set_transport(info.clone());
    s.engine.push_event(EngineEvent::Transport(info));
    let push = eng.next_type("transport").await;
    assert_eq!(push["block"], json!({"id": "b1", "index": 0, "count": 1}), "{push}");
    assert_eq!((push["arr_position"].clone(), push["arr_length"].clone()), (json!(0), json!(240_000)));
    assert_eq!(eng.fresh_state().await["transport"]["arr_length"], json!(240_000));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_song_save_that_drops_an_arrangement_a_saved_setlist_plays_is_busy() {
    // CORE-API 11, 2026-11-30 player phase 5: the item would play the whole recording instead of its cut, with no
    // error, so the save refuses and names the setlist that plays it (as `song.delete` does).
    let dir = tempfile::tempdir().unwrap();
    let mut song = tiny_song("hymn");
    use wl_core::types::*;
    song.stems.push(Stem {
        id: "drums".into(),
        file: "drums.wav".into(),
        name: "Drums".into(),
        channels: 2,
        role: Some(StemRole::Drums),
        group: Some("drums".into()),
        default_db: 0.0,
        pan: 0.0,
        house: false,
        mute: false,
    });
    song.sections = vec![Section {
        id: "intro".into(),
        kind: SectionKind::Intro,
        label: "Intro".into(),
        start_sample: 0,
        end_sample: 240_000,
    }];
    song.arrangements = vec![Arrangement {
        id: "short".into(),
        name: "Short".into(),
        blocks: vec![ArrangementBlock {
            id: "b1".into(),
            section_id: "intro".into(),
            from_bar: None,
            to_bar: None,
            early_beats: 0,
        }],
    }];
    LibraryStore::open(dir.path().join("library")).unwrap().save_song(&song, None).unwrap();
    let setlist = json!({"schema": 2, "id": "sunday", "name": "Sunday", "items": [
        {"id": "i1", "song_id": "hymn", "count_in_bars": 1, "start_section": null, "transition": "stop",
         "arrangement_id": "short", "notes": ""}]});
    std::fs::write(dir.path().join("library/setlists/sunday.json"), serde_json::to_vec_pretty(&setlist).unwrap())
        .unwrap();
    let s = start(dir.path()).await;
    let mut eng = s.engineer().await;
    assert_ok(&eng.call(json!({"type": "library.set_groups", "groups": [{"id": "drums", "name": "Drums"}]})).await);
    // The song saved again without the arrangement the setlist plays: busy, naming the setlist and the arrangement.
    let mut plain = song.clone();
    plain.arrangements.clear();
    let r = eng.call(json!({"type": "song.save", "song": plain})).await;
    assert_eq!(code(&r), "busy", "{r}");
    let message = r["message"].as_str().unwrap_or_default().to_string();
    assert!(message.contains("Sunday") && message.contains("short"), "{message}");
    // An id that changes drops the old one too.
    let mut renamed = song.clone();
    renamed.arrangements[0].id = "brief".into();
    let r = eng.call(json!({"type": "song.save", "song": renamed})).await;
    assert_eq!(code(&r), "busy", "{r}");
    // Nothing was written: the song still has the arrangement the setlist plays, and the save that keeps it goes.
    let state = eng.fresh_state().await;
    assert_eq!(state["catalog"]["songs"][0]["arrangements"][0]["id"], json!("short"), "{state}");
    assert_ok(&eng.call(json!({"type": "song.save", "song": song})).await);
}
