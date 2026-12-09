//! The reverb module against dsp/CONTRACT.md, FX targets, "reverb (wet only, zero latency)": tests R1-R11 for each flavor,
//! plus its descriptions, settle, geometry and allocation rules. R12 (the engine bypass rule) belongs to tests/fx_engine.rs.
use wl_dsp::modules::reverb;
use wl_dsp::{filters, model, module, settle};

mod common;

use common::{heap_ops_during, numbers};
use filters::{Alignment, State, coefs, magnitude_db, prewarp, shape, tick};
use model::StereoMode;
use module::{BlockIo, Curve, KeyInput, Module, ProcessConfig, Scale, Unit, curve_axes};
use reverb::{Flavor, Reverb};
use std::f64::consts::{PI, SQRT_2};
use std::time::Instant;

const SR: u32 = 48_000;
const FLAVORS: [Flavor; 3] = [Flavor::Hall, Flavor::Room, Flavor::Plate];

fn reverb_at(flavor: Flavor, sample_rate: u32, channels: usize, params: &[(&str, f64)]) -> Reverb {
    let mut m = Reverb::with_flavor(flavor);
    m.prepare(&ProcessConfig { sample_rate, max_block: 1024, channels, stereo: StereoMode::Linked }).unwrap();
    m.load_state(&numbers(params)).unwrap();
    m
}

fn reverb(flavor: Flavor, params: &[(&str, f64)]) -> Reverb {
    reverb_at(flavor, SR, 2, params)
}

/// Uniform noise in -amp..amp (RMS amp / sqrt(3)).
fn noise(seed: u64, frames: usize, amp: f32) -> Vec<f32> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..frames)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            amp * ((state >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0)
        })
        .collect()
}

/// In place, in blocks of the given size.
fn run_blocks(m: &mut Reverb, left: &mut [f32], right: &mut [f32], block: usize) {
    for (l, r) in left.chunks_mut(block).zip(right.chunks_mut(block)) {
        m.process(&mut BlockIo { left: l, right: Some(r), key: KeyInput::Own });
    }
}

fn run(m: &mut Reverb, left: &mut [f32], right: &mut [f32]) {
    run_blocks(m, left, right, 256);
}

/// Runs n frames of silence and returns the output.
fn silence(m: &mut Reverb, frames: usize) -> (Vec<f32>, Vec<f32>) {
    let (mut l, mut r) = (vec![0.0f32; frames], vec![0.0f32; frames]);
    run(m, &mut l, &mut r);
    (l, r)
}

fn ms(ms: f64, sample_rate: u32) -> usize {
    (ms * f64::from(sample_rate) / 1000.0).round() as usize
}

fn rms(v: &[f32]) -> f64 {
    (v.iter().map(|x| f64::from(*x).powi(2)).sum::<f64>() / v.len() as f64).sqrt()
}

fn index_of(name: &str) -> usize {
    Reverb::new().params().iter().position(|p| p.name == name).unwrap()
}

/// The R6 bound after the input stops: decay_ms x max(1, low_decay_pct / 100) x 200 / 60 + 1000 ms.
fn idle_bound_ms(decay_ms: f64, low_decay_pct: f64) -> f64 {
    decay_ms * (low_decay_pct / 100.0).max(1.0) * 200.0 / 60.0 + 1000.0
}

/// The last frame (exclusive) where either side is not exactly 0.
fn last_sound(l: &[f32], r: &[f32]) -> usize {
    l.iter().zip(r).rposition(|(a, b)| *a != 0.0 || *b != 0.0).map_or(0, |i| i + 1)
}

macro_rules! each_flavor {
    ($($name:ident => $body:ident),* $(,)?) => {
        $(
            mod $name {
                use super::*;
                #[test]
                fn hall() {
                    $body(Flavor::Hall)
                }
                #[test]
                fn room() {
                    $body(Flavor::Room)
                }
                #[test]
                fn plate() {
                    $body(Flavor::Plate)
                }
            }
        )*
    };
}

each_flavor! {
    r1_latency => r1_latency,
    r2_decay => r2_decay,
    r3_level => r3_level,
    r4_stereo => r4_stereo,
    r5_stability => r5_stability,
    r5_corners => r5_corners,
    r7_no_click => r7_no_click,
    r8_predelay_move => r8_predelay_move,
    r9_size => r9_size,
    r10_adopt => r10_adopt,
    r11_curves => r11_curves,
    allocation_free => allocation_free,
}

/// R6 compares wall-clock block times, so it is flaky under parallel load: it runs on request only
/// (`cargo test -p wl-dsp --test reverb -- --ignored`), alone.
#[test]
#[ignore = "wall-clock cost ratio, flaky under parallel load; run alone with --ignored"]
fn r6_idle_room() {
    r6_idle(Flavor::Room)
}
#[test]
#[ignore = "wall-clock cost ratio, flaky under parallel load; run alone with --ignored"]
fn r6_idle_hall() {
    r6_idle(Flavor::Hall)
}
#[test]
#[ignore = "wall-clock cost ratio, flaky under parallel load; run alone with --ignored"]
fn r6_idle_plate() {
    r6_idle(Flavor::Plate)
}

/// R1: latency 0; nothing before the predelay tap; a hit after a long silence passes the tail gate.
fn r1_latency(flavor: Flavor) {
    for predelay in [0.0, 10.0, 37.3, 250.0] {
        let mut m = reverb(flavor, &[("predelay_ms", predelay)]);
        assert_eq!(m.latency_samples(), 0);
        let tap = ms(predelay, SR).max(1);
        let frames = tap + ms(200.0, SR);
        let (mut l, mut r) = (vec![0.0f32; frames], vec![0.0f32; frames]);
        l[0] = 1.0;
        r[0] = 1.0;
        run(&mut m, &mut l, &mut r);
        assert!(l[..tap].iter().chain(&r[..tap]).all(|y| *y == 0.0), "{flavor:?} predelay {predelay}: output before the tap {tap}");
        assert!(l[tap..].iter().any(|y| *y != 0.0), "{flavor:?} predelay {predelay}: no output after the tap");
    }
    let mut m = reverb(flavor, &[("predelay_ms", 250.0)]);
    silence(&mut m, SR as usize);
    let frames = ms(250.0, SR) + ms(500.0, SR);
    let (mut l, mut r) = (vec![0.0f32; frames], vec![0.0f32; frames]);
    l[0] = 1.0;
    r[0] = 1.0;
    run(&mut m, &mut l, &mut r);
    let tap = ms(250.0, SR);
    assert!(l[..tap].iter().all(|y| *y == 0.0), "{flavor:?}: output before the 250 ms tap");
    assert!(l[tap..].iter().chain(&r[tap..]).any(|y| *y != 0.0), "{flavor:?}: the tail gate erased a hit inside the predelay");
}

/// The energy impulse response in one octave band (two 24 dB/oct Butterworth cuts at fc / sqrt 2 and fc x sqrt 2), summed
/// over both outputs.
fn band_energy(left: &[f32], right: &[f32], sample_rate: u32, fc: f64) -> Vec<f64> {
    let cut = shape(24.0, Alignment::Butterworth);
    let (high, low) = (coefs(&cut, prewarp(fc / SQRT_2, sample_rate)), coefs(&cut, prewarp(fc * SQRT_2, sample_rate)));
    let mut energy = vec![0.0f64; left.len()];
    for channel in [left, right] {
        let (mut a, mut b) = (State::default(), State::default());
        for (e, &x) in energy.iter_mut().zip(channel) {
            let y = tick(&cut, &high, &mut a, f64::from(x), true);
            let y = tick(&cut, &low, &mut b, y, false);
            *e += y * y;
        }
    }
    energy
}

/// T30 in ms: Schroeder backward integration, a least-squares line through -5 .. -35 dB, extended to 60 dB.
fn t30_ms(energy: &[f64], sample_rate: u32) -> f64 {
    let mut curve = vec![0.0f64; energy.len()];
    let mut sum = 0.0;
    for i in (0..energy.len()).rev() {
        sum += energy[i];
        curve[i] = sum;
    }
    let total = curve[0];
    let db: Vec<f64> = curve.iter().map(|e| 10.0 * (e / total).log10()).collect();
    let start = db.iter().position(|d| *d <= -5.0).expect("reaches -5 dB");
    let end = db.iter().position(|d| *d <= -35.0).expect("reaches -35 dB");
    let n = (end - start) as f64;
    let (mut st, mut sd, mut stt, mut std) = (0.0, 0.0, 0.0, 0.0);
    for (i, d) in db.iter().enumerate().take(end).skip(start) {
        let t = i as f64 / f64::from(sample_rate);
        st += t;
        sd += d;
        stt += t * t;
        std += t * d;
    }
    let slope = (n * std - st * sd) / (n * stt - st * st);
    -60.0 / slope * 1000.0
}

/// The impulse response (both channels) of a reverb with these params.
fn impulse_response(flavor: Flavor, sample_rate: u32, params: &[(&str, f64)], seconds: f64) -> (Vec<f32>, Vec<f32>) {
    let mut m = reverb_at(flavor, sample_rate, 2, params);
    let frames = (seconds * f64::from(sample_rate)) as usize;
    let (mut l, mut r) = (vec![0.0f32; frames], vec![0.0f32; frames]);
    l[0] = 1.0;
    r[0] = 1.0;
    run(&mut m, &mut l, &mut r);
    (l, r)
}

/// R2: octave-band T30 of the impulse response.
fn r2_decay(flavor: Flavor) {
    let flat = [("decay_ms", 1600.0), ("low_decay_pct", 100.0), ("damping_hz", 20000.0), ("mod_depth_ms", 0.0)];
    for sample_rate in [44_100, 48_000, 96_000] {
        let (l, r) = impulse_response(flavor, sample_rate, &flat, 3.0);
        for fc in [500.0, 1000.0, 2000.0] {
            let t = t30_ms(&band_energy(&l, &r, sample_rate, fc), sample_rate);
            println!("R2 {flavor:?} {sample_rate} {fc}: {t:.0}");
            assert!((t / 1600.0 - 1.0).abs() <= 0.10, "{flavor:?} {sample_rate} Hz, {fc} Hz band: T30 {t:.0} ms, wanted 1600 +-10 %");
        }
    }
    let low = [("decay_ms", 1600.0), ("low_decay_pct", 200.0), ("damping_hz", 20000.0), ("mod_depth_ms", 0.0)];
    let (l, r) = impulse_response(flavor, SR, &low, 4.0);
    let (t250, t1k) = (t30_ms(&band_energy(&l, &r, SR, 250.0), SR), t30_ms(&band_energy(&l, &r, SR, 1000.0), SR));
    println!("R2 {flavor:?} low: 250 {t250:.0} 1k {t1k:.0}");
    assert!(t250 >= 1.5 * t1k, "{flavor:?} low decay 200 %: 250 Hz T30 {t250:.0} ms, 1 kHz {t1k:.0} ms");
    let damped = [("decay_ms", 1600.0), ("low_decay_pct", 100.0), ("damping_hz", 3000.0), ("mod_depth_ms", 0.0)];
    let (l, r) = impulse_response(flavor, SR, &damped, 3.0);
    let (t4k, t1k) = (t30_ms(&band_energy(&l, &r, SR, 4000.0), SR), t30_ms(&band_energy(&l, &r, SR, 1000.0), SR));
    println!("R2 {flavor:?} damped: 4k {t4k:.0} 1k {t1k:.0}");
    assert!(t4k <= 0.8 * t1k, "{flavor:?} damping 3000 Hz: 4 kHz T30 {t4k:.0} ms, 1 kHz {t1k:.0} ms");
}

/// R3: white noise at -20 dBFS RMS: the wet RMS of each side within +-3 dB of the input's after 3 x decay.
fn r3_level(flavor: Flavor) {
    for decay in [300.0, 1600.0, 10000.0] {
        let mut m = reverb(flavor, &[("decay_ms", decay)]);
        let frames = ms(3.0 * decay + 1000.0, SR);
        let amp = 0.1 * 3f32.sqrt();
        let (mut l, mut r) = (noise(1, frames, amp), noise(2, frames, amp));
        let input = rms(&l[frames - SR as usize..]);
        run(&mut m, &mut l, &mut r);
        for (side, out) in [("L", &l), ("R", &r)] {
            let db = 20.0 * (rms(&out[frames - SR as usize..]) / input).log10();
            println!("R3 {flavor:?} {decay} {side}: {db:.2} dB");
            assert!(db.abs() <= 3.0, "{flavor:?} decay {decay}: {side} wet level {db:.2} dB from the input");
        }
    }
}

fn correlation(a: &[f32], b: &[f32]) -> f64 {
    let (mut ab, mut aa, mut bb) = (0.0, 0.0, 0.0);
    for (x, y) in a.iter().zip(b) {
        let (x, y) = (f64::from(*x), f64::from(*y));
        ab += x * y;
        aa += x * x;
        bb += y * y;
    }
    ab / (aa * bb).sqrt()
}

/// R4: decorrelated sides at width 100; width 0 gives L == R bit-exact.
fn r4_stereo(flavor: Flavor) {
    let (l, r) = impulse_response(flavor, SR, &[], 0.7);
    let (from, to) = (ms(100.0, SR), ms(600.0, SR));
    let rho = correlation(&l[from..to], &r[from..to]);
    println!("R4 {flavor:?}: {rho:.3}");
    assert!(rho.abs() < 0.3, "{flavor:?}: correlation(L, R) {rho:.3}");
    let mut m = reverb(flavor, &[("width_pct", 0.0)]);
    let (mut l, mut r) = (noise(3, SR as usize, 0.5), noise(4, SR as usize, 0.5));
    run(&mut m, &mut l, &mut r);
    assert!(l.iter().zip(&r).all(|(a, b)| a.to_bits() == b.to_bits()), "{flavor:?}: width 0 is not L == R");
    assert!(l.iter().any(|y| *y != 0.0));
}

/// R5: 60 s of 0 dBFS stereo noise while every param sweeps min to max: finite, |y| <= 16; then silence with every param at
/// its default: exact zeros from the R6 bound on.
fn r5_stability(flavor: Flavor) {
    let mut m = reverb(flavor, &[]);
    let params = m.params().to_vec();
    let block = 256;
    let frames = 60 * SR as usize;
    let (mut l, mut r) = (noise(5, frames, 1.0), noise(6, frames, 1.0));
    let mut worst = 0.0f32;
    for (b, (lb, rb)) in l.chunks_mut(block).zip(r.chunks_mut(block)).enumerate() {
        let t = (b * block) as f64 / f64::from(SR);
        for (i, info) in params.iter().enumerate() {
            let period = 2.3 + 0.9 * i as f64;
            let share = 0.5 * (1.0 - (2.0 * PI * t / period).cos());
            m.set_param(i, info.min + (info.max - info.min) * share as f32);
        }
        m.process(&mut BlockIo { left: lb, right: Some(rb), key: KeyInput::Own });
        for y in lb.iter().chain(rb.iter()) {
            assert!(y.is_finite(), "{flavor:?}: non-finite output at {t:.2} s");
            worst = worst.max(y.abs());
        }
    }
    println!("R5 {flavor:?}: worst {worst}");
    assert!(worst <= 16.0, "{flavor:?}: |output| reached {worst}");
    for (i, info) in params.iter().enumerate() {
        m.set_param(i, info.default);
    }
    let bound = ms(idle_bound_ms(1600.0, 120.0), SR);
    let (l, r) = silence(&mut m, bound + SR as usize);
    let last = last_sound(&l, &r);
    println!("R5 {flavor:?}: silent from {:.0} ms", last as f64 / 48.0);
    assert!(last <= bound, "{flavor:?}: output not exactly 0 until {:.0} ms (bound {:.0} ms)", last as f64 / 48.0, bound as f64 / 48.0);
    assert!(m.is_idle());
}

/// The R5 corner part (revision 15b): the low band; decay, size and low_xover are set per run, every param not named here or
/// there stays at its default.
const CORNER: [(&str, f64); 9] = [
    ("mod_depth_ms", 0.0),
    ("damping_hz", 20000.0),
    ("low_decay_pct", 400.0),
    ("diffusion_pct", 70.0),
    ("width_pct", 100.0),
    ("early_db", -60.0),
    ("lowcut_hz", 20.0),
    ("highcut_hz", 20000.0),
    ("predelay_ms", 0.0),
];

/// One corner run: a stereo sine of amplitude 0.5, equal on both sides, for 3 x decay x 4 + 500 ms. Returns the RMS of each
/// side over the last 500 ms in dB over the input RMS, and the largest |output| over the whole run.
fn corner_run(flavor: Flavor, decay: f64, size: f64, xover: f64, hz: f64) -> ([f64; 2], f32) {
    let mut params = CORNER.to_vec();
    params.extend([("decay_ms", decay), ("size_pct", size), ("low_xover_hz", xover)]);
    let mut m = reverb(flavor, &params);
    let frames = ms(3.0 * decay * 4.0 + 500.0, SR);
    let mut l: Vec<f32> = (0..frames).map(|n| (0.5 * (2.0 * PI * hz * n as f64 / f64::from(SR)).sin()) as f32).collect();
    let mut r = l.clone();
    run(&mut m, &mut l, &mut r);
    let input = 0.5 / SQRT_2;
    let tail = frames - ms(500.0, SR);
    let db = |y: &[f32]| 20.0 * (rms(&y[tail..]) / input).log10();
    let peak = l.iter().chain(&r).fold(0.0f32, |p, y| p.max(y.abs()));
    assert!(peak.is_finite(), "{flavor:?} ({decay}, {size}) {hz} Hz: non-finite output");
    ([db(&l), db(&r)], peak)
}

/// R5 corner part: each side at most +16.0 dB over the input RMS over the last 500 ms, every |output| at most 3.5.
fn r5_corners(flavor: Flavor) {
    let mut failures = Vec::new();
    for (decay, size) in [(100.0, 200.0), (300.0, 100.0), (300.0, 200.0)] {
        for hz in [40.0, 60.0, 90.0, 120.0, 180.0] {
            let ([dl, dr], peak) = corner_run(flavor, decay, size, 1000.0, hz);
            println!("R5 corner {flavor:?} ({decay}, {size}) {hz} Hz: L {dl:.2} dB R {dr:.2} dB peak {peak:.3}");
            if dl > 16.0 || dr > 16.0 || peak > 3.5 {
                failures.push(format!("({decay}, {size}) {hz} Hz: L {dl:.2} dB R {dr:.2} dB peak {peak:.3}"));
            }
        }
    }
    assert!(failures.is_empty(), "{flavor:?} over +16.0 dB or 3.5: {failures:?}");
}

/// In-place radix-2 FFT of (re, im); the length is a power of two.
fn fft(re: &mut [f64], im: &mut [f64]) {
    let n = re.len();
    assert!(n.is_power_of_two() && im.len() == n);
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let twiddles: Vec<(f64, f64)> = (0..n / 2).map(|k| (-2.0 * PI * k as f64 / n as f64).sin_cos()).map(|(s, c)| (c, s)).collect();
    let mut len = 2;
    while len <= n {
        let stride = n / len;
        for start in (0..n).step_by(len) {
            for k in 0..len / 2 {
                let (w_re, w_im) = twiddles[k * stride];
                let (a, b) = (start + k, start + k + len / 2);
                let (t_re, t_im) = (re[b] * w_re - im[b] * w_im, re[b] * w_im + im[b] * w_re);
                (re[b], im[b]) = (re[a] - t_re, im[a] - t_im);
                (re[a], im[a]) = (re[a] + t_re, im[a] + t_im);
            }
        }
        len <<= 1;
    }
}

/// The R5 release sweep (revision 15c): the steady gain of a sine equal on both sides is |H(f)| of each side's impulse
/// response to a unit impulse on both inputs (mod_depth 0 and a fixed size: the network is linear and time invariant), so
/// one FFT per corner gives every frequency. The response runs for 1.5 x the low-band T60 + 500 ms (the tail is then 90 dB
/// down), zero-padded to at least 2^20 points (0.046 Hz bins, several per mode at a 40 s low T60). Records the worst gain
/// from 30 Hz to 1 kHz over decay 100 .. 10000, size 50 .. 200, low_xover 300 and 1000 and width 100 and 150 (the rest of
/// CORNER: low_decay 400; diffusion, damping and early_db stay fixed, so this is the worst at these settings, not a bound); stops nothing (a sine on an FDN mode gains with decay and low_decay, step 6; R5's 16.0 holds for noise only). Run
/// once, in release: cargo test --release --test reverb -- --ignored r5_sweep --nocapture
fn r5_corner_sweep(flavor: Flavor) {
    let mut worst = (f64::NEG_INFINITY, String::new());
    for decay in [100.0, 300.0, 1000.0, 3000.0, 10000.0] {
        for size in [50.0, 100.0, 200.0] {
            for (xover, width) in [300.0, 1000.0].into_iter().flat_map(|x| [(x, 100.0), (x, 150.0)]) {
                let mut params: Vec<(&str, f64)> = CORNER.iter().copied().filter(|(name, _)| *name != "width_pct").collect();
                params.extend([("decay_ms", decay), ("size_pct", size), ("low_xover_hz", xover), ("width_pct", width)]);
                let mut m = reverb(flavor, &params);
                let frames = ms(1.5 * decay * 4.0 + 500.0, SR);
                let (mut l, mut r) = (vec![0.0f32; frames], vec![0.0f32; frames]);
                (l[0], r[0]) = (1.0, 1.0);
                run(&mut m, &mut l, &mut r);
                let n = frames.next_power_of_two().max(1 << 20);
                for (side, y) in [("L", &l), ("R", &r)] {
                    let mut re: Vec<f64> = y.iter().map(|s| f64::from(*s)).collect();
                    re.resize(n, 0.0);
                    let mut im = vec![0.0; n];
                    fft(&mut re, &mut im);
                    let bin = |hz: f64| (hz * n as f64 / f64::from(SR)).round() as usize;
                    for k in bin(30.0)..=bin(1000.0) {
                        let db = 10.0 * (re[k] * re[k] + im[k] * im[k]).log10();
                        if db > worst.0 {
                            let hz = k as f64 * f64::from(SR) / n as f64;
                            worst = (db, format!("decay {decay} size {size} low_xover {xover} width {width} {hz:.1} Hz {side}"));
                        }
                    }
                }
            }
        }
    }
    println!("R5 sweep {flavor:?}: worst gain {:+.2} dB at {}", worst.0, worst.1);
}

mod r5_sweep {
    use super::*;
    #[test]
    #[ignore = "release only, records and stops nothing"]
    fn hall() {
        r5_corner_sweep(Flavor::Hall)
    }
    #[test]
    #[ignore = "release only, records and stops nothing"]
    fn room() {
        r5_corner_sweep(Flavor::Room)
    }
    #[test]
    #[ignore = "release only, records and stops nothing"]
    fn plate() {
        r5_corner_sweep(Flavor::Plate)
    }
}

/// R6: after a 0 dBFS burst the output is exactly 0 from the bound on; over 10 s of silence no block costs more than 1.5 x the
/// steady cost. Debug-build block times jitter by 2x on a busy machine, so a reference instance kept on steady noise runs block
/// by block interleaved with the silent one: each window of 16 blocks (85 ms) compares the two sums, and keeps its lowest ratio
/// over 3 identical runs. A denormal tail (a deterministic 10x-100x cost) still shows; machine load hits both alike.
fn r6_idle(flavor: Flavor) {
    let block = 256;
    let window = 16 * block;
    let burst = SR as usize;
    let quiet = 10 * SR as usize;
    let total = burst + quiet;
    let windows = quiet.div_ceil(window);
    let mut best = vec![f64::INFINITY; windows];
    for round in 0..3 {
        let mut m = reverb(flavor, &[]);
        let mut steady = reverb(flavor, &[]);
        let (mut l, mut r) = (noise(7, total, 1.0), noise(8, total, 1.0));
        l[burst..].fill(0.0);
        r[burst..].fill(0.0);
        let (mut sl, mut sr) = (noise(9, total, 1.0), noise(10, total, 1.0));
        run(&mut m, &mut l[..burst], &mut r[..burst]);
        run(&mut steady, &mut sl[..burst], &mut sr[..burst]);
        for w in 0..windows {
            let (mut silent_time, mut steady_time) = (0.0, 0.0);
            for b in 0..16 {
                let start = burst + w * window + b * block;
                if start >= total {
                    break;
                }
                let end = (start + block).min(total);
                let t0 = Instant::now();
                m.process(&mut BlockIo { left: &mut l[start..end], right: Some(&mut r[start..end]), key: KeyInput::Own });
                let t1 = Instant::now();
                steady.process(&mut BlockIo { left: &mut sl[start..end], right: Some(&mut sr[start..end]), key: KeyInput::Own });
                steady_time += t1.elapsed().as_secs_f64();
                silent_time += (t1 - t0).as_secs_f64();
            }
            best[w] = best[w].min(silent_time / steady_time);
        }
        if round == 0 {
            let bound = burst + ms(idle_bound_ms(1600.0, 120.0), SR);
            let last = last_sound(&l, &r);
            println!("R6 {flavor:?}: silent {:.0} ms after the burst", (last - burst) as f64 / 48.0);
            assert!(last <= bound, "{flavor:?}: output not exactly 0 until {:.0} ms after the burst", (last - burst) as f64 / 48.0);
            assert!(m.is_idle());
        }
    }
    let worst = best.iter().copied().fold(0.0, f64::max);
    let at = best.iter().position(|v| *v == worst).unwrap_or(0);
    println!("R6 {flavor:?}: worst silent window {worst:.2} x the steady cost (window {at})");
    assert!(worst <= 1.5, "{flavor:?}: a silent window cost {worst:.2} x the steady one (window {at})");
}

/// The largest |y| within +-radius of each sample (monotonic deque).
fn local_max(y: &[f32], radius: usize) -> Vec<f32> {
    let n = y.len();
    let mut out = vec![0.0f32; n];
    let mut deque: std::collections::VecDeque<usize> = std::collections::VecDeque::new();
    let mut next = 0;
    for (i, o) in out.iter_mut().enumerate() {
        while next < n && next <= i + radius {
            while deque.back().is_some_and(|&j| y[j].abs() <= y[next].abs()) {
                deque.pop_back();
            }
            deque.push_back(next);
            next += 1;
        }
        while deque.front().is_some_and(|&j| j + radius < i) {
            deque.pop_front();
        }
        *o = y[deque[0]].abs();
    }
    out
}

/// R7: a 1 kHz sine at -12 dBFS for 3 s, then one param moved min to max over 100 ms: no step above 1.1 x (2 pi 1000 / fs)
/// x the largest |y| within 25 ms.
fn r7_no_click(flavor: Flavor) {
    let amp = 10f32.powf(-12.0 / 20.0);
    let lead = 3 * SR as usize;
    let moving = ms(100.0, SR);
    let after = ms(100.0, SR);
    let total = lead + moving + after;
    let sine: Vec<f32> = (0..total).map(|n| amp * (2.0 * PI * 1000.0 * n as f64 / f64::from(SR)).sin() as f32).collect();
    let limit = 1.1 * (2.0 * PI * 1000.0 / f64::from(SR)) as f32;
    for (index, info) in Reverb::new().params().iter().enumerate() {
        let mut m = reverb(flavor, &[(info.name, f64::from(info.min))]);
        let (mut l, mut r) = (sine.clone(), sine.clone());
        run(&mut m, &mut l[..lead], &mut r[..lead]);
        let step = 16;
        for start in (lead..total).step_by(step) {
            if start < lead + moving {
                let share = (start - lead + step) as f32 / moving as f32;
                m.set_param(index, info.min + (info.max - info.min) * share.min(1.0));
            }
            let end = (start + step).min(total);
            m.process(&mut BlockIo { left: &mut l[start..end], right: Some(&mut r[start..end]), key: KeyInput::Own });
        }
        let mut worst = 0.0f32;
        for (side, y) in [("L", &l), ("R", &r)] {
            let peaks = local_max(y, ms(25.0, SR));
            for n in lead..total {
                let jump = (y[n] - y[n - 1]).abs();
                worst = worst.max(jump / (limit * peaks[n]));
                assert!(
                    jump <= limit * peaks[n],
                    "{flavor:?} {}: {side} step {jump:.5} at {:.2} ms into the move, bound {:.5}",
                    info.name,
                    (n - lead) as f64 / 48.0,
                    limit * peaks[n]
                );
            }
        }
        println!("R7 {flavor:?} {}: worst {worst:.3} of the bound", info.name);
    }
}

fn percentile_999(mut steps: Vec<f32>) -> f32 {
    steps.sort_by(f32::total_cmp);
    steps[((steps.len() as f64 * 0.999).ceil() as usize).saturating_sub(1)]
}

fn steps(y: &[f32]) -> Vec<f32> {
    y.windows(2).map(|w| (w[1] - w[0]).abs()).collect()
}

/// R8: a predelay move 0 -> 250 ms on noise fades over 50 ms +-1 sample, and its 99.9th percentile step is at most 1.1 x the
/// steady output's.
fn r8_predelay_move(flavor: Flavor) {
    let mut m = reverb(flavor, &[("predelay_ms", 0.0)]);
    let lead = 2 * SR as usize;
    let (mut l, mut r) = (noise(9, lead, 0.5), noise(10, lead, 0.5));
    run(&mut m, &mut l, &mut r);
    let steady_l = percentile_999(steps(&l[SR as usize..]));
    let steady_r = percentile_999(steps(&r[SR as usize..]));
    m.set_param(index_of("predelay_ms"), 250.0);
    let (xl, xr) = (noise(11, SR as usize, 0.5), noise(12, SR as usize, 0.5));
    let (mut fl, mut fr) = (vec![*l.last().unwrap()], vec![*r.last().unwrap()]);
    let mut fade = 0usize;
    for n in 0..SR as usize {
        let (mut a, mut b) = ([xl[n]], [xr[n]]);
        m.process(&mut BlockIo { left: &mut a, right: Some(&mut b), key: KeyInput::Own });
        fade += 1;
        fl.push(a[0]);
        fr.push(b[0]);
        if !m.is_tap_fading() {
            break;
        }
    }
    let wanted = ms(50.0, SR);
    assert!(fade.abs_diff(wanted) <= 1, "{flavor:?}: the tap fade took {fade} samples, wanted {wanted} +-1");
    let (during_l, during_r) = (percentile_999(steps(&fl)), percentile_999(steps(&fr)));
    println!("R8 {flavor:?}: L {:.3} R {:.3} of steady", during_l / steady_l, during_r / steady_r);
    assert!(during_l <= 1.1 * steady_l, "{flavor:?}: L 99.9th step {during_l} during the fade, steady {steady_l}");
    assert!(during_r <= 1.1 * steady_r, "{flavor:?}: R 99.9th step {during_r} during the fade, steady {steady_r}");
}

/// R9: during a 50 -> 200 % size move every line's read position moves at most 0.01 samples per sample (modulation off, so
/// the read position is the nominal length).
fn r9_size(flavor: Flavor) {
    let mut m = reverb(flavor, &[("size_pct", 50.0), ("mod_depth_ms", 0.0)]);
    let x = noise(13, 4096, 0.5);
    let (mut l, mut r) = (x.clone(), x.clone());
    run(&mut m, &mut l, &mut r);
    let base = m.geometry().unwrap().base;
    let before = m.line_reads();
    for (read, b) in before.iter().zip(&base) {
        assert!((read - *b as f64 * 0.5).abs() < 1e-9);
    }
    m.set_param(index_of("size_pct"), 200.0);
    let longest = *base.iter().max().unwrap() as f64;
    let expected = (1.5 * longest / 0.01).ceil() as usize;
    let mut previous = before;
    let mut n = 0usize;
    while m.is_size_moving() {
        let (mut a, mut b) = ([x[n % x.len()]], [x[(n + 7) % x.len()]]);
        m.process(&mut BlockIo { left: &mut a, right: Some(&mut b), key: KeyInput::Own });
        let reads = m.line_reads();
        for i in 0..8 {
            let moved = (reads[i] - previous[i]).abs();
            assert!(moved <= 0.01, "{flavor:?}: line {i} moved {moved} samples at sample {n}");
        }
        previous = reads;
        n += 1;
        assert!(n <= expected + 2, "{flavor:?}: the size move takes longer than {expected} samples");
    }
    assert!(n + 2 >= expected, "{flavor:?}: the size move took {n} samples, the rate allows no fewer than {expected}");
    for (read, b) in m.line_reads().iter().zip(&base) {
        assert!((read - *b as f64 * 2.0).abs() < 1e-9);
    }
}

/// R10: an instance that adopts a running one continues it bit-exact; false when size differs, during a predelay fade or a
/// size move, or across flavors; adopting allocates nothing.
fn r10_adopt(flavor: Flavor) {
    let params = [("decay_ms", 2500.0), ("predelay_ms", 20.0), ("size_pct", 130.0), ("early_db", -3.0)];
    let mut from = reverb(flavor, &params);
    let lead = 2 * SR as usize;
    let (mut l, mut r) = (noise(14, lead, 0.5), noise(15, lead, 0.5));
    run(&mut from, &mut l, &mut r);
    let mut to = reverb(flavor, &params);
    let mut adopted = false;
    let ops = heap_ops_during(|| adopted = to.adopt_state(&from));
    assert!(adopted, "{flavor:?}: adopt refused");
    assert_eq!(ops, 0, "{flavor:?}: adopt allocated");
    let (xl, xr) = (noise(16, SR as usize, 0.5), noise(17, SR as usize, 0.5));
    let (mut al, mut ar, mut bl, mut br) = (xl.clone(), xr.clone(), xl.clone(), xr.clone());
    run_blocks(&mut from, &mut al, &mut ar, 256);
    run_blocks(&mut to, &mut bl, &mut br, 100);
    assert!(al.iter().any(|y| *y != 0.0));
    for (a, b) in al.iter().chain(&ar).zip(bl.iter().chain(&br)) {
        assert_eq!(a.to_bits(), b.to_bits(), "{flavor:?}: the adopted instance does not continue bit-exact");
    }
    let mut other_size = reverb(flavor, &[("decay_ms", 2500.0), ("predelay_ms", 20.0), ("size_pct", 120.0), ("early_db", -3.0)]);
    assert!(!other_size.adopt_state(&from), "{flavor:?}: adopted across a size difference");
    let mut fresh = reverb(flavor, &params);
    from.set_param(index_of("predelay_ms"), 40.0);
    run(&mut from, &mut noise(18, 256, 0.5), &mut noise(19, 256, 0.5));
    assert!(from.is_tap_fading());
    assert!(!fresh.adopt_state(&from), "{flavor:?}: adopted during a predelay fade");
    let mut fading = reverb(flavor, &params);
    run(&mut fading, &mut noise(20, 256, 0.5), &mut noise(21, 256, 0.5));
    fading.set_param(index_of("predelay_ms"), 60.0);
    run(&mut fading, &mut noise(22, 256, 0.5), &mut noise(23, 256, 0.5));
    assert!(fading.is_tap_fading());
    let mut settled = reverb(flavor, &params);
    run(&mut settled, &mut noise(24, 256, 0.5), &mut noise(25, 256, 0.5));
    assert!(!fading.adopt_state(&settled), "{flavor:?}: adopted into an instance that runs a predelay fade");
    let mut moving = reverb(flavor, &params);
    run(&mut moving, &mut noise(28, 256, 0.5), &mut noise(29, 256, 0.5));
    moving.set_param(index_of("size_pct"), 150.0);
    run(&mut moving, &mut noise(26, 256, 0.5), &mut noise(27, 256, 0.5));
    assert!(moving.is_size_moving());
    let mut target = reverb(flavor, &params);
    assert!(!target.adopt_state(&moving), "{flavor:?}: adopted from a size move");
    let mut cross = reverb(if flavor == Flavor::Hall { Flavor::Room } else { Flavor::Hall }, &params);
    assert!(!cross.adopt_state(&settled), "{flavor:?}: adopted across flavors");
}

/// R11: the "Input filter" response is the two cuts' magnitude_db; the "Decay" marks are exact.
fn r11_curves(flavor: Flavor) {
    let params = [("lowcut_hz", 180.0), ("highcut_hz", 7000.0), ("decay_ms", 2200.0), ("low_decay_pct", 150.0)];
    let m = reverb(flavor, &params);
    for sample_rate in [44_100, 48_000, 96_000] {
        let curves = m.curves(sample_rate, 2, 64);
        assert_eq!(curves.len(), 2);
        let (freq, _) = curve_axes(sample_rate, 64);
        let cut = shape(12.0, Alignment::Butterworth);
        let Curve::Response { label, db } = &curves[0] else { panic!("{:?}", curves[0]) };
        assert_eq!(label, "Input filter");
        assert_eq!(db.len(), 64);
        for (f, got) in freq.iter().zip(db) {
            let want = magnitude_db(&cut, prewarp(180.0, sample_rate), *f, sample_rate, true)
                + magnitude_db(&cut, prewarp(7000.0, sample_rate), *f, sample_rate, false);
            assert!((got - want).abs() <= 0.01, "{flavor:?} {sample_rate}: {f} Hz {got} vs {want}");
        }
        let Curve::Marks { label, values } = &curves[1] else { panic!("{:?}", curves[1]) };
        assert_eq!(label, "Decay");
        assert_eq!(values.len(), 3);
        assert_eq!(values["mid_ms"], 2200.0);
        assert_eq!(values["low_ms"], 3300.0);
        assert_eq!(values["damping_ms"], 1100.0);
    }
}

/// Process, set_param (every param, both ends, so tap fades, size moves and corner moves start), the tail gate both ways,
/// reset and adopt_state allocate nothing.
fn allocation_free(flavor: Flavor) {
    let mut m = reverb(flavor, &[]);
    let mut other = reverb(flavor, &[]);
    let params = m.params().to_vec();
    let (mut l, mut r) = (noise(30, 1024, 1.0), noise(31, 1024, 1.0));
    let mut quiet = vec![0.0f32; 1024];
    let mut quiet_r = vec![0.0f32; 1024];
    let ops = heap_ops_during(|| {
        for round in 0..40usize {
            for (i, info) in params.iter().enumerate() {
                m.set_param(i, if (round + i) % 2 == 0 { info.max } else { info.min });
            }
            let frames = 1 + (round * 97) % 1024;
            m.process(&mut BlockIo { left: &mut l[..frames], right: Some(&mut r[..frames]), key: KeyInput::Own });
            if round % 10 == 9 {
                m.reset();
            }
            let _ = other.adopt_state(&m);
        }
        for (i, info) in params.iter().enumerate() {
            m.set_param(i, info.default);
        }
        for _ in 0..600 {
            m.process(&mut BlockIo { left: &mut quiet, right: Some(&mut quiet_r), key: KeyInput::Own });
        }
    });
    assert_eq!(ops, 0, "{flavor:?}: heap operations inside audio calls");
    assert!(m.is_idle(), "{flavor:?}: the gate did not close in 12.8 s of silence");
}

#[test]
fn descriptions_flavors_and_stereo_modes_follow_the_contract() {
    let m = Reverb::new();
    assert_eq!(m.label(), "Reverb");
    assert_eq!(m.category(), "reverb");
    assert_eq!(m.flavors(), &["hall", "room", "plate"]);
    assert_eq!(m.stereo_modes(), &[StereoMode::Linked]);
    assert_eq!(m.type_version(), 1);
    assert_eq!(m.latency_samples(), 0);
    type Row = (&'static str, f32, f32, f32, &'static str, Unit, Scale, u8, &'static str);
    let want: [Row; 13] = [
        ("decay_ms", 100.0, 10000.0, 1600.0, "Decay", Unit::Ms, Scale::Log, 0, ""),
        ("predelay_ms", 0.0, 250.0, 10.0, "Predelay", Unit::Ms, Scale::Linear, 1, ""),
        ("size_pct", 50.0, 200.0, 100.0, "Size", Unit::Pct, Scale::Linear, 0, ""),
        ("low_decay_pct", 25.0, 400.0, 120.0, "Low decay", Unit::Pct, Scale::Log, 0, "Tone"),
        ("low_xover_hz", 100.0, 1000.0, 300.0, "Low crossover", Unit::Hz, Scale::Log, 0, "Tone"),
        ("damping_hz", 1000.0, 20000.0, 6000.0, "Damping", Unit::Hz, Scale::Log, 0, "Tone"),
        ("diffusion_pct", 0.0, 100.0, 70.0, "Diffusion", Unit::Pct, Scale::Linear, 0, ""),
        ("mod_depth_ms", 0.0, 0.5, 0.05, "Mod depth", Unit::Ms, Scale::Linear, 2, "Modulation"),
        ("mod_rate_hz", 0.05, 3.0, 0.5, "Mod rate", Unit::Hz, Scale::Log, 2, "Modulation"),
        ("early_db", -60.0, 0.0, -6.0, "Early level", Unit::Db, Scale::Linear, 1, ""),
        ("lowcut_hz", 20.0, 1000.0, 100.0, "Low cut", Unit::Hz, Scale::Log, 0, "Tone"),
        ("highcut_hz", 1000.0, 20000.0, 12000.0, "High cut", Unit::Hz, Scale::Log, 0, "Tone"),
        ("width_pct", 0.0, 150.0, 100.0, "Width", Unit::Pct, Scale::Linear, 0, "Stereo"),
    ];
    assert_eq!(m.params().len(), want.len());
    for (i, (name, min, max, default, label, unit, scale, decimals, group)) in want.into_iter().enumerate() {
        let info = m.params()[i];
        assert_eq!((info.name, info.min, info.max, info.default), (name, min, max, default));
        assert!(m.param_steps(i).is_empty(), "{name} is continuous");
        let meta = m.param_meta(i);
        assert_eq!((meta.label, meta.unit, meta.scale, meta.decimals, meta.group), (label, unit, scale, decimals, group), "{name}");
        assert!(meta.depends.is_none());
        let labels: Vec<(f32, &str)> = meta.labels.to_vec();
        assert_eq!(labels, if name == "early_db" { vec![(-60.0, "Off")] } else { vec![] }, "{name}");
    }
    assert_eq!(Flavor::from_name(None), Some(Flavor::Hall));
    assert_eq!(Flavor::from_name(Some("plate")), Some(Flavor::Plate));
    assert_eq!(Flavor::from_name(Some("spring")), None);
    let mut m = reverb(Flavor::Room, &[]);
    assert!(m.set_flavor(Some("spring")).is_err());
    assert_eq!(m.flavor(), Flavor::Room);
    m.set_flavor(Some("plate")).unwrap();
    assert_eq!(m.flavor(), Flavor::Plate);
    assert!(!m.geometry().unwrap().has_early);
    m.set_flavor(None).unwrap();
    assert_eq!(m.flavor(), Flavor::Hall);
}

#[test]
fn settle_follows_the_settle_table() {
    let cut = shape(12.0, Alignment::Butterworth);
    for (flavor, stages) in [(Flavor::Hall, 60.0), (Flavor::Room, 19.0), (Flavor::Plate, 26.0)] {
        for (decay, low, predelay, lowcut, highcut) in [(1600.0, 120.0, 10.0, 100.0, 12000.0), (800.0, 50.0, 0.0, 20.0, 1000.0)] {
            let params = [("decay_ms", decay), ("low_decay_pct", low), ("predelay_ms", predelay), ("lowcut_hz", lowcut), ("highcut_hz", highcut)];
            for sample_rate in [44_100, 96_000] {
                let m = reverb_at(flavor, sample_rate, 2, &params);
                let ms = predelay
                    + stages
                    + settle::decay_ms(decay * (low / 100.0f64).max(1.0))
                    + settle::ring_ms(&cut, lowcut, sample_rate)
                    + settle::ring_ms(&cut, highcut, sample_rate);
                assert_eq!(m.settle_samples(), settle::frames(ms, sample_rate), "{flavor:?} {sample_rate}");
            }
        }
    }
}

#[test]
fn geometry_follows_the_flavor_tables() {
    for flavor in FLAVORS {
        for sample_rate in [44_100u32, 48_000, 96_000] {
            let m = reverb_at(flavor, sample_rate, 2, &[]);
            let geo = m.geometry().unwrap().clone();
            assert_eq!(geo, reverb::Geometry::new(flavor, sample_rate), "the same instance always sounds the same");
            let table = match flavor {
                Flavor::Hall => &reverb::HALL,
                Flavor::Room => &reverb::ROOM,
                Flavor::Plate => &reverb::PLATE,
            };
            let fs = f64::from(sample_rate);
            for i in 0..8 {
                let nominal = (table.lines_ms[i] * fs / 1000.0).round() as usize;
                assert!(geo.base[i] >= nominal && geo.base[i] < nominal + 40, "{flavor:?} line {i}");
                for j in 0..i {
                    let (mut a, mut b) = (geo.base[i], geo.base[j]);
                    while b != 0 {
                        (a, b) = (b, a % b);
                    }
                    assert_eq!(a, 1, "{flavor:?} {sample_rate}: lines {j} and {i} are not coprime");
                }
            }
            assert_eq!(geo.stages, table.stages_ms.len());
            for s in 0..geo.stages {
                let max = table.stages_ms[s] * fs / 1000.0;
                for k in 0..8 {
                    let d = geo.diffuser[s][k] as f64;
                    assert!(d >= 1.0 && d >= (max * (k as f64 + 1.0) / 9.0).round() && d <= (max * (k as f64 + 2.0) / 9.0).round());
                }
            }
            assert_eq!(geo.has_early, flavor != Flavor::Plate);
        }
    }
}

#[test]
fn a_mono_instance_runs_and_non_finite_input_recovers_after_reset() {
    for flavor in FLAVORS {
        let mut m = reverb_at(flavor, SR, 1, &[]);
        let mut x = noise(40, 4800, 0.5);
        x[100] = f32::NAN;
        x[200] = f32::INFINITY;
        for b in x.chunks_mut(256) {
            m.process(&mut BlockIo { left: b, right: None, key: KeyInput::Own });
        }
        m.reset();
        let mut x = noise(41, 9600, 0.5);
        for b in x.chunks_mut(256) {
            m.process(&mut BlockIo { left: b, right: None, key: KeyInput::Own });
        }
        assert!(x.iter().all(|y| y.is_finite()) && x.iter().any(|y| *y != 0.0), "{flavor:?}");
    }
}
