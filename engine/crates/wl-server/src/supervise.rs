//! `wedgeless --supervise <arguments>`: the server as a child of the same exe, started again after a Windows crash
//! code (CORE-API 11, 2026-11-30 Windows default, rates and restart). At most five restarts in five minutes, one
//! second apart; any other end is passed on with the same code. A restarted server carries `WEDGELESS_RESTARTED`
//! ("<hex code> <HH:MM>") in its environment, which the engineer's state turns into a danger alert. The child lives in
//! a job object, so a supervisor that dies takes it with it.
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// The variable a restarted child reads once: the crash code in hex and the time it ended, in the PC's own clock.
pub const RESTARTED_ENV: &str = "WEDGELESS_RESTARTED";

/// The code a stopped supervisor ends with: Ctrl+C (STATUS_CONTROL_C_EXIT). A console close gets the same one.
pub const STOPPED_CODE: i32 = 0xC000_013Au32 as i32;

/// The console asked the supervisor to end (Ctrl+C or a close) at some point in its life: never start the child again.
static STOPPED: AtomicBool = AtomicBool::new(false);

/// The restart policy (CORE-API 11, 2026-11-30): a child that crashed is started again after `wait`, at most `max`
/// times inside `window`.
pub struct Limits {
    pub wait: Duration,
    pub max: usize,
    pub window: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { wait: Duration::from_secs(1), max: 5, window: Duration::from_secs(5 * 60) }
    }
}

/// A Windows crash code: an NTSTATUS error (0xC0000000 to 0xCFFFFFFF) or an unhandled C++ exception out of a driver
/// (0xE06D7363). Ctrl+C (STATUS_CONTROL_C_EXIT, 0xC000013A) is the user stopping the server and 0xFFFFFFFF is a
/// process ended by Stop-Process: neither is a crash. A child that ended with no code is no crash either.
pub fn is_crash(code: i32) -> bool {
    let code = code as u32;
    ((0xC000_0000..=0xCFFF_FFFF).contains(&code) && code != 0xC000_013A) || code == 0xE06D_7363
}

/// What to do once a child has ended: `Some(code)` ends the supervisor with that code, `None` starts the child again.
/// `stopped` is the console's Ctrl+C: it ends the supervisor with `STOPPED_CODE` and never starts the child again,
/// whatever the child did. `limit_reached` (a crash that used the policy up) ends it with the crash code. Pure, so a
/// test can set the flag without a console: the loop passes `ctrl_c()`.
pub fn after_end(code: i32, limit_reached: bool, stopped: bool) -> Option<i32> {
    if stopped {
        return Some(STOPPED_CODE);
    }
    if limit_reached {
        return Some(code);
    }
    if !is_crash(code) {
        return Some(code);
    }
    None
}

/// Whether the console asked the supervisor to end. The event is remembered by the handler below, because a handler
/// that returns TRUE keeps the supervisor alive and the child gets the event from the console itself.
fn ctrl_c() -> bool {
    STOPPED.load(Ordering::SeqCst)
}

/// Waits `total` before a restart in slices, so a Ctrl+C during the wait is seen at once instead of after it: true
/// when the console asked the supervisor to end.
fn wait_or_stop(total: Duration) -> bool {
    let slice = Duration::from_millis(100);
    let started = Instant::now();
    loop {
        if ctrl_c() {
            return true;
        }
        let left = total.saturating_sub(started.elapsed());
        if left.is_zero() {
            return false;
        }
        std::thread::sleep(left.min(slice));
    }
}

/// Runs `exe args` as a child with our stdio, in a job object, and starts it again after a crash until `limits` is
/// used up. `env` is given to every child (the supervisor's own environment is inherited as well). Returns the code to
/// exit with.
pub fn supervise(exe: &Path, args: &[String], limits: &Limits, env: &[(String, String)]) -> i32 {
    note_ctrl_c();
    let mut restarts: Vec<Instant> = Vec::new();
    let mut crashed: Option<u32> = None;
    loop {
        // A Ctrl+C seen while we waited ends it here: the child must not come back.
        if ctrl_c() {
            return STOPPED_CODE;
        }
        let mut cmd = Command::new(exe);
        cmd.args(args);
        // Only a restart carries the alert: a value that leaked into our own environment is no false alert.
        cmd.env_remove(RESTARTED_ENV);
        for (name, value) in env {
            cmd.env(name, value);
        }
        if let Some(code) = crashed {
            cmd.env(RESTARTED_ENV, format!("{code:#x} {}", clock()));
        }
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) => {
                eprintln!("wedgeless --supervise: {} could not be started: {e}", exe.display());
                return 1;
            }
        };
        job::assign(&child);
        let status = match child.wait() {
            Ok(status) => status,
            Err(e) => {
                eprintln!("wedgeless --supervise: {} could not be waited for: {e}", exe.display());
                return 1;
            }
        };
        let Some(code) = status.code() else {
            eprintln!("wedgeless --supervise: {} ended without an exit code", exe.display());
            return 1;
        };
        let stopped = ctrl_c();
        restarts.retain(|at| at.elapsed() < limits.window);
        let over = !stopped && is_crash(code) && restarts.len() >= limits.max;
        if over {
            eprintln!(
                "wedgeless --supervise: {} crashed (0x{:x}) more than {} times in {} s; not starting it again",
                exe.display(),
                code as u32,
                limits.max,
                limits.window.as_secs()
            );
        }
        if let Some(end) = after_end(code, over, stopped) {
            return end;
        }
        restarts.push(Instant::now());
        eprintln!(
            "wedgeless --supervise: {} crashed (0x{:x}); starting it again in {} s ({}/{})",
            exe.display(),
            code as u32,
            limits.wait.as_secs(),
            restarts.len(),
            limits.max
        );
        if wait_or_stop(limits.wait) {
            return STOPPED_CODE;
        }
        crashed = Some(code as u32);
    }
}

/// The time a child ended, "<HH>:<MM>": the PC's own clock on Windows, UTC elsewhere. The alert shows what the
/// engineer's watch shows.
#[cfg(windows)]
fn clock() -> String {
    #[repr(C)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }
    unsafe extern "system" {
        fn GetLocalTime(time: *mut SystemTime);
    }
    let mut now = SystemTime { year: 0, month: 0, day_of_week: 0, day: 0, hour: 0, minute: 0, second: 0, milliseconds: 0 };
    unsafe {
        GetLocalTime(&mut now);
    }
    format!("{:02}:{:02}", now.hour, now.minute)
}

#[cfg(not(windows))]
fn clock() -> String {
    let secs =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let day = secs % 86_400;
    format!("{:02}:{:02}", day / 3_600, (day % 3_600) / 60)
}

/// The engineer's danger alert for a supervised restart (CORE-API 11, 2026-11-30): `value` is `WEDGELESS_RESTARTED`
/// ("<hex code> <HH:MM>"). A time that is not exactly HH 00-23 and MM 00-59, or any other malformed value, is no alert.
pub fn restart_alert(value: &str) -> Option<String> {
    let mut parts = value.split_whitespace();
    let code = u32::from_str_radix(parts.next()?.trim_start_matches("0x"), 16).ok()?;
    let time = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let (hour, minute) = time.split_once(':')?;
    if hour.len() != 2 || minute.len() != 2 {
        return None;
    }
    let (hour, minute) = (hour.parse::<u32>().ok()?, minute.parse::<u32>().ok()?);
    if hour > 23 || minute > 59 {
        return None;
    }
    Some(format!(
        "Wedgeless crashed (0x{code:08x}) at {hour:02}:{minute:02} and started itself again: the song stopped; every \
         listener comes back from the safe level"
    ))
}

/// The threads tasks run on (`lib.rs`): a panic there ends the work of one socket or job.
pub const TASK_THREAD: &str = "wl-task";

/// A thread the sound or the whole server lives on: any but the ones whose panic costs only its own work (CORE-API 11,
/// 2026-12-01).
fn vital(thread: Option<&str>) -> bool {
    !matches!(thread, Some(TASK_THREAD | "wl-pad" | "wedgeless-midi-in" | "wedgeless-midi-out"))
}

/// From now on a panic on a vital thread is a crash: the process ends with a Windows crash code, which the supervisor
/// starts again, instead of a server that runs on without it.
pub fn crash_on_panic() {
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        report(info);
        if vital(std::thread::current().name()) {
            std::process::abort();
        }
    }));
}

/// Runs a task the whole server lives on: its panic is a crash too.
pub fn spawn_vital(task: impl Future<Output = ()> + Send + 'static) {
    let task = tokio::spawn(task);
    tokio::spawn(async move {
        if task.await.is_err_and(|e| e.is_panic()) {
            std::process::abort();
        }
    });
}

/// Blocking work of a vital task: its panic is the task's own. None: the server is ending and the work did not run.
pub async fn vital_blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    match tokio::task::spawn_blocking(work).await {
        Ok(value) => Some(value),
        Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
        Err(_) => None,
    }
}

/// Ctrl+C (and a console close) reaches the child through the console, and the child decides (0xC000013A ends the
/// supervisor with that code), so the supervisor must live until the child is reaped. A handler function that returns
/// TRUE is used, never `SetConsoleCtrlHandler(None, TRUE)`: that flag is inherited by the child, which would then
/// ignore Ctrl+C itself. The event is remembered, so the wait before a restart and the start after it see it too.
#[cfg(windows)]
fn note_ctrl_c() {
    unsafe extern "system" {
        fn SetConsoleCtrlHandler(handler: Option<unsafe extern "system" fn(u32) -> i32>, add: i32) -> i32;
    }
    /// Handled and remembered here; the console still delivers the event to the child.
    unsafe extern "system" fn remembered(_event: u32) -> i32 {
        STOPPED.store(true, Ordering::SeqCst);
        1
    }
    unsafe {
        SetConsoleCtrlHandler(Some(remembered), 1);
    }
}

#[cfg(not(windows))]
fn note_ctrl_c() {}

/// The job object every child of this supervisor joins: Windows ends the whole job when the last handle to it closes,
/// and this handle is never closed, so a killed supervisor leaves no server running behind it.
#[cfg(windows)]
mod job {
    use std::ffi::c_void;
    use std::io;
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;
    use std::sync::OnceLock;

    /// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` and `JobObjectExtendedLimitInformation`.
    const KILL_ON_JOB_CLOSE: u32 = 0x2000;
    const EXTENDED_LIMIT_INFORMATION: i32 = 9;

    #[repr(C)]
    struct BasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    struct ExtendedLimitInformation {
        basic: BasicLimitInformation,
        io: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    unsafe extern "system" {
        fn CreateJobObjectW(attributes: *mut c_void, name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(job: *mut c_void, class: i32, info: *const c_void, len: u32) -> i32;
        fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
    }

    /// The one job object, made on the first start; 0 when it could not be made. Never closed, by design.
    static JOB: OnceLock<usize> = OnceLock::new();

    fn handle() -> usize {
        *JOB.get_or_init(|| unsafe {
            let job = CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
            if job.is_null() {
                eprintln!(
                    "wedgeless --supervise: no job object ({}); a child may outlive the supervisor",
                    io::Error::last_os_error()
                );
                return 0;
            }
            let mut info: ExtendedLimitInformation = std::mem::zeroed();
            info.basic.limit_flags = KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                job,
                EXTENDED_LIMIT_INFORMATION,
                &info as *const ExtendedLimitInformation as *const c_void,
                std::mem::size_of::<ExtendedLimitInformation>() as u32,
            );
            if ok == 0 {
                eprintln!(
                    "wedgeless --supervise: the job object takes no kill-on-close ({}); a child may outlive the \
                     supervisor",
                    io::Error::last_os_error()
                );
                return 0;
            }
            job as usize
        })
    }

    /// Puts `child` in the job, so the supervisor's end ends it too. One line on stderr when that is not possible; the
    /// server runs either way.
    pub fn assign(child: &Child) {
        let job = handle();
        if job == 0 {
            return;
        }
        let ok = unsafe { AssignProcessToJobObject(job as *mut c_void, child.as_raw_handle() as *mut c_void) };
        if ok == 0 {
            eprintln!(
                "wedgeless --supervise: the child could not join the job ({}); it may outlive the supervisor",
                io::Error::last_os_error()
            );
        }
    }
}

#[cfg(not(windows))]
mod job {
    use std::process::Child;

    pub fn assign(_child: &Child) {}
}
