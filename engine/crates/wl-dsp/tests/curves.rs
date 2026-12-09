//! The curves of every built-in module against the running module (dsp/CONTRACT.md, Parameter descriptions and curves for
//! the UI: Curves; accuracy tests), plus the curve shapes, labels and JSON. Curves come from an instance that only had
//! registry.create and load_state: no prepare.
use wl_dsp::filters::{self, Alignment};
use wl_dsp::model::{ParamMap, ParamValue, StereoMode};
use wl_dsp::module::{BlockIo, Curve, KeyInput, Module, ProcessConfig, Registry, Scale, Unit, curve_axes};
use wl_dsp::modules::register_builtin;
use std::f64::consts::PI;

const RATES: [u32; 3] = [44_100, 48_000, 96_000];
const SETTINGS: usize = 20;
const FREQS: usize = 24;
const EQ_TOLERANCE_DB: f64 = 0.05;
const STATIC_TOLERANCE_DB: f64 = 0.1;

fn registry() -> Registry {
    let mut registry = Registry::new();
    register_builtin(&mut registry);
    registry
}

fn state(params: &[(&str, f64)]) -> ParamMap {
    params.iter().map(|(name, value)| (name.to_string(), ParamValue::Number(*value))).collect()
}

/// A module of a type with its params loaded and NOT prepared: what the host builds for a curves call.
fn loaded(type_id: &str, params: &[(&str, f64)]) -> Box<dyn Module> {
    let mut m = registry().create(type_id).unwrap();
    m.load_state(&state(params)).unwrap();
    m
}

/// The same, prepared as a mono instance at a rate, to measure.
fn running(type_id: &str, params: &[(&str, f64)], sample_rate: u32) -> Box<dyn Module> {
    let mut m = loaded(type_id, params);
    m.prepare(&ProcessConfig { sample_rate, max_block: 512, channels: 1, stereo: StereoMode::Linked }).unwrap();
    m
}

fn response(curve: &Curve) -> &[f64] {
    match curve {
        Curve::Response { db, .. } => db,
        other => panic!("not a response: {other:?}"),
    }
}

fn label(curve: &Curve) -> &str {
    match curve {
        Curve::Response { label, .. } | Curve::Transfer { label, .. } | Curve::Marks { label, .. } => label,
    }
}

fn labels(curves: &[Curve]) -> Vec<&str> {
    curves.iter().map(label).collect()
}

/// Seeded xorshift, the E1 generator of tests/eq_accuracy.rs.
struct Rng(u64);

impl Rng {
    fn unit(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }

    fn log_uniform(&mut self, lo: f64, hi: f64) -> f64 {
        lo * (hi / lo).powf(self.unit())
    }

    /// |g| uniform in 0.25..24 dB, sign random.
    fn gain(&mut self) -> f64 {
        let g = 0.25 + (24.0 - 0.25) * self.unit();
        if self.unit() < 0.5 { -g } else { g }
    }

    fn pick(&mut self, items: &[f64]) -> f64 {
        items[(self.unit() * items.len() as f64) as usize % items.len()]
    }
}

/// The amplitude of a sine of f Hz in a block by least squares on sin, cos and a constant.
fn fitted_amplitude(block: &[f32], f: f64, fs: f64) -> f64 {
    let mut m = [[0.0f64; 3]; 3];
    let mut v = [0.0f64; 3];
    for (n, x) in block.iter().enumerate() {
        let w = 2.0 * PI * f * n as f64 / fs;
        let basis = [w.sin(), w.cos(), 1.0];
        for i in 0..3 {
            for j in 0..3 {
                m[i][j] += basis[i] * basis[j];
            }
            v[i] += basis[i] * f64::from(*x);
        }
    }
    for col in 0..3 {
        let pivot = (col..3).max_by(|&a, &b| m[a][col].abs().total_cmp(&m[b][col].abs())).unwrap();
        m.swap(col, pivot);
        v.swap(col, pivot);
        for row in col + 1..3 {
            let factor = m[row][col] / m[col][col];
            for k in col..3 {
                m[row][k] -= factor * m[col][k];
            }
            v[row] -= factor * v[col];
        }
    }
    let mut x = [0.0f64; 3];
    for row in (0..3).rev() {
        let tail: f64 = (row + 1..3).map(|k| m[row][k] * x[k]).sum();
        x[row] = (v[row] - tail) / m[row][row];
    }
    x[0].hypot(x[1])
}

fn process_blocks(m: &mut dyn Module, signal: &mut [f32]) {
    for block in signal.chunks_mut(512) {
        m.process(&mut BlockIo { left: block, right: None, key: KeyInput::Own });
    }
}

/// The gain in dB of the running module at f Hz: a sine run through settle_samples + 0.5 s, then a whole number of
/// periods (at least 4, at least 50 ms) fitted by least squares.
fn measured_db(m: &mut dyn Module, f: f64, sample_rate: u32) -> f64 {
    let fs = f64::from(sample_rate);
    let amp = 0.1f64;
    let periods = (0.05 * f).ceil().max(4.0);
    let window = (periods * fs / f).round() as usize;
    let lead = m.settle_samples() as usize + sample_rate as usize / 2;
    let mut signal: Vec<f32> = (0..lead + window).map(|n| (amp * (2.0 * PI * f * n as f64 / fs).sin()) as f32).collect();
    process_blocks(m, &mut signal);
    // The sine's phase continues from n = lead, so the fit's time axis starts there.
    20.0 * (fitted_amplitude(&signal[lead..], f, fs) / amp).log10()
}

/// Curve against measurement at the points where the curve is at least -60 dB; below that both must be under -55 dB.
/// Returns the worst difference and a description of every miss.
fn compare(curve: &[f64], freqs: &[f64], mut measured: impl FnMut(f64) -> f64, tolerance: f64, what: &str) -> (f64, Vec<String>) {
    let (mut worst, mut misses) = (0.0f64, Vec::new());
    for (&f, &c) in freqs.iter().zip(curve) {
        let m = measured(f);
        if c >= -60.0 {
            let d = (c - m).abs();
            worst = worst.max(d);
            if d > tolerance {
                misses.push(format!("{what} at {f:.1} Hz: curve {c:.4} dB, measured {m:.4} dB"));
            }
        } else if !(c < -55.0 && m < -55.0) {
            misses.push(format!("{what} at {f:.1} Hz: curve {c:.2} dB, measured {m:.2} dB (both must be < -55 dB)"));
        }
    }
    (worst, misses)
}

fn eq_setting(rng: &mut Rng, kind: u32, fs: f64) -> Vec<(&'static str, f64)> {
    let (lo, hi) = if kind == 7 { (50.0, 10_000.0) } else { (20.0, 20_000f64.min(0.45 * fs)) };
    let shelf = kind == 1 || kind == 2;
    vec![
        ("b1_on", 1.0),
        ("b1_type", f64::from(kind)),
        ("b1_freq_hz", rng.log_uniform(lo, hi)),
        ("b1_gain_db", rng.gain()),
        ("b1_q", if shelf { rng.log_uniform(0.3, 0.7071) } else { rng.log_uniform(0.1, 20.0) }),
        ("b1_slope", rng.pick(&[6.0, 12.0, 18.0, 24.0, 36.0, 48.0])),
        ("output_db", 2.5),
    ]
}

#[test]
fn eq_total_matches_the_running_module_for_every_band_type_at_three_rates() {
    let mut jobs = Vec::new();
    for kind in 0..=8u32 {
        for (r, &rate) in RATES.iter().enumerate() {
            jobs.push((kind, rate, 0x00e1_5eed_u64 + r as u64 * 7919 + u64::from(kind)));
        }
    }
    let results: Vec<(u32, u32, f64, Vec<String>)> = std::thread::scope(|scope| {
        let handles: Vec<_> = jobs
            .iter()
            .map(|&(kind, rate, seed)| {
                scope.spawn(move || {
                    let mut rng = Rng(seed);
                    let (freqs, _) = curve_axes(rate, FREQS);
                    let (mut worst, mut misses) = (0.0f64, Vec::new());
                    for _ in 0..SETTINGS {
                        let params = eq_setting(&mut rng, kind, f64::from(rate));
                        let curves = loaded("eq", &params).curves(rate, 1, FREQS);
                        let total = response(&curves[0]);
                        let mut m = running("eq", &params, rate);
                        let (w, found) = compare(total, &freqs, |f| measured_db(m.as_mut(), f, rate), EQ_TOLERANCE_DB, &format!("eq type {kind} {params:?}"));
                        worst = worst.max(w);
                        misses.extend(found);
                    }
                    (kind, rate, worst, misses)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let mut failed = Vec::new();
    for (kind, rate, worst, misses) in results {
        println!("eq type {kind} at {rate} Hz: worst {worst:.4} dB");
        failed.extend(misses);
    }
    assert!(failed.is_empty(), "{} misses, first: {:#?}", failed.len(), &failed[..failed.len().min(5)]);
}

#[test]
fn eq_bell_curve_follows_the_q_law_of_the_running_module() {
    let rate = 48_000;
    let (freqs, _) = curve_axes(rate, FREQS);
    let mut jobs = Vec::new();
    for law in 1..=4u32 {
        for gain in [-18.0, -6.0, 6.0, 24.0] {
            for (freq, q) in [(700.0, 2.5), (3000.0, 6.0)] {
                jobs.push((law, gain, freq, q));
            }
        }
    }
    let misses: Vec<String> = std::thread::scope(|scope| {
        let handles: Vec<_> = jobs
            .iter()
            .map(|&(law, gain, freq, q)| {
                let freqs = &freqs;
                scope.spawn(move || {
                    let params = [("b1_on", 1.0), ("b1_type", 0.0), ("b1_freq_hz", freq), ("b1_gain_db", gain), ("b1_q", q), ("b1_qlaw", f64::from(law))];
                    let curves = loaded("eq", &params).curves(rate, 1, FREQS);
                    let mut m = running("eq", &params, rate);
                    let what = format!("bell qlaw {law} {gain} dB {freq} Hz q {q}");
                    compare(response(&curves[0]), freqs, |f| measured_db(m.as_mut(), f, rate), EQ_TOLERANCE_DB, &what).1
                })
            })
            .collect();
        handles.into_iter().flat_map(|h| h.join().unwrap()).collect()
    });
    assert!(misses.is_empty(), "{} misses, first: {:#?}", misses.len(), &misses[..misses.len().min(5)]);
}

#[test]
fn cut_curve_matches_the_running_module_at_three_rates() {
    let slopes = [0.0, 6.0, 12.0, 18.0, 24.0, 36.0, 48.0, 72.0, 96.0];
    let results: Vec<(u32, f64, Vec<String>)> = std::thread::scope(|scope| {
        let handles: Vec<_> = RATES
            .iter()
            .enumerate()
            .map(|(r, &rate)| {
                scope.spawn(move || {
                    let mut rng = Rng(0x00c0_7e11 + r as u64 * 7919);
                    let (freqs, _) = curve_axes(rate, FREQS);
                    let (mut worst, mut misses) = (0.0f64, Vec::new());
                    for _ in 0..SETTINGS {
                        let params = [
                            ("hp_hz", rng.log_uniform(10.0, 2000.0)),
                            ("hp_slope", rng.pick(&slopes)),
                            ("hp_type", rng.pick(&[0.0, 1.0])),
                            ("lp_hz", rng.log_uniform(1000.0, 22_000.0)),
                            ("lp_slope", rng.pick(&slopes)),
                            ("lp_type", rng.pick(&[0.0, 1.0])),
                        ];
                        let curves = loaded("cut", &params).curves(rate, 1, FREQS);
                        let mut m = running("cut", &params, rate);
                        let (w, found) = compare(response(&curves[0]), &freqs, |f| measured_db(m.as_mut(), f, rate), EQ_TOLERANCE_DB, &format!("cut {params:?}"));
                        worst = worst.max(w);
                        misses.extend(found);
                    }
                    (rate, worst, misses)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let mut failed = Vec::new();
    for (rate, worst, misses) in results {
        println!("cut at {rate} Hz: worst {worst:.4} dB");
        failed.extend(misses);
    }
    assert!(failed.is_empty(), "{} misses, first: {:#?}", failed.len(), &failed[..failed.len().min(5)]);
}

#[test]
fn filters_magnitude_db_matches_the_cascade_it_describes() {
    let mut failed = Vec::new();
    for rate in RATES {
        let fs = f64::from(rate);
        let (freqs, _) = curve_axes(rate, FREQS);
        for (slope, alignment) in [(6.0, Alignment::Butterworth), (18.0, Alignment::Butterworth), (48.0, Alignment::Butterworth), (12.0, Alignment::LinkwitzRiley), (36.0, Alignment::LinkwitzRiley)] {
            for high in [false, true] {
                let shape = filters::shape(slope, alignment);
                let corner = 1500.0;
                let g = filters::prewarp(corner, rate);
                let coefs = filters::coefs(&shape, g);
                let curve: Vec<f64> = freqs.iter().map(|&f| filters::magnitude_db(&shape, g, f, rate, high).max(-200.0)).collect();
                let measure = |f: f64| {
                    let mut state = filters::State::default();
                    let lead = (1.2 * fs) as usize;
                    let window = ((4.0 * fs / f).max(0.05 * fs)).round() as usize;
                    let out: Vec<f32> = (0..lead + window)
                        .map(|n| filters::tick(&shape, &coefs, &mut state, 0.1 * (2.0 * PI * f * n as f64 / fs).sin(), high) as f32)
                        .collect();
                    20.0 * (fitted_amplitude(&out[lead..], f, fs) / 0.1).log10()
                };
                let (_, misses) = compare(&curve, &freqs, measure, EQ_TOLERANCE_DB, &format!("{alignment:?} {slope} dB/oct high {high} at {rate}"));
                failed.extend(misses);
            }
        }
    }
    assert!(failed.is_empty(), "{} misses, first: {:#?}", failed.len(), &failed[..failed.len().min(5)]);
}

/// The output peak over the last 100 ms of a 1 kHz sine at level_db, in dB, after settle_samples + 0.5 s.
fn static_out_db(m: &mut dyn Module, level_db: f64, sample_rate: u32) -> f64 {
    let fs = f64::from(sample_rate);
    let amp = 10f64.powf(level_db / 20.0);
    let total = m.settle_samples() as usize + sample_rate as usize / 2 + sample_rate as usize / 10;
    let mut signal: Vec<f32> = (0..total).map(|n| (amp * (2.0 * PI * 1000.0 * n as f64 / fs).sin()) as f32).collect();
    let input_peak = signal[total - sample_rate as usize / 10..].iter().fold(0.0f32, |p, x| p.max(x.abs()));
    process_blocks(m, &mut signal);
    let out_peak = signal[total - sample_rate as usize / 10..].iter().fold(0.0f32, |p, x| p.max(x.abs()));
    level_db + 20.0 * (f64::from(out_peak) / f64::from(input_peak)).log10()
}

/// Checks a Static transfer curve against the running module at 9 levels from -60 to 0 dBFS.
fn check_static(type_id: &str, params: &[(&str, f64)], failed: &mut Vec<String>, worst: &mut f64) {
    let rate = 48_000;
    let (_, in_db) = curve_axes(rate, 161);
    let curves = loaded(type_id, params).curves(rate, 1, 161);
    let Curve::Transfer { label, out_db } = &curves[0] else { panic!("{type_id}: first curve is {:?}", curves[0]) };
    assert_eq!(label, "Static");
    for k in 0..9 {
        let level = -60.0 + 7.5 * f64::from(k);
        let at = in_db.iter().position(|x| (x - level).abs() < 1e-9).expect("level on the axis");
        let mut m = running(type_id, params, rate);
        let measured = static_out_db(m.as_mut(), level, rate);
        let wanted = out_db[at];
        if wanted >= -60.0 {
            let d = (wanted - measured).abs();
            *worst = worst.max(d);
            if d > STATIC_TOLERANCE_DB {
                failed.push(format!("{type_id} {params:?} at {level} dBFS: curve {wanted:.4}, measured {measured:.4}"));
            }
        } else if !(wanted < -55.0 && measured < -55.0) {
            failed.push(format!("{type_id} {params:?} at {level} dBFS: curve {wanted:.2}, measured {measured:.2} (both must be < -55)"));
        }
    }
}

#[test]
fn compressor_static_matches_the_running_module() {
    let (mut failed, mut worst) = (Vec::new(), 0.0f64);
    for ratio in [3.0, 100.0] {
        for mix in [100.0, 50.0] {
            let params = [
                ("threshold_db", -30.0),
                ("ratio", ratio),
                ("knee_db", 6.0),
                ("attack_ms", 1.0),
                ("release_ms", 120.0),
                ("hold_ms", 20.0),
                ("makeup_db", 3.0),
                ("range_db", 6.0),
                ("mix_pct", mix),
                ("detector", 0.0),
            ];
            check_static("compressor", &params, &mut failed, &mut worst);
        }
    }
    println!("compressor Static: worst {worst:.4} dB");
    assert!(failed.is_empty(), "{} misses, first: {:#?}", failed.len(), &failed[..failed.len().min(5)]);
}

#[test]
fn expander_static_matches_the_running_module() {
    let (mut failed, mut worst) = (Vec::new(), 0.0f64);
    for ratio in [2.0, 4.0] {
        for knee in [0.0, 6.0] {
            let params = [
                ("mode", 1.0),
                ("threshold_db", -30.0),
                ("ratio", ratio),
                ("knee_db", knee),
                ("range_db", 40.0),
                ("attack_ms", 1.0),
                ("hold_ms", 20.0),
                ("release_ms", 120.0),
            ];
            check_static("gate", &params, &mut failed, &mut worst);
        }
    }
    println!("expander Static: worst {worst:.4} dB");
    assert!(failed.is_empty(), "{} misses, first: {:#?}", failed.len(), &failed[..failed.len().min(5)]);
}

#[test]
fn curve_axes_span_the_documented_ranges() {
    for rate in RATES {
        let (freq, in_db) = curve_axes(rate, 512);
        assert_eq!((freq.len(), in_db.len()), (512, 512));
        assert_eq!(freq[0], 20.0);
        assert_eq!(freq[511], 20_000f64.min(0.45 * f64::from(rate)));
        assert_eq!((in_db[0], in_db[511]), (-80.0, 0.0));
        assert!(freq.windows(2).all(|w| w[1] > w[0]));
    }
}

#[test]
fn curves_serialize_to_the_dsp_ipc_shapes_and_descriptions_to_its_strings() {
    let curves = [
        Curve::Response { label: "Total".into(), db: vec![0.5] },
        Curve::Transfer { label: "Static".into(), out_db: vec![-1.0] },
        Curve::Marks { label: "Ceiling".into(), values: [("ceiling_db".to_string(), -1.0)].into() },
    ];
    let json: Vec<String> = curves.iter().map(|c| serde_json::to_string(c).unwrap()).collect();
    assert_eq!(json[0], r#"{"kind":"response","label":"Total","db":[0.5]}"#);
    assert_eq!(json[1], r#"{"kind":"transfer","label":"Static","out_db":[-1.0]}"#);
    assert_eq!(json[2], r#"{"kind":"marks","label":"Ceiling","values":{"ceiling_db":-1.0}}"#);
    let units: Vec<String> =
        [Unit::None, Unit::Db, Unit::Hz, Unit::Ms, Unit::Pct, Unit::Ratio, Unit::Q, Unit::DbPerOct].iter().map(|u| serde_json::to_string(u).unwrap()).collect();
    assert_eq!(units, [r#""""#, r#""dB""#, r#""Hz""#, r#""ms""#, r#""%""#, r#"":1""#, r#""Q""#, r#""dB/oct""#]);
    assert_eq!(serde_json::to_string(&Scale::Linear).unwrap(), r#""linear""#);
    assert_eq!(serde_json::to_string(&Scale::Log).unwrap(), r#""log""#);
}

#[test]
fn eq_curves_are_total_then_bands_then_placement_totals() {
    let params = [
        ("output_db", 1.5),
        ("b1_on", 1.0),
        ("b1_type", 0.0),
        ("b1_freq_hz", 1000.0),
        ("b1_gain_db", 6.0),
        ("b2_on", 1.0),
        ("b2_type", 3.0),
        ("b2_freq_hz", 300.0),
        ("b2_place", 1.0),
        ("b3_on", 0.0),
        ("b3_type", 1.0),
        ("b4_on", 1.0),
        ("b4_type", 5.0),
        ("b4_freq_hz", 8000.0),
        ("b4_slope", 24.0),
        ("b4_place", 3.0),
        ("b5_on", 1.0),
        ("b5_type", 8.0),
        ("b5_freq_hz", 2000.0),
        ("b5_place", 4.0),
        ("b6_on", 1.0),
        ("b6_type", 7.0),
        ("b6_freq_hz", 500.0),
        ("b6_gain_db", -4.0),
        ("b6_place", 2.0),
    ];
    let eq = loaded("eq", &params);
    let curves = eq.curves(48_000, 2, 64);
    assert_eq!(
        labels(&curves),
        ["Total", "Band 1", "Band 2", "Band 4", "Band 5", "Band 6", "Total Left", "Total Right", "Total Mid", "Total Side"]
    );
    assert!(curves.iter().all(|c| response(c).len() == 64));
    let at = |name: &str| response(curves.iter().find(|c| label(c) == name).unwrap());
    for i in 0..64 {
        let near = |a: f64, b: f64| assert!((a - b).abs() < 1e-9, "{a} vs {b} at {i}");
        near(at("Total")[i], at("Band 1")[i] + 1.5);
        near(at("Total Left")[i], at("Band 1")[i] + at("Band 2")[i] + 1.5);
        near(at("Total Right")[i], at("Band 1")[i] + at("Band 6")[i] + 1.5);
        near(at("Total Mid")[i], at("Band 1")[i] + at("Band 4")[i] + 1.5);
        near(at("Total Side")[i], at("Band 1")[i] + at("Band 5")[i] + 1.5);
    }
    // A gain of +6 dB bell at 1 kHz reads about +6 dB near 1 kHz; a 24 dB/oct high cut is 3 dB down at its corner.
    let (freq, _) = curve_axes(48_000, 64);
    let near_1k = (0..64).min_by(|&a, &b| (freq[a] - 1000.0).abs().total_cmp(&(freq[b] - 1000.0).abs())).unwrap();
    assert!((at("Band 1")[near_1k] - 6.0).abs() < 0.2);
    // On one channel left and mid bands filter it as stereo ones do, right and side bands do nothing: no placement total.
    let mono = eq.curves(48_000, 1, 64);
    assert_eq!(labels(&mono), ["Total", "Band 1", "Band 2", "Band 4", "Band 5", "Band 6"]);
    let total = response(&mono[0]);
    let band = |name: &str| response(mono.iter().find(|c| label(c) == name).unwrap()).to_vec();
    for i in 0..64 {
        let want = 1.5 + band("Band 1")[i] + band("Band 2")[i] + band("Band 4")[i];
        assert!((total[i] - want).abs() < 1e-9);
    }
}

#[test]
fn eq_with_every_band_off_is_one_flat_total_at_the_output_gain() {
    let curves = loaded("eq", &[("output_db", -3.0)]).curves(48_000, 2, 32);
    assert_eq!(labels(&curves), ["Total"]);
    assert!(response(&curves[0]).iter().all(|&d| (d + 3.0).abs() < 1e-12));
}

#[test]
fn cut_curve_is_flat_at_slope_zero_and_floored_at_minus_200() {
    let flat = loaded("cut", &[]).curves(48_000, 2, 32);
    assert_eq!(labels(&flat), ["Cut"]);
    assert!(response(&flat[0]).iter().all(|&d| d == 0.0));
    let steep = loaded("cut", &[("hp_hz", 2000.0), ("hp_slope", 96.0), ("lp_hz", 1000.0), ("lp_slope", 96.0)]).curves(48_000, 2, 64);
    let db = response(&steep[0]);
    assert!(db.iter().all(|d| d.is_finite() && *d >= -200.0));
    assert!(db.contains(&-200.0));
}

#[test]
fn compressor_and_gate_add_a_key_filter_curve_only_while_a_key_slope_is_on() {
    // The gate in expander mode shows a Static transfer; the compressor has no mode param.
    for (type_id, base) in [("compressor", vec![]), ("gate", vec![("mode", 1.0)])] {
        let plain = loaded(type_id, &base).curves(48_000, 2, 48);
        assert_eq!(labels(&plain), ["Static"], "{type_id}");
        let mut keyed_params = base.clone();
        keyed_params.extend([("sc_hp_slope", 24.0), ("sc_hp_hz", 200.0)]);
        let keyed = loaded(type_id, &keyed_params).curves(48_000, 2, 48);
        assert_eq!(labels(&keyed), ["Static", "Key filter"], "{type_id}");
        let db = response(&keyed[1]);
        assert_eq!(db.len(), 48);
        assert!(db[0] < -20.0 && db[47].abs() < 0.01, "{type_id}: {db:?}");
    }
}

#[test]
fn gate_and_ducker_give_level_marks_and_the_expander_a_transfer() {
    for mode in [0.0, 2.0] {
        let curves = loaded("gate", &[("mode", mode), ("threshold_db", -30.0), ("hysteresis_db", 4.0), ("range_db", 40.0)]).curves(48_000, 2, 16);
        let [Curve::Marks { label, values }] = curves.as_slice() else { panic!("{curves:?}") };
        assert_eq!(label, "Levels");
        assert_eq!(values["open_db"], -30.0);
        assert_eq!(values["close_db"], -34.0);
        assert_eq!(values["range_db"], 40.0);
    }
    let curves = loaded("gate", &[("mode", 1.0)]).curves(48_000, 2, 16);
    assert!(matches!(curves.as_slice(), [Curve::Transfer { label, out_db }] if label == "Static" && out_db.len() == 16));
}

#[test]
fn compressor_static_has_the_documented_shape() {
    let curves = loaded("compressor", &[("threshold_db", -20.0), ("ratio", 4.0), ("knee_db", 0.0), ("range_db", 60.0), ("makeup_db", 0.0)]).curves(48_000, 2, 81);
    let Curve::Transfer { out_db, .. } = &curves[0] else { panic!() };
    // in_db is -80..0 in 1 dB steps: below the threshold out = in, above it 3/4 of the overshoot is removed.
    assert!((out_db[20] - -60.0).abs() < 1e-9);
    assert!((out_db[80] - (-20.0 + 20.0 / 4.0)).abs() < 1e-6);
}

#[test]
fn limiter_marks_its_ceiling_and_trim_and_gain_have_no_curves() {
    let curves = loaded("limiter", &[("ceiling_db", -3.0)]).curves(48_000, 2, 16);
    let [Curve::Marks { label, values }] = curves.as_slice() else { panic!("{curves:?}") };
    assert_eq!(label, "Ceiling");
    assert_eq!(values["ceiling_db"], -3.0);
    assert_eq!(values.len(), 1);
    for type_id in ["trim", "gain"] {
        assert!(loaded(type_id, &[("gain_db", 3.0)]).curves(48_000, 2, 16).is_empty(), "{type_id}");
    }
}
