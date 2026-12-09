//! The fractional delay line (dsp/CONTRACT.md, FX targets: interp.rs).
mod common;
use wl_dsp::interp::FracLine;
use common::heap_ops_during;
use std::f64::consts::PI;

/// Seeded noise in -1..1 (xorshift).
fn noise(seed: u64, n: usize) -> Vec<f32> {
    let mut s = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..n)
        .map(|_| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            ((s >> 40) as f32 / (1u64 << 23) as f32) * 2.0 - 1.0
        })
        .collect()
}

fn filled(capacity: usize, seed: u64) -> FracLine {
    let mut line = FracLine::new(capacity);
    for x in noise(seed, capacity * 3) {
        line.write(x);
    }
    line
}

#[test]
fn read_int_counts_the_last_write_as_one() {
    let mut line = FracLine::new(16);
    for x in 0..10 {
        line.write(x as f32);
    }
    assert_eq!(line.read_int(1), 9.0);
    assert_eq!(line.read_int(3), 7.0);
    assert_eq!(line.read_int(10), 0.0);
    assert_eq!(line.read_int(11), 0.0, "never written");
    // d clamps to 1..=capacity.
    assert_eq!(line.read_int(0), line.read_int(1));
    assert_eq!(line.capacity(), 16);
    let mut line = FracLine::new(4);
    for x in 0..10 {
        line.write(x as f32);
    }
    assert_eq!(line.read_int(4), 6.0, "the oldest held sample");
    assert_eq!(line.read_int(99), 6.0);
}

#[test]
fn read_then_write_delays_by_exactly_d() {
    for d in [1usize, 2, 7, 100] {
        let mut line = FracLine::new(128);
        let input = noise(d as u64, 600);
        let mut out = Vec::new();
        for &x in &input {
            out.push(line.read_int(d));
            line.write(x);
        }
        assert!(out[..d].iter().all(|&y| y == 0.0), "d {d}: before the delay");
        for n in d..input.len() {
            assert_eq!(out[n].to_bits(), input[n - d].to_bits(), "d {d} at {n}");
        }
    }
}

#[test]
fn read_cubic_at_a_whole_delay_is_read_int_bit_exact() {
    let line = filled(64, 3);
    for d in 2..=62usize {
        assert_eq!(line.read_cubic(d as f64).to_bits(), line.read_int(d).to_bits(), "d {d}");
    }
    // Clamps: below 2, above capacity - 2, non-finite reads at 2.0.
    for d in [-5.0, 0.0, 0.5, 1.99, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(line.read_cubic(d).to_bits(), line.read_int(2).to_bits(), "d {d}");
    }
    for d in [62.5, 63.0, 1e9] {
        assert_eq!(line.read_cubic(d).to_bits(), line.read_int(62).to_bits(), "d {d}");
    }
    // Between two whole delays the read is the Catmull-Rom value of the four neighbours.
    let (ym1, y0, y1, y2) = (line.read_int(9), line.read_int(10), line.read_int(11), line.read_int(12));
    let t = 0.5f32;
    let want = 0.5 * (2.0 * y0 + (y1 - ym1) * t + (2.0 * ym1 - 5.0 * y0 + 4.0 * y1 - y2) * t * t + (3.0 * (y0 - y1) + y2 - ym1) * t * t * t);
    assert!((line.read_cubic(10.5) - want).abs() <= 1e-6, "{} vs {want}", line.read_cubic(10.5));
}

/// The impulse response of a static read at d through read-then-write, as (delay, value) pairs.
fn impulse_response(d: f64) -> Vec<f64> {
    let mut line = FracLine::new(64);
    let mut h = Vec::new();
    for n in 0..40 {
        h.push(f64::from(line.read_cubic(d)));
        line.write(if n == 0 { 1.0 } else { 0.0 });
    }
    h
}

/// (magnitude in dB, group delay in samples) of h at f Hz, 48 kHz.
fn response(h: &[f64], f: f64) -> (f64, f64) {
    let w = 2.0 * PI * f / 48_000.0;
    let (mut re, mut im, mut nre, mut nim) = (0.0, 0.0, 0.0, 0.0);
    for (n, &v) in h.iter().enumerate() {
        let (c, s) = ((w * n as f64).cos(), (w * n as f64).sin());
        re += v * c;
        im -= v * s;
        nre += n as f64 * v * c;
        nim -= n as f64 * v * s;
    }
    let power = re * re + im * im;
    (10.0 * power.log10(), (nre * re + nim * im) / power)
}

#[test]
fn half_sample_read_is_flat_within_0_6_db_to_10_khz() {
    let h = impulse_response(20.5);
    let mut worst: f64 = 0.0;
    let mut f = 10.0;
    while f <= 10_000.0 {
        let (db, _) = response(&h, f);
        assert!(db.abs() <= 0.6, "{f} Hz: {db} dB");
        worst = worst.max(db.abs());
        f += 10.0;
    }
    // Catmull-Rom at t = 0.5 is -0.53 dB at 10 kHz.
    assert!((worst - 0.534).abs() < 0.01, "{worst}");
}

#[test]
fn group_delay_error_is_below_0_1_sample_to_5_khz() {
    for t in [0.25, 0.5, 0.75] {
        let d = 20.0 + t;
        let h = impulse_response(d);
        let mut f = 10.0;
        while f < 5_000.0 {
            let (_, gd) = response(&h, f);
            assert!((gd - d).abs() < 0.1, "t {t}, {f} Hz: group delay {gd}");
            f += 10.0;
        }
    }
}

#[test]
fn copy_from_continues_identically() {
    let from = filled(100, 5);
    let mut to = filled(100, 6);
    assert!(to.copy_from(&from));
    let mut from = from;
    for (n, x) in noise(7, 500).into_iter().enumerate() {
        let d = 2.0 + (n as f64 * 0.37) % 90.0;
        assert_eq!(to.read_cubic(d).to_bits(), from.read_cubic(d).to_bits(), "cubic at {n}");
        assert_eq!(to.read_int(n % 100 + 1).to_bits(), from.read_int(n % 100 + 1).to_bits(), "int at {n}");
        to.write(x);
        from.write(x);
    }
    // Another capacity: false, nothing changed.
    let mut other = filled(101, 8);
    let before: Vec<u32> = (1..=101).map(|d| other.read_int(d).to_bits()).collect();
    assert!(!other.copy_from(&from));
    let after: Vec<u32> = (1..=101).map(|d| other.read_int(d).to_bits()).collect();
    assert_eq!(before, after);
}

#[test]
fn reset_behaves_as_new() {
    let mut used = filled(50, 9);
    used.reset();
    let mut fresh = FracLine::new(50);
    for (n, x) in noise(10, 200).into_iter().enumerate() {
        assert_eq!(used.read_cubic(7.3).to_bits(), fresh.read_cubic(7.3).to_bits(), "at {n}");
        assert_eq!(used.read_int(50).to_bits(), fresh.read_int(50).to_bits(), "at {n}");
        used.write(x);
        fresh.write(x);
    }
}

#[test]
fn every_audio_path_is_allocation_free() {
    let mut line = filled(256, 11);
    let other = filled(256, 12);
    let input = noise(13, 4096);
    let mut sum = 0.0f32;
    let ops = heap_ops_during(|| {
        for (n, &x) in input.iter().enumerate() {
            sum += line.read_int(n % 300) + line.read_cubic(n as f64 * 0.061);
            line.write(x);
        }
        line.reset();
        assert!(line.copy_from(&other));
    });
    assert_eq!(ops, 0);
    assert!(sum.is_finite());
}

#[test]
fn a_nan_in_passes_through_once_and_leaves() {
    let mut line = FracLine::new(32);
    let mut input = noise(14, 200);
    input[50] = f32::NAN;
    let (mut whole, mut frac) = (Vec::new(), Vec::new());
    for &x in &input {
        whole.push(line.read_int(5));
        frac.push(line.read_cubic(5.5));
        line.write(x);
    }
    // A whole read: NaN on exactly the one sample that carries it.
    let bad: Vec<usize> = whole.iter().enumerate().filter(|(_, y)| !y.is_finite()).map(|(n, _)| n).collect();
    assert_eq!(bad, vec![55]);
    // A fractional read: only while the NaN is one of its four neighbours (delays 4..=7).
    let bad: Vec<usize> = frac.iter().enumerate().filter(|(_, y)| !y.is_finite()).map(|(n, _)| n).collect();
    assert_eq!(bad, vec![54, 55, 56, 57]);
    // After capacity more writes nothing of it is left.
    assert!((1..=32).all(|d| line.read_int(d).is_finite()));
}

#[test]
#[should_panic(expected = "below 4")]
fn capacity_below_four_is_refused() {
    let _ = FracLine::new(3);
}

/// Revision 15c perf pass: a tap computed once reads exactly what read_cubic reads, for whole, fractional, clamped and
/// non-finite delays, as the line keeps moving (its write position wraps).
#[test]
fn read_tap_of_cubic_tap_is_read_cubic_bit_exact() {
    let mut line = filled(64, 9);
    let delays = [2.0, 2.25, 7.5, 17.123, 31.0, 61.999, 62.0, 0.5, -3.0, 1e9, f64::NAN, f64::INFINITY];
    let taps: Vec<_> = delays.iter().map(|&d| line.cubic_tap(d)).collect();
    for x in noise(11, 200) {
        for (&d, tap) in delays.iter().zip(&taps) {
            assert_eq!(line.read_tap(tap).to_bits(), line.read_cubic(d).to_bits(), "d {d}");
        }
        line.write(x);
    }
}
