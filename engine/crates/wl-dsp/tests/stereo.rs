//! The stereo helpers through the public API (dsp/CONTRACT.md, Shared DSP helpers, stereo.rs).
use wl_dsp::model::StereoMode;
use wl_dsp::stereo::{FOCUS_STEPS, Focus, Routing, apply_ms, encode, focus_of, link, routing};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    /// Uniform in -1..1.
    fn unit(&mut self) -> f32 {
        (self.next() >> 40) as f32 / (1u64 << 23) as f32 - 1.0
    }
    /// Any finite f32, from random bits.
    fn finite(&mut self) -> f32 {
        loop {
            let x = f32::from_bits(self.next() as u32);
            if x.is_finite() {
                return x;
            }
        }
    }
    /// A sample over a wide range of levels: -1..1 scaled by 10^(-6..3).
    fn sample(&mut self) -> f32 {
        let exponent = (self.next() % 10) as i32 - 6;
        self.unit() * 10f32.powi(exponent)
    }
}

/// The spacing of f32 values at |x|.
fn ulp(x: f32) -> f32 {
    let x = x.abs();
    x.next_up() - x
}

#[test]
fn encode_is_finite_for_every_finite_pair_including_the_f32_limits() {
    let edges = [f32::MAX, -f32::MAX, f32::MIN_POSITIVE, -f32::MIN_POSITIVE, 1e-45, 0.0, -0.0, 1.0, -1.0, 3e38, -3e38];
    for &l in &edges {
        for &r in &edges {
            let (m, s) = encode(l, r);
            assert!(m.is_finite() && s.is_finite(), "encode({l}, {r}) = ({m}, {s})");
        }
    }
    let mut rng = Rng(1);
    for _ in 0..200_000 {
        let (l, r) = (rng.finite(), rng.finite());
        let (m, s) = encode(l, r);
        assert!(m.is_finite() && s.is_finite(), "encode({l}, {r}) = ({m}, {s})");
    }
}

#[test]
fn apply_ms_with_equal_gains_equals_a_linked_gain() {
    let mut rng = Rng(2);
    for _ in 0..10_000 {
        let (l, r) = (rng.sample(), rng.sample());
        let g = (rng.unit() + 1.0) * 2.0;
        let (a, b) = apply_ms(l, r, g, g);
        // Compared as values: -0.0 may come out +0.0.
        assert!(a == l * g && b == r * g, "apply_ms({l}, {r}, {g}, {g}) = ({a}, {b}), linked ({}, {})", l * g, r * g);
    }
    assert_eq!(apply_ms(f32::MAX, -f32::MAX, 1.0, 1.0), (f32::MAX, -f32::MAX));
}

#[test]
fn apply_ms_equals_encode_scale_decode() {
    let mut rng = Rng(3);
    let mut worst = 0.0f32;
    for _ in 0..200_000 {
        let (l, r) = (rng.sample(), rng.sample());
        let (g_mid, g_side) = ((rng.unit() + 1.0) * 0.5, (rng.unit() + 1.0) * 0.5);
        let (a, b) = apply_ms(l, r, g_mid, g_side);
        // The exact encode, scale and decode, in f64.
        let (m, s) = ((f64::from(l) + f64::from(r)) * 0.5 * f64::from(g_mid), (f64::from(l) - f64::from(r)) * 0.5 * f64::from(g_side));
        let unit = ulp(l.abs().max(r.abs()));
        let err = ((f64::from(a) - (m + s)).abs().max((f64::from(b) - (m - s)).abs()) / f64::from(unit)) as f32;
        worst = worst.max(err);
        assert!(err <= 2.0, "apply_ms({l}, {r}, {g_mid}, {g_side}) is {err} ulp of max(|l|, |r|) from encode-scale-decode");
    }
    assert!(worst > 0.0, "the comparison ran");
}

#[test]
fn max_of_left_and_right_matches_mid_plus_side_magnitudes_within_1_ulp() {
    let mut rng = Rng(4);
    for _ in 0..200_000 {
        let (l, r) = (rng.sample(), rng.sample());
        let (m, s) = encode(l, r);
        let peak = l.abs().max(r.abs());
        let sum = m.abs() + s.abs();
        assert!((sum - peak).abs() <= ulp(peak), "l {l} r {r}: |M| + |S| = {sum}, max(|L|, |R|) = {peak}");
    }
}

#[test]
fn link_is_exact_at_both_ends_and_linear_between() {
    let (own, linked) = (3.7f32, 11.3f32);
    for amount in [0.0, -0.0, -1.0, f32::NEG_INFINITY] {
        assert_eq!(link(own, linked, amount).to_bits(), own.to_bits(), "amount {amount}");
    }
    for amount in [1.0, 1.5, f32::INFINITY] {
        assert_eq!(link(own, linked, amount).to_bits(), linked.to_bits(), "amount {amount}");
    }
    for step in 1..100 {
        let amount = step as f32 / 100.0;
        let want = own + amount * (linked - own);
        assert!((link(own, linked, amount) - want).abs() <= 1e-6, "amount {amount}");
    }
    let mid = link(own, linked, 0.5);
    assert!((mid - (own + linked) / 2.0).abs() <= 1e-6);
}

#[test]
fn routing_matches_the_contract_table_for_every_mode_and_focus() {
    let r = |components, apply, source, linkable, mid_side| Routing { components, apply, source, linkable, mid_side };
    let single = r(1, [true, false], [0, 0], false, false);
    let focuses = [Focus::Both, Focus::Mid, Focus::Side, Focus::MidToSide, Focus::SideToMid];
    for mode in [StereoMode::Linked, StereoMode::DualMono, StereoMode::MidSide] {
        for focus in focuses {
            assert_eq!(routing(1, mode, focus), single, "mono {mode:?} {focus:?}");
            let want = match (mode, focus) {
                (StereoMode::Linked, _) => single,
                (StereoMode::DualMono, _) => r(2, [true, true], [0, 1], true, false),
                (StereoMode::MidSide, Focus::Both) => r(2, [true, true], [0, 1], true, true),
                (StereoMode::MidSide, Focus::Mid) => r(2, [true, false], [0, 1], false, true),
                (StereoMode::MidSide, Focus::Side) => r(2, [false, true], [0, 1], false, true),
                (StereoMode::MidSide, Focus::MidToSide) => r(2, [false, true], [0, 0], false, true),
                (StereoMode::MidSide, Focus::SideToMid) => r(2, [true, false], [1, 1], false, true),
            };
            assert_eq!(routing(2, mode, focus), want, "stereo {mode:?} {focus:?}");
        }
    }
}

#[test]
fn focus_rounds_to_the_nearest_step_and_non_finite_is_both() {
    assert_eq!(FOCUS_STEPS, [0.0, 1.0, 2.0, 3.0, 4.0]);
    let cases = [
        (0.0, Focus::Both),
        (0.49, Focus::Both),
        (0.5, Focus::Mid),
        (1.0, Focus::Mid),
        (1.5, Focus::Side),
        (2.0, Focus::Side),
        (2.5, Focus::MidToSide),
        (3.0, Focus::MidToSide),
        (3.5, Focus::SideToMid),
        (4.0, Focus::SideToMid),
        (9.0, Focus::SideToMid),
        (-3.0, Focus::Both),
        (f32::NAN, Focus::Both),
        (f32::INFINITY, Focus::Both),
        (f32::NEG_INFINITY, Focus::Both),
    ];
    for (value, want) in cases {
        assert_eq!(focus_of(value), want, "value {value}");
    }
}
