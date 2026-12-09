//! End to end (CORE-API 2-8, ROUTING 1-2, SONG-PACKAGE 4): the real server (TLS, `/ws`, `/audio`) over the real
//! wl-audio engine on a NullBackend that a pump thread drives at about real time, with WebSocket clients for the desk,
//! a leader phone and a musician phone, and a generated two-stem song (click + drums) in a temp library.

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use wl_audio::{spawn_engine, EngineConfig, EngineHandle, NullBackend, NullDriver};
use wl_core::packet::{self, FLAG_SILENCE};
use wl_core::types::*;
use wl_server::app::{self, AppState};
use wl_server::library::LibraryStore;
use wl_server::{persist, tls};

const WAIT: Duration = Duration::from_secs(20);
const BLOCK: usize = 128;
const INS: u32 = 16;
const OUTS: usize = 32;
const SONG: &str = "e2e-song";
const SET: &str = "e2e-set";
/// 240 bpm in 4/4: a beat is 12 000 samples, a bar 48 000 (1 s).
const BEAT: usize = 12_000;
const VERSE_AT: u64 = 2 * 48_000;
const LENGTH: u64 = 30 * 48_000;

fn write_wav(path: &Path, f: impl Fn(usize) -> f32) {
    let spec = hound::WavSpec { channels: 1, sample_rate: 48_000, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
    let mut w = hound::WavWriter::create(path, spec).unwrap();
    for i in 0..LENGTH as usize {
        w.write_sample(f(i)).unwrap();
    }
    w.finalize().unwrap();
}

fn stem(id: &str, role: StemRole, group: Option<&str>, house: bool) -> Stem {
    Stem {
        id: id.into(),
        file: format!("{id}.wav"),
        name: id.into(),
        channels: 1,
        role: Some(role),
        group: group.map(str::to_string),
        default_db: 0.0,
        pan: 0.0,
        house,
        mute: false,
    }
}

/// The song (intro bar 1-2, verse after), its stems (a click pulse on every beat, drums a 110 Hz sine) and a setlist
/// with a one-bar count-in.
fn write_song(library: &Path) {
    let section = |id: &str, kind, start, end| Section { id: id.into(), kind, label: id.into(), start_sample: start, end_sample: end };
    let song = Song {
        schema: 1,
        id: SONG.into(),
        title: "End to end".into(),
        artist: String::new(),
        key: Some("G".into()),
        sample_rate: 48_000,
        length_samples: LENGTH,
        first_downbeat_sample: 0,
        tempo_map: vec![TempoEntry { at_sample: 0, bpm: 240.0, ts: TimeSig(4, 4) }],
        stems: vec![stem("click", StemRole::Click, None, false), stem("drums", StemRole::Drums, Some("drums"), true)],
        sections: vec![section("intro", SectionKind::Intro, 0, VERSE_AT), section("verse", SectionKind::Verse, VERSE_AT, LENGTH)],
        midi: SongMidi { program: None },
        source: SongSource { kind: SongSourceKind::Import, from: "generated".into(), imported_at: "2026-11-26".into() },
        arrangements: Vec::new(),
    };
    let dir = library.join("songs").join(SONG);
    std::fs::create_dir_all(dir.join("stems")).unwrap();
    std::fs::write(dir.join("song.json"), serde_json::to_vec_pretty(&song).unwrap()).unwrap();
    write_wav(&dir.join("stems").join("click.wav"), |f| if f % BEAT < 200 { 0.5 } else { 0.0 });
    write_wav(&dir.join("stems").join("drums.wav"), |f| (0.5 * (std::f64::consts::TAU * 110.0 * f as f64 / 48_000.0).sin()) as f32);
    let item = SetlistItem {
        id: "i1".into(),
        song_id: SONG.into(),
        count_in_bars: 1,
        start_section: None,
        transition: Transition::Stop,
        transition_ms: None,
        end_section: None,
        arrangement_id: None,
        notes: String::new(),
    };
    let setlist = Setlist { schema: 1, id: SET.into(), name: "Rehearsal".into(), items: vec![item] };
    std::fs::write(library.join("setlists").join(format!("{SET}.json")), serde_json::to_vec_pretty(&setlist).unwrap()).unwrap();
}

/// Drives the NullBackend from its own thread at about real time (8 blocks every 21.3 ms) and keeps each output's
/// peak. While paused it renders nothing, so the test can render an exact number of blocks itself.
struct Pump {
    driver: NullDriver,
    paused: Arc<Mutex<bool>>,
    stop: Arc<AtomicBool>,
    peaks: Arc<Mutex<Vec<f32>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

fn note_peaks(peaks: &Mutex<Vec<f32>>, out: &[f32]) {
    let mut p = peaks.lock().unwrap();
    for frame in out.chunks(OUTS) {
        for (ch, x) in frame.iter().enumerate() {
            p[ch] = p[ch].max(x.abs());
        }
    }
}

impl Pump {
    fn start(driver: NullDriver) -> Pump {
        let paused = Arc::new(Mutex::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let peaks = Arc::new(Mutex::new(vec![0.0; OUTS]));
        let (d, pa, st, pk) = (driver.clone(), paused.clone(), stop.clone(), peaks.clone());
        let thread = std::thread::spawn(move || {
            const CHUNK: usize = 8;
            let period = Duration::from_secs_f64((CHUNK * BLOCK) as f64 / 48_000.0);
            let mut next = Instant::now();
            while !st.load(Ordering::Acquire) {
                {
                    // Held while rendering: `pause` returns only between two renders.
                    let paused = pa.lock().unwrap();
                    if *paused {
                        next = Instant::now();
                    } else {
                        let out = d.render(CHUNK, &[]);
                        note_peaks(&pk, &out);
                        next += period;
                    }
                }
                let now = Instant::now();
                if next > now {
                    std::thread::sleep(next - now);
                } else {
                    std::thread::sleep(Duration::from_millis(1));
                    if now - next > Duration::from_millis(100) {
                        next = now;
                    }
                }
            }
        });
        Pump { driver, paused, stop, peaks, thread: Some(thread) }
    }

    fn pause(&self, on: bool) {
        *self.paused.lock().unwrap() = on;
    }

    /// Renders exactly `blocks` engine blocks (the pump must be paused).
    async fn render(&self, blocks: usize) {
        let driver = self.driver.clone();
        let peaks = self.peaks.clone();
        tokio::task::spawn_blocking(move || {
            let out = driver.render(blocks, &[]);
            assert_eq!(out.len(), blocks * BLOCK * OUTS, "the device is running");
            note_peaks(&peaks, &out);
        })
        .await
        .unwrap();
    }

    /// Each output's peak since the last call.
    fn take_peaks(&self) -> Vec<f32> {
        std::mem::replace(&mut *self.peaks.lock().unwrap(), vec![0.0; OUTS])
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            t.join().unwrap();
        }
    }
}

struct Rig {
    port: u16,
    engine: EngineHandle,
    pump: Pump,
    ca: Vec<u8>,
    app: Arc<AppState>,
}

/// The server on 127.0.0.1:<ephemeral> over the data folder `dir`, its engine idle (no device saved).
async fn start(dir: &Path) -> Rig {
    let library = LibraryStore::open(dir.join("library")).unwrap();
    write_song(library.root());
    let catalog = Arc::new(library.catalog().unwrap().0);
    let saved = SavedState::fresh();
    let (backend, driver) = NullBackend::new(INS, OUTS as u32);
    let config = EngineConfig {
        block_frames: BLOCK as u32,
        state: saved.clone(),
        catalog,
        library: library.root().to_path_buf(),
        phone_queue: 100_000,
        report_queue: 4096,
    };
    let engine = spawn_engine(config, backend).unwrap();
    let material = tls::load_or_create(dir, &["localhost".to_string(), "127.0.0.1".to_string()]).unwrap();
    let ca = material.ca_der.clone();
    let tls_config = tls::server_config(material).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let origins = vec![format!("https://localhost:{port}"), format!("https://127.0.0.1:{port}")];
    let app = Arc::new(AppState::new(dir.to_path_buf(), saved, library, Arc::new(engine.clone()), origins));
    tokio::spawn(app::serve_listener(app::router(app.clone(), None), listener, tls_config));
    Rig { port, engine, pump: Pump::start(driver), ca, app }
}

impl Rig {
    fn origin(&self) -> String {
        format!("https://localhost:{}", self.port)
    }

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

    /// A `/ws` client whose socket task pings every 2 s (the server drops a socket after 6 s without one).
    async fn client(&self, origin: Option<&str>) -> Client {
        let mut req = format!("wss://localhost:{}/ws", self.port).into_client_request().unwrap();
        if let Some(origin) = origin {
            req.headers_mut().insert("origin", HeaderValue::from_str(origin).unwrap());
        }
        let (mut ws, _) = tokio_tungstenite::client_async(req, self.tls().await).await.unwrap();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
        let (in_tx, in_rx) = mpsc::unbounded_channel::<Value>();
        tokio::spawn(async move {
            let mut ping = tokio::time::interval(Duration::from_secs(2));
            loop {
                let send = tokio::select! {
                    out = out_rx.recv() => match out {
                        Some(v) => v,
                        None => break,
                    },
                    _ = ping.tick() => json!({"v": 1, "type": "ping", "t_client": 1}),
                    frame = ws.next() => match frame {
                        Some(Ok(Message::Text(t))) => {
                            let v: Value = serde_json::from_str(t.as_str()).unwrap();
                            if v["type"] != "pong" && in_tx.send(v).is_err() {
                                break;
                            }
                            continue;
                        }
                        Some(Ok(_)) => continue,
                        _ => break,
                    },
                };
                if ws.send(Message::Text(send.to_string().into())).await.is_err() {
                    break;
                }
            }
        });
        Client { out: out_tx, rx: in_rx, next_id: 100, seen: VecDeque::new() }
    }

    /// A phone joined to `musician_id` with the band password and the `state` it got.
    async fn phone(&self, musician_id: &str) -> (Client, Value) {
        let mut c = self.client(None).await;
        c.hello(None).await;
        let password = self.app.snapshot().band_password.expect("the server always has a band password");
        assert_ok(&c.call(json!({"type": "join", "musician_id": musician_id, "password": password})).await);
        let state = c.next_type("state").await;
        (c, state)
    }

    /// `/audio?ticket=`: a task reads every packet into the returned stream.
    async fn audio(&self, ticket: &str) -> Audio {
        let req = format!("wss://localhost:{}/audio?ticket={ticket}", self.port).into_client_request().unwrap();
        let (mut ws, _) = tokio_tungstenite::client_async(req, self.tls().await).await.unwrap();
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Some(Ok(msg)) = ws.next().await {
                if let Message::Binary(bytes) = msg {
                    let (h, pcm) = packet::decode(&bytes).expect("a valid packet");
                    let peak = pcm.chunks_exact(2).map(|s| i16::from_le_bytes([s[0], s[1]]).unsigned_abs()).max().unwrap_or(0);
                    if tx.send(Pkt { seq: h.seq, flags: h.flags, peak }).is_err() {
                        break;
                    }
                }
            }
        });
        Audio { rx }
    }
}

struct Client {
    out: mpsc::UnboundedSender<Value>,
    rx: mpsc::UnboundedReceiver<Value>,
    next_id: i64,
    seen: VecDeque<Value>,
}

impl Client {
    fn send(&self, v: Value) {
        self.out.send(v).expect("the socket task runs");
    }

    async fn read(&mut self) -> Value {
        tokio::time::timeout(WAIT, self.rx.recv()).await.expect("no frame within 20 s").expect("the socket closed")
    }

    /// The first frame (already seen or new, within 20 s) that `want` picks; the others are kept.
    async fn wait_for(&mut self, want: impl Fn(&Value) -> bool) -> Value {
        if let Some(i) = self.seen.iter().position(&want) {
            return self.seen.remove(i).unwrap();
        }
        let t0 = Instant::now();
        loop {
            assert!(t0.elapsed() < WAIT, "the frame did not come within 20 s");
            let v = self.read().await;
            if want(&v) {
                return v;
            }
            self.seen.push_back(v);
        }
    }

    async fn next_type(&mut self, ty: &str) -> Value {
        self.wait_for(|v| v["type"] == ty).await
    }

    async fn call(&mut self, mut v: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        v["v"] = json!(1);
        v["id"] = json!(id);
        self.send(v);
        self.wait_for(|m| m["re"] == json!(id) && (m["type"] == "ok" || m["type"] == "error")).await
    }

    async fn hello(&mut self, token: Option<&str>) -> Value {
        self.send(json!({"v": 1, "type": "hello", "client": {"app": "e2e", "version": "0", "ua": "test"}, "token": token}));
        self.next_type("welcome").await
    }

    /// A `state` sent after now.
    async fn fresh_state(&mut self) -> Value {
        self.send(json!({"v": 1, "type": "hello", "client": {"app": "e2e", "version": "0", "ua": "test"}}));
        while self.read().await["type"] != "welcome" {}
        self.seen.clear();
        self.next_type("state").await
    }
}

#[derive(Clone, Copy, Debug)]
struct Pkt {
    seq: u32,
    flags: u8,
    /// Largest |s16| sample (0 for a silence packet).
    peak: u16,
}

struct Audio {
    rx: mpsc::UnboundedReceiver<Pkt>,
}

impl Audio {
    async fn next(&mut self) -> Pkt {
        tokio::time::timeout(WAIT, self.rx.recv()).await.expect("no packet within 20 s").expect("/audio closed")
    }

    /// The last packet before a 300 ms pause in the stream.
    async fn drain(&mut self) -> Option<Pkt> {
        let mut last = None;
        while let Ok(Some(p)) = tokio::time::timeout(Duration::from_millis(300), self.rx.recv()).await {
            last = Some(p);
        }
        last
    }

    /// Packets until one that `want` picks (within 20 s).
    async fn until(&mut self, want: impl Fn(&Pkt) -> bool) -> Pkt {
        let t0 = Instant::now();
        loop {
            assert!(t0.elapsed() < WAIT, "no such packet within 20 s");
            let p = self.next().await;
            if want(&p) {
                return p;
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

async fn add(desk: &mut Client, name: &str, role: &str) -> String {
    let r = desk.call(json!({"type": "musician.add", "name": name, "role": role})).await;
    assert_ok(&r);
    r["musician_id"].as_str().unwrap().to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rehearsal_runs_end_to_end_on_the_real_engine() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = start(dir.path()).await;

    // The desk on this PC; with no device chosen the engine runs idle.
    let mut desk = rig.client(Some(&rig.origin())).await;
    assert_eq!(desk.hello(None).await["role"], "engineer");
    let state = desk.next_type("state").await;
    assert_eq!(state["device"]["ok"], false, "no device yet: {}", state["device"]);
    assert_eq!(state["catalog"]["songs"][0]["id"], SONG, "{}", state["catalog"]);
    assert!(state["join"]["url"].as_str().is_some_and(|u| u.starts_with("https://")), "{}", state["join"]);
    assert!(state["library_groups"].is_array() && state["devices"].is_array() && state["midi_ports"]["in"].is_array());
    let song = desk.call(json!({"type": "song.get", "song_id": SONG})).await;
    assert_eq!(song["song"]["sections"][1]["id"], "verse", "{song}");
    assert_ok(&desk.call(json!({"type": "pins.set", "leader_pin": "482913"})).await);
    let ana = add(&mut desk, "Ana", "leader").await;
    let bob = add(&mut desk, "Bob", "musician").await;

    // The leader signs in; play needs a running device.
    let (mut leader, _) = rig.phone(&ana).await;
    assert_ok(&leader.call(json!({"type": "pin", "role": "leader", "pin": "482913"})).await);
    let lstate = leader.next_type("state").await;
    assert!(lstate["catalog"]["songs"].is_array() && lstate["group_levels"].is_object(), "{lstate}");
    assert_ok(&leader.call(json!({"type": "setlist.select", "setlist_id": SET, "index": 0})).await);
    let r = leader.call(json!({"type": "transport.play"})).await;
    assert_eq!(code(&r), "device_error", "{r}");

    // The desk picks the device.
    let device = json!({"driver": "asio", "input_name": "Null", "output_name": "Null", "block": 128});
    assert_ok(&desk.call(json!({"type": "device.select", "device": device})).await);
    assert_eq!(desk.fresh_state().await["device"]["ok"], true);

    // A phone joins and starts audio: one packet per engine block (375 per second of engine time), numbered in order.
    let (mut phone, pstate) = rig.phone(&bob).await;
    let sources = pstate["sources"].as_array().expect("a phone's state lists its sources");
    assert!(sources.iter().any(|s| s["source"] == "grp:drums" && s["name"] == "Drums"), "{pstate}");
    let ticket = phone.call(json!({"type": "audio.ticket"})).await["ticket"].as_str().unwrap().to_string();
    let mut audio = rig.audio(&ticket).await;
    let first = audio.next().await;
    rig.pump.pause(true);
    // The pause can land before a second packet was sent: the first one then is the last.
    let last = audio.drain().await.unwrap_or(first).seq;
    rig.pump.render(375).await;
    let mut seqs = Vec::new();
    for _ in 0..375 {
        seqs.push(audio.next().await.seq);
    }
    let expected: Vec<u32> = (1..=375).map(|i| last.wrapping_add(i)).collect();
    assert_eq!(seqs, expected, "375 packets for 375 blocks, sequence +1 each");
    assert!(audio.drain().await.is_none(), "no packet without an engine block");
    rig.pump.pause(false);

    // The leader plays the setlist item: count-in, then playing, then the next section.
    assert_ok(&leader.call(json!({"type": "transport.play"})).await);
    let t = leader.wait_for(|v| v["type"] == "transport" && v["state"] == "count_in").await;
    assert_eq!(t["by"], "Ana (leader)");
    assert_eq!(t["song_id"], SONG);
    leader.wait_for(|v| v["type"] == "transport" && v["state"] == "playing" && v["section_id"] == "intro").await;
    leader.wait_for(|v| v["type"] == "transport" && v["state"] == "playing" && v["section_id"] == "verse").await;
    audio.until(|p| p.flags & FLAG_SILENCE == 0 && p.peak > 0).await;
    let m = desk.wait_for(|v| v["type"] == "meters" && v["groups"]["drums"].is_number()).await;
    assert!(m["mixes"][&bob].as_array().is_some_and(|lr| lr.len() == 2) && m["limiter_gr"][&bob].is_number(), "{m}");

    // Click on a house output: refused until the confirm, then it reaches the output.
    let mut patch = desk.fresh_state().await["patch"].clone();
    patch["outputs"].as_array_mut().unwrap().push(json!({"out": 9, "stereo": false, "kind": "house", "source": "click"}));
    let r = desk.call(json!({"type": "routing.set", "patch": patch})).await;
    assert_eq!(code(&r), "needs_confirm");
    assert_eq!(r["outputs"], json!([9]));
    // Engine time, not wall time: the pump can fall behind on a loaded PC, and a click pulse comes every 250 ms of it.
    rig.pump.pause(true);
    rig.pump.take_peaks();
    rig.pump.render(200).await;
    let peaks = rig.pump.take_peaks();
    assert_eq!(peaks[8], 0.0, "no click on house output 9 before the confirm");
    assert!(peaks[0] > 0.0, "drums on house output 1 (grp:drums)");
    assert_ok(&desk.call(json!({"type": "routing.confirm", "token": r["token"]})).await);
    rig.pump.render(200).await;
    assert!(rig.pump.take_peaks()[8] > 0.1, "the confirmed click reaches house output 9");
    rig.pump.pause(false);

    // Fade all ears: the phone goes silent.
    audio.until(|p| p.peak > 0).await;
    assert_ok(&desk.call(json!({"type": "fade_all_ears"})).await);
    let mut silent = 0;
    while silent < 100 {
        silent = if audio.next().await.peak == 0 { silent + 1 } else { 0 };
    }

    let r = desk.call(json!({"type": "strip.set_fx_send", "input": 1, "fx": "reverb", "db": -6.0})).await;
    assert_ok(&r);
    assert_eq!(r["applied_db"], json!(-6.0));

    rig.pump.stop();
    let engine = rig.engine.clone();
    tokio::task::spawn_blocking(move || engine.shutdown()).await.unwrap();
}

/// Waits (up to 3 s) until state.json names this device.
async fn saved_device(dir: &Path, name: &str) {
    let t0 = Instant::now();
    loop {
        let saved = persist::load(dir).unwrap().and_then(|s| s.patch).map(|p| p.device.output_name);
        if saved.as_deref() == Some(name) {
            return;
        }
        assert!(t0.elapsed() < Duration::from_secs(3), "state.json names {saved:?}, not {name:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Waits (up to `secs`) until the engine's device is (or is not) running.
async fn device_ok(engine: &EngineHandle, ok: bool, secs: u64) {
    let t0 = Instant::now();
    while engine.device().ok != ok {
        assert!(t0.elapsed() < Duration::from_secs(secs), "the device is not {} within {secs} s", if ok { "up" } else { "down" });
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_saved_device_is_always_the_one_the_engine_runs_or_retries() {
    // CORE-API 11 (2026-11-27): a chosen device that does not open while another runs is dropped; when none ran, it is
    // saved and retried every 2 s.
    let dir = tempfile::tempdir().unwrap();
    let mut rig = start(dir.path()).await;
    let mut desk = rig.client(Some(&rig.origin())).await;
    desk.hello(None).await;
    let device = |name: &str| json!({"driver": "asio", "input_name": name, "output_name": name, "block": 128});
    assert_ok(&desk.call(json!({"type": "device.select", "device": device("Null")})).await);
    saved_device(dir.path(), "Null").await;

    // Null runs: Missing does not open, so it is dropped with an alert and the engine goes back to Null.
    rig.pump.driver.refuse("Missing");
    let r = desk.call(json!({"type": "device.select", "device": device("Missing")})).await;
    assert_eq!((code(&r), r["reason"].as_str()), ("device_error", Some("open_failed")), "{r}");
    let alert = desk.wait_for(|v| v["type"] == "alert" && v["text"].as_str().is_some_and(|t| t.contains("Missing"))).await;
    assert_eq!(alert["level"], "danger", "{alert}");
    let state = desk.fresh_state().await;
    assert_eq!(state["device"]["ok"], true, "{}", state["device"]);
    assert_eq!(state["patch"]["device"]["output_name"], "Null");
    // Past the 2 s retry and the 200 ms save: the engine never retried Missing and state.json still names Null.
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(rig.engine.device().ok, "the engine stays on Null");
    assert_eq!(rig.engine.selected_device().map(|d| d.output_name).as_deref(), Some("Null"));
    saved_device(dir.path(), "Null").await;

    // Null is lost, so no device runs: Spare does not open yet, it is saved and retried every 2 s until it opens.
    rig.pump.driver.lose_device();
    device_ok(&rig.engine, false, 5).await;
    let r = desk.call(json!({"type": "device.select", "device": device("Spare")})).await;
    assert_eq!(code(&r), "device_error", "{r}");
    saved_device(dir.path(), "Spare").await;
    assert_eq!(rig.engine.selected_device().map(|d| d.output_name).as_deref(), Some("Spare"));
    rig.pump.driver.restore_device();
    device_ok(&rig.engine, true, 6).await;
    assert_eq!(rig.engine.selected_device().map(|d| d.output_name).as_deref(), Some("Spare"));
    assert_eq!(desk.fresh_state().await["patch"]["device"]["output_name"], "Spare");
    saved_device(dir.path(), "Spare").await;

    rig.pump.stop();
    let engine = rig.engine.clone();
    tokio::task::spawn_blocking(move || engine.shutdown()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_first_patch_whose_device_does_not_open_is_saved_with_the_device_the_engine_retries() {
    // CORE-API 11 (2026-11-27): the saved device is always the one the engine runs or retries, also when the first
    // device comes in with `routing.set` (no patch yet, so no device ran).
    let dir = tempfile::tempdir().unwrap();
    let mut rig = start(dir.path()).await;
    let mut desk = rig.client(Some(&rig.origin())).await;
    desk.hello(None).await;
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../docs/contracts/fixtures/patch-valid.json");
    let mut patch: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    patch["device"] = json!({"driver": "asio", "input_name": "Missing", "output_name": "Missing", "block": 128});
    rig.pump.driver.refuse("Missing");
    let r = desk.call(json!({"type": "routing.set", "patch": patch})).await;
    assert_eq!(code(&r), "device_error", "{r}");
    assert_eq!(rig.engine.selected_device().map(|d| d.output_name).as_deref(), Some("Missing"), "the engine retries it");
    saved_device(dir.path(), "Missing").await;
    assert_eq!(desk.fresh_state().await["patch"]["device"]["output_name"], "Missing");

    rig.pump.stop();
    let engine = rig.engine.clone();
    tokio::task::spawn_blocking(move || engine.shutdown()).await.unwrap();
}
