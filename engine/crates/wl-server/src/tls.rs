//! HTTPS for the PoC (CORE-API section 1): a local CA (installed once on each phone) and a leaf certificate for the
//! PC's host name and LAN addresses, made in-process with rcgen (ring), served with rustls. A real CA plus a leaf,
//! never one self-signed CA:TRUE certificate (docs/research/12: rejected as CaUsedAsEndEntity).
//!
//! Files in `<data>/tls/`: `ca.crt` (DER, served at `/ca.crt`), `ca.pem`, `ca.key.der`, `ca.name`, `leaf.der`,
//! `leaf.key.der`, `leaf.json` (the names it covers and its last day). `--tls-cert`/`--tls-key` use a certificate chain
//! and key from files instead (a leaf signed by this PC's mkcert root, which the owner's phones already trust).

use crate::persist::write_atomic;
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde::{Deserialize, Serialize};
use std::fs;
use std::net::IpAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, thiserror::Error)]
pub enum TlsError {
    #[error("i/o: {0}")]
    Io(#[from] std::io::Error),
    #[error("certificate: {0}")]
    Rcgen(#[from] rcgen::Error),
    #[error("rustls: {0}")]
    Rustls(#[from] rustls::Error),
    #[error("stored key or certificate: {0}")]
    Stored(String),
}

/// The CA (for phones to install) and the server's leaf chain and key.
pub struct TlsMaterial {
    pub ca_pem: String,
    pub ca_der: Vec<u8>,
    pub chain: Vec<CertificateDer<'static>>,
    pub key: PrivateKeyDer<'static>,
}

/// The CA certificate in DER, as served at `/ca.crt`.
pub(crate) const CA_DER: &str = "ca.crt";
const CA_PEM: &str = "ca.pem";
const CA_KEY: &str = "ca.key.der";
const CA_NAME: &str = "ca.name";
const LEAF_DER: &str = "leaf.der";
const LEAF_KEY: &str = "leaf.key.der";
const LEAF_INFO: &str = "leaf.json";
/// Under Apple's 825-day limit for TLS server certificates (our reading of the iOS rule).
const LEAF_DAYS: i64 = 800;
/// A leaf this close to its end is issued again at start.
const RENEW_DAYS: i64 = 30;
const CA_DAYS: i64 = 20 * 365;

/// Whether the HTTPS door has a CA of its own to hand out at `/ca.crt`: `false` after `load_external` (there the
/// certificate comes from `--tls-cert`/`--tls-key`).
pub fn own_ca() -> bool {
    OWN_CA.load(Ordering::Relaxed)
}

static OWN_CA: AtomicBool = AtomicBool::new(true);

#[derive(Serialize, Deserialize, PartialEq)]
struct LeafInfo {
    names: Vec<String>,
    /// Days since 1970-01-01 of its last valid day.
    not_after_day: i64,
}

/// The names the leaf must cover: the host name, `localhost`, 127.0.0.1 and every LAN IPv4 address.
pub fn local_names() -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    if let Some(host) = host_name() {
        names.push(host);
    }
    names.push("localhost".into());
    names.push("127.0.0.1".into());
    match if_addrs::get_if_addrs() {
        Ok(ifaces) => {
            for iface in ifaces {
                if let IpAddr::V4(v4) = iface.ip() {
                    if !v4.is_loopback() && !v4.is_link_local() && !v4.is_unspecified() {
                        names.push(v4.to_string());
                    }
                }
            }
        }
        Err(e) => eprintln!("wedgeless: cannot list the network addresses ({e}); the certificate names only this PC"),
    }
    let mut seen = std::collections::BTreeSet::new();
    names.retain(|n| seen.insert(n.clone()));
    names
}

/// The PC's host name as a DNS label (lowercase), if it is one.
fn host_name() -> Option<String> {
    let raw = std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).ok()?;
    let host = raw.trim().to_ascii_lowercase();
    let ok = !host.is_empty()
        && host.len() <= 63
        && host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && !host.starts_with('-')
        && !host.ends_with('-');
    ok.then_some(host)
}

/// Days since 1970-01-01 (UTC) now.
fn today() -> i64 {
    (SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) / 86_400) as i64
}

/// (year, month, day) of a day number since 1970-01-01 (H. Hinnant's civil_from_days).
pub(crate) fn civil_from_days(days: i64) -> (i32, u8, u8) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    ((if m <= 2 { y + 1 } else { y }) as i32, m as u8, d as u8)
}

/// The current UTC time as an ISO 8601 string, e.g. `2026-11-26T16:32:00Z`.
pub(crate) fn iso_now() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as i64;
    let (y, m, d) = civil_from_days(secs / 86_400);
    let s = secs % 86_400;
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", s / 3600, s / 60 % 60, s % 60)
}

fn set_dates(params: &mut CertificateParams, first_day: i64, last_day: i64) {
    let (y, m, d) = civil_from_days(first_day);
    params.not_before = rcgen::date_time_ymd(y, m, d);
    let (y, m, d) = civil_from_days(last_day);
    params.not_after = rcgen::date_time_ymd(y, m, d);
}

/// The CA's parameters. The subject and key usages must be the same every time: a later leaf is signed by an
/// issuer rebuilt from them and the stored key.
fn ca_params(common_name: &str) -> CertificateParams {
    let mut params = CertificateParams::default();
    params.distinguished_name = rcgen::DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, common_name);
    params.distinguished_name.push(DnType::OrganizationName, "Wedgeless");
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign, KeyUsagePurpose::DigitalSignature];
    let day = today();
    set_dates(&mut params, day - 1, day + CA_DAYS);
    params
}

fn read(dir: &Path, name: &str) -> Result<Vec<u8>, TlsError> {
    fs::read(dir.join(name)).map_err(|e| TlsError::Stored(format!("{}: {e}", dir.join(name).display())))
}

/// `cert` is a certificate and `key` is its private key.
fn pair(cert: &[u8], key: &[u8]) -> bool {
    let chain = vec![CertificateDer::from(cert.to_vec())];
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.to_vec()));
    rustls::sign::CertifiedKey::from_der(chain, key, &rustls::crypto::ring::default_provider()).is_ok()
}

/// The stored leaf and its key, when the server can use them as they are: the same names, not close to their end, one
/// pair. `None`: a new leaf is made.
fn stored_leaf(dir: &Path, names: &[String], day: i64) -> Option<(Vec<u8>, Vec<u8>)> {
    let info: LeafInfo = serde_json::from_slice(&fs::read(dir.join(LEAF_INFO)).ok()?).ok()?;
    let (leaf, key) = (fs::read(dir.join(LEAF_DER)).ok()?, fs::read(dir.join(LEAF_KEY)).ok()?);
    (info.names == names && info.not_after_day - day > RENEW_DAYS && pair(&leaf, &key)).then_some((leaf, key))
}

/// The stored CA's certificate: `ca.crt`, put back from `ca.pem` when it is damaged. `None` when neither is one.
fn ca_cert(dir: &Path) -> Result<Option<Vec<u8>>, TlsError> {
    use rustls::pki_types::pem::PemObject;
    let is_cert = |der: &[u8]| rustls::server::ParsedCertificate::try_from(&CertificateDer::from(der)).is_ok();
    if let Some(der) = fs::read(dir.join(CA_DER)).ok().filter(|der| is_cert(der)) {
        return Ok(Some(der));
    }
    let copy = fs::read(dir.join(CA_PEM)).ok().and_then(|pem| CertificateDer::from_pem_slice(&pem).ok());
    let Some(der) = copy.filter(|der| is_cert(der)) else { return Ok(None) };
    write_atomic(&dir.join(CA_DER), &der)?;
    Ok(Some(der.to_vec()))
}

/// The stored CA's key and name, to sign a leaf with. `None` when there is none yet, or its key is not one or not its
/// certificate's: a new CA is made. A good key whose certificate is gone is an error: a new CA would be one the phones do
/// not trust.
fn stored_ca(dir: &Path) -> Result<Option<(KeyPair, String)>, TlsError> {
    // The key is written last, so a key on disk means the whole CA is there.
    if !dir.join(CA_KEY).is_file() {
        return Ok(None);
    }
    let key = read(dir, CA_KEY)?;
    let signer = match (KeyPair::try_from(key.clone()), ca_cert(dir)?) {
        (Ok(signer), Some(cert)) if pair(&cert, &key) => signer,
        (Ok(_), None) => {
            return Err(TlsError::Stored(format!(
                "{CA_DER} and {CA_PEM} in {} are damaged, the CA's key is good: put one of them back, or delete the folder \
                 for a new CA (the phones install it again)",
                dir.display()
            )))
        }
        _ => {
            eprintln!("wedgeless: the CA in {} cannot be used: a new one is made, install it on the phones again", dir.display());
            return Ok(None);
        }
    };
    let name = String::from_utf8(read(dir, CA_NAME)?).map_err(|e| TlsError::Stored(format!("{CA_NAME}: {e}")))?;
    Ok(Some((signer, name.trim().to_string())))
}

/// Loads the CA from `<data>/tls/` or makes it on the first start (kept, so phones install it once); issues a new leaf
/// whenever `names` changed or the stored one cannot be used. Every file is written whole (CORE-API 11, 2026-12-01).
pub fn load_or_create(data_dir: &Path, names: &[String]) -> Result<TlsMaterial, TlsError> {
    OWN_CA.store(true, Ordering::Relaxed);
    if names.is_empty() {
        return Err(TlsError::Stored("the leaf certificate needs at least one name".into()));
    }
    let dir = data_dir.join("tls");
    fs::create_dir_all(&dir)?;
    let day = today();
    let stored = ca_cert(&dir)?.and_then(|_| stored_leaf(&dir, names, day));
    let (leaf_der, leaf_key) = if let Some(leaf) = stored {
        leaf
    } else {
        let (ca_key, ca_name) = match stored_ca(&dir)? {
            Some(ca) => ca,
            None => {
                let key = KeyPair::generate()?;
                let name = format!("Wedgeless local CA {}", crate::auth::random_hex(4));
                let cert = ca_params(&name).self_signed(&key)?;
                // No leaf of the CA before it may pass for one of this CA.
                match fs::remove_file(dir.join(LEAF_INFO)) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                    _ => {}
                }
                write_atomic(&dir.join(CA_DER), cert.der())?;
                write_atomic(&dir.join(CA_PEM), cert.pem().as_bytes())?;
                write_atomic(&dir.join(CA_NAME), name.as_bytes())?;
                write_atomic(&dir.join(CA_KEY), &key.serialize_der())?;
                (key, name)
            }
        };
        let issuer = Issuer::new(ca_params(&ca_name), ca_key);
        let mut params = CertificateParams::new(names.to_vec())?;
        params.distinguished_name = rcgen::DistinguishedName::new();
        params.distinguished_name.push(DnType::CommonName, names[0].as_str());
        params.is_ca = IsCa::ExplicitNoCa;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        params.use_authority_key_identifier_extension = true;
        set_dates(&mut params, day - 1, day + LEAF_DAYS);
        let key = KeyPair::generate()?;
        let cert = params.signed_by(&key, &issuer)?;
        let der = cert.der().to_vec();
        let key_der = key.serialize_der();
        write_atomic(&dir.join(LEAF_DER), &der)?;
        write_atomic(&dir.join(LEAF_KEY), &key_der)?;
        let info = LeafInfo { names: names.to_vec(), not_after_day: day + LEAF_DAYS };
        write_atomic(&dir.join(LEAF_INFO), &serde_json::to_vec_pretty(&info).map_err(|e| TlsError::Stored(e.to_string()))?)?;
        (der, key_der)
    };
    let ca_der = read(&dir, CA_DER)?;
    let ca_pem = String::from_utf8(read(&dir, CA_PEM)?).map_err(|e| TlsError::Stored(format!("{CA_PEM}: {e}")))?;
    Ok(TlsMaterial {
        ca_pem,
        ca_der: ca_der.clone(),
        chain: vec![CertificateDer::from(leaf_der), CertificateDer::from(ca_der)],
        key: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key)),
    })
}

/// The certificate chain and key from `--tls-cert`/`--tls-key` (PEM) instead of the server's own CA (CORE-API 11):
/// for example a leaf signed by this PC's mkcert root, which the owner's phones already trust. A missing or unreadable
/// file is an error; there is no fallback to the own CA, because the phones would not trust it.
pub fn load_external(cert: &Path, key: &Path) -> Result<TlsMaterial, TlsError> {
    use rustls::pki_types::pem::PemObject;
    let mut chain = Vec::new();
    let items = CertificateDer::pem_file_iter(cert).map_err(|e| named("--tls-cert", cert, e))?;
    for item in items {
        chain.push(item.map_err(|e| named("--tls-cert", cert, e))?);
    }
    if chain.is_empty() {
        return Err(TlsError::Stored(format!("--tls-cert {}: no certificate in it", cert.display())));
    }
    let key = PrivateKeyDer::from_pem_file(key).map_err(|e| named("--tls-key", key, e))?;
    OWN_CA.store(false, Ordering::Relaxed);
    Ok(TlsMaterial { ca_pem: String::new(), ca_der: Vec::new(), chain, key })
}

fn named(flag: &str, path: &Path, e: impl std::fmt::Display) -> TlsError {
    TlsError::Stored(format!("{flag} {}: {e}", path.display()))
}

/// The rustls server config (ring provider, safe default protocol versions, no client auth).
pub fn server_config(material: TlsMaterial) -> Result<Arc<rustls::ServerConfig>, TlsError> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(material.chain, material.key)?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}
