//! The audio device behind the engine: a trait, a deterministic offline backend for tests, and (in
//! cpal_backend.rs) the real one.
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use wl_core::types::limits::DEVICE_BLOCKS;
use wl_core::types::{Device, DeviceErrorReason, Driver, SAMPLE_RATE};

/// One device callback's audio, interleaved f32.
pub struct AudioIo<'a> {
    pub frames: usize,
    pub in_channels: usize,
    pub out_channels: usize,
    /// `frames * in_channels` samples.
    pub input: &'a [f32],
    /// `frames * out_channels` samples; the callback writes every one.
    pub output: &'a mut [f32],
}

/// Runs on the audio thread for every device callback: never blocks, allocates or does I/O.
pub type AudioCallback = Box<dyn FnMut(AudioIo<'_>) + Send + 'static>;
/// Called (from any thread) when the running device fails.
pub type FaultCallback = Box<dyn FnMut(DeviceFault) + Send + 'static>;

/// A device failure: the `device_error` reason and a message.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{reason:?}: {message}")]
pub struct DeviceFault {
    pub reason: DeviceErrorReason,
    pub message: String,
}

/// The device that opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    pub name: String,
    pub inputs: u32,
    pub outputs: u32,
    /// Always 48000 (anything else is refused with reason `rate`).
    pub sample_rate: u32,
    /// Frames per callback, which may differ from the requested block and from the engine block.
    pub callback_frames: u32,
}

/// A device the desk can choose (ROUTING 1): the contract type of the engineer's `devices` list (CORE-API 11).
pub use wl_core::types::DeviceListing;

/// What the engine opens: the device the patch names, or for the Windows default device the WASAPI endpoint that is
/// the Windows default at that moment (CORE-API 11, 2026-11-30). `convert` says Windows converts the rate for it, so
/// the 48 kHz rule (ROUTING 1) is the driver's to keep: only an endpoint that came from the Windows default has it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenTarget {
    pub device: Device,
    pub convert: bool,
}

impl OpenTarget {
    /// The device as the patch names it, before it is resolved (a Windows default device is not resolved yet).
    pub fn of(device: &Device) -> OpenTarget {
        OpenTarget { device: device.clone(), convert: false }
    }
}

/// Where to change a device's rate, in the words the desk shows (CORE-API 11, 2026-11-30).
pub(crate) fn rate_words(device: &Device) -> &'static str {
    if device.is_flexasio() {
        "FlexASIO plays on the Windows default output unless FlexASIO.toml names one: set that output to 48000 Hz in \
         Windows Sound settings, or choose another"
    } else if device.driver == Driver::Wasapi {
        "set it to 48000 Hz in Windows Sound settings (the device's properties, Advanced)"
    } else {
        "set it to 48000 Hz on the mixer or in its control panel"
    }
}

/// The fault of a device that cannot run at 48 kHz: its rate, and where to change it.
pub(crate) fn rate_fault(name: &str, rate: u32, device: &Device) -> DeviceFault {
    DeviceFault {
        reason: DeviceErrorReason::Rate,
        message: format!("{name} runs at {rate} Hz and Wedgeless needs 48000 Hz: {}", rate_words(device)),
    }
}

/// An audio device driver.
pub trait AudioBackend: Send + 'static {
    /// Devices the desk can choose.
    fn devices(&self) -> Result<Vec<DeviceListing>, DeviceFault>;

    /// The target to open for `target`: the same device, or for the Windows default device the WASAPI endpoint that is
    /// the Windows default at this moment. Checks it without building or starting a stream (CORE-API 11, 2026-11-30
    /// device check): the real backend asks a child process, so a driver that crashes while it is only being checked
    /// cannot stop the engine.
    fn probe(&mut self, target: &OpenTarget) -> Result<OpenTarget, DeviceFault> {
        Ok(target.clone())
    }

    /// Opens `target` at 48 kHz for input and output and starts calling `callback`. Errors: reason `rate` (the
    /// message names the device's rate and where to change it), `mismatch`, `open_failed`. A failure while running
    /// goes to `on_fault` (reason `lost`).
    fn start(&mut self, target: &OpenTarget, callback: AudioCallback, on_fault: FaultCallback) -> Result<DeviceInfo, DeviceFault>;

    /// Stops calling the callback and closes the device.
    fn stop(&mut self);
}

/// A device that exists only in memory: nothing runs until the test's `NullDriver::render`, so results are
/// deterministic. Its callback size is `device.block`.
pub struct NullBackend {
    shared: Arc<NullShared>,
}

/// The test's side of a `NullBackend`.
#[derive(Clone)]
pub struct NullDriver {
    shared: Arc<NullShared>,
}

struct NullShared {
    inputs: u32,
    outputs: u32,
    state: Mutex<NullState>,
}

struct NullState {
    callback: Option<AudioCallback>,
    on_fault: Option<FaultCallback>,
    block: u32,
    lost: bool,
    /// `stop` keeps the callback instead of dropping it (`hang_stop`).
    hang: bool,
    held: Option<AudioCallback>,
    /// Device names that do not open (`refuse`).
    refused: Vec<String>,
    /// Device names whose check fails (`fail_probe`).
    probe_failed: Vec<String>,
    /// The listing fails (`fail_devices`), like a driver that stops answering when it is asked.
    devices_failed: bool,
    /// The Windows default device's endpoint of this moment (`set_default_endpoint`).
    default_endpoint: Option<String>,
    /// How many times `start` was called (`starts`).
    starts: u32,
}

impl NullShared {
    fn lock(&self) -> std::sync::MutexGuard<'_, NullState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl NullBackend {
    /// A device with `inputs` and `outputs` channels, and the driver that runs it.
    pub fn new(inputs: u32, outputs: u32) -> (NullBackend, NullDriver) {
        let shared = Arc::new(NullShared {
            inputs,
            outputs,
            state: Mutex::new(NullState {
                callback: None,
                on_fault: None,
                block: 128,
                lost: false,
                hang: false,
                held: None,
                refused: Vec::new(),
                probe_failed: Vec::new(),
                devices_failed: false,
                default_endpoint: None,
                starts: 0,
            }),
        });
        (NullBackend { shared: shared.clone() }, NullDriver { shared })
    }
}

impl NullDriver {
    /// Runs `callbacks` device callbacks on the calling thread and returns the output (interleaved, `callbacks *
    /// block * outputs` samples). `input` is interleaved `callbacks * block * inputs` samples, or empty for silence.
    /// Call `EngineHandle::flush` first so that every command sent so far applies from the first callback.
    pub fn render(&self, callbacks: usize, input: &[f32]) -> Vec<f32> {
        let mut st = self.shared.lock();
        if st.lost {
            return Vec::new();
        }
        let block = st.block as usize;
        let ins = self.shared.inputs as usize;
        let outs = self.shared.outputs as usize;
        let Some(callback) = st.callback.as_mut() else { return Vec::new() };
        assert!(
            input.is_empty() || input.len() == callbacks * block * ins,
            "input must be empty or callbacks * block * inputs samples"
        );
        let mut out = vec![0.0f32; callbacks * block * outs];
        let zeros = if input.is_empty() { vec![0.0f32; block * ins] } else { Vec::new() };
        for k in 0..callbacks {
            let inp = if input.is_empty() { &zeros[..] } else { &input[k * block * ins..(k + 1) * block * ins] };
            let output = &mut out[k * block * outs..(k + 1) * block * outs];
            callback(AudioIo { frames: block, in_channels: ins, out_channels: outs, input: inp, output });
        }
        out
    }

    /// Fails the device as if it was unplugged (reason `lost`); `render` then returns nothing and starts fail.
    pub fn lose_device(&self) {
        let on_fault = {
            let mut st = self.shared.lock();
            st.lost = true;
            st.on_fault.take()
        };
        if let Some(mut f) = on_fault {
            f(DeviceFault { reason: DeviceErrorReason::Lost, message: "the null device was unplugged".into() });
        }
    }

    /// From now on a device of this name does not open (`open_failed`), like a driver that is not installed.
    pub fn refuse(&self, name: &str) {
        self.shared.lock().refused.push(name.to_string());
    }

    /// From now on a device of this name fails its check (`open_failed`), like a driver that crashes while it is only
    /// being checked.
    pub fn fail_probe(&self, name: &str) {
        self.shared.lock().probe_failed.push(name.to_string());
    }

    /// Lets the check succeed again (the engine retries every 2 s).
    pub fn pass_probe(&self) {
        self.shared.lock().probe_failed.clear();
    }

    /// From now on listing the devices fails, like a driver that stops answering while it is asked.
    pub fn fail_devices(&self) {
        self.shared.lock().devices_failed = true;
    }

    /// How many times the engine called `start` (a failed check must never start the device).
    pub fn starts(&self) -> u32 {
        self.shared.lock().starts
    }

    /// The endpoint the Windows default device opens from now on (`None`: this PC has no default output). Nothing
    /// real opens: the check answers with this name.
    pub fn set_default_endpoint(&self, name: Option<&str>) {
        self.shared.lock().default_endpoint = name.map(str::to_string);
    }

    /// Lets the next `start` succeed again (the engine retries every 2 s, ROUTING 1).
    pub fn restore_device(&self) {
        self.shared.lock().lost = false;
    }

    /// From now on `stop` keeps the callback instead of dropping it, like a driver whose `stop()` hangs: the engine
    /// does not get its audio core back until `release_stop`.
    pub fn hang_stop(&self) {
        self.shared.lock().hang = true;
    }

    /// Ends `hang_stop`: the kept callback is dropped (its core goes back to the engine) and `stop` works again.
    pub fn release_stop(&self) {
        let held = {
            let mut st = self.shared.lock();
            st.hang = false;
            st.held.take()
        };
        drop(held);
    }
}

impl AudioBackend for NullBackend {
    fn devices(&self) -> Result<Vec<DeviceListing>, DeviceFault> {
        if self.shared.lock().devices_failed {
            return Err(DeviceFault {
                reason: DeviceErrorReason::OpenFailed,
                message: "the null driver cannot list its devices".into(),
            });
        }
        Ok(vec![DeviceListing {
            driver: Driver::Asio,
            name: "Null".into(),
            inputs: self.shared.inputs,
            outputs: self.shared.outputs,
            rates: vec![SAMPLE_RATE],
        }])
    }

    fn probe(&mut self, target: &OpenTarget) -> Result<OpenTarget, DeviceFault> {
        let st = self.shared.lock();
        // The Windows default device is an endpoint of this moment (CORE-API 11, 2026-11-30): the check answers with
        // the one that is the default now, and Windows converts its rate.
        let target = if target.device.is_windows_default() {
            let Some(name) = st.default_endpoint.clone() else {
                return Err(DeviceFault {
                    reason: DeviceErrorReason::OpenFailed,
                    message: "this PC has no default sound output".into(),
                });
            };
            OpenTarget {
                device: Device {
                    driver: Driver::Wasapi,
                    input_name: String::new(),
                    output_name: name,
                    block: target.device.block,
                    exclusive: None,
                },
                convert: true,
            }
        } else {
            target.clone()
        };
        if st.probe_failed.contains(&target.device.output_name) {
            return Err(DeviceFault {
                reason: DeviceErrorReason::OpenFailed,
                message: format!("the check of the null device {:?} failed", target.device.output_name),
            });
        }
        Ok(target)
    }

    fn start(&mut self, target: &OpenTarget, callback: AudioCallback, on_fault: FaultCallback) -> Result<DeviceInfo, DeviceFault> {
        let device = &target.device;
        {
            let mut st = self.shared.lock();
            st.starts += 1;
            if st.lost {
                return Err(DeviceFault { reason: DeviceErrorReason::OpenFailed, message: "the null device is unplugged".into() });
            }
            if st.refused.contains(&device.output_name) {
                return Err(DeviceFault { reason: DeviceErrorReason::OpenFailed, message: format!("no audio device named {:?}", device.output_name) });
            }
            if !DEVICE_BLOCKS.contains(&device.block) {
                return Err(DeviceFault {
                    reason: DeviceErrorReason::OpenFailed,
                    message: format!("block {} is not 64, 128 or 256", device.block),
                });
            }
            st.block = device.block;
            st.on_fault = Some(on_fault);
            st.callback = Some(callback);
        }
        Ok(DeviceInfo {
            name: device.output_name.clone(),
            inputs: self.shared.inputs,
            outputs: self.shared.outputs,
            sample_rate: SAMPLE_RATE,
            callback_frames: device.block,
        })
    }

    fn stop(&mut self) {
        let callback = {
            let mut st = self.shared.lock();
            st.on_fault = None;
            let callback = st.callback.take();
            if st.hang {
                st.held = callback;
                None
            } else {
                callback
            }
        };
        drop(callback);
    }
}
