//! `wedgeless --device null`: the real server (its own engine on the silent real-time device) runs with no audio
//! hardware, so the E2E suite and demos can use it (CORE-API 11).
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect(url: String, origin: Option<&str>) -> Ws {
    let mut req = url.into_client_request().unwrap();
    if let Some(origin) = origin {
        req.headers_mut().insert("origin", HeaderValue::from_str(origin).unwrap());
    }
    let t0 = Instant::now();
    loop {
        match tokio_tungstenite::connect_async(req.clone()).await {
            Ok((ws, _)) => return ws,
            Err(e) => {
                assert!(t0.elapsed() < Duration::from_secs(20), "the server never came up: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

async fn next_of(ws: &mut Ws, ty: &str) -> Value {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(10), ws.next()).await.expect("no frame within 10 s");
        if let Some(Ok(Message::Text(t))) = frame {
            let v: Value = serde_json::from_str(t.as_str()).unwrap();
            if v["type"] == ty {
                return v;
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_real_server_runs_on_the_null_device_and_streams_packets_to_a_phone() {
    let dir = tempfile::tempdir().unwrap();
    let (port, http) = (free_port(), free_port());
    let args = wl_server::args::Args {
        data_dir: Some(dir.path().to_path_buf()),
        port,
        http_port: http,
        // 0: any free port; a test never binds UDP 8844 (CORE-API 11, 2026-11-28).
        rtc_port: 0,
        web_dist: None,
        device: Some("null:4x4".into()),
        library: None,
        tls_cert: None,
        tls_key: None,
    };
    // `run` serves until the process stops: the thread ends with the test binary.
    std::thread::spawn(move || {
        let _ = wl_server::run(args);
    });

    let origin = format!("http://127.0.0.1:{http}");
    let mut desk = connect(format!("ws://127.0.0.1:{http}/ws"), Some(&origin)).await;
    desk.send(Message::Text(json!({"v": 1, "type": "hello", "id": 1, "client": {"app": "test", "version": "0", "ua": "t"}}).to_string().into())).await.unwrap();
    let welcome = next_of(&mut desk, "welcome").await;
    assert_eq!(welcome["role"], "engineer", "{welcome}");
    let state = next_of(&mut desk, "state").await;
    assert_eq!(state["device"]["ok"], json!(true), "the null device runs: {}", state["device"]);
    assert_eq!(state["patch"]["device"]["output_name"], "null");
    let outputs = state["patch"]["outputs"].as_array().unwrap();
    assert_eq!(outputs.len(), 2, "a 4 x 4 device: the house mix on 1-2 and listen on 3-4: {outputs:?}");
    assert_eq!(outputs[0]["source"], "house");

    desk.send(Message::Text(json!({"v": 1, "type": "musician.add", "id": 2, "name": "Ana", "role": "musician"}).to_string().into())).await.unwrap();
    let added = loop {
        let v = next_of(&mut desk, "ok").await;
        if v["re"] == 2 {
            break v;
        }
    };
    let ana = added["musician_id"].as_str().unwrap().to_string();
    let password = state["join"]["band_password"].as_str().unwrap().to_string();

    let mut phone = connect(format!("ws://127.0.0.1:{http}/ws"), None).await;
    for msg in [
        json!({"v": 1, "type": "hello", "id": 1, "client": {"app": "test", "version": "0", "ua": "t"}}),
        json!({"v": 1, "type": "join", "id": 2, "musician_id": ana, "password": password}),
        json!({"v": 1, "type": "audio.ticket", "id": 3}),
    ] {
        phone.send(Message::Text(msg.to_string().into())).await.unwrap();
    }
    let ticket = loop {
        let v = next_of(&mut phone, "ok").await;
        if v["re"] == 3 {
            break v["ticket"].as_str().unwrap().to_string();
        }
    };
    let mut audio = connect(format!("ws://127.0.0.1:{http}/audio?ticket={ticket}"), None).await;
    let t0 = Instant::now();
    let mut packets = 0;
    while packets < 150 {
        match tokio::time::timeout(Duration::from_secs(10), audio.next()).await.expect("no audio packet within 10 s") {
            Some(Ok(Message::Binary(_))) => packets += 1,
            Some(Ok(_)) => {}
            other => panic!("the audio socket ended: {other:?}"),
        }
    }
    assert!(t0.elapsed() >= Duration::from_millis(250), "150 packets are 400 ms of audio, at real time: {:?}", t0.elapsed());
}

/// A server process of this test (killed when the test ends).
struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The real server on the silent device, with its data in `data`, its user folder `home` and these two ports.
fn server(data: &Path, home: &Path, port: u16, http: u16) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_wedgeless"));
    cmd.arg("--data-dir").arg(data).args(["--device", "null", "--rtc-port", "0"]);
    cmd.args(["--port", &port.to_string(), "--http-port", &http.to_string()]);
    cmd.env("USERPROFILE", home).stdin(Stdio::null());
    cmd
}

/// The plain door answers an HTTP request.
fn answers(http: u16) -> bool {
    let Ok(mut s) = std::net::TcpStream::connect(("127.0.0.1", http)) else { return false };
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut text = String::new();
    write!(s, "GET / HTTP/1.1\r\nHost: localhost:{http}\r\nConnection: close\r\n\r\n").is_ok()
        && s.read_to_string(&mut text).is_ok()
        && text.starts_with("HTTP/1.1 ")
}

/// Every file under `dir`: its bytes and when it was written.
fn files(dir: &Path) -> BTreeMap<PathBuf, (Vec<u8>, SystemTime)> {
    let mut found = BTreeMap::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files(&path));
        } else {
            let at = std::fs::metadata(&path).unwrap().modified().unwrap();
            found.insert(path.clone(), (std::fs::read(&path).unwrap(), at));
        }
    }
    found
}

#[test]
fn a_second_start_ends_at_once_and_changes_no_file_and_opens_no_device_or_midi_port() {
    // CORE-API 11, 2026-12-01: both ports are bound before a device or MIDI opens and before a file is written. The
    // MIDI port is one this PC does not have: a start that tries to open it says so.
    let (root, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let data = root.path();
    std::fs::write(home.path().join("FlexASIO.toml"), "# the engineer's own\n").unwrap();
    let mut saved = wl_core::types::SavedState::fresh();
    saved.midi.in_port = Some("No Such Wedgeless Port".into());
    wl_server::persist::save(data, &saved).unwrap();
    let (port, http) = (free_port(), free_port());
    let mut first = Server(server(data, home.path(), port, http).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    let t0 = Instant::now();
    while !answers(http) {
        assert!(t0.elapsed() < Duration::from_secs(20), "the first server never came up");
        std::thread::sleep(Duration::from_millis(50));
    }
    // A leaf the next start would make again. Then the files are still: the first server has saved what it saves at start.
    std::fs::remove_file(data.join("tls").join("leaf.json")).unwrap();
    let now = || files(data).into_iter().chain(files(home.path())).collect::<BTreeMap<_, _>>();
    let mut before = now();
    loop {
        std::thread::sleep(Duration::from_millis(600));
        let again = now();
        if again == before {
            break;
        }
        assert!(t0.elapsed() < Duration::from_secs(30), "the first server never stopped writing");
        before = again;
    }

    for (what, p, h) in [("both ports", port, http), ("the HTTPS port", port, free_port()), ("the HTTP port", free_port(), http)] {
        let mut cmd = server(data, home.path(), p, h);
        let mut second = Server(cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap());
        let t0 = Instant::now();
        let status = loop {
            if let Some(status) = second.0.try_wait().unwrap() {
                break status;
            }
            assert!(t0.elapsed() < Duration::from_secs(20), "a second start with {what} taken stays up");
            std::thread::sleep(Duration::from_millis(20));
        };
        let mut said = String::new();
        second.0.stdout.take().unwrap().read_to_string(&mut said).unwrap();
        second.0.stderr.take().unwrap().read_to_string(&mut said).unwrap();
        assert!(!status.success(), "{what} taken: the second start ends with an error: {said}");
        let after = now();
        let changed: BTreeSet<&PathBuf> =
            before.keys().chain(after.keys()).filter(|path| before.get(*path) != after.get(*path)).collect();
        assert!(changed.is_empty(), "{what} taken: the second start wrote {changed:?}");
        assert!(!said.contains("audio device") && !said.contains("MIDI"), "{what} taken: it opened something: {said}");
    }
    assert!(first.0.try_wait().unwrap().is_none() && answers(http), "the first server runs on");
}

#[test]
fn the_probe_child_answers_a_device_check_and_refuses_a_bad_request() {
    // CORE-API 11, 2026-11-30 device check: the child is this exe, and it loads the driver itself. WASAPI only, and a
    // name no device has: a test never loads an ASIO driver and never lists devices.
    let exe = env!("CARGO_BIN_EXE_wedgeless");
    let request = r#"{"op":"open","target":{"device":{"driver":"wasapi","input_name":"No Such Wedgeless Device","output_name":"No Such Wedgeless Device","block":128},"convert":false}}"#;
    let out = std::process::Command::new(exe).arg("--audio-probe").arg(request).output().expect("the probe child runs");
    let text = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = text.lines().filter(|l| l.starts_with("wedgeless-probe ")).collect();
    assert_eq!(lines.len(), 1, "one answer line: {text:?}");
    let answer: Value = serde_json::from_str(&lines[0]["wedgeless-probe ".len()..]).expect("the answer is JSON");
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["reason"], "open_failed", "{answer}");
    assert!(answer["message"].as_str().is_some_and(|m| m.contains("No Such Wedgeless Device")), "{answer}");

    // Through the engine's own call: a device that does not open keeps the reason and the message the child gave
    // (the answer line was printed, so this is not the crashed message).
    let missing = wl_core::types::Device {
        driver: wl_core::types::Driver::Wasapi,
        input_name: "No Such Wedgeless Device".into(),
        output_name: "No Such Wedgeless Device".into(),
        block: 128,
        exclusive: None,
    };
    let command = wl_audio::ProbeCommand { exe: exe.into(), args: vec!["--audio-probe".into()], timeout: Duration::from_secs(10) };
    let err = command.probe(&wl_audio::OpenTarget::of(&missing)).expect_err("no device has that name");
    assert_eq!(err.reason, wl_core::types::DeviceErrorReason::OpenFailed, "{}", err.message);
    assert!(err.message.contains("No Such Wedgeless Device"), "the child's own message: {}", err.message);

    // A request that is not one of ours: a non-zero exit and no answer.
    let out = std::process::Command::new(exe).arg("--audio-probe").arg("not a request").output().expect("the probe child runs");
    assert!(!out.status.success(), "a bad request is refused");
    assert!(!String::from_utf8_lossy(&out.stdout).contains("wedgeless-probe "), "no answer line");
}
