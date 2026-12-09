//! The clean precision EQ (dsp/CONTRACT.md, Built-in modules, eq).
use wl_dsp::model::{ParamMap, ParamValue};
use wl_dsp::module::{BlockIo, KeyInput, Module, ProcessConfig};
use wl_dsp::filters::{Alignment, shape};
use wl_dsp::modules::eq::{Eq, svf_coefficients};
use wl_dsp::modules::trim::Trim;
use wl_dsp::settle::{SETTLE_EPS, frames, pole_ms, ring_ms};
use std::f64::consts::PI;

mod common;
use common::{heap_ops_during, max_step};

const BLOCK: usize = 64;

fn eq_at(sample_rate: u32, channels: usize) -> Eq {
    let mut eq = Eq::new();
    eq.prepare(&ProcessConfig { sample_rate, max_block: 1024, channels, stereo: wl_dsp::model::StereoMode::Linked }).unwrap();
    eq
}

fn index(eq: &Eq, name: &str) -> usize {
    eq.params().iter().position(|p| p.name == name).unwrap()
}

fn load(eq: &mut Eq, values: &[(&str, f64)]) {
    let mut state = ParamMap::new();
    for (name, value) in values {
        state.insert((*name).to_string(), ParamValue::Number(*value));
    }
    eq.load_state(&state).unwrap();
}

fn run(eq: &mut Eq, audio: &mut [f32]) {
    for block in audio.chunks_mut(BLOCK) {
        eq.process(&mut BlockIo { left: block, right: None, key: KeyInput::Own });
    }
}

fn sine(freq: f64, sample_rate: u32, frames: usize) -> Vec<f32> {
    (0..frames).map(|n| (2.0 * PI * freq * n as f64 / sample_rate as f64).sin() as f32).collect()
}

fn impulse_response(eq: &mut Eq, frames: usize) -> Vec<f32> {
    let mut audio = vec![0.0f32; frames];
    audio[0] = 1.0;
    run(eq, &mut audio);
    audio
}

fn ir_db(ir: &[f32], freq: f64, sample_rate: u32) -> f64 {
    let w = 2.0 * PI * freq / sample_rate as f64;
    let (mut re, mut im) = (0.0f64, 0.0f64);
    for (n, &s) in ir.iter().enumerate() {
        re += s as f64 * (w * n as f64).cos();
        im -= s as f64 * (w * n as f64).sin();
    }
    10.0 * (re * re + im * im).log10()
}

/// The design of a biquad band type (every type but the cuts has one).
fn design_band(band_type: u32, sample_rate: f64, freq_hz: f64, gain_db: f64, q: f64) -> [f64; 5] {
    wl_dsp::modules::eq::design_band(band_type, sample_rate, freq_hz, gain_db, q).unwrap()
}

fn coef_db(c: [f64; 5], freq: f64, sample_rate: u32) -> f64 {
    let w = 2.0 * PI * freq / sample_rate as f64;
    let part = |x0: f64, x1: f64, x2: f64| {
        let re = x0 + x1 * w.cos() + x2 * (2.0 * w).cos();
        let im = x1 * w.sin() + x2 * (2.0 * w).sin();
        re * re + im * im
    };
    10.0 * (part(c[0], c[1], c[2]) / part(1.0, c[3], c[4])).log10()
}

fn rbj_bell(sample_rate: f64, freq: f64, gain_db: f64, q: f64) -> [f64; 5] {
    let a = 10f64.powf(gain_db / 40.0);
    let w = 2.0 * PI * freq / sample_rate;
    let alpha = w.sin() / (2.0 * q);
    let a0 = 1.0 + alpha / a;
    [(1.0 + alpha * a) / a0, -2.0 * w.cos() / a0, (1.0 - alpha * a) / a0, -2.0 * w.cos() / a0, (1.0 - alpha / a) / a0]
}

/// The bilinear Butterworth of an order at a corner, in dB: high-pass or low-pass.
fn butterworth_db(order: i32, high: bool, freq: f64, corner: f64, sample_rate: u32) -> f64 {
    let ratio = (PI * freq / sample_rate as f64).tan() / (PI * corner / sample_rate as f64).tan();
    let x = if high { 1.0 / ratio } else { ratio };
    -10.0 * (1.0 + x.powi(2 * order)).log10()
}

#[test]
fn each_band_type_measures_as_its_chosen_design() {
    for sample_rate in [44_100u32, 48_000] {
        for (band_type, gain) in [(0u32, 9.0), (1, 6.0), (2, -6.0), (3, 0.0), (4, 0.0), (5, 0.0), (6, -3.0), (7, 6.0), (8, 0.0)] {
            let mut eq = eq_at(sample_rate, 1);
            load(&mut eq, &[("b2_on", 1.0), ("b2_type", band_type as f64), ("b2_freq_hz", 1000.0), ("b2_gain_db", gain), ("b2_q", 1.5)]);
            let ir = impulse_response(&mut eq, 16_384);
            for freq in [60.0, 300.0, 700.0, 1400.0, 4000.0, 12_000.0] {
                let want = match band_type {
                    4 | 5 => butterworth_db(2, band_type == 4, freq, 1000.0, sample_rate),
                    _ => coef_db(design_band(band_type, sample_rate as f64, 1000.0, gain, 1.5), freq, sample_rate),
                };
                let got = ir_db(&ir, freq, sample_rate);
                assert!((got - want).abs() < 0.01, "type {band_type} at {freq} Hz, {sample_rate}: {got} vs {want}");
            }
            assert_eq!(eq.design_failures(), 0);
        }
    }
}

#[test]
fn bell_agrees_with_the_rbj_reference_where_rbj_is_valid() {
    let mut eq = eq_at(48_000, 1);
    load(&mut eq, &[("b1_on", 1.0), ("b1_freq_hz", 200.0), ("b1_gain_db", 12.0), ("b1_q", 2.0)]);
    let ir = impulse_response(&mut eq, 32_768);
    let rbj = rbj_bell(48_000.0, 200.0, 12.0, 2.0);
    for freq in [40.0, 100.0, 160.0, 200.0, 250.0, 400.0, 1000.0] {
        let (got, want) = (ir_db(&ir, freq, 48_000), coef_db(rbj, freq, 48_000));
        assert!((got - want).abs() < 0.05, "at {freq} Hz: {got} vs RBJ {want}");
    }
}

#[test]
fn all_params_swept_hard_every_block_stay_stable_and_recover() {
    let mut eq = eq_at(48_000, 2);
    let names: Vec<&str> = eq.params().iter().map(|p| p.name).collect();
    let ranges: Vec<(f32, f32)> = eq.params().iter().map(|p| (p.min, p.max)).collect();
    let mut seed = 0x1234_5678_9abc_def0u64;
    let mut random = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    let source = sine(1000.0, 48_000, 48_000 * 4);
    let mut peak = 0.0f32;
    let mut output = Vec::with_capacity(source.len());
    for block in source.chunks(BLOCK) {
        for (i, name) in names.iter().enumerate() {
            // Placement stays stereo so the linked channels stay identical.
            if name.ends_with("_on") || name.ends_with("_place") {
                continue;
            }
            let (lo, hi) = ranges[i];
            let r = random();
            let value = if name.ends_with("_hz") || name.ends_with("_q") {
                (lo as f64 * (hi as f64 / lo as f64).powf(r)) as f32
            } else {
                lo + (hi - lo) * r as f32
            };
            eq.set_param(i, value);
        }
        for band in 1..=6 {
            let on = index(&eq, &format!("b{band}_on"));
            eq.set_param(on, if random() < 0.8 { 1.0 } else { 0.0 });
        }
        let (mut left, mut right) = (block.to_vec(), block.to_vec());
        eq.process(&mut BlockIo { left: &mut left, right: Some(&mut right), key: KeyInput::Own });
        assert_eq!(left, right, "linked channels stay identical");
        for s in &left {
            assert!(s.is_finite(), "sweep went non-finite");
            peak = peak.max(s.abs());
        }
        output.extend_from_slice(&left);
    }
    // Four bands of +24 dB and +24 dB of output is 120 dB at most.
    assert!(peak < 1.0e6, "output ran away: {peak}");
    // A click is a jump that is large against the level around it. A steady 1 kHz sine at 48 kHz measures 0.131.
    let mut worst = 0.0f32;
    for n in 1..output.len() {
        let (from, to) = (n.saturating_sub(64), (n + 64).min(output.len()));
        let local = output[from..to].iter().fold(0.0f32, |m, s| m.max(s.abs()));
        if local > 1e-3 {
            worst = worst.max((output[n] - output[n - 1]).abs() / local);
        }
    }
    std::fs::write(concat!(env!("CARGO_TARGET_TMPDIR"), "/eq-sweep-results.txt"), format!("peak {peak}\nworst_jump_over_local_peak {worst}\n")).unwrap();
    assert!(worst < 0.4, "click in the sweep: jump is {worst} of the local peak");
    assert_eq!(eq.design_failures(), 0, "every design of the sweep succeeded");
    let mut flat = ParamMap::new();
    for name in &names {
        let value = if name.ends_with("_on") { 0.0 } else if name.ends_with("_gain_db") || *name == "output_db" { 0.0 } else { continue };
        flat.insert((*name).to_string(), ParamValue::Number(value));
    }
    eq.load_state(&flat).unwrap();
    let mut after = sine(1000.0, 48_000, 4096);
    let want = after.clone();
    let mut r = after.clone();
    for (l, r) in after.chunks_mut(BLOCK).zip(r.chunks_mut(BLOCK)) {
        eq.process(&mut BlockIo { left: l, right: Some(r), key: KeyInput::Own });
    }
    assert_eq!(after, want, "after the sweep, all bands off is bit-exact again");
}

#[test]
fn moving_gain_freq_or_q_on_a_full_scale_sine_has_no_click() {
    for (name, from, to) in [("b1_gain_db", 0.0f64, 18.0f64), ("b1_freq_hz", 300.0, 3000.0), ("b1_q", 0.5, 8.0), ("output_db", 0.0, -24.0)] {
        let mut eq = eq_at(48_000, 1);
        load(&mut eq, &[("b1_on", 1.0), ("b1_freq_hz", 1000.0), ("b1_gain_db", 6.0), ("b1_q", 1.0), (name, from)]);
        let mut audio = sine(1000.0, 48_000, 48_000);
        let (head, tail) = audio.split_at_mut(24_000);
        run(&mut eq, head);
        let before = max_step(&head[12_000..]);
        let i = index(&eq, name);
        eq.set_param(i, to as f32);
        run(&mut eq, tail);
        let during = max_step(&tail[..4800]);
        let after = max_step(&tail[12_000..]);
        // A frequency sweep carries the +6 dB peak across the 1 kHz tone, so the path's own steady level counts.
        let on_peak = (2.0 * PI * 1000.0 / 48_000.0) as f32 * 10f32.powf(6.0 / 20.0);
        let bound = before.max(after).max(on_peak) * 1.25;
        assert!(during <= bound, "{name}: step {during} above {bound}");
    }
}

#[test]
fn shelves_never_overshoot_their_gain_at_any_q_rate_or_corner() {
    for sample_rate in [44_100.0f64, 48_000.0, 96_000.0] {
        let top = 0.45 * sample_rate;
        let corners: Vec<f64> = (0..=40).map(|i| 20.0 * (top / 20.0).powf(i as f64 / 40.0)).collect();
        let probes: Vec<f64> = (0..=200).map(|i| 5.0 * (sample_rate / 2.0 / 5.0).powf(i as f64 / 200.0)).collect();
        for band_type in [1u32, 2] {
            for gain in [-24.0f64, -12.0, 12.0, 24.0] {
                for q in [0.1f64, 0.3, 0.6, 1.0, 2.0, 5.0, 20.0] {
                    for &corner in &corners {
                        let c = design_band(band_type, sample_rate, corner, gain, q);
                        for &f in &probes {
                            let db = coef_db(c, f, sample_rate as u32);
                            let (lo, hi) = (gain.min(0.0) - 1.0, gain.max(0.0) + 1.0);
                            assert!(
                                db >= lo && db <= hi,
                                "shelf type {band_type} gain {gain} q {q} corner {corner} at {f} Hz, {sample_rate}: {db} dB outside {lo}..{hi}"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn shelf_q_is_stored_unchanged_and_a_q_move_across_the_clamp_has_no_click() {
    for band_type in [1.0f64, 2.0] {
        let mut eq = eq_at(48_000, 1);
        load(&mut eq, &[("b1_on", 1.0), ("b1_type", band_type), ("b1_freq_hz", 1000.0), ("b1_gain_db", 12.0), ("b1_q", 0.2)]);
        let mut audio = sine(1000.0, 48_000, 48_000);
        let (head, tail) = audio.split_at_mut(24_000);
        run(&mut eq, head);
        let before = max_step(&head[12_000..]);
        let i = index(&eq, "b1_q");
        eq.set_param(i, 20.0);
        run(&mut eq, tail);
        assert_eq!(eq.param(i), 20.0, "the stored Q is not the clamped Q");
        let during = max_step(&tail[..4800]);
        let after = max_step(&tail[12_000..]);
        let bound = before.max(after) * 1.25;
        assert!(during <= bound, "shelf type {band_type}: step {during} above {bound}");
    }
}

#[test]
fn band_on_and_type_changes_crossfade_without_a_click() {
    for (name, from, to) in [("b1_on", 0.0f64, 1.0f64), ("b1_on", 1.0, 0.0), ("b1_type", 0.0, 1.0), ("b1_type", 1.0, 2.0), ("b1_type", 2.0, 3.0)] {
        let mut eq = eq_at(48_000, 1);
        let on = if name == "b1_on" { from } else { 1.0 };
        let kind = if name == "b1_type" { from } else { 0.0 };
        load(&mut eq, &[("b1_on", on), ("b1_type", kind), ("b1_freq_hz", 1000.0), ("b1_gain_db", 9.0), ("b1_q", 1.0)]);
        let mut audio = sine(440.0, 48_000, 48_000);
        let (head, tail) = audio.split_at_mut(24_000);
        run(&mut eq, head);
        let before = max_step(&head[12_000..]);
        let i = index(&eq, name);
        eq.set_param(i, to as f32);
        run(&mut eq, tail);
        let during = max_step(&tail[..960]);
        let after = max_step(&tail[12_000..]);
        let bound = before.max(after) * 1.25;
        assert!(during <= bound, "{name} {from}->{to}: step {during} above {bound}");
    }
}

#[test]
fn frequency_is_limited_to_045_of_the_sample_rate() {
    let mut eq = eq_at(32_000, 1);
    load(&mut eq, &[("b1_on", 1.0), ("b1_freq_hz", 20_000.0), ("b1_gain_db", 12.0), ("b1_q", 1.0)]);
    let ir = impulse_response(&mut eq, 8192);
    let c = design_band(0, 32_000.0, 0.45 * 32_000.0, 12.0, 1.0);
    for freq in [2000.0, 8000.0, 12_000.0, 14_400.0, 15_500.0] {
        let (got, want) = (ir_db(&ir, freq, 32_000), coef_db(c, freq, 32_000));
        assert!((got - want).abs() < 0.01, "at {freq} Hz: {got} vs {want}");
    }
    assert_eq!(eq.param(index(&eq, "b1_freq_hz")), 20_000.0, "the stored value is not rewritten");
}

#[test]
fn all_bands_off_is_bit_exact() {
    let mut eq = eq_at(48_000, 2);
    let source: Vec<f32> = (0..4096).map(|n| ((n * 7919 % 2001) as f32 / 1000.0 - 1.0) * 0.987_654_3).collect();
    let (mut left, mut right) = (source.clone(), source.clone());
    for (l, r) in left.chunks_mut(BLOCK).zip(right.chunks_mut(BLOCK)) {
        eq.process(&mut BlockIo { left: l, right: Some(r), key: KeyInput::Own });
    }
    assert_eq!(left, source);
    assert_eq!(right, source);
}

#[test]
fn nan_and_infinity_recover_after_reset() {
    let mut eq = eq_at(48_000, 1);
    load(&mut eq, &[("b1_on", 1.0), ("b1_gain_db", 12.0), ("b2_on", 1.0), ("b2_type", 1.0), ("b2_gain_db", 6.0)]);
    let mut bad = sine(440.0, 48_000, 256);
    bad[10] = f32::NAN;
    bad[20] = f32::INFINITY;
    bad[30] = f32::NEG_INFINITY;
    run(&mut eq, &mut bad);
    eq.reset();
    let mut good = sine(440.0, 48_000, 4096);
    run(&mut eq, &mut good);
    assert!(good.iter().all(|s| s.is_finite() && s.abs() < 16.0), "output stays finite and bounded after reset");
}

#[test]
fn process_does_not_allocate_while_every_param_moves() {
    let mut eq = eq_at(48_000, 2);
    let count = eq.params().len();
    let (mut left, mut right) = (sine(1000.0, 48_000, BLOCK), sine(1000.0, 48_000, BLOCK));
    let ops = heap_ops_during(|| {
        for round in 0..200 {
            for i in 0..count {
                let info = eq.params()[i];
                eq.set_param(i, if round % 2 == 0 { info.max } else { info.min });
            }
            eq.process(&mut BlockIo { left: &mut left, right: Some(&mut right), key: KeyInput::Own });
            left[0] = f32::NAN;
            eq.reset();
        }
    });
    assert_eq!(ops, 0);
}

#[test]
fn params_flavors_rounding_and_state_follow_the_contract() {
    let mut eq = eq_at(48_000, 1);
    assert_eq!(eq.flavors(), ["clean"]);
    assert_eq!(eq.latency_samples(), 0);
    let names: Vec<&str> = eq.params().iter().map(|p| p.name).collect();
    assert_eq!(names.len(), 49);
    assert_eq!(&names[..5], ["b1_on", "b1_type", "b1_freq_hz", "b1_gain_db", "b1_q"]);
    assert_eq!(&names[15..20], ["b4_on", "b4_type", "b4_freq_hz", "b4_gain_db", "b4_q"]);
    assert_eq!(names[20], "output_db");
    assert_eq!(&names[21..26], ["b5_on", "b5_type", "b5_freq_hz", "b5_gain_db", "b5_q"]);
    assert_eq!(&names[26..31], ["b6_on", "b6_type", "b6_freq_hz", "b6_gain_db", "b6_q"]);
    for band in 1..=6 {
        let at = 31 + 3 * (band - 1);
        assert_eq!(&names[at..at + 3], [format!("b{band}_slope"), format!("b{band}_qlaw"), format!("b{band}_place")]);
    }
    for (band, freq) in [(1, 100.0), (2, 500.0), (3, 2500.0), (4, 8000.0), (5, 1000.0), (6, 12_000.0)] {
        assert_eq!(eq.param(index(&eq, &format!("b{band}_freq_hz"))), freq);
        assert_eq!(eq.param(index(&eq, &format!("b{band}_slope"))), 12.0);
        assert_eq!(eq.param(index(&eq, &format!("b{band}_on"))), 0.0);
    }
    for (i, info) in eq.params().iter().enumerate() {
        let want: &[f32] = match info.name.rsplit('_').next().unwrap() {
            "on" => &[0.0, 1.0],
            "type" => &[0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0],
            "slope" => &[6.0, 12.0, 18.0, 24.0, 36.0, 48.0],
            "qlaw" | "place" => &[0.0, 1.0, 2.0, 3.0, 4.0],
            _ => &[],
        };
        assert_eq!(eq.param_steps(i), want, "{}", info.name);
        if let (Some(lo), Some(hi)) = (want.first(), want.last()) {
            assert_eq!((info.min, info.max), (*lo, *hi), "{}", info.name);
        }
    }
    let kind = index(&eq, "b1_type");
    eq.set_param(kind, 1.5);
    assert_eq!(eq.param(kind), 2.0, "a tie goes to the higher step");
    let slope = index(&eq, "b6_slope");
    eq.set_param(slope, 30.0);
    assert_eq!(eq.param(slope), 36.0, "a slope tie goes to the higher step");
    let mut state = ParamMap::new();
    state.insert("b1_type".to_string(), ParamValue::Number(0.5));
    eq.load_state(&state).unwrap();
    assert_eq!(eq.param(kind), 1.0, "load_state rounds the same way");
    let saved = eq.save_state();
    assert_eq!(saved.len(), 49);
    let mut bad = ParamMap::new();
    bad.insert("b1_gain_db".to_string(), ParamValue::Number(3.0));
    bad.insert("nope".to_string(), ParamValue::Number(1.0));
    assert!(eq.load_state(&bad).is_err());
    assert_eq!(eq.param(index(&eq, "b1_gain_db")), 0.0, "a refused state changes nothing");
}

/// Seeded xorshift in 0..1.
fn rng(seed: u64) -> impl FnMut() -> f64 {
    let mut state = seed;
    move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 11) as f64 / (1u64 << 53) as f64
    }
}

fn noise(seed: u64, frames: usize, amp: f64) -> Vec<f32> {
    let mut random = rng(seed);
    (0..frames).map(|_| (amp * (2.0 * random() - 1.0)) as f32).collect()
}

fn run_stereo(eq: &mut Eq, left: &mut [f32], right: &mut [f32]) {
    for (l, r) in left.chunks_mut(BLOCK).zip(right.chunks_mut(BLOCK)) {
        eq.process(&mut BlockIo { left: l, right: Some(r), key: KeyInput::Own });
    }
}

/// The level change in dB from input to output over the last half (a whole number of cycles of the test tones).
fn gain_db(input: &[f32], output: &[f32]) -> f64 {
    let half = input.len() / 2;
    let energy = |x: &[f32]| x[half..].iter().map(|s| (*s as f64).powi(2)).sum::<f64>();
    10.0 * (energy(output) / energy(input)).log10()
}

#[test]
fn a_boost_then_the_same_cut_nulls() {
    let mut random = rng(0xe3e3_e3e3);
    let source = noise(31, 2048, 0.5);
    let mut cases = Vec::new();
    for i in 0..200 {
        cases.push((0.0, (i % 4) as f64));
    }
    for i in 0..200 {
        cases.push((1.0 + (i % 2) as f64, 0.0));
    }
    for (band_type, law) in cases {
        let freq = 20.0 * 1000f64.powf(random());
        let q = 0.1 * 200f64.powf(random());
        let gain = 0.25 + 23.75 * random();
        let mut eq = eq_at(48_000, 1);
        let band = |n: u32, g: f64| {
            [
                (format!("b{n}_on"), 1.0),
                (format!("b{n}_type"), band_type),
                (format!("b{n}_freq_hz"), freq),
                (format!("b{n}_gain_db"), g),
                (format!("b{n}_q"), q),
                (format!("b{n}_qlaw"), law),
            ]
        };
        let values: Vec<(String, f64)> = band(1, gain).into_iter().chain(band(2, -gain)).collect();
        let named: Vec<(&str, f64)> = values.iter().map(|(n, v)| (n.as_str(), *v)).collect();
        load(&mut eq, &named);
        let mut audio = source.clone();
        run(&mut eq, &mut audio);
        let worst = audio.iter().zip(&source).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(worst <= 1e-6, "type {band_type} law {law} {freq} Hz Q {q} +-{gain} dB: residual {worst}");
    }
}

/// One sample through a TPT state-variable section with coefficients [g, k, m0, m1, m2]; state is [ic1, ic2].
fn svf_tick(coef: &[f64; 5], state: &mut [f64; 2], x: f64) -> f64 {
    let [g, k, m0, m1, m2] = *coef;
    let h = 1.0 / (1.0 + g * (g + k));
    let [ic1, ic2] = *state;
    let v3 = x - ic2;
    let v1 = h * ic1 + g * h * v3;
    let v2 = ic2 + g * h * ic1 + g * g * h * v3;
    *state = [2.0 * v1 - ic1, 2.0 * v2 - ic2];
    m0 * x + m1 * v1 + m2 * v2
}

#[test]
fn random_svf_coefficients_every_sample_stay_bounded() {
    // The state update depends only on (g, k); the band's m0..m2 only mix it. A +-24 dB bell (the 32 x bound is twice its
    // gain) keeps its mix while g and k jump at random every sample over every corner (10 Hz at 96 kHz to 0.45 fs) and
    // damping (0.05..20) a band can have.
    let source = noise(32, 96_000, 1.0);
    let peak_in = source.iter().fold(0.0f32, |m, s| m.max(s.abs())) as f64;
    let (g_lo, g_hi) = ((PI * 10.0 / 96_000.0).tan(), (PI * 0.45).tan());
    for (band_type, gain) in [(0u32, 24.0), (0, -24.0)] {
        let [_, _, m0, m1, m2] = svf_coefficients(design_band(band_type, 48_000.0, 1000.0, gain, 1.0));
        let mut random = rng(0xe5e5_0001 + u64::from(band_type));
        let mut state = [0.0f64; 2];
        let mut peak_out = 0.0f64;
        for (n, &x) in source.iter().enumerate() {
            let g = g_lo * (g_hi / g_lo).powf(random());
            let k = 0.05 * 400f64.powf(random());
            let y = svf_tick(&[g, k, m0, m1, m2], &mut state, x as f64);
            assert!(y.is_finite(), "type {band_type}: sample {n} went non-finite");
            peak_out = peak_out.max(y.abs());
        }
        assert!(peak_out <= 32.0 * peak_in, "type {band_type} {gain} dB: output peak {peak_out} over 32 x the input peak {peak_in}");
    }
}

#[test]
fn shelf_q_and_freq_sweeps_across_retry_boundaries_make_no_click() {
    for (band_type, gain) in [(2.0f64, 24.0f64), (2.0, -24.0), (1.0, 24.0), (1.0, -24.0), (2.0, 12.0), (1.0, -12.0)] {
        let mut eq = eq_at(48_000, 1);
        load(&mut eq, &[("b1_on", 1.0), ("b1_type", band_type), ("b1_freq_hz", 2000.0), ("b1_gain_db", gain), ("b1_q", 0.3)]);
        let (freq, q) = (index(&eq, "b1_freq_hz"), index(&eq, "b1_q"));
        let amp = 0.05f32;
        let mut audio: Vec<f32> = sine(1000.0, 48_000, 96_000).iter().map(|s| s * amp).collect();
        let blocks = audio.len() / BLOCK;
        for (i, block) in audio.chunks_mut(BLOCK).enumerate() {
            // Up and back down: 2 kHz to 0.45 fs, Q 0.3 to 0.7071, a new target every block.
            let t = 1.0 - (2.0 * i as f64 / blocks as f64 - 1.0).abs();
            eq.set_param(freq, (2000.0 * (21_600f64 / 2000.0).powf(t)) as f32);
            eq.set_param(q, (0.3 + (0.7071 - 0.3) * t) as f32);
            eq.process(&mut BlockIo { left: block, right: None, key: KeyInput::Own });
        }
        // The steepest a 1 kHz sine can be at the largest level the shelf reaches (its gain plus 1 dB).
        let bound = (2.0 * PI * 1000.0 / 48_000.0) as f32 * amp * 10f32.powf((gain.max(0.0) as f32 + 1.0) / 20.0) * 1.25;
        let step = max_step(&audio);
        assert!(step <= bound, "shelf type {band_type} {gain} dB: step {step} above {bound}");
        assert_eq!(eq.design_failures(), 0);
    }
}

#[test]
fn a_gain_sweep_through_0_db_on_a_high_corner_shelf_falls_back_without_a_click() {
    // At 0.8 Nyquist and Q 0.64 the matched shelf has no stable design for |g| below about 0.2 dB; the bilinear
    // cookbook shelf stands in, so the sweep through 0 dB designs every segment.
    let mut eq = eq_at(48_000, 1);
    load(&mut eq, &[("b1_on", 1.0), ("b1_type", 2.0), ("b1_freq_hz", 19_200.0), ("b1_gain_db", -1.0), ("b1_q", 0.64)]);
    let gain = index(&eq, "b1_gain_db");
    let amp = 0.5f32;
    let mut audio: Vec<f32> = sine(1000.0, 48_000, 48_000).iter().map(|s| s * amp).collect();
    let blocks = audio.len() / BLOCK;
    for (i, block) in audio.chunks_mut(BLOCK).enumerate() {
        eq.set_param(gain, (-1.0 + 2.0 * i as f64 / blocks as f64) as f32);
        eq.process(&mut BlockIo { left: block, right: None, key: KeyInput::Own });
    }
    let bound = (2.0 * PI * 1000.0 / 48_000.0) as f32 * amp * 10f32.powf(2.0 / 20.0) * 1.25;
    let step = max_step(&audio);
    assert!(step <= bound, "step {step} above {bound}");
    assert_eq!(eq.design_failures(), 0);
    assert!(eq.fallback_designs() > 0, "no fallback design counted");
}

/// |H| in dB of the analog high shelf (RBJ s-domain form) at x = f / f0.
fn analog_high_shelf_db(x: f64, gain_db: f64, q: f64) -> f64 {
    let a = 10f64.powf(gain_db / 40.0);
    let root = a.sqrt();
    let part = |p: [f64; 3]| (p[2] - p[0] * x * x).powi(2) + (p[1] * x).powi(2);
    10.0 * (part([a * a, a * root / q, a]) / part([1.0, root / q, a])).log10()
}

/// The designs of one band at one setting through the engine (a block is processed so the design runs): the fallback count
/// and the response at 0.45 fs.
fn shelf_at_045_fs(freq: f64, gain: f64, q: f64, sample_rate: u32) -> (u64, f64) {
    let mut eq = eq_at(sample_rate, 1);
    load(&mut eq, &[("b1_on", 1.0), ("b1_type", 2.0), ("b1_freq_hz", freq), ("b1_gain_db", gain), ("b1_q", q)]);
    run(&mut eq, &mut vec![0.0; BLOCK]);
    let c = design_band(2, f64::from(sample_rate), freq, gain, q);
    (eq.fallback_designs(), coef_db(c, 0.45 * f64::from(sample_rate), sample_rate))
}

#[test]
fn a_high_shelf_gain_move_of_0_05_db_near_the_clamped_corner_steps_045_fs_only_as_the_analog_shelf_does() {
    // dsp/CONTRACT.md, fixes after c9b2f24: at 44.1 kHz, 20 kHz (clamped to 0.45 fs), Q 0.6563 the realisable skews are an
    // interval holding neither 0.5 nor 1, and the old search fell back to the cookbook shelf (+1.53 dB at 4.65 -> 4.70 dB).
    let (freq, q) = (20_000.0, 0.6563);
    let corner = 0.45 * 44_100.0;
    let mut previous: Option<(f64, f64)> = None;
    let mut fallbacks = 0;
    for i in 0..=40 {
        let gain = 3.0 + 0.05 * f64::from(i);
        let (count, db) = shelf_at_045_fs(freq, gain, q, 44_100);
        fallbacks += count;
        let analog = analog_high_shelf_db(0.45 * 44_100.0 / corner, gain, q);
        if let Some((p_db, p_analog)) = previous {
            let step = (db - p_db).abs();
            assert!(step <= 0.05 + (analog - p_analog).abs(), "{gain} dB: |H| at 0.45 fs steps {step:.3} dB, the analog shelf {:.3}", (analog - p_analog).abs());
        }
        previous = Some((db, analog));
    }
    assert_eq!(fallbacks, 0, "cookbook fallback designs on the 3.0..5.0 dB line");
}

#[test]
fn a_48k_high_shelf_at_18457_hz_minus_2_db_is_a_matched_design() {
    let (fallbacks, _) = shelf_at_045_fs(18_457.9, -2.0135, 0.63047, 48_000);
    assert_eq!(fallbacks, 0);
}

#[test]
fn block_sizes_1_32_64_480_give_bit_exact_output() {
    let source = noise(33, 4800, 0.7);
    let settings = [
        ("b1_on", 1.0),
        ("b1_gain_db", 9.0),
        ("b2_on", 1.0),
        ("b2_type", 4.0),
        ("b2_slope", 36.0),
        ("b3_on", 1.0),
        ("b3_type", 7.0),
        ("b3_gain_db", -4.0),
        ("b5_on", 1.0),
        ("b5_type", 1.0),
        ("b5_gain_db", 6.0),
        ("b5_place", 3.0),
    ];
    let mut outputs = Vec::new();
    for block in [1usize, 32, 64, 480] {
        let mut eq = eq_at(48_000, 2);
        load(&mut eq, &settings);
        let (mut left, mut right) = (source.clone(), source.iter().rev().copied().collect::<Vec<f32>>());
        let (gain, freq, kind) = (index(&eq, "b1_gain_db"), index(&eq, "b5_freq_hz"), index(&eq, "b2_slope"));
        let mut done = 0;
        for (l, r) in left.chunks_mut(block).zip(right.chunks_mut(block)) {
            // The same parameter moves at the same samples whatever the block size.
            for n in done..done + l.len() {
                match n {
                    960 => eq.set_param(gain, -6.0),
                    1920 => eq.set_param(freq, 3000.0),
                    2400 => eq.set_param(kind, 12.0),
                    _ => {}
                }
            }
            done += l.len();
            eq.process(&mut BlockIo { left: l, right: Some(r), key: KeyInput::Own });
        }
        outputs.push((left, right));
    }
    for (i, o) in outputs.iter().enumerate().skip(1) {
        assert!(o == &outputs[0], "block size case {i} differs from block size 1");
    }
}

/// The half-gain bandwidth in octaves of a band, from its impulse response: where the response crosses gain / 2 dB.
fn half_gain_bandwidth(ir: &[f32], f0: f64, gain: f64, sample_rate: u32) -> f64 {
    let edge = |mut inside: f64, mut outside: f64| {
        for _ in 0..40 {
            let mid = (inside * outside).sqrt();
            if (ir_db(ir, mid, sample_rate) - gain / 2.0) * gain.signum() > 0.0 { inside = mid } else { outside = mid }
        }
        (inside * outside).sqrt()
    };
    (edge(f0, 20_000.0) / edge(f0, 5.0)).log2()
}

#[test]
fn proportional_q_bandwidths_follow_the_law() {
    for (gain, octaves) in [(3.0, 3.02), (6.0, 2.19), (12.0, 1.39), (24.0, 0.79)] {
        let mut eq = eq_at(48_000, 1);
        load(&mut eq, &[("b1_on", 1.0), ("b1_freq_hz", 1000.0), ("b1_gain_db", gain), ("b1_q", 1.0), ("b1_qlaw", 2.0)]);
        let ir = impulse_response(&mut eq, 16_384);
        let got = half_gain_bandwidth(&ir, 1000.0, gain, 48_000);
        assert!((got / octaves - 1.0).abs() <= 0.02, "law 2 at {gain} dB: {got} octaves, want {octaves}");
    }
    let cut = |law: f64| {
        let mut eq = eq_at(48_000, 1);
        load(&mut eq, &[("b1_on", 1.0), ("b1_freq_hz", 1000.0), ("b1_gain_db", -9.0), ("b1_q", 2.0), ("b1_qlaw", law)]);
        let mut audio = noise(34, 4096, 0.5);
        run(&mut eq, &mut audio);
        audio
    };
    assert_eq!(cut(4.0), cut(0.0), "law 4 (hybrid) cuts like law 0");
}

#[test]
fn mid_side_left_right_placement_acts_on_its_part_only() {
    let tone = sine(1000.0, 48_000, 48_000).iter().map(|s| s * 0.25).collect::<Vec<f32>>();
    let negated: Vec<f32> = tone.iter().map(|s| -s).collect();
    let bell = |place: f64| [("b1_on", 1.0), ("b1_freq_hz", 1000.0), ("b1_gain_db", 6.0), ("b1_q", 1.0), ("b1_place", place)];
    // (placement, right input, want dB on both outputs)
    for (place, right_in, want, tolerance) in [(3.0, &tone, 6.0, 0.02), (3.0, &negated, 0.0, 0.001), (4.0, &negated, 6.0, 0.02), (4.0, &tone, 0.0, 0.001)] {
        let mut eq = eq_at(48_000, 2);
        load(&mut eq, &bell(place));
        let (mut left, mut right) = (tone.clone(), right_in.clone());
        run_stereo(&mut eq, &mut left, &mut right);
        for (side, input, output) in [("left", &tone, &left), ("right", right_in, &right)] {
            let got = gain_db(input, output);
            assert!((got - want).abs() <= tolerance, "place {place}, {side}: {got} dB, want {want}");
        }
    }
    for (place, untouched) in [(1.0, "right"), (2.0, "left")] {
        let mut eq = eq_at(48_000, 2);
        load(&mut eq, &bell(place));
        let (mut left, mut right) = (tone.clone(), tone.clone());
        run_stereo(&mut eq, &mut left, &mut right);
        let (kept, moved) = if untouched == "right" { (&right, &left) } else { (&left, &right) };
        assert_eq!(kept, &tone, "place {place} leaves the {untouched} channel bit-exact");
        assert!((gain_db(&tone, moved) - 6.0).abs() <= 0.02, "place {place} filters the other channel");
    }
    for (place, filters) in [(0.0, true), (1.0, true), (2.0, false), (3.0, true), (4.0, false)] {
        let mut eq = eq_at(48_000, 1);
        load(&mut eq, &bell(place));
        let mut mono = tone.clone();
        run(&mut eq, &mut mono);
        if filters {
            assert!((gain_db(&tone, &mono) - 6.0).abs() <= 0.02, "mono place {place} filters the channel");
        } else {
            assert_eq!(mono, tone, "mono place {place} leaves the channel bit-exact");
        }
    }
    for (from, to) in [(0.0, 3.0), (3.0, 4.0), (4.0, 1.0), (1.0, 2.0), (2.0, 0.0)] {
        let mut eq = eq_at(48_000, 2);
        load(&mut eq, &[("b1_on", 1.0), ("b1_freq_hz", 600.0), ("b1_gain_db", 9.0), ("b1_q", 1.0), ("b1_place", from)]);
        let (mut left, mut right) = (sine(440.0, 48_000, 48_000), sine(660.0, 48_000, 48_000));
        let (lh, lt) = left.split_at_mut(24_000);
        let (rh, rt) = right.split_at_mut(24_000);
        run_stereo(&mut eq, lh, rh);
        eq.set_param(index(&eq, "b1_place"), to as f32);
        run_stereo(&mut eq, lt, rt);
        for (side, head, tail) in [("left", &*lh, &*lt), ("right", &*rh, &*rt)] {
            let bound = max_step(&head[12_000..]).max(max_step(&tail[12_000..])) * 1.25;
            let during = max_step(&tail[..960]);
            assert!(during <= bound, "place {from}->{to}, {side}: step {during} above {bound}");
        }
    }
}

#[test]
fn a_saved_four_band_chain_loads_with_bands_5_and_6_off() {
    // What save_state of the four-band eq wrote (21 params).
    let saved = r#"{"b1_on":1.0,"b1_type":1.0,"b1_freq_hz":120.0,"b1_gain_db":4.5,"b1_q":0.5,
        "b2_on":1.0,"b2_type":0.0,"b2_freq_hz":450.0,"b2_gain_db":-3.0,"b2_q":2.0,
        "b3_on":0.0,"b3_type":3.0,"b3_freq_hz":2500.0,"b3_gain_db":0.0,"b3_q":8.0,
        "b4_on":1.0,"b4_type":2.0,"b4_freq_hz":9000.0,"b4_gain_db":-6.0,"b4_q":0.7,
        "output_db":-1.5}"#;
    let state: ParamMap = serde_json::from_str(saved).unwrap();
    assert_eq!(state.len(), 21);
    let mut eq = eq_at(48_000, 2);
    eq.load_state(&state).unwrap();
    for (name, value) in &state {
        let ParamValue::Number(value) = value else { unreachable!() };
        assert_eq!(eq.param(index(&eq, name)), *value as f32, "{name} reads back its saved value");
    }
    assert_eq!(eq.param(index(&eq, "b5_on")), 0.0);
    assert_eq!(eq.param(index(&eq, "b6_on")), 0.0);
    assert_eq!(eq.save_state().len(), 49);
}

#[test]
fn cut_band_types_have_butterworth_corners() {
    for sample_rate in [44_100u32, 48_000, 96_000] {
        for band_type in [4.0f64, 5.0] {
            for slope in [6.0f64, 12.0, 18.0, 24.0, 36.0, 48.0] {
                let mut eq = eq_at(sample_rate, 1);
                load(&mut eq, &[("b3_on", 1.0), ("b3_type", band_type), ("b3_freq_hz", 1000.0), ("b3_slope", slope), ("b3_gain_db", 12.0)]);
                let ir = impulse_response(&mut eq, 32_768);
                let corner = ir_db(&ir, 1000.0, sample_rate);
                assert!((corner + 3.0103).abs() <= 0.02, "type {band_type} slope {slope} at {sample_rate}: corner {corner} dB");
                let order = (slope / 6.0) as i32;
                for freq in [250.0, 500.0, 2000.0, 4000.0] {
                    let (got, want) = (ir_db(&ir, freq, sample_rate), butterworth_db(order, band_type == 4.0, freq, 1000.0, sample_rate));
                    assert!((got - want).abs() <= 0.02, "type {band_type} slope {slope} at {freq} Hz, {sample_rate}: {got} vs {want}");
                }
            }
        }
    }
}

#[test]
fn every_band_param_change_on_a_full_scale_sine_has_no_click() {
    let base = |kind: f64| vec![("b1_on", 1.0), ("b1_type", kind), ("b1_freq_hz", 1000.0), ("b1_gain_db", 9.0), ("b1_q", 1.0)];
    let mut cases: Vec<(Vec<(&str, f64)>, &str, f64)> = Vec::new();
    for kind in 0..9 {
        cases.push((base(kind as f64), "b1_type", ((kind + 1) % 9) as f64));
        cases.push((base(kind as f64), "b1_on", 0.0));
        let mut off = base(kind as f64);
        off[0].1 = 0.0;
        cases.push((off, "b1_on", 1.0));
        cases.push((base(kind as f64), "b1_freq_hz", 3000.0));
        cases.push((base(kind as f64), "b1_gain_db", -12.0));
        cases.push((base(kind as f64), "b1_q", 8.0));
        cases.push((base(kind as f64), "b1_qlaw", 2.0));
        cases.push((base(kind as f64), "b1_slope", 48.0));
        cases.push((base(kind as f64), "b1_place", 2.0));
    }
    // A cut band of every slope moving to the steepest and back to the shallowest.
    for slope in [6.0, 12.0, 18.0, 24.0, 36.0] {
        for kind in [4.0, 5.0] {
            let mut setup = base(kind);
            setup.push(("b1_slope", slope));
            cases.push((setup, "b1_slope", if slope == 6.0 { 48.0 } else { 6.0 }));
        }
    }
    for (setup, name, to) in cases {
        let mut eq = eq_at(48_000, 1);
        load(&mut eq, &setup);
        let mut audio = sine(440.0, 48_000, 72_000);
        let (head, tail) = audio.split_at_mut(24_000);
        run(&mut eq, head);
        let before = max_step(&head[12_000..]);
        eq.set_param(index(&eq, name), to as f32);
        run(&mut eq, tail);
        // The warm start (100 ms) and the crossfade (10 ms) of a cut band end inside the first 6000 samples.
        let during = max_step(&tail[..6000]);
        let after = max_step(&tail[36_000..]);
        // A frequency or Q move can carry the +9 dB peak across the tone, so the path's own steepest level counts.
        let on_peak = (2.0 * PI * 440.0 / 48_000.0) as f32 * 10f32.powf(9.0 / 20.0);
        let moves = matches!(name, "b1_freq_hz" | "b1_q" | "b1_qlaw" | "b1_gain_db");
        let bound = if moves { before.max(after).max(on_peak) } else { before.max(after) } * 1.25;
        assert!(during <= bound, "{setup:?}: {name} -> {to}: step {during} above {bound}");
        assert_eq!(eq.design_failures(), 0);
    }
}

#[test]
fn a_band_at_exactly_0_db_keeps_its_poles_so_the_gain_returns_cleanly() {
    // dsp/CONTRACT.md, fix wave: +12 -> 0 -> +12 dB must match +12 -> 1e-5 -> +12 dB within -80 dBFS (bell, shelf,
    // tilt). The fixed identity section left the state of a 12 kHz filter behind (-3.3 dBFS at 60 Hz Q 4).
    let sample_rate = 48_000u32;
    for (freq, q, place) in [(60.0, 4.0, 0.0), (60.0, 20.0, 0.0), (8000.0, 2.0, 0.0), (60.0, 4.0, 3.0)] {
        for band_type in [0.0, 1.0, 7.0] {
            let path = |rest: f32| {
                let mut eq = eq_at(sample_rate, 2);
                load(&mut eq, &[("b1_on", 1.0), ("b1_type", band_type), ("b1_freq_hz", freq), ("b1_gain_db", 12.0), ("b1_q", q), ("b1_place", place)]);
                let gain = index(&eq, "b1_gain_db");
                let mut left: Vec<f32> = sine(freq, sample_rate, 48_000).iter().map(|s| s * 0.9).collect();
                let mut right: Vec<f32> = sine(freq * 1.3, sample_rate, 48_000).iter().map(|s| s * 0.5).collect();
                for (i, (l, r)) in left.chunks_mut(BLOCK).zip(right.chunks_mut(BLOCK)).enumerate() {
                    if i == 100 {
                        eq.set_param(gain, rest);
                    }
                    if i == 400 {
                        eq.set_param(gain, 12.0);
                    }
                    eq.process(&mut BlockIo { left: l, right: Some(r), key: KeyInput::Own });
                }
                (left, right)
            };
            let (zero, near) = (path(0.0), path(1e-5));
            let worst = zero.0.iter().zip(&near.0).chain(zero.1.iter().zip(&near.1)).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
            let dbfs = 20.0 * (worst as f64).max(1e-30).log10();
            assert!(dbfs < -80.0, "type {band_type} {freq} Hz Q {q} place {place}: 0 dB and 1e-5 dB paths differ by {dbfs:.1} dBFS");
        }
    }
}

/// The peak of each whole window of the left output after a stereo change at the middle, in dB re the input amplitude.
fn left_after_change_db(setup: &[(&str, f64)], tone_hz: f64, name: &str, to: f64) -> Vec<f64> {
    let sample_rate = 48_000u32;
    let mut eq = eq_at(sample_rate, 2);
    load(&mut eq, setup);
    let amplitude = 0.5f32;
    let tone: Vec<f32> = sine(tone_hz, sample_rate, 96_000).iter().map(|s| s * amplitude).collect();
    let (mut left, mut right) = (tone.clone(), tone.clone());
    let (lh, lt) = left.split_at_mut(48_000);
    let (rh, rt) = right.split_at_mut(48_000);
    run_stereo(&mut eq, lh, rh);
    eq.set_param(index(&eq, name), to as f32);
    run_stereo(&mut eq, lt, rt);
    let window = (2.0 * sample_rate as f64 / tone_hz).round() as usize;
    lt.chunks_exact(window).map(|w| 20.0 * (w.iter().fold(0.0f32, |m, s| m.max(s.abs())) as f64 / amplitude as f64).log10()).collect()
}

#[test]
fn a_placement_or_q_law_change_keeps_the_filter_state_of_a_kept_channel() {
    // dsp/CONTRACT.md, fix wave after the verifier round: a cleared new slot let a 50 Hz hum back to -2 dB for about
    // 280 ms (place 0 -> 1 or 0 -> 3) and a 40 Hz +12 dB bell dip to +8.1 dB for 150 ms (place 0 -> 1, qlaw 0 -> 2).
    let notch = [("b1_on", 1.0), ("b1_type", 3.0), ("b1_freq_hz", 50.0), ("b1_q", 10.0)];
    for to in [1.0, 3.0] {
        let worst = left_after_change_db(&notch, 50.0, "b1_place", to).into_iter().fold(f64::NEG_INFINITY, f64::max);
        assert!(worst <= -60.0, "notch place 0 -> {to}: the hum came back to {worst:.2} dB re input");
    }
    let bell = [("b1_on", 1.0), ("b1_type", 0.0), ("b1_freq_hz", 40.0), ("b1_gain_db", 12.0), ("b1_q", 4.0)];
    for (name, to) in [("b1_place", 1.0), ("b1_qlaw", 2.0)] {
        for db in left_after_change_db(&bell, 40.0, name, to) {
            assert!((db - 12.0).abs() <= 0.5, "bell {name} -> {to}: left at {db:.2} dB, want +12 within 0.5 dB");
        }
    }
}

#[test]
fn a_type_change_into_a_biquad_warms_the_new_slot_before_its_fade() {
    // dsp/CONTRACT.md, fix wave after the verifier round: a cleared new slot faded in while it still built up. A +12 dB
    // band pass and a +12 dB bell both give +12 dB at their centre, so the tone must stay there through the change.
    let band_pass = [("b1_on", 1.0), ("b1_type", 6.0), ("b1_freq_hz", 40.0), ("b1_gain_db", 12.0), ("b1_q", 4.0)];
    for db in left_after_change_db(&band_pass, 40.0, "b1_type", 0.0) {
        assert!((db - 12.0).abs() <= 0.5, "band pass -> bell: left at {db:.2} dB, want +12 within 0.5 dB");
    }
}

#[test]
fn tilt_and_band_pass_sweeps_over_their_table_ranges_make_no_click() {
    // dsp/CONTRACT.md, EQ accuracy to SOTA: in 2 s, a tilt's pivot 50 Hz..10 kHz with |g| 0.25..24 dB (up together, and
    // against each other, both signs) and a band pass's f0 20 Hz..0.45 fs with Q 0.1..20; a new target every block.
    // The click criterion of the all-params sweep on a 1 kHz sine (white noise alone steps more than 0.4 of its peak).
    let sample_rate = 48_000u32;
    let top = 0.45 * sample_rate as f64;
    for (band_type, sign, crossed) in [(7.0, 1.0, false), (7.0, 1.0, true), (7.0, -1.0, false), (7.0, -1.0, true), (6.0, 1.0, false), (6.0, 1.0, true)] {
        let mut eq = eq_at(sample_rate, 1);
        load(&mut eq, &[("b1_on", 1.0), ("b1_type", band_type), ("b1_freq_hz", 50.0), ("b1_gain_db", 0.0), ("b1_q", 1.0)]);
        let (freq, gain, q) = (index(&eq, "b1_freq_hz"), index(&eq, "b1_gain_db"), index(&eq, "b1_q"));
        let mut audio: Vec<f32> = sine(1000.0, sample_rate, 2 * sample_rate as usize).iter().map(|s| s * 0.25).collect();
        let blocks = audio.len() / BLOCK;
        for (i, block) in audio.chunks_mut(BLOCK).enumerate() {
            let t = i as f64 / blocks as f64;
            let u = if crossed { 1.0 - t } else { t };
            if band_type == 7.0 {
                eq.set_param(freq, (50.0 * 200f64.powf(t)) as f32);
                eq.set_param(gain, (sign * (0.25 + 23.75 * u)) as f32);
            } else {
                eq.set_param(freq, (20.0 * (top / 20.0).powf(t)) as f32);
                eq.set_param(q, (0.1 * 200f64.powf(u)) as f32);
            }
            eq.process(&mut BlockIo { left: block, right: None, key: KeyInput::Own });
        }
        let mut worst = 0.0f32;
        for n in 1..audio.len() {
            let (from, to) = (n.saturating_sub(64), (n + 64).min(audio.len()));
            let local = audio[from..to].iter().fold(0.0f32, |m, s| m.max(s.abs()));
            assert!(audio[n].is_finite(), "type {band_type}: non-finite at {n}");
            if local > 1e-3 {
                worst = worst.max((audio[n] - audio[n - 1]).abs() / local);
            }
        }
        assert!(worst < 0.4, "type {band_type} sign {sign} crossed {crossed}: jump is {worst} of the local peak");
        assert_eq!(eq.design_failures(), 0);
    }
}

// ---- Settle and state transfer (dsp/CONTRACT.md, Settle and Module API; CONTRACT-PATCH P16 S2, A1 to A4) ----

fn eq_with(channels: usize, values: &[(&str, f64)]) -> Eq {
    let mut eq = eq_at(48_000, channels);
    load(&mut eq, values);
    eq
}

/// One band (b1) on with these type, frequency, gain and Q.
fn one_band(band_type: f64, freq: f64, gain: f64, q: f64) -> Vec<(&'static str, f64)> {
    vec![("b1_on", 1.0), ("b1_type", band_type), ("b1_freq_hz", freq), ("b1_gain_db", gain), ("b1_q", q)]
}

/// The settle (ms) of a biquad band from its own design at 48 kHz: the depth |10^(|g|/20) - 1| for bell, shelves and
/// tilt, 1 for notch, band pass and all pass.
fn biquad_settle_ms(band_type: u32, freq: f64, gain: f64, q: f64) -> f64 {
    let c = design_band(band_type, 48_000.0, freq, gain, q);
    let depth = if matches!(band_type, 3 | 6 | 8) { 1.0 } else { (10f64.powf(gain.abs() / 20.0) - 1.0).abs() };
    pole_ms(depth, c[3], c[4], 48_000)
}

#[test]
fn eq_settle_values() {
    let biquads = [
        ("bell 50 Hz Q 4 +12 dB", 0u32, 50.0, 12.0, 4.0),
        ("bell 50 Hz Q 4 -12 dB", 0, 50.0, -12.0, 4.0),
        ("low shelf 100 Hz +12 dB", 1, 100.0, 12.0, 1.0),
        ("tilt +24 dB pivot 50 Hz", 7, 50.0, 24.0, 1.0),
        ("tilt -24 dB pivot 50 Hz", 7, 50.0, -24.0, 1.0),
        ("band pass 1 kHz Q 0.1", 6, 1000.0, 0.0, 0.1),
        ("band pass 1 kHz Q 10", 6, 1000.0, 0.0, 10.0),
        ("notch 1 kHz Q 10", 3, 1000.0, 0.0, 10.0),
        ("all pass 1 kHz Q 1", 8, 1000.0, 0.0, 1.0),
    ];
    let mut got = Vec::new();
    for (name, band_type, freq, gain, q) in biquads {
        let eq = eq_with(1, &one_band(band_type as f64, freq, gain, q));
        let want = frames(biquad_settle_ms(band_type, freq, gain, q), 48_000);
        assert!(want > 0, "{name}: the design has a settle");
        assert_eq!(eq.settle_samples(), want, "{name}");
        got.push(want);
    }
    assert!(got[4] > got[3], "tilt -24 dB ({}) settles slower than +24 dB ({})", got[4], got[3]);
    assert!(got[0] > got[1], "bell +12 dB ({}) settles slower than -12 dB ({})", got[0], got[1]);
    assert_eq!(eq_with(1, &one_band(0.0, 50.0, 0.0, 4.0)).settle_samples(), 0, "a bell at 0 dB");
    assert_eq!(eq_at(48_000, 1).settle_samples(), 0, "every band off");
    let mut off = eq_with(1, &one_band(0.0, 50.0, 12.0, 4.0));
    load(&mut off, &[("b1_on", 0.0)]);
    assert_eq!(off.settle_samples(), 0, "a band switched off counts 0");
    let mut low_cut = one_band(4.0, 80.0, 0.0, 1.0);
    low_cut.push(("b1_slope", 24.0));
    assert_eq!(eq_with(1, &low_cut).settle_samples(), 1150, "low cut 80 Hz slope 24");
    // The Q law: the design uses Q_eff (law 2 at +6 dB: Q x 9 / 15).
    let mut law = one_band(0.0, 200.0, 6.0, 2.0);
    law.push(("b1_qlaw", 2.0));
    assert_eq!(eq_with(1, &law).settle_samples(), frames(biquad_settle_ms(0, 200.0, 6.0, 2.0 * 9.0 / 15.0), 48_000), "Q law 2");
    // Two bands on: the frames of the sum of their settle_ms.
    let two = [
        ("b1_on", 1.0), ("b1_type", 0.0), ("b1_freq_hz", 50.0), ("b1_gain_db", 12.0), ("b1_q", 4.0),
        ("b5_on", 1.0), ("b5_type", 4.0), ("b5_freq_hz", 80.0), ("b5_slope", 24.0),
    ];
    let sum = biquad_settle_ms(0, 50.0, 12.0, 4.0) + ring_ms(&shape(24.0, Alignment::Butterworth), 80.0, 48_000);
    assert_eq!(eq_with(1, &two).settle_samples(), frames(sum, 48_000), "two bands");
    // Targets, never smoother positions: a gain just set reads at once.
    let mut moving = eq_with(1, &one_band(0.0, 50.0, 0.0, 4.0));
    let gain = index(&moving, "b1_gain_db");
    moving.set_param(gain, 12.0);
    assert_eq!(moving.settle_samples(), got[0], "a gain set but not yet ramped counts at its target");
}

fn bits(x: &[f32]) -> Vec<u32> {
    x.iter().map(|s| s.to_bits()).collect()
}

/// A 1 kHz and a 50 Hz sine plus seeded noise in bursts (loud and quiet every 100 ms), the two channels different.
fn program(seed: u64, start: usize, frames: usize) -> (Vec<f32>, Vec<f32>) {
    let mut random = rng(seed);
    let mut channel = |phase: f64| -> Vec<f32> {
        (start..start + frames)
            .map(|n| {
                let t = n as f64 / 48_000.0;
                let burst = if (n / 4800) % 2 == 0 { 0.3 } else { 0.02 };
                (0.25 * (2.0 * PI * 1000.0 * t + phase).sin() + 0.25 * (2.0 * PI * 50.0 * t).sin() + burst * (2.0 * random() - 1.0)) as f32
            })
            .collect()
    };
    let left = channel(0.0);
    let right = channel(1.0);
    (left, right)
}

/// Processes the program from frame start on this instance; mono gets the left channel.
fn play(eq: &mut Eq, channels: usize, start: usize, frames: usize) -> (Vec<f32>, Vec<f32>) {
    let (mut left, mut right) = program(7, start, frames);
    if channels == 2 {
        run_stereo(eq, &mut left, &mut right);
    } else {
        run(eq, &mut left);
        right.clear();
    }
    (left, right)
}

/// Six bands: every type and every placement over the layouts.
fn layouts() -> Vec<Vec<(&'static str, f64)>> {
    let band = |n: usize, values: [f64; 7]| -> Vec<(&'static str, f64)> {
        const NAMES: [[&str; 8]; 6] = [
            ["b1_on", "b1_type", "b1_freq_hz", "b1_gain_db", "b1_q", "b1_slope", "b1_place", "b1_qlaw"],
            ["b2_on", "b2_type", "b2_freq_hz", "b2_gain_db", "b2_q", "b2_slope", "b2_place", "b2_qlaw"],
            ["b3_on", "b3_type", "b3_freq_hz", "b3_gain_db", "b3_q", "b3_slope", "b3_place", "b3_qlaw"],
            ["b4_on", "b4_type", "b4_freq_hz", "b4_gain_db", "b4_q", "b4_slope", "b4_place", "b4_qlaw"],
            ["b5_on", "b5_type", "b5_freq_hz", "b5_gain_db", "b5_q", "b5_slope", "b5_place", "b5_qlaw"],
            ["b6_on", "b6_type", "b6_freq_hz", "b6_gain_db", "b6_q", "b6_slope", "b6_place", "b6_qlaw"],
        ];
        let names = NAMES[n];
        let mut v = vec![(names[0], 1.0)];
        for (i, value) in values.iter().enumerate() {
            v.push((names[i + 1], *value));
        }
        v
    };
    // [type, freq, gain, q, slope, place, qlaw]
    let first = [
        band(0, [0.0, 50.0, 12.0, 4.0, 12.0, 0.0, 2.0]),
        band(1, [1.0, 120.0, -6.0, 0.7, 12.0, 1.0, 0.0]),
        band(2, [2.0, 6000.0, 4.0, 0.5, 12.0, 2.0, 0.0]),
        band(3, [3.0, 1500.0, 0.0, 8.0, 12.0, 3.0, 0.0]),
        band(4, [4.0, 40.0, 0.0, 1.0, 48.0, 4.0, 0.0]),
        band(5, [5.0, 15000.0, 0.0, 1.0, 6.0, 0.0, 0.0]),
    ];
    let second = [
        band(0, [6.0, 800.0, 3.0, 2.0, 12.0, 3.0, 0.0]),
        band(1, [7.0, 300.0, -9.0, 1.0, 12.0, 4.0, 0.0]),
        band(2, [8.0, 2000.0, 0.0, 1.5, 12.0, 0.0, 0.0]),
        band(3, [0.0, 70.0, -8.0, 3.0, 12.0, 1.0, 4.0]),
        band(4, [5.0, 9000.0, 0.0, 1.0, 24.0, 2.0, 0.0]),
        band(5, [4.0, 25.0, 0.0, 1.0, 18.0, 3.0, 0.0]),
    ];
    [first, second].into_iter().map(|bands| bands.concat()).collect()
}

const TWO_S: usize = 96_000;
const ONE_S: usize = 48_000;

#[test]
fn eq_adopt_bit_exact() {
    for channels in [1usize, 2] {
        for (n, layout) in layouts().iter().enumerate() {
            let mut a = eq_with(channels, layout);
            play(&mut a, channels, 0, TWO_S);
            let mut b = eq_with(channels, layout);
            assert!(b.adopt_state(&a), "layout {n}, {channels} ch: adopted");
            assert_eq!(a.meter(), b.meter(), "layout {n}, {channels} ch: meters");
            let (al, ar) = play(&mut a, channels, TWO_S, ONE_S);
            let (bl, br) = play(&mut b, channels, TWO_S, ONE_S);
            assert_eq!(bits(&al), bits(&bl), "layout {n}, {channels} ch: left bit-identical");
            assert_eq!(bits(&ar), bits(&br), "layout {n}, {channels} ch: right bit-identical");
            assert_eq!(a.meter(), b.meter(), "layout {n}, {channels} ch: meters after");
            assert_eq!(a.design_failures() + b.design_failures(), 0);
        }
    }
}

/// The same structure with other gains, frequencies and Q.
fn retuned(layout: &[(&'static str, f64)]) -> Vec<(&'static str, f64)> {
    layout
        .iter()
        .map(|&(name, value)| {
            let v = if name.ends_with("_freq_hz") {
                value * 1.3
            } else if name.ends_with("_gain_db") {
                if value == 0.0 { 0.0 } else { -0.5 * value }
            } else if name.ends_with("_q") {
                value * 0.7
            } else {
                value
            };
            (name, v)
        })
        .collect()
}

/// The largest |x| over the 10 ms (480 frames) ending at n.
fn peak_10ms(x: &[f32], n: usize) -> f32 {
    x[n.saturating_sub(479)..=n].iter().fold(0.0f32, |m, s| m.max(s.abs()))
}

#[test]
fn eq_adopt_plays_own_curve() {
    for channels in [1usize, 2] {
        for (n, layout) in layouts().iter().enumerate() {
            let other = retuned(layout);
            let mut a = eq_with(channels, layout);
            play(&mut a, channels, 0, TWO_S);
            let mut b = eq_with(channels, &other);
            let mut fresh = eq_with(channels, &other);
            play(&mut fresh, channels, 0, TWO_S);
            assert!(b.adopt_state(&a), "layout {n}, {channels} ch: same structure adopts");
            let settle = b.settle_samples() as usize;
            assert!(settle > 0 && settle < ONE_S / 2, "layout {n}: settle {settle} fits the test");
            let (bl, br) = play(&mut b, channels, TWO_S, ONE_S);
            let (fl, fr) = play(&mut fresh, channels, TWO_S, ONE_S);
            let (al, _) = play(&mut a, channels, TWO_S, ONE_S);
            let mut a_off = 0.0f32;
            for (got, want) in [(&bl, &fl), (&br, &fr)] {
                for i in settle..got.len() {
                    let bound = SETTLE_EPS as f32 * peak_10ms(want, i);
                    assert!((got[i] - want[i]).abs() <= bound, "layout {n}, {channels} ch, frame {i}: |{} - {}| above {bound}", got[i], want[i]);
                }
            }
            for i in settle..al.len() {
                a_off = a_off.max((al[i] - fl[i]).abs() / peak_10ms(&fl, i).max(1e-9));
            }
            assert!(a_off > 10.0 * SETTLE_EPS as f32, "layout {n}: a's curve differs from b's ({a_off}), so b plays its own");
        }
    }
}

/// b's next second equals a twin that never saw the call, bit for bit.
fn assert_unchanged(mut b: Eq, mut twin: Eq, channels: usize, what: &str) {
    let (bl, br) = play(&mut b, channels, TWO_S, ONE_S);
    let (tl, tr) = play(&mut twin, channels, TWO_S, ONE_S);
    assert_eq!(bits(&bl), bits(&tl), "{what}: left unchanged");
    assert_eq!(bits(&br), bits(&tr), "{what}: right unchanged");
}

#[test]
fn eq_adopt_other_type_refused() {
    let layout = &layouts()[0];
    let mut trim = Trim::new();
    trim.prepare(&ProcessConfig { sample_rate: 48_000, max_block: 1024, channels: 2, stereo: wl_dsp::model::StereoMode::Linked }).unwrap();
    let (mut l, mut r) = program(3, 0, ONE_S);
    trim.process(&mut BlockIo { left: &mut l[..1024], right: Some(&mut r[..1024]), key: KeyInput::Own });
    let mut b = eq_with(2, layout);
    assert!(!b.adopt_state(&trim), "a trim is another type");
    assert_unchanged(b, eq_with(2, layout), 2, "other type");
}

/// a with the layout after 2 s, then changed by these params and run for this many frames.
fn source_after(layout: &[(&'static str, f64)], change: &[(&str, f32)], frames: usize) -> Eq {
    let mut a = eq_with(2, layout);
    play(&mut a, 2, 0, TWO_S);
    for &(name, value) in change {
        let i = index(&a, name);
        a.set_param(i, value);
    }
    if frames > 0 {
        play(&mut a, 2, TWO_S, frames);
    }
    a
}

#[test]
fn eq_adopt_refused_during_slot_change() {
    let layout = &layouts()[0];
    for (what, change, frames) in [
        ("crossfade (band 1 off)", vec![("b1_on", 0.0f32)], 64usize),
        ("crossfade (placement move)", vec![("b1_place", 1.0)], 64),
        ("warm start (bell to low cut)", vec![("b1_type", 4.0)], 64),
        ("warm start (bell to shelf)", vec![("b1_type", 1.0)], 64),
        ("warm start (cut slope)", vec![("b5_slope", 24.0)], 64),
        ("type change not yet started", vec![("b1_type", 2.0)], 0),
        ("slope change not yet started", vec![("b5_slope", 24.0)], 0),
    ] {
        let a = source_after(layout, &change, frames);
        let mut b = eq_with(2, layout);
        assert!(!b.adopt_state(&a), "{what}: refused");
        assert_unchanged(b, eq_with(2, layout), 2, what);
    }
    // Self in a change: a stored type change not yet started, and a crossfade running.
    let a = source_after(layout, &[], 0);
    for (what, frames) in [("self: type change not yet started", 0usize), ("self: crossfade running", 64)] {
        let make = || {
            let mut b = eq_with(2, layout);
            let i = index(&b, "b2_on");
            b.set_param(i, 0.0);
            if frames > 0 {
                play(&mut b, 2, 0, frames);
            }
            b
        };
        let mut b = make();
        assert!(!b.adopt_state(&a), "{what}: refused");
        assert_unchanged(b, make(), 2, what);
    }
    // After the change has finished, the same structure adopts again.
    let a = source_after(layout, &[("b1_type", 1.0)], ONE_S / 2);
    let mut changed = layout.clone();
    changed.retain(|(name, _)| *name != "b1_type");
    changed.push(("b1_type", 1.0));
    assert!(eq_with(2, &changed).adopt_state(&a), "the finished change adopts");
}

#[test]
fn eq_adopt_refused_while_band_moves() {
    let layout = &layouts()[0];
    // The 20 ms ramp is 960 frames; designs move 4 segments (64 frames) at a span start, so the smoothers reach the target
    // at frame 896 and the span that started there runs to frame 960.
    for (what, change, frames) in [
        ("frequency", vec![("b1_freq_hz", 70.0f32)], 64usize),
        ("gain", vec![("b2_gain_db", 3.0)], 64),
        ("Q", vec![("b3_q", 2.0)], 64),
        ("Q law (blend)", vec![("b1_qlaw", 0.0)], 64),
        ("frequency set, not yet processed", vec![("b4_freq_hz", 2000.0)], 0),
        ("Q law set, not yet processed", vec![("b1_qlaw", 0.0)], 0),
        ("design span (smoothers settled)", vec![("b2_gain_db", 3.0)], 928),
        ("cut corner (smoothers and span done)", vec![("b5_freq_hz", 80.0)], 1500),
    ] {
        let a = source_after(layout, &change, frames);
        let mut b = eq_with(2, layout);
        assert!(!b.adopt_state(&a), "{what}: refused");
        assert_unchanged(b, eq_with(2, layout), 2, what);
    }
    // Once the span has landed the same source adopts (b plays its own settings).
    let a = source_after(layout, &[("b2_gain_db", 3.0)], 960);
    assert!(eq_with(2, layout).adopt_state(&a), "the landed span adopts");
}

#[test]
fn eq_adopt_refused_on_band_structure_difference() {
    let layout = &layouts()[0];
    let a = source_after(layout, &[], 0);
    for (name, value) in [("b3_on", 0.0), ("b3_type", 1.0), ("b5_slope", 24.0), ("b3_place", 0.0), ("b6_place", 3.0)] {
        let mut other = layout.clone();
        other.retain(|(n, _)| *n != name);
        other.push((name, value));
        let mut b = eq_with(2, &other);
        assert!(!b.adopt_state(&a), "{name} {value}: refused");
        assert_unchanged(b, eq_with(2, &other), 2, name);
    }
    // A slope only counts on a cut band, and a band off in both has no structure to differ.
    let mut both_off = layout.clone();
    both_off.retain(|(n, _)| !n.starts_with("b6_"));
    let a_off = eq_with(2, &both_off);
    let mut b_off = both_off.clone();
    b_off.push(("b6_type", 3.0));
    assert!(eq_with(2, &b_off).adopt_state(&a_off), "an off band of another type adopts");
    let mut bell_slope = layout.clone();
    bell_slope.push(("b1_slope", 48.0));
    assert!(eq_with(2, &bell_slope).adopt_state(&a), "a bell's slope is not structure");
}

#[test]
fn eq_adopt_allocation_free() {
    let layout = &layouts()[0];
    let a = source_after(layout, &[], 0);
    let moving = source_after(layout, &[("b1_freq_hz", 70.0)], 64);
    let mut b = eq_with(2, layout);
    let mut results = [true, false];
    let ops = heap_ops_during(|| {
        results[0] = b.adopt_state(&moving);
        results[1] = b.adopt_state(&a);
    });
    assert_eq!(results, [false, true], "refused from a moving band, then copied");
    assert_eq!(ops, 0, "adopt_state allocated");
}
