//! Smoother, delay line, crossfade, real-time helpers (dsp/CONTRACT.md, Primitives).
use wl_dsp::delay::DelayLine;
use wl_dsp::fade::Crossfade;
use wl_dsp::rt::{enable_flush_to_zero, sanitize};
use wl_dsp::smooth::{SmoothKind, Smoother};

fn ramp(kind: SmoothKind, from: f32) -> Smoother {
    let mut s = Smoother::new(kind, from);
    s.prepare(1000, 10.0); // 10 samples
    s
}

#[test]
fn linear_ramp_is_even_and_lands_exactly_on_target() {
    let mut s = ramp(SmoothKind::Linear, 0.0);
    s.set_target(1.0);
    assert_eq!(s.target(), 1.0);
    assert!(!s.is_settled());
    let values: Vec<f32> = (0..10).map(|_| s.next()).collect();
    for (i, v) in values.iter().enumerate().take(9) {
        assert!((v - (i as f32 + 1.0) / 10.0).abs() < 1e-5, "sample {i} was {v}");
    }
    assert_eq!(values[9], 1.0);
    assert!(s.is_settled());
    for _ in 0..100 {
        assert_eq!(s.next(), 1.0);
    }
}

#[test]
fn multiplicative_ramp_is_geometric_and_lands_exactly() {
    let mut s = ramp(SmoothKind::Multiplicative, 1.0);
    s.set_target(1024.0);
    let values: Vec<f32> = (0..10).map(|_| s.next()).collect();
    for i in 1..9 {
        let ratio = values[i] / values[i - 1];
        assert!((ratio - 2.0).abs() < 1e-3, "ratio {ratio} at {i}");
    }
    assert_eq!(values[9], 1024.0);
    assert!(s.is_settled());
}

#[test]
fn downward_ramps_also_land_exactly() {
    let mut lin = ramp(SmoothKind::Linear, 0.7);
    lin.set_target(-13.3);
    let mut mul = ramp(SmoothKind::Multiplicative, 440.0);
    mul.set_target(0.003);
    for _ in 0..10 {
        lin.next();
        mul.next();
    }
    assert_eq!(lin.current(), -13.3);
    assert_eq!(mul.current(), 0.003);
}

#[test]
fn retarget_mid_ramp_starts_from_current_over_the_full_ramp() {
    let mut s = ramp(SmoothKind::Linear, 0.0);
    s.set_target(10.0);
    for _ in 0..5 {
        s.next();
    }
    let mid = s.current();
    assert!((mid - 5.0).abs() < 1e-4);
    s.set_target(0.0);
    let first = s.next();
    assert!((first - (mid - mid / 10.0)).abs() < 1e-4, "first step was {first}");
    for _ in 0..8 {
        assert!(!s.is_settled());
        s.next();
    }
    assert_eq!(s.next(), 0.0);
    assert!(s.is_settled());
}

#[test]
fn same_target_does_not_restart_the_ramp() {
    let mut s = ramp(SmoothKind::Linear, 0.0);
    s.set_target(1.0);
    for _ in 0..9 {
        s.next();
    }
    s.set_target(1.0);
    assert_eq!(s.next(), 1.0);
    assert!(s.is_settled());
}

#[test]
fn zero_ramp_applies_at_once() {
    let mut s = Smoother::new(SmoothKind::Linear, 0.0);
    s.prepare(48_000, 0.0);
    s.set_target(3.0);
    assert!(s.is_settled());
    assert_eq!(s.next(), 3.0);
    let mut unprepared = Smoother::new(SmoothKind::Linear, 0.0);
    unprepared.set_target(2.0);
    assert_eq!(unprepared.current(), 2.0);
}

#[test]
fn non_finite_targets_and_snaps_are_ignored() {
    let mut s = ramp(SmoothKind::Linear, 2.0);
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        s.set_target(bad);
        s.snap(bad);
        assert_eq!(s.target(), 2.0);
        assert_eq!(s.current(), 2.0);
        assert!(s.is_settled());
    }
    s.set_target(5.0);
    s.next();
    s.set_target(f32::NAN);
    assert_eq!(s.target(), 5.0);
    assert!(!s.is_settled());
}

#[test]
fn snap_settles_at_once() {
    let mut s = ramp(SmoothKind::Linear, 0.0);
    s.set_target(10.0);
    s.next();
    s.snap(-4.0);
    assert!(s.is_settled());
    assert_eq!((s.current(), s.target(), s.next()), (-4.0, -4.0, -4.0));
}

#[test]
fn multiplicative_clamps_to_one_nano() {
    let mut s = Smoother::new(SmoothKind::Multiplicative, 0.0);
    assert_eq!(s.current(), 1e-9);
    s.prepare(1000, 10.0);
    s.set_target(-5.0);
    assert_eq!(s.target(), 1e-9);
    s.snap(0.0);
    assert_eq!(s.current(), 1e-9);
    s.set_target(1.0);
    for _ in 0..10 {
        let v = s.next();
        assert!(v.is_finite() && v >= 1e-9);
    }
    assert_eq!(s.current(), 1.0);
}

#[test]
fn delay_is_sample_exact_across_block_sizes() {
    let input: Vec<f32> = (1..=200).map(|i| i as f32).collect();
    let mut whole = DelayLine::new(64);
    whole.set_delay(37);
    let mut expected = input.clone();
    whole.process(&mut expected);
    for (i, v) in expected.iter().enumerate() {
        let want = if i < 37 { 0.0 } else { input[i - 37] };
        assert_eq!(*v, want, "sample {i}");
    }
    let mut again = DelayLine::new(64);
    again.set_delay(37);
    let mut stream = input.clone();
    let mut pos = 0;
    let mut n = 0;
    while pos < stream.len() {
        let len = [1usize, 5, 64, 3][n % 4].min(stream.len() - pos);
        again.process(&mut stream[pos..pos + len]);
        pos += len;
        n += 1;
    }
    assert_eq!(stream, expected);
}

#[test]
fn delay_zero_leaves_audio_untouched_and_empty_blocks_are_fine() {
    let mut line = DelayLine::new(8);
    assert_eq!((line.delay(), line.max_delay()), (0, 8));
    let mut audio = [1.0, -2.0, 3.0, f32::NAN];
    line.process(&mut audio);
    assert_eq!(&audio[..3], &[1.0, -2.0, 3.0]);
    assert!(audio[3].is_nan());
    line.process(&mut []);
}

#[test]
fn delay_clamps_to_max_and_handles_max_zero() {
    let mut line = DelayLine::new(4);
    line.set_delay(1000);
    assert_eq!(line.delay(), 4);
    let mut audio = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
    line.process(&mut audio);
    assert_eq!(audio, [0.0, 0.0, 0.0, 0.0, 1.0, 2.0]);
    let mut none = DelayLine::new(0);
    none.set_delay(5);
    assert_eq!(none.delay(), 0);
    let mut audio = [1.0, 2.0];
    none.process(&mut audio);
    assert_eq!(audio, [1.0, 2.0]);
}

#[test]
fn delay_changes_take_effect_at_the_next_sample_and_reset_silences() {
    let mut line = DelayLine::new(10);
    line.set_delay(2);
    let mut a = [1.0, 2.0, 3.0];
    line.process(&mut a);
    assert_eq!(a, [0.0, 0.0, 1.0]);
    line.set_delay(1);
    let mut b = [4.0, 5.0];
    line.process(&mut b);
    assert_eq!(b, [3.0, 4.0]);
    line.reset();
    let mut c = [0.0; 12];
    line.process(&mut c);
    assert!(c.iter().all(|v| *v == 0.0));
    assert_eq!(line.delay(), 1);
}

#[test]
fn crossfade_gains_sum_to_one_and_end_exactly_at_zero_one() {
    let mut fade = Crossfade::new(64);
    assert!(!fade.is_active());
    assert_eq!(fade.next(), (0.0, 1.0));
    fade.start();
    assert!(fade.is_active());
    let mut previous_from = 1.0f32;
    for i in 0..64 {
        assert!(fade.is_active(), "sample {i}");
        let (from, to) = fade.next();
        assert!((from + to - 1.0).abs() < 1e-6, "sum at {i}");
        assert!((0.0..=1.0).contains(&from) && (0.0..=1.0).contains(&to));
        assert!(from <= previous_from, "from rises at {i}");
        previous_from = from;
        if i == 63 {
            assert_eq!((from, to), (0.0, 1.0));
        } else {
            assert!(from > 0.0);
        }
    }
    assert!(!fade.is_active());
    assert_eq!(fade.next(), (0.0, 1.0));
}

#[test]
fn crossfade_midpoint_is_half_and_half() {
    // 48 is a segment boundary, where the gain is the exact cos^2.
    let mut fade = Crossfade::new(96);
    fade.start();
    let mut mid = (0.0, 0.0);
    for _ in 0..48 {
        mid = fade.next();
    }
    assert!((mid.0 - 0.5).abs() < 1e-6 && (mid.1 - 0.5).abs() < 1e-6);
}

#[test]
fn crossfade_zero_and_one_frame_and_restart() {
    let mut none = Crossfade::new(0);
    none.start();
    assert!(!none.is_active());
    assert_eq!(none.next(), (0.0, 1.0));
    let mut one = Crossfade::new(1);
    one.start();
    assert!(one.is_active());
    assert_eq!(one.next(), (0.0, 1.0));
    assert!(!one.is_active());
    let mut fade = Crossfade::new(10);
    fade.start();
    for _ in 0..4 {
        fade.next();
    }
    fade.start();
    let (from, _) = fade.next();
    let mut fresh = Crossfade::new(10);
    fresh.start();
    assert_eq!(from, fresh.next().0);
}

#[test]
fn crossfade_bends_at_most_once_per_16_samples() {
    let mut fade = Crossfade::new(960);
    fade.start();
    let gains: Vec<f32> = (0..960).map(|_| fade.next().0).collect();
    let bends = gains.windows(3).filter(|w| (w[2] - 2.0 * w[1] + w[0]).abs() > 1e-6).count();
    assert!(bends <= 60, "{bends} bends in 960 samples");
}

#[test]
fn sanitize_zeroes_non_finite_and_counts_them() {
    let mut audio = [1.0, f32::NAN, f32::INFINITY, -0.5, f32::NEG_INFINITY, 0.0];
    assert_eq!(sanitize(&mut audio), 3);
    assert_eq!(audio, [1.0, 0.0, 0.0, -0.5, 0.0, 0.0]);
    assert_eq!(sanitize(&mut audio), 0);
    assert_eq!(sanitize(&mut []), 0);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn flush_to_zero_flushes_denormals_on_this_thread() {
    use std::hint::black_box;
    enable_flush_to_zero();
    let tiny = black_box(f32::MIN_POSITIVE) * black_box(0.5);
    assert_eq!(tiny, 0.0);
    let input = black_box(f32::MIN_POSITIVE / 4.0);
    assert_eq!(input + black_box(0.0), 0.0);
    enable_flush_to_zero(); // calling again is harmless
}

#[cfg(not(target_arch = "x86_64"))]
#[test]
fn flush_to_zero_does_nothing_elsewhere() {
    enable_flush_to_zero();
}
