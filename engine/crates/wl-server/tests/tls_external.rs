//! `--tls-cert`/`--tls-key` (CORE-API 11): the HTTPS door serves a certificate chain signed by a CA the phones already
//! trust (this PC's mkcert root on the owner's phones), and `/ca.crt` answers 404 then, because the server has no CA of
//! its own to hand out. The real process is started, so the arguments and the start-time failures are the real ones.

use rcgen::{BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose};
use rustls::pki_types::{CertificateDer, ServerName};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(20);

fn exe() -> &'static str {
    env!("CARGO_BIN_EXE_wedgeless")
}

/// A free local port: bound, read, dropped (the server binds it a moment later).
fn free_port() -> u16 {
    TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port()
}

/// The server in `dir` on these ports, with the silent device and `extra` arguments.
fn command(dir: &Path, port: u16, http: u16, extra: &[&str]) -> Command {
    let mut cmd = Command::new(exe());
    cmd.arg("--data-dir")
        .arg(dir)
        .arg("--port")
        .arg(port.to_string())
        .arg("--http-port")
        .arg(http.to_string())
        .arg("--device")
        .arg("null")
        // 0: any free port; a test never binds UDP 8844 (CORE-API 11, 2026-11-28).
        .arg("--rtc-port")
        .arg("0");
    cmd.args(extra);
    cmd
}

fn ca_params() -> CertificateParams {
    let mut params = CertificateParams::default();
    params.distinguished_name = rcgen::DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, "Wedgeless test CA");
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::DigitalSignature];
    params
}

/// A CA of the test's own and a leaf for localhost signed by it, written as `cert.pem` and `key.pem` in `dir`; the
/// CA's DER, for a client that trusts only this CA.
fn write_ca_and_leaf(dir: &Path) -> CertificateDer<'static> {
    let ca_key = KeyPair::generate().unwrap();
    let ca = ca_params().self_signed(&ca_key).unwrap();
    let mut params = CertificateParams::new(vec!["localhost".to_string()]).unwrap();
    params.distinguished_name = rcgen::DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, "localhost");
    params.is_ca = IsCa::ExplicitNoCa;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let leaf_key = KeyPair::generate().unwrap();
    let leaf = params.signed_by(&leaf_key, &Issuer::new(ca_params(), ca_key)).unwrap();
    std::fs::write(dir.join("cert.pem"), leaf.pem()).unwrap();
    std::fs::write(dir.join("key.pem"), leaf_key.serialize_pem()).unwrap();
    ca.der().clone()
}

/// The server process (killed when the test ends).
struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The server on free ports with these arguments, once its HTTPS door accepts a connection: the port.
fn start(dir: &Path, extra: &[&str]) -> (Server, u16) {
    let (port, http) = (free_port(), free_port());
    let log = std::fs::File::create(dir.join("server.err")).unwrap();
    let child = command(dir, port, http, extra).stdout(Stdio::null()).stderr(Stdio::from(log)).spawn().unwrap();
    let server = Server(child);
    let deadline = Instant::now() + WAIT;
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(
            Instant::now() < deadline,
            "the HTTPS door did not listen within {WAIT:?}: {}",
            std::fs::read_to_string(dir.join("server.err")).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    (server, port)
}

/// The server with these arguments, which must stop at start: its stderr.
fn fails(extra: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    let (port, http) = (free_port(), free_port());
    let out = command(dir.path(), port, http, extra).stdout(Stdio::null()).output().unwrap();
    assert!(!out.status.success(), "the server started with {extra:?}");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// A GET over TLS with a client that trusts only `ca`: the status and the body.
fn get(port: u16, path: &str, ca: CertificateDer<'static>) -> (u16, String) {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(ca).unwrap();
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let tcp = TcpStream::connect(("127.0.0.1", port)).unwrap();
    tcp.set_read_timeout(Some(WAIT)).unwrap();
    let conn = rustls::ClientConnection::new(Arc::new(config), ServerName::try_from("localhost").unwrap()).unwrap();
    let mut s = rustls::StreamOwned::new(conn, tcp);
    write!(s, "GET {path} HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: close\r\n\r\n").unwrap();
    s.flush().unwrap();
    let mut text = String::new();
    s.read_to_string(&mut text).unwrap();
    assert!(text.starts_with("HTTP/1.1 "), "not an HTTP answer: {text}");
    let status = text.split(' ').nth(1).and_then(|c| c.parse().ok()).unwrap_or_else(|| panic!("no status: {text}"));
    (status, text.split_once("\r\n\r\n").map(|(_, body)| body.to_string()).unwrap_or_default())
}

#[test]
fn the_https_door_serves_the_given_chain_and_hands_out_no_ca() {
    let dir = tempfile::tempdir().unwrap();
    let ca = write_ca_and_leaf(dir.path());
    let (cert, key) = (dir.path().join("cert.pem"), dir.path().join("key.pem"));
    let (_server, port) = start(dir.path(), &["--tls-cert", cert.to_str().unwrap(), "--tls-key", key.to_str().unwrap()]);

    // A client that trusts only the test CA: a TLS answer proves the served leaf is signed by it.
    let (status, body) = get(port, "/", ca.clone());
    assert_eq!(status, 404, "there is no --web-dist: {body}");
    assert!(body.contains("web app"), "the answer came from the server: {body}");

    let (status, body) = get(port, "/ca.crt", ca);
    assert_eq!(status, 404, "/ca.crt with a certificate of your own: {body}");
    assert!(!dir.path().join("tls").is_dir(), "the server made a CA of its own");
}

#[test]
fn one_certificate_option_alone_is_an_error_that_names_the_other() {
    let dir = tempfile::tempdir().unwrap();
    let cert = dir.path().join("cert.pem");
    let key = dir.path().join("key.pem");
    let err = fails(&["--tls-cert", cert.to_str().unwrap()]);
    assert!(err.contains("--tls-key"), "the message names the missing option: {err}");
    let err = fails(&["--tls-key", key.to_str().unwrap()]);
    assert!(err.contains("--tls-cert"), "the message names the missing option: {err}");
}

#[test]
fn a_certificate_or_key_that_is_not_there_or_not_a_certificate_stops_the_start() {
    let dir = tempfile::tempdir().unwrap();
    write_ca_and_leaf(dir.path());
    let (cert, key) = (dir.path().join("cert.pem"), dir.path().join("key.pem"));

    let missing = dir.path().join("no-such-cert.pem");
    let err = fails(&["--tls-cert", missing.to_str().unwrap(), "--tls-key", key.to_str().unwrap()]);
    assert!(err.contains("no-such-cert.pem"), "the message names the file: {err}");
    assert!(err.contains("--tls-cert"), "the message names the option: {err}");

    let missing = dir.path().join("no-such-key.pem");
    let err = fails(&["--tls-cert", cert.to_str().unwrap(), "--tls-key", missing.to_str().unwrap()]);
    assert!(err.contains("no-such-key.pem"), "the message names the file: {err}");
    assert!(err.contains("--tls-key"), "the message names the option: {err}");

    let rubbish = dir.path().join("rubbish.pem");
    std::fs::write(&rubbish, "not a certificate\n").unwrap();
    let err = fails(&["--tls-cert", rubbish.to_str().unwrap(), "--tls-key", key.to_str().unwrap()]);
    assert!(err.contains("rubbish.pem"), "the message names the file: {err}");
    // Never made again: it is not the server's (CORE-API 11, 2026-12-01).
    assert_eq!(std::fs::read_to_string(&rubbish).unwrap(), "not a certificate\n");
}

#[test]
fn an_own_leaf_or_key_that_cannot_be_used_is_made_again_and_the_https_door_serves_it() {
    // CORE-API 11, 2026-12-01: a crash or a full disk left a file that is no certificate or key, or not the pair's.
    let dir = tempfile::tempdir().unwrap();
    let tls = dir.path().join("tls");
    drop(start(dir.path(), &[]));
    let ca = std::fs::read(tls.join("ca.crt")).unwrap();
    let half = |name: &str| std::fs::read(tls.join(name)).map(|b| b[..b.len() / 2].to_vec()).unwrap();
    let broken = [
        ("leaf.der", Vec::new()),
        ("leaf.der", half("leaf.der")),
        ("leaf.key.der", Vec::new()),
        ("leaf.key.der", half("leaf.key.der")),
        ("leaf.key.der", KeyPair::generate().unwrap().serialize_der()),
        ("leaf.json", b"{".to_vec()),
        // The CA's key is needed only to sign: the leaf it signed is served on.
        ("ca.key.der", Vec::new()),
    ];
    for (name, bytes) in broken {
        std::fs::write(tls.join(name), &bytes).unwrap();
        let (_server, port) = start(dir.path(), &[]);
        let (status, _) = get(port, "/", CertificateDer::from(ca.clone()));
        assert_eq!(status, 404, "{name} with {} bytes: a phone with the CA gets an answer", bytes.len());
        assert!(std::fs::read(tls.join("ca.crt")).unwrap() == ca, "{name}: the phones' CA stays");
    }

    // A leaf is due and the CA's key cannot sign one: a new CA, which the phones install again.
    std::fs::remove_file(tls.join("leaf.json")).unwrap();
    let (_server, port) = start(dir.path(), &[]);
    let new_ca = std::fs::read(tls.join("ca.crt")).unwrap();
    assert!(new_ca != ca, "the CA is made again with its key");
    assert_eq!(get(port, "/", CertificateDer::from(new_ca)).0, 404, "the door serves a leaf of the new CA");
}

#[test]
fn a_damaged_ca_certificate_never_costs_the_phones_their_ca() {
    // CORE-API 11, 2026-12-01: the CA the phones trust stays while its key is good.
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join("tls").join(name);
    let load = |names: &[&str]| wl_server::tls::load_or_create(dir.path(), &names.iter().map(|n| n.to_string()).collect::<Vec<_>>());
    let made = load(&["localhost"]).unwrap();
    let key = std::fs::read(path("ca.key.der")).unwrap();

    std::fs::write(path("ca.crt"), b"").unwrap();
    let again = load(&["localhost", "10.0.0.9"]).unwrap();
    assert!(again.ca_der == made.ca_der && std::fs::read(path("ca.key.der")).unwrap() == key, "a new leaf of the same CA");
    std::fs::write(path("ca.crt"), b"").unwrap();
    assert!(load(&["localhost", "10.0.0.9"]).unwrap().ca_der == made.ca_der, "the stored leaf of the same CA");

    let pem = std::fs::read(path("ca.pem")).unwrap();
    std::fs::write(path("ca.crt"), b"").unwrap();
    std::fs::write(path("ca.pem"), b"").unwrap();
    assert!(load(&["localhost"]).is_err(), "both copies are gone: said, never a new CA");
    assert!(std::fs::read(path("ca.key.der")).unwrap() == key, "the key is kept");
    std::fs::write(path("ca.pem"), pem).unwrap();
    assert!(load(&["localhost"]).unwrap().ca_der == made.ca_der, "a copy put back is the same CA");
}

#[test]
fn the_own_tls_files_are_replaced_whole() {
    // CORE-API 11, 2026-12-01: what reads a file while a new leaf is made has the whole old one.
    let dir = tempfile::tempdir().unwrap();
    let names = ["leaf.der", "leaf.key.der", "leaf.json"];
    wl_server::tls::load_or_create(dir.path(), &["localhost".into()]).unwrap();
    let path = |name: &str| dir.path().join("tls").join(name);
    let old: Vec<Vec<u8>> = names.iter().map(|n| std::fs::read(path(n)).unwrap()).collect();
    let open: Vec<std::fs::File> = names.iter().map(|n| std::fs::File::open(path(n)).unwrap()).collect();
    wl_server::tls::load_or_create(dir.path(), &["localhost".into(), "127.0.0.1".into()]).unwrap();
    for ((name, mut reader), was) in names.iter().zip(open).zip(old) {
        let mut seen = Vec::new();
        reader.read_to_end(&mut seen).unwrap();
        assert!(seen == was, "{name}: its reader sees another file");
        assert!(std::fs::read(path(name)).unwrap() != was, "{name} was made again");
    }
}
