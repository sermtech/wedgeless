//! The real device: ASIO (cargo feature "asio", on by default) and WASAPI through cpal 0.18.2. Device formats differ
//! (I32 or F32, callback sizes from 64 to 1024+ frames; docs/research/12): convert to interleaved f32 here.
//!
//! cpal gives separate input and output streams; the input callback queues its samples in a lock-free ring and the
//! output callback takes them, so the engine sees one duplex callback. The streams live on their own thread (built,
//! played and dropped there), so nothing depends on `cpal::Stream` being `Send`.
use crate::backend::{rate_fault, rate_words, AudioBackend, AudioCallback, AudioIo, DeviceFault, DeviceInfo, DeviceListing, FaultCallback, OpenTarget};
use crate::probe::ProbeCommand;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, FromSample, Sample, SampleFormat, SizedSample, StreamConfig, SupportedBufferSize, SupportedStreamConfigRange};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use wl_core::types::{Device, DeviceErrorReason, Driver, WINDOWS_DEFAULT};

const RATE: u32 = 48_000;
/// The engine is called in pieces of at most this many frames per device callback.
const PIECE: usize = 4096;

#[derive(Debug, Default)]
struct Counters {
    callbacks: AtomicU64,
    xruns: AtomicU64,
    frames: AtomicU32,
    max_gap_us: AtomicU64,
}

/// Counters of the running stream (for a smoke test or the engineer's stats).
#[derive(Clone, Debug, Default)]
pub struct CpalStats(Arc<Counters>);

impl CpalStats {
    /// Output callbacks so far.
    pub fn callbacks(&self) -> u64 {
        self.0.callbacks.load(Ordering::Relaxed)
    }

    /// Stream errors that were not a lost device, input overruns, and callbacks more than two periods late.
    pub fn xruns(&self) -> u64 {
        self.0.xruns.load(Ordering::Relaxed)
    }

    /// Frames of the last output callback.
    pub fn callback_frames(&self) -> u32 {
        self.0.frames.load(Ordering::Relaxed)
    }

    /// The longest time between two output callbacks, microseconds.
    pub fn max_gap_us(&self) -> u64 {
        self.0.max_gap_us.load(Ordering::Relaxed)
    }
}

/// cpal hosts and the running stream.
pub struct CpalBackend {
    running: Option<Running>,
    stats: CpalStats,
    /// The device check in a child process (CORE-API 11, 2026-11-30 device check); `None` in the child itself and for
    /// existing callers.
    probe: Option<ProbeCommand>,
}

struct Running {
    stop: mpsc::Sender<()>,
    join: JoinHandle<()>,
}

impl Default for CpalBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl CpalBackend {
    pub fn new() -> Self {
        CpalBackend { running: None, stats: CpalStats::default(), probe: None }
    }

    /// A backend that checks a device (and lists devices) in a child process of `probe`, so a driver that crashes or
    /// hangs there cannot stop the engine.
    pub fn with_probe(probe: ProbeCommand) -> Self {
        CpalBackend { running: None, stats: CpalStats::default(), probe: Some(probe) }
    }

    /// The counters of whatever stream this backend runs.
    pub fn stats(&self) -> CpalStats {
        self.stats.clone()
    }
}

fn fault(reason: DeviceErrorReason, message: impl Into<String>) -> DeviceFault {
    DeviceFault { reason, message: message.into() }
}

fn drivers() -> Vec<Driver> {
    let mut v = Vec::new();
    #[cfg(all(windows, feature = "asio"))]
    v.push(Driver::Asio);
    #[cfg(windows)]
    v.push(Driver::Wasapi);
    #[cfg(target_os = "macos")]
    v.push(Driver::CoreAudio);
    v
}

fn host(driver: Driver) -> Result<cpal::Host, DeviceFault> {
    let id = match driver {
        #[cfg(all(windows, feature = "asio"))]
        Driver::Asio => cpal::HostId::Asio,
        #[cfg(windows)]
        Driver::Wasapi => cpal::HostId::Wasapi,
        #[cfg(target_os = "macos")]
        Driver::CoreAudio => cpal::HostId::CoreAudio,
        #[allow(unreachable_patterns)]
        other => return Err(fault(DeviceErrorReason::OpenFailed, format!("driver {other:?} is not in this build"))),
    };
    cpal::host_from_id(id).map_err(|e| fault(DeviceErrorReason::OpenFailed, e.to_string()))
}

fn name_of(d: &cpal::Device) -> String {
    d.description().map(|x| x.name().to_string()).unwrap_or_else(|_| d.to_string())
}

fn find(host: &cpal::Host, name: &str, input: bool) -> Result<cpal::Device, DeviceFault> {
    let devices = host.devices().map_err(|e| fault(DeviceErrorReason::OpenFailed, e.to_string()))?;
    for d in devices {
        if name_of(&d) == name && (if input { d.supports_input() } else { d.supports_output() }) {
            return Ok(d);
        }
    }
    Err(fault(DeviceErrorReason::OpenFailed, format!("no audio device named {name:?}")))
}

fn usable(f: SampleFormat) -> bool {
    matches!(f, SampleFormat::F32 | SampleFormat::I32 | SampleFormat::I16 | SampleFormat::I24)
}

/// The config with the most channels that runs at 48 kHz in a format we convert (F32 preferred).
fn pick(name: &str, device: &Device, ranges: Vec<SupportedStreamConfigRange>) -> Result<SupportedStreamConfigRange, DeviceFault> {
    let at48 = ranges
        .iter()
        .filter(|r| r.min_sample_rate() <= RATE && RATE <= r.max_sample_rate() && usable(r.sample_format()))
        .max_by_key(|r| (r.channels(), r.sample_format() == SampleFormat::F32))
        .copied();
    at48.ok_or_else(|| {
        let rates: BTreeSet<u32> = ranges.iter().map(|r| r.max_sample_rate()).collect();
        let shown: Vec<String> = rates.iter().map(|r| r.to_string()).collect();
        // A device that cannot run at 48 kHz says its rate and where to change it (CORE-API 11, 2026-11-30).
        let advice = rate_words(device);
        fault(
            DeviceErrorReason::Rate,
            format!("{name} runs at {} Hz and Wedgeless needs 48000 Hz: {advice}", shown.join(" / ")),
        )
    })
}

fn stream_config(r: &SupportedStreamConfigRange, block: u32) -> StreamConfig {
    let buffer_size = match r.buffer_size() {
        SupportedBufferSize::Range { min, max } if (*min..=*max).contains(&block) => BufferSize::Fixed(block),
        _ => BufferSize::Default,
    };
    StreamConfig { channels: r.channels(), sample_rate: RATE, buffer_size }
}

/// The hardware part of a WASAPI endpoint name: "Speakers (Realtek USB Audio)" -> "Realtek USB Audio" (our reading
/// of "the same hardware" without container ids, which cpal does not expose).
fn hardware(name: &str) -> Option<&str> {
    let open = name.find('(')?;
    let close = name.rfind(')')?;
    (close > open).then(|| name[open + 1..close].trim())
}

struct OutState {
    callback: AudioCallback,
    input: Option<rtrb::Consumer<f32>>,
    in_ch: usize,
    out_ch: usize,
    inbuf: Vec<f32>,
    outbuf: Vec<f32>,
    stats: CpalStats,
    last: Option<Instant>,
}

impl OutState {
    fn run<T: Sample + FromSample<f32>>(&mut self, data: &mut [T]) {
        let out_ch = self.out_ch.max(1);
        let frames = data.len() / out_ch;
        let c = &self.stats.0;
        c.callbacks.fetch_add(1, Ordering::Relaxed);
        c.frames.store(frames as u32, Ordering::Relaxed);
        let now = Instant::now();
        if let Some(last) = self.last {
            let gap = now.duration_since(last).as_micros() as u64;
            c.max_gap_us.fetch_max(gap, Ordering::Relaxed);
            let period_us = frames as u64 * 1_000_000 / RATE as u64;
            if gap > 2 * period_us + 2_000 {
                c.xruns.fetch_add(1, Ordering::Relaxed);
            }
        }
        self.last = Some(now);
        let mut done = 0;
        while done < frames {
            let n = (frames - done).min(PIECE);
            let ni = n * self.in_ch;
            if let Some(ring) = self.input.as_mut() {
                let queued = ring.slots() / self.in_ch.max(1) * self.in_ch;
                if queued > 4 * ni {
                    // The input ran ahead (a stall): keep the newest two pieces only.
                    if let Ok(chunk) = ring.read_chunk(queued - 2 * ni) {
                        chunk.commit_all();
                    }
                }
                let got = ring.slots().min(ni);
                for x in self.inbuf[..got].iter_mut() {
                    *x = ring.pop().unwrap_or(0.0);
                }
                self.inbuf[got..ni].fill(0.0);
            }
            (self.callback)(AudioIo {
                frames: n,
                in_channels: self.in_ch,
                out_channels: self.out_ch,
                input: &self.inbuf[..ni],
                output: &mut self.outbuf[..n * self.out_ch],
            });
            for (d, s) in data[done * out_ch..(done + n) * out_ch].iter_mut().zip(self.outbuf.iter()) {
                *d = T::from_sample(*s);
            }
            done += n;
        }
    }
}

type ErrFn = Box<dyn FnMut(cpal::Error) + Send + 'static>;

fn error_handler(on_fault: Arc<Mutex<Option<FaultCallback>>>, stats: CpalStats) -> ErrFn {
    Box::new(move |e: cpal::Error| match e.kind() {
        cpal::ErrorKind::DeviceNotAvailable | cpal::ErrorKind::StreamInvalidated | cpal::ErrorKind::HostUnavailable => {
            let taken = on_fault.lock().unwrap_or_else(|p| p.into_inner()).take();
            if let Some(mut f) = taken {
                f(fault(DeviceErrorReason::Lost, e.to_string()));
            }
        }
        _ => {
            stats.0.xruns.fetch_add(1, Ordering::Relaxed);
        }
    })
}

fn build_out<T>(dev: &cpal::Device, cfg: &StreamConfig, mut st: OutState, err: ErrFn) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample + FromSample<f32> + Send + 'static,
{
    dev.build_output_stream::<T, _, _>(cfg.clone(), move |data: &mut [T], _| st.run(data), err, None)
}

fn build_in<T>(dev: &cpal::Device, cfg: &StreamConfig, mut ring: rtrb::Producer<f32>, stats: CpalStats, err: ErrFn) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample + Send + 'static,
    f32: FromSample<T>,
{
    dev.build_input_stream::<T, _, _>(
        cfg.clone(),
        move |data: &[T], _| {
            for &x in data {
                if ring.push(<f32 as FromSample<T>>::from_sample_(x)).is_err() {
                    stats.0.xruns.fetch_add(1, Ordering::Relaxed);
                    break;
                }
            }
        },
        err,
        None,
    )
}

fn cpal_fault(e: cpal::Error) -> DeviceFault {
    fault(DeviceErrorReason::OpenFailed, e.to_string())
}

/// What opening a device needs before a stream exists.
struct Checked {
    out_dev: cpal::Device,
    in_dev: Option<cpal::Device>,
    out_range: SupportedStreamConfigRange,
    in_range: Option<SupportedStreamConfigRange>,
}

/// The check every open runs first, with no stream built or started: the host, both devices, the mismatch rule, the
/// WASAPI rate and both picks (CORE-API 11, 2026-11-30 device check). The child process's check is this one.
fn check(target: &OpenTarget) -> Result<Checked, DeviceFault> {
    let device = &target.device;
    let host = host(device.driver)?;
    let out_dev = find(&host, &device.output_name, false)?;
    let in_dev = if device.input_name.is_empty() {
        None
    } else if device.driver == Driver::Asio || device.input_name == device.output_name {
        out_dev.supports_input().then(|| out_dev.clone())
    } else {
        if let (Some(a), Some(b)) = (hardware(&device.input_name), hardware(&device.output_name)) {
            if a != b {
                return Err(fault(
                    DeviceErrorReason::Mismatch,
                    format!("{} and {} are not the same hardware", device.input_name, device.output_name),
                ));
            }
        }
        Some(find(&host, &device.input_name, true)?)
    };
    // A Windows default endpoint lets Windows convert the rate (CORE-API 11, 2026-11-30); a named WASAPI device keeps
    // the 48 kHz rule (ROUTING 1).
    if device.driver == Driver::Wasapi && !target.convert {
        if let Ok(c) = out_dev.default_output_config() {
            if c.sample_rate() != RATE {
                return Err(rate_fault(&device.output_name, c.sample_rate(), device));
            }
        }
    }
    let out_range = pick(&device.output_name, device, out_dev.supported_output_configs().map_err(cpal_fault)?.collect())?;
    let in_range = match &in_dev {
        Some(d) => Some(pick(&device.input_name, device, d.supported_input_configs().map_err(cpal_fault)?.collect())?),
        None => None,
    };
    Ok(Checked { out_dev, in_dev, out_range, in_range })
}

/// The Windows default device as the engine opens it: the endpoint that is the Windows default now, by name (cpal
/// reroutes a stream built from its default device handle when the default changes, cpal 0.18.2 wasapi/device.rs).
fn resolve(device: &Device) -> Result<OpenTarget, DeviceFault> {
    let host = host(device.driver)?;
    let default = host
        .default_output_device()
        .ok_or_else(|| fault(DeviceErrorReason::OpenFailed, "this PC has no default sound output"))?;
    let name = name_of(&default);
    drop(default);
    let endpoint = find(&host, &name, false)?;
    drop(endpoint);
    Ok(OpenTarget {
        device: Device {
            driver: device.driver,
            input_name: String::new(),
            output_name: name,
            block: device.block,
            exclusive: None,
        },
        convert: true,
    })
}

/// The target to open (the Windows default device resolved to its endpoint), checked.
pub(crate) fn check_device(target: &OpenTarget) -> Result<OpenTarget, DeviceFault> {
    let target = if target.device.is_windows_default() { resolve(&target.device)? } else { target.clone() };
    check(&target)?;
    Ok(target)
}

/// The devices the desk can choose, listed in this process.
pub(crate) fn list_devices() -> Vec<DeviceListing> {
    let mut out = Vec::new();
    // The Windows default device is the first entry when the PC has a default output (CORE-API 11, 2026-11-30).
    #[cfg(windows)]
    out.extend(windows_default_listing());
    for driver in drivers() {
        let Ok(host) = host(driver) else { continue };
        let Ok(devices) = host.devices() else { continue };
        for d in devices {
            let mut rates = BTreeSet::new();
            let (mut inputs, mut outputs) = (0u32, 0u32);
            if let Ok(cfgs) = d.supported_input_configs() {
                for c in cfgs {
                    inputs = inputs.max(c.channels() as u32);
                    add_rates(&mut rates, &c);
                }
            }
            if let Ok(cfgs) = d.supported_output_configs() {
                for c in cfgs {
                    outputs = outputs.max(c.channels() as u32);
                    add_rates(&mut rates, &c);
                }
            }
            out.push(DeviceListing { driver, name: name_of(&d), inputs, outputs, rates: rates.into_iter().collect() });
        }
    }
    out
}

/// The rates a config range offers, of the four the desk shows.
fn add_rates(rates: &mut BTreeSet<u32>, c: &SupportedStreamConfigRange) {
    for r in [44_100, 48_000, 88_200, 96_000] {
        if c.min_sample_rate() <= r && r <= c.max_sample_rate() {
            rates.insert(r);
        }
    }
}

/// The Windows default device as the desk lists it: output only, with that output's channels and rates.
#[cfg(windows)]
fn windows_default_listing() -> Option<DeviceListing> {
    let host = host(Driver::Wasapi).ok()?;
    let d = host.default_output_device()?;
    let mut rates = BTreeSet::new();
    let mut outputs = 0u32;
    if let Ok(cfgs) = d.supported_output_configs() {
        for c in cfgs {
            outputs = outputs.max(c.channels() as u32);
            add_rates(&mut rates, &c);
        }
    }
    Some(DeviceListing { driver: Driver::Wasapi, name: WINDOWS_DEFAULT.into(), inputs: 0, outputs, rates: rates.into_iter().collect() })
}

fn open(target: &OpenTarget, callback: AudioCallback, on_fault: FaultCallback, stats: CpalStats) -> Result<(Vec<cpal::Stream>, DeviceInfo), DeviceFault> {
    let device = &target.device;
    let Checked { out_dev, in_dev, out_range, in_range } = check(target)?;
    let out_cfg = stream_config(&out_range, device.block);
    let out_ch = out_cfg.channels as usize;
    let in_ch = in_range.as_ref().map_or(0, |r| r.channels() as usize);
    let on_fault = Arc::new(Mutex::new(Some(on_fault)));
    let (ring_in, ring_out) = if in_ch > 0 {
        let (p, c) = rtrb::RingBuffer::<f32>::new(8 * PIECE * in_ch);
        (Some(p), Some(c))
    } else {
        (None, None)
    };
    let state = OutState {
        callback,
        input: ring_out,
        in_ch,
        out_ch,
        inbuf: vec![0.0; PIECE * in_ch.max(1)],
        outbuf: vec![0.0; PIECE * out_ch.max(1)],
        stats: stats.clone(),
        last: None,
    };
    let mut streams = Vec::new();
    if let (Some(dev), Some(range), Some(ring)) = (in_dev.as_ref(), in_range.as_ref(), ring_in) {
        let cfg = stream_config(range, device.block);
        let err = error_handler(on_fault.clone(), stats.clone());
        let s = match range.sample_format() {
            SampleFormat::F32 => build_in::<f32>(dev, &cfg, ring, stats.clone(), err),
            SampleFormat::I32 => build_in::<i32>(dev, &cfg, ring, stats.clone(), err),
            SampleFormat::I16 => build_in::<i16>(dev, &cfg, ring, stats.clone(), err),
            _ => build_in::<cpal::I24>(dev, &cfg, ring, stats.clone(), err),
        }
        .map_err(cpal_fault)?;
        streams.push(s);
    }
    let err = error_handler(on_fault, stats.clone());
    let s = match out_range.sample_format() {
        SampleFormat::F32 => build_out::<f32>(&out_dev, &out_cfg, state, err),
        SampleFormat::I32 => build_out::<i32>(&out_dev, &out_cfg, state, err),
        SampleFormat::I16 => build_out::<i16>(&out_dev, &out_cfg, state, err),
        _ => build_out::<cpal::I24>(&out_dev, &out_cfg, state, err),
    }
    .map_err(cpal_fault)?;
    streams.push(s);
    for s in &streams {
        s.play().map_err(cpal_fault)?;
    }
    let deadline = Instant::now() + Duration::from_secs(1);
    while stats.callback_frames() == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    let callback_frames = match stats.callback_frames() {
        0 => match out_cfg.buffer_size {
            BufferSize::Fixed(n) => n,
            BufferSize::Default => 0,
        },
        n => n,
    };
    let info = DeviceInfo { name: device.output_name.clone(), inputs: in_ch as u32, outputs: out_ch as u32, sample_rate: RATE, callback_frames };
    Ok((streams, info))
}

impl AudioBackend for CpalBackend {
    fn devices(&self) -> Result<Vec<DeviceListing>, DeviceFault> {
        // With a child, every listing is asked there: a driver that crashes while it is listed cannot stop the engine
        // (the control thread lists only while nothing runs).
        match self.probe.as_ref() {
            Some(probe) => probe.devices(),
            None => Ok(list_devices()),
        }
    }

    fn probe(&mut self, target: &OpenTarget) -> Result<OpenTarget, DeviceFault> {
        // A stream this backend still holds is the backend's own to close (a device that was lost drops its callback
        // without `stop`): the child would find the driver busy otherwise.
        self.stop();
        // Without a child, `start` runs the check itself, in this process: the Windows default is resolved here.
        match self.probe.as_ref() {
            Some(probe) => probe.probe(target),
            None => {
                if target.device.is_windows_default() {
                    resolve(&target.device)
                } else {
                    Ok(target.clone())
                }
            }
        }
    }

    fn start(&mut self, target: &OpenTarget, callback: AudioCallback, on_fault: FaultCallback) -> Result<DeviceInfo, DeviceFault> {
        self.stop();
        let (res_tx, res_rx) = mpsc::channel();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let dev = target.clone();
        let stats = self.stats.clone();
        stats.0.frames.store(0, Ordering::Relaxed);
        let join = std::thread::Builder::new()
            .name("wl-cpal".into())
            .spawn(move || match open(&dev, callback, on_fault, stats) {
                Ok((streams, info)) => {
                    let _ = res_tx.send(Ok(info));
                    let _ = stop_rx.recv();
                    drop(streams);
                }
                Err(f) => {
                    let _ = res_tx.send(Err(f));
                }
            })
            .map_err(|e| fault(DeviceErrorReason::OpenFailed, e.to_string()))?;
        match res_rx.recv_timeout(Duration::from_secs(15)) {
            Ok(Ok(info)) => {
                self.running = Some(Running { stop: stop_tx, join });
                Ok(info)
            }
            Ok(Err(f)) => {
                let _ = join.join();
                Err(f)
            }
            Err(_) => {
                drop(stop_tx);
                Err(fault(DeviceErrorReason::OpenFailed, "the audio driver did not answer within 15 s"))
            }
        }
    }

    fn stop(&mut self) {
        if let Some(r) = self.running.take() {
            let _ = r.stop.send(());
            let _ = r.join.join();
        }
    }
}

impl Drop for CpalBackend {
    fn drop(&mut self) {
        self.stop();
    }
}
