//! The compressor module through the Module trait (dsp/CONTRACT.md, Built-in modules: compressor).
use wl_dsp::fastmath;
use wl_dsp::filters::{Alignment, shape, warm_frames};
use wl_dsp::keyfilter::KEY_SLOPE_STEPS;
use wl_dsp::model::{ParamMap, ParamValue, StereoMode};
use wl_dsp::module::{ALL_STEREO_MODES, BlockIo, KeyInput, Module, ModuleMeter, ProcessConfig};
use wl_dsp::modules::compressor::Compressor;
use wl_dsp::modules::gate::Gate;
use wl_dsp::settle;
use wl_dsp::stereo::{FOCUS_STEPS, encode};

mod common;
use common::*;

fn make_ch(params: &[(&str, f64)], channels: usize) -> Compressor {
    prepared(Compressor::new(), channels, params)
}

fn make(params: &[(&str, f64)]) -> Compressor {
    make_ch(params, 1)
}

/// A stereo instance in this stereo mode.
fn make_in(stereo: StereoMode, params: &[(&str, f64)]) -> Compressor {
    prepared_in(Compressor::new(), 2, stereo, params)
}

/// The textbook static curve (Giannoulis, Massberg and Reiss): output level for an input level, all in dB.
fn curve(x: f32, t: f32, r: f32, w: f32) -> f32 {
    if 2.0 * (x - t) < -w {
        x
    } else if w > 0.0 && 2.0 * (x - t).abs() <= w {
        x + (1.0 / r - 1.0) * (x - t + w / 2.0).powi(2) / (2.0 * w)
    } else {
        t + (x - t) / r
    }
}

/// Seeded uniform noise in -amp..amp.
fn noise(seed: u32, frames: usize, amp: f32) -> Vec<f32> {
    let mut state = seed;
    (0..frames)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            amp * ((state >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0)
        })
        .collect()
}

/// Seeded noise that alternates between loud (0.9) and quiet (0.05) every 3000 samples.
fn bursts(seed: u32, frames: usize) -> Vec<f32> {
    noise(seed, frames, 1.0).iter().enumerate().map(|(n, v)| v * if (n / 3000) % 2 == 0 { 0.9 } else { 0.05 }).collect()
}

/// A sine at `rate`, computed in f64.
fn sine_at(amp: f32, hz: f64, rate: u32, start: usize, frames: usize) -> Vec<f32> {
    (start..start + frames).map(|n| amp * (2.0 * std::f64::consts::PI * hz * n as f64 / f64::from(rate)).sin() as f32).collect()
}

/// r(n), the output-to-input energy ratio in dB over the 480 samples ending at n (as in gate G9); returns the
/// largest |r(n + 48) - r(n)|.
fn worst_energy_step(out: &[f32], inp: &[f32]) -> f32 {
    let prefix = |x: &[f32]| {
        let mut acc = Vec::with_capacity(x.len() + 1);
        acc.push(0.0f64);
        for v in x {
            acc.push(acc.last().unwrap() + f64::from(*v) * f64::from(*v));
        }
        acc
    };
    let (po, pi) = (prefix(out), prefix(inp));
    let r: Vec<f64> = (480..=out.len()).map(|end| 10.0 * ((po[end] - po[end - 480]) / (pi[end] - pi[end - 480])).log10()).collect();
    r.windows(49).map(|w| (w[48] - w[0]).abs()).fold(0.0, f64::max) as f32
}

/// Energy of a signal in dB.
fn energy_db(x: &[f32]) -> f64 {
    10.0 * x.iter().map(|v| f64::from(*v) * f64::from(*v)).sum::<f64>().log10()
}

/// Mono, one frame per process call, returning the meter after each frame.
fn meters_per_sample(m: &mut Compressor, audio: &mut [f32], key: K) -> Vec<ModuleMeter> {
    (0..audio.len())
        .map(|i| {
            let key_input = match key {
                K::Own => KeyInput::Own,
                K::Ext(k) => KeyInput::External(&k[i..i + 1]),
                K::Lost => KeyInput::Lost,
            };
            m.process(&mut BlockIo { left: &mut audio[i..i + 1], right: None, key: key_input });
            m.meter()
        })
        .collect()
}

/// THD of harmonics 2..=10 in percent, from single-bin DFTs (the signal holds a whole number of periods).
fn thd_pct(x: &[f32], hz: f64, rate: f64) -> f64 {
    let bin = |k: f64| {
        let (mut re, mut im) = (0.0f64, 0.0f64);
        for (n, v) in x.iter().enumerate() {
            let phase = 2.0 * std::f64::consts::PI * k * hz * n as f64 / rate;
            re += f64::from(*v) * phase.cos();
            im += f64::from(*v) * phase.sin();
        }
        re * re + im * im
    };
    let harmonics: f64 = (2..=10).map(|k| bin(k as f64)).sum();
    100.0 * (harmonics / bin(1.0)).sqrt()
}

#[test]
fn describes_eighteen_parameters_the_clean_flavor_the_stereo_modes_and_no_latency() {
    let m = Compressor::new();
    let info: Vec<_> = m.params().iter().map(|p| (p.name, p.min, p.max, p.default)).collect();
    assert_eq!(
        info,
        [
            ("threshold_db", -60.0, 0.0, -18.0),
            ("ratio", 1.0, 100.0, 3.0),
            ("knee_db", 0.0, 24.0, 6.0),
            ("attack_ms", 0.1, 200.0, 10.0),
            ("release_ms", 5.0, 2000.0, 120.0),
            ("makeup_db", 0.0, 24.0, 0.0),
            ("range_db", 0.0, 60.0, 60.0),
            ("hold_ms", 0.0, 500.0, 0.0),
            ("detector", 0.0, 1.0, 0.0),
            ("rms_ms", 1.0, 100.0, 25.0),
            ("release_mode", 0.0, 1.0, 0.0),
            ("mix_pct", 0.0, 100.0, 100.0),
            ("sc_hp_hz", 20.0, 5000.0, 80.0),
            ("sc_hp_slope", 0.0, 48.0, 0.0),
            ("sc_lp_hz", 200.0, 20000.0, 12000.0),
            ("sc_lp_slope", 0.0, 48.0, 0.0),
            ("link_pct", 0.0, 100.0, 100.0),
            ("ms_focus", 0.0, 4.0, 0.0),
        ]
    );
    let d = Compressor::default();
    assert_eq!(d.flavors(), ["clean"]);
    assert_eq!(d.latency_samples(), 0);
    assert_eq!(d.type_version(), 1);
    assert_eq!(d.stereo_modes(), ALL_STEREO_MODES);
    for index in 0..18 {
        let want: &[f32] = match index {
            8 | 10 => &[0.0, 1.0],
            13 | 15 => &KEY_SLOPE_STEPS,
            17 => &FOCUS_STEPS,
            _ => &[],
        };
        assert_eq!(d.param_steps(index), want, "steps of param {index}");
    }
    let mut m = Compressor::new();
    m.set_param(1, 999.0);
    assert_eq!(m.param(1), 100.0, "clamped to the range");
    m.set_param(1, f32::INFINITY);
    assert_eq!(m.param(1), 100.0, "non-finite is ignored");
    for (index, value, want) in [(8, 0.5, 1.0), (8, 0.49, 0.0), (10, 0.5, 1.0), (13, 6.0, 12.0), (15, 36.0, 48.0), (17, 2.5, 3.0), (17, 9.0, 4.0)] {
        m.set_param(index, value);
        assert_eq!(m.param(index), want, "param {index} at {value} goes to its nearest step, a tie up");
    }
}

#[test]
fn legacy_defaults_are_bit_exact_with_the_old_compressor() {
    // P1: defaults, Linked, keys Own / External / Lost, noise with bursts, each old param moved once in its old range.
    let moves: [(usize, f32); 6] = [(0, -30.0), (1, 12.0), (2, 0.0), (3, 0.5), (4, 400.0), (5, 6.0)];
    let frames = 48_000;
    for channels in [1usize, 2] {
        for key_kind in 0..4 {
            let mut new = make_ch(&[], channels);
            let mut old = prepared(legacy::Compressor::new(), channels, &[]);
            let (left, right, key) = (bursts(21, frames), bursts(22, frames), bursts(23, frames));
            let (mut nl, mut nr, mut ol, mut or) = (left.clone(), right.clone(), left.clone(), right.clone());
            for (block, start) in (0..frames).step_by(480).enumerate() {
                if block % 12 == 6 && block / 12 < moves.len() {
                    let (index, value) = moves[block / 12];
                    new.set_param(index, value);
                    old.set_param(index, value);
                }
                let end = start + 480;
                let key_input = match (key_kind, block % 3) {
                    (0, _) | (3, 0) => KeyInput::Own,
                    (1, _) | (3, 1) => KeyInput::External(&key[start..end]),
                    _ => KeyInput::Lost,
                };
                let stereo = channels == 2;
                new.process(&mut BlockIo { left: &mut nl[start..end], right: stereo.then(|| &mut nr[start..end]), key: key_input });
                old.process(&mut BlockIo { left: &mut ol[start..end], right: stereo.then(|| &mut or[start..end]), key: key_input });
            }
            let bits = |x: &[f32]| x.iter().map(|v| v.to_bits()).collect::<Vec<_>>();
            assert!(bits(&nl) == bits(&ol), "{channels} channel(s), key kind {key_kind}: left differs");
            assert!(bits(&nr) == bits(&or), "{channels} channel(s), key kind {key_kind}: right differs");
        }
    }
}

#[test]
fn a_40_hz_sine_is_compressed_without_distortion_with_hold_or_rms() {
    // P2: 40 Hz at 0 dBFS for 2 s, threshold -12, ratio 4, knee 0, attack 1, release 20; THD of the last 0.5 s.
    let base = [("threshold_db", -12.0), ("ratio", 4.0), ("knee_db", 0.0), ("attack_ms", 1.0), ("release_ms", 20.0)];
    let mut results = Vec::new();
    for (what, extra) in [("hold 13", vec![("hold_ms", 13.0)]), ("rms 25", vec![("detector", 1.0), ("rms_ms", 25.0), ("hold_ms", 0.0)]), ("peak, no hold", vec![])] {
        let mut params = base.to_vec();
        params.extend(extra);
        let mut m = make(&params);
        let mut audio = sine_at(1.0, 40.0, SR, 0, 96_000);
        run(&mut m, &mut audio, K::Own);
        let thd = thd_pct(&audio[72_000..], 40.0, f64::from(SR));
        eprintln!("P2 {what}: THD {thd:.5}%");
        results.push((what, thd));
    }
    for (what, thd) in &results[..2] {
        assert!(*thd < 0.05, "{what}: THD {thd}%");
    }
}

#[test]
fn hold_keeps_the_reduction_for_hold_ms_then_releases() {
    // P3: DC key from -6 dBFS to silence, threshold -40, hold 20 ms. Release 5 ms (tau 240 samples), so the first
    // release sample already leaves the 0.01 dB band and the band measures the hold alone.
    let mut m = make(&[("threshold_db", -40.0), ("hold_ms", 20.0), ("release_ms", 5.0)]);
    let mut key = vec![lin(-6.0); 48_000];
    key.extend(vec![0.0f32; 30_000]);
    let g = {
        let mut audio = vec![0.25f32; key.len()];
        run(&mut m, &mut audio, K::Ext(&key));
        audio.iter().map(|y| -db(y / 0.25)).collect::<Vec<f32>>()
    };
    let held = g[47_999];
    assert!(held > 20.0, "reducing before the step: {held}");
    let tail = &g[48_000..];
    let held_for = tail.iter().position(|r| (r - held).abs() > 0.01).unwrap();
    assert!((held_for as i64 - 960).abs() <= 1, "held for {held_for} samples, want 960");
    let n90 = tail[held_for..].iter().position(|&r| r <= 0.1 * held).unwrap() + 1;
    assert!(n90 as f64 <= 2.31 * 240.0 + 2.0, "90% of the release after {n90} samples");
}

#[test]
fn rms_reads_a_sine_at_its_peak_level() {
    // P4: a 1 kHz sine at -10 dBFS peak reads -10.00 dB on the rms detector (sine-referenced).
    let mut m = make(&[("detector", 1.0), ("rms_ms", 25.0)]);
    let mut audio = sine_at(lin(-10.0), 1000.0, SR, 0, 48_000);
    run(&mut m, &mut audio, K::Own);
    m.meter();
    let mut audio = sine_at(lin(-10.0), 1000.0, SR, 48_000, 24_000);
    run(&mut m, &mut audio, K::Own);
    let level = db(m.meter().level);
    assert!((level + 10.0).abs() <= 0.05, "rms level {level} dB");
    // The static curve holds in rms mode on steady sines (the gain is read at a sine peak).
    for (t, r, w, makeup) in [(-18.0f32, 3.0f32, 6.0f32, 0.0f32), (-30.0, 8.0, 12.0, 6.0), (-12.0, 20.0, 0.0, 0.0)] {
        for level in (-48..=0).step_by(6) {
            let x = level as f32;
            let mut m = make(&[
                ("threshold_db", t as f64),
                ("ratio", r as f64),
                ("knee_db", w as f64),
                ("attack_ms", 1.0),
                ("release_ms", 5.0),
                ("makeup_db", makeup as f64),
                ("detector", 1.0),
            ]);
            let input = sine_at(lin(x), 1000.0, SR, 0, 24_000);
            let mut audio = input.clone();
            run(&mut m, &mut audio, K::Own);
            let peak = 24_000 - 48 + 12;
            let out_db = x + db(audio[peak] / input[peak]);
            let want = curve(x, t, r, w) + makeup;
            assert!((out_db - want).abs() < 0.1, "rms: t {t} r {r} w {w} makeup {makeup} at {x} dB: got {out_db}, want {want}");
        }
    }
}

#[test]
fn the_rms_sum_is_exact_and_returns_to_zero() {
    // P5: 60 s of white noise at -6 dBFS on the key, then silence; release 5 ms; N = 1200.
    let n = 1200;
    let mut m = make(&[("detector", 1.0), ("rms_ms", 25.0), ("release_ms", 5.0)]);
    let key = noise(31, 60 * SR as usize, 0.5);
    let mut audio = vec![0.25f32; key.len()];
    run(&mut m, &mut audio, K::Ext(&key));
    assert!(audio[key.len() - 1] < 0.24, "the noise was compressed");
    let silence = vec![0.0f32; n + 15 * 240 + 4800];
    let mut audio = vec![0.25f32; silence.len()];
    let meters = meters_per_sample(&mut m, &mut audio, K::Ext(&silence));
    let empty = fastmath::db_to_gain(-150.0);
    assert!(meters[n - 2].level > empty, "the window still holds noise one sample before N");
    assert!(meters[n - 1..].iter().all(|mt| mt.level == empty), "S is exactly 0 from N samples after the noise");
    assert!(audio[n + 15 * 240..].iter().all(|&y| y == 0.25), "the gain is exactly 1.0 within N + 15 x release and stays");
    // An rms_ms move on steady noise makes no click.
    let mut m = make(&[("detector", 1.0), ("rms_ms", 25.0)]);
    let input = noise(32, 4 * SR as usize, 0.5);
    let mut out = input.clone();
    for (block, chunk) in out.chunks_mut(4800).enumerate() {
        m.set_param(9, [25.0, 100.0, 1.0, 100.0, 25.0, 1.0][block % 6]);
        run(&mut m, chunk, K::Own);
    }
    let worst = worst_energy_step(&out[SR as usize..], &input[SR as usize..]);
    assert!(worst <= 1.7, "rms_ms moves: {worst} dB in 1 ms");
}

#[test]
fn the_rms_window_fills_in_exactly_n_samples() {
    // P6: a key step from silence to a -6 dBFS DC: the rms level reaches its final value at sample N and never falls.
    let n = 1200;
    let mut m = make(&[("detector", 1.0), ("rms_ms", 25.0)]);
    let mut key = vec![0.0f32; 1000];
    key.extend(vec![lin(-6.0); 3000]);
    let mut audio = vec![0.25f32; key.len()];
    let levels: Vec<f32> = meters_per_sample(&mut m, &mut audio, K::Ext(&key)).iter().map(|mt| mt.level).collect();
    let after = &levels[1000..];
    let last = *after.last().unwrap();
    assert!((db(last) - (-6.0 + 3.0103)).abs() < 0.01, "a DC reads 3.01 dB over its level on a sine-referenced rms: {}", db(last));
    let reached = after.iter().position(|&l| l == last).unwrap() + 1;
    assert!((reached as i64 - n as i64).abs() <= 1, "final value at sample {reached}, want {n}");
    assert!(after.windows(2).all(|w| w[1] >= w[0]), "never falls");
    assert!(after[reached..].iter().all(|&l| l == last), "stays");
}

/// Samples from the end of a burst until the reduction is under 1 dB (P7).
fn recovery(release_mode: f64, burst_ms: usize) -> usize {
    // Ratio 4 and a hard knee, as in the research model (dynamics/comp_model.py).
    let mut m = make(&[
        ("release_ms", 30.0),
        ("attack_ms", 1.0),
        ("threshold_db", -12.0),
        ("ratio", 4.0),
        ("knee_db", 0.0),
        ("release_mode", release_mode),
    ]);
    let burst = burst_ms * 48;
    let mut audio = sine_at(lin(-40.0), 1000.0, SR, 0, 24_000 + burst + 4 * SR as usize);
    for v in &mut audio[24_000..24_000 + burst] {
        *v /= lin(-40.0);
    }
    let meters = meters_per_sample(&mut m, &mut audio, K::Own);
    assert!(meters[24_000 + burst - 1].gr_now_db[0] > 3.0, "the burst compresses");
    meters[24_000 + burst..].iter().position(|mt| mt.gr_now_db[0] < 1.0).expect("recovers") + 1
}

#[test]
fn auto_release_is_fast_after_transients_and_slow_after_sustained_reduction() {
    // P7: release 30, attack 1, threshold -12, 1 kHz at -40 dBFS with bursts to 0 dBFS.
    let manual_5 = recovery(0.0, 5);
    let auto_5 = recovery(1.0, 5);
    let auto_1000 = recovery(1.0, 1000);
    eprintln!("P7 recovery (ms): manual 5 ms burst {:.1}, auto 5 ms burst {:.1}, auto 1 s burst {:.1}", manual_5 as f64 / 48.0, auto_5 as f64 / 48.0, auto_1000 as f64 / 48.0);
    assert!(auto_5 as f64 <= 1.2 * manual_5 as f64, "auto after 5 ms: {auto_5} samples, manual {manual_5}");
    assert!(auto_1000 >= 4 * auto_5, "auto after 1 s: {auto_1000} samples, after 5 ms {auto_5}");
}

#[test]
fn range_caps_the_reduction_and_ratio_100_is_infinity() {
    // P8: a DC key 30 dB over threshold.
    let mut m = make(&[("threshold_db", -30.0), ("ratio", 100.0), ("knee_db", 0.0), ("range_db", 60.0)]);
    let g = gains(&mut m, 1.0, 48_000, K::Own);
    assert!((db(g[47_999]) + 30.0).abs() <= 0.05, "ratio 100 holds the output at the threshold: {} dB", db(g[47_999]));
    let mut m = make(&[("threshold_db", -30.0), ("ratio", 100.0), ("knee_db", 0.0), ("range_db", 6.0)]);
    let g = gains(&mut m, 1.0, 48_000, K::Own);
    assert!((-db(g[47_999]) - 6.0).abs() <= 0.05, "range 6 caps the reduction: {} dB", -db(g[47_999]));
}

#[test]
fn the_key_filter_shapes_the_detector() {
    // P9: a sine on the corner reads 3.01 dB under the unfiltered sine, every slope, HP and LP, 44.1 and 48 kHz.
    let level_of = |rate: u32, params: &[(&str, f64)], hz: f64| {
        let mut m = Compressor::new();
        m.prepare(&ProcessConfig { sample_rate: rate, max_block: 1024, channels: 1, stereo: StereoMode::Linked }).unwrap();
        load(&mut m, params);
        let mut audio = sine_at(0.5, hz, rate, 0, rate as usize);
        run(&mut m, &mut audio, K::Own);
        m.meter();
        let mut audio = sine_at(0.5, hz, rate, rate as usize, rate as usize / 2);
        run(&mut m, &mut audio, K::Own);
        db(m.meter().level)
    };
    for rate in [44_100u32, 48_000] {
        for slope in [12.0, 24.0, 48.0] {
            for (side, hz) in [("sc_hp", 100.0), ("sc_hp", 1000.0), ("sc_lp", 1000.0), ("sc_lp", 9973.0)] {
                let (hz_name, slope_name) = (format!("{side}_hz"), format!("{side}_slope"));
                let plain = level_of(rate, &[], hz);
                let filtered = level_of(rate, &[(&hz_name, hz), (&slope_name, slope)], hz);
                let drop = plain - filtered;
                assert!((drop - 3.0103).abs() <= 0.1, "{rate} Hz rate, {side} {hz} Hz at {slope} dB/oct: {drop} dB");
            }
        }
    }
    // HP 500 Hz 24 dB/oct, threshold -20: 60 Hz is not compressed, 8 kHz gets the full curve.
    let key = [("sc_hp_hz", 500.0), ("sc_hp_slope", 24.0), ("threshold_db", -20.0)];
    let reduction = |params: &[(&str, f64)], hz: f64| {
        let mut m = make(params);
        let input = sine_at(1.0, hz, SR, 0, SR as usize);
        let mut audio = input.clone();
        run(&mut m, &mut audio, K::Own);
        energy_db(&input[24_000..]) - energy_db(&audio[24_000..])
    };
    assert!(reduction(&key, 60.0) < 0.1, "60 Hz under the key filter: {} dB", reduction(&key, 60.0));
    let full = reduction(&[("threshold_db", -20.0)], 8000.0);
    let got = reduction(&key, 8000.0);
    assert!(full > 10.0 && (got - full).abs() < 0.1, "8 kHz: {got} dB with the filter, {full} without");
}

#[test]
fn mix_blends_dry_and_compressed() {
    // P10: mix 0 with any makeup is the input bit-exact; mix 50 at 10 dB reduction gives 0.5 + 0.5 x 0.31623.
    for makeup in [0.0, 12.0, 24.0] {
        let mut m = make(&[("mix_pct", 0.0), ("makeup_db", makeup), ("threshold_db", -40.0)]);
        let input = bursts(41, 24_000);
        let key = bursts(42, 24_000);
        for k in [K::Own, K::Ext(&key), K::Lost] {
            let mut audio = input.clone();
            run(&mut m, &mut audio, k);
            assert!(audio.iter().zip(&input).all(|(a, b)| a.to_bits() == b.to_bits()), "mix 0, makeup {makeup}: not the input");
        }
    }
    let mut m = make(&[("mix_pct", 50.0), ("threshold_db", -20.0), ("ratio", 2.0), ("knee_db", 0.0)]);
    let key = vec![1.0f32; 48_000];
    let mut audio = vec![0.25f32; 48_000];
    run(&mut m, &mut audio, K::Ext(&key));
    let gain = audio[47_999] / 0.25;
    assert!((gain - (0.5 + 0.5 * 0.316_23)).abs() <= 1e-4, "mix 50 gain {gain}");
}

/// Stereo, own key, through a stereo compressor; returns (left, right).
fn stereo_out(m: &mut Compressor, left: &[f32], right: &[f32], key: K) -> (Vec<f32>, Vec<f32>) {
    let (mut l, mut r) = (left.to_vec(), right.to_vec());
    run_stereo(m, &mut l, &mut r, key);
    (l, r)
}

const BUSY: [(&str, f64); 5] = [("threshold_db", -24.0), ("ratio", 6.0), ("attack_ms", 2.0), ("release_ms", 30.0), ("knee_db", 3.0)];

#[test]
fn dual_mono_with_link_0_equals_two_mono_compressors_bit_exact() {
    let (left, right) = (bursts(51, 48_000), bursts(52, 48_000));
    let mut params = BUSY.to_vec();
    params.extend([("link_pct", 0.0), ("makeup_db", 3.0)]);
    let (l, r) = stereo_out(&mut make_in(StereoMode::DualMono, &params), &left, &right, K::Own);
    let (mut ml, mut mr) = (left.clone(), right.clone());
    run(&mut make(&params), &mut ml, K::Own);
    run(&mut make(&params), &mut mr, K::Own);
    let bits = |x: &[f32]| x.iter().map(|v| v.to_bits()).collect::<Vec<_>>();
    assert!(bits(&l) == bits(&ml) && bits(&r) == bits(&mr));
}

#[test]
fn mid_side_with_link_0_equals_two_mono_compressors_on_mid_and_side() {
    let (left, right) = (bursts(53, 48_000), noise(54, 48_000, 0.3));
    let mut params = BUSY.to_vec();
    params.push(("link_pct", 0.0));
    let (l, r) = stereo_out(&mut make_in(StereoMode::MidSide, &params), &left, &right, K::Own);
    let (mut mid, mut side): (Vec<f32>, Vec<f32>) = left.iter().zip(&right).map(|(a, b)| encode(*a, *b)).unzip();
    run(&mut make(&params), &mut mid, K::Own);
    run(&mut make(&params), &mut side, K::Own);
    for i in 0..left.len() {
        let bound = 2e-7 * left[i].abs().max(right[i].abs());
        assert!((l[i] - (mid[i] + side[i])).abs() <= bound, "L at {i}");
        assert!((r[i] - (mid[i] - side[i])).abs() <= bound, "R at {i}");
    }
}

#[test]
fn the_link_blends_the_two_reductions_in_db() {
    // DC L -6 dBFS, R -26 / -46 dBFS, threshold -30, ratio 4, knee 0, attack 0.1, release 120, dual mono.
    for (r_db, want) in [(-26.0f32, [3.0f32, 6.75, 10.5, 14.25, 18.0]), (-46.0, [0.0, 4.5, 9.0, 13.5, 18.0])] {
        for (i, link) in [0.0, 25.0, 50.0, 75.0, 100.0].into_iter().enumerate() {
            let mut m = make_in(
                StereoMode::DualMono,
                &[("threshold_db", -30.0), ("ratio", 4.0), ("knee_db", 0.0), ("attack_ms", 0.1), ("release_ms", 120.0), ("link_pct", link)],
            );
            let (l, r) = stereo_out(&mut m, &vec![lin(-6.0); 48_000], &vec![lin(r_db); 48_000], K::Own);
            let (gl, gr) = (-db(l[47_999] / lin(-6.0)), -db(r[47_999] / lin(r_db)));
            assert!((gr - want[i]).abs() <= 0.05, "R {r_db} dB at link {link}: {gr} dB, want {}", want[i]);
            assert!((gl - 18.0).abs() <= 0.05, "L at link {link}: {gl} dB");
        }
    }
}

#[test]
fn dual_mono_with_link_100_equals_linked_bit_exact() {
    let (left, right) = (bursts(55, 48_000), bursts(56, 48_000));
    let (l, r) = stereo_out(&mut make_in(StereoMode::DualMono, &BUSY), &left, &right, K::Own);
    let (ll, lr) = stereo_out(&mut make_in(StereoMode::Linked, &BUSY), &left, &right, K::Own);
    let bits = |x: &[f32]| x.iter().map(|v| v.to_bits()).collect::<Vec<_>>();
    assert!(bits(&l) == bits(&ll) && bits(&r) == bits(&lr));
}

#[test]
fn linked_rms_keeps_one_ring_per_channel_and_equals_dual_mono_link_100() {
    // Decorrelated noise at equal levels, rms detector: Linked reads the larger of the two channel rms values, not the
    // rms of the per-sample maximum, so it agrees with DualMono link 100 within 0.05 dB and with mono within 0.1 dB.
    let params = [("detector", 1.0), ("rms_ms", 25.0), ("threshold_db", -30.0), ("ratio", 2.0), ("knee_db", 0.0), ("attack_ms", 10.0), ("release_ms", 120.0)];
    let frames = 3 * SR as usize;
    let (left, right) = (noise(101, frames, 0.5), noise(102, frames, 0.5));
    let tail = SR as usize..frames;
    let reduction = |out: &[f32], inp: &[f32]| energy_db(&inp[tail.clone()]) - energy_db(&out[tail.clone()]);
    let (ll, _) = stereo_out(&mut make_in(StereoMode::Linked, &params), &left, &right, K::Own);
    let mut dual_params = params.to_vec();
    dual_params.push(("link_pct", 100.0));
    let (dl, _) = stereo_out(&mut make_in(StereoMode::DualMono, &dual_params), &left, &right, K::Own);
    let mut mono = left.clone();
    run(&mut make(&params), &mut mono, K::Own);
    let (linked, dual, mono) = (reduction(&ll, &left), reduction(&dl, &left), reduction(&mono, &left));
    assert!((linked - dual).abs() <= 0.05, "Linked {linked:.3} dB vs DualMono link 100 {dual:.3} dB");
    assert!((linked - mono).abs() <= 0.1 && (dual - mono).abs() <= 0.1, "Linked {linked:.3}, DualMono {dual:.3}, mono {mono:.3} dB");
}

#[test]
fn a_link_move_glides_without_a_step() {
    // link 0 -> 100 with attack 10: R goes from 0 to 18 dB; no per-sample change over 0.05 dB; 90% by 20 ms + 2.31 x attack.
    let mut m = make_in(
        StereoMode::DualMono,
        &[("threshold_db", -30.0), ("ratio", 4.0), ("knee_db", 0.0), ("attack_ms", 10.0), ("release_ms", 120.0), ("link_pct", 0.0)],
    );
    stereo_out(&mut m, &vec![lin(-6.0); 48_000], &vec![lin(-46.0); 48_000], K::Own);
    m.set_param(16, 100.0);
    let (_, r) = stereo_out(&mut m, &vec![lin(-6.0); 9600], &vec![lin(-46.0); 9600], K::Own);
    let red: Vec<f32> = std::iter::once(0.0).chain(r.iter().map(|y| -db(y / lin(-46.0)))).collect();
    let worst = red.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
    assert!(worst <= 0.05, "largest per-sample change of R {worst} dB");
    let by = (960.0 + 2.31 * 480.0 + 2.0) as usize;
    assert!(red[by] >= 0.9 * 18.0, "R at 20 ms + 2.31 x attack: {} dB", red[by]);
    assert!((red[9600] - 18.0).abs() <= 0.05, "R settles at 18 dB: {}", red[9600]);
}

#[test]
fn focus_mid_reduces_mid_only() {
    // External DC key at 0 dBFS, threshold -20, ratio 4, decorrelated -20 dBFS noise: M -15.0 dB, S unchanged.
    let mut m = make_in(StereoMode::MidSide, &[("threshold_db", -20.0), ("ratio", 4.0), ("ms_focus", 1.0)]);
    let key = vec![1.0f32; 96_000];
    let (left, right) = (noise(61, 96_000, 0.1), noise(62, 96_000, 0.1));
    let (l, r) = stereo_out(&mut m, &left, &right, K::Ext(&key));
    let split = |a: &[f32], b: &[f32]| -> (Vec<f32>, Vec<f32>) { a.iter().zip(b).map(|(x, y)| encode(*x, *y)).unzip() };
    let (mi, si) = split(&left[48_000..], &right[48_000..]);
    let (mo, so) = split(&l[48_000..], &r[48_000..]);
    let (dm, ds) = (energy_db(&mo) - energy_db(&mi), energy_db(&so) - energy_db(&si));
    assert!(ds.abs() <= 0.01, "S changed by {ds} dB");
    assert!((dm + 15.0).abs() <= 0.1, "M changed by {dm} dB");
}

#[test]
fn pure_side_passes_under_focus_mid() {
    let mut m = make_in(StereoMode::MidSide, &[("threshold_db", -40.0), ("ratio", 8.0), ("ms_focus", 1.0)]);
    let key = vec![1.0f32; 48_000];
    let side = noise(63, 48_000, 0.9);
    let anti: Vec<f32> = side.iter().map(|v| -v).collect();
    let (l, r) = stereo_out(&mut m, &side, &anti, K::Ext(&key));
    for i in 0..side.len() {
        let bound = 2e-7 * side[i].abs();
        assert!((l[i] - side[i]).abs() <= bound && (r[i] - anti[i]).abs() <= bound, "sample {i}: {} {}", l[i], r[i]);
    }
}

#[test]
fn mid_to_side_triggers_on_mid_and_reduces_side() {
    // Pure M at -6 dBFS (above threshold -20, ratio 4, knee 0) plus S noise 20 dB lower.
    let mut m = make_in(StereoMode::MidSide, &[("threshold_db", -20.0), ("ratio", 4.0), ("knee_db", 0.0), ("ms_focus", 3.0)]);
    let s = noise(64, 96_000, 0.05);
    let left: Vec<f32> = s.iter().map(|v| 0.5 + v).collect();
    let right: Vec<f32> = s.iter().map(|v| 0.5 - v).collect();
    let (l, r) = stereo_out(&mut m, &left, &right, K::Own);
    for i in 0..left.len() {
        let (mi, _) = encode(left[i], right[i]);
        let (mo, _) = encode(l[i], r[i]);
        assert!((mo - mi).abs() <= 2e-7 * left[i].abs().max(right[i].abs()), "M at {i}: {mo} vs {mi}");
    }
    let side_of = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(x, y)| encode(*x, *y).1).collect::<Vec<f32>>();
    let change = energy_db(&side_of(&l[48_000..], &r[48_000..])) - energy_db(&side_of(&left[48_000..], &right[48_000..]));
    let want = -(20.0 * 0.5f64.log10() + 20.0) * 0.75;
    assert!((change - want).abs() <= 0.05, "S changed by {change} dB, want {want}");
}

#[test]
fn mid_side_both_with_an_external_key_equals_linked_in_value() {
    let (left, right, key) = (bursts(65, 48_000), bursts(66, 48_000), bursts(67, 48_000));
    for link in [0.0, 40.0, 100.0] {
        let mut params = BUSY.to_vec();
        params.push(("link_pct", link));
        let (l, r) = stereo_out(&mut make_in(StereoMode::MidSide, &params), &left, &right, K::Ext(&key));
        let (ll, lr) = stereo_out(&mut make_in(StereoMode::Linked, &params), &left, &right, K::Ext(&key));
        assert!(l == ll && r == lr, "link {link}");
    }
}

#[test]
fn mid_side_never_raises_a_peak_whatever_the_focus_and_link() {
    // 10 s of uniform stereo noise at 0 dBFS, makeup 0, mix 100, random focus and link per block.
    let mut m = make_in(StereoMode::MidSide, &[("threshold_db", -30.0), ("ratio", 8.0), ("attack_ms", 1.0), ("release_ms", 30.0)]);
    let (left, right) = (noise(71, 10 * SR as usize, 1.0), noise(72, 10 * SR as usize, 1.0));
    let (mut l, mut r) = (left.clone(), right.clone());
    let mut seed = 99u32;
    for (lb, rb) in l.chunks_mut(480).zip(r.chunks_mut(480)) {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        m.set_param(17, (seed >> 29) as f32 % 5.0);
        m.set_param(16, (seed >> 8) as f32 / (1u32 << 24) as f32 * 100.0);
        run_stereo(&mut m, lb, rb, K::Own);
    }
    let limit = 1.0 + 2f32.powi(-22);
    for i in 0..left.len() {
        let peak_in = left[i].abs().max(right[i].abs());
        assert!(l[i].abs().max(r[i].abs()) <= peak_in * limit, "sample {i}: {} {} from {} {}", l[i], r[i], left[i], right[i]);
    }
}

#[test]
fn mono_ignores_link() {
    // P12
    let input = bursts(73, 48_000);
    let mut a = input.clone();
    let mut b = input.clone();
    run(&mut make(&[("link_pct", 0.0), ("threshold_db", -30.0)]), &mut a, K::Own);
    run(&mut make(&[("link_pct", 100.0), ("threshold_db", -30.0)]), &mut b, K::Own);
    assert!(a.iter().zip(&b).all(|(x, y)| x.to_bits() == y.to_bits()));
}

#[test]
fn new_params_move_without_a_click_and_without_allocating() {
    // P13: each new param end to end on a full-scale 1 kHz sine at the default settings (about 10 dB of reduction).
    let moves: [(usize, f32, f32); 12] = [
        (1, 100.0, 1.0),
        (6, 0.0, 60.0),
        (7, 500.0, 0.0),
        (8, 1.0, 0.0),
        (9, 100.0, 1.0),
        (10, 1.0, 0.0),
        (11, 0.0, 100.0),
        (13, 48.0, 0.0),
        (15, 48.0, 0.0),
        (12, 5000.0, 20.0),
        (14, 200.0, 20_000.0),
        (16, 0.0, 100.0),
    ];
    let mut m = make(&[("sc_hp_slope", 0.0)]);
    let mut warm = sine_at(1.0, 1000.0, SR, 0, SR as usize);
    run(&mut m, &mut warm, K::Own);
    let mut start = SR as usize;
    for (index, to, back) in moves {
        let default = m.param(index);
        if index == 12 {
            m.set_param(13, 24.0);
        }
        if index == 14 {
            m.set_param(15, 24.0);
        }
        let input = sine_at(1.0, 1000.0, SR, start, 3 * 14_400);
        let mut out = input.clone();
        let ops = heap_ops_during(|| {
            for (i, chunk) in out.chunks_mut(14_400).enumerate() {
                m.set_param(index, [to, back, default][i]);
                for block in chunk.chunks_mut(480) {
                    m.process(&mut BlockIo { left: block, right: None, key: KeyInput::Own });
                }
            }
        });
        assert_eq!(ops, 0, "param {index}: heap operations");
        let worst = worst_energy_step(&out, &input);
        assert!(worst <= 1.7, "param {index} to {to} and back to {back}: {worst} dB in 1 ms");
        start += input.len();
    }
}

#[test]
fn an_ms_focus_step_never_steps_on_left_or_right() {
    // Mid/side on full-scale stereo noise at 20 dB reduction (DC key 0 dBFS, threshold -40, ratio 2, knee 0).
    let params = [("threshold_db", -40.0), ("ratio", 2.0), ("knee_db", 0.0)];
    for from in 0..5 {
        for to in 0..5 {
            if from == to {
                continue;
            }
            let mut p = params.to_vec();
            p.push(("ms_focus", f64::from(from)));
            let mut m = make_in(StereoMode::MidSide, &p);
            let (left, right) = (noise(81 + from, 48_000, 1.0), noise(91 + to, 48_000, 1.0));
            let key = vec![1.0f32; 48_000];
            let (warm_l, warm_r) = stereo_out(&mut m, &left[..24_000], &right[..24_000], K::Ext(&key[..24_000]));
            m.set_param(17, to as f32);
            let (l, r) = stereo_out(&mut m, &left[24_000..], &right[24_000..], K::Ext(&key[24_000..]));
            let (out_l, out_r) = ([&warm_l[12_000..], &l[..]].concat(), [&warm_r[12_000..], &r[..]].concat());
            let (worst_l, worst_r) = (worst_energy_step(&out_l, &left[12_000..]), worst_energy_step(&out_r, &right[12_000..]));
            assert!(worst_l <= 1.7 && worst_r <= 1.7, "focus {from} -> {to}: L {worst_l} dB, R {worst_r} dB in 1 ms");
        }
    }
}

#[test]
fn meter_reports_the_applied_reduction() {
    // P14: a DC key at 10 dB reduction (threshold -20, ratio 2, knee 0).
    let mut m = make(&[("threshold_db", -20.0), ("ratio", 2.0), ("knee_db", 0.0)]);
    assert_eq!(m.meter().components, 0, "nothing processed yet");
    let mut audio = vec![0.25f32; 48_000];
    run(&mut m, &mut audio, K::Ext(&vec![1.0f32; 48_000]));
    let meter = m.meter();
    assert_eq!(meter.components, 1);
    assert!((meter.gr_now_db[0] - 10.0).abs() <= 0.05 && meter.state[0] == 2, "{meter:?}");
    assert!((db(meter.level) - 0.0).abs() <= 0.01, "key level {}", db(meter.level));
    // A burst to 20 dB, then back to 10 dB for 2 s: that span shows the burst; the next span covers only itself.
    let mut key = vec![10.0f32; 2400];
    key.extend(vec![1.0f32; 96_000]);
    let mut audio = vec![0.25f32; key.len()];
    run(&mut m, &mut audio, K::Ext(&key));
    let meter = m.meter();
    assert!(meter.gr_max_db[0] > 19.0, "{meter:?}");
    let mut audio = vec![0.25f32; 24_000];
    run(&mut m, &mut audio, K::Ext(&vec![1.0f32; 24_000]));
    let meter = m.meter();
    assert!((meter.gr_max_db[0] - 10.0).abs() <= 0.05, "{meter:?}");
    assert_eq!((meter.gr_max_db[1], meter.gr_now_db[1], meter.state[1], meter.events), (0.0, 0.0, 0, 0));
    // A non-Linked stereo instance reports two components.
    let mut m = make_in(StereoMode::MidSide, &[("ms_focus", 1.0)]);
    stereo_out(&mut m, &noise(1, 4800, 1.0), &noise(2, 4800, 1.0), K::Own);
    assert_eq!(m.meter().components, 2);
}

#[test]
fn process_allocates_nothing_on_any_key_or_bad_input() {
    // Every stereo mode, focus and detector, every key kind, set_param and reset.
    let key = vec![0.3f32; 512];
    let mut a = vec![0.5f32; 512];
    let mut b = vec![0.25f32; 512];
    let mut nan = vec![f32::NAN; 512];
    let mut mono = make(&[]);
    let mut stereos: Vec<Compressor> = ALL_STEREO_MODES.iter().map(|&mode| make_in(mode, &[])).collect();
    let ops = heap_ops_during(|| {
        for round in 0..40 {
            let focus = (round % 5) as f32;
            let detector = (round / 5 % 2) as f32;
            for m in stereos.iter_mut().chain(std::iter::once(&mut mono)) {
                m.set_param(17, focus);
                m.set_param(8, detector);
                m.set_param(10, (round % 2) as f32);
            }
            let mut io = BlockIo { left: &mut a, right: None, key: KeyInput::Own };
            mono.process(&mut io);
            let mut io = BlockIo { left: &mut nan, right: None, key: KeyInput::External(&key) };
            mono.process(&mut io);
            for m in stereos.iter_mut() {
                for key_input in [KeyInput::Own, KeyInput::External(&key), KeyInput::Lost] {
                    let mut io = BlockIo { left: &mut a, right: Some(&mut b), key: key_input };
                    m.process(&mut io);
                }
                let mut io = BlockIo { left: &mut nan, right: Some(&mut b), key: KeyInput::Own };
                m.process(&mut io);
                let _ = m.meter();
            }
            mono.set_param(round % 18, 1.0);
            mono.reset();
            let _ = (mono.param(0), mono.latency_samples(), mono.meter());
        }
    });
    assert_eq!(ops, 0, "heap operations inside audio calls");
}


#[test]
fn load_state_refuses_unknown_names_and_non_numbers_and_changes_nothing() {
    let mut m = Compressor::new();
    let mut bad = ParamMap::new();
    bad.insert("ratio".to_string(), ParamValue::Number(8.0));
    bad.insert("nope".to_string(), ParamValue::Number(1.0));
    assert!(m.load_state(&bad).is_err());
    assert_eq!(m.param(1), 3.0);
    let mut bad = ParamMap::new();
    bad.insert("ratio".to_string(), ParamValue::Number(f64::INFINITY));
    assert!(m.load_state(&bad).is_err());
    let mut bad = ParamMap::new();
    bad.insert("ratio".to_string(), ParamValue::Text("x".to_string()));
    assert!(m.load_state(&bad).is_err());
    assert_eq!(m.param(1), 3.0);
    load(&mut m, &[("ratio", 8.0)]);
    assert_eq!(m.save_state().get("ratio"), Some(&ParamValue::Number(8.0)));
}

#[test]
fn static_curve_with_soft_knee_and_makeup_matches_the_formula() {
    // (threshold, ratio, knee, makeup); a constant level makes the detector exact
    for (t, r, w, makeup) in [(-18.0f32, 3.0f32, 6.0f32, 0.0f32), (-30.0, 8.0, 12.0, 6.0), (-12.0, 20.0, 0.0, 0.0), (-24.0, 1.0, 6.0, 3.0)] {
        for level in -60..=0 {
            let x = level as f32;
            let mut m = make(&[
                ("threshold_db", t as f64),
                ("ratio", r as f64),
                ("knee_db", w as f64),
                ("attack_ms", 1.0),
                ("release_ms", 5.0),
                ("makeup_db", makeup as f64),
            ]);
            let g = gains(&mut m, lin(x), 24_000, K::Own);
            let out_db = x + db(g[23_999]);
            let want = curve(x, t, r, w) + makeup;
            assert!((out_db - want).abs() < 0.1, "t {t} r {r} w {w} makeup {makeup} at {x} dB: got {out_db}, want {want}");
        }
    }
}

#[test]
fn attack_and_release_reach_90_percent_within_2_31_time_constants_plus_2_samples() {
    // A DC key step on Own; threshold -18, ratio 20, hard knee: a 0.5 key (-6.02 dB) settles at 11.4 dB of reduction.
    // Measured in dB of reduction, at 48 kHz, from the first sample of the step (which already moves).
    let level = 0.5f32;
    let target = (20.0 * level.log10() + 18.0) * (1.0 - 1.0 / 20.0);
    for attack in [0.1f64, 1.0, 10.0, 50.0, 200.0] {
        let tau = attack * SR as f64 / 1000.0;
        for phase in [0usize, 7, 15] {
            let mut m = make(&[("threshold_db", -18.0), ("ratio", 20.0), ("knee_db", 0.0), ("attack_ms", attack), ("release_ms", 2000.0)]);
            gains(&mut m, 1e-4, 4800 + phase, K::Own);
            let g = gains(&mut m, level, 10 + (12.0 * tau) as usize, K::Own);
            assert!(g[0] < 1.0, "attack {attack} ms phase {phase}: the first sample of the step already moves");
            let n90 = g.iter().position(|&x| -db(x) >= 0.9 * target).expect("reaches 90%") + 1;
            assert!(n90 as f64 <= 2.31 * tau + 2.0, "attack {attack} ms phase {phase}: 90% after {n90} samples");
            if attack >= 10.0 {
                assert!(n90 as f64 >= 2.25 * tau, "attack {attack} ms phase {phase}: not faster than the constant, {n90}");
            }
        }
    }
    for release in [0.1f64, 1.0, 5.0, 10.0, 50.0, 120.0, 200.0, 500.0, 2000.0] {
        let tau = release.max(5.0) * SR as f64 / 1000.0;
        for phase in [0usize, 7, 15] {
            let mut m = make(&[("threshold_db", -18.0), ("ratio", 20.0), ("knee_db", 0.0), ("attack_ms", 0.1), ("release_ms", release)]);
            let settled = *gains(&mut m, level, 24_000 + phase, K::Own).last().unwrap();
            let g = gains(&mut m, 1e-4, 10 + (12.0 * tau) as usize, K::Own);
            assert!(g[0] > settled, "release {release} ms phase {phase}: the first sample of the step already moves");
            let n90 = g.iter().position(|&x| -db(x) <= 0.1 * target).expect("falls 90%") + 1;
            assert!(n90 as f64 <= 2.31 * tau + 2.0, "release {release} ms phase {phase}: 90% after {n90} samples");
            if release >= 10.0 {
                assert!(n90 as f64 >= 2.25 * tau, "release {release} ms phase {phase}: not faster than the constant, {n90}");
            }
        }
    }
}

#[test]
fn an_external_key_decides_not_the_audio() {
    let params = [("threshold_db", -18.0), ("ratio", 4.0), ("knee_db", 0.0), ("attack_ms", 1.0), ("release_ms", 5.0)];
    let mut m = make(&params);
    let key = vec![0.5f32; 24_000];
    let mut audio = vec![0.02f32; 24_000];
    run(&mut m, &mut audio, K::Ext(&key));
    let want = curve(20.0 * 0.5f32.log10(), -18.0, 4.0, 0.0) - 20.0 * 0.5f32.log10();
    assert!((db(audio[23_999] / 0.02) - want).abs() < 0.1, "quiet audio is reduced by what the loud key calls for: {}", db(audio[23_999] / 0.02));
    let mut m = make(&params);
    let key = vec![1e-4f32; 24_000];
    let mut audio = vec![0.5f32; 24_000];
    run(&mut m, &mut audio, K::Ext(&key));
    assert_eq!(audio[23_999], 0.5, "loud audio, quiet key: not reduced");
}

#[test]
fn a_lost_key_eases_to_unity_at_the_release_rate_with_no_step() {
    let mut m = make(&[("threshold_db", -18.0), ("ratio", 20.0), ("knee_db", 0.0), ("attack_ms", 0.1), ("release_ms", 120.0)]);
    let g = gains(&mut m, 0.5, 48_000, K::Own);
    let start = -db(g[47_999]);
    assert!(start > 11.0);
    let g = gains(&mut m, 0.5, 100_000, K::Lost);
    let tau = 5760;
    assert!((-db(g[tau]) - start * (-1.0f32).exp()).abs() < 0.4, "one release time constant: {} dB from {start}", -db(g[tau]));
    assert!(g.windows(2).all(|w| w[1] >= w[0] - 1e-6), "rises without going back (to within float rounding)");
    let worst = g.windows(2).map(|w| w[1] - w[0]).fold(0.0f32, f32::max);
    assert!(worst < 0.002, "largest step in gain was {worst}");
    assert_eq!(g[99_999], 1.0, "ends at exactly unity");
}

#[test]
fn parameter_moves_on_a_sine_make_no_click() {
    // threshold, ratio and knee move on a loud sine while it is compressed
    let mut m = make(&[("attack_ms", 1.0), ("release_ms", 50.0)]);
    let mut out = Vec::new();
    let mut quietest = f32::MAX;
    for block in 0..400usize {
        let hi = block % 2 == 0;
        m.set_param(0, if hi { -60.0 } else { 0.0 });
        m.set_param(1, if hi { 20.0 } else { 1.0 });
        m.set_param(2, if hi { 0.0 } else { 24.0 });
        let mut audio = sine(0.5, 1000.0, block * 128, 128);
        run(&mut m, &mut audio, K::Own);
        if block > 100 {
            quietest = quietest.min(audio.iter().fold(0.0f32, |a, x| a.max(x.abs())));
        }
        out.extend(audio);
    }
    assert!(quietest < 0.49, "the compressor really moved (quietest block peak {quietest})");
    // the sine alone steps 0.5 * 0.1306 = 0.065 per sample at most
    assert!(max_step(&out) < 0.095, "largest step between samples was {}", max_step(&out));
    // makeup 0 to 24 dB on a small sine: no step, lands on the new level
    let mut m = make(&[("threshold_db", 0.0)]);
    let mut out = sine(0.05, 1000.0, 0, 4800);
    run(&mut m, &mut out, K::Own);
    m.set_param(5, 24.0);
    let mut moved = sine(0.05, 1000.0, 4800, 4800);
    run(&mut m, &mut moved, K::Own);
    assert!(max_step(&moved) < 0.11, "largest step with makeup moving was {}", max_step(&moved));
    let peak = moved[3000..].iter().fold(0.0f32, |a, x| a.max(x.abs()));
    assert!((peak / 0.05 - lin(24.0)).abs() < 0.05 * lin(24.0), "peak {peak}");
}

#[test]
fn block_size_does_not_change_the_output() {
    let mut seed = 12345u32;
    let noise: Vec<f32> = (0..20_000)
        .map(|n| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let v = (seed >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0;
            v * if (n / 3000) % 2 == 0 { 0.9 } else { 0.05 }
        })
        .collect();
    let params = [("threshold_db", -24.0), ("ratio", 6.0), ("attack_ms", 2.0), ("release_ms", 30.0), ("makeup_db", 3.0)];
    let mut whole = make(&params);
    let mut a = noise.clone();
    run(&mut whole, &mut a, K::Own);
    let mut chunked = make(&params);
    let mut b = noise.clone();
    let mut start = 0;
    for size in [7usize, 1, 33, 16, 100, 15].iter().cycle() {
        if start >= b.len() {
            break;
        }
        let end = (start + size).min(b.len());
        let mut io = BlockIo { left: &mut b[start..end], right: None, key: KeyInput::Own };
        chunked.process(&mut io);
        start = end;
    }
    assert_eq!(a, b);
}

#[test]
fn bad_input_recovers_to_finite_output_and_the_compressor_still_works() {
    for key in [0, 1] {
        let mut m = make(&[("threshold_db", -18.0), ("ratio", 4.0), ("attack_ms", 1.0), ("release_ms", 5.0)]);
        let mut bad = vec![0.5f32; 256];
        bad[3] = f32::NAN;
        bad[100] = f32::INFINITY;
        bad[101] = f32::NEG_INFINITY;
        let bad_key = bad.clone();
        if key == 0 {
            run(&mut m, &mut bad, K::Own);
        } else {
            run(&mut m, &mut bad, K::Ext(&bad_key));
        }
        let g = gains(&mut m, 0.5, 24_000, K::Own);
        assert!(g.iter().all(|x| x.is_finite() && *x > 0.0 && *x <= 1.0), "finite after bad input (key {key})");
        let want = curve(20.0 * 0.5f32.log10(), -18.0, 4.0, 6.0) - 20.0 * 0.5f32.log10();
        assert!((db(g[23_999]) - want).abs() < 0.1, "still compresses to the curve (key {key})");
        m.reset();
        let g = gains(&mut m, 0.5, 24_000, K::Own);
        assert!((db(g[23_999]) - want).abs() < 0.1);
    }
}

#[test]
fn stereo_is_linked_on_the_louder_side_and_mono_matches() {
    let params = [("threshold_db", -18.0), ("ratio", 4.0), ("knee_db", 0.0), ("attack_ms", 1.0), ("release_ms", 5.0)];
    let mut m = make_ch(&params, 2);
    let mut left = vec![0.02f32; 24_000];
    let mut right = vec![0.5f32; 24_000];
    let mut io = BlockIo { left: &mut left, right: Some(&mut right), key: KeyInput::Own };
    m.process(&mut io);
    let (gl, gr) = (left[23_999] / 0.02, right[23_999] / 0.5);
    assert!((gl - gr).abs() < 1e-6, "one gain for both sides: {gl} {gr}");
    let want = curve(20.0 * 0.5f32.log10(), -18.0, 4.0, 0.0) - 20.0 * 0.5f32.log10();
    assert!((db(gr) - want).abs() < 0.1, "reduced by what the louder side calls for");
    let mut mono = make(&params);
    let g = gains(&mut mono, 0.5, 24_000, K::Own);
    assert!((g[23_999] - gr).abs() < 1e-6);
}

#[test]
fn a_ratio_move_spreads_its_gain_change_evenly_over_20_ms() {
    // dsp/CONTRACT.md compressor: threshold -40, knee 0, attack 0.1 ms, release 120, makeup 0, DC key at -6 dBFS
    // settled at ratio 1, then ratio 20. |r(n + 48) - r(n)| <= 1.7 dB for every n, and r within 0.1 dB of 32.3 by 25 ms.
    let mut m = make(&[("threshold_db", -40.0), ("knee_db", 0.0), ("attack_ms", 0.1), ("release_ms", 120.0), ("makeup_db", 0.0), ("ratio", 1.0)]);
    let level = lin(-6.0);
    let settled = gains(&mut m, level, 24_000, K::Own);
    assert_eq!(settled[23_999], 1.0, "no reduction at ratio 1");
    m.set_param(1, 20.0);
    let g = gains(&mut m, level, 4800, K::Own);
    let r: Vec<f32> = std::iter::once(0.0).chain(g.iter().map(|&x| -db(x))).collect();
    let worst = r.windows(49).map(|w| (w[48] - w[0]).abs()).fold(0.0f32, f32::max);
    assert!(worst <= 1.7, "{worst} dB of change in one millisecond");
    assert!(r[1200..].iter().all(|x| (x - 32.3).abs() <= 0.1), "settled by 25 ms: r(1200) = {}", r[1200]);
}

#[test]
fn a_threshold_move_advances_every_sample_with_no_segment_steps() {
    // Threshold moves linearly in dB every sample: 34 dB over 960 samples is 0.034 dB per sample (0.54 per 16).
    let mut m = make(&[("threshold_db", 0.0), ("knee_db", 0.0), ("attack_ms", 0.1), ("release_ms", 120.0), ("ratio", 20.0)]);
    let level = lin(-6.0);
    let settled = gains(&mut m, level, 24_000, K::Own);
    assert_eq!(settled[23_999], 1.0, "below threshold: no reduction");
    m.set_param(0, -40.0);
    let g = gains(&mut m, level, 4800, K::Own);
    let r: Vec<f32> = std::iter::once(0.0).chain(g.iter().map(|&x| -db(x))).collect();
    let worst = r.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
    assert!(worst <= 0.1, "largest change in one sample was {worst} dB");
    assert!((r[4800] - 32.3).abs() <= 0.1, "lands at {}", r[4800]);
}

#[test]
fn compressor_settle_values() {
    // S2: frames(reducer_ms(a, r, range_db) + (rms ? rms_ms : 0) + hold_ms + key_ring + (auto ? AUTO_RELEASE_MS : 0)).
    let at = |params: &[(&str, f64)]| make(params).settle_samples();
    let base = [("attack_ms", 30.0), ("release_ms", 120.0)];
    assert_eq!(at(&base), 14_254, "attack 30, release 120");
    assert_eq!(at(&[base[0], base[1], ("detector", 1.0), ("rms_ms", 25.0)]), 15_454, "plus rms 25 ms");
    assert_eq!(at(&[base[0], base[1], ("hold_ms", 20.0)]), 15_214, "plus hold 20 ms");
    assert_eq!(at(&[base[0], base[1], ("release_mode", 1.0)]), 34_054, "plus auto release");
    assert_eq!(at(&[]), 5_982, "defaults");
    // rms_ms counts only with the rms detector.
    assert_eq!(at(&[base[0], base[1], ("rms_ms", 25.0)]), 14_254, "peak detector ignores rms_ms");
    // The key ring of both sides, from the sidechain slopes and corners.
    let ring = |slope: f32, hz: f64| settle::ring_ms(&shape(slope, Alignment::Butterworth), hz, SR);
    let want = settle::frames(settle::reducer_ms(10.0, 120.0, 60.0) + ring(24.0, 80.0), SR);
    assert_eq!(at(&[("sc_hp_slope", 24.0)]), want, "sc_hp 80 Hz 24 dB/oct");
    let want = settle::frames(settle::reducer_ms(10.0, 120.0, 60.0) + ring(48.0, 300.0) + ring(12.0, 2000.0), SR);
    assert_eq!(
        at(&[("sc_hp_slope", 48.0), ("sc_hp_hz", 300.0), ("sc_lp_slope", 12.0), ("sc_lp_hz", 2000.0)]),
        want,
        "both key sides"
    );
    // Targets, not smoother positions: a set_param counts at once.
    let mut m = make(&[]);
    m.set_param(3, 30.0);
    m.set_param(10, 1.0);
    assert_eq!(m.settle_samples(), 34_054, "set_param targets");
}

/// The settings of the adoption tests: a busy curve with hold, makeup, link and both key sides on.
const ADOPT: [(&str, f64); 10] = [
    ("threshold_db", -24.0),
    ("ratio", 6.0),
    ("attack_ms", 2.0),
    ("release_ms", 30.0),
    ("knee_db", 3.0),
    ("hold_ms", 20.0),
    ("makeup_db", 3.0),
    ("link_pct", 50.0),
    ("sc_hp_slope", 24.0),
    ("sc_lp_slope", 12.0),
];

/// Runs frames start..end of the shared signals through m (stereo when m has two channels) and returns the output.
fn run_span(m: &mut Compressor, channels: usize, sig: &[Vec<f32>; 3], key: usize, start: usize, end: usize) -> Vec<f32> {
    let (mut l, mut r) = (sig[0][start..end].to_vec(), sig[1][start..end].to_vec());
    let k = match key {
        0 => K::Own,
        1 => K::Ext(&sig[2][start..end]),
        _ => K::Lost,
    };
    if channels == 2 {
        run_stereo(m, &mut l, &mut r, k);
        l.extend(r);
    } else {
        run(m, &mut l, k);
    }
    l
}

fn bits(x: &[f32]) -> Vec<u32> {
    x.iter().map(|v| v.to_bits()).collect()
}

/// Every layout of the adoption tests: mono, then a stereo instance in each stereo mode.
fn layouts() -> Vec<(usize, StereoMode)> {
    std::iter::once((1, StereoMode::Linked)).chain(ALL_STEREO_MODES.iter().map(|&mode| (2, mode))).collect()
}

fn make_layout(channels: usize, stereo: StereoMode, params: &[(&str, f64)]) -> Compressor {
    prepared_in(Compressor::new(), channels, stereo, params)
}

/// b's next second (output and meter) equals a fresh instance with b's settings: b is as before a refused adopt.
fn assert_unchanged(b: &mut Compressor, fresh: &mut Compressor, channels: usize, sig: &[Vec<f32>; 3], what: &str) {
    let _ = (b.meter(), fresh.meter());
    let out_b = run_span(b, channels, sig, 0, 2 * SR as usize, 3 * SR as usize);
    let out_f = run_span(fresh, channels, sig, 0, 2 * SR as usize, 3 * SR as usize);
    assert!(bits(&out_b) == bits(&out_f), "{what}: b changed");
    assert_eq!(b.meter(), fresh.meter(), "{what}: meter");
}

fn signals() -> [Vec<f32>; 3] {
    let frames = 4 * SR as usize;
    [bursts(71, frames), bursts(72, frames), bursts(73, frames)]
}

#[test]
fn compressor_adopt_bit_exact() {
    // A1: every layout x key Own, External, Lost x detector peak, rms x release manual, auto.
    let sig = signals();
    let (two, three) = (2 * SR as usize, 3 * SR as usize);
    for (channels, stereo) in layouts() {
        for key in 0..3 {
            for detector in [0.0, 1.0] {
                for release_mode in [0.0, 1.0] {
                    let mut params = ADOPT.to_vec();
                    params.extend([("detector", detector), ("release_mode", release_mode)]);
                    let what = format!("{channels} ch {stereo:?} key {key} detector {detector} release_mode {release_mode}");
                    let mut a = make_layout(channels, stereo, &params);
                    run_span(&mut a, channels, &sig, key, 0, two);
                    let mut b = make_layout(channels, stereo, &params);
                    assert!(b.adopt_state(&a), "{what}: adopt refused");
                    // Both meter spans start together.
                    let _ = (a.meter(), b.meter());
                    let out_a = run_span(&mut a, channels, &sig, key, two, three);
                    let out_b = run_span(&mut b, channels, &sig, key, two, three);
                    assert!(bits(&out_a) == bits(&out_b), "{what}: output differs");
                    assert_eq!(a.meter(), b.meter(), "{what}: meter after 1 s");
                }
            }
        }
    }
}

#[test]
fn compressor_adopt_across_release_modes_starts_from_the_running_reduction() {
    // Old: auto under heavy reduction, then manual released to 0 dB on a quiet tone (its dual reducer keeps a stale
    // reduction). New: auto. The adopted output stays within 0.1 dB of a fresh compressor's right after the adopt and
    // through the fade.
    let params = [("threshold_db", -30.0), ("ratio", 10.0), ("attack_ms", 1.0), ("release_ms", 50.0), ("release_mode", 1.0)];
    let second = SR as usize;
    let mut a = make(&params);
    let mut loud = sine(0.5, 1000.0, 0, second);
    run(&mut a, &mut loud, K::Own);
    a.set_param(10, 0.0);
    let mut quiet = sine(0.01, 1000.0, second, 2 * second);
    run(&mut a, &mut quiet, K::Own);
    let mut b = make(&params);
    let mut fresh = make(&params);
    assert!(b.adopt_state(&a), "adopt refused");
    let mut out_b = sine(0.01, 1000.0, 3 * second, 4 * second);
    let mut out_f = out_b.clone();
    run(&mut b, &mut out_b, K::Own);
    run(&mut fresh, &mut out_f, K::Own);
    let peak = |x: &[f32]| x.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    for (w, (wb, wf)) in out_b.chunks(480).zip(out_f.chunks(480)).enumerate() {
        let diff = db(peak(wb) / peak(wf));
        assert!(diff.abs() <= 0.1, "window at {} ms: adopted vs fresh {diff:.2} dB", w * 10);
    }
}

#[test]
fn compressor_adopt_other_type_refused() {
    // A2: from a gate, and from a compressor whose rms rings have another size (prepared at 44.1 kHz).
    let sig = signals();
    let mut gate = prepared(Gate::new(), 1, &[]);
    let mut audio = sig[0][..SR as usize].to_vec();
    run(&mut gate, &mut audio, K::Own);
    let mut b = make(&ADOPT);
    assert!(!b.adopt_state(&gate), "adopt from a gate");
    assert_unchanged(&mut b, &mut make(&ADOPT), 1, &sig, "after a gate");
    let mut other = Compressor::new();
    other.prepare(&ProcessConfig { sample_rate: 44_100, max_block: 1024, channels: 1, stereo: StereoMode::Linked }).unwrap();
    load(&mut other, &ADOPT);
    let mut audio = sig[0][..SR as usize].to_vec();
    run(&mut other, &mut audio, K::Own);
    let mut b = make(&ADOPT);
    assert!(!b.adopt_state(&other), "adopt across rms ring sizes");
    assert_unchanged(&mut b, &mut make(&ADOPT), 1, &sig, "after 44.1 kHz");
}

/// An instance a that ran 2 s of the shared signal with the adoption settings, sc_hp_slope 12.
fn ran_two_seconds(sig: &[Vec<f32>; 3]) -> Compressor {
    let mut a = fresh_with(&[("sc_hp_slope", 12.0)]);
    run_span(&mut a, 2, sig, 0, 0, 2 * SR as usize);
    a
}

/// A fresh DualMono instance with the adoption settings and these on top.
fn fresh_with(extra: &[(&str, f64)]) -> Compressor {
    let mut params = ADOPT.to_vec();
    params.extend_from_slice(extra);
    make_layout(2, StereoMode::DualMono, &params)
}

fn fresh_twelve() -> Compressor {
    fresh_with(&[("sc_hp_slope", 12.0)])
}

#[test]
fn compressor_adopt_refused_during_key_filter_change() {
    // A3: from with a slope change stored but not started, in its warm start and in its crossfade; b (with from's new
    // settings) refuses each and stays as it was. Once from's change has ended the same adopt is accepted.
    let sig = signals();
    let start = 2 * SR as usize;
    let warm = warm_frames(&shape(24.0, Alignment::Butterworth), 80.0, SR) as usize;
    let to_24 = [("sc_hp_slope", 24.0)];
    for (what, frames) in [("stored", 0usize), ("warm start", 16), ("crossfade", warm + 100)] {
        let mut a = ran_two_seconds(&sig);
        a.set_param(13, 24.0);
        if frames > 0 {
            run_span(&mut a, 2, &sig, 0, start, start + frames);
        }
        let mut b = fresh_with(&to_24);
        assert!(!b.adopt_state(&a), "{what}: adopt accepted");
        assert_unchanged(&mut b, &mut fresh_with(&to_24), 2, &sig, what);
        run_span(&mut a, 2, &sig, 0, start + frames, start + frames + SR as usize);
        assert!(fresh_with(&to_24).adopt_state(&a), "{what}: adopt refused after the change ended");
    }
    let a = ran_two_seconds(&sig);
    let mut b = fresh_twelve();
    b.set_param(15, 24.0);
    assert!(!b.adopt_state(&a), "b with a stored change: adopt accepted");
    let mut fresh = fresh_twelve();
    fresh.set_param(15, 24.0);
    assert_unchanged(&mut b, &mut fresh, 2, &sig, "b with a stored change");
}

#[test]
fn compressor_adopt_refused_while_key_corner_moves() {
    // A3: from's high-pass or low-pass corner set less than one ramp before; b has from's new corner. Accepted once the
    // corner has arrived.
    let sig = signals();
    let start = 2 * SR as usize;
    for (index, name, hz, frames) in
        [(12usize, "sc_hp_hz", 300.0f32, 0usize), (12, "sc_hp_hz", 300.0, 480), (14, "sc_lp_hz", 3_000.0, 0), (14, "sc_lp_hz", 3_000.0, 480)]
    {
        let mut a = ran_two_seconds(&sig);
        a.set_param(index, hz);
        if frames > 0 {
            run_span(&mut a, 2, &sig, 0, start, start + frames);
        }
        let what = format!("{name} to {hz} then {frames} frames");
        let new = [("sc_hp_slope", 12.0), (name, f64::from(hz))];
        let mut b = fresh_with(&new);
        assert!(!b.adopt_state(&a), "{what}: adopt accepted");
        assert_unchanged(&mut b, &mut fresh_with(&new), 2, &sig, &what);
        run_span(&mut a, 2, &sig, 0, start + frames, start + frames + SR as usize);
        assert!(fresh_with(&new).adopt_state(&a), "{what}: adopt refused after the corner arrived");
    }
}

#[test]
fn compressor_adopt_allocation_free() {
    // A4: an accepted and a refused adopt make no heap operation.
    let sig = signals();
    let a = ran_two_seconds(&sig);
    let mut b = fresh_twelve();
    let mut moving = ran_two_seconds(&sig);
    moving.set_param(12, 300.0);
    let gate = prepared(Gate::new(), 1, &[]);
    let mut c = fresh_twelve();
    let mut ok = [false; 3];
    let ops = heap_ops_during(|| {
        ok = [b.adopt_state(&a), c.adopt_state(&moving), c.adopt_state(&gate)];
    });
    assert_eq!(ok, [true, false, false]);
    assert_eq!(ops, 0, "heap operations inside adopt_state");
}

/// A copy of the compressor as it was before the 2026-11-24 SOTA pass (six parameters), for P1.
mod legacy {
    use wl_dsp::error::DspError;
    use wl_dsp::fastmath::gain_to_db;
    use wl_dsp::gain_reduction::GainReduction;
    use wl_dsp::model::ParamMap;
    use wl_dsp::module::{BlockIo, KeyInput, Module, ParamInfo, ProcessConfig, parse_state};
    use wl_dsp::smooth::{GAIN_SEGMENT, SmoothKind, Smoother};

    /// KeyInput::level as it was: the louder channel of the module's own audio, the external key's sample, or silence
    /// when the key is lost; a sample that is not finite counts as silence.
    fn key_level(key: &KeyInput, i: usize, left: &[f32], right: Option<&[f32]>) -> f32 {
        let magnitude = |x: f32| if x.is_finite() { x.abs() } else { 0.0 };
        match key {
            KeyInput::Own => magnitude(left[i]).max(right.and_then(|r| r.get(i)).map_or(0.0, |s| magnitude(*s))),
            KeyInput::External(k) => k.get(i).map_or(0.0, |s| magnitude(*s)),
            KeyInput::Lost => 0.0,
        }
    }

    /// smooth::db_to_gain (crate-private there).
    fn db_to_gain(db: f32) -> f32 {
        10f32.powf(db / 20.0)
    }

    const NAME: &str = "compressor";
    /// Threshold, ratio, knee and makeup move over this long, so a parameter change never steps the gain.
    const RAMP_MS: f32 = 20.0;
    const THRESHOLD: usize = 0;
    const RATIO: usize = 1;
    const KNEE: usize = 2;
    const ATTACK: usize = 3;
    const RELEASE: usize = 4;
    const MAKEUP: usize = 5;
    const PARAMS: [ParamInfo; 6] = [
        ParamInfo { name: "threshold_db", min: -60.0, max: 0.0, default: -18.0 },
        ParamInfo { name: "ratio", min: 1.0, max: 20.0, default: 3.0 },
        ParamInfo { name: "knee_db", min: 0.0, max: 24.0, default: 6.0 },
        ParamInfo { name: "attack_ms", min: 0.1, max: 200.0, default: 10.0 },
        ParamInfo { name: "release_ms", min: 5.0, max: 2000.0, default: 120.0 },
        ParamInfo { name: "makeup_db", min: 0.0, max: 24.0, default: 0.0 },
    ];
    const FLAVORS: [&str; 1] = ["clean"];

    /// The slope of the static curve above the knee: dB of reduction per dB over threshold.
    fn slope_of(ratio: f32) -> f32 {
        1.0 - 1.0 / ratio
    }

    /// The standard quadratic soft knee (Giannoulis, Massberg and Reiss): dB of reduction for an input level in dB.
    /// The reduction is linear in the slope s = 1 - 1/ratio, which is why the slope is what moves.
    fn reduction_db(level_db: f32, threshold_db: f32, slope: f32, knee_db: f32) -> f32 {
        let over = level_db - threshold_db;
        if 2.0 * over < -knee_db {
            0.0
        } else if knee_db > 0.0 && 2.0 * over.abs() <= knee_db {
            let into_knee = over + knee_db / 2.0;
            slope * into_knee * into_knee / (2.0 * knee_db)
        } else {
            slope * over
        }
    }

    /// Clean feed-forward VCA-style compressor. Every sample the wanted reduction comes from that sample's key level
    /// through fastmath; GainReduction moves the gain. Threshold and knee (linear in dB) and the slope (linear in
    /// s = 1 - 1/ratio) advance every sample; makeup is a smoothed gain that follows the GAIN_SEGMENT rule.
    pub struct Compressor {
        values: [f32; 6],
        threshold: Smoother,
        slope: Smoother,
        knee: Smoother,
        makeup: Smoother,
        reducer: GainReduction,
        /// Samples into the running makeup segment.
        pos: usize,
        /// Makeup gain now, the dB it was converted from, its per-sample step, and where the segment ends.
        makeup_gain: f32,
        makeup_db: f32,
        makeup_step: f32,
        end_gain: f32,
        end_db: f32,
    }

    impl Compressor {
        pub fn new() -> Self {
            let values = PARAMS.map(|info| info.default);
            let mut compressor = Self {
                values,
                threshold: Smoother::new(SmoothKind::Linear, PARAMS[THRESHOLD].default),
                slope: Smoother::new(SmoothKind::Linear, slope_of(PARAMS[RATIO].default)),
                knee: Smoother::new(SmoothKind::Linear, PARAMS[KNEE].default),
                makeup: Smoother::new(SmoothKind::Linear, PARAMS[MAKEUP].default),
                reducer: GainReduction::new(),
                pos: 0,
                makeup_gain: 1.0,
                makeup_db: 0.0,
                makeup_step: 0.0,
                end_gain: 1.0,
                end_db: 0.0,
            };
            compressor.apply_times();
            compressor.reset();
            compressor
        }

        fn apply_times(&mut self) {
            self.reducer.set_times(self.values[ATTACK], self.values[RELEASE]);
        }

        /// After a snap or reset: no running segment, makeup sits exactly at its smoother's level.
        fn restart_at_current(&mut self) {
            self.pos = 0;
            self.makeup_db = self.makeup.current();
            self.makeup_gain = db_to_gain(self.makeup_db);
            self.makeup_step = 0.0;
            self.end_gain = self.makeup_gain;
            self.end_db = self.makeup_db;
        }

        /// Start of a makeup segment: where makeup ends.
        fn start_segment(&mut self) {
            self.end_db = self.makeup.advance_segment();
            if self.end_db != self.makeup_db {
                self.end_gain = db_to_gain(self.end_db);
                self.makeup_step = (self.end_gain - self.makeup_gain) / GAIN_SEGMENT as f32;
            } else {
                self.end_gain = self.makeup_gain;
                self.makeup_step = 0.0;
            }
        }

        fn store(&mut self, index: usize, value: f32, snap: bool) {
            let value = value.clamp(PARAMS[index].min, PARAMS[index].max);
            self.values[index] = value;
            let (smoother, target) = match index {
                THRESHOLD => (&mut self.threshold, value),
                RATIO => (&mut self.slope, slope_of(value)),
                KNEE => (&mut self.knee, value),
                MAKEUP => (&mut self.makeup, value),
                _ => {
                    self.apply_times();
                    return;
                }
            };
            // A new target restarts the 20 ms move from the current value (Smoother::set_target).
            if snap {
                smoother.snap(target);
            } else {
                smoother.set_target(target);
            }
        }
    }

    impl Module for Compressor {
        fn prepare(&mut self, config: &ProcessConfig) -> Result<(), DspError> {
            config.check(NAME)?;
            for smoother in [&mut self.threshold, &mut self.slope, &mut self.knee, &mut self.makeup] {
                smoother.prepare(config.sample_rate, RAMP_MS);
            }
            self.reducer.prepare(config.sample_rate);
            self.apply_times();
            self.reset();
            Ok(())
        }

        fn latency_samples(&self) -> u32 {
            0
        }

        fn reset(&mut self) {
            for smoother in [&mut self.threshold, &mut self.slope, &mut self.knee, &mut self.makeup] {
                smoother.snap(smoother.target());
            }
            self.reducer.reset();
            self.restart_at_current();
        }

        fn params(&self) -> &'static [ParamInfo] {
            &PARAMS
        }

        fn set_param(&mut self, index: usize, value: f32) {
            if index < PARAMS.len() && value.is_finite() {
                self.store(index, value, false);
            }
        }

        fn param(&self, index: usize) -> f32 {
            self.values.get(index).copied().unwrap_or(0.0)
        }

        fn process(&mut self, io: &mut BlockIo<'_>) {
            let key = io.key;
            let lost = matches!(key, KeyInput::Lost);
            let frames = io.left.len();
            let mut right = io.right.as_deref_mut();
            for i in 0..frames {
                if self.pos == 0 {
                    self.start_segment();
                }
                let threshold = self.threshold.next();
                let slope = self.slope.next();
                let knee = self.knee.next();
                let level = key_level(&key, i, io.left, right.as_deref());
                let wanted_db = if lost { 0.0 } else { reduction_db(gain_to_db(level), threshold, slope, knee) };
                let reduction_gain = self.reducer.next(wanted_db, lost);
                if self.pos == GAIN_SEGMENT - 1 {
                    self.makeup_gain = self.end_gain;
                    self.makeup_db = self.end_db;
                } else {
                    self.makeup_gain += self.makeup_step;
                }
                let gain = reduction_gain * self.makeup_gain;
                self.pos = (self.pos + 1) % GAIN_SEGMENT;
                io.left[i] *= gain;
                if let Some(sample) = right.as_deref_mut().and_then(|r| r.get_mut(i)) {
                    *sample *= gain;
                }
            }
        }

        fn load_state(&mut self, state: &ParamMap) -> Result<(), DspError> {
            let values = parse_state(NAME, &PARAMS, state)?;
            for (index, value) in values.into_iter().enumerate() {
                if let Some(value) = value {
                    self.store(index, value, true);
                }
            }
            self.restart_at_current();
            Ok(())
        }

        fn flavors(&self) -> &'static [&'static str] {
            &FLAVORS
        }
    }
}
