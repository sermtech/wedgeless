//! The command line.
use std::path::PathBuf;

/// The engine's HTTPS port (CORE-API 1); never 8765.
pub const DEFAULT_PORT: u16 = 8843;
/// The plain HTTP door (CORE-API 11): the same pages and sockets without TLS; never 8765.
pub const DEFAULT_HTTP_PORT: u16 = 8842;
/// The UDP port WebRTC audio uses (`rtc.offer`, CORE-API 11, 2026-11-28); one socket for every phone.
pub const DEFAULT_RTC_PORT: u16 = 8844;

pub const USAGE: &str = "usage: wedgeless [--supervise] [--data-dir <dir>] [--port <port>] [--http-port <port>] [--rtc-port <port>] [--web-dist <dir>] [--library <dir>] [--device <name>] [--tls-cert <pem> --tls-key <pem>]

  --data-dir <dir>    state.json, tls/ and the default library (default: %LOCALAPPDATA%/Wedgeless)
  --port <port>       the HTTPS port for /, /desk, /ws and /audio (default: 8843; never 8765)
  --http-port <port>  the plain HTTP door with the same pages and sockets, for phones without the certificate
                      (default: 8842; never 8765; not encrypted: band WiFi only)
  --rtc-port <port>   the one UDP port for audio over WebRTC (`rtc.offer`), with host candidates for this PC's LAN
                      addresses and 127.0.0.1 (default: 8844; 0 = any free port, for tests; never 8765)
  --web-dist <dir>    the built web app (web/dist), served at / (phone) and /desk
  --library <dir>     the library folder for this run (saved as the library path)
  --device <name>     the audio device to open instead of the saved one (an ASIO driver or WASAPI device name);
                      with no device the engine waits and the desk chooses one. `null` is a silent device with no
                      hardware (32 inputs, 32 outputs) that runs in real time, for tests and demos; `null:<in>x<out>`
                      sets its channel counts (for example `null:2x2`)
  --tls-cert <pem>    the certificate chain for the HTTPS door, with its key: a leaf signed by a CA the phones already
                      trust (scripts/mkcert-leaf.sh makes one), instead of the server's own CA; /ca.crt then answers
                      404, because the server has no CA of its own to hand out
  --tls-key <pem>     the private key (PEM) of --tls-cert; give both or neither
  --supervise         run the whole line again as a child and start it again after a crash (5 times in 5 minutes)
  -h, --help          this text";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Args {
    /// `None` = `persist::default_data_dir()` (%LOCALAPPDATA%/Wedgeless).
    pub data_dir: Option<PathBuf>,
    /// HTTPS.
    pub port: u16,
    /// The plain HTTP door.
    pub http_port: u16,
    /// The UDP port for WebRTC audio: 0 = any free port.
    pub rtc_port: u16,
    /// The built web app (`web/dist`): `/` and `/desk` are served from here.
    pub web_dist: Option<PathBuf>,
    /// A device name to open instead of the saved `patch.device` (an ASIO driver name).
    pub device: Option<String>,
    /// The library folder for this run (saved as `library_path`, as `library.set_path` does); `None` = the saved
    /// path, else `<data>/library`.
    pub library: Option<PathBuf>,
    /// `--tls-cert`: the certificate chain for the HTTPS door (with `tls_key`), instead of the server's own CA.
    pub tls_cert: Option<PathBuf>,
    /// `--tls-key`: the private key (PEM) of `tls_cert`.
    pub tls_key: Option<PathBuf>,
}

/// The channel counts of a `--device null` (32 x 32) or `--device null:<in>x<out>` silent device; `None` for any other
/// device name.
pub fn null_device(device: &str) -> Option<(u32, u32)> {
    if device == "null" {
        return Some((32, 32));
    }
    let (ins, outs) = device.strip_prefix("null:")?.split_once('x')?;
    Some((ins.parse().ok()?, outs.parse().ok()?))
}

/// A port flag's value: a number, never 0 and never 8765.
fn port(flag: &str, v: &str) -> Result<u16, String> {
    let port: u16 = v.parse().map_err(|_| format!("{flag} {v:?} is not a port number"))?;
    if port == 0 {
        return Err(format!("{flag} 0 is not allowed"));
    }
    if port == 8765 {
        return Err(format!("{flag} 8765 is reserved on this PC (never 8765)"));
    }
    Ok(port)
}

/// The WebRTC port: like `port`, but 0 means any free port (tests, CORE-API 11).
fn rtc_port(flag: &str, v: &str) -> Result<u16, String> {
    let port: u16 = v.parse().map_err(|_| format!("{flag} {v:?} is not a port number"))?;
    if port == 8765 {
        return Err(format!("{flag} 8765 is reserved on this PC (never 8765)"));
    }
    Ok(port)
}

impl Args {
    /// Parses the arguments after the program name. Unknown flags, missing values and one port for both doors are
    /// errors.
    pub fn parse(args: impl Iterator<Item = String>) -> Result<Args, String> {
        let mut out = Args {
            data_dir: None,
            port: DEFAULT_PORT,
            http_port: DEFAULT_HTTP_PORT,
            rtc_port: DEFAULT_RTC_PORT,
            web_dist: None,
            device: None,
            library: None,
            tls_cert: None,
            tls_key: None,
        };
        let mut args = args;
        while let Some(flag) = args.next() {
            let mut value = || args.next().ok_or_else(|| format!("{flag} needs a value"));
            match flag.as_str() {
                "--data-dir" => out.data_dir = Some(PathBuf::from(value()?)),
                "--web-dist" => out.web_dist = Some(PathBuf::from(value()?)),
                "--library" => out.library = Some(PathBuf::from(value()?)),
                "--tls-cert" => out.tls_cert = Some(PathBuf::from(value()?)),
                "--tls-key" => out.tls_key = Some(PathBuf::from(value()?)),
                "--device" => out.device = Some(value()?),
                "--port" => out.port = port(&flag, &value()?)?,
                "--http-port" => out.http_port = port(&flag, &value()?)?,
                "--rtc-port" => out.rtc_port = rtc_port(&flag, &value()?)?,
                "-h" | "--help" => return Err("help".into()),
                other => return Err(format!("unknown argument {other:?}")),
            }
        }
        if let Some(device) = out.device.as_deref().filter(|d| d.starts_with("null:") && null_device(d).is_none()) {
            return Err(format!("--device {device:?}: a silent device is `null` or `null:<in>x<out>`, for example null:2x2"));
        }
        match (&out.tls_cert, &out.tls_key) {
            (Some(_), None) => return Err("--tls-cert needs --tls-key too: give both, or neither".into()),
            (None, Some(_)) => return Err("--tls-key needs --tls-cert too: give both, or neither".into()),
            _ => {}
        }
        if out.port == out.http_port {
            return Err(format!("--port and --http-port are both {}: the two doors need two ports", out.port));
        }
        Ok(out)
    }
}
