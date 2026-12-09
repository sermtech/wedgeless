//! `wedgeless` [--data-dir <dir>] [--port 8843] [--http-port 8842] [--web-dist <dir>] [--library <dir>] [--device <name>]
use std::process::ExitCode;

/// A crash must never wait behind a Windows crash dialog (the supervisor's console does not answer one) and must
/// still write its dump. `WerSetFlags` with `WER_FAULT_REPORTING_NO_UI` keeps the dump and drops the dialog;
/// `SetErrorMode(SEM_NOGPFAULTERRORBOX)` would drop the dump as well.
#[cfg(windows)]
fn no_crash_dialog() {
    unsafe extern "system" {
        fn WerSetFlags(flags: u32) -> i32;
    }
    const WER_FAULT_REPORTING_NO_UI: u32 = 0x20;
    unsafe {
        WerSetFlags(WER_FAULT_REPORTING_NO_UI);
    }
}

#[cfg(not(windows))]
fn no_crash_dialog() {}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let first = args.next();
    // The device check's child (CORE-API 11, 2026-11-30 device check): no data dir, no port, no state file touched.
    if first.as_deref() == Some("--audio-probe") {
        return ExitCode::from(wl_audio::probe_child(args.next().unwrap_or_default().as_str()) as u8);
    }
    // The supervisor (CORE-API 11, 2026-11-30 Windows default, rates and restart): the rest of the line is the child's
    // own, unchanged, and the code it ends with is the code we exit with (a crash code included, so the whole 32 bits).
    if first.as_deref() == Some("--supervise") {
        let rest: Vec<String> = args.collect();
        let exe = match std::env::current_exe() {
            Ok(exe) => exe,
            Err(e) => {
                eprintln!("wedgeless --supervise: {e}");
                std::process::exit(1);
            }
        };
        let code = wl_server::supervise::supervise(&exe, &rest, &wl_server::supervise::Limits::default(), &[]);
        std::process::exit(code);
    }
    // The normal server, and only it: a crash writes its dump without a Windows dialog in front of it. The
    // supervisor's console never answers one, so the server must not wait behind one.
    no_crash_dialog();
    wl_server::supervise::crash_on_panic();
    let args = match wl_server::args::Args::parse(first.into_iter().chain(args)) {
        Ok(args) => args,
        Err(e) if e == "help" => {
            println!("{}", wl_server::args::USAGE);
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("wedgeless: {e}\n{}", wl_server::args::USAGE);
            return ExitCode::from(2);
        }
    };
    match wl_server::run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("wedgeless: {e}");
            ExitCode::FAILURE
        }
    }
}
