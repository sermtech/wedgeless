//! The sidechain key filter through the public API (dsp/CONTRACT.md, Shared DSP helpers, keyfilter.rs).
use wl_dsp::filters::{Alignment, State, WARM_MS, coefs, prewarp, shape, tick};
use wl_dsp::keyfilter::{KEY_FADE_MS, KEY_PARAMS, KEY_SLOPE_STEPS, KeyFilter, key_param_steps};
use wl_dsp::module::{BlockIo, KeyInput, Module};
use wl_dsp::modules::compressor::Compressor;
use std::f64::consts::PI;

mod common;
use common::{SR, heap_ops_during, max_step, prepared};

fn filter(params: &[(usize, f32)]) -> KeyFilter {
    let mut k = KeyFilter::new();
    k.prepare(SR);
    for &(index, value) in params {
        k.load_param(index, value);
    }
    k
}

fn sine(amp: f64, hz: f64, frames: usize) -> Vec<f32> {
    (0..frames).map(|n| (amp * (2.0 * PI * hz * n as f64 / f64::from(SR)).sin()) as f32).collect()
}

/// Channel 0 of the key filter over a signal, the same signal on both channels.
fn run(k: &mut KeyFilter, x: &[f32]) -> Vec<f32> {
    x.iter().map(|&s| k.next([s, s], 2)[0]).collect()
}

/// The steady gain in dB at hz: 0.3 s of a unit sine, least-squares fit of the last 0.1 s.
fn steady_db(k: &mut KeyFilter, hz: f64) -> f64 {
    let x = sine(1.0, hz, (0.3 * f64::from(SR)) as usize);
    let y = run(k, &x);
    let fit_from = x.len() - (0.1 * f64::from(SR)) as usize;
    let (mut ss, mut cc, mut sc, mut ys, mut yc) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for n in fit_from..x.len() {
        let phase = 2.0 * PI * hz * n as f64 / f64::from(SR);
        let (sn, cn, out) = (phase.sin(), phase.cos(), f64::from(y[n]));
        ss += sn * sn;
        cc += cn * cn;
        sc += sn * cn;
        ys += out * sn;
        yc += out * cn;
    }
    let det = ss * cc - sc * sc;
    let (a, b) = ((ys * cc - yc * sc) / det, (yc * ss - ys * sc) / det);
    10.0 * (a * a + b * b).log10()
}

fn noise(seed: u64, frames: usize) -> Vec<f32> {
    let mut s = seed;
    (0..frames)
        .map(|_| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s >> 40) as f32 / (1u64 << 23) as f32 - 1.0
        })
        .collect()
}

#[test]
fn an_off_key_filter_is_bit_exact_and_free() {
    let mut k = filter(&[]);
    assert!(k.is_off(), "both slopes default to 0");
    assert_eq!(KEY_PARAMS.map(|p| p.name), ["sc_hp_hz", "sc_hp_slope", "sc_lp_hz", "sc_lp_slope"]);
    let left = noise(1, 20_000);
    let right = noise(2, 20_000);
    let specials = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.0, f32::MAX, 1e-40];
    let mut outputs = Vec::with_capacity(left.len() + specials.len());
    let ops = heap_ops_during(|| {
        for (i, (&l, &r)) in left.iter().zip(&right).enumerate() {
            if i == 5_000 {
                k.set_param(0, 300.0);
                k.set_param(2, 2000.0);
            }
            outputs.push((k.next([l, r], 2), [l, r]));
        }
        for &s in &specials {
            outputs.push((k.next([s, -s], 2), [s, -s]));
        }
        k.reset();
        let _ = (k.param(0), k.param(3));
    });
    assert_eq!(ops, 0, "heap operations in the key filter");
    for (out, input) in &outputs {
        assert_eq!(out.map(f32::to_bits), input.map(f32::to_bits), "an off filter changed {input:?}");
    }
    assert!(k.is_off(), "moving a corner keeps it off");
    assert_eq!(k.next([0.25, 7.0], 1), [0.25, 7.0]);
}

#[test]
fn key_filter_corners_are_minus_3_01_db_for_every_slope() {
    for &slope in &KEY_SLOPE_STEPS[1..] {
        let mut hp = filter(&[(0, 1000.0), (1, slope)]);
        let db = steady_db(&mut hp, 1000.0);
        assert!((db + 3.0103).abs() <= 0.1, "high-pass {slope} dB/oct: {db} dB at the corner");
        let mut lp = filter(&[(2, 1000.0), (3, slope)]);
        let db = steady_db(&mut lp, 1000.0);
        assert!((db + 3.0103).abs() <= 0.1, "low-pass {slope} dB/oct: {db} dB at the corner");
    }
}

#[test]
fn a_key_slope_change_crossfades_without_a_step() {
    let warm = (WARM_MS * SR as f32 / 1000.0) as usize;
    let fade = (KEY_FADE_MS * SR as f32 / 1000.0) as usize;
    let settle = SR as usize / 5;
    let x = sine(1.0, 1000.0, settle + warm + fade + SR as usize / 5);
    for (from, to) in [(12.0, 48.0), (48.0, 0.0), (0.0, 24.0)] {
        let mut k = filter(&[(0, 1000.0), (1, from)]);
        let mut old = filter(&[(0, 1000.0), (1, from)]);
        let mut new = filter(&[(0, 1000.0), (1, to)]);
        let mut y = run(&mut k, &x[..settle]);
        k.set_param(1, to);
        y.extend(run(&mut k, &x[settle..]));
        let old_y = run(&mut old, &x);
        let new_y = run(&mut new, &x);
        assert_eq!(&y[..settle + warm], &old_y[..settle + warm], "{from} -> {to}: the old cascade plays through the warm-up");
        assert!(y[settle + warm..settle + warm + fade] != old_y[settle + warm..settle + warm + fade], "{from} -> {to}: a crossfade ran");
        // The fade crossfades the detector magnitudes |old| and |new| (dsp/CONTRACT.md, fix wave 2026-11-24): the step
        // bound holds on what the detector reads, the magnitude.
        let magnitude = |v: &[f32]| v.iter().map(|s| s.abs()).collect::<Vec<f32>>();
        let natural = max_step(&magnitude(&old_y[settle..])).max(max_step(&magnitude(&new_y[settle..])));
        let step = max_step(&magnitude(&y[settle - 1..]));
        assert!(step <= 1.05 * natural, "{from} -> {to}: step {step} against natural {natural}");
        let end = y.len() - 1000;
        let tail = y[end..].iter().zip(&new_y[end..]).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(tail <= 1e-4, "{from} -> {to}: after the fade the new cascade plays, off by {tail}");
    }
}

#[test]
fn non_finite_key_input_gives_zero_and_recovers() {
    let mut k = filter(&[(0, 200.0), (1, 24.0), (2, 8000.0), (3, 12.0)]);
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -f32::NAN] {
        assert_eq!(k.next([bad, bad], 2), [0.0, 0.0], "a fresh filter gives 0 for {bad}");
    }
    let mut x = sine(1.0, 500.0, 4800);
    x[1000] = f32::NAN;
    x[2000] = f32::INFINITY;
    x[3000] = f32::MAX;
    let y = run(&mut k, &x);
    assert!(y.iter().all(|s| s.is_finite()), "every output sample is finite");
    assert!(y[4000..].iter().any(|s| s.abs() > 0.1), "the filter keeps passing audio");
}

#[test]
fn load_param_applies_with_no_fade() {
    let x = noise(3, 9600);
    // Loaded at once: from the first sample the output is the cascade of the loaded slope at the loaded corner.
    let mut k = filter(&[(0, 1000.0), (1, 24.0)]);
    let s = shape(24.0, Alignment::Butterworth);
    let c = coefs(&s, prewarp(1000.0, SR));
    let mut state = State::default();
    for (n, &v) in x.iter().enumerate() {
        let want = tick(&s, &c, &mut state, f64::from(v), true) as f32;
        assert_eq!(k.next([v, v], 1)[0].to_bits(), want.to_bits(), "sample {n}");
    }
    // A later load swaps the cascade at once, cleared, with no warm-up: the output is a fresh cascade's.
    k.load_param(1, 48.0);
    k.load_param(0, 300.0);
    let s = shape(48.0, Alignment::Butterworth);
    let c = coefs(&s, prewarp(300.0, SR));
    let mut state = State::default();
    for (n, &v) in x.iter().enumerate() {
        let want = tick(&s, &c, &mut state, f64::from(v), true) as f32;
        assert_eq!(k.next([v, v], 1)[0].to_bits(), want.to_bits(), "after the load, sample {n}");
    }
    // Rounding, clamping and bad values, the same for set_param and load_param.
    for (value, step) in [(36.0, 48.0), (18.0, 24.0), (5.9, 0.0), (6.0, 12.0), (99.0, 48.0), (-5.0, 0.0)] {
        k.set_param(3, value);
        assert_eq!(k.param(3), step, "set {value}");
        k.load_param(1, value);
        assert_eq!(k.param(1), step, "load {value}");
    }
    k.set_param(0, 1e6);
    assert_eq!(k.param(0), 5000.0);
    k.load_param(2, 1.0);
    assert_eq!(k.param(2), 200.0);
    k.set_param(0, f32::NAN);
    k.load_param(2, f32::INFINITY);
    assert_eq!((k.param(0), k.param(2)), (5000.0, 200.0), "non-finite values are ignored");
    assert_eq!(key_param_steps(1), &KEY_SLOPE_STEPS);
    assert_eq!(key_param_steps(3), &KEY_SLOPE_STEPS);
    assert!(key_param_steps(0).is_empty() && key_param_steps(2).is_empty() && key_param_steps(9).is_empty());
}

#[test]
fn a_key_slope_change_makes_no_compressor_gain_swell() {
    // Review 2026-11-24: compressor, external 139 Hz key, threshold -30, ratio 4, sc_hp 80 Hz, slope 0 -> 48. A signed
    // crossfade of the old and new key outputs dips the detector where their phases differ, so the gain rose 0.55 dB.
    // The magnitudes are crossfaded instead: at every sample of the warm-up and fade the gain stays within 0.05 dB of
    // the higher of a compressor that kept slope 0 and one that ran slope 48 from the start (the gain ripples with the
    // key's waveform, so it is compared sample by sample).
    for detector in [0.0, 1.0] {
        for hz in [131.0, 139.0] {
            let gains = |from: f32, to: Option<f32>| {
                let mut m = prepared(
                    Compressor::new(),
                    1,
                    &[("threshold_db", -30.0), ("ratio", 4.0), ("knee_db", 0.0), ("attack_ms", 10.0), ("release_ms", 120.0), ("sc_hp_hz", 80.0), ("sc_hp_slope", f64::from(from)), ("detector", detector)],
                );
                let slope = m.params().iter().position(|p| p.name == "sc_hp_slope").unwrap();
                let key = sine(1.0, hz, SR as usize);
                let mut out = Vec::with_capacity(key.len());
                for (b, k) in key.chunks(64).enumerate() {
                    if let (375, Some(to)) = (b, to) {
                        m.set_param(slope, to);
                    }
                    let mut a = vec![0.5f32; k.len()];
                    m.process(&mut BlockIo { left: &mut a, right: None, key: KeyInput::External(k) });
                    out.extend(a.iter().map(|&s| 20.0 * (f64::from(s) / 0.5).log10()));
                }
                out
            };
            let (changed, old, new) = (gains(0.0, Some(48.0)), gains(0.0, None), gains(48.0, None));
            let rise = (375 * 64..525 * 64).map(|n| changed[n] - old[n].max(new[n])).fold(f64::NEG_INFINITY, f64::max);
            assert!(rise <= 0.05, "detector {detector}, key {hz} Hz: the gain rose {rise} dB above both the old and the new slope's");
        }
    }
}
