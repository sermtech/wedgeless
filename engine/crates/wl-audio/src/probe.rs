//! The device check in a short-lived child process of the same exe (CORE-API 11, 2026-11-30 device check): a driver
//! that crashes or hangs while it is only being checked must not stop the engine, so our process loads the drivers
//! only after the child answered.
use crate::backend::{DeviceFault, DeviceListing, OpenTarget};
use crate::cpal_backend;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use wl_core::types::DeviceErrorReason;

/// The answer is the last stdout line with this prefix, then JSON (a driver may print other lines).
pub const LINE: &str = "wedgeless-probe ";

/// What a check says when the child did not answer: a driver that crashed or stopped.
const NO_ANSWER: &str = "the audio driver crashed or stopped while it was checked";

/// Runs the device check in a child process of this exe.
#[derive(Clone, Debug)]
pub struct ProbeCommand {
    pub exe: PathBuf,
    pub args: Vec<String>,
    /// A child that has not answered by then is killed and reaped.
    pub timeout: Duration,
}

#[derive(Serialize)]
struct Request<'a> {
    op: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<&'a OpenTarget>,
}

#[derive(Deserialize)]
struct RequestIn {
    op: String,
    #[serde(default)]
    target: Option<OpenTarget>,
}

#[derive(Default, Serialize, Deserialize)]
struct Answer {
    ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<DeviceErrorReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    devices: Option<Vec<DeviceListing>>,
    /// The target to open: the device asked for, or the Windows default device's endpoint of this moment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target: Option<OpenTarget>,
}

fn no_answer() -> DeviceFault {
    DeviceFault { reason: DeviceErrorReason::OpenFailed, message: NO_ANSWER.into() }
}

impl ProbeCommand {
    /// The target `target` opens, asked in the child: everything `start` needs, with no stream built or started. The
    /// answer carries the target to open (a Windows default device resolved to the endpoint that is the default now).
    pub fn probe(&self, target: &OpenTarget) -> Result<OpenTarget, DeviceFault> {
        let request = serde_json::to_string(&Request { op: "open", target: Some(target) }).map_err(|_| no_answer())?;
        let answer = self.ask(&request)?;
        if answer.ok {
            return answer.target.ok_or_else(no_answer);
        }
        Err(DeviceFault {
            reason: answer.reason.unwrap_or(DeviceErrorReason::OpenFailed),
            message: answer.message.unwrap_or_else(|| NO_ANSWER.into()),
        })
    }

    /// The devices the desk can choose, listed in the child.
    pub fn devices(&self) -> Result<Vec<DeviceListing>, DeviceFault> {
        let request = serde_json::to_string(&Request { op: "list", target: None }).map_err(|_| no_answer())?;
        let answer = self.ask(&request)?;
        match (answer.ok, answer.devices) {
            (true, Some(devices)) => Ok(devices),
            (false, _) => Err(DeviceFault {
                reason: answer.reason.unwrap_or(DeviceErrorReason::OpenFailed),
                message: answer.message.unwrap_or_else(|| NO_ANSWER.into()),
            }),
            (true, None) => Err(no_answer()),
        }
    }

    /// Runs the child with `request` as its last argument and waits `timeout` for the answer line.
    fn ask(&self, request: &str) -> Result<Answer, DeviceFault> {
        let mut cmd = Command::new(&self.exe);
        cmd.args(&self.args).arg(request).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            /// Never a console window for the check.
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd.spawn().map_err(|_| no_answer())?;
        // Read on a thread: a child that wrote a lot before it hung must not hold the wait.
        let mut out = child.stdout.take();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(pipe) = out.as_mut() {
                let _ = pipe.read_to_end(&mut bytes);
            }
            // A driver's binary junk must not throw the answer away: the line we want is plain text either way.
            let _ = tx.send(String::from_utf8_lossy(&bytes).into_owned());
        });
        let deadline = Instant::now() + self.timeout;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    let text = rx.recv_timeout(Duration::from_secs(5)).unwrap_or_default();
                    if !status.success() {
                        return Err(no_answer());
                    }
                    // The last answer line: a driver may print a line of ours of its own before the child's.
                    let line = text.lines().filter(|l| l.starts_with(LINE)).next_back().ok_or_else(no_answer)?;
                    return serde_json::from_str(&line[LINE.len()..]).map_err(|_| no_answer());
                }
                Ok(None) if Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(DeviceFault {
                        reason: DeviceErrorReason::OpenFailed,
                        message: format!(
                            "the audio driver did not answer within {} s while it was checked",
                            self.timeout.as_secs()
                        ),
                    });
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(no_answer());
                }
            }
        }
    }
}

/// What the child runs: the request is its last argument. Returns the exit code.
pub fn probe_child(request: &str) -> i32 {
    no_error_dialogs();
    let Ok(req) = serde_json::from_str::<RequestIn>(request) else { return 2 };
    let answer = match req.op.as_str() {
        "open" => match req.target.as_ref().map(cpal_backend::check_device) {
            Some(Ok(target)) => Answer { ok: true, target: Some(target), ..Answer::default() },
            Some(Err(f)) => Answer { ok: false, reason: Some(f.reason), message: Some(f.message), ..Answer::default() },
            None => return 2,
        },
        "list" => Answer { ok: true, devices: Some(cpal_backend::list_devices()), ..Answer::default() },
        _ => return 2,
    };
    // A refused device is an answer, not a bad request: the parent reads the answer line, so the exit code is 0 and
    // only a request that is not ours is non-zero.
    let Ok(answer) = serde_json::to_string(&answer) else { return 2 };
    println!("{LINE}{answer}");
    let _ = std::io::stdout().flush();
    0
}

/// A driver that crashes in the child must not raise a Windows error dialog, which would wait for a click.
#[cfg(windows)]
fn no_error_dialogs() {
    // SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX.
    const MODE: u32 = 0x0001 | 0x0002;
    unsafe extern "system" {
        fn SetErrorMode(mode: u32) -> u32;
    }
    unsafe {
        SetErrorMode(MODE);
    }
}

#[cfg(not(windows))]
fn no_error_dialogs() {}
