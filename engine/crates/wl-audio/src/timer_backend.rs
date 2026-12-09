//! A real-time silent audio device with no hardware (`wedgeless --device null`, CORE-API 11): a timer thread calls the
//! engine's callback every block with silent input, at the pace of a real device, so the real server and the
//! end-to-end tests can play, jump and stream to phones on a PC with no audio device.
use crate::backend::{AudioBackend, AudioCallback, AudioIo, DeviceFault, DeviceInfo, DeviceListing, FaultCallback, OpenTarget};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use wl_core::types::limits::DEVICE_BLOCKS;
use wl_core::types::{DeviceErrorReason, Driver, SAMPLE_RATE};

/// The one device name this backend has.
pub const TIMER_DEVICE_NAME: &str = "null";

/// A silent device of `inputs` x `outputs` channels, driven by its own thread.
pub struct TimerBackend {
    inputs: u32,
    outputs: u32,
    running: Option<(Arc<AtomicBool>, JoinHandle<()>)>,
}

impl TimerBackend {
    pub fn new(inputs: u32, outputs: u32) -> Self {
        TimerBackend { inputs, outputs, running: None }
    }
}

/// Waits until `t`: a sleep for most of it, then yields, so a block is late by well under a millisecond.
fn wait_until(t: Instant) {
    loop {
        let now = Instant::now();
        if now >= t {
            return;
        }
        let left = t - now;
        if left > Duration::from_millis(2) {
            std::thread::sleep(left - Duration::from_millis(1));
        } else {
            std::thread::yield_now();
        }
    }
}

impl AudioBackend for TimerBackend {
    fn devices(&self) -> Result<Vec<DeviceListing>, DeviceFault> {
        Ok(vec![DeviceListing {
            driver: Driver::Asio,
            name: TIMER_DEVICE_NAME.into(),
            inputs: self.inputs,
            outputs: self.outputs,
            rates: vec![SAMPLE_RATE],
        }])
    }

    fn start(&mut self, target: &OpenTarget, mut callback: AudioCallback, _on_fault: FaultCallback) -> Result<DeviceInfo, DeviceFault> {
        let device = &target.device;
        let open_failed = |message: String| DeviceFault { reason: DeviceErrorReason::OpenFailed, message };
        if device.input_name != TIMER_DEVICE_NAME || device.output_name != TIMER_DEVICE_NAME {
            return Err(open_failed(format!("this backend has only the device {TIMER_DEVICE_NAME:?}")));
        }
        if !DEVICE_BLOCKS.contains(&device.block) {
            return Err(open_failed(format!("block {} is not 64, 128 or 256", device.block)));
        }
        self.stop();
        let (frames, ins, outs) = (device.block as usize, self.inputs as usize, self.outputs as usize);
        let period = Duration::from_secs_f64(frames as f64 / SAMPLE_RATE as f64);
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = std::thread::Builder::new()
            .name("wl-null-device".into())
            .spawn(move || {
                let input = vec![0.0f32; frames * ins];
                let mut output = vec![0.0f32; frames * outs];
                let mut next = Instant::now() + period;
                while !flag.load(Ordering::Acquire) {
                    wait_until(next);
                    output.fill(0.0);
                    callback(AudioIo { frames, in_channels: ins, out_channels: outs, input: &input, output: &mut output });
                    next += period;
                    // A stalled PC does not make the device run a burst of blocks to catch up.
                    let now = Instant::now();
                    if now > next + Duration::from_millis(250) {
                        next = now;
                    }
                }
            })
            .map_err(|e| open_failed(format!("the null device thread did not start: {e}")))?;
        self.running = Some((stop, thread));
        Ok(DeviceInfo {
            name: TIMER_DEVICE_NAME.into(),
            inputs: self.inputs,
            outputs: self.outputs,
            sample_rate: SAMPLE_RATE,
            callback_frames: device.block,
        })
    }

    fn stop(&mut self) {
        if let Some((stop, thread)) = self.running.take() {
            stop.store(true, Ordering::Release);
            let _ = thread.join();
        }
    }
}

impl Drop for TimerBackend {
    fn drop(&mut self) {
        self.stop();
    }
}
