//! The shared filter cascades through the public API (dsp/CONTRACT.md, Shared DSP helpers, filters.rs).
use wl_dsp::filters::{Alignment, Corner, Shape, State, coefs, prewarp, shape, tick};
use wl_dsp::smooth::{SmoothKind, Smoother};
use std::f64::consts::PI;

mod common;
use common::heap_ops_during;

const RATES: [u32; 3] = [44_100, 48_000, 96_000];

/// The steady gain in dB at hz of a system given as one sample in, one sample out: a unit sine runs for 0.3 s and a
/// least-squares fit of the last 0.1 s gives the output amplitude.
fn steady_db(hz: f64, sample_rate: u32, mut system: impl FnMut(f64) -> f64) -> f64 {
    let fs = f64::from(sample_rate);
    let total = (0.3 * fs) as usize;
    let fit_from = total - (0.1 * fs) as usize;
    let (mut ss, mut cc, mut sc, mut ys, mut yc) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for n in 0..total {
        let phase = 2.0 * PI * hz * n as f64 / fs;
        let (sn, cn) = (phase.sin(), phase.cos());
        let y = system(sn);
        if n >= fit_from {
            ss += sn * sn;
            cc += cn * cn;
            sc += sn * cn;
            ys += y * sn;
            yc += y * cn;
        }
    }
    let det = ss * cc - sc * sc;
    let a = (ys * cc - yc * sc) / det;
    let b = (yc * ss - ys * sc) / det;
    10.0 * (a * a + b * b).log10()
}

/// The steady gain in dB of a fixed cascade at hz.
fn gain_db(s: &Shape, hz: f64, corner_hz: f64, sample_rate: u32, high: bool) -> f64 {
    let c = coefs(s, prewarp(corner_hz, sample_rate));
    let mut state = State::default();
    steady_db(hz, sample_rate, |x| tick(s, &c, &mut state, x, high))
}

/// One sample of noise in -1..1.
struct Noise(u64);
impl Noise {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
    }
}

#[test]
fn butterworth_corners_are_minus_3_01_db_for_orders_1_to_16() {
    for sample_rate in RATES {
        for order in 1..=16 {
            let s = shape(6.0 * order as f32, Alignment::Butterworth);
            assert_eq!((s.firsts, s.seconds), (order % 2, order / 2), "order {order}");
            for high in [true, false] {
                let db = gain_db(&s, 1000.0, 1000.0, sample_rate, high);
                assert!((db + 3.0103).abs() <= 0.1, "{sample_rate} Hz, order {order}, high {high}: {db} dB at the corner");
            }
        }
    }
    assert!(shape(0.0, Alignment::Butterworth).is_empty());
    assert_eq!(shape(200.0, Alignment::Butterworth).seconds, 8, "orders clamp at 16");
    assert!(shape(f32::NAN, Alignment::Butterworth).is_empty());
}

#[test]
fn linkwitz_riley_corners_are_minus_6_02_db_and_hp_plus_lp_sum_flat() {
    for sample_rate in RATES {
        for order in (2..=16).step_by(2) {
            let s = shape(6.0 * order as f32, Alignment::LinkwitzRiley);
            assert_eq!(2 * s.seconds + s.firsts, order, "LR{order} is {s:?}");
            for high in [true, false] {
                let db = gain_db(&s, 1000.0, 1000.0, sample_rate, high);
                assert!((db + 6.0206).abs() <= 0.1, "{sample_rate} Hz, LR{order}, high {high}: {db} dB at the corner");
            }
        }
    }
    assert_eq!(shape(18.0, Alignment::LinkwitzRiley), shape(24.0, Alignment::LinkwitzRiley), "an odd order rounds up to even");
    // LR4: the high-pass and the low-pass outputs sum to a flat response.
    let s = shape(24.0, Alignment::LinkwitzRiley);
    for sample_rate in RATES {
        let c = coefs(&s, prewarp(1000.0, sample_rate));
        for hz in [50.0, 200.0, 700.0, 1000.0, 1400.0, 5000.0, 15000.0] {
            let (mut hp, mut lp) = (State::default(), State::default());
            let db = steady_db(hz, sample_rate, |x| tick(&s, &c, &mut hp, x, true) + tick(&s, &c, &mut lp, x, false));
            assert!(db.abs() <= 0.1, "{sample_rate} Hz: LR4 sum at {hz} Hz is {db} dB");
        }
    }
}

#[test]
fn slopes_fall_6_02_db_per_octave_per_order() {
    for order in 1..=16 {
        for alignment in [Alignment::Butterworth, Alignment::LinkwitzRiley] {
            let s = shape(6.0 * order as f32, alignment);
            let n = (2 * s.seconds + s.firsts) as f64;
            let fall = gain_db(&s, 500.0, 2000.0, 48_000, true) - gain_db(&s, 250.0, 2000.0, 48_000, true);
            assert!((fall - 6.0206 * n).abs() <= 0.5, "{alignment:?} order {n}: {fall} dB per octave");
        }
    }
}

#[test]
fn a_corner_sweep_with_per_sample_g_tracks_the_exact_tan_within_minus_60_dbfs() {
    let sample_rate = 48_000;
    // The bound was set on the research measurement's shapes (orders 2 and 4). Order 8 measures -59.3 dBFS on the 500 Hz
    // sine (high-pass), reported to the cut lane rather than bounded here.
    for slope in [12.0, 24.0] {
        let s = shape(slope, Alignment::Butterworth);
        for high in [true, false] {
            for hz in [50.0, 500.0, 5000.0] {
                let mut corner = Corner::new(80.0);
                corner.prepare(sample_rate);
                corner.set_hz(2000.0);
                let mut reference_hz = Smoother::new(SmoothKind::Multiplicative, 80.0);
                reference_hz.prepare(sample_rate, 20.0);
                reference_hz.set_target(2000.0);
                let (mut state, mut reference) = (State::default(), State::default());
                let mut c = coefs(&s, prewarp(80.0, sample_rate));
                let mut worst: f64 = 0.0;
                for n in 0..4800 {
                    let x = (2.0 * PI * hz * n as f64 / 48_000.0).sin();
                    let (g, moved) = corner.next();
                    if moved {
                        c = coefs(&s, g);
                    }
                    let exact = coefs(&s, prewarp(f64::from(reference_hz.next()), sample_rate));
                    let y = tick(&s, &c, &mut state, x, high);
                    let want = tick(&s, &exact, &mut reference, x, high);
                    worst = worst.max((y - want).abs());
                }
                let dbfs = 20.0 * worst.log10();
                assert!(dbfs <= -60.0, "slope {slope}, high {high}, {hz} Hz sine: {dbfs} dBFS from the exact sweep");
            }
        }
    }
}

#[test]
fn random_g_every_sample_keeps_the_output_bounded() {
    for sample_rate in [48_000u32, 96_000] {
        let (low, high_g) = (prewarp(10.0, sample_rate), prewarp(0.45 * f64::from(sample_rate), sample_rate));
        for order in 0..=16 {
            for alignment in [Alignment::Butterworth, Alignment::LinkwitzRiley] {
                let s = shape(6.0 * order as f32, alignment);
                for high in [true, false] {
                    let mut noise = Noise(7 + order as u64);
                    let mut pick = Noise(99 + order as u64);
                    let mut state = State::default();
                    let mut worst: f64 = 0.0;
                    let mut input_peak: f64 = 0.0;
                    for _ in 0..24_000 {
                        let g = low + (pick.next() * 0.5 + 0.5) * (high_g - low);
                        let x = noise.next();
                        input_peak = input_peak.max(x.abs());
                        let y = tick(&s, &coefs(&s, g), &mut state, x, high);
                        assert!(y.is_finite(), "{alignment:?} order {order} high {high}: not finite");
                        worst = worst.max(y.abs());
                    }
                    assert!(worst <= 32.0 * input_peak, "{alignment:?} order {order} high {high}: |y| {worst}");
                    assert!(state.is_finite());
                }
            }
        }
    }
}

#[test]
fn a_settled_corner_reports_no_movement_and_nothing_allocates() {
    let mut corner = Corner::new(1000.0);
    corner.prepare(48_000);
    let settled = prewarp(1000.0, 48_000);
    let s = shape(48.0, Alignment::LinkwitzRiley);
    let mut state = State::default();
    let mut moved_samples = 0;
    let ops = heap_ops_during(|| {
        for _ in 0..100 {
            assert_eq!(corner.next(), (settled, false));
        }
        corner.set_hz(2000.0);
        for n in 0..2000 {
            let (g, moved) = corner.next();
            if moved {
                moved_samples += 1;
            }
            let c = coefs(&s, g);
            let _ = tick(&s, &c, &mut state, (n as f64 * 0.1).sin(), n % 2 == 0);
        }
        state.clear();
    });
    assert_eq!(ops, 0, "heap operations in corner, coefs or tick");
    assert_eq!(moved_samples, 960, "a 20 ms ramp at 48 kHz moves on 960 samples");
    assert_eq!(corner.next(), (prewarp(2000.0, 48_000), false), "lands exactly on the target's g");
    assert_eq!(corner.hz_target(), 2000.0);
    corner.snap(300.0);
    assert_eq!(corner.next(), (prewarp(300.0, 48_000), false));
    corner.set_hz(f32::NAN);
    assert_eq!(corner.hz_target(), 300.0, "a non-finite corner is ignored");
}

#[test]
fn a_corner_moves_at_most_96_over_its_order_octaves_per_second_and_never_slower_than_the_20_ms_ramp() {
    // dsp/CONTRACT.md, Fix wave after the verifier round, corner rate (revised): a corner moves at most 96 / order
    // octaves per second (6 dB/oct is order 1, 96 dB/oct order 16); a small move keeps the 20 ms ramp. A fixed 35
    // octaves/s still overshot 1.38 x on a 96 dB/oct Butterworth sweep. Order 0 (no sections) keeps the 20 ms ramp only.
    for sample_rate in RATES {
        let fs = f64::from(sample_rate);
        let hz_of = |g: f64| g.atan() * fs / PI;
        for order in [0u32, 1, 2, 4, 8, 16] {
            let max_rate = if order == 0 { f64::INFINITY } else { 96.0 / f64::from(order) };
            for (from, to) in [(2000.0f32, 10.0f32), (10.0, 2000.0), (1000.0, 250.0), (1000.0, 1200.0), (400.0, 300.0)] {
                let octaves = (f64::from(to) / f64::from(from)).log2().abs();
                // The corner moves in whole 16-sample segments of the smoothed frequency.
                let ramp = (0.02 * fs).round().max((octaves / max_rate * fs).ceil()) as usize;
                let want = ramp.div_ceil(16) * 16;
                let mut corner = Corner::new(from);
                corner.prepare(sample_rate);
                corner.set_order(order);
                corner.set_hz(to);
                let mut gs = Vec::new();
                while let (g, true) = corner.next() {
                    gs.push(g);
                    assert!(gs.len() <= want + 16, "{sample_rate} Hz, order {order}, {from} -> {to}: still moving after {} samples", gs.len());
                }
                let label = format!("{sample_rate} Hz, order {order}, {from} -> {to} ({octaves:.2} octaves)");
                assert_eq!(gs.len(), want, "{label}: moves for {want} samples");
                assert_eq!(*gs.last().unwrap(), prewarp(f64::from(to), sample_rate), "{label}: lands on the target");
                // Segment ends sit on the multiplicative path: no 16-sample segment moves faster than 96 / order.
                let ends: Vec<f64> = gs.iter().skip(15).step_by(16).map(|&g| hz_of(g)).collect();
                for w in ends.windows(2) {
                    let rate = (w[1] / w[0]).log2().abs() * fs / 16.0;
                    assert!(rate <= max_rate * (1.0 + 1e-3), "{label}: {rate} octaves per second");
                }
            }
        }
        // A move under way is re-timed from the current corner when the order changes: 2000 -> 10 Hz at order 1, then
        // order 16 after 40 ms (of 80): the rest takes its octaves at 6 octaves per second.
        let mut corner = Corner::new(2000.0);
        corner.prepare(sample_rate);
        corner.set_order(1);
        corner.set_hz(10.0);
        let early = (0.04 * fs) as usize / 16 * 16;
        let mut g = 0.0;
        for _ in 0..early {
            g = corner.next().0;
        }
        corner.set_order(16);
        let left = (hz_of(g) / 10.0).log2();
        let want = (0.02 * fs).round().max((left / 6.0 * fs).ceil()) as usize;
        let mut moved = 0;
        let mut last = hz_of(g);
        let mut worst: f64 = 0.0;
        while let (g, true) = corner.next() {
            moved += 1;
            if moved % 16 == 0 {
                worst = worst.max((last / hz_of(g)).log2() * fs / 16.0);
                last = hz_of(g);
            }
            assert!(moved <= want + 32, "{sample_rate} Hz: still moving after {moved} samples of the re-timed move");
        }
        assert_eq!(moved, want.div_ceil(16) * 16, "{sample_rate} Hz: the re-timed rest");
        assert!(worst <= 6.0 * (1.0 + 1e-3), "{sample_rate} Hz: the re-timed rest moves {worst} octaves per second");
    }
}
