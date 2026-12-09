//! Starting the engine and talking to it.
use crate::backend::{AudioBackend, DeviceFault, DeviceListing};
use crate::clock::server_time_us;
use crate::command::{EngineCommand, ReplyRx};
use crate::config::EngineConfig;
use crate::control::{Control, ControlParts, Ctl, Status};
use crate::core::CoreQueues;
use crate::error::EngineError;
use crate::event::EngineEvent;
use crate::msg::Shared;
use crate::packets::PhoneReg;
#[cfg(feature = "test-support")]
use crate::stems::ReaderMsg;
use crate::stems::{spawn_reader, PagePool};
use bytes::Bytes;
use rtrb::RingBuffer;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, oneshot};
use wl_core::types::{Device, DeviceStatus, TransportInfo};

/// Starts the engine threads and opens `config.state.patch.device` (if any) on `backend`. A device that fails to
/// open does not fail this call: the engine runs, reports `EngineEvent::Device` and retries every 2 s.
pub fn spawn_engine<B: AudioBackend>(config: EngineConfig, backend: B) -> Result<EngineHandle, EngineError> {
    // The clock starts here, never inside the audio callback.
    let _ = server_time_us();
    let (events, _) = broadcast::channel(4096);
    let shared = Shared::new();
    let pool = PagePool::new();
    let phones = PhoneReg::new(config.phone_queue, shared.clone());
    let status = Status::new();
    let (to_audio, rx) = RingBuffer::new(4096);
    let (reports_tx, reports) = RingBuffer::new(config.report_queue.max(1));
    // One slot: the whole transport, sent only when a report was lost (CORE-API 11, 2026-11-30).
    let (snapshot_tx, snapshot) = RingBuffer::new(1);
    let (trash_tx, trash) = RingBuffer::new(4096);
    let (packets_tx, packets_rx) = RingBuffer::new(4096);
    let (meters_tx, meters) = RingBuffer::new(64);
    let (reader, reader_join) = spawn_reader(pool.clone(), events.clone())?;
    let packet_join = crate::packets::spawn(phones.clone(), shared.clone(), packets_rx)?;
    let _ = shared.packet.set(packet_join.thread().clone());
    let (ctl_tx, ctl_rx) = std::sync::mpsc::channel();
    let parts = ControlParts {
        to_audio,
        reports,
        snapshot,
        trash,
        meters,
        core_q: CoreQueues {
            rx,
            reports: reports_tx,
            snapshot: snapshot_tx,
            trash: trash_tx,
            packets: packets_tx,
            meters: meters_tx,
        },
        pool,
        shared: shared.clone(),
        status: status.clone(),
        events: events.clone(),
        reader,
        phones: phones.clone(),
        ctl_tx: ctl_tx.clone(),
    };
    #[cfg(feature = "test-support")]
    let stems = parts.reader.clone();
    let control = match Control::new(config, backend, parts) {
        Ok(c) => c,
        Err(e) => {
            phones.stop();
            shared.wake_packet();
            return Err(e);
        }
    };
    let control_join = std::thread::Builder::new().name("wl-engine".into()).spawn(move || control.run(ctl_rx))?;
    let _ = shared.control.set(control_join.thread().clone());
    shared.wake_control();
    let inner = HandleInner {
        ctl: ctl_tx,
        shared,
        status,
        events,
        phones,
        #[cfg(feature = "test-support")]
        stems,
        threads: Mutex::new(vec![control_join, reader_join, packet_join]),
    };
    Ok(EngineHandle { inner: Arc::new(inner) })
}

/// A cheap, cloneable handle to the running engine; usable from any thread and from async code (nothing blocks
/// except `flush` and `shutdown`).
#[derive(Clone)]
pub struct EngineHandle {
    inner: Arc<HandleInner>,
}

struct HandleInner {
    ctl: std::sync::mpsc::Sender<Ctl>,
    shared: Arc<Shared>,
    status: Arc<Status>,
    events: broadcast::Sender<EngineEvent>,
    phones: Arc<PhoneReg>,
    #[cfg(feature = "test-support")]
    stems: std::sync::mpsc::Sender<ReaderMsg>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl Drop for HandleInner {
    fn drop(&mut self) {
        let (tx, _rx) = oneshot::channel();
        let _ = self.ctl.send(Ctl::Cmd(EngineCommand::Shutdown, tx));
        self.shared.wake_control();
    }
}

impl EngineHandle {
    /// Queues a command; the receiver gets the engine's answer (drop it if you do not need it).
    pub fn send(&self, cmd: EngineCommand) -> ReplyRx {
        let (tx, rx) = oneshot::channel();
        let _ = self.inner.ctl.send(Ctl::Cmd(cmd, tx));
        self.inner.shared.wake_control();
        rx
    }

    /// Returns once every command sent before it will apply at the next block the audio thread renders, the stem
    /// reader holds what the transport needs next and the pad's files are decoded. Tests with `NullBackend` call it before
    /// `NullDriver::render` for determinism.
    pub fn flush(&self) {
        let (tx, rx) = std::sync::mpsc::channel();
        if self.inner.ctl.send(Ctl::Flush(tx)).is_ok() {
            self.inner.shared.wake_control();
            let _ = rx.recv_timeout(Duration::from_secs(10));
        }
    }

    /// From now on the stem reader loads nothing until `on` is false, like a disk that does not answer: tests of a start
    /// whose audio is late (CORE-API 11, 2026-11-30).
    #[cfg(feature = "test-support")]
    pub fn hold_stems(&self, on: bool) {
        let _ = self.inner.stems.send(ReaderMsg::Hold(on));
    }

    /// Returns once the control thread does nothing any more, until the sender it returns is dropped: tests of what the
    /// audio thread does before the control thread knows. What is sent meanwhile is handled in one go, unaware of it.
    #[cfg(feature = "test-support")]
    pub fn hold_control(&self) -> std::sync::mpsc::Sender<()> {
        let (entered_tx, entered) = std::sync::mpsc::channel();
        let (release, held) = std::sync::mpsc::channel();
        let _ = self.inner.ctl.send(Ctl::Hold(entered_tx, held));
        self.inner.shared.wake_control();
        let _ = entered.recv_timeout(Duration::from_secs(10));
        release
    }

    /// A new subscription to engine events (transport, cues, meters, device, alerts).
    pub fn events(&self) -> broadcast::Receiver<EngineEvent> {
        self.inner.events.subscribe()
    }

    /// The packet stream of one musician's mix (CORE-API 6): one `wl_core::packet` per item, 375 a second, silence
    /// packets while the device is lost or the musician is silent. A second call for the same musician closes the
    /// first stream (a seat taken over).
    pub fn phone_audio(&self, musician_id: &str) -> mpsc::Receiver<Bytes> {
        let (tx, rx) = mpsc::channel(self.inner.phones.chan_cap);
        self.inner.phones.register(musician_id, tx);
        self.inner.shared.wake_packet();
        rx
    }

    /// Stem pages that were not ready when a block needed them, since the engine started.
    pub fn underruns(&self) -> u64 {
        self.inner.shared.underruns.load(Ordering::Relaxed)
    }

    /// The latest transport state.
    pub fn transport(&self) -> TransportInfo {
        self.inner.status.transport.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The device status for `state.device`.
    pub fn device(&self) -> DeviceStatus {
        self.inner.status.device.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The device the engine runs, or retries every 2 s: the one the saved state names (CORE-API 11). `None` before
    /// any device was chosen.
    pub fn selected_device(&self) -> Option<Device> {
        self.inner.status.selected.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Devices the desk can choose (from the backend, listed while no device runs: at start and after a loss).
    pub fn devices(&self) -> Result<Vec<DeviceListing>, DeviceFault> {
        self.inner.status.devices.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// `EngineCommand::Shutdown` and waits for the threads to end.
    pub fn shutdown(&self) {
        let _ = self.send(EngineCommand::Shutdown);
        let threads: Vec<JoinHandle<()>> = std::mem::take(&mut *self.inner.threads.lock().unwrap_or_else(|e| e.into_inner()));
        for t in threads {
            let _ = t.join();
        }
    }
}
