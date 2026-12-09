//! The device check's child process (CORE-API 11, 2026-11-30 device check): a child that crashes, hangs or answers
//! garbage is a device that does not open, and our own process lives.
use std::path::PathBuf;
use std::time::{Duration, Instant};
use wl_audio::{OpenTarget, ProbeCommand};
use wl_core::types::{Device, DeviceErrorReason, Driver};

const CRASHED: &str = "the audio driver crashed or stopped while it was checked";

/// The target of a device of this name, as the engine asks for it before it is resolved.
fn target(name: &str) -> OpenTarget {
    OpenTarget::of(&Device { driver: Driver::Asio, input_name: name.into(), output_name: name.into(), block: 128, exclusive: None })
}

/// This test binary as the check's child, told by the request's device name what the fake driver does.
fn command(timeout: Duration) -> ProbeCommand {
    let args = vec!["--exact".into(), "child_helper".into(), "--nocapture".into()];
    ProbeCommand { exe: std::env::current_exe().expect("the test binary"), args, timeout }
}

/// Runs only as the check's child: the request is the last argument, and its device name says what to do.
#[test]
fn child_helper() {
    let Some(request) = std::env::args().last() else { return };
    let Ok(req) = serde_json::from_str::<serde_json::Value>(&request) else { return };
    let Some(name) = req["target"]["device"]["output_name"].as_str() else { return };
    match name {
        "crash" => std::process::abort(),
        "rate" => println!("wedgeless-probe {{\"ok\":false,\"reason\":\"rate\",\"message\":\"the device runs at 44100 Hz, not 48000 Hz\"}}"),
        "garbage" => println!("wedgeless-probe this is not JSON at all"),
        "silent" => println!("a driver's own line, and nothing else"),
        "ok" => println!("wedgeless-probe {{\"ok\":true,\"target\":{{\"device\":{{\"driver\":\"asio\",\"input_name\":\"ok\",\"output_name\":\"ok\",\"block\":128}},\"convert\":false}}}}"),
        // A Windows default device: the child answers the endpoint it resolved it to (CORE-API 11, 2026-11-30).
        "windows-default" => println!(
            "wedgeless-probe {{\"ok\":true,\"target\":{{\"device\":{{\"driver\":\"wasapi\",\"input_name\":\"\",\"output_name\":\"Speakers (Realtek)\",\"block\":128}},\"convert\":true}}}}"
        ),
        "junk" => {
            use std::io::Write;
            let mut out = std::io::stdout();
            out.write_all(&[0xff, 0xfe, 0x80]).expect("the driver's junk is written");
            out.write_all(b"\n").expect("the driver's junk is written");
            println!("wedgeless-probe {{\"ok\":true}}");
            println!("wedgeless-probe {{\"ok\":false,\"reason\":\"rate\",\"message\":\"the device runs at 44100 Hz, not 48000 Hz\"}}");
        }
        _ if name.starts_with("hang:") => {
            let marker = PathBuf::from(&name["hang:".len()..]);
            std::fs::write(&marker, b"alive").expect("the marker is written");
            std::thread::sleep(Duration::from_secs(30));
            std::fs::write(marker.with_extension("done"), b"alive").expect("the done marker is written");
        }
        _ => {}
    }
}

#[test]
fn a_child_that_crashes_is_a_device_that_does_not_open() {
    let err = command(Duration::from_secs(10)).probe(&target("crash")).expect_err("a crash is no answer");
    assert_eq!((err.reason, err.message.as_str()), (DeviceErrorReason::OpenFailed, CRASHED));
}

#[test]
fn a_child_that_hangs_is_killed_within_the_timeout_and_leaves_no_process() {
    let marker = std::env::temp_dir().join(format!("wl-probe-hang-{}", std::process::id()));
    let _ = std::fs::remove_file(&marker);
    let _ = std::fs::remove_file(marker.with_extension("done"));
    let start = Instant::now();
    let err = command(Duration::from_secs(1)).probe(&target(&format!("hang:{}", marker.display())));
    let took = start.elapsed();
    let err = err.expect_err("a hang is no answer");
    assert_eq!(err.reason, DeviceErrorReason::OpenFailed);
    assert!(took < Duration::from_secs(6), "killed within the timeout, took {took:?}");
    assert!(marker.exists(), "the child ran its driver code");
    // Killed: the work after the sleep never happens.
    std::thread::sleep(Duration::from_millis(1500));
    assert!(!marker.with_extension("done").exists(), "no child is left behind");
}

#[test]
fn a_child_that_answers_a_fault_says_its_reason_and_its_message() {
    let err = command(Duration::from_secs(10)).probe(&target("rate")).expect_err("the device does not open");
    assert_eq!((err.reason, err.message.as_str()), (DeviceErrorReason::Rate, "the device runs at 44100 Hz, not 48000 Hz"));
}

#[test]
fn a_child_that_prints_junk_and_an_earlier_answer_line_is_read_at_its_last_one() {
    // A driver's binary junk must not throw the answer away, and the child's own answer is the last answer line.
    let err = command(Duration::from_secs(10)).probe(&target("junk")).expect_err("the device does not open");
    assert_eq!((err.reason, err.message.as_str()), (DeviceErrorReason::Rate, "the device runs at 44100 Hz, not 48000 Hz"));
}

#[test]
fn a_child_that_answers_garbage_or_nothing_or_is_missing_is_open_failed() {
    for name in ["garbage", "silent"] {
        let err = command(Duration::from_secs(10)).probe(&target(name)).expect_err("no answer line");
        assert_eq!((err.reason, err.message.as_str()), (DeviceErrorReason::OpenFailed, CRASHED), "{name}");
    }
    let missing = ProbeCommand {
        exe: PathBuf::from("C:/no such folder/wedgeless-probe.exe"),
        args: Vec::new(),
        timeout: Duration::from_secs(1),
    };
    let err = missing.probe(&target("ok")).expect_err("no such exe");
    assert_eq!((err.reason, err.message.as_str()), (DeviceErrorReason::OpenFailed, CRASHED));
}

#[test]
fn the_childs_answer_carries_the_target_to_open() {
    // CORE-API 11, 2026-11-30: a Windows default device is resolved in the child, and the endpoint it opened comes
    // back in the answer, with Windows converting its rate.
    let opened = command(Duration::from_secs(10)).probe(&target("windows-default")).expect("the device opens");
    assert_eq!(opened.device.driver, Driver::Wasapi);
    assert_eq!(opened.device.input_name, "");
    assert_eq!(opened.device.output_name, "Speakers (Realtek)");
    assert!(opened.convert, "the endpoint came from the Windows default device");
    // Any other device is the one asked for.
    let same = command(Duration::from_secs(10)).probe(&target("ok")).expect("the device opens");
    assert_eq!(same.device.output_name, "ok");
    assert!(!same.convert);
}
