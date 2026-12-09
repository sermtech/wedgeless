//! `wedgeless --supervise` (CORE-API 11, 2026-11-30 Windows default, rates and restart): a child that ends with a
//! Windows crash code is started again, any other end is passed on. The child is this test binary, re-run with
//! `--exact helper`: `WL_HELPER_MODE` says what it does and `WL_HELPER_LOG` records every start with the value of
//! `WEDGELESS_RESTARTED` it was given. No real fault is needed: a crash is `std::process::exit(0xC0000005u32 as i32)`.

use std::time::{Duration, Instant};
use wl_server::supervise::{self, Limits, RESTARTED_ENV};

const CRASH: i32 = 0xC000_0005u32 as i32;

/// The child. In a normal run of this file it does nothing (no mode in the environment).
#[test]
fn helper() {
    let Ok(mode) = std::env::var("WL_HELPER_MODE") else { return };
    let log = std::env::var("WL_HELPER_LOG").unwrap_or_default();
    let restarted = std::env::var(RESTARTED_ENV).ok().unwrap_or_else(|| "-".into());
    let mut text = std::fs::read_to_string(&log).unwrap_or_default();
    let starts = text.lines().count() + 1;
    text.push_str(&format!("{starts} {restarted}\n"));
    let _ = std::fs::write(&log, text);
    match mode.as_str() {
        // The first two starts crash, the third one ends cleanly.
        "crash_twice" if starts <= 2 => std::process::exit(CRASH),
        "crash_always" => std::process::exit(CRASH),
        // Eight crashes, then a clean end: spread wider than a tiny window, so the limit is never reached.
        "crash_eight" if starts <= 8 => std::process::exit(CRASH),
        "exit_one" => std::process::exit(1),
        // The supervisor itself, over the child below: a killed supervisor must take it down.
        "job_supervisor" => {
            let exe = std::env::current_exe().expect("this test binary");
            let env = vec![
                ("WL_HELPER_MODE".to_string(), "job_sleeper".to_string()),
                ("WL_HELPER_LOG".to_string(), log.clone()),
                ("WL_HELPER_MARKER".to_string(), std::env::var("WL_HELPER_MARKER").unwrap_or_default()),
            ];
            let args = vec!["--exact".to_string(), "helper".to_string()];
            std::process::exit(supervise::supervise(&exe, &args, &Limits::default(), &env));
        }
        // Sleeps, then writes its marker: a child the job must end before it wakes.
        "job_sleeper" => {
            std::thread::sleep(Duration::from_secs(2));
            let _ = std::fs::write(std::env::var("WL_HELPER_MARKER").unwrap_or_default(), "woke\n");
            std::process::exit(0);
        }
        // A panic on a thread the sound lives on, on a task of one socket, on a task the server lives on, and in the
        // blocking work of one.
        "panic_thread" => {
            supervise::crash_on_panic();
            let _ = std::thread::Builder::new().name("wl-engine".into()).spawn(|| panic!("the control thread")).map(|t| t.join());
            std::process::exit(7);
        }
        "panic_socket" | "panic_vital_task" | "panic_vital_blocking" => {
            supervise::crash_on_panic();
            let runtime = tokio::runtime::Builder::new_multi_thread().thread_name(supervise::TASK_THREAD).enable_all().build();
            runtime.expect("a runtime").block_on(async {
                if mode == "panic_socket" {
                    let _ = tokio::spawn(async { panic!("one socket") }).await;
                } else if mode == "panic_vital_task" {
                    supervise::spawn_vital(async { panic!("the event pump") });
                    tokio::time::sleep(Duration::from_secs(2)).await;
                } else {
                    supervise::spawn_vital(async {
                        let _ = supervise::vital_blocking(|| -> () { panic!("the save") }).await;
                    });
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            });
            std::process::exit(7);
        }
        _ => std::process::exit(0),
    }
}

/// CORE-API 11, 2026-12-01: a panic the sound or the server cannot go on without is a crash, so the supervisor starts it
/// again; a panic in one socket's work is not.
#[test]
fn a_panic_of_a_vital_part_is_started_again_and_one_of_a_socket_is_not() {
    let limits = Limits { wait: Duration::from_millis(10), max: 1, ..Limits::default() };
    for mode in ["panic_thread", "panic_vital_task", "panic_vital_blocking"] {
        let (code, starts) = run(mode, &limits);
        assert!(supervise::is_crash(code), "{mode} ended with {code:#x}");
        assert_eq!(starts.len(), 2, "{mode}: started again once, the limit");
    }
    let (code, starts) = run("panic_socket", &limits);
    assert_eq!((code, starts.len()), (7, 1), "the server ran on");
}

/// Runs the supervisor over the helper and returns its code with what each start was told (None: not a restart).
fn run(mode: &str, limits: &Limits) -> (i32, Vec<Option<String>>) {
    let dir = tempfile::tempdir().expect("a temp folder");
    let log = dir.path().join("starts.log");
    let exe = std::env::current_exe().expect("this test binary");
    let env = vec![
        ("WL_HELPER_MODE".to_string(), mode.to_string()),
        ("WL_HELPER_LOG".to_string(), log.to_string_lossy().into_owned()),
    ];
    let args = vec!["--exact".to_string(), "helper".to_string()];
    let code = supervise::supervise(&exe, &args, limits, &env);
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    let starts = text
        .lines()
        .map(|line| match line.split_once(' ') {
            Some((_, "-")) | None => None,
            Some((_, value)) => Some(value.to_string()),
        })
        .collect();
    (code, starts)
}

/// Two crashes then a clean end: three starts, the code of the last one, and the crash code with its time given to
/// the second and third start.
#[test]
fn two_crashes_then_a_clean_end() {
    let limits = Limits { wait: Duration::from_millis(10), ..Limits::default() };
    let (code, starts) = run("crash_twice", &limits);
    assert_eq!(code, 0);
    assert_eq!(starts.len(), 3);
    assert!(starts[0].is_none(), "the first start is not a restart");
    for value in &starts[1..] {
        let value = value.as_deref().expect("a restarted child is told");
        let (hex, _time) = value.split_once(' ').expect("a hex code and the time");
        assert_eq!(hex, "0xc0000005");
        assert!(supervise::restart_alert(value).is_some(), "{value:?} names a time the alert reads");
    }
}

/// taskkill's exit code 1 is not a crash: the supervisor ends with it and starts nothing again.
#[test]
fn a_child_that_ends_with_one_is_not_started_again() {
    let (code, starts) = run("exit_one", &Limits { wait: Duration::from_millis(10), ..Limits::default() });
    assert_eq!(code, 1);
    assert_eq!(starts.len(), 1);
}

/// A child that always crashes is started again at most `max` times inside the window; the crash code ends it.
#[test]
fn a_child_that_always_crashes_stops_at_the_limit() {
    let limits = Limits { wait: Duration::from_millis(10), ..Limits::default() };
    let (code, starts) = run("crash_always", &limits);
    assert_eq!(code, CRASH);
    assert_eq!(starts.len(), limits.max + 1);
}

/// The window is what limits the restarts: eight crashes spaced wider than a 1 ms window never reach the limit, so the
/// ninth start ends cleanly.
#[test]
fn crashes_spaced_wider_than_the_window_never_reach_the_limit() {
    let limits = Limits { wait: Duration::from_millis(10), max: 5, window: Duration::from_millis(1) };
    let (code, starts) = run("crash_eight", &limits);
    assert_eq!(code, 0);
    assert_eq!(starts.len(), 9);
}

/// Ctrl+C (the console asked the supervisor to end) never starts the child again: it ends the supervisor with
/// 0xC000013A, whatever the child did and whatever the policy still allows.
#[test]
fn a_stopped_supervisor_never_starts_the_child_again() {
    assert_eq!(supervise::after_end(CRASH, false, true), Some(supervise::STOPPED_CODE));
    assert_eq!(supervise::after_end(CRASH, true, true), Some(supervise::STOPPED_CODE));
    assert_eq!(supervise::after_end(0, false, true), Some(supervise::STOPPED_CODE));
    assert_eq!(supervise::STOPPED_CODE, 0xC000_013Au32 as i32);
    assert_eq!(supervise::after_end(CRASH, false, false), None);
    assert_eq!(supervise::after_end(CRASH, true, false), Some(CRASH));
    assert_eq!(supervise::after_end(1, false, false), Some(1));
}

/// The supervisor's child is in a job object: killing the supervisor process ends the child before it wakes and writes
/// its marker, so no server is left running behind a dead supervisor.
#[cfg(windows)]
#[test]
fn killing_the_supervisor_stops_the_child() {
    let dir = tempfile::tempdir().expect("a temp folder");
    let log = dir.path().join("starts.log");
    let marker = dir.path().join("woke");
    let exe = std::env::current_exe().expect("this test binary");
    let mut supervisor = std::process::Command::new(&exe)
        .args(["--exact", "helper"])
        .env("WL_HELPER_MODE", "job_supervisor")
        .env("WL_HELPER_LOG", &log)
        .env("WL_HELPER_MARKER", &marker)
        .spawn()
        .expect("the supervisor");
    let started = Instant::now();
    while std::fs::read_to_string(&log).unwrap_or_default().is_empty() {
        if started.elapsed() > Duration::from_secs(20) {
            let _ = supervisor.kill();
            let _ = supervisor.wait();
            panic!("the supervised child never started");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    supervisor.kill().expect("the supervisor is killed");
    let _ = supervisor.wait();
    // The child sleeps 2 s: it would wake long before this ends, unless the job ended it with the supervisor.
    let killed = Instant::now();
    while killed.elapsed() < Duration::from_millis(2500) {
        assert!(!marker.exists(), "the child woke after its supervisor was killed");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Windows crash codes: NTSTATUS errors and an unhandled C++ exception are crashes; Ctrl+C (0xC000013A), Stop-Process
/// (0xFFFFFFFF) and 0xD0000000 are not.
#[test]
fn crash_codes() {
    for code in [0, 1, 101, 0xC000_013Au32 as i32, 0xFFFF_FFFFu32 as i32, 0xD000_0000u32 as i32] {
        assert!(!supervise::is_crash(code), "{code} is not a crash");
    }
    for code in [0xC000_0005u32 as i32, 0xC000_0409u32 as i32, 0xE06D_7363u32 as i32] {
        assert!(supervise::is_crash(code), "{code} is a crash");
    }
}

/// The restarted child's danger alert names the crash code and the PC's own time; a time that is not HH 00-23 and
/// MM 00-59 is no alert.
#[test]
fn the_restart_alert_names_the_code_and_the_time() {
    let text = supervise::restart_alert("0xc0000005 08:36").expect("a restart alert");
    assert_eq!(
        text,
        "Wedgeless crashed (0xc0000005) at 08:36 and started itself again: the song stopped; every listener comes \
         back from the safe level"
    );
    for bad in [
        "",
        "crashed",
        "0xc0000005",
        "0xc0000005 8:36",
        "0xc0000005 08:3",
        "0xc0000005 24:00",
        "0xc0000005 08:60",
        "0xc0000005 0836",
        "0xc0000005 08:36 extra",
        "zzz 08:36",
    ] {
        assert!(supervise::restart_alert(bad).is_none(), "{bad:?} is no alert");
    }
}
