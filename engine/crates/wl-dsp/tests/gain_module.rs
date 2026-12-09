//! The gain module through the Module trait and the Registry (dsp/CONTRACT.md, Gain module).
use wl_dsp::error::DspError;
use wl_dsp::model::{ParamMap, ParamValue};
use wl_dsp::module::{BlockIo, KeyInput, Module, ProcessConfig, Registry};
use wl_dsp::modules::register_builtin;

const SR: u32 = 48_000;

fn make(channels: usize) -> Box<dyn Module> {
    let mut registry = Registry::new();
    register_builtin(&mut registry);
    let mut m = registry.create("gain").expect("gain is registered");
    m.prepare(&ProcessConfig { sample_rate: SR, max_block: 1024, channels, stereo: wl_dsp::model::StereoMode::Linked }).unwrap();
    m
}

fn run_mono(m: &mut Box<dyn Module>, audio: &mut [f32]) {
    let mut io = BlockIo { left: audio, right: None, key: KeyInput::Own };
    m.process(&mut io);
}

mod common;
use common::lin;

#[test]
fn registry_lists_gain_and_describes_one_parameter() {
    let mut registry = Registry::new();
    register_builtin(&mut registry);
    assert_eq!(registry.type_ids().collect::<Vec<_>>(), ["compressor", "cut", "delay", "eq", "gain", "gate", "limiter", "reverb", "trim"]);
    let m = make(1);
    let info = m.params();
    assert_eq!(info.len(), 1);
    assert_eq!((info[0].name, info[0].min, info[0].max, info[0].default), ("gain_db", -90.0, 24.0, 0.0));
    assert_eq!(m.latency_samples(), 0);
    assert_eq!(m.param(0), 0.0);
}

#[test]
fn default_gain_passes_audio_unchanged() {
    let mut m = make(1);
    let mut audio = [0.25, -0.5, 1.0];
    run_mono(&mut m, &mut audio);
    assert_eq!(audio, [0.25, -0.5, 1.0]);
}

#[test]
fn a_stepped_parameter_makes_no_output_step_and_lands_exactly() {
    let mut m = make(1);
    m.set_param(0, -20.0);
    assert_eq!(m.param(0), -20.0);
    let mut audio = vec![1.0f32; 1024];
    run_mono(&mut m, &mut audio);
    let worst = audio.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
    assert!(worst < 0.01, "largest step between samples was {worst}");
    assert!(audio[0] > 0.99, "ramp starts near the old gain");
    // 20 ms at 48 kHz is 960 samples
    assert_eq!(audio[959], lin(-20.0));
    assert_eq!(audio[1023], lin(-20.0));
    let mut next = [1.0f32; 8];
    run_mono(&mut m, &mut next);
    assert!(next.iter().all(|v| *v == lin(-20.0)));
}

#[test]
fn a_ramp_continues_across_blocks() {
    let mut m = make(1);
    m.set_param(0, 12.0);
    let mut out = Vec::new();
    for _ in 0..16 {
        let mut block = [1.0f32; 64];
        run_mono(&mut m, &mut block);
        out.extend_from_slice(&block);
    }
    let worst = out.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
    assert!(worst < 0.01, "step {worst}");
    assert_eq!(out[1023], lin(12.0));
}

#[test]
fn minus_ninety_is_silence_and_ramps_there_smoothly() {
    let mut m = make(1);
    m.set_param(0, -90.0);
    let mut audio = vec![1.0f32; 1200];
    run_mono(&mut m, &mut audio);
    let worst = audio.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
    assert!(worst < 0.02, "step {worst}"); // 90 dB over 20 ms: about 0.011 at the start
    assert!(audio[959..].iter().all(|v| *v == 0.0));
    m.set_param(0, -200.0);
    assert_eq!(m.param(0), -90.0);
}

#[test]
fn values_clamp_and_bad_input_is_ignored() {
    let mut m = make(1);
    m.set_param(0, 100.0);
    assert_eq!(m.param(0), 24.0);
    m.set_param(0, f32::NAN);
    m.set_param(0, f32::INFINITY);
    assert_eq!(m.param(0), 24.0);
    m.set_param(7, 3.0); // no such index: no panic, no change
    assert_eq!(m.param(0), 24.0);
    assert_eq!(m.param(7), 0.0);
}

#[test]
fn stereo_applies_the_same_gain_to_both_channels_and_ignores_the_key() {
    let mut m = make(2);
    m.set_param(0, -6.0);
    m.reset();
    let mut left = [1.0f32; 16];
    let mut right = [-2.0f32; 16];
    let key = [0.0f32; 16];
    let mut io = BlockIo { left: &mut left, right: Some(&mut right), key: KeyInput::External(&key) };
    m.process(&mut io);
    assert!(left.iter().all(|v| *v == lin(-6.0)));
    assert!(right.iter().all(|v| *v == -2.0 * lin(-6.0)));
    let mut l = [1.0f32; 4];
    let mut r = [1.0f32; 4];
    let mut io = BlockIo { left: &mut l, right: Some(&mut r), key: KeyInput::Lost };
    m.process(&mut io);
    assert_eq!((l[0], r[3]), (lin(-6.0), lin(-6.0)));
}

#[test]
fn reset_settles_the_smoother_and_keeps_the_parameter() {
    let mut m = make(1);
    m.set_param(0, -30.0);
    let mut audio = [1.0f32; 4];
    run_mono(&mut m, &mut audio);
    assert!(audio[3] > lin(-30.0));
    m.reset();
    assert_eq!(m.param(0), -30.0);
    let mut audio = [1.0f32; 4];
    run_mono(&mut m, &mut audio);
    assert!(audio.iter().all(|v| *v == lin(-30.0)));
}

fn stale_segment_module(channels: usize) -> Box<dyn Module> {
    // Park the gain mid-segment on its way to silence, so a stale segment would be running.
    let mut m = make(channels);
    let mut state = ParamMap::new();
    state.insert("gain_db".to_string(), ParamValue::Number(24.0));
    m.load_state(&state).unwrap();
    run_mono(&mut m, &mut [1.0f32; 4]);
    m.set_param(0, -90.0);
    run_mono(&mut m, &mut [1.0f32; 15]);
    m
}

#[test]
fn after_reset_the_output_is_exactly_the_target_level_with_no_stale_segment() {
    for target in [24.0f32, -12.0, 0.0] {
        let mut m = stale_segment_module(1);
        m.set_param(0, target);
        m.reset();
        let mut audio = [1.0f32; 64];
        run_mono(&mut m, &mut audio);
        assert!(audio.iter().all(|v| *v == lin(target)), "target {target}: {:?}", &audio[..4]);
    }
}

#[test]
fn after_load_state_the_output_is_exactly_the_loaded_level_with_no_stale_segment() {
    let mut m = stale_segment_module(1);
    let mut state = ParamMap::new();
    state.insert("gain_db".to_string(), ParamValue::Number(24.0));
    m.load_state(&state).unwrap();
    let mut audio = [1.0f32; 64];
    run_mono(&mut m, &mut audio);
    assert!(audio.iter().all(|v| *v == lin(24.0)), "{:?}", &audio[..4]);
}

#[test]
fn non_finite_audio_and_empty_blocks_do_not_panic() {
    let mut m = make(2);
    m.set_param(0, -10.0);
    let mut l = [f32::NAN, f32::INFINITY, 1.0];
    let mut r = [f32::NEG_INFINITY, 0.0, 1.0];
    let mut io = BlockIo { left: &mut l, right: Some(&mut r), key: KeyInput::Own };
    m.process(&mut io);
    let mut empty: [f32; 0] = [];
    run_mono(&mut m, &mut empty);
    // a right channel shorter than the left must not panic either
    let mut l = [1.0f32; 4];
    let mut r = [1.0f32; 2];
    let mut io = BlockIo { left: &mut l, right: Some(&mut r), key: KeyInput::Own };
    m.process(&mut io);
}

#[test]
fn save_and_load_state_round_trip_with_no_ramp() {
    let mut m = make(1);
    let mut state = ParamMap::new();
    state.insert("gain_db".to_string(), ParamValue::Number(-12.5));
    m.load_state(&state).unwrap();
    assert_eq!(m.param(0), -12.5);
    let mut audio = [1.0f32; 2];
    run_mono(&mut m, &mut audio);
    assert_eq!(audio[0], lin(-12.5));
    assert_eq!(m.save_state(), state);
    let mut other = make(1);
    other.load_state(&m.save_state()).unwrap();
    assert_eq!(other.param(0), -12.5);
}

#[test]
fn load_state_clamps_and_accepts_empty() {
    let mut m = make(1);
    let mut state = ParamMap::new();
    state.insert("gain_db".to_string(), ParamValue::Number(500.0));
    m.load_state(&state).unwrap();
    assert_eq!(m.param(0), 24.0);
    m.load_state(&ParamMap::new()).unwrap();
    assert_eq!(m.param(0), 24.0);
}

#[test]
fn load_state_rejects_bad_state_and_changes_nothing() {
    let mut m = make(1);
    m.set_param(0, -3.0);
    m.reset();
    let bad: Vec<ParamMap> = vec![
        [("volume".to_string(), ParamValue::Number(1.0))].into(),
        [("gain_db".to_string(), ParamValue::Number(f64::NAN))].into(),
        [("gain_db".to_string(), ParamValue::Number(f64::INFINITY))].into(),
        [("gain_db".to_string(), ParamValue::Number(1e300))].into(),
        [("gain_db".to_string(), ParamValue::Flag(true))].into(),
        [("gain_db".to_string(), ParamValue::Text("loud".to_string()))].into(),
        [("gain_db".to_string(), ParamValue::Number(5.0)), ("volume".to_string(), ParamValue::Number(1.0))].into(),
    ];
    for state in bad {
        let err = m.load_state(&state).expect_err("must reject");
        assert!(matches!(err, DspError::UnknownParam { .. } | DspError::BadValue { .. }), "{err:?}");
        assert_eq!(m.param(0), -3.0);
    }
}

#[test]
fn prepare_rejects_impossible_configs() {
    let mut registry = Registry::new();
    register_builtin(&mut registry);
    for (sample_rate, max_block, channels) in [(0, 64, 1), (SR, 0, 1), (SR, 1025, 1), (SR, 64, 0), (SR, 64, 3)] {
        let mut m = registry.create("gain").unwrap();
        let err = m.prepare(&ProcessConfig { sample_rate, max_block, channels, stereo: wl_dsp::model::StereoMode::Linked }).expect_err("must reject");
        assert!(matches!(err, DspError::ModulePrepareFailed { .. }), "{err:?}");
    }
}

fn ramp_up_output(chunks: &[usize]) -> Vec<f32> {
    let mut m = make(1);
    m.set_param(0, -60.0);
    let mut out = Vec::new();
    for &n in chunks {
        let mut audio = vec![1.0f32; n];
        run_mono(&mut m, &mut audio);
        out.extend(audio);
    }
    out
}

#[test]
fn a_ramp_is_linear_between_16_sample_segments_so_it_needs_no_per_sample_powf() {
    // dB to gain is converted once per 16 samples; inside a segment the gain moves by one constant step.
    let out = ramp_up_output(&[1024]);
    let mut previous = 1.0f32;
    let diffs: Vec<f32> = out.iter().map(|&s| { let d = s - previous; previous = s; d }).collect();
    for segment in 0..60 {
        let steps = &diffs[segment * 16..segment * 16 + 16];
        for step in steps {
            assert!((step - steps[0]).abs() <= steps[0].abs() * 1e-3 + 3e-6, "segment {segment}: {steps:?}");
        }
    }
    assert!(out[0] < 1.0 && out[0] > 0.99);
    assert_eq!(out[959], lin(-60.0));
}

#[test]
fn a_ramp_does_not_depend_on_how_the_host_splits_the_blocks() {
    let whole = ramp_up_output(&[1024]);
    let split = ramp_up_output(&[7, 100, 1, 300, 16, 600]);
    assert_eq!(whole, split);
}

#[test]
fn a_new_target_mid_ramp_and_mid_segment_makes_no_step() {
    let mut m = make(1);
    m.set_param(0, -40.0);
    let mut first = vec![1.0f32; 405];
    run_mono(&mut m, &mut first);
    m.set_param(0, 12.0);
    let mut second = vec![1.0f32; 2000];
    run_mono(&mut m, &mut second);
    let all: Vec<f32> = first.iter().chain(second.iter()).copied().collect();
    let worst = all.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
    assert!(worst < 0.02, "largest step {worst}");
    assert_eq!(*all.last().unwrap(), lin(12.0));
}

#[test]
fn a_ramp_down_to_silence_lands_on_exact_zero_and_back_up_without_a_step() {
    let mut m = make(1);
    m.set_param(0, -90.0);
    let mut audio = vec![1.0f32; 1500];
    run_mono(&mut m, &mut audio);
    assert_eq!(audio[1499], 0.0);
    assert!(audio.windows(2).all(|w| (w[1] - w[0]).abs() < 0.01));
    m.set_param(0, 0.0);
    let mut up = vec![1.0f32; 1500];
    run_mono(&mut m, &mut up);
    assert!(up[0] < 0.01);
    assert_eq!(up[1499], 1.0);
    assert!(up.windows(2).all(|w| (w[1] - w[0]).abs() < 0.01));
}

#[test]
fn a_ramp_after_load_state_starts_from_the_loaded_gain() {
    let mut m = make(1);
    let mut state = ParamMap::new();
    state.insert("gain_db".to_string(), ParamValue::Number(-20.0));
    m.load_state(&state).unwrap();
    m.set_param(0, -10.0);
    let mut audio = vec![1.0f32; 1024];
    run_mono(&mut m, &mut audio);
    assert!((audio[0] - lin(-20.0)).abs() < 0.01, "first sample {}", audio[0]);
    assert_eq!(audio[1023], lin(-10.0));
}