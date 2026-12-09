//! Per-sample dB conversions through their public interface (dsp/CONTRACT.md, real-time rules exception).
use wl_dsp::fastmath::{db_to_gain, gain_to_db};

/// 10^-7.5, the smallest gain gain_to_db resolves.
const MIN_GAIN: f64 = 3.162_277_660_168_379_5e-8;

/// The error of db_to_gain in dB against exact f64 math.
fn gain_error_db(db: f32) -> f64 {
    (20.0 * f64::from(db_to_gain(db)).log10() - f64::from(db)).abs()
}

/// The error of gain_to_db in dB against exact f64 math.
fn db_error(gain: f32) -> f64 {
    (f64::from(gain_to_db(gain)) - 20.0 * f64::from(gain).log10()).abs()
}

/// Every `stride`th f32 bit pattern from `from` to `to` (both finite, same sign, from <= to as values).
fn walk(from: f32, to: f32, stride: u32) -> Vec<f32> {
    let (a, b) = (from.to_bits(), to.to_bits());
    let (lo, hi) = (a.min(b), a.max(b));
    let mut out: Vec<f32> = (lo..=hi).step_by(stride as usize).map(f32::from_bits).collect();
    out.push(f32::from_bits(hi));
    out.sort_by(f32::total_cmp);
    out
}

/// The f32 values from `count` steps below `x` to `count` steps above it, in order.
fn around(x: f32, count: u32) -> Vec<f32> {
    let mut out = vec![x];
    let (mut down, mut up) = (x, x);
    for _ in 0..count {
        down = down.next_down();
        up = up.next_up();
        out.push(down);
        out.push(up);
    }
    out.sort_by(f32::total_cmp);
    out
}

#[test]
fn db_to_gain_is_within_a_hundredth_of_a_db_on_a_dense_sweep_and_on_f32_patterns() {
    let steps = 1_900_000u32;
    let sweep: Vec<f32> = (0..=steps).map(|i| (-150.0 + 190.0 * f64::from(i) / f64::from(steps)) as f32).collect();
    let mut inputs = sweep;
    inputs.extend(walk(-150.0, -0.0, 4093));
    inputs.extend(walk(0.0, 40.0, 4093));
    let worst = inputs.iter().map(|&db| gain_error_db(db)).fold(0.0f64, f64::max);
    assert!(worst <= 0.01, "worst error {worst} dB");
}

#[test]
fn gain_to_db_is_within_a_hundredth_of_a_db_on_a_dense_sweep_and_on_f32_patterns() {
    let steps = 1_900_000u32;
    let mut inputs: Vec<f32> = (0..=steps)
        .map(|i| 10f64.powf(-7.5 + 9.5 * f64::from(i) / f64::from(steps)) as f32)
        .filter(|&g| f64::from(g) >= MIN_GAIN && g <= 100.0)
        .collect();
    inputs.extend(walk(MIN_GAIN as f32 * 1.000_001, 100.0, 1021));
    let worst = inputs.iter().map(|&g| db_error(g)).fold(0.0f64, f64::max);
    assert!(worst <= 0.01, "worst error {worst} dB");
}

#[test]
fn zero_db_and_unity_gain_are_exact() {
    assert_eq!(db_to_gain(0.0), 1.0);
    assert_eq!(db_to_gain(-0.0), 1.0);
    assert_eq!(gain_to_db(1.0), 0.0);
}

#[test]
fn db_to_gain_clamps_to_minus_150_and_plus_40_and_nan_is_unity() {
    let floor = db_to_gain(-150.0);
    let top = db_to_gain(40.0);
    assert!(gain_error_db(-150.0) <= 0.01 && gain_error_db(40.0) <= 0.01);
    for low in [-150.001f32, -151.0, -1e6, f32::MIN, f32::NEG_INFINITY] {
        assert_eq!(db_to_gain(low), floor, "{low}");
    }
    for high in [40.001f32, 41.0, 1e6, f32::MAX, f32::INFINITY] {
        assert_eq!(db_to_gain(high), top, "{high}");
    }
    assert_eq!(db_to_gain(f32::NAN), 1.0);
    assert_eq!(db_to_gain(-f32::NAN), 1.0);
}

#[test]
fn gain_to_db_gives_minus_150_below_the_floor_and_plus_40_above_100() {
    for low in [f32::NAN, -f32::NAN, 0.0, -0.0, -1.0, -1e-9, f32::NEG_INFINITY, f32::MIN, 1e-45, f32::MIN_POSITIVE, 1e-9, 3.0e-8] {
        assert_eq!(gain_to_db(low), -150.0, "{low}");
    }
    for high in [100.001f32, 1000.0, 1e30, f32::MAX, f32::INFINITY] {
        assert_eq!(gain_to_db(high), 40.0, "{high}");
    }
    let top = gain_to_db(100.0);
    assert!(top <= 40.0 && (top - 40.0).abs() <= 0.01, "{top}");
    let floor = gain_to_db(MIN_GAIN as f32);
    assert!(floor >= -150.0 && (floor + 150.0).abs() <= 0.01, "{floor}");
}

#[test]
fn both_are_finite_and_in_range_for_any_bit_pattern() {
    let (floor, top) = (db_to_gain(-150.0), db_to_gain(40.0));
    for bits in (0..=u32::MAX).step_by(65_537) {
        let x = f32::from_bits(bits);
        let g = db_to_gain(x);
        assert!(g.is_finite() && g >= floor && g <= top, "db_to_gain({x}) = {g}");
        let d = gain_to_db(x);
        assert!(d.is_finite() && (-150.0..=40.0).contains(&d), "gain_to_db({x}) = {d}");
    }
}

#[test]
fn db_to_gain_is_monotonic_and_continuous_everywhere_including_each_octave_seam() {
    // The seams of the reduction: every 20 / log2(10) dB the result crosses a power of two.
    let octave_db = 20.0 * 2f64.log10();
    let mut inputs: Vec<f32> = (-150..=40).map(|i| i as f32 * 0.5).collect();
    for k in -25..=6 {
        inputs.extend(around((f64::from(k) * octave_db) as f32, 200));
    }
    inputs.extend(walk(-150.0, -0.0, 65_521));
    inputs.extend(walk(0.0, 40.0, 65_521));
    inputs.extend(around(0.0, 200));
    inputs.sort_by(f32::total_cmp);
    inputs.dedup();
    for pair in inputs.windows(2) {
        let (a, b) = (db_to_gain(pair[0]), db_to_gain(pair[1]));
        assert!(b >= a, "not monotonic: {} -> {a}, {} -> {b}", pair[0], pair[1]);
        // Continuous: a step between inputs moves the gain by no more than that step in dB, plus rounding.
        let moved_db = 20.0 * (f64::from(b) / f64::from(a)).log10();
        let step_db = f64::from(pair[1]) - f64::from(pair[0]);
        assert!(moved_db <= step_db * 1.001 + 2e-6, "jump of {moved_db} dB for a step of {step_db} dB at {}", pair[0]);
    }
}

#[test]
fn gain_to_db_is_monotonic_and_continuous_everywhere_including_each_octave_seam() {
    let mut inputs: Vec<f32> = Vec::new();
    for k in -24..=6 {
        inputs.extend(around(2f32.powi(k), 200));
    }
    inputs.extend(around(1.0, 2000));
    inputs.extend(around(MIN_GAIN as f32, 50));
    inputs.extend(around(100.0, 50));
    inputs.extend(walk(MIN_GAIN as f32, 100.0, 16_381));
    inputs.retain(|&g| f64::from(g) >= MIN_GAIN * 0.99 && g <= 101.0);
    inputs.sort_by(f32::total_cmp);
    inputs.dedup();
    for pair in inputs.windows(2) {
        let (a, b) = (gain_to_db(pair[0]), gain_to_db(pair[1]));
        assert!(b >= a, "not monotonic: {} -> {a}, {} -> {b}", pair[0], pair[1]);
        let exact_step = 20.0 * (f64::from(pair[1]) / f64::from(pair[0])).log10();
        let moved = f64::from(b) - f64::from(a);
        assert!(moved <= exact_step * 1.001 + 2e-5, "jump of {moved} dB for a step of {exact_step} dB at {}", pair[0]);
    }
}
