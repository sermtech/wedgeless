//! Manual smoke test of the real device path: opens an ASIO driver (FlexASIO by default) through the engine for 3 s
//! with one phone mix (input 1, no device outputs patched, so nothing is played), then prints packet and xrun counts.
//!
//! Run from engine/: `cargo run -p wl-audio --example asio_smoke [driver name]` (ASIO env as in docs/BUILD.md).
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::error::TryRecvError;
use wl_audio::{spawn_engine, CpalBackend, EngineCommand, EngineConfig, EngineEvent};
use wl_core::packet::{decode, FLAG_DISCONTINUITY, FLAG_SILENCE};
use wl_core::transport::Catalog;
use wl_core::types::*;

fn main() {
    let name = std::env::args().nth(1).unwrap_or_else(|| "FlexASIO".into());
    let device = Device { driver: Driver::Asio, input_name: name.clone(), output_name: name.clone(), block: 128, exclusive: None };
    let backend = CpalBackend::new();
    let stats = backend.stats();
    let mut state = SavedState::fresh();
    state.musicians.push(Musician { id: "ana".into(), name: "Ana".into(), role: Role::Musician });
    let mut sends = BTreeMap::new();
    sends.insert(Source::Input(1), SendState { db: Some(0.0), mute: false, pan: 0.0 });
    let mix = Mix { sends, me: Vec::new(), master_db: Some(-6.0), tone: Tone::Natural, ceiling_db: -6.0, buffer: BufferMode::Balanced };
    state.mixes.insert("ana".into(), mix);
    let input = PatchInput { input: 1, name: "In 1".into(), role: "other".into(), color: None, stereo: false };
    state.patch = Some(Patch { schema: 1, device, inputs: vec![input], outputs: Vec::new(), house_delay_ms: 8.0, confirmed: None });
    let config = EngineConfig {
        block_frames: 128,
        state,
        catalog: Arc::new(Catalog::default()),
        library: std::env::temp_dir().join("wl-asio-smoke"),
        phone_queue: 4000,
        report_queue: 4096,
    };
    let started = Instant::now();
    let engine = spawn_engine(config, backend).expect("the engine starts");
    println!("open took {} ms; device status {:?}", started.elapsed().as_millis(), engine.device());
    let mut events = engine.events();
    let mut phone = engine.phone_audio("ana");
    let _ = engine.send(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    let t0 = Instant::now();
    let (mut packets, mut silent, mut resyncs, mut gaps, mut peak) = (0u64, 0u64, 0u64, 0u64, 0i32);
    let mut last_seq: Option<u32> = None;
    while t0.elapsed() < Duration::from_secs(3) {
        match phone.try_recv() {
            Ok(b) => {
                let (h, pcm) = decode(&b).expect("a valid packet");
                packets += 1;
                if h.flags & FLAG_SILENCE != 0 {
                    silent += 1;
                }
                if h.flags & FLAG_DISCONTINUITY != 0 {
                    resyncs += 1;
                }
                if last_seq.is_some_and(|s| h.seq != s.wrapping_add(1)) {
                    gaps += 1;
                }
                last_seq = Some(h.seq);
                for s in pcm.chunks_exact(2) {
                    peak = peak.max(i16::from_le_bytes([s[0], s[1]]).unsigned_abs() as i32);
                }
            }
            Err(TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(1)),
            Err(TryRecvError::Disconnected) => break,
        }
    }
    let secs = t0.elapsed().as_secs_f64();
    while let Ok(e) = events.try_recv() {
        if matches!(e, EngineEvent::Device { .. } | EngineEvent::Alert(_)) {
            println!("event: {e:?}");
        }
    }
    println!("driver {name}: {} callbacks of {} frames, longest gap {} us", stats.callbacks(), stats.callback_frames(), stats.max_gap_us());
    println!(
        "phone ana: {packets} packets in {secs:.2} s ({:.0}/s, expected 375/s), {silent} silent, {resyncs} discontinuity, {gaps} sequence gaps, peak {peak} of 32767",
        packets as f64 / secs
    );
    println!("xruns: {}", stats.xruns());
    engine.shutdown();
}
