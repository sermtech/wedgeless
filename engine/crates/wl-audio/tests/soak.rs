//! A soak on the silent real-time device (`--device null`): two real 25-stem songs from the library crossfading back
//! and forth for the whole time, two phones joined and drained throughout, and every underrun, transport stop and lost
//! packet counted. Not part of the suite: `WL_SOAK_LIBRARY=<library> WL_SOAK_SONGS=id1,id2 WL_SOAK_MIN=30 cargo test
//! --release -p wl-audio --test soak -- --ignored --nocapture`.
mod common;

use bytes::Bytes;
use common::*;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc};
use wl_audio::{server_time_us, spawn_engine, EngineCommand, EngineConfig, EngineEvent, Reply, TimerBackend, TIMER_DEVICE_NAME};
use wl_core::timing::Timeline;
use wl_core::transport::{Catalog, CatalogSong};
use wl_core::types::*;

/// The crossfade every item is set to, and the length `transport.go_next` asks for.
const CROSSFADE_MS: u32 = 8000;
/// The song position an item ends at when it has sections, and how often `transport.go_next` is sent when it has none.
const ITEM_SECS: u64 = 60;

/// Reads one `song.json` as the server does (SONG-PACKAGE 1); read-only.
fn load_song(library: &Path, song_id: &str) -> Arc<CatalogSong> {
    let path = library.join("songs").join(song_id).join("song.json");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let song: Song = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let timeline = Timeline::new(&song).unwrap_or_else(|code| panic!("{}: tempo map refused ({code})", path.display()));
    Arc::new(CatalogSong::new(song, timeline))
}

/// The section an item ends at so a crossfade comes early: the one whose end is nearest `ITEM_SECS`, when the song has
/// one; else the song's end, which the item takes as it is.
fn item_end(song: &Song) -> Option<SectionId> {
    song.sections
        .iter()
        .filter(|s| s.end_sample > 8 * 48_000 && s.end_sample <= song.length_samples)
        .min_by_key(|s| s.end_sample.abs_diff(ITEM_SECS * 48_000))
        .map(|s| s.id.clone())
}

/// `id1, id2, id1, id2, ...`, each row crossfading into the next 8 s before an early end.
fn soak_setlist(songs: [&Song; 2], count: usize) -> Setlist {
    let items = (0..count)
        .map(|i| {
            let song = songs[i % 2];
            SetlistItem {
                id: format!("i{i}"),
                song_id: song.id.clone(),
                count_in_bars: 0,
                start_section: None,
                transition: Transition::Crossfade,
                transition_ms: Some(CROSSFADE_MS),
                end_section: item_end(song),
                arrangement_id: None,
                notes: String::new(),
            }
        })
        .collect();
    Setlist { schema: 2, id: "soak".into(), name: "soak".into(), items }
}

/// One phone's packet stream as it arrived.
#[derive(Default)]
struct PhoneStats {
    packets: u64,
    /// Packets that did not follow the one before it (a lost packet: the sequence numbers of one stream are
    /// contiguous; CORE-API 6).
    lost: u64,
    last_seq: Option<u32>,
    last_at: Option<u64>,
    max_gap_us: u64,
}

/// Drains one phone's stream as fast as it comes, so its queue never fills, and measures its arrival gaps.
fn drain(mut rx: mpsc::Receiver<Bytes>, stats: Arc<Mutex<PhoneStats>>) -> JoinHandle<()> {
    std::thread::spawn(move || {
        while let Some(b) = rx.blocking_recv() {
            let at = server_time_us();
            let seq = wl_core::packet::decode(&b).expect("a valid packet").0.seq;
            let mut s = stats.lock().unwrap_or_else(|e| e.into_inner());
            s.packets += 1;
            if let Some(prev) = s.last_seq {
                if seq.wrapping_sub(prev) != 1 {
                    s.lost += 1;
                }
            }
            if let Some(prev) = s.last_at {
                s.max_gap_us = s.max_gap_us.max(at.saturating_sub(prev));
            }
            s.last_seq = Some(seq);
            s.last_at = Some(at);
        }
    })
}

/// This process's working set (bytes).
#[cfg(windows)]
fn working_set() -> usize {
    #[repr(C)]
    struct Counters {
        cb: u32,
        page_faults: u32,
        peak_working_set: usize,
        working_set: usize,
        quota_peak_paged: usize,
        quota_paged: usize,
        quota_peak_nonpaged: usize,
        quota_nonpaged: usize,
        pagefile: usize,
        peak_pagefile: usize,
    }
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn K32GetProcessMemoryInfo(process: isize, counters: *mut Counters, cb: u32) -> i32;
    }
    let mut c = Counters {
        cb: std::mem::size_of::<Counters>() as u32,
        page_faults: 0,
        peak_working_set: 0,
        working_set: 0,
        quota_peak_paged: 0,
        quota_paged: 0,
        quota_peak_nonpaged: 0,
        quota_nonpaged: 0,
        pagefile: 0,
        peak_pagefile: 0,
    };
    // SAFETY: PROCESS_MEMORY_COUNTERS under the names above, `cb` set to its size, for this process.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    c.working_set
}

#[cfg(not(windows))]
fn working_set() -> usize {
    0
}

fn accepted(rx: wl_audio::ReplyRx) {
    let reply: Reply = rx.blocking_recv().expect("the engine answers");
    reply.expect("the transport command is accepted");
}

#[test]
#[ignore]
fn two_25_stem_songs_crossfade_for_the_whole_time() {
    let library = PathBuf::from(std::env::var("WL_SOAK_LIBRARY").expect("WL_SOAK_LIBRARY=<library folder>"));
    let wanted = std::env::var("WL_SOAK_SONGS").expect("WL_SOAK_SONGS=id1,id2");
    let ids: Vec<&str> = wanted.split(',').map(str::trim).collect();
    assert_eq!(ids.len(), 2, "WL_SOAK_SONGS is id1,id2: {wanted:?}");
    let minutes: u64 = std::env::var("WL_SOAK_MIN").ok().and_then(|s| s.parse().ok()).unwrap_or(30);
    let loaded = [load_song(&library, ids[0]), load_song(&library, ids[1])];

    let songs = [&loaded[0].song, &loaded[1].song];
    // One item per minute of the run, plus a margin, so no item ever runs out of next item.
    let items = minutes as usize + 2;
    let setlist = soak_setlist(songs, items);
    // `transport.go_next` only when an item cannot end early on its own.
    let manual = setlist.items.iter().all(|i| i.end_section.is_none());
    let catalog = Arc::new(Catalog { songs: loaded.to_vec(), setlists: vec![Arc::new(setlist)] });

    let mut p = patch(vec![], vec![output(1, true, OutputKind::House, "house")], 8.0);
    p.device = Device { driver: Driver::Asio, input_name: TIMER_DEVICE_NAME.into(), output_name: TIMER_DEVICE_NAME.into(), block: 128, exclusive: None };
    let config = EngineConfig {
        block_frames: 128,
        state: state(p, &[("ana", mix(&[("house", 0.0)], 0.0), safety(-6.0, 500)), ("ben", mix(&[("house", 0.0)], 0.0), safety(-6.0, 500))]),
        catalog,
        library: library.clone(),
        phone_queue: 4096,
        report_queue: 4096,
    };
    let engine = spawn_engine(config, TimerBackend::new(2, 2)).expect("engine starts");
    let started = Instant::now();
    while !engine.device().ok {
        assert!(started.elapsed() < Duration::from_secs(10), "the null device opens: {:?}", engine.device());
        std::thread::sleep(Duration::from_millis(5));
    }

    let stats = [Arc::new(Mutex::new(PhoneStats::default())), Arc::new(Mutex::new(PhoneStats::default()))];
    let drains = vec![drain(engine.phone_audio("ana"), stats[0].clone()), drain(engine.phone_audio("ben"), stats[1].clone())];
    for id in ["ana", "ben"] {
        let reply: Reply = engine.send(EngineCommand::PhoneJoined { musician_id: id.into() }).blocking_recv().expect("the engine answers");
        reply.expect("the phone joins");
    }
    let select = SetlistSelect { setlist_id: "soak".into(), index: Some(0), item_id: None };
    accepted(engine.send(EngineCommand::Transport { cmd: TransportCmd::Select(select), by: "soak".into() }));
    // Play straight after the select: the start waits for its audio (CORE-API 11, 2026-11-30).
    accepted(engine.send(EngineCommand::Transport { cmd: TransportCmd::Play(TransportPlay::default()), by: "soak".into() }));
    let ends = if manual { "go_next every 60 s" } else { "end_section" };
    println!("soak: {minutes} min, songs {} / {}, {items} items, crossfade {CROSSFADE_MS} ms, {ends}", ids[0], ids[1]);

    let mut events = engine.events();
    let start = Instant::now();
    let end = start + Duration::from_secs(minutes * 60);
    let (mut crossfades, mut in_transition, mut played, mut stopped) = (0usize, false, false, false);
    let mut next_report = Duration::from_secs(10);
    let mut next_go = Duration::from_secs(ITEM_SECS);
    while Instant::now() < end {
        loop {
            match events.try_recv() {
                Ok(EngineEvent::Transport(info)) => {
                    let now = info.transition.is_some();
                    if now && !in_transition {
                        crossfades += 1;
                    }
                    in_transition = now;
                    if info.state == TransportState::Playing {
                        played = true;
                    } else if played && info.state == TransportState::Stopped {
                        stopped = true;
                    }
                }
                Ok(_) => {}
                Err(broadcast::error::TryRecvError::Empty) => break,
                Err(broadcast::error::TryRecvError::Lagged(_)) => {}
                Err(_) => break,
            }
        }
        let elapsed = start.elapsed();
        if manual && elapsed >= next_go {
            // The real command: a crossfade to the next item at the next bar line.
            let _ = engine.send(EngineCommand::Transport { cmd: TransportCmd::GoNext(TransportGoNext { fade_ms: Some(CROSSFADE_MS) }), by: "soak".into() });
            next_go += Duration::from_secs(ITEM_SECS);
        }
        if elapsed >= next_report {
            let info = engine.transport();
            let gap = stats[0].lock().unwrap_or_else(|e| e.into_inner()).max_gap_us as f64 / 1000.0;
            println!(
                "{:>5} s  song {:?}  {:?}  underruns {}  max gap {:.2} ms  working set {:.1} MB",
                elapsed.as_secs(),
                info.song_id,
                info.state,
                engine.underruns(),
                gap,
                working_set() as f64 / 1e6
            );
            next_report += Duration::from_secs(10);
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    let underruns = engine.underruns();
    engine.shutdown();
    drop(engine);
    for d in drains {
        let _ = d.join();
    }
    let (lost, packets, max_gap_us) = {
        let s = stats[0].lock().unwrap_or_else(|e| e.into_inner());
        (s.lost, s.packets, s.max_gap_us)
    };
    let needed = minutes * 20 / 30;
    println!("soak done: {} crossfades, {} phone 1 packets, largest gap {:.2} ms, {} underruns", crossfades, packets, max_gap_us as f64 / 1000.0, underruns);
    assert_eq!(underruns, 0, "every stem page was ready when a block needed it");
    assert!(crossfades as u64 >= needed, "at least {needed} crossfades really ran: {crossfades}");
    assert!(!stopped, "the transport never stopped by itself");
    assert_eq!(lost, 0, "phone 1 lost {lost} packets of {packets}");
}
