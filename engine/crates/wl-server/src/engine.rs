//! The engine as the server sees it: the real `wl_audio::EngineHandle`, or a `FakeEngine` for server tests.

use bytes::Bytes;
use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard};
use tokio::sync::{broadcast, mpsc, oneshot};
use wl_audio::{DeviceFault, DeviceListing, EngineCommand, EngineEvent, EngineHandle, Reply, ReplyRx};
use wl_core::types::{Device, DeviceStatus, Driver, TransportInfo};

/// What the server needs from the engine. Object safe: the app holds an `Arc<dyn EngineControl>`.
pub trait EngineControl: Send + Sync + 'static {
    fn send(&self, cmd: EngineCommand) -> ReplyRx;
    fn events(&self) -> broadcast::Receiver<EngineEvent>;
    fn phone_audio(&self, musician_id: &str) -> mpsc::Receiver<Bytes>;
    fn transport(&self) -> TransportInfo;
    fn device(&self) -> DeviceStatus;
    fn devices(&self) -> Result<Vec<DeviceListing>, DeviceFault>;
    /// The device the engine runs or retries every 2 s (the saved state names this one, CORE-API 11).
    fn selected_device(&self) -> Option<Device>;
}

impl EngineControl for EngineHandle {
    fn send(&self, cmd: EngineCommand) -> ReplyRx {
        EngineHandle::send(self, cmd)
    }
    fn events(&self) -> broadcast::Receiver<EngineEvent> {
        EngineHandle::events(self)
    }
    fn phone_audio(&self, musician_id: &str) -> mpsc::Receiver<Bytes> {
        EngineHandle::phone_audio(self, musician_id)
    }
    fn transport(&self) -> TransportInfo {
        EngineHandle::transport(self)
    }
    fn device(&self) -> DeviceStatus {
        EngineHandle::device(self)
    }
    fn devices(&self) -> Result<Vec<DeviceListing>, DeviceFault> {
        EngineHandle::devices(self)
    }
    fn selected_device(&self) -> Option<Device> {
        EngineHandle::selected_device(self)
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A scripted engine for server tests: records every command, answers each with the next scripted reply (default
/// `Ok`), lets the test push events and phone packets.
pub struct FakeEngine {
    sent: Mutex<Vec<EngineCommand>>,
    replies: Mutex<VecDeque<Reply>>,
    events: broadcast::Sender<EngineEvent>,
    phones: Mutex<HashMap<String, mpsc::Sender<Bytes>>>,
    transport: Mutex<TransportInfo>,
    device: Mutex<DeviceStatus>,
    devices: Vec<DeviceListing>,
    selected: Mutex<Option<Device>>,
}

impl Default for FakeEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeEngine {
    pub fn new() -> Self {
        FakeEngine {
            sent: Mutex::new(Vec::new()),
            replies: Mutex::new(VecDeque::new()),
            events: broadcast::channel(256).0,
            phones: Mutex::new(HashMap::new()),
            transport: Mutex::new(TransportInfo::default()),
            device: Mutex::new(DeviceStatus { ok: true, reason: None, message: None, opened: None }),
            devices: vec![DeviceListing {
                driver: Driver::Asio,
                name: "Fake ASIO".into(),
                inputs: 32,
                outputs: 32,
                rates: vec![48_000],
            }],
            selected: Mutex::new(None),
        }
    }

    /// A fake engine whose `devices()` lists these devices (the default lists one 32 x 32 "Fake ASIO").
    pub fn with_devices(devices: Vec<DeviceListing>) -> Self {
        FakeEngine { devices, ..Self::new() }
    }

    /// Every command sent so far, oldest first.
    pub fn sent(&self) -> Vec<EngineCommand> {
        lock(&self.sent).clone()
    }

    /// The answer to the next command (then back to `Ok`).
    pub fn reply_next(&self, reply: wl_audio::Reply) {
        lock(&self.replies).push_back(reply);
    }

    /// Delivers an event to every subscriber.
    pub fn push_event(&self, event: EngineEvent) {
        let _ = self.events.send(event);
    }

    /// Sends one packet to a musician's `phone_audio` stream.
    pub fn push_packet(&self, musician_id: &str, packet: Bytes) {
        if let Some(tx) = lock(&self.phones).get(musician_id) {
            let _ = tx.try_send(packet);
        }
    }

    pub fn set_transport(&self, info: TransportInfo) {
        *lock(&self.transport) = info;
    }
}

impl EngineControl for FakeEngine {
    fn send(&self, cmd: EngineCommand) -> ReplyRx {
        let reply = lock(&self.replies).pop_front().unwrap_or(Ok(()));
        // As the real engine: a device that opens is selected; one that does not is kept only when no device ran.
        if let EngineCommand::SelectDevice(d) = &cmd {
            if reply.is_ok() || !lock(&self.device).ok {
                *lock(&self.selected) = Some(d.clone());
            }
        }
        lock(&self.sent).push(cmd);
        let (tx, rx) = oneshot::channel();
        let _ = tx.send(reply);
        rx
    }
    fn events(&self) -> broadcast::Receiver<EngineEvent> {
        self.events.subscribe()
    }
    fn phone_audio(&self, musician_id: &str) -> mpsc::Receiver<Bytes> {
        // A second stream for the same musician closes the first (its sender is dropped), as the real engine does.
        let (tx, rx) = mpsc::channel(64);
        lock(&self.phones).insert(musician_id.to_string(), tx);
        rx
    }
    fn transport(&self) -> TransportInfo {
        lock(&self.transport).clone()
    }
    fn device(&self) -> DeviceStatus {
        lock(&self.device).clone()
    }
    fn devices(&self) -> Result<Vec<DeviceListing>, DeviceFault> {
        Ok(self.devices.clone())
    }
    fn selected_device(&self) -> Option<Device> {
        lock(&self.selected).clone()
    }
}
