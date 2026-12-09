//! The main-bus safety limiter (dsp/CONTRACT.md, Phase 2 modules, limiter).
//! True peak is measured here by METER_16X, a 16x Kaiser-windowed sinc that shares nothing with the module's detector.
use wl_dsp::error::DspError;
use wl_dsp::model::{ParamMap, ParamValue};
use wl_dsp::module::{BlockIo, KeyInput, Module, ProcessConfig};
use wl_dsp::modules::limiter::Limiter;
use std::f64::consts::PI;
use std::fmt::Write as _;

mod common;
use common::heap_ops_during;

const RATES: [u32; 2] = [44_100, 48_000];
const CEILING: usize = 0;
const RELEASE: usize = 1;
const ALLOWED_OVER_DB: f64 = 0.05;
const SIGNAL_FRAMES: usize = 3_000;
const TAIL_FRAMES: usize = 400;

const METER_PHASES: usize = 16;
const METER_HALF: usize = 96;
const METER_BETA: f64 = 10.0;
const NYQUIST_FLIP_REACH: usize = 1024;
/// Half a second each side: the gain has left the onset's release before the flip arrives.
const SETTLED_FLIP_REACH: usize = 24_000;
/// Meter this far around the flip.
const SETTLED_FLIP_SCAN: usize = 150;
/// The longer meter of the contract's known limit: 1024 taps. Reported, never asserted.
const LONG_METER_HALF: usize = 512;

fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term) = (1.0, 1.0);
    for k in 1..64 {
        term *= (x / (2.0 * k as f64)) * (x / (2.0 * k as f64));
        sum += term;
    }
    sum
}

/// METER_16X: per phase, 2 * METER_HALF taps of sinc under a Kaiser window (beta 10).
fn meter_table() -> Vec<f32> {
    meter_table_of(METER_HALF)
}

fn meter_table_of(half: usize) -> Vec<f32> {
    let taps = 2 * half;
    let mut table = vec![0.0f32; METER_PHASES * taps];
    for phase in 0..METER_PHASES {
        let t = phase as f64 / METER_PHASES as f64;
        for tap in 0..taps {
            let u = t + (half as f64 - 1.0) - tap as f64;
            let sinc = if u == 0.0 { 1.0 } else { (PI * u).sin() / (PI * u) };
            let edge = u / half as f64;
            let window = bessel_i0(METER_BETA * (1.0 - edge * edge).max(0.0).sqrt()) / bessel_i0(METER_BETA);
            table[phase * taps + tap] = (sinc * window) as f32;
        }
    }
    table
}

fn true_peak(table: &[f32], audio: &[f32]) -> f64 {
    let taps = 2 * METER_HALF;
    let mut padded = vec![0.0f32; audio.len() + 2 * taps];
    padded[taps..taps + audio.len()].copy_from_slice(audio);
    let mut peak = 0.0f32;
    for start in 0..padded.len() - taps {
        let window = &padded[start..start + taps];
        if window.iter().all(|&s| s == 0.0) {
            continue;
        }
        for phase in table.chunks_exact(taps) {
            let value: f32 = phase.iter().zip(window).map(|(c, s)| c * s).sum();
            peak = peak.max(value.abs());
        }
    }
    peak as f64
}

/// The true peak of audio[from..to], reading real neighbours on both sides so the slice edges add no ringing.
fn true_peak_within(table: &[f32], audio: &[f32], from: usize, to: usize) -> f64 {
    true_peak_within_of(table, METER_HALF, audio, from, to)
}

fn true_peak_within_of(table: &[f32], half: usize, audio: &[f32], from: usize, to: usize) -> f64 {
    let taps = 2 * half;
    let mut peak = 0.0f32;
    for at in from..to {
        let window = &audio[at + 1 - half..at + 1 + half];
        debug_assert_eq!(window.len(), taps);
        for phase in table.chunks_exact(taps) {
            let value: f32 = phase.iter().zip(window).map(|(c, s)| c * s).sum();
            peak = peak.max(value.abs());
        }
    }
    peak as f64
}

fn make(sample_rate: u32, channels: usize) -> Limiter {
    let mut m = Limiter::new();
    m.prepare(&ProcessConfig { sample_rate, max_block: 256, channels, stereo: wl_dsp::model::StereoMode::Linked }).unwrap();
    m
}

fn run_stereo(m: &mut Limiter, left: &mut [f32], right: &mut [f32], block: usize) {
    for (l, r) in left.chunks_mut(block).zip(right.chunks_mut(block)) {
        m.process(&mut BlockIo { left: l, right: Some(r), key: KeyInput::Own });
    }
}

fn run_mono(m: &mut Limiter, audio: &mut [f32], block: usize) {
    for chunk in audio.chunks_mut(block) {
        m.process(&mut BlockIo { left: chunk, right: None, key: KeyInput::Own });
    }
}

fn sine(sr: u32, hz: f64, amp: f64, phase: f64, frames: usize) -> Vec<f32> {
    (0..frames).map(|n| (amp * (2.0 * PI * hz * n as f64 / sr as f64 + phase).sin()) as f32).collect()
}

fn noise(seed: u64, frames: usize) -> Vec<f32> {
    let mut state = seed;
    (0..frames)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state as f64 / u64::MAX as f64 * 2.0 - 1.0) as f32
        })
        .collect()
}

fn clipped_noise(seed: u64, frames: usize) -> Vec<f32> {
    let gain = 10f32.powf(12.0 / 20.0);
    noise(seed, frames).iter().map(|s| (s * gain).clamp(-1.0, 1.0)).collect()
}

fn square(sr: u32, hz: f64, frames: usize) -> Vec<f32> {
    (0..frames).map(|n| if (hz * n as f64 / sr as f64).fract() < 0.5 { 1.0 } else { -1.0 }).collect()
}

fn impulses(amp: f32, spacing: usize, frames: usize) -> Vec<f32> {
    (0..frames).map(|n| if n % spacing == 100 % spacing { amp } else { 0.0 }).collect()
}

/// (class, left, right): every signal class the contract names.
fn signal_classes(sr: u32) -> Vec<(String, Vec<f32>, Vec<f32>)> {
    let n = SIGNAL_FRAMES;
    let top = 20_000f64.min(0.45 * sr as f64);
    let mut out = Vec::new();
    for hz in [100.0, 997.0, 5_000.0, 12_000.0, top] {
        let s = sine(sr, hz, 2.0, 0.3, n);
        out.push((format!("sine {hz:.0} Hz +6 dB"), s.clone(), s));
    }
    let quarter = sine(sr, sr as f64 / 4.0, 2f64.sqrt(), PI / 4.0, n);
    out.push(("inter-sample fs/4 45 deg".to_string(), quarter.clone(), quarter));
    let pattern: Vec<f32> = (0..n).map(|i| if (i / 2) % 2 == 0 { 1.0 } else { -1.0 }).collect();
    out.push(("inter-sample ++-- pattern".to_string(), pattern.clone(), pattern));
    let burst: Vec<f32> = (0..n).map(|i| if (500..532).contains(&i) { if i % 2 == 0 { 1.0 } else { -1.0 } } else { 0.0 }).collect();
    out.push(("inter-sample alternating burst".to_string(), burst.clone(), burst));
    for hz in [997.0, 5_000.0] {
        let s = square(sr, hz, n);
        out.push((format!("square {hz:.0} Hz full scale"), s.clone(), s));
    }
    out.push(("impulse 1.0".to_string(), impulses(1.0, n, n), impulses(1.0, n, n)));
    out.push(("impulse train 4.0".to_string(), impulses(4.0, 211, n), impulses(-4.0, 211, n)));
    for (i, (a, b)) in [(0x9E37_79B9_7F4A_7C15u64, 0xD1B5_4A32_D192_ED03u64), (0x2545_F491_4F6C_DD1D, 0x8CB9_2BA7_2F3D_8DD7), (0x0123_4567_89AB_CDEF, 0xFEDC_BA98_7654_3211)].into_iter().enumerate() {
        out.push((format!("clipped noise +12 dB seed {i}"), clipped_noise(a, n), clipped_noise(b, n)));
    }
    out.push(("inter-sample sign-of-sinc 64".to_string(), sign_of_sinc(64, n), sign_of_sinc(64, n)));
    let flip = nyquist_flip(NYQUIST_FLIP_REACH, n);
    out.push((format!("inter-sample Nyquist phase flip {NYQUIST_FLIP_REACH}"), flip.clone(), flip));
    out
}

/// The limited output of a settled Nyquist tone with one phase flip, and where the flip leaves the limiter.
fn settled_flip(sr: u32, ceiling_db: f32, release_ms: f32) -> (Vec<f32>, usize) {
    let frames = 2 * SETTLED_FLIP_REACH + 1_000;
    let mut m = make(sr, 1);
    m.set_param(CEILING, ceiling_db);
    m.set_param(RELEASE, release_ms);
    m.reset();
    let at = frames / 2 + m.latency_samples() as usize;
    let mut out = nyquist_flip(SETTLED_FLIP_REACH, frames);
    run_mono(&mut m, &mut out, 64);
    (out, at)
}

/// A full-scale Nyquist tone, 'reach' samples each side of the middle, whose phase flips once at the middle.
fn nyquist_flip(reach: usize, frames: usize) -> Vec<f32> {
    let center = (frames / 2) as i64;
    let reach = reach as i64;
    (0..frames as i64)
        .map(|n| {
            let d = n - center;
            if d < -reach || d >= reach {
                0.0
            } else if (d.rem_euclid(2) == 0) == (d >= 0) {
                1.0
            } else {
                -1.0
            }
        })
        .collect()
}

/// Full-scale samples with the signs of sinc(n - 0.5) over 'span' samples: the pattern with the largest possible
/// inter-sample peak for that span.
fn sign_of_sinc(span: usize, frames: usize) -> Vec<f32> {
    let center = frames / 2;
    let half = span as i64 / 2;
    (0..frames as i64)
        .map(|n| {
            let k = n - center as i64;
            if k <= -half || k > half {
                0.0
            } else if (k - 1).rem_euclid(2) == 0 {
                if k >= 1 { 1.0 } else { -1.0 }
            } else if k >= 1 {
                -1.0
            } else {
                1.0
            }
        })
        .collect()
}

fn worst_over_db(table: &[f32], sr: u32, ceiling_db: f32, class: (&str, &[f32], &[f32])) -> f64 {
    let (name, left, right) = class;
    let mut m = make(sr, 2);
    m.set_param(CEILING, ceiling_db);
    let mut state = ParamMap::new();
    state.insert("ceiling_db".to_string(), ParamValue::Number(ceiling_db as f64));
    m.load_state(&state).unwrap();
    let mut l = left.to_vec();
    let mut r = right.to_vec();
    l.resize(left.len() + TAIL_FRAMES, 0.0);
    r.resize(right.len() + TAIL_FRAMES, 0.0);
    run_stereo(&mut m, &mut l, &mut r, 64);
    assert!(l.iter().chain(&r).all(|s| s.is_finite()), "{name}: non-finite output");
    let peak = true_peak(table, &l).max(true_peak(table, &r));
    20.0 * (peak / 10f64.powf(ceiling_db as f64 / 20.0)).log10()
}

#[test]
fn every_signal_class_stays_under_the_ceiling_at_both_rates() {
    let table = meter_table();
    let mut report = String::new();
    let mut failures = Vec::new();
    for sr in RATES {
        for (name, left, right) in signal_classes(sr) {
            let over = worst_over_db(&table, sr, -1.0, (&name, &left, &right));
            writeln!(report, "{sr} Hz | {name} | {over:+.3} dB vs ceiling").unwrap();
            if over > ALLOWED_OVER_DB {
                failures.push(format!("{sr} {name}: {over:+.3} dB"));
            }
        }
    }
    for sr in RATES {
        for ceiling in [-1.0f32, 0.0, -12.0] {
            for release in [100.0f32, 10.0] {
                let (out, at) = settled_flip(sr, ceiling, release);
                let peak = true_peak_within(&table, &out, at - SETTLED_FLIP_SCAN, at + SETTLED_FLIP_SCAN);
                let over = 20.0 * peak.log10() - ceiling as f64;
                writeln!(report, "{sr} Hz | settled Nyquist phase flip, ceiling {ceiling}, release {release} ms | {over:+.3} dB vs ceiling").unwrap();
                if over > ALLOWED_OVER_DB {
                    failures.push(format!("{sr} settled flip ceiling {ceiling} release {release}: {over:+.3} dB"));
                }
            }
        }
    }
    // Reported, not asserted: a pattern longer than the detector's FIR keeps part of its peak outside that FIR.
    for sr in RATES {
        for span in [128, 256] {
            let s = sign_of_sinc(span, SIGNAL_FRAMES);
            let name = format!("not asserted: sign-of-sinc {span}");
            let over = worst_over_db(&table, sr, -1.0, (&name, &s, &s));
            writeln!(report, "{sr} Hz | {name} | {over:+.3} dB vs ceiling").unwrap();
        }
    }
    let long = meter_table_of(LONG_METER_HALF);
    for sr in RATES {
        let mut m = make(sr, 1);
        let at = SIGNAL_FRAMES / 2 + m.latency_samples() as usize;
        let mut out = nyquist_flip(NYQUIST_FLIP_REACH, SIGNAL_FRAMES);
        out.resize(SIGNAL_FRAMES + TAIL_FRAMES, 0.0);
        run_mono(&mut m, &mut out, 64);
        let peak = true_peak_within_of(&long, LONG_METER_HALF, &out, at - 40, at + 40);
        let over = 20.0 * peak.log10() + 1.0;
        writeln!(report, "{sr} Hz | not asserted: Nyquist phase flip {NYQUIST_FLIP_REACH} on a 1024-tap meter | {over:+.3} dB vs ceiling").unwrap();
        let (out, at) = settled_flip(sr, -1.0, 100.0);
        let peak = true_peak_within_of(&long, LONG_METER_HALF, &out, at - 40, at + 40);
        let over = 20.0 * peak.log10() + 1.0;
        writeln!(report, "{sr} Hz | not asserted: settled Nyquist phase flip on a 1024-tap meter | {over:+.3} dB vs ceiling").unwrap();
    }
    std::fs::write(format!("{}/limiter-overshoot.txt", env!("CARGO_TARGET_TMPDIR")), &report).unwrap();
    assert!(failures.is_empty(), "over the ceiling: {failures:?}");
}

#[test]
fn the_ceiling_holds_at_both_ends_of_its_range() {
    let table = meter_table();
    for ceiling in [0.0, -12.0] {
        for (name, left, right) in signal_classes(48_000).into_iter().filter(|c| c.0.starts_with("inter-sample") || c.0.starts_with("clipped")) {
            let over = worst_over_db(&table, 48_000, ceiling, (&name, &left, &right));
            assert!(over <= ALLOWED_OVER_DB, "{name} at ceiling {ceiling}: {over:+.3} dB");
        }
    }
}

#[test]
fn reported_latency_is_the_measured_delay_and_holds_for_any_block_size() {
    for sr in RATES {
        for block in [1, 64, 256] {
            let mut m = make(sr, 1);
            let latency = m.latency_samples() as usize;
            assert!(latency >= (sr as usize).div_ceil(1000), "latency covers the 1 ms look-ahead");
            let mut audio = vec![0.0f32; latency + 1000];
            audio[10] = 0.25;
            run_mono(&mut m, &mut audio, block);
            let at = audio.iter().position(|&s| s != 0.0).unwrap();
            assert_eq!(at, 10 + latency, "{sr} Hz block {block}");
            assert_eq!(audio[at], 0.25);
        }
    }
}

#[test]
fn below_the_ceiling_the_output_is_the_input_delayed_bit_exact() {
    for sr in RATES {
        let mut m = make(sr, 2);
        let latency = m.latency_samples() as usize;
        let input_l: Vec<f32> = noise(77, 4_000).iter().map(|s| s * 0.25).collect();
        let input_r = sine(sr, 997.0, 0.5, 0.0, 4_000);
        let (mut l, mut r) = (input_l.clone(), input_r.clone());
        run_stereo(&mut m, &mut l, &mut r, 128);
        assert_eq!(&l[latency..], &input_l[..input_l.len() - latency]);
        assert_eq!(&r[latency..], &input_r[..input_r.len() - latency]);
    }
}

#[test]
fn release_recovers_smoothly_to_exact_unity() {
    let mut m = make(48_000, 1);
    m.set_param(RELEASE, 10.0);
    let latency = m.latency_samples() as usize;
    let frames = 24_000;
    let input: Vec<f32> = (0..frames).map(|n| if n < 2_000 { 2.0 } else { 0.5 }).collect();
    let mut out = input.clone();
    run_mono(&mut m, &mut out, 64);
    let gains: Vec<f32> = (2_000..frames - latency).map(|n| out[n + latency] / input[n]).collect();
    let mut largest_rise = 0.0f32;
    for pair in gains.windows(2) {
        assert!(pair[1] >= pair[0] - 1e-6, "the gain only rises in release");
        largest_rise = largest_rise.max(pair[1] - pair[0]);
    }
    assert!(largest_rise < 0.003, "largest gain step {largest_rise}");
    assert_eq!(*gains.last().unwrap(), 1.0, "release lands on exact unity");
}

fn largest_step(audio: &[f32]) -> f32 {
    audio.windows(2).map(|p| (p[1] - p[0]).abs()).fold(0.0, f32::max)
}

#[test]
fn moving_ceiling_or_release_makes_no_click() {
    let sr = 48_000;
    let mut m = make(sr, 1);
    let frames = 24_000;
    let mut audio = sine(sr, 440.0, 2.0, 0.0, frames);
    let (first, rest) = audio.split_at_mut(8_000);
    run_mono(&mut m, first, 64);
    m.set_param(CEILING, -6.0);
    let (second, third) = rest.split_at_mut(8_000);
    run_mono(&mut m, second, 64);
    m.set_param(RELEASE, 10.0);
    m.set_param(CEILING, -1.0);
    run_mono(&mut m, third, 64);
    let settled = largest_step(&audio[4_000..8_000]);
    let after = largest_step(&audio[8_000..]);
    assert!(after <= settled * 1.25, "step {after} against settled {settled}");
    let table = meter_table();
    let low_part = true_peak_within(&table, &audio, 12_000, 15_500);
    assert!(20.0 * low_part.log10() <= -6.0 + ALLOWED_OVER_DB, "lowered ceiling reads {low_part}");
}

#[test]
fn a_lowered_ceiling_holds_at_once_and_a_raised_one_ramps() {
    const SR: u32 = 48_000;
    const MOVE_AT: usize = 256;
    const LOOK_AHEAD: usize = 48;
    const RAMP: usize = 960;
    let impulse_out = |from: f32, to: f32, offset: usize| {
        let mut m = make(SR, 1);
        m.set_param(CEILING, from);
        m.reset();
        let latency = m.latency_samples() as usize;
        let mut audio = vec![0.0f32; MOVE_AT + offset + 64];
        audio[MOVE_AT + offset - latency] = 1.0;
        let (before, after) = audio.split_at_mut(MOVE_AT);
        run_mono(&mut m, before, 64);
        m.set_param(CEILING, to);
        run_mono(&mut m, after, 64);
        20.0 * audio[MOVE_AT + offset].abs().log10()
    };
    // Every peak the detector first reads after the move, through the old ramp's whole length and past its end.
    for (from, to) in [(0.0f32, -12.0f32), (-1.0, -6.0), (-1.0, -2.0)] {
        for offset in (LOOK_AHEAD..RAMP + 64).step_by(3) {
            let over = impulse_out(from, to, offset) - to;
            assert!(over <= ALLOWED_OVER_DB as f32, "{from} to {to}, {offset} samples after the move: {over:+.3} dB");
        }
    }
    let raised = impulse_out(-12.0, 0.0, LOOK_AHEAD);
    assert!(raised <= -11.0, "a raised ceiling ramps, but the first peak after it read {raised:+.3} dB");

    // The drop is shaped by the look-ahead: on a steady level the largest step is far below the 0.56 of a hard gain jump.
    let mut m = make(SR, 1);
    m.set_param(CEILING, 0.0);
    m.reset();
    let mut level = vec![0.8f32; 4_000];
    let (before, after) = level.split_at_mut(2_000);
    run_mono(&mut m, before, 64);
    m.set_param(CEILING, -12.0);
    run_mono(&mut m, after, 64);
    let step = largest_step(&level[1_000..]);
    assert!(step < 0.04, "largest output step {step}");
}

#[test]
fn bad_input_leaves_finite_limited_output() {
    let sr = 48_000;
    let mut m = make(sr, 2);
    let mut l = sine(sr, 997.0, 2.0, 0.0, 6_000);
    let mut r = l.clone();
    l[1_000] = f32::NAN;
    r[1_001] = f32::INFINITY;
    l[1_002] = f32::NEG_INFINITY;
    r[1_003] = f32::MAX;
    run_stereo(&mut m, &mut l, &mut r, 64);
    assert!(l.iter().chain(&r).all(|s| s.is_finite()));
    let table = meter_table();
    let peak = true_peak_within(&table, &l, 2_000, 5_800).max(true_peak_within(&table, &r, 2_000, 5_800));
    assert!(20.0 * peak.log10() <= -1.0 + ALLOWED_OVER_DB, "after bad input the peak is {peak}");
    m.reset();
    let mut l2 = sine(sr, 997.0, 0.25, 0.0, 1_000);
    let mut r2 = l2.clone();
    let expected = l2.clone();
    run_stereo(&mut m, &mut l2, &mut r2, 64);
    let latency = m.latency_samples() as usize;
    assert_eq!(&l2[latency..], &expected[..expected.len() - latency], "reset clears the reduction");
}

#[test]
fn process_and_param_moves_do_not_allocate() {
    let mut m = make(48_000, 2);
    let mut l = sine(48_000, 997.0, 2.0, 0.0, 2_048);
    let mut r = l.clone();
    l[100] = f32::NAN;
    let ops = heap_ops_during(|| {
        for (i, (a, b)) in l.chunks_mut(256).zip(r.chunks_mut(256)).enumerate() {
            m.set_param(CEILING, -(i as f32));
            m.set_param(RELEASE, 10.0 + i as f32);
            m.process(&mut BlockIo { left: a, right: Some(b), key: KeyInput::Own });
        }
        m.reset();
    });
    assert_eq!(ops, 0);
}

#[test]
fn stereo_is_linked_and_the_key_is_ignored() {
    let sr = 48_000;
    let mut linked = make(sr, 2);
    let latency = linked.latency_samples() as usize;
    let mut l = sine(sr, 997.0, 4.0, 0.0, 4_000);
    let quiet = sine(sr, 997.0, 0.1, 0.0, 4_000);
    let mut r = quiet.clone();
    run_stereo(&mut linked, &mut l, &mut r, 64);
    let ratio = r[3_000 + latency] / quiet[3_000];
    assert!(ratio < 0.3, "the quiet side follows the loud side's reduction: {ratio}");

    let mut own = make(sr, 1);
    let mut lost = make(sr, 1);
    let input = sine(sr, 997.0, 2.0, 0.0, 1_024);
    let key = vec![1.0f32; 256];
    let (mut a, mut b) = (input.clone(), input);
    for (x, y) in a.chunks_mut(256).zip(b.chunks_mut(256)) {
        own.process(&mut BlockIo { left: x, right: None, key: KeyInput::Lost });
        lost.process(&mut BlockIo { left: y, right: None, key: KeyInput::External(&key) });
    }
    assert_eq!(a, b);
}

#[test]
fn params_follow_the_contract_and_state_round_trips() {
    let mut m = Limiter::default();
    let info = m.params();
    assert_eq!(info.len(), 3);
    assert_eq!((info[0].name, info[0].min, info[0].max, info[0].default), ("ceiling_db", -12.0, 0.0, -1.0));
    assert_eq!((info[1].name, info[1].min, info[1].max, info[1].default), ("release_ms", 10.0, 1000.0, 100.0));
    assert_eq!((info[2].name, info[2].min, info[2].max, info[2].default), ("release_mode", 0.0, 1.0, 0.0));
    assert_eq!(m.param_steps(RELEASE_MODE), &[0.0, 1.0]);
    assert!(m.param_steps(CEILING).is_empty() && m.param_steps(RELEASE).is_empty());
    m.prepare(&ProcessConfig { sample_rate: 48_000, max_block: 64, channels: 1, stereo: wl_dsp::model::StereoMode::Linked }).unwrap();
    m.set_param(CEILING, 5.0);
    m.set_param(RELEASE, 1.0);
    assert_eq!((m.param(CEILING), m.param(RELEASE), m.param(RELEASE_MODE)), (0.0, 10.0, 0.0));
    m.set_param(RELEASE_MODE, 0.5);
    assert_eq!(m.param(RELEASE_MODE), 1.0, "a tie rounds up");
    m.set_param(RELEASE_MODE, 0.49);
    assert_eq!(m.param(RELEASE_MODE), 0.0);
    m.set_param(RELEASE_MODE, 7.0);
    assert_eq!(m.param(RELEASE_MODE), 1.0);
    m.set_param(RELEASE_MODE, f32::NAN);
    assert_eq!(m.param(RELEASE_MODE), 1.0, "a non-finite value changes nothing");
    let saved = m.save_state();
    let mut copy = make(48_000, 1);
    copy.load_state(&saved).unwrap();
    assert_eq!((copy.param(CEILING), copy.param(RELEASE), copy.param(RELEASE_MODE)), (0.0, 10.0, 1.0));
    let mut rounded = ParamMap::new();
    rounded.insert("release_mode".to_string(), ParamValue::Number(0.2));
    copy.load_state(&rounded).unwrap();
    assert_eq!(copy.param(RELEASE_MODE), 0.0);

    let mut unknown = ParamMap::new();
    unknown.insert("nope".to_string(), ParamValue::Number(1.0));
    assert!(matches!(copy.load_state(&unknown), Err(DspError::UnknownParam { .. })));
    let mut bad = ParamMap::new();
    bad.insert("release_ms".to_string(), ParamValue::Number(50.0));
    bad.insert("ceiling_db".to_string(), ParamValue::Number(f64::NAN));
    assert!(matches!(copy.load_state(&bad), Err(DspError::BadValue { .. })));
    assert_eq!(copy.param(RELEASE), 10.0, "a refused state changes nothing");
}

#[test]
fn the_ceiling_holds_on_each_channel_for_hard_left_anti_phase_and_uncorrelated_noise() {
    // Linked stereo only (dsp/CONTRACT.md, limiter): one gain for both sides, so neither side passes the ceiling.
    let table = meter_table();
    let gain = 10f32.powf(12.0 / 20.0);
    for sr in RATES {
        let s = sine(sr, 997.0, f64::from(gain), 0.3, SIGNAL_FRAMES);
        let silent = vec![0.0f32; SIGNAL_FRAMES];
        let anti: Vec<f32> = s.iter().map(|x| -x).collect();
        let a: Vec<f32> = noise(0x1234_5678_9ABC_DEF1, SIGNAL_FRAMES).iter().map(|x| x * gain).collect();
        let b: Vec<f32> = noise(0x0FED_CBA9_8765_4321, SIGNAL_FRAMES).iter().map(|x| x * gain).collect();
        let classes = [
            ("hard-left sine +12 dB", &s[..], &silent[..]),
            ("hard-right sine +12 dB", &silent[..], &s[..]),
            ("anti-phase sine +12 dB", &s[..], &anti[..]),
            ("uncorrelated noise +12 dB", &a[..], &b[..]),
        ];
        for class in classes {
            for ceiling in [-1.0f32, -6.0] {
                let over = worst_over_db(&table, sr, ceiling, class);
                assert!(over <= ALLOWED_OVER_DB, "{} at {sr} Hz, ceiling {ceiling}: {over:+.3} dB over", class.0);
            }
        }
    }
}

#[test]
fn the_gain_stays_at_a_peaks_level_for_13_ms_after_that_peak_leaves() {
    // Hold (dsp/CONTRACT.md, limiter): at or below the peak's required gain for round(13 ms * fs) output samples.
    for sr in RATES {
        let mut m = make(sr, 1);
        m.set_param(RELEASE, 10.0);
        m.reset();
        let latency = m.latency_samples() as usize;
        let hold = (13.0 * f64::from(sr) / 1000.0).round() as usize;
        let frames = 4 * sr as usize / 10;
        let spike = sr as usize / 10;
        let mut input = vec![0.1f32; frames];
        input[spike] = 1.0;
        let mut out = input.clone();
        run_mono(&mut m, &mut out, 64);
        let gain_at = |n: usize| out[n] / input[n - latency];
        let peak_out = spike + latency;
        let held = gain_at(peak_out);
        assert!(held < 0.9, "{sr}: the spike was limited ({held})");
        for n in peak_out..=peak_out + hold {
            assert!(gain_at(n) <= held * (1.0 + 1e-6), "{sr}: gain {} at {} samples after the peak, above {held}", gain_at(n), n - peak_out);
        }
        assert_eq!(gain_at(frames - 1), 1.0, "{sr}: and releases to exact unity afterwards");
    }
}

/// Total harmonic distortion plus noise of `audio` around a sine of `hz`: the residual after the best fit of a
/// sine, a cosine and DC, over a whole number of cycles, as a share of the fitted sine.
fn thd(audio: &[f32], sr: u32, hz: f64) -> f64 {
    let w = 2.0 * PI * hz / f64::from(sr);
    let n = audio.len() as f64;
    let (mut s, mut c, mut dc) = (0.0f64, 0.0f64, 0.0f64);
    for (i, &x) in audio.iter().enumerate() {
        s += f64::from(x) * (w * i as f64).sin();
        c += f64::from(x) * (w * i as f64).cos();
        dc += f64::from(x);
    }
    let (s, c, dc) = (2.0 * s / n, 2.0 * c / n, dc / n);
    let residual: f64 = audio.iter().enumerate().map(|(i, &x)| {
        let fit = s * (w * i as f64).sin() + c * (w * i as f64).cos() + dc;
        (f64::from(x) - fit).powi(2)
    }).sum::<f64>() / n;
    (residual / ((s * s + c * c) / 2.0)).sqrt()
}

#[test]
fn a_40_hz_sine_is_limited_without_distortion_at_the_fastest_release() {
    // Hold 13 ms covers the 12.5 ms between the peaks of a 40 Hz tone, so the gain does not follow the cycle.
    for sr in RATES {
        let mut m = make(sr, 2);
        m.set_param(RELEASE, 10.0);
        m.reset();
        let frames = sr as usize;
        let mut left = sine(sr, 40.0, 2.0, 0.0, frames);
        let mut right = left.clone();
        run_stereo(&mut m, &mut left, &mut right, 64);
        // The last half second: 20 whole cycles.
        let tail = &left[frames - sr as usize / 2..];
        let distortion = thd(tail, sr, 40.0);
        let peak = tail.iter().fold(0.0f32, |a, x| a.max(x.abs()));
        assert!(peak < 0.9, "{sr}: limited (peak {peak})");
        assert!(distortion < 0.001, "{sr}: THD+N {:.4}% on 40 Hz at release 10 ms", distortion * 100.0);
    }
}
const RELEASE_MODE: usize = 2;

/// The largest |x| the f32 ceiling allows: 10^(ceiling/20) plus 1 ulp (dsp/CONTRACT.md, limiter, final sample guard).
fn ceiling_sample_bound(ceiling_db: f32) -> f32 {
    let gain = 10f64.powf(f64::from(ceiling_db) / 20.0) as f32;
    f32::from_bits(gain.to_bits() + 1)
}

#[test]
fn the_sample_guard_never_engages_on_any_contract_signal_and_peaks_stay_at_or_below_the_ceiling() {
    for sr in RATES {
        for mode in [0.0f32, 1.0] {
            for ceiling in [-1.0f32, 0.0, -12.0] {
                let bound = ceiling_sample_bound(ceiling);
                let mut classes = signal_classes(sr);
                let flip = nyquist_flip(SETTLED_FLIP_REACH, 2 * SETTLED_FLIP_REACH + 1_000);
                classes.push(("settled Nyquist phase flip".to_string(), flip.clone(), flip));
                for (name, left, right) in classes {
                    let mut m = make(sr, 2);
                    m.set_param(CEILING, ceiling);
                    m.set_param(RELEASE_MODE, mode);
                    m.reset();
                    let (mut l, mut r) = (left.clone(), right.clone());
                    l.resize(left.len() + TAIL_FRAMES, 0.0);
                    r.resize(right.len() + TAIL_FRAMES, 0.0);
                    run_stereo(&mut m, &mut l, &mut r, 64);
                    let meter = m.meter();
                    let what = format!("{sr} Hz, release_mode {mode}, ceiling {ceiling}, {name}");
                    assert_eq!(meter.components, 1, "{what}: {meter:?}");
                    assert_eq!(meter.events, 0, "{what}: the guard clamped");
                    let peak = l.iter().chain(&r).fold(0.0f32, |a, x| a.max(x.abs()));
                    assert!(peak <= bound, "{what}: sample peak {peak} over {bound}");
                }
            }
        }
    }
}

/// Raise the ceiling -12 -> 0 dB (a 20 ms ramp), then a 0 dBFS 60 Hz onset 2..18 ms into the ramp: detection uses
/// the same limit as the guard of the sample it reads (dsp/CONTRACT.md, fix wave, limiter), so the guard never clamps.
#[test]
fn a_ceiling_raise_with_an_onset_during_the_ramp_never_engages_the_guard() {
    for sr in [22_050u32, 32_000, 44_100, 48_000, 96_000] {
        for delay_ms in [2.0f64, 5.0, 8.0, 10.0, 12.0, 15.0, 18.0] {
            let mut m = make(sr, 1);
            m.set_param(CEILING, -12.0);
            m.reset();
            let change = 200 * 64;
            let start = change + (delay_ms * f64::from(sr) / 1000.0) as usize;
            let frames = change + sr as usize / 2;
            let mut audio: Vec<f32> = (0..frames)
                .map(|n| if n >= start { (0.999 * (2.0 * PI * 60.0 * (n - start) as f64 / f64::from(sr)).sin()) as f32 } else { 0.0 })
                .collect();
            let mut events = 0;
            for (b, chunk) in audio.chunks_mut(64).enumerate() {
                if b == 200 {
                    m.set_param(CEILING, 0.0);
                }
                m.process(&mut BlockIo { left: chunk, right: None, key: KeyInput::Own });
                events += m.meter().events;
            }
            assert_eq!(events, 0, "{sr} Hz, onset {delay_ms} ms into the raise: the guard clamped");
        }
    }
}

/// The gain applied to each output sample whose input is at least 'floor', as (output index, reduction in dB).
fn reductions(input: &[f32], output: &[f32], latency: usize, floor: f32) -> Vec<(usize, f64)> {
    (latency..output.len())
        .filter(|&n| input[n - latency].abs() >= floor)
        .map(|n| (n, -20.0 * f64::from(output[n] / input[n - latency]).log10()))
        .collect()
}

#[test]
fn dual_release_recovers_after_short_bursts_and_holds_after_sustained_overs() {
    let sr = 48_000u32;
    let ms = |t: f64| (t * f64::from(sr) / 1000.0).round() as usize;
    let over = 10f64.powf(5.0 / 20.0);
    let quiet = 10f64.powf(-20.0 / 20.0);
    let dual = || {
        let mut m = make(sr, 1);
        m.set_param(CEILING, -1.0);
        m.set_param(RELEASE, 50.0);
        m.set_param(RELEASE_MODE, 1.0);
        m.reset();
        m
    };
    // (a) 2 ms bursts 6 dB over the ceiling every second on a -20 dBFS tone: under 0.5 dB within 13 ms + 4 x 50 ms.
    let mut m = dual();
    assert_eq!(m.param(RELEASE_MODE), 1.0);
    let latency = m.latency_samples() as usize;
    let frames = 3 * sr as usize;
    let bursts: Vec<usize> = (0..3).map(|k| ms(500.0) + k * sr as usize).collect();
    let input: Vec<f32> = (0..frames)
        .map(|n| {
            let amp = if bursts.iter().any(|&b| (b..b + ms(2.0)).contains(&n)) { over } else { quiet };
            (amp * (2.0 * PI * 997.0 * n as f64 / f64::from(sr)).sin()) as f32
        })
        .collect();
    let mut out = input.clone();
    run_mono(&mut m, &mut out, 64);
    let gr = reductions(&input, &out, latency, 0.05);
    for &b in &bursts {
        let end = b + ms(2.0) + latency;
        let reduced = gr.iter().filter(|(n, _)| (b + latency..end).contains(n)).fold(0.0f64, |a, x| a.max(x.1));
        assert!(reduced > 5.0, "burst at {b}: limited by {reduced:.2} dB");
        let by = end + ms(13.0 + 4.0 * 50.0);
        let next = b + sr as usize;
        let late = gr.iter().filter(|(n, _)| *n >= by && *n < next.min(frames)).fold(0.0f64, |a, x| a.max(x.1));
        assert!(late < 0.5, "burst at {b}: still {late:.3} dB of reduction 213 ms after it");
    }
    // (b) After 2 s of a steady 6 dB over, 150 ms after the end the reduction is still at least half the sustained one.
    let mut m = dual();
    let frames = ms(3_000.0);
    let end = ms(2_000.0);
    let input: Vec<f32> = (0..frames)
        .map(|n| ((if n < end { over } else { quiet }) * (2.0 * PI * 997.0 * n as f64 / f64::from(sr)).sin()) as f32)
        .collect();
    let mut out = input.clone();
    run_mono(&mut m, &mut out, 64);
    let peak = |from: usize, to: usize, audio: &[f32]| audio[from..to].iter().fold(0.0f32, |a, x| a.max(x.abs()));
    let sustained = -20.0 * f64::from(peak(end - ms(20.0) + latency, end + latency, &out) / peak(end - ms(20.0), end, &input)).log10();
    let at = end + ms(150.0);
    let after = -20.0 * f64::from(peak(at + latency, at + latency + ms(5.0), &out) / peak(at, at + ms(5.0), &input)).log10();
    assert!(sustained > 5.5, "sustained reduction {sustained:.2} dB");
    assert!(after >= 0.5 * sustained, "150 ms after the end: {after:.2} dB of {sustained:.2} dB sustained");
}

#[test]
fn dual_release_passes_the_40_hz_and_exact_unity_tests() {
    for sr in RATES {
        let mut m = make(sr, 2);
        m.set_param(RELEASE, 10.0);
        m.set_param(RELEASE_MODE, 1.0);
        m.reset();
        assert_eq!(m.param(RELEASE_MODE), 1.0);
        let frames = sr as usize;
        let mut left = sine(sr, 40.0, 2.0, 0.0, frames);
        let mut right = left.clone();
        run_stereo(&mut m, &mut left, &mut right, 64);
        let tail = &left[frames - sr as usize / 2..];
        let distortion = thd(tail, sr, 40.0);
        let peak = tail.iter().fold(0.0f32, |a, x| a.max(x.abs()));
        assert!(peak < 0.9, "{sr}: limited (peak {peak})");
        assert!(distortion < 0.001, "{sr}: THD+N {:.4}% on 40 Hz at release 10 ms, dual", distortion * 100.0);
    }
    let mut m = make(48_000, 1);
    m.set_param(RELEASE, 10.0);
    m.set_param(RELEASE_MODE, 1.0);
    assert_eq!(m.param(RELEASE_MODE), 1.0);
    let latency = m.latency_samples() as usize;
    let frames = 24_000;
    let input: Vec<f32> = (0..frames).map(|n| if n < 2_000 { 2.0 } else { 0.5 }).collect();
    let mut out = input.clone();
    run_mono(&mut m, &mut out, 64);
    let gains: Vec<f32> = (2_000..frames - latency).map(|n| out[n + latency] / input[n]).collect();
    let mut largest_rise = 0.0f32;
    for pair in gains.windows(2) {
        assert!(pair[1] >= pair[0] - 1e-6, "the gain only rises in release");
        largest_rise = largest_rise.max(pair[1] - pair[0]);
    }
    assert!(largest_rise < 0.003, "largest gain step {largest_rise}");
    assert_eq!(*gains.last().unwrap(), 1.0, "release lands on exact unity");
}

#[test]
fn a_release_mode_switch_makes_no_click() {
    // Switch mid-release both ways: the new path starts from the current reduction, so the gain never jumps.
    let sr = 48_000u32;
    for (from, to) in [(0.0f32, 1.0f32), (1.0, 0.0)] {
        let mut m = make(sr, 1);
        m.set_param(RELEASE, 1_000.0);
        m.set_param(RELEASE_MODE, from);
        m.reset();
        let latency = m.latency_samples() as usize;
        let frames = 36_000;
        let input: Vec<f32> = sine(sr, 440.0, 1.0, 0.0, frames)
            .iter()
            .enumerate()
            .map(|(n, s)| if n < 12_000 { s * 4.0 } else { s * 0.25 })
            .collect();
        let mut out = input.clone();
        let (first, rest) = out.split_at_mut(18_000);
        run_mono(&mut m, first, 64);
        m.set_param(RELEASE_MODE, to);
        assert_eq!(m.param(RELEASE_MODE), to);
        run_mono(&mut m, rest, 64);
        let gr = reductions(&input, &out, latency, 0.1);
        let around: Vec<f64> = gr.iter().filter(|(n, _)| (16_000..22_000).contains(n)).map(|x| x.1).collect();
        assert!(around[0] > 3.0, "{from} to {to}: still reducing at the switch ({:.2} dB)", around[0]);
        let largest = around.windows(2).map(|p| (p[1] - p[0]).abs()).fold(0.0f64, f64::max);
        assert!(largest < 0.05, "{from} to {to}: reduction moved {largest:.3} dB between neighbours");
    }
}

#[test]
fn meter_reports_the_applied_reduction() {
    let sr = 48_000u32;
    let mut m = make(sr, 2);
    assert_eq!(m.meter().components, 0, "nothing processed yet");
    let latency = m.latency_samples() as usize;
    let frames = sr as usize / 2;
    let input = sine(sr, 1_000.0, 10f64.powf(5.0 / 20.0), 0.0, frames);
    let (mut l, mut r) = (input.clone(), input.clone());
    run_stereo(&mut m, &mut l, &mut r, 64);
    let meter = m.meter();
    let out_peak = l[frames - 4_800..].iter().fold(0.0f32, |a, x| a.max(x.abs()));
    let in_peak = input[frames - 4_800 - latency..frames - latency].iter().fold(0.0f32, |a, x| a.max(x.abs()));
    let applied = -20.0 * f64::from(out_peak / in_peak).log10();
    assert_eq!(meter.components, 1);
    assert!((f64::from(meter.gr_now_db[0]) - applied).abs() <= 0.05, "gr_now {} against {applied:.3} dB applied", meter.gr_now_db[0]);
    assert!(meter.gr_max_db[0] >= meter.gr_now_db[0]);
    assert_eq!(meter.state[0], 2, "reducing");
    assert!((20.0 * f64::from(meter.level / in_peak).log10()).abs() < 0.1, "level {} against input peak {in_peak}", meter.level);
    assert_eq!(meter.events, 0);
    assert_eq!((meter.gr_max_db[1].to_bits(), meter.gr_now_db[1].to_bits(), meter.state[1]), (0, 0, 0));
    // A new span starts at the reduction now, and silence releases to no reduction.
    let next = m.meter();
    assert_eq!((next.gr_max_db[0], next.level), (meter.gr_now_db[0], 0.0));
    let (mut l, mut r) = (vec![0.0f32; 2 * sr as usize], vec![0.0f32; 2 * sr as usize]);
    run_stereo(&mut m, &mut l, &mut r, 64);
    let quiet = m.meter();
    assert_eq!((quiet.gr_now_db[0].to_bits(), quiet.state[0]), (0, 0));
    assert!(quiet.gr_max_db[0] >= meter.gr_now_db[0] - 0.01, "the span covers the release");
}

// ---------------------------------------------------------------------------------------------------------------------
// Settle and state transfer (dsp/CONTRACT.md, Settle; Module API adopt_state; P16 S2, A1, A2, A4).

#[test]
fn limiter_settle_values() {
    // S2: single 13 ms (HOLD_MS), dual AUTO_RELEASE_MS (412.5 ms), as settle::frames; latency unchanged.
    let mut m = make(48_000, 2);
    assert_eq!(m.settle_samples(), 626, "single");
    assert_eq!(m.latency_samples(), 80, "48 kHz latency: 1 ms look-ahead plus the FIR delay");
    m.set_param(RELEASE_MODE, 1.0);
    assert_eq!(m.settle_samples(), 19_802, "dual");
    assert_eq!(m.latency_samples(), 80);
    m.set_param(RELEASE, 1_000.0);
    assert_eq!(m.settle_samples(), 19_802, "the release time does not count");
    m.set_param(RELEASE_MODE, 0.0);
    assert_eq!(m.settle_samples(), 626);
    let m = make(44_100, 1);
    assert_eq!(m.latency_samples(), 77, "44.1 kHz latency");
    assert_eq!(m.settle_samples(), 575, "round(13 x 44.1) + 2");
}

/// Seeded noise at -14 dBFS with 30 ms bursts 18 dB louder every 250 ms; with 'rest', no burst in the 1.2 s before 2 s.
fn adopt_input(sr: u32, seed: u64, frames: usize, rest: bool) -> Vec<f32> {
    let base = noise(seed, frames);
    let s = sr as usize;
    (0..frames)
        .map(|n| {
            let quiet = rest && (s * 8 / 10..2 * s).contains(&n);
            let burst = !quiet && n % (s / 4) < s * 3 / 100;
            // A burst also covers 1.98 s to 2.02 s, so the reduction runs at the adoption point unless resting.
            let edge = !rest && (2 * s - s / 50..2 * s + s / 50).contains(&n);
            base[n] * if burst || edge { 1.6 } else { 0.2 }
        })
        .collect()
}

fn adopt_pair(sr: u32, channels: usize, mode: f32) -> (Limiter, Limiter) {
    let setup = |m: &mut Limiter| {
        m.set_param(CEILING, -3.0);
        m.set_param(RELEASE, 60.0);
        m.set_param(RELEASE_MODE, mode);
        m.reset();
    };
    let (mut a, mut b) = (make(sr, channels), make(sr, channels));
    setup(&mut a);
    setup(&mut b);
    (a, b)
}

fn run_any(m: &mut Limiter, left: &mut [f32], right: Option<&mut [f32]>, block: usize) {
    match right {
        Some(right) => run_stereo(m, left, right, block),
        None => run_mono(m, left, block),
    }
}

#[test]
fn limiter_adopt_bit_exact() {
    // A1: a runs 2 s, a fresh b with the same params adopts, then both process the same 1 s: bit-identical output and
    // equal meters. Both release modes, during reduction and at rest, mono and stereo, 44.1 and 48 kHz.
    for sr in RATES {
        for mode in [0.0f32, 1.0] {
            for rest in [false, true] {
                for channels in [1usize, 2] {
                    let case = format!("{sr} Hz, mode {mode}, rest {rest}, {channels} ch");
                    let s = sr as usize;
                    let left = adopt_input(sr, 7, 3 * s, rest);
                    let right = adopt_input(sr, 11, 3 * s, rest);
                    let (mut a, mut b) = adopt_pair(sr, channels, mode);
                    let (mut l, mut r) = (left[..2 * s].to_vec(), right[..2 * s].to_vec());
                    run_any(&mut a, &mut l, (channels == 2).then_some(&mut r[..]), 177);
                    assert!(b.adopt_state(&a), "{case}: adopt");
                    let (ma, mb) = (a.meter(), b.meter());
                    // The spans differ (a's covers its 2 s); the values at the last sample are carried.
                    assert_eq!((ma.gr_now_db, ma.state), (mb.gr_now_db, mb.state), "{case}: meter right after adoption");
                    if rest {
                        assert!(ma.gr_now_db[0] < 0.5, "{case}: at rest ({} dB)", ma.gr_now_db[0]);
                    } else {
                        assert!(ma.gr_now_db[0] > 1.0, "{case}: reducing at adoption ({} dB)", ma.gr_now_db[0]);
                    }
                    let (mut la, mut ra) = (left[2 * s..].to_vec(), right[2 * s..].to_vec());
                    let (mut lb, mut rb) = (la.clone(), ra.clone());
                    run_any(&mut a, &mut la, (channels == 2).then_some(&mut ra[..]), 256);
                    run_any(&mut b, &mut lb, (channels == 2).then_some(&mut rb[..]), 256);
                    let bits = |v: &[f32]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
                    assert_eq!(bits(&la), bits(&lb), "{case}: left");
                    if channels == 2 {
                        assert_eq!(bits(&ra), bits(&rb), "{case}: right");
                    }
                    let (ma, mb) = (a.meter(), b.meter());
                    assert_eq!(ma, mb, "{case}: meter after 1 s");
                    assert_eq!(ma.events, 0, "{case}: the guard never engages");
                }
            }
        }
    }
}

#[test]
fn limiter_adopt_other_type_refused() {
    // A2: another type, another rate, another block size or an unprepared source: false, and b's next 1 s equals a fresh
    // instance's output bit for bit.
    let sr = 48_000u32;
    let s = sr as usize;
    let input = adopt_input(sr, 5, 3 * s, false);
    let mut gain = wl_dsp::modules::gain::Gain::new();
    gain.prepare(&ProcessConfig { sample_rate: sr, max_block: 256, channels: 2, stereo: wl_dsp::model::StereoMode::Linked })
        .unwrap();
    let (mut l, mut r) = (input[..s].to_vec(), input[..s].to_vec());
    gain.process(&mut BlockIo { left: &mut l, right: Some(&mut r), key: KeyInput::Own });
    let mut other_rate = make(44_100, 2);
    let mut other_block = Limiter::new();
    other_block
        .prepare(&ProcessConfig { sample_rate: sr, max_block: 64, channels: 2, stereo: wl_dsp::model::StereoMode::Linked })
        .unwrap();
    for m in [&mut other_rate, &mut other_block] {
        let (mut l, mut r) = (input[..2 * s].to_vec(), input[..2 * s].to_vec());
        run_stereo(m, &mut l, &mut r, 64);
    }
    let unprepared = Limiter::new();
    let sources: [(&str, &dyn Module); 4] =
        [("gain", &gain), ("44.1 kHz", &other_rate), ("max_block 64", &other_block), ("unprepared", &unprepared)];
    for (name, from) in sources {
        let (_, mut b) = adopt_pair(sr, 2, 1.0);
        let (_, mut fresh) = adopt_pair(sr, 2, 1.0);
        assert!(!b.adopt_state(from), "{name}: refused");
        let (mut lb, mut rb) = (input[2 * s..].to_vec(), input[2 * s..].to_vec());
        let (mut lf, mut rf) = (lb.clone(), rb.clone());
        run_stereo(&mut b, &mut lb, &mut rb, 256);
        run_stereo(&mut fresh, &mut lf, &mut rf, 256);
        let bits = |v: &[f32]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
        assert_eq!((bits(&lb), bits(&rb)), (bits(&lf), bits(&rf)), "{name}: b is unchanged");
        assert_eq!(b.meter(), fresh.meter(), "{name}: meter");
    }
}

#[test]
fn limiter_adopt_allocation_free() {
    // A4.
    let sr = 48_000u32;
    let s = sr as usize;
    let input = adopt_input(sr, 3, 2 * s, false);
    let (mut a, mut b) = adopt_pair(sr, 2, 1.0);
    let (mut l, mut r) = (input.clone(), input);
    run_stereo(&mut a, &mut l, &mut r, 256);
    let mut adopted = false;
    let ops = heap_ops_during(|| adopted = b.adopt_state(&a));
    assert!(adopted);
    assert_eq!(ops, 0);
}
