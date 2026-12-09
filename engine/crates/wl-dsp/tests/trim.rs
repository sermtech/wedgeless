//! The trim module through the Module trait (dsp/CONTRACT.md, Phase 2 modules, trim).
use wl_dsp::error::DspError;
use wl_dsp::model::{ParamMap, ParamValue};
use wl_dsp::module::{BlockIo, KeyInput, Module, ProcessConfig};
use wl_dsp::modules::trim::Trim;

mod common;
use common::{heap_ops_during, lin, max_step as worst_step, state};

const SR: u32 = 48_000;

fn make(channels: usize) -> Trim {
    let mut m = Trim::new();
    m.prepare(&ProcessConfig { sample_rate: SR, max_block: 1024, channels, stereo: wl_dsp::model::StereoMode::Linked }).unwrap();
    m
}

fn run_mono(m: &mut Trim, audio: &mut [f32]) {
    let mut io = BlockIo { left: audio, right: None, key: KeyInput::Own };
    m.process(&mut io);
}

#[test]
fn trim_describes_two_params_with_zero_latency_and_a_discrete_invert() {
    let m = make(1);
    let info = m.params();
    assert_eq!(info.len(), 2);
    assert_eq!((info[0].name, info[0].min, info[0].max, info[0].default), ("gain_db", -24.0, 24.0, 0.0));
    assert_eq!((info[1].name, info[1].min, info[1].max, info[1].default), ("invert", 0.0, 3.0, 0.0));
    assert_eq!(m.param_steps(0), &[] as &[f32]);
    assert_eq!(m.param_steps(1), &[0.0, 1.0, 2.0, 3.0]);
    assert_eq!(m.latency_samples(), 0);
    assert_eq!(m.type_version(), 1);
    assert!(m.flavors().is_empty());
}

#[test]
fn default_trim_passes_audio_bit_exact_mono_and_stereo() {
    let mut m = make(2);
    let src: Vec<f32> = (0..300).map(|i| ((i * 7919) % 2001) as f32 / 1000.0 - 1.0).collect();
    let mut left = src.clone();
    let mut right: Vec<f32> = src.iter().map(|v| -v * 0.37).collect();
    let right_before = right.clone();
    let mut io = BlockIo { left: &mut left, right: Some(&mut right), key: KeyInput::Own };
    m.process(&mut io);
    assert_eq!(left, src);
    assert_eq!(right, right_before);
}

#[test]
fn a_gain_change_ramps_over_20_ms_without_a_step_and_lands_exactly() {
    let mut m = make(1);
    m.set_param(0, -18.0);
    assert_eq!(m.param(0), -18.0);
    let mut audio = vec![1.0f32; 1200];
    run_mono(&mut m, &mut audio);
    assert!(worst_step(&audio) < 0.01, "step {}", worst_step(&audio));
    assert!(audio[0] > 0.99, "starts near the old gain");
    assert_eq!(audio[959], lin(-18.0));
    assert_eq!(audio[1199], lin(-18.0));
}

#[test]
fn a_gain_ramp_does_not_depend_on_how_the_host_splits_the_blocks() {
    let run = |chunks: &[usize]| {
        let mut m = make(1);
        m.set_param(0, 20.0);
        let mut out = Vec::new();
        for &n in chunks {
            let mut audio = vec![1.0f32; n];
            run_mono(&mut m, &mut audio);
            out.extend(audio);
        }
        out
    };
    assert_eq!(run(&[1100]), run(&[7, 100, 1, 300, 16, 676]));
}

#[test]
fn a_gain_ramp_is_linear_between_16_sample_segments_so_it_needs_no_per_sample_powf() {
    let mut m = make(1);
    m.set_param(0, -24.0);
    let mut out = vec![1.0f32; 1024];
    run_mono(&mut m, &mut out);
    let mut previous = 1.0f32;
    let diffs: Vec<f32> = out.iter().map(|&s| { let d = s - previous; previous = s; d }).collect();
    for segment in 0..60 {
        let steps = &diffs[segment * 16..segment * 16 + 16];
        for step in steps {
            assert!((step - steps[0]).abs() <= steps[0].abs() * 1e-3 + 3e-6, "segment {segment}: {steps:?}");
        }
    }
}

#[test]
fn a_new_gain_target_mid_ramp_makes_no_step() {
    let mut m = make(1);
    m.set_param(0, -20.0);
    let mut first = vec![1.0f32; 405];
    run_mono(&mut m, &mut first);
    m.set_param(0, 12.0);
    let mut second = vec![1.0f32; 2000];
    run_mono(&mut m, &mut second);
    let all: Vec<f32> = first.iter().chain(second.iter()).copied().collect();
    assert!(worst_step(&all) < 0.02, "largest step {}", worst_step(&all));
    assert_eq!(*all.last().unwrap(), lin(12.0));
}

#[test]
fn inverting_ramps_the_polarity_through_zero_over_10_ms_with_no_click_and_back() {
    let mut m = make(1);
    m.set_param(1, 1.0);
    assert_eq!(m.param(1), 1.0);
    let mut audio = vec![1.0f32; 600];
    run_mono(&mut m, &mut audio);
    assert!(worst_step(&audio) < 0.005, "step {}", worst_step(&audio));
    assert!(audio[0] > 0.99);
    assert!(audio[..480].windows(2).all(|w| w[1] < w[0]), "passes through zero monotonically");
    assert!(audio.iter().any(|v| v.abs() < 0.01), "reaches zero");
    // 10 ms at 48 kHz is 480 samples
    assert_eq!(audio[479], -1.0);
    assert_eq!(audio[599], -1.0);
    m.set_param(1, 0.0);
    let mut back = vec![1.0f32; 600];
    run_mono(&mut m, &mut back);
    assert!(worst_step(&back) < 0.005);
    assert!(back[0] < -0.99);
    assert_eq!(back[479], 1.0);
}

#[test]
fn inversion_applies_to_both_channels_together_with_the_gain() {
    let mut m = make(2);
    let mut s = ParamMap::new();
    s.insert("gain_db".to_string(), ParamValue::Number(-6.0));
    s.insert("invert".to_string(), ParamValue::Number(1.0));
    m.load_state(&s).unwrap();
    let mut left = [1.0f32; 32];
    let mut right = [-2.0f32; 32];
    let mut io = BlockIo { left: &mut left, right: Some(&mut right), key: KeyInput::Lost };
    m.process(&mut io);
    assert!(left.iter().all(|v| *v == -lin(-6.0)));
    assert!(right.iter().all(|v| *v == 2.0 * lin(-6.0)));
}

#[test]
fn set_param_clamps_rounds_invert_to_a_step_with_ties_up_and_ignores_bad_input() {
    let mut m = make(1);
    m.set_param(0, 100.0);
    assert_eq!(m.param(0), 24.0);
    m.set_param(0, -100.0);
    assert_eq!(m.param(0), -24.0);
    m.set_param(0, f32::NAN);
    m.set_param(0, f32::INFINITY);
    assert_eq!(m.param(0), -24.0);
    for (set, expect) in [(0.49, 0.0), (0.5, 1.0), (1.49, 1.0), (1.5, 2.0), (2.5, 3.0), (9.0, 3.0), (-4.0, 0.0), (2.0, 2.0)] {
        m.set_param(1, set);
        assert_eq!(m.param(1), expect, "set {set}");
    }
    m.set_param(1, f32::NAN);
    assert_eq!(m.param(1), 2.0);
    m.set_param(5, 3.0);
    assert_eq!(m.param(5), 0.0);
}

#[test]
fn reset_keeps_parameters_and_leaves_no_stale_ramp() {
    let mut m = make(1);
    m.set_param(0, 12.0);
    m.set_param(1, 1.0);
    run_mono(&mut m, &mut [1.0f32; 21]);
    m.reset();
    assert_eq!((m.param(0), m.param(1)), (12.0, 1.0));
    let mut audio = [1.0f32; 64];
    run_mono(&mut m, &mut audio);
    assert!(audio.iter().all(|v| *v == -lin(12.0)), "{:?}", &audio[..4]);
}

#[test]
fn non_finite_input_does_not_panic_and_the_next_finite_block_is_clean() {
    let mut m = make(2);
    m.set_param(0, -10.0);
    m.set_param(1, 1.0);
    let mut l = [f32::NAN, f32::INFINITY, 1.0];
    let mut r = [f32::NEG_INFINITY, 0.0, 1.0];
    let mut io = BlockIo { left: &mut l, right: Some(&mut r), key: KeyInput::Own };
    m.process(&mut io);
    let mut empty: [f32; 0] = [];
    let mut io = BlockIo { left: &mut empty, right: None, key: KeyInput::Own };
    m.process(&mut io);
    m.reset();
    let mut l = [1.0f32; 8];
    let mut r = [1.0f32; 8];
    let mut io = BlockIo { left: &mut l, right: Some(&mut r), key: KeyInput::Own };
    m.process(&mut io);
    assert!(l.iter().chain(r.iter()).all(|v| *v == -lin(-10.0)));
    // a right channel shorter than the left must not panic either
    let mut l = [1.0f32; 4];
    let mut r = [1.0f32; 2];
    let mut io = BlockIo { left: &mut l, right: Some(&mut r), key: KeyInput::Own };
    m.process(&mut io);
}

#[test]
fn save_and_load_state_round_trip_with_no_ramp() {
    let mut m = make(1);
    m.load_state(&state(&[("gain_db", ParamValue::Number(-12.5)), ("invert", ParamValue::Number(1.0))])).unwrap();
    assert_eq!((m.param(0), m.param(1)), (-12.5, 1.0));
    let mut audio = [1.0f32; 2];
    run_mono(&mut m, &mut audio);
    assert_eq!(audio[0], -lin(-12.5));
    let saved = m.save_state();
    let mut other = make(1);
    other.load_state(&saved).unwrap();
    assert_eq!((other.param(0), other.param(1)), (-12.5, 1.0));
    assert_eq!(other.save_state(), saved);
}

#[test]
fn load_state_clamps_rounds_discrete_values_and_accepts_empty_or_partial() {
    let mut m = make(1);
    m.load_state(&state(&[("gain_db", ParamValue::Number(500.0)), ("invert", ParamValue::Number(0.5))])).unwrap();
    assert_eq!((m.param(0), m.param(1)), (24.0, 1.0));
    m.load_state(&ParamMap::new()).unwrap();
    assert_eq!((m.param(0), m.param(1)), (24.0, 1.0));
    m.load_state(&state(&[("invert", ParamValue::Number(0.3))])).unwrap();
    assert_eq!((m.param(0), m.param(1)), (24.0, 0.0));
}

#[test]
fn load_state_rejects_bad_state_and_changes_nothing() {
    let mut m = make(1);
    m.set_param(0, -3.0);
    m.set_param(1, 1.0);
    m.reset();
    let n = |v: f64| ParamValue::Number(v);
    let bad: Vec<ParamMap> = vec![
        state(&[("volume", n(1.0))]),
        state(&[("gain_db", n(f64::NAN))]),
        state(&[("gain_db", n(f64::INFINITY))]),
        state(&[("gain_db", n(1e300))]),
        state(&[("invert", n(f64::NAN))]),
        state(&[("invert", ParamValue::Flag(true))]),
        state(&[("gain_db", ParamValue::Text("loud".to_string()))]),
        state(&[("gain_db", n(5.0)), ("invert", n(0.0)), ("volume", n(1.0))]),
        state(&[("gain_db", n(5.0)), ("invert", ParamValue::Flag(false))]),
    ];
    for bad_state in bad {
        let err = m.load_state(&bad_state).expect_err("must reject");
        assert!(matches!(err, DspError::UnknownParam { .. } | DspError::BadValue { .. }), "{err:?}");
        assert_eq!((m.param(0), m.param(1)), (-3.0, 1.0), "changed by {bad_state:?}");
    }
}

#[test]
fn prepare_rejects_impossible_configs() {
    for (sample_rate, max_block, channels) in [(0, 64, 1), (SR, 0, 1), (SR, 1025, 1), (SR, 64, 0), (SR, 64, 3)] {
        let err = Trim::new().prepare(&ProcessConfig { sample_rate, max_block, channels, stereo: wl_dsp::model::StereoMode::Linked }).expect_err("must reject");
        assert!(matches!(err, DspError::ModulePrepareFailed { .. }), "{err:?}");
    }
}

#[test]
fn process_allocates_and_frees_nothing_while_gain_and_polarity_ramp() {
    let mut m = make(2);
    let mut left = vec![0.5f32; 1024];
    let mut right = vec![-0.5f32; 1024];
    let ops = heap_ops_during(|| {
        for step in 0..40 {
            m.set_param(0, if step % 2 == 0 { -20.0 } else { 15.0 });
            m.set_param(1, (step % 3 == 0) as u8 as f32);
            let mut io = BlockIo { left: &mut left[..97 + step], right: Some(&mut right[..97 + step]), key: KeyInput::Own };
            m.process(&mut io);
        }
        m.reset();
        run_mono(&mut m, &mut left[..64]);
    });
    assert_eq!(ops, 0);
}
/// The trim as it was before 2026-11-24 (invert 0 or 1 on both channels), copied with its gain segments.
mod legacy {
    use wl_dsp::module::nearest_step;
    use wl_dsp::smooth::{GAIN_SEGMENT, SmoothKind, Smoother};

    fn db_to_gain(db: f32) -> f32 {
        10f32.powf(db / 20.0)
    }

    struct Segments {
        at: f32,
        gain: f32,
        left: usize,
        step: f32,
        end_at: f32,
        end_gain: f32,
    }

    impl Segments {
        fn new(at: f32) -> Self {
            Self { at, gain: db_to_gain(at), left: 0, step: 0.0, end_at: at, end_gain: 0.0 }
        }

        fn is_idle(&self, smoother: &Smoother) -> bool {
            self.left == 0 && smoother.is_settled() && smoother.current() == self.at
        }

        fn next(&mut self, smoother: &mut Smoother) -> f32 {
            if self.left == 0 {
                if smoother.current() != self.at {
                    self.at = smoother.current();
                    self.gain = db_to_gain(self.at);
                }
                if smoother.is_settled() {
                    return self.gain;
                }
                self.end_at = smoother.advance_segment();
                self.end_gain = db_to_gain(self.end_at);
                self.step = (self.end_gain - self.gain) / GAIN_SEGMENT as f32;
                self.left = GAIN_SEGMENT;
            }
            self.left -= 1;
            if self.left == 0 {
                self.gain = self.end_gain;
                self.at = self.end_at;
            } else {
                self.gain += self.step;
            }
            self.gain
        }
    }

    pub struct Trim {
        db: Smoother,
        polarity: Smoother,
        gain: Segments,
    }

    impl Trim {
        pub fn new(sample_rate: u32) -> Self {
            let mut db = Smoother::new(SmoothKind::Linear, 0.0);
            db.prepare(sample_rate, 20.0);
            let mut polarity = Smoother::new(SmoothKind::Linear, 1.0);
            polarity.prepare(sample_rate, 10.0);
            Self { db, polarity, gain: Segments::new(0.0) }
        }

        pub fn set_param(&mut self, index: usize, value: f32) {
            match index {
                0 => self.db.set_target(value.clamp(-24.0, 24.0)),
                _ => self.polarity.set_target(if nearest_step(&[0.0, 1.0], value) >= 0.5 { -1.0 } else { 1.0 }),
            }
        }

        pub fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
            for i in 0..left.len() {
                let (gain, settled) = if self.polarity.is_settled() && self.gain.is_idle(&self.db) {
                    (self.gain.gain * self.polarity.current(), true)
                } else {
                    (self.gain.next(&mut self.db) * self.polarity.next(), false)
                };
                if settled {
                    left[i..].iter_mut().for_each(|s| *s *= gain);
                    right[i..].iter_mut().for_each(|s| *s *= gain);
                    return;
                }
                left[i] *= gain;
                right[i] *= gain;
            }
        }
    }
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

#[test]
fn legacy_invert_0_and_1_are_bit_exact_with_the_old_trim() {
    let mut m = make(2);
    let mut old = legacy::Trim::new(SR);
    let script: [(f32, f32, usize); 10] = [
        (0.0, 0.0, 300),
        (-6.0, 1.0, 97),
        (-6.0, 1.0, 700),
        (12.5, 0.3, 211),
        (12.5, 0.5, 1024),
        (-24.0, 0.7, 5),
        (3.0, 0.0, 900),
        (3.0, 1.0, 1),
        (0.0, 0.49, 640),
        (24.0, 1.0, 1000),
    ];
    let mut seed = 1;
    for (db, invert, frames) in script {
        m.set_param(0, db);
        m.set_param(1, invert);
        old.set_param(0, db);
        old.set_param(1, invert);
        let (mut l, mut r) = (noise(seed, frames), noise(seed + 100, frames));
        let (mut want_l, mut want_r) = (l.clone(), r.clone());
        seed += 1;
        let mut io = BlockIo { left: &mut l, right: Some(&mut r), key: KeyInput::Own };
        m.process(&mut io);
        old.process(&mut want_l, &mut want_r);
        let bits = |v: &[f32]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
        assert_eq!((bits(&l), bits(&r)), (bits(&want_l), bits(&want_r)), "gain {db} invert {invert}");
    }
}

/// A stereo trim run on a full-scale 1 kHz sine on both channels: 480 samples, then this invert, then 1000 more.
fn invert_one_side(invert: f32) -> (Vec<f32>, Vec<f32>, Vec<f32>) {
    let mut m = make(2);
    let input = common::sine(1.0, 1000.0, 0, 1480);
    let (mut l, mut r) = (input.clone(), input.clone());
    let mut io = BlockIo { left: &mut l[..480], right: Some(&mut r[..480]), key: KeyInput::Own };
    m.process(&mut io);
    m.set_param(1, invert);
    assert_eq!(m.param(1), invert);
    let mut io = BlockIo { left: &mut l[480..], right: Some(&mut r[480..]), key: KeyInput::Own };
    m.process(&mut io);
    (input, l, r)
}

#[test]
fn invert_left_or_right_ramps_one_channel_through_zero() {
    for invert in [2.0, 3.0] {
        let (input, l, r) = invert_one_side(invert);
        let (moved, kept) = if invert == 2.0 { (&l, &r) } else { (&r, &l) };
        assert_eq!(kept, &input, "invert {invert}: the other channel is bit-exact through the whole move");
        assert_eq!(moved[..480], input[..480]);
        // 10 ms at 48 kHz is 480 samples: the 480th sample after the change is exactly inverted.
        for i in 480 + 479..1480 {
            assert_eq!(moved[i], -input[i], "invert {invert}, sample {i}");
        }
        assert!(moved[480..959].iter().zip(&input[480..959]).any(|(y, x)| y.abs() < x.abs()), "invert {invert}: ramps");
        let natural = worst_step(&input);
        assert!(worst_step(moved) <= 1.05 * natural, "invert {invert}: step {} against {natural}", worst_step(moved));
    }
}

#[test]
fn invert_right_on_identical_channels_cancels_the_sum() {
    let mut m = make(2);
    m.set_param(0, -6.0);
    m.set_param(1, 3.0);
    let input = noise(77, 2000);
    let (mut l, mut r) = (input.clone(), input.clone());
    let mut io = BlockIo { left: &mut l, right: Some(&mut r), key: KeyInput::Own };
    m.process(&mut io);
    assert!(l[..479].iter().zip(&r[..479]).any(|(a, b)| a + b != 0.0), "the sum fades out over the ramp");
    for i in 479..2000 {
        assert_eq!(l[i] + r[i], 0.0, "sample {i}");
    }
}

#[test]
fn mono_invert_left_inverts_and_right_leaves_it() {
    let input = noise(5, 1500);
    let mut m = make(1);
    m.set_param(1, 2.0);
    let mut audio = input.clone();
    run_mono(&mut m, &mut audio);
    for i in 479..1500 {
        assert_eq!(audio[i], -input[i], "invert 2, sample {i}");
    }
    let mut m = make(1);
    m.set_param(1, 3.0);
    let mut audio = input.clone();
    run_mono(&mut m, &mut audio);
    assert_eq!(audio, input, "invert 3 leaves a mono channel bit-exact");
    m.set_param(1, 1.0);
    let mut audio = input.clone();
    run_mono(&mut m, &mut audio);
    for i in 479..1500 {
        assert_eq!(audio[i], -input[i], "invert 1, sample {i}");
    }
}

// ---- Settle and adoption of trim and gain (dsp/CONTRACT.md, Settle and Module API adopt_state; tests S2, A1) ----

/// A prepared trim or gain loaded with these params.
fn loaded_of(kind: &str, channels: usize, params: &[(&str, f64)]) -> Box<dyn Module> {
    let mut m: Box<dyn Module> = if kind == "trim" { Box::new(Trim::new()) } else { Box::new(wl_dsp::modules::gain::Gain::new()) };
    m.prepare(&ProcessConfig { sample_rate: SR, max_block: 1024, channels, stereo: wl_dsp::model::StereoMode::Linked }).unwrap();
    let entries: Vec<(&str, ParamValue)> = params.iter().map(|(k, v)| (*k, ParamValue::Number(*v))).collect();
    m.load_state(&state(&entries)).unwrap();
    m
}

fn run_blocks(m: &mut dyn Module, left: &mut [f32], right: &mut [f32], channels: usize) {
    for start in (0..left.len()).step_by(480) {
        let end = (start + 480).min(left.len());
        let right = if channels == 2 { Some(&mut right[start..end]) } else { None };
        let mut io = BlockIo { left: &mut left[start..end], right, key: KeyInput::Own };
        m.process(&mut io);
    }
}

#[test]
fn trim_and_gain_settle_zero() {
    for (kind, params) in [
        ("trim", vec![]),
        ("trim", vec![("gain_db", 18.0), ("invert", 3.0)]),
        ("gain", vec![]),
        ("gain", vec![("gain_db", -40.0)]),
    ] {
        let mut m = loaded_of(kind, 2, &params);
        assert_eq!(m.settle_samples(), 0, "{kind} {params:?}");
        m.set_param(0, -12.0);
        assert_eq!(m.settle_samples(), 0, "{kind} {params:?} with a gain move");
    }
}

#[test]
fn trim_and_gain_adopt_true_and_exact() {
    for (kind, params) in [
        ("trim", vec![("gain_db", -6.0), ("invert", 2.0)]),
        ("trim", vec![("gain_db", 3.0), ("invert", 1.0)]),
        ("gain", vec![("gain_db", -9.0)]),
    ] {
        for channels in [1, 2] {
            let what = format!("{kind} {params:?} {channels} ch");
            let mut a = loaded_of(kind, channels, &params);
            // A move and back during a's run: its smoothers are settled again before the adopt.
            a.set_param(0, 12.0);
            let (mut l, mut r) = (noise(61, 2 * SR as usize), noise(62, 2 * SR as usize));
            run_blocks(a.as_mut(), &mut l[..SR as usize], &mut r[..SR as usize], channels);
            a.set_param(0, params[0].1 as f32);
            run_blocks(a.as_mut(), &mut l[SR as usize..], &mut r[SR as usize..], channels);
            let mut b = loaded_of(kind, channels, &params);
            assert!(b.adopt_state(a.as_ref()), "{what}: adopt");
            assert_eq!(a.meter(), b.meter(), "{what}");
            let (mut la, mut ra) = (noise(63, SR as usize), noise(64, SR as usize));
            let (mut lb, mut rb) = (la.clone(), ra.clone());
            run_blocks(a.as_mut(), &mut la, &mut ra, channels);
            run_blocks(b.as_mut(), &mut lb, &mut rb, channels);
            assert!(la == lb && (channels == 1 || ra == rb), "{what}: output differs after adopt");
            assert_eq!(a.meter(), b.meter(), "{what}");
            // Other settings of the same type also adopt (no audio state outside smoothers).
            assert!(loaded_of(kind, channels, &[("gain_db", 1.0)]).adopt_state(a.as_ref()), "{what}: other settings");
        }
    }
}
