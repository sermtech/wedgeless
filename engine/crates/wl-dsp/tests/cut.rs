//! The cut module (low-cut and high-cut) through the Module trait (dsp/CONTRACT.md, Phase 2 modules, cut).
use wl_dsp::error::DspError;
use wl_dsp::model::{ParamMap, ParamValue};
use wl_dsp::filters::{Alignment, State, coefs, prewarp, shape, tick};
use wl_dsp::module::{BlockIo, KeyInput, Module, ProcessConfig};
use wl_dsp::modules::cut::Cut;
use std::f64::consts::PI;

mod common;
use common::{heap_ops_during, max_step as worst_step, state};

const SR: u32 = 48_000;
const SLOPES: [f32; 8] = [6.0, 12.0, 18.0, 24.0, 36.0, 48.0, 72.0, 96.0];
const HP_HZ: usize = 0;
const HP_SLOPE: usize = 1;
const LP_HZ: usize = 2;
const LP_SLOPE: usize = 3;
const HP_TYPE: usize = 4;
const LP_TYPE: usize = 5;
/// 100 ms warm-up and 10 ms crossfade at 48 kHz.
const WARM: usize = 4800;
const FADE: usize = 480;

fn make_at(sample_rate: u32, channels: usize) -> Cut {
    let mut m = Cut::new();
    m.prepare(&ProcessConfig { sample_rate, max_block: 1024, channels, stereo: wl_dsp::model::StereoMode::Linked }).unwrap();
    m
}

fn make(channels: usize) -> Cut {
    make_at(SR, channels)
}

fn run_mono(m: &mut Cut, audio: &mut [f32]) {
    let mut io = BlockIo { left: audio, right: None, key: KeyInput::Own };
    m.process(&mut io);
}

fn num(v: f64) -> ParamValue {
    ParamValue::Number(v)
}

fn sine(freq: f64, sample_rate: u32, start: usize, frames: usize, amp: f64) -> Vec<f32> {
    (start..start + frames).map(|i| (amp * (2.0 * PI * freq * i as f64 / sample_rate as f64).sin()) as f32).collect()
}

/// The amplitude of a sine of this frequency in audio, by projecting onto sine and cosine.
fn amplitude(audio: &[f32], freq: f64, sample_rate: u32, start: usize) -> f64 {
    let (mut s, mut c) = (0.0f64, 0.0f64);
    for (i, v) in audio.iter().enumerate() {
        let phase = 2.0 * PI * freq * (start + i) as f64 / sample_rate as f64;
        s += *v as f64 * phase.sin();
        c += *v as f64 * phase.cos();
    }
    2.0 * (s * s + c * c).sqrt() / audio.len() as f64
}

/// The gain in dB of a module at one frequency, measured after it has settled.
fn gain_db_at(m: &mut Cut, freq: f64, sample_rate: u32) -> f64 {
    let settle = sample_rate as usize;
    let mut done = 0;
    while done < settle {
        let mut block = sine(freq, sample_rate, done, 1000, 1.0);
        run_mono(m, &mut block);
        done += 1000;
    }
    let mut measured = sine(freq, sample_rate, done, 9600, 1.0);
    run_mono(m, &mut measured);
    20.0 * amplitude(&measured, freq, sample_rate, done).log10()
}

#[test]
fn cut_describes_six_params_with_discrete_slopes_and_types_and_zero_latency() {
    let m = make(1);
    let info = m.params();
    let got: Vec<_> = info.iter().map(|p| (p.name, p.min, p.max, p.default)).collect();
    assert_eq!(
        got,
        [
            ("hp_hz", 10.0, 2000.0, 80.0),
            ("hp_slope", 0.0, 96.0, 0.0),
            ("lp_hz", 1000.0, 22000.0, 18000.0),
            ("lp_slope", 0.0, 96.0, 0.0),
            ("hp_type", 0.0, 1.0, 0.0),
            ("lp_type", 0.0, 1.0, 0.0),
        ]
    );
    let steps: &[f32] = &[0.0, 6.0, 12.0, 18.0, 24.0, 36.0, 48.0, 72.0, 96.0];
    assert_eq!((m.param_steps(HP_SLOPE), m.param_steps(LP_SLOPE)), (steps, steps));
    let types: &[f32] = &[0.0, 1.0];
    assert_eq!((m.param_steps(HP_TYPE), m.param_steps(LP_TYPE)), (types, types));
    assert_eq!((m.param_steps(HP_HZ), m.param_steps(LP_HZ)), (&[] as &[f32], &[] as &[f32]));
    assert_eq!((m.latency_samples(), m.type_version()), (0, 1));
    assert!(m.flavors().is_empty());
    assert_eq!((m.param(HP_HZ), m.param(LP_HZ), m.param(HP_SLOPE), m.param(LP_SLOPE)), (80.0, 18000.0, 0.0, 0.0));
    assert_eq!((m.param(HP_TYPE), m.param(LP_TYPE)), (0.0, 0.0));
}

#[test]
fn with_both_slopes_off_audio_passes_bit_exact_mono_and_stereo_even_after_moving_the_hz() {
    for channels in [1usize, 2] {
        let mut m = make(channels);
        m.set_param(HP_HZ, 1500.0);
        m.set_param(LP_HZ, 3000.0);
        let src: Vec<f32> = (0..700).map(|i| ((i * 7919) % 2001) as f32 / 1000.0 - 1.0).collect();
        let mut left = src.clone();
        let mut right: Vec<f32> = src.iter().map(|v| -v * 0.37).collect();
        let right_before = right.clone();
        let mut io = BlockIo {
            left: &mut left,
            right: if channels == 2 { Some(&mut right) } else { None },
            key: KeyInput::Own,
        };
        m.process(&mut io);
        assert_eq!(left, src);
        if channels == 2 {
            assert_eq!(right, right_before);
        }
    }
}

#[test]
fn each_high_cut_slope_is_minus_3_01_db_at_its_corner_and_cuts_by_its_slope_above() {
    for slope in SLOPES {
        let mut m = make(1);
        m.load_state(&state(&[("lp_hz", num(8000.0)), ("lp_slope", num(slope as f64))])).unwrap();
        let at_corner = gain_db_at(&mut m, 8000.0, SR);
        assert!((at_corner + 3.01).abs() < 0.1, "lp slope {slope}: {at_corner} dB at the corner");
        let mut m = make(1);
        m.load_state(&state(&[("lp_hz", num(1000.0)), ("lp_slope", num(slope as f64))])).unwrap();
        let octave_up = gain_db_at(&mut m, 2000.0, SR);
        // well above the corner a Butterworth falls close to its slope per octave
        assert!(octave_up < -(slope as f64) * 0.8 && octave_up > -(slope as f64) * 1.2 - 1.0, "lp slope {slope}: {octave_up} dB an octave up");
    }
}

#[test]
fn the_corner_holds_at_the_ends_of_both_hz_ranges() {
    let mut m = make(1);
    m.load_state(&state(&[("hp_hz", num(10.0)), ("hp_slope", num(12.0))])).unwrap();
    let low = gain_db_at(&mut m, 10.0, SR);
    assert!((low + 3.01).abs() < 0.1, "10 Hz corner: {low} dB");
    let mut m = make(1);
    m.load_state(&state(&[("hp_hz", num(2000.0)), ("hp_slope", num(48.0))])).unwrap();
    let high = gain_db_at(&mut m, 2000.0, SR);
    assert!((high + 3.01).abs() < 0.1, "2 kHz corner: {high} dB");
}

#[test]
fn a_frequency_above_0_45_of_the_sample_rate_is_limited_to_it() {
    for sample_rate in [48_000u32, 44_100] {
        let limit = 0.45 * sample_rate as f64;
        let mut m = make_at(sample_rate, 1);
        m.load_state(&state(&[("lp_hz", num(22_000.0)), ("lp_slope", num(12.0))])).unwrap();
        assert_eq!(m.param(LP_HZ), 22_000.0, "the parameter keeps what was set");
        let at_limit = gain_db_at(&mut m, limit, sample_rate);
        assert!((at_limit + 3.01).abs() < 0.1, "{sample_rate} Hz: {at_limit} dB at 0.45 fs");
    }
}

#[test]
fn both_cuts_together_act_as_a_band_pass_and_stereo_channels_are_filtered_independently() {
    let mut mono = make(1);
    let mut stereo = make(2);
    for m in [&mut mono, &mut stereo] {
        m.load_state(&state(&[("hp_hz", num(200.0)), ("hp_slope", num(24.0)), ("lp_hz", num(4000.0)), ("lp_slope", num(24.0))])).unwrap();
    }
    let input = sine(1000.0, SR, 0, 4000, 0.8);
    let mut reference = input.clone();
    run_mono(&mut mono, &mut reference);
    assert!(amplitude(&reference[2000..], 1000.0, SR, 2000) > 0.79, "mid band passes");
    let mut left = input.clone();
    let mut right = vec![0.0f32; input.len()];
    let mut io = BlockIo { left: &mut left, right: Some(&mut right), key: KeyInput::Own };
    stereo.process(&mut io);
    assert_eq!(left, reference, "the left side of a stereo instance equals a mono instance");
    assert!(right.iter().all(|v| *v == 0.0), "a silent right side stays silent");
    let mut mid_low = make(1);
    mid_low.load_state(&state(&[("hp_hz", num(200.0)), ("hp_slope", num(24.0)), ("lp_hz", num(4000.0)), ("lp_slope", num(24.0))])).unwrap();
    assert!(gain_db_at(&mut mid_low, 20.0, SR) < -60.0, "low end is cut");
}

#[test]
fn switching_a_slope_on_crossfades_over_10_ms_so_a_constant_signal_makes_no_step() {
    // A constant input through a fresh low-pass starts from zero state: switching without a warm-up and fade would jump
    // by about 1.0. The new cascade warms up unheard for 100 ms, then fades in over 10 ms.
    let mut m = make(1);
    m.load_state(&state(&[("lp_hz", num(1000.0))])).unwrap();
    m.set_param(LP_SLOPE, 24.0);
    let mut audio = vec![1.0f32; WARM + FADE + 1000];
    run_mono(&mut m, &mut audio);
    assert!(audio[..WARM].iter().all(|v| *v == 1.0), "the change is not heard while the new cascade warms up");
    assert!(worst_step(&audio) < 0.02, "largest step {}", worst_step(&audio));
    let last = *audio.last().unwrap();
    assert!((last - 1.0).abs() < 1e-4, "settles to the DC gain of 1.0: {last}");
    // On a full-scale sine at the default corners, switching a slope on or off steps no more than 1.05x the sine's own step.
    for (slope, hz) in [(HP_SLOPE, 80.0), (LP_SLOPE, 18000.0)] {
        for steep in [24.0, 96.0] {
            let mut m = make(1);
            let mut out = Vec::new();
            let mut pos = 0;
            for value in [0.0, steep, 0.0] {
                m.set_param(slope, value);
                let mut block = sine(1000.0, SR, pos, 2 * (WARM + FADE), 1.0);
                run_mono(&mut m, &mut block);
                out.extend(block);
                pos += 2 * (WARM + FADE);
            }
            let natural = worst_step(&sine(1000.0, SR, 0, 480, 1.0));
            let worst = worst_step(&out);
            assert!(worst <= 1.05 * natural, "slope index {slope} ({hz} Hz) {steep}: step {worst} against {natural}");
        }
    }
}

#[test]
fn changing_between_two_slopes_on_a_full_scale_sine_makes_no_click_and_settles() {
    let mut m = make(1);
    m.load_state(&state(&[("hp_hz", num(300.0)), ("hp_slope", num(12.0)), ("lp_hz", num(3000.0)), ("lp_slope", num(6.0))])).unwrap();
    let mut out = Vec::new();
    let mut pos = 0;
    for (i, (hp, lp)) in [(12.0, 6.0), (48.0, 6.0), (48.0, 36.0), (6.0, 36.0), (0.0, 0.0), (24.0, 24.0)].into_iter().enumerate() {
        if i > 0 {
            m.set_param(HP_SLOPE, hp);
            m.set_param(LP_SLOPE, lp);
        }
        let mut block = sine(1000.0, SR, pos, 3000, 1.0);
        run_mono(&mut m, &mut block);
        out.extend(block);
        pos += 3000;
    }
    // the natural largest step of a 1 kHz sine at 48 kHz is 0.131; allow some for the amplitude and phase of the filters
    let worst = worst_step(&out);
    assert!(worst < 0.2, "largest step {worst}");
    assert!(out.iter().all(|v| v.abs() < 1.2));
}

#[test]
fn a_change_of_slope_does_not_depend_on_how_the_host_splits_the_blocks() {
    // The change lands after the 100 ms warm-up and its 10 ms fade; 6000 frames cover both, a corner move and a type change.
    const TOTAL: usize = 6000;
    let run = |chunks: &[usize]| {
        let mut m = make(1);
        m.set_param(HP_SLOPE, 12.0);
        m.set_param(HP_HZ, 400.0);
        m.set_param(LP_SLOPE, 72.0);
        m.set_param(LP_TYPE, 1.0);
        let mut out = Vec::new();
        let mut pos = 0;
        for &n in chunks {
            let mut audio = sine(700.0, SR, pos, n, 1.0);
            run_mono(&mut m, &mut audio);
            out.extend(audio);
            pos += n;
        }
        assert_eq!(pos, TOTAL);
        out
    };
    let whole = run(&[TOTAL]);
    for size in [1usize, 32, 64, 480] {
        let chunks: Vec<usize> = (0..TOTAL).step_by(size).map(|start| size.min(TOTAL - start)).collect();
        assert!(run(&chunks) == whole, "block size {size}");
    }
    assert!(run(&[7, 100, 1, 300, 16, 576, 1000, 4000]) == whole, "irregular blocks");
}

#[test]
fn moving_the_frequency_of_an_active_filter_makes_no_click() {
    let mut m = make(1);
    m.load_state(&state(&[("lp_hz", num(18000.0)), ("lp_slope", num(12.0))])).unwrap();
    let mut out = sine(1000.0, SR, 0, 2000, 1.0);
    run_mono(&mut m, &mut out);
    m.set_param(LP_HZ, 1000.0);
    // 4.17 octaves at order 2 (48 octaves per second): 87 ms, then 2000 settled samples.
    let mut moving = sine(1000.0, SR, 2000, 8200, 1.0);
    run_mono(&mut m, &mut moving);
    out.extend(moving);
    assert!(worst_step(&out) < 0.2, "largest step {}", worst_step(&out));
    let last = &out[out.len() - 2000..];
    let amp = amplitude(last, 1000.0, SR, out.len() - 2000);
    assert!((20.0 * amp.log10() + 3.01).abs() < 0.2, "settles to the corner: {amp}");
}

#[test]
fn non_finite_input_does_not_panic_and_after_reset_the_output_is_finite_and_matches_a_fresh_module() {
    let config = [("hp_hz", num(120.0)), ("hp_slope", num(24.0)), ("lp_hz", num(9000.0)), ("lp_slope", num(18.0))];
    let mut m = make(2);
    m.load_state(&state(&config)).unwrap();
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut l = vec![0.3, bad, 0.2, 0.1];
        let mut r = vec![bad, 0.0, 1.0, -1.0];
        let mut io = BlockIo { left: &mut l, right: Some(&mut r), key: KeyInput::Own };
        m.process(&mut io);
        m.reset();
        let input = sine(500.0, SR, 0, 256, 0.5);
        let mut after = input.clone();
        let mut after_r = input.clone();
        let mut io = BlockIo { left: &mut after, right: Some(&mut after_r), key: KeyInput::Own };
        m.process(&mut io);
        let mut fresh = make(2);
        fresh.load_state(&state(&config)).unwrap();
        let mut expect = input.clone();
        let mut expect_r = input.clone();
        let mut io = BlockIo { left: &mut expect, right: Some(&mut expect_r), key: KeyInput::Own };
        fresh.process(&mut io);
        assert!(after.iter().chain(after_r.iter()).all(|v| v.is_finite()));
        assert_eq!((after, after_r), (expect, expect_r));
    }
    let mut empty: [f32; 0] = [];
    run_mono(&mut m, &mut empty);
    // a right channel shorter than the left must not panic either
    let mut l = [1.0f32; 4];
    let mut r = [1.0f32; 2];
    let mut io = BlockIo { left: &mut l, right: Some(&mut r), key: KeyInput::Own };
    m.process(&mut io);
}

#[test]
fn set_param_clamps_rounds_slopes_and_types_to_a_step_with_ties_up_and_ignores_bad_input() {
    let mut m = make(1);
    m.set_param(HP_HZ, 99_999.0);
    assert_eq!(m.param(HP_HZ), 2000.0);
    m.set_param(HP_HZ, 0.0);
    assert_eq!(m.param(HP_HZ), 10.0);
    m.set_param(LP_HZ, 5.0);
    assert_eq!(m.param(LP_HZ), 1000.0);
    m.set_param(LP_HZ, f32::NAN);
    m.set_param(LP_HZ, f32::INFINITY);
    assert_eq!(m.param(LP_HZ), 1000.0);
    let slopes = [
        (8.9, 6.0),
        (9.0, 12.0),
        (14.0, 12.0),
        (15.0, 18.0),
        (30.0, 36.0),
        (42.0, 48.0),
        (59.9, 48.0),
        (60.0, 72.0),
        (84.0, 96.0),
        (500.0, 96.0),
        (-5.0, 0.0),
        (2.9, 0.0),
        (3.0, 6.0),
    ];
    for (set, expect) in slopes {
        m.set_param(HP_SLOPE, set);
        assert_eq!(m.param(HP_SLOPE), expect, "set {set}");
        m.set_param(LP_SLOPE, set);
        assert_eq!(m.param(LP_SLOPE), expect, "set {set}");
    }
    m.set_param(HP_SLOPE, 6.0);
    m.set_param(HP_SLOPE, f32::NAN);
    assert_eq!(m.param(HP_SLOPE), 6.0);
    for (set, expect) in [(0.49, 0.0), (0.5, 1.0), (7.0, 1.0), (-1.0, 0.0), (1.0, 1.0)] {
        m.set_param(HP_TYPE, set);
        assert_eq!(m.param(HP_TYPE), expect, "set {set}");
        m.set_param(LP_TYPE, set);
        assert_eq!(m.param(LP_TYPE), expect, "set {set}");
    }
    m.set_param(LP_TYPE, f32::INFINITY);
    assert_eq!(m.param(LP_TYPE), 1.0);
    m.set_param(9, 3.0);
    assert_eq!(m.param(9), 0.0);
}

#[test]
fn reset_keeps_parameters_and_clears_the_filter_memory() {
    let mut m = make(1);
    m.load_state(&state(&[("hp_hz", num(500.0)), ("hp_slope", num(24.0))])).unwrap();
    run_mono(&mut m, &mut sine(300.0, SR, 0, 400, 1.0));
    m.reset();
    assert_eq!((m.param(HP_HZ), m.param(HP_SLOPE)), (500.0, 24.0));
    let mut zeros = [0.0f32; 64];
    run_mono(&mut m, &mut zeros);
    assert!(zeros.iter().all(|v| *v == 0.0), "no ringing after reset");
}

#[test]
fn save_and_load_state_round_trip_applies_at_once_with_no_crossfade() {
    let mut m = make(1);
    m.load_state(&state(&[("hp_hz", num(250.5)), ("hp_slope", num(9.0)), ("lp_hz", num(5000.0)), ("lp_slope", num(40.0))])).unwrap();
    assert_eq!((m.param(HP_HZ), m.param(HP_SLOPE), m.param(LP_HZ), m.param(LP_SLOPE)), (250.5, 12.0, 5000.0, 36.0));
    let saved = m.save_state();
    assert_eq!(saved.len(), 6);
    let mut other = make(1);
    other.load_state(&saved).unwrap();
    assert_eq!(other.save_state(), saved);
    // applied at once: identical to a module whose params were loaded, with no 10 ms fade-in of the filter
    let mut a = sine(250.0, SR, 0, 600, 1.0);
    let mut b = a.clone();
    run_mono(&mut m, &mut a);
    run_mono(&mut other, &mut b);
    assert_eq!(a, b);
    let mut dc = make(1);
    dc.load_state(&state(&[("lp_hz", num(1000.0)), ("lp_slope", num(24.0))])).unwrap();
    let mut step = [1.0f32; 4];
    run_mono(&mut dc, &mut step);
    assert!(step[0] < 0.5, "the filter is live from the first sample, not faded in: {}", step[0]);
}

#[test]
fn load_state_clamps_and_accepts_empty_or_partial() {
    let mut m = make(1);
    m.load_state(&state(&[("hp_hz", num(1e6)), ("lp_hz", num(-1e6))])).unwrap();
    assert_eq!((m.param(HP_HZ), m.param(LP_HZ)), (2000.0, 1000.0));
    m.load_state(&ParamMap::new()).unwrap();
    m.load_state(&state(&[("hp_slope", num(24.0))])).unwrap();
    assert_eq!((m.param(HP_HZ), m.param(LP_HZ), m.param(HP_SLOPE)), (2000.0, 1000.0, 24.0));
}

#[test]
fn load_state_rejects_bad_state_and_changes_nothing() {
    let mut m = make(1);
    m.load_state(&state(&[("hp_hz", num(300.0)), ("hp_slope", num(12.0)), ("lp_hz", num(7000.0)), ("lp_slope", num(6.0))])).unwrap();
    let before = m.save_state();
    let bad: Vec<ParamMap> = vec![
        state(&[("cutoff", num(1.0))]),
        state(&[("hp_hz", num(f64::NAN))]),
        state(&[("lp_hz", num(f64::INFINITY))]),
        state(&[("lp_hz", num(1e300))]),
        state(&[("hp_slope", num(f64::NEG_INFINITY))]),
        state(&[("hp_slope", ParamValue::Flag(true))]),
        state(&[("lp_slope", ParamValue::Text("steep".to_string()))]),
        state(&[("hp_hz", num(500.0)), ("hp_slope", num(48.0)), ("cutoff", num(1.0))]),
        state(&[("hp_hz", num(500.0)), ("lp_slope", ParamValue::Flag(false))]),
    ];
    for bad_state in bad {
        let err = m.load_state(&bad_state).expect_err("must reject");
        assert!(matches!(err, DspError::UnknownParam { .. } | DspError::BadValue { .. }), "{err:?}");
        assert_eq!(m.save_state(), before, "changed by {bad_state:?}");
    }
}

#[test]
fn prepare_rejects_impossible_configs() {
    for (sample_rate, max_block, channels) in [(0, 64, 1), (SR, 0, 1), (SR, 1025, 1), (SR, 64, 0), (SR, 64, 3)] {
        let err = Cut::new().prepare(&ProcessConfig { sample_rate, max_block, channels, stereo: wl_dsp::model::StereoMode::Linked }).expect_err("must reject");
        assert!(matches!(err, DspError::ModulePrepareFailed { .. }), "{err:?}");
    }
}

#[test]
fn process_allocates_and_frees_nothing_through_slope_and_type_changes_warm_ups_frequency_moves_and_resets() {
    let mut m = make(2);
    m.load_state(&state(&[("hp_hz", num(100.0)), ("hp_slope", num(96.0)), ("lp_hz", num(10000.0)), ("lp_slope", num(72.0))])).unwrap();
    let mut left = sine(440.0, SR, 0, 1024, 0.5);
    let mut right = sine(660.0, SR, 0, 1024, 0.5);
    let ops = heap_ops_during(|| {
        // About 1.6 s of audio, so several warm-ups and fades run to their end.
        for step in 0..120usize {
            m.set_param(HP_SLOPE, SLOPES[step % 8]);
            m.set_param(LP_SLOPE, SLOPES[(step * 5 + 1) % 8]);
            m.set_param(HP_TYPE, (step % 3 == 0) as u8 as f32);
            m.set_param(LP_TYPE, (step % 4 == 1) as u8 as f32);
            m.set_param(HP_HZ, if step % 2 == 0 { 40.0 } else { 1800.0 });
            m.set_param(LP_HZ, if step % 3 == 0 { 1500.0 } else { 20000.0 });
            let n = 300 + step * 6;
            let mut io = BlockIo { left: &mut left[..n], right: Some(&mut right[..n]), key: KeyInput::Own };
            m.process(&mut io);
        }
        m.reset();
        run_mono(&mut m, &mut left[..64]);
    });
    assert_eq!(ops, 0);
}
/// The level in dB of a sine of this frequency through the module: 0.5 s to settle, then a projection over 0.1 s (a whole
/// number of periods for any frequency that is a multiple of 10 Hz).
fn level_db(m: &mut Cut, freq: f64, sample_rate: u32) -> f64 {
    let settle = sample_rate as usize / 2;
    let window = sample_rate as usize / 10;
    let mut done = 0;
    while done < settle {
        let n = 1000.min(settle - done);
        let mut block = sine(freq, sample_rate, done, n, 1.0);
        run_mono(m, &mut block);
        done += n;
    }
    let mut measured = sine(freq, sample_rate, done, window, 1.0);
    run_mono(m, &mut measured);
    20.0 * amplitude(&measured, freq, sample_rate, done).log10()
}

fn alignment_of(kind: f32) -> Alignment {
    if kind >= 1.0 { Alignment::LinkwitzRiley } else { Alignment::Butterworth }
}

/// The order a slope and type run: Butterworth slope / 6, Linkwitz-Riley rounded up to even.
fn order_of(slope: f32, kind: f32) -> usize {
    let s = shape(slope, alignment_of(kind));
    2 * s.seconds + s.firsts
}

/// Seeded full-scale noise in -1..1.
fn noise(seed: u64, frames: usize) -> Vec<f32> {
    let mut x = seed;
    (0..frames)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            ((x >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0) as f32
        })
        .collect()
}

fn dbfs(worst: f64) -> f64 {
    20.0 * worst.max(1e-300).log10()
}

#[test]
fn every_slope_and_type_has_its_corner_at_both_rates() {
    for sample_rate in [48_000u32, 44_100] {
        for kind in [0.0f32, 1.0] {
            let want = if kind == 0.0 { -3.0103 } else { -6.0206 };
            for slope in SLOPES {
                for (hz_name, slope_name, type_name, corner) in [("hp_hz", "hp_slope", "hp_type", 1000.0), ("lp_hz", "lp_slope", "lp_type", 8000.0)] {
                    let mut m = make_at(sample_rate, 1);
                    m.load_state(&state(&[(hz_name, num(corner)), (slope_name, num(slope as f64)), (type_name, num(kind as f64))])).unwrap();
                    let got = level_db(&mut m, corner, sample_rate);
                    assert!((got - want).abs() <= 0.1, "{sample_rate} Hz, {slope_name} {slope}, type {kind}: {got} dB at the corner");
                }
            }
        }
    }
}

#[test]
fn slopes_fall_6_02_db_per_octave_per_order_up_to_96() {
    for kind in [0.0f32, 1.0] {
        for slope in SLOPES {
            let order = order_of(slope, kind) as f64;
            let at = |freq: f64| {
                let mut m = make(1);
                m.load_state(&state(&[("hp_hz", num(1000.0)), ("hp_slope", num(slope as f64)), ("hp_type", num(kind as f64))])).unwrap();
                level_db(&mut m, freq, SR)
            };
            let fall = at(250.0) - at(125.0);
            assert!((fall - 6.0206 * order).abs() <= 0.5, "slope {slope} type {kind} (order {order}): {fall} dB per octave");
        }
    }
}

#[test]
fn linkwitz_riley_hp_and_lp_sum_flat() {
    for slope in [24.0, 48.0] {
        for freq in [20.0, 50.0, 200.0, 500.0, 700.0, 1000.0, 1400.0, 2000.0, 5000.0, 10_000.0, 20_000.0] {
            let params = |side: &str| {
                let (hz, s, t) = if side == "hp" { ("hp_hz", "hp_slope", "hp_type") } else { ("lp_hz", "lp_slope", "lp_type") };
                state(&[(hz, num(1000.0)), (s, num(slope)), (t, num(1.0))])
            };
            let mut hp = make(1);
            hp.load_state(&params("hp")).unwrap();
            let mut lp = make(1);
            lp.load_state(&params("lp")).unwrap();
            let total = SR as usize / 2 + SR as usize / 10;
            let input = sine(freq, SR, 0, total, 0.5);
            let mut a = input.clone();
            let mut b = input.clone();
            for start in (0..total).step_by(1000) {
                let end = (start + 1000).min(total);
                run_mono(&mut hp, &mut a[start..end]);
                run_mono(&mut lp, &mut b[start..end]);
            }
            let from = SR as usize / 2;
            let sum: Vec<f32> = a[from..].iter().zip(&b[from..]).map(|(x, y)| x + y).collect();
            let db = 20.0 * (amplitude(&sum, freq, SR, from) / 0.5).log10();
            assert!(db.abs() <= 0.1, "LR slope {slope}: hp + lp at {freq} Hz is {db} dB");
        }
    }
}

#[test]
fn a_fast_corner_sweep_tracks_the_exact_per_sample_design() {
    // hp 80 -> 2000 Hz (25x) on 50 + 500 + 5000 Hz, scaled to full scale (each sine 1/3), at the corner rate: 4.64
    // octaves at 96 / order octaves per second (48 ms at order 1, 774 ms at order 16). The reference designs the exact
    // tan(pi f(n) / fs) every sample from the same smoothed f(n), the corner's f64 multiplicative ramp.
    let frames = 48_000;
    let input: Vec<f32> = (0..frames)
        .map(|n| {
            let t = n as f64 / SR as f64;
            (((2.0 * PI * 50.0 * t).sin() + (2.0 * PI * 500.0 * t).sin() + (2.0 * PI * 5000.0 * t).sin()) / 3.0) as f32
        })
        .collect();
    let mut table = Vec::new();
    for kind in [0.0f32, 1.0] {
        for slope in SLOPES {
            let mut m = make(1);
            m.load_state(&state(&[("hp_hz", num(80.0)), ("hp_slope", num(slope as f64)), ("hp_type", num(kind as f64))])).unwrap();
            m.set_param(HP_HZ, 2000.0);
            let mut out = input.clone();
            for start in (0..frames).step_by(480) {
                run_mono(&mut m, &mut out[start..start + 480]);
            }
            let s = shape(slope, alignment_of(kind));
            let order = f64::from(s.firsts as u32 + 2 * s.seconds as u32);
            let ramp = (0.02 * f64::from(SR)).round().max(((2000.0f64 / 80.0).log2() * order / 96.0 * f64::from(SR)).ceil());
            let factor = (2000.0f64 / 80.0).powf(1.0 / ramp);
            let mut left = ramp as usize;
            let mut f = 80.0f64;
            let mut next_hz = || {
                if left > 0 {
                    left -= 1;
                    f = if left == 0 { 2000.0 } else { f * factor };
                }
                f
            };
            let mut memory = State::default();
            let mut worst: f64 = 0.0;
            for (x, y) in input.iter().zip(&out) {
                let c = coefs(&s, prewarp(next_hz(), SR));
                let want = tick(&s, &c, &mut memory, f64::from(*x), true);
                worst = worst.max((want - f64::from(*y)).abs());
            }
            table.push((slope, kind, dbfs(worst)));
        }
    }
    eprintln!("sweep error dBFS (slope, type, dBFS): {table:?}");
    for (slope, kind, error) in table {
        assert!(error <= -60.0, "slope {slope} type {kind}: {error} dBFS from the exact per-sample design");
    }
}

#[test]
fn a_slope_change_warm_starts_to_within_minus_60_dbfs() {
    // hp 80 Hz on 40 Hz + 100 Hz (each -6 dBFS), slope 12 -> 48 after 0.5 s. Low corners and steep slopes ring longer
    // than WARM_MS: hp 20 Hz 12 -> 48 on 30 + 60 Hz and hp 10 Hz 48 -> 96 on 20 + 40 Hz warm up for
    // clamp(round(6.9 Q_max / (pi fc) fs M), WARM_MS, 1.2 s) (review 2026-11-24: -31.9 and -19.8 dBFS after 100 ms).
    // Linkwitz-Riley repeats its pole pairs, which ring as t e^(-st): M = 2 (final review 2026-11-24 with M = 1: LR 10 Hz
    // 48 -> 96 on 12 Hz -42.0 dBFS, Butterworth -> LR at 10 Hz 96 -42.0, LR 20 Hz 24 -> 96 -44.6).
    let change = SR as usize / 2;
    for (hz, (from, from_kind), (to, to_kind), fa, fb) in [
        (80.0, (12.0, 0.0), (48.0, 0.0), 40.0, 100.0),
        (20.0, (12.0, 0.0), (48.0, 0.0), 30.0, 60.0),
        (10.0, (48.0, 0.0), (96.0, 0.0), 20.0, 40.0),
        (10.0, (48.0, 1.0), (96.0, 1.0), 12.0, 20.0),
        (10.0, (96.0, 0.0), (96.0, 1.0), 12.0, 20.0),
        (20.0, (24.0, 1.0), (96.0, 1.0), 24.0, 40.0),
    ] {
        let s = shape(to as f32, alignment_of(to_kind as f32));
        let k_min = s.k[..s.seconds].iter().fold(2.0f64, |m, &k| m.min(k));
        let repeat = if to_kind >= 1.0 { 2.0 } else { 1.0 };
        let warm = ((6.9 / (k_min * PI * hz) * f64::from(SR) * repeat).round() as usize).clamp(WARM, 6 * SR as usize / 5);
        let total = change + warm + FADE + 480 + 4800;
        let input: Vec<f32> = (0..total)
            .map(|n| {
                let t = n as f64 / SR as f64;
                (0.5 * (2.0 * PI * fa * t).sin() + 0.5 * (2.0 * PI * fb * t).sin()) as f32
            })
            .collect();
        let through = |settings: &[(usize, f64, f64)]| {
            let mut m = make(1);
            m.load_state(&state(&[("hp_hz", num(hz)), ("hp_slope", num(settings[0].1)), ("hp_type", num(settings[0].2))])).unwrap();
            let mut out = input.clone();
            let mut pos = 0;
            for &(at, slope, kind) in &settings[1..] {
                run_mono(&mut m, &mut out[pos..at]);
                m.set_param(HP_SLOPE, slope as f32);
                m.set_param(HP_TYPE, kind as f32);
                pos = at;
            }
            run_mono(&mut m, &mut out[pos..]);
            out
        };
        let label = format!("hp {hz} Hz {from}/{from_kind} -> {to}/{to_kind}");
        let changed = through(&[(0, from, from_kind), (change, to, to_kind)]);
        let old = through(&[(0, from, from_kind)]);
        let fresh = through(&[(0, to, to_kind)]);
        assert!(changed[..change + warm] == old[..change + warm], "{label}: nothing changes while the new cascade warms up");
        let from_frame = change + warm + FADE + 480;
        let worst = changed[from_frame..].iter().zip(&fresh[from_frame..]).map(|(a, b)| f64::from((a - b).abs())).fold(0.0, f64::max);
        eprintln!("{label}: warm-up {warm} frames, residual 10 ms after the fade: {} dBFS", dbfs(worst));
        assert!(dbfs(worst) <= -60.0, "{label}: {} dBFS from a cut that ran slope {to} type {to_kind} from the start", dbfs(worst));
    }
}

#[test]
fn a_type_change_warm_starts_and_crossfades_without_a_click() {
    // hp 1000 Hz, slope 24, Butterworth -> Linkwitz-Riley on a full-scale 1 kHz sine (-3 dB -> -6 dB, another phase).
    let change = SR as usize / 2;
    let total = change + WARM + FADE + 480 + 4800;
    let input = sine(1000.0, SR, 0, total, 1.0);
    let through = |kinds: &[(usize, f32)]| {
        let mut m = make(1);
        m.load_state(&state(&[("hp_hz", num(1000.0)), ("hp_slope", num(24.0)), ("hp_type", num(f64::from(kinds[0].1)))])).unwrap();
        let mut out = input.clone();
        let mut pos = 0;
        for &(at, kind) in &kinds[1..] {
            run_mono(&mut m, &mut out[pos..at]);
            m.set_param(HP_TYPE, kind);
            pos = at;
        }
        run_mono(&mut m, &mut out[pos..]);
        out
    };
    let changed = through(&[(0, 0.0), (change, 1.0)]);
    let butterworth = through(&[(0, 0.0)]);
    let linkwitz = through(&[(0, 1.0)]);
    assert!(changed[..change + WARM] == butterworth[..change + WARM], "nothing changes while the new cascade warms up");
    let natural = worst_step(&input);
    let worst = worst_step(&changed[change..]);
    assert!(worst <= 1.05 * natural, "largest step {worst} against the sine's {natural}");
    let from = change + WARM + FADE + 480;
    let residual = changed[from..].iter().zip(&linkwitz[from..]).map(|(a, b)| f64::from((a - b).abs())).fold(0.0, f64::max);
    assert!(dbfs(residual) <= -60.0, "{} dBFS from a Linkwitz-Riley cut that ran from the start", dbfs(residual));
}

#[test]
fn a_large_high_pass_move_on_a_full_scale_sine_stays_within_1_05_of_its_peak_and_step() {
    // Verifier 2026-11-24 (probe p13): hp 2000 -> 10 Hz over the fixed 20 ms ramp on a full-scale 500 Hz sine peaked at
    // 1.78 (48 dB/oct) and 2.14 (96 dB/oct); a fixed 35 octaves/s still peaked 1.38 at 96 dB/oct. A corner moves at most
    // 96 / order octaves per second (dsp/CONTRACT.md, Fix wave after the verifier round, corner rate).
    for sample_rate in [48_000u32, 96_000] {
        let fs = sample_rate as usize;
        for kind in [0.0f64, 1.0] {
            for (slope, from, to) in [(48.0, 2000.0, 10.0), (96.0, 2000.0, 10.0), (48.0, 1000.0, 250.0)] {
                let mut m = make_at(sample_rate, 1);
                m.load_state(&state(&[("hp_hz", num(from)), ("hp_slope", num(slope)), ("hp_type", num(kind))])).unwrap();
                // 1 s settled, then the move (7.6 octaves at order 16: 1.27 s) and its settling.
                let input = sine(500.0, sample_rate, 0, 3 * fs, 1.0);
                let mut out = input.clone();
                let (before, after) = out.split_at_mut(fs);
                run_mono(&mut m, before);
                m.set_param(HP_HZ, to as f32);
                for block in after.chunks_mut(97) {
                    run_mono(&mut m, block);
                }
                let input_peak = input.iter().fold(0.0f32, |p, v| p.max(v.abs()));
                let peak = out.iter().fold(0.0f32, |p, v| p.max(v.abs()));
                let (natural, worst) = (worst_step(&input), worst_step(&out));
                let label = format!("{sample_rate} Hz, hp {slope} dB/oct type {kind}, {from} -> {to} Hz");
                eprintln!("{label}: peak {:.4} x, step {:.4} x", peak / input_peak, worst / natural);
                assert!(out.iter().all(|v| v.is_finite()));
                assert!(peak <= 1.05 * input_peak, "{label}: peak {peak} against the input's {input_peak}");
                assert!(worst <= 1.05 * natural, "{label}: step {worst} against the sine's {natural}");
            }
        }
    }
}

/// The cut as it was before 2026-11-24 (Butterworth, slopes to 48), settled: its design and run, copied.
mod legacy {
    use std::f64::consts::PI;

    #[derive(Clone, Copy, Default)]
    struct Section {
        k: f64,
        a1: f64,
        a2: f64,
        a3: f64,
    }

    #[derive(Clone, Copy, Default)]
    pub struct Design {
        first: bool,
        first_g: f64,
        sections: usize,
        section: [Section; 4],
    }

    #[derive(Clone, Copy, Default)]
    pub struct Memory {
        first: f64,
        section: [[f64; 2]; 4],
    }

    pub fn design(order: usize, hz: f32, sample_rate: u32) -> Design {
        let mut d = Design::default();
        if order == 0 {
            return d;
        }
        let fs = sample_rate as f64;
        let fc = (hz as f64).min(0.45 * fs);
        let g = (PI * fc / fs).tan();
        if order % 2 == 1 {
            d.first = true;
            d.first_g = g / (1.0 + g);
        }
        d.sections = order / 2;
        for j in 0..d.sections {
            let q = 1.0 / (2.0 * ((2 * j + 1) as f64 * PI / (2 * order) as f64).sin());
            let k = 1.0 / q;
            let a1 = 1.0 / (1.0 + g * (g + k));
            let a2 = g * a1;
            d.section[j] = Section { k, a1, a2, a3: g * a2 };
        }
        d
    }

    pub fn run(design: &Design, memory: &mut Memory, input: f64, high: bool) -> f64 {
        let mut y = input;
        if design.first {
            let v = (y - memory.first) * design.first_g;
            let low = v + memory.first;
            memory.first = low + v;
            y = if high { y - low } else { low };
        }
        for j in 0..design.sections {
            let s = &design.section[j];
            let m = &mut memory.section[j];
            let v3 = y - m[1];
            let v1 = s.a1 * m[0] + s.a2 * v3;
            let v2 = m[1] + s.a2 * m[0] + s.a3 * v3;
            m[0] = 2.0 * v1 - m[0];
            m[1] = 2.0 * v2 - m[1];
            y = if high { y - s.k * v1 - v2 } else { v2 };
        }
        y
    }
}

#[test]
fn legacy_butterworth_slopes_match_the_old_cut_when_settled() {
    let legacy_slopes = [0.0f32, 6.0, 12.0, 18.0, 24.0, 36.0, 48.0];
    for sample_rate in [48_000u32, 44_100] {
        for (i, &hp_slope) in legacy_slopes.iter().enumerate() {
            let lp_slope = legacy_slopes[(i * 3 + 2) % legacy_slopes.len()];
            for (hp_hz, lp_hz) in [(80.0f32, 18000.0f32), (433.0, 2500.0), (10.0, 22000.0)] {
                let mut m = make_at(sample_rate, 2);
                m.load_state(&state(&[
                    ("hp_hz", num(hp_hz as f64)),
                    ("hp_slope", num(hp_slope as f64)),
                    ("lp_hz", num(lp_hz as f64)),
                    ("lp_slope", num(lp_slope as f64)),
                ]))
                .unwrap();
                let hp = legacy::design((hp_slope / 6.0).round() as usize, hp_hz, sample_rate);
                let lp = legacy::design((lp_slope / 6.0).round() as usize, lp_hz, sample_rate);
                let mut memory = [[legacy::Memory::default(); 2]; 2];
                let mut left = noise(3 + i as u64, 9600);
                let mut right = noise(40 + i as u64, 9600);
                let inputs = [left.clone(), right.clone()];
                for start in (0..9600).step_by(480) {
                    let mut io = BlockIo { left: &mut left[start..start + 480], right: Some(&mut right[start..start + 480]), key: KeyInput::Own };
                    m.process(&mut io);
                }
                let mut worst: f64 = 0.0;
                for (channel, out) in [&left, &right].into_iter().enumerate() {
                    for (x, y) in inputs[channel].iter().zip(out.iter()) {
                        let mut v = f64::from(*x);
                        if hp_slope > 0.0 {
                            v = legacy::run(&hp, &mut memory[channel][0], v, true);
                        }
                        if lp_slope > 0.0 {
                            v = legacy::run(&lp, &mut memory[channel][1], v, false);
                        }
                        worst = worst.max((v as f32 - *y).abs() as f64);
                    }
                }
                assert!(worst <= 1e-5, "{sample_rate} Hz, hp {hp_slope} at {hp_hz}, lp {lp_slope} at {lp_hz}: {worst} from the old cut");
            }
        }
    }
}

// ---- Settle and adoption (dsp/CONTRACT.md, Settle and Module API adopt_state; tests S2, A1 to A4) ----

/// Seeded noise with bursts (50 ms loud, 100 ms quiet) plus a 1 kHz and a 50 Hz sine, one channel.
fn program(seed: u64, frames: usize) -> Vec<f32> {
    let n = noise(seed, frames);
    let hi = sine(1000.0, SR, 0, frames, 0.25);
    let lo = sine(50.0, SR, 0, frames, 0.25);
    (0..frames).map(|i| n[i] * if (i / 2400) % 3 == 0 { 0.5 } else { 0.05 } + hi[i] + lo[i]).collect()
}

fn loaded(channels: usize, params: &[(&str, f64)]) -> Cut {
    let mut m = make(channels);
    let entries: Vec<(&str, ParamValue)> = params.iter().map(|(k, v)| (*k, num(*v))).collect();
    m.load_state(&state(&entries)).unwrap();
    m
}

/// Runs both channels (right ignored on a mono instance) in blocks of 480.
fn run_blocks(m: &mut dyn Module, left: &mut [f32], right: &mut [f32], channels: usize) {
    for start in (0..left.len()).step_by(480) {
        let end = (start + 480).min(left.len());
        let right = if channels == 2 { Some(&mut right[start..end]) } else { None };
        let mut io = BlockIo { left: &mut left[start..end], right, key: KeyInput::Own };
        m.process(&mut io);
    }
}

/// Every slope step with both types.
fn slope_type_pairs() -> Vec<(f64, f64)> {
    let slopes = [0.0, 6.0, 12.0, 18.0, 24.0, 36.0, 48.0, 72.0, 96.0];
    slopes.iter().flat_map(|&s| [(s, 0.0), (s, 1.0)]).collect()
}

/// b's output over 1 s of program equals twin's bit for bit (b unchanged by a refused adopt).
fn assert_same_next_second(b: &mut Cut, twin: &mut Cut, channels: usize, what: &str) {
    let (mut lb, mut rb) = (program(900, SR as usize), program(901, SR as usize));
    let (mut lt, mut rt) = (lb.clone(), rb.clone());
    run_blocks(b, &mut lb, &mut rb, channels);
    run_blocks(twin, &mut lt, &mut rt, channels);
    assert!(lb == lt && (channels == 1 || rb == rt), "{what}: b changed by a refused adopt");
}

#[test]
fn cut_settle_values() {
    let at = |params: &[(&str, f64)]| loaded(1, params).settle_samples();
    assert_eq!(at(&[("hp_slope", 24.0)]), 1150, "hp 80 Hz slope 24 Butterworth");
    assert_eq!(at(&[("hp_slope", 24.0), ("hp_type", 1.0)]), 1244, "hp 80 Hz slope 24 Linkwitz-Riley");
    assert_eq!(at(&[]), 0, "both slopes 0");
    assert_eq!(at(&[("hp_slope", 12.0)]), 623, "hp 80 Hz slope 12 Butterworth");
    // Both sides add in ms before the frames.
    let ms = wl_dsp::settle::ring_ms(&shape(24.0, Alignment::Butterworth), 80.0, SR)
        + wl_dsp::settle::ring_ms(&shape(12.0, Alignment::LinkwitzRiley), 8000.0, SR);
    assert_eq!(at(&[("hp_slope", 24.0), ("lp_slope", 12.0), ("lp_type", 1.0), ("lp_hz", 8000.0)]), wl_dsp::settle::frames(ms, SR));
    // It reads the targets: a set_param counts before any audio runs.
    let mut m = make(1);
    m.set_param(HP_SLOPE, 24.0);
    assert_eq!(m.settle_samples(), 1150);
    m.set_param(HP_HZ, 160.0);
    let want = wl_dsp::settle::frames(wl_dsp::settle::ring_ms(&shape(24.0, Alignment::Butterworth), 160.0, SR), SR);
    assert_eq!(m.settle_samples(), want);
}

#[test]
fn cut_adopt_bit_exact() {
    let pairs = slope_type_pairs();
    for (i, &(hp_slope, hp_type)) in pairs.iter().enumerate() {
        // (5 i + 7) mod 18 visits every pair on the lp side too.
        let (lp_slope, lp_type) = pairs[(i * 5 + 7) % pairs.len()];
        for channels in [1, 2] {
            let params =
                [("hp_hz", 120.0), ("hp_slope", hp_slope), ("hp_type", hp_type), ("lp_hz", 6000.0), ("lp_slope", lp_slope), ("lp_type", lp_type)];
            let what = format!("{channels} ch, hp {hp_slope}/{hp_type}, lp {lp_slope}/{lp_type}");
            let mut a = loaded(channels, &params);
            let (mut l, mut r) = (program(1 + i as u64, 2 * SR as usize), program(50 + i as u64, 2 * SR as usize));
            run_blocks(&mut a, &mut l, &mut r, channels);
            let mut b = loaded(channels, &params);
            assert!(b.adopt_state(&a), "{what}: adopt");
            assert_eq!(a.meter(), b.meter(), "{what}");
            let (mut la, mut ra) = (program(7 + i as u64, SR as usize), program(70 + i as u64, SR as usize));
            let (mut lb, mut rb) = (la.clone(), ra.clone());
            run_blocks(&mut a, &mut la, &mut ra, channels);
            run_blocks(&mut b, &mut lb, &mut rb, channels);
            assert!(la == lb, "{what}: left differs after adopt");
            assert!(channels == 1 || ra == rb, "{what}: right differs after adopt");
            assert_eq!(a.meter(), b.meter(), "{what}");
        }
    }
    // The same structure with other corners: b plays its own curve, within SETTLE_EPS of a fresh b after its settle.
    for (hp_slope, hp_type, lp_slope, lp_type) in [(24.0, 0.0, 12.0, 0.0), (48.0, 1.0, 24.0, 1.0), (12.0, 0.0, 0.0, 0.0), (96.0, 0.0, 72.0, 1.0)] {
        let with = |hp: f64, lp: f64| [("hp_hz", hp), ("hp_slope", hp_slope), ("hp_type", hp_type), ("lp_hz", lp), ("lp_slope", lp_slope), ("lp_type", lp_type)];
        let what = format!("hp {hp_slope}/{hp_type}, lp {lp_slope}/{lp_type}");
        let mut a = loaded(2, &with(100.0, 9000.0));
        let mut fresh = loaded(2, &with(140.0, 7000.0));
        let (l, r) = (program(11, 2 * SR as usize), program(12, 2 * SR as usize));
        let (mut la, mut ra, mut lf, mut rf) = (l.clone(), r.clone(), l, r);
        run_blocks(&mut a, &mut la, &mut ra, 2);
        run_blocks(&mut fresh, &mut lf, &mut rf, 2);
        let mut b = loaded(2, &with(140.0, 7000.0));
        assert!(b.adopt_state(&a), "{what}: adopt with other corners");
        let settle = b.settle_samples() as usize;
        let (mut lb, mut rb) = (program(13, SR as usize), program(14, SR as usize));
        let (mut lf, mut rf) = (lb.clone(), rb.clone());
        run_blocks(&mut b, &mut lb, &mut rb, 2);
        run_blocks(&mut fresh, &mut lf, &mut rf, 2);
        for (got, want) in [(&lb, &lf), (&rb, &rf)] {
            for n in settle..want.len() {
                let peak = want[n.saturating_sub(479)..=n].iter().fold(0.0f32, |m, v| m.max(v.abs())) as f64;
                let err = (got[n] - want[n]).abs() as f64;
                assert!(err <= wl_dsp::settle::SETTLE_EPS * peak, "{what}: sample {n} (settle {settle}) off by {err}, peak {peak}");
            }
        }
    }
}

#[test]
fn cut_trim_gain_adopt_other_type_refused() {
    use wl_dsp::modules::{gain::Gain, trim::Trim};
    let config = ProcessConfig { sample_rate: SR, max_block: 1024, channels: 2, stereo: wl_dsp::model::StereoMode::Linked };
    let prepared = |mut m: Box<dyn Module>| {
        m.prepare(&config).unwrap();
        m
    };
    let make_of = |kind: usize| -> Box<dyn Module> {
        match kind {
            0 => {
                let mut m = prepared(Box::new(Cut::new()));
                m.load_state(&state(&[("hp_slope", num(24.0)), ("lp_slope", num(12.0)), ("lp_hz", num(5000.0))])).unwrap();
                m
            }
            1 => {
                let mut m = prepared(Box::new(Trim::new()));
                m.load_state(&state(&[("gain_db", num(-6.0)), ("invert", num(2.0))])).unwrap();
                m
            }
            _ => {
                let mut m = prepared(Box::new(Gain::new()));
                m.load_state(&state(&[("gain_db", num(-9.0))])).unwrap();
                m
            }
        }
    };
    for to in 0..3 {
        for from in (0..3).filter(|&f| f != to) {
            let mut a = make_of(from);
            let (mut l, mut r) = (program(5, SR as usize), program(6, SR as usize));
            run_blocks(a.as_mut(), &mut l, &mut r, 2);
            let mut b = make_of(to);
            assert!(!b.adopt_state(a.as_ref()), "type {to} adopted from type {from}");
            let mut twin = make_of(to);
            let (mut lb, mut rb) = (program(8, SR as usize), program(9, SR as usize));
            let (mut lt, mut rt) = (lb.clone(), rb.clone());
            run_blocks(b.as_mut(), &mut lb, &mut rb, 2);
            run_blocks(twin.as_mut(), &mut lt, &mut rt, 2);
            assert!(lb == lt && rb == rt, "type {to} changed by a refused adopt from type {from}");
        }
    }
}

#[test]
fn cut_adopt_refused_during_warm_start() {
    let base = [("hp_slope", 12.0), ("lp_slope", 24.0), ("lp_hz", 6000.0)];
    // (param, value, frames run after the set_param): pending (not started), warm-up, fade, on both sides and types.
    let changes: [(usize, f32, usize); 7] = [
        (HP_SLOPE, 24.0, 0),
        (HP_SLOPE, 24.0, 1000),
        (HP_SLOPE, 24.0, WARM + FADE / 2),
        (HP_TYPE, 1.0, 2000),
        (LP_SLOPE, 0.0, 1000),
        (LP_TYPE, 1.0, WARM + 100),
        (LP_SLOPE, 48.0, 0),
    ];
    for (index, value, after) in changes {
        let what = format!("param {index} to {value}, {after} frames after");
        // From in a change: refused, b unchanged.
        let mut a = loaded(2, &base);
        let (mut l, mut r) = (program(21, SR as usize), program(22, SR as usize));
        run_blocks(&mut a, &mut l, &mut r, 2);
        a.set_param(index, value);
        let (mut l, mut r) = (program(23, after), program(24, after));
        run_blocks(&mut a, &mut l, &mut r, 2);
        for params in [base.to_vec(), { let mut p = base.to_vec(); p.push((["hp_hz", "hp_slope", "lp_hz", "lp_slope", "hp_type", "lp_type"][index], value as f64)); p }] {
            let mut b = loaded(2, &params);
            assert!(!b.adopt_state(&a), "{what}: adopted from an instance in a change");
            assert_same_next_second(&mut b, &mut loaded(2, &params), 2, &what);
        }
        // Self in a change: refused, self unchanged.
        let mut idle = loaded(2, &base);
        let (mut l, mut r) = (program(25, SR as usize), program(26, SR as usize));
        run_blocks(&mut idle, &mut l, &mut r, 2);
        let in_change = || {
            let mut b = loaded(2, &base);
            b.set_param(index, value);
            let (mut l, mut r) = (program(27, after), program(28, after));
            run_blocks(&mut b, &mut l, &mut r, 2);
            b
        };
        let (mut b, mut twin) = (in_change(), in_change());
        assert!(!b.adopt_state(&idle), "{what}: adopted into an instance in a change");
        assert_same_next_second(&mut b, &mut twin, 2, &what);
    }
}

#[test]
fn cut_adopt_refused_while_corner_moves() {
    let base = [("hp_slope", 24.0), ("lp_slope", 24.0), ("lp_hz", 8000.0)];
    for (index, hz, after) in [(HP_HZ, 200.0f32, 0usize), (HP_HZ, 200.0, 100), (LP_HZ, 4000.0, 900), (HP_HZ, 60.0, 400)] {
        let what = format!("param {index} to {hz}, {after} frames after");
        let mut a = loaded(2, &base);
        let (mut l, mut r) = (program(31, SR as usize), program(32, SR as usize));
        run_blocks(&mut a, &mut l, &mut r, 2);
        a.set_param(index, hz);
        let (mut l, mut r) = (program(33, after), program(34, after));
        run_blocks(&mut a, &mut l, &mut r, 2);
        let mut params = base.to_vec();
        params.push((if index == HP_HZ { "hp_hz" } else { "lp_hz" }, hz as f64));
        let mut b = loaded(2, &params);
        assert!(!b.adopt_state(&a), "{what}: adopted from a moving corner");
        assert_same_next_second(&mut b, &mut loaded(2, &params), 2, &what);
        // Once the corner has arrived, the same pair adopts.
        let (mut l, mut r) = (program(35, SR as usize), program(36, SR as usize));
        run_blocks(&mut a, &mut l, &mut r, 2);
        assert!(loaded(2, &params).adopt_state(&a), "{what}: refused after the corner arrived");
    }
}

#[test]
fn cut_adopt_allocation_free() {
    let params = [("hp_slope", 96.0), ("hp_type", 1.0), ("lp_slope", 72.0), ("lp_hz", 9000.0)];
    let mut a = loaded(2, &params);
    let (mut l, mut r) = (program(41, SR as usize), program(42, SR as usize));
    run_blocks(&mut a, &mut l, &mut r, 2);
    let mut b = loaded(2, &params);
    let mut ok = false;
    assert_eq!(heap_ops_during(|| ok = b.adopt_state(&a)), 0, "adopt allocated");
    assert!(ok);
    let mut other = loaded(2, &[("hp_slope", 12.0)]);
    let mut refused = true;
    assert_eq!(heap_ops_during(|| refused = !other.adopt_state(&a)), 0, "a refused adopt allocated");
    assert!(refused);
}
