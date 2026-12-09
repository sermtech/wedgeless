//! The silent real-time device (`--device null`): a timer thread runs the engine at the pace of a real device, with no
//! hardware (CORE-API 11).
mod common;

use common::*;
use std::time::{Duration, Instant};
use wl_audio::{spawn_engine, EngineCommand, EngineConfig, TimerBackend, TIMER_DEVICE_NAME};
use wl_core::types::*;

#[test]
fn the_null_device_streams_phone_packets_at_real_time_with_no_hardware() {
    let device = Device { driver: Driver::Asio, input_name: TIMER_DEVICE_NAME.into(), output_name: TIMER_DEVICE_NAME.into(), block: 128, exclusive: None };
    let mut p = patch(vec![], vec![], 8.0);
    p.device = device;
    let st = state(p, &[("ana", mix(&[], 0.0), safety(-6.0, 500))]);
    let config = EngineConfig { block_frames: 128, state: st, catalog: catalog(vec![], vec![]), library: temp_dir("timer"), phone_queue: 4096, report_queue: 4096 };
    let engine = spawn_engine(config, TimerBackend::new(2, 2)).expect("engine starts");
    let started = Instant::now();
    while !engine.device().ok {
        assert!(started.elapsed() < Duration::from_secs(5), "the null device opens: {:?}", engine.device());
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut ana = engine.phone_audio("ana");
    let _ = engine.send(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    let t0 = Instant::now();
    let got = packets(&mut ana, 150);
    let took = t0.elapsed();
    assert_eq!(got.len(), 150);
    // 150 packets are 400 ms of audio: a free-running pump would deliver them at once.
    assert!(took >= Duration::from_millis(300), "packets come at real time, 150 took {took:?}");
    assert!(took < Duration::from_secs(4), "and not slower than real time: {took:?}");
    engine.shutdown();
}

/// Arrival gaps of one phone's packets (CORE-API 6: one every 2.67 ms) on a real-time device, for the packet pacing
/// investigation. Not part of the suite: `WL_MEASURE_DEVICE=null|<ASIO name> WL_MEASURE_SECS=60 cargo test -p wl-audio
/// --test timer_device -- --ignored --nocapture`.
#[test]
#[ignore]
fn measure_phone_packet_gaps() {
    let name = std::env::var("WL_MEASURE_DEVICE").unwrap_or_else(|_| TIMER_DEVICE_NAME.into());
    let secs: u64 = std::env::var("WL_MEASURE_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(60);
    let device = Device { driver: Driver::Asio, input_name: name.clone(), output_name: name.clone(), block: 128, exclusive: None };
    let mut p = patch(vec![], vec![], 8.0);
    p.device = device;
    let st = state(p, &[("ana", mix(&[], 0.0), safety(-6.0, 500))]);
    let config = EngineConfig { block_frames: 128, state: st, catalog: catalog(vec![], vec![]), library: temp_dir("measure"), phone_queue: 64, report_queue: 4096 };
    let mut stats = None;
    let engine = if name == TIMER_DEVICE_NAME {
        spawn_engine(config, TimerBackend::new(2, 2)).expect("engine starts")
    } else {
        let backend = wl_audio::CpalBackend::new();
        stats = Some(backend.stats());
        spawn_engine(config, backend).expect("engine starts")
    };
    let started = Instant::now();
    while !engine.device().ok {
        assert!(started.elapsed() < Duration::from_secs(5), "{name} opens: {:?}", engine.device());
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut ana = engine.phone_audio("ana");
    let _ = engine.send(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    let mut arrivals = Vec::new();
    let mut captures = Vec::new();
    let mut seqs = Vec::new();
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        let Some(b) = ana.blocking_recv() else { break };
        arrivals.push(wl_audio::server_time_us());
        let h = decode(&b).0;
        captures.push(h.capture_us);
        seqs.push(h.seq);
    }
    if let Some(s) = &stats {
        println!("{name} device: {} frames per callback, longest gap between callbacks {:.2} ms", s.callback_frames(), s.max_gap_us() as f64 / 1000.0);
    }
    engine.shutdown();
    if let Ok(path) = std::env::var("WL_MEASURE_DUMP") {
        let rows: Vec<String> = arrivals.iter().zip(&captures).zip(&seqs).map(|((a, c), s)| format!("{a},{c},{s}")).collect();
        std::fs::write(path, rows.join("\n")).unwrap();
    }
    let skip = 375; // the first second: the device settles
    let report = |what: &str, t: &[u64]| {
        let gaps: Vec<u64> = t[skip..].windows(2).map(|w| w[1].saturating_sub(w[0])).collect();
        let mut sorted = gaps.clone();
        sorted.sort_unstable();
        let over = gaps.iter().filter(|g| **g > 8_000).count();
        let minutes = (t[t.len() - 1] - t[skip]) as f64 / 60e6;
        println!(
            "{name} {what}: {} gaps over {:.2} min, max {:.2} ms, p99.9 {:.2} ms, over 8 ms {} ({:.1} per min)",
            gaps.len(),
            minutes,
            sorted[sorted.len() - 1] as f64 / 1000.0,
            sorted[sorted.len() * 999 / 1000] as f64 / 1000.0,
            over,
            over as f64 / minutes
        );
    };
    report("arrival", &arrivals);
    report("capture", &captures);
    let late: Vec<u64> = arrivals.iter().zip(&captures).skip(skip).map(|(a, c)| a.saturating_sub(*c)).collect();
    println!("{name} arrival - capture: max {:.2} ms", late.iter().max().copied().unwrap_or(0) as f64 / 1000.0);
}
