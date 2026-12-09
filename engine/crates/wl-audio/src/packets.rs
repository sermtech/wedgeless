//! Phone packets (CORE-API 6): the packet thread numbers the audio thread's frames per phone, encodes them, and
//! forwards them into each phone's bounded channel. A phone that does not keep up loses its OLDEST packets (its
//! backlog is bounded) and the next packet it gets carries the discontinuity flag, so audio never waits on a socket.
//! While no device runs, every phone gets silence packets at 375 a second.
use crate::clock::server_time_us;
use crate::consts::{BLOCK, MAX_MUSICIANS, RATE};
use crate::msg::{PacketFrame, Shared};
use bytes::Bytes;
use rtrb::Consumer;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use wl_core::packet::{Header, FLAG_DISCONTINUITY, FLAG_SILENCE};
use wl_core::types::MusicianId;

const PACKET_PERIOD: Duration = Duration::from_nanos(1_000_000_000 * BLOCK as u64 / RATE as u64);

struct PhoneOut {
    tx: mpsc::Sender<Bytes>,
    seq: u32,
    backlog: VecDeque<Vec<u8>>,
    gap: bool,
}

impl PhoneOut {
    fn push(&mut self, mut packet: Vec<u8>, cap: usize) {
        packet[4..8].copy_from_slice(&self.seq.to_le_bytes());
        self.seq = self.seq.wrapping_add(1);
        self.backlog.push_back(packet);
        while self.backlog.len() > cap {
            self.backlog.pop_front();
            self.gap = true;
        }
    }

    /// False once the receiver is gone.
    fn forward(&mut self) -> bool {
        while !self.backlog.is_empty() {
            match self.tx.try_reserve() {
                Ok(permit) => {
                    let mut p = self.backlog.pop_front().unwrap_or_default();
                    if self.gap && p.len() > 1 {
                        p[1] |= FLAG_DISCONTINUITY;
                        self.gap = false;
                    }
                    permit.send(Bytes::from(p));
                }
                Err(mpsc::error::TrySendError::Full(())) => return true,
                Err(mpsc::error::TrySendError::Closed(())) => return false,
            }
        }
        !self.tx.is_closed()
    }
}

struct PhoneState {
    phones: HashMap<MusicianId, PhoneOut>,
    slots: Vec<Option<(MusicianId, u32)>>,
}

/// Phone streams by musician and the musician of each mix slot.
pub(crate) struct PhoneReg {
    state: Mutex<PhoneState>,
    shared: Arc<Shared>,
    /// Packets a phone's queue holds (EngineConfig::phone_queue).
    queue: usize,
    /// Capacity of each phone's channel; the rest of the queue is the backlog the packet thread trims.
    pub(crate) chan_cap: usize,
    stop: AtomicBool,
}

impl PhoneReg {
    pub(crate) fn new(queue: usize, shared: Arc<Shared>) -> Arc<Self> {
        let queue = queue.max(1);
        Arc::new(PhoneReg {
            state: Mutex::new(PhoneState { phones: HashMap::new(), slots: vec![None; MAX_MUSICIANS] }),
            shared,
            queue,
            chan_cap: queue.min(16),
            stop: AtomicBool::new(false),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, PhoneState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A new stream for a musician; an earlier one closes (its sender is dropped).
    pub(crate) fn register(&self, musician_id: &str, tx: mpsc::Sender<Bytes>) {
        let phone = PhoneOut { tx, seq: 0, backlog: VecDeque::new(), gap: false };
        let mut st = self.lock();
        st.phones.insert(musician_id.to_string(), phone);
        wanted(&st, &self.shared);
    }

    pub(crate) fn set_slot(&self, slot: usize, who: Option<(MusicianId, u32)>) {
        let mut st = self.lock();
        if let Some(s) = st.slots.get_mut(slot) {
            *s = who;
        }
        wanted(&st, &self.shared);
    }

    pub(crate) fn stop(&self) {
        self.stop.store(true, Ordering::Release);
    }
}

/// Which slots the audio thread makes packet frames for: those whose musician has a phone stream.
fn wanted(st: &PhoneState, shared: &Shared) {
    for (slot, who) in st.slots.iter().enumerate() {
        let on = who.as_ref().is_some_and(|(id, _)| st.phones.contains_key(id));
        shared.phone_wanted[slot].store(on, Ordering::Relaxed);
    }
}

fn encode(frame: &PacketFrame) -> Vec<u8> {
    let header = Header { flags: frame.flags, frames: BLOCK as u16, seq: 0, capture_us: frame.capture_us };
    let mut v = Vec::with_capacity(header.packet_len());
    v.extend_from_slice(&header.to_bytes());
    if !header.silence() {
        for s in frame.pcm.iter() {
            v.extend_from_slice(&s.to_le_bytes());
        }
    }
    v
}

fn silence(capture_us: u64) -> Vec<u8> {
    Header { flags: FLAG_SILENCE, frames: BLOCK as u16, seq: 0, capture_us }.to_bytes().to_vec()
}

pub(crate) fn spawn(reg: Arc<PhoneReg>, shared: Arc<Shared>, mut ring: Consumer<PacketFrame>) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new().name("wl-packets".into()).spawn(move || {
        let mut next_silence: Option<Instant> = None;
        loop {
            if reg.stop.load(Ordering::Acquire) {
                return;
            }
            let pending = {
                let mut st = reg.lock();
                let PhoneState { phones, slots } = &mut *st;
                while let Ok(frame) = ring.pop() {
                    let Some(Some((id, epoch))) = slots.get(frame.slot as usize) else { continue };
                    if *epoch != frame.epoch {
                        continue;
                    }
                    if let Some(phone) = phones.get_mut(id) {
                        phone.push(encode(&frame), reg.queue);
                    }
                }
                if shared.device_up.load(Ordering::Acquire) || phones.is_empty() {
                    next_silence = None;
                } else {
                    let now = Instant::now();
                    let mut due = *next_silence.get_or_insert(now);
                    if now.duration_since(due) > Duration::from_millis(100) {
                        due = now;
                    }
                    while due <= now {
                        for phone in phones.values_mut() {
                            phone.push(silence(server_time_us()), reg.queue);
                        }
                        due += PACKET_PERIOD;
                    }
                    next_silence = Some(due);
                }
                let before = phones.len();
                phones.retain(|_, p| p.forward());
                let pending = phones.values().any(|p| !p.backlog.is_empty());
                if phones.len() != before {
                    wanted(&st, &shared);
                }
                pending
            };
            if pending {
                std::thread::sleep(Duration::from_micros(500));
            } else if let Some(due) = next_silence {
                std::thread::sleep(due.saturating_duration_since(Instant::now()).max(Duration::from_micros(200)));
            } else {
                std::thread::park_timeout(Duration::from_millis(20));
            }
        }
    })
}
