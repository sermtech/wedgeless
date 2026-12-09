//! The `wedgeless` process (CORE-API sections 1-3, 5, 11): one server on two doors, HTTPS on port 8843 and plain
//! HTTP on 8842, both serving the phone page `/`, the desk page `/desk`, the control socket `/ws` and the audio
//! socket `/audio?ticket=`, plus persistence, TLS, MIDI ports, and the engine (wl-audio) behind the `EngineControl`
//! trait.
//!
//! | Module | What |
//! |---|---|
//! | `args` | command line |
//! | `app` | the shared server state, the router, serving on both doors (TLS and plain), pushes |
//! | `auth` | PINs, the band password, tokens, tickets, lockout, seats, permissions (CORE-API 2, 11) |
//! | `ws` | `/ws`: one task per socket, dispatch of `ClientMsg` by role |
//! | `audio_ws` | `/audio`: one phone mix per socket |
//! | `rtc` | audio over WebRTC: one UDP socket, one peer connection per phone (CORE-API 11, 2026-11-28) |
//! | `persist` | `<data>/state.json`, atomic writes |
//! | `library` | the library on disk: library.json, songs, setlists, the transport catalog |
//! | `tls` | local CA and leaf certificate (rcgen), rustls config |
//! | `midi_io` | MIDI ports (midir): input to the map, cues out |
//! | `network` | the PC's LAN addresses, best first (`join.candidates`) |
//! | `engine` | `EngineControl`: the engine for the server, real or fake |
//! | `flexasio` | FlexASIO's settings file: the exclusive mode (CORE-API 11, 2026-11-27 wave 2; ROUTING 1) |

pub mod app;
pub mod args;
pub mod audio_ws;
pub mod auth;
pub mod engine;
pub mod error;
pub mod flexasio;
pub mod library;
pub mod midi_io;
pub mod network;
pub mod persist;
pub mod roots;
pub mod rtc;
pub mod supervise;
pub mod tls;
pub mod ws;

pub use error::ServerError;

use std::path::PathBuf;
use std::sync::Arc;
use wl_core::routing::{self, RouteCtx};
use wl_core::types::limits::BLOCK_FRAMES;
use wl_core::types::{Device, Driver, SavedState, FLEXASIO, WINDOWS_DEFAULT};

/// The device `--device <name>` means: the first listed device of that name (ASIO before WASAPI), else an ASIO
/// driver of that name (it then fails to open and the engine waits for the desk). The Windows default device is a
/// WASAPI device even when nothing is listed: the engine finds the endpoint when it opens it (CORE-API 11,
/// 2026-11-30).
fn named_device(backend: &impl wl_audio::AudioBackend, name: &str, block: u32) -> Device {
    if name == WINDOWS_DEFAULT {
        return Device { driver: Driver::Wasapi, input_name: name.to_string(), output_name: name.to_string(), block, exclusive: None };
    }
    let listed = backend.devices().ok().and_then(|list| list.into_iter().find(|d| d.name == name && d.outputs > 0));
    let driver = match listed {
        Some(d) => d.driver,
        None => {
            eprintln!("wedgeless: no audio device named {name:?} is listed; trying it as an ASIO driver");
            Driver::Asio
        }
    };
    Device { driver, input_name: name.to_string(), output_name: name.to_string(), block, exclusive: None }
}

/// The exclusive mode `--device <name>` keeps from the saved patch: the saved one when the named device is FlexASIO and
/// the saved device was FlexASIO too (as the saved `block` is kept, CORE-API 11); any other pairing keeps nothing.
fn kept_exclusive(name: &str, saved: Option<&Device>) -> Option<bool> {
    saved.filter(|d| d.is_flexasio() && name == FLEXASIO).and_then(|d| d.exclusive)
}

/// The name of the device the engine starts on, if any.
fn engine_state_device(state: &SavedState) -> Option<String> {
    state.patch.as_ref().map(|p| p.device.output_name.clone())
}

/// Packets each phone's queue holds in the engine (about 170 ms at 375 a second); a slow socket drops the oldest.
const PHONE_QUEUE: usize = 64;

/// Reports the audio thread hands the control thread (about 11 s of commands); a report it cannot take makes the
/// control thread rebuild its transport mirror from a snapshot (CORE-API 11, 2026-12-01).
const REPORT_QUEUE: usize = 4096;

/// Runs the server until it is stopped: binds `args.port` (HTTPS) and `args.http_port` (the plain door; a port that
/// cannot be bound ends it here), loads state and library, makes or loads the certificate, starts the engine
/// (CpalBackend) on `--device` or the saved device, opens MIDI and serves both doors. With no device, or one that does
/// not open, the engine runs idle (`state.device.ok` false, `transport.play` answers `device_error`,
/// a failed device is retried every 2 s) and the desk picks one; that is never a reason to exit.
pub fn run(args: args::Args) -> Result<(), ServerError> {
    match args.device.as_deref().and_then(args::null_device) {
        Some((inputs, outputs)) => run_on(args, wl_audio::TimerBackend::new(inputs, outputs), Some(wl_audio::TIMER_DEVICE_NAME)),
        None => {
            // The device check runs in a child process of this exe, so a driver that crashes or hangs while it is only
            // being checked cannot stop the server (CORE-API 11, 2026-11-30 device check).
            let probe = wl_audio::ProbeCommand {
                exe: std::env::current_exe()?,
                args: vec!["--audio-probe".into()],
                timeout: std::time::Duration::from_secs(10),
            };
            run_on(args, wl_audio::CpalBackend::with_probe(probe), None)
        }
    }
}

/// `run` on this backend. `device_name` is the name `--device` means on it when that differs from the argument
/// (the silent device is `null` whatever its channel counts).
fn run_on<B: wl_audio::AudioBackend>(args: args::Args, backend: B, device_name: Option<&str>) -> Result<(), ServerError> {
    // Both ports first: a second start ends here, before it opens a device or MIDI, writes a file or saves (CORE-API 11,
    // 2026-12-01).
    let runtime = tokio::runtime::Builder::new_multi_thread().thread_name(supervise::TASK_THREAD).enable_all().build()?;
    let (https, plain) = runtime.block_on(async {
        Ok::<_, ServerError>((app::bind_door(args.port).await?, app::bind_door(args.http_port).await?))
    })?;
    let data_dir = args.data_dir.clone().unwrap_or_else(persist::default_data_dir);
    std::fs::create_dir_all(&data_dir)?;
    let mut saved = persist::load(&data_dir)?.unwrap_or_else(SavedState::fresh);
    if let Some(library) = &args.library {
        saved.library_path = Some(library.to_string_lossy().into_owned());
    }
    let root = saved.library_path.as_ref().map(PathBuf::from).unwrap_or_else(|| data_dir.join("library"));
    let library = library::LibraryStore::open(root.clone())?;
    let groups = library.library()?.groups;
    // Skipped files are reported by AppState::new, which reads the catalog again (its load alerts).
    let (catalog, _) = library.catalog()?;

    if let Some(name) = device_name.map(str::to_string).or_else(|| args.device.clone()) {
        let name = &name;
        let block = saved.patch.as_ref().map(|p| p.device.block).unwrap_or(BLOCK_FRAMES);
        let mut device = named_device(&backend, name, block);
        device.exclusive = kept_exclusive(name, saved.patch.as_ref().map(|p| &p.device));
        match &mut saved.patch {
            Some(patch) => patch.device = device,
            None => saved.patch = Some(routing::default_x32_patch(device, &groups)),
        }
    }
    // The engine starts only with a patch that passes the rules (never an unconfirmed click on the house).
    let mut engine_state = saved.clone();
    let ids: Vec<String> = saved.musicians.iter().map(|m| m.id.clone()).collect();
    let ctx = RouteCtx { caps: None, groups: &groups, musicians: &ids };
    engine_state.patch = saved.patch.clone().and_then(|p| routing::load_saved(p, &ctx).ok()).map(|(vp, _)| vp.into_patch());

    let names = tls::local_names();
    let material = match (&args.tls_cert, &args.tls_key) {
        (Some(cert), Some(key)) => tls::load_external(cert, key)?,
        _ => tls::load_or_create(&data_dir, &names)?,
    };
    let tls_config = tls::server_config(material)?;
    let port = args.port;
    let http_port = args.http_port;
    let https_origins: Vec<String> = names.iter().map(|n| format!("https://{n}:{port}")).collect();
    let plain_origins: Vec<String> = names.iter().map(|n| format!("http://{n}:{http_port}")).collect();
    let own_origins: Vec<String> = https_origins.iter().chain(&plain_origins).cloned().collect();

    // FlexASIO's saved exclusive mode is written BEFORE the driver opens (CORE-API 11, 2026-11-27 wave 2): the engine
    // opens the device a few lines below. A file that cannot be written is reported and nothing else changes: like a
    // device that does not open, it is never a reason to exit.
    if let Some(device) = engine_state.patch.as_ref().map(|p| p.device.clone()) {
        if let Some(exclusive) = flexasio::exclusive_change(&device, None) {
            match flexasio::settings_path() {
                Some(path) => match flexasio::write_settings(&path, exclusive) {
                    Ok(()) => println!("wedgeless: FlexASIO updated {} (wasapiExclusiveMode = {exclusive})", path.display()),
                    Err(e) => eprintln!("wedgeless: FlexASIO's settings file {} could not be written: {e}", path.display()),
                },
                None => eprintln!("wedgeless: no USERPROFILE (or HOME): FlexASIO's settings file was not written"),
            }
        }
    }
    let config = wl_audio::EngineConfig {
        block_frames: BLOCK_FRAMES,
        state: engine_state,
        catalog: Arc::new(catalog),
        library: root.clone(),
        phone_queue: PHONE_QUEUE,
        report_queue: REPORT_QUEUE,
    };
    let device_name = engine_state_device(&config.state);
    let engine = wl_audio::spawn_engine(config, backend)?;
    let status = engine.device();
    match device_name {
        None => println!("wedgeless: no audio device chosen: the engine waits; choose one on the desk"),
        Some(name) if !status.ok => println!(
            "wedgeless: audio device {name:?} did not open ({:?}): the engine retries every 2 s; choose another on the desk",
            status.reason
        ),
        Some(name) => println!("wedgeless: audio device {name:?} open"),
    }
    let handle = engine.clone();
    let result = runtime.block_on(async move {
        let state = Arc::new(app::AppState::new(data_dir.clone(), saved, library, Arc::new(handle), own_origins));
        if let Err(e) = state.start_midi() {
            eprintln!("wedgeless: MIDI ports not opened: {e}");
        }
        let router = app::router(state.clone(), args.web_dist.clone());
        state.start_rtc(args.rtc_port);
        println!("wedgeless {}: data {}, library {}", env!("CARGO_PKG_VERSION"), data_dir.display(), root.display());
        for origin in &https_origins {
            if tls::own_ca() {
                println!("  {origin}/  (desk: {origin}/desk, phone CA: {origin}/ca.crt)");
            } else {
                println!("  {origin}/  (desk: {origin}/desk)");
            }
        }
        for origin in &plain_origins {
            println!("  {origin}/  (desk: {origin}/desk; plain HTTP, no certificate, not encrypted: band WiFi only)");
        }
        if let Some(password) = state.snapshot().band_password {
            println!("  band password: {password}");
        }
        if args.web_dist.is_none() {
            println!("  no --web-dist given: / and /desk answer 404");
        }
        let served = tokio::select! {
            r = app::serve_listener(router.clone(), https, tls_config) => r,
            r = app::serve_plain_listener(router, plain) => r,
            r = tokio::signal::ctrl_c() => r.map_err(ServerError::from),
        };
        let saved = state.save_now();
        served?;
        saved?;
        Ok(())
    });
    engine.shutdown();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(driver: Driver, name: &str, exclusive: Option<bool>) -> Device {
        Device { driver, input_name: name.to_string(), output_name: name.to_string(), block: 128, exclusive }
    }

    /// The live server starts with `--device FlexASIO`, so the engineer's saved exclusive mode must survive a restart;
    /// a saved WASAPI endpoint, or another named device, keeps nothing.
    #[test]
    fn named_device_keeps_only_flexasios_saved_exclusive() {
        let saved = device(Driver::Asio, FLEXASIO, Some(false));
        assert_eq!(kept_exclusive(FLEXASIO, Some(&saved)), Some(false));
        let wasapi = device(Driver::Wasapi, "Speakers (Realtek)", None);
        assert_eq!(kept_exclusive(FLEXASIO, Some(&wasapi)), None);
        assert_eq!(kept_exclusive("Speakers (Realtek)", Some(&saved)), None);
    }
}
