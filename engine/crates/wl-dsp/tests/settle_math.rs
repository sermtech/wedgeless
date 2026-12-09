//! Settle math (dsp/CONTRACT.md, Settle; CONTRACT-PATCH P16 SM1).
use wl_dsp::filters::{Alignment, shape};
use wl_dsp::settle::{
    AUTO_RELEASE_MS, DEFAULT_SETTLE_CAP_MS, MAX_SETTLE_CAP_MS, MIN_SETTLE_CAP_MS, REDUCER_ATTACK, REDUCER_GEOMEAN, RING_NEPERS,
    SETTLE_EPS, SETTLE_TOLERANCE_DB, decay_ms, frames, pole_ms, reducer_ms, repeats_ms, ring_ms,
};

#[test]
fn settle_math_values() {
    // The constants as the contract states them.
    assert_eq!(SETTLE_TOLERANCE_DB, 0.1);
    assert_eq!(SETTLE_EPS, 0.0116);
    assert_eq!((REDUCER_ATTACK, REDUCER_GEOMEAN, AUTO_RELEASE_MS, RING_NEPERS), (4.5, 1.75, 412.5, 4.6));
    assert_eq!((DEFAULT_SETTLE_CAP_MS, MIN_SETTLE_CAP_MS, MAX_SETTLE_CAP_MS), (500.0, 20.0, 2000.0));

    // frames: round(ms x fs / 1000) + 2; 0 for nothing; saturating.
    assert_eq!(frames(50.0, 48_000), 2402);
    for ms in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(frames(ms, 48_000), 0, "frames({ms})");
    }
    assert_eq!(frames(1e300, 48_000), u32::MAX);

    // reducer_ms: max(4.5, ln(depth / 0.1)) a + 1.75 sqrt(a r); depth 0 gives 4.5; a bad input counts as 0.
    assert!((reducer_ms(30.0, 120.0, 0.0) - 240.0).abs() <= 1e-9, "{}", reducer_ms(30.0, 120.0, 0.0));
    assert_eq!(reducer_ms(f64::NAN, 120.0, 0.0), 0.0);
    assert_eq!(reducer_ms(30.0, -5.0, 0.0), 4.5 * 30.0);
    assert_eq!(reducer_ms(30.0, f64::INFINITY, 0.0), 4.5 * 30.0);
    // Shallow depth keeps the 4.5 floor (ln(9 / 0.1) = 4.5); deeper grows with ln(depth / 0.1); a bad depth counts as 0.
    assert_eq!(reducer_ms(30.0, 0.0, 1.0), 4.5 * 30.0);
    assert!((reducer_ms(30.0, 0.0, 60.0) - 600f64.ln() * 30.0).abs() <= 1e-6);
    assert_eq!(reducer_ms(30.0, 0.0, f64::NAN), 4.5 * 30.0);

    // ring_ms of the cut shapes.
    assert_eq!(frames(ring_ms(&shape(24.0, Alignment::Butterworth), 80.0, 48_000), 48_000), 1150);
    assert_eq!(frames(ring_ms(&shape(24.0, Alignment::LinkwitzRiley), 80.0, 48_000), 48_000), 1244);
    assert_eq!(ring_ms(&shape(0.0, Alignment::Butterworth), 80.0, 48_000), 0.0);

    // pole_ms: a complex pair r = exp(-1/480), angle 0.01.
    let r = (-1.0f64 / 480.0).exp();
    let (a1, a2) = (-2.0 * r * 0.01f64.cos(), r * r);
    let ms = pole_ms(1.0, a1, a2, 48_000);
    assert!((ms - 44.5675).abs() < 1e-3, "{ms}");
    assert_eq!(frames(ms, 48_000), 2141);
    // Real poles 0.999 and 0.5.
    let (a1, a2) = (-1.499, 0.4995);
    let ms = pole_ms(1.0, a1, a2, 48_000);
    assert!((ms - 92.8025).abs() < 1e-3, "{ms}");
    assert_eq!(frames(ms, 48_000), 4457);
    assert_eq!(pole_ms(0.01, a1, a2, 48_000), 0.0, "depth below SETTLE_EPS");
    assert_eq!(pole_ms(1.0, 0.0, 1.0, 48_000), 1.0e6, "r = 1");
    assert_eq!(pole_ms(1.0, 0.0, 0.0, 48_000), 0.0, "r = 0");
    for (depth, a1, a2) in [(f64::NAN, -1.499, 0.4995), (1.0, f64::NAN, 0.4995), (1.0, -1.499, f64::INFINITY), (f64::INFINITY, -1.499, 0.4995)] {
        assert_eq!(pole_ms(depth, a1, a2, 48_000), 0.0, "pole_ms({depth}, {a1}, {a2})");
    }
}

#[test]
fn fx_settle_math_values() {
    // decay_ms: t60 x ln(1 / SETTLE_EPS) / ln(1000), about 0.6452 x t60; 0 for nothing.
    let k = (1.0 / SETTLE_EPS).ln() / 1000f64.ln();
    assert!((k - 0.6452).abs() < 1e-4, "{k}");
    assert!((decay_ms(1600.0) - 1600.0 * k).abs() <= 1e-9, "{}", decay_ms(1600.0));
    assert!((decay_ms(1600.0) - 1032.3).abs() < 0.1, "{}", decay_ms(1600.0));
    for t60 in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(decay_ms(t60), 0.0, "decay_ms({t60})");
    }

    // repeats_ms: time x (1 + ceil(ln(SETTLE_EPS) / ln(fb))) for 0 < fb < 1.
    // fb 0.35: ln(0.0116) / ln(0.35) = 4.245, ceil 5, so 6 repeats.
    assert_eq!(repeats_ms(350.0, 0.35), 350.0 * 6.0);
    // fb 0.5: 6.43, ceil 7, so 8; fb 0.95: 86.9, ceil 87, so 88; a tiny fb still counts one repeat.
    assert_eq!(repeats_ms(100.0, 0.5), 800.0);
    assert_eq!(repeats_ms(100.0, 0.95), 8800.0);
    assert_eq!(repeats_ms(100.0, 1e-12), 200.0);
    // fb = SETTLE_EPS: the first repeat is already down by SETTLE_EPS.
    assert_eq!(repeats_ms(100.0, SETTLE_EPS), 200.0);
    // fb <= 0: the time alone.
    assert_eq!(repeats_ms(100.0, 0.0), 100.0);
    assert_eq!(repeats_ms(100.0, -0.5), 100.0);
    // A non-finite input or no time: 0.
    for (t, fb) in [(f64::NAN, 0.5), (f64::INFINITY, 0.5), (100.0, f64::NAN), (100.0, f64::NEG_INFINITY), (0.0, 0.5), (-1.0, 0.5)] {
        assert_eq!(repeats_ms(t, fb), 0.0, "repeats_ms({t}, {fb})");
    }
    // fb >= 1 never settles (no module allows it): frames saturates.
    assert_eq!(frames(repeats_ms(100.0, 1.0), 48_000), u32::MAX);
}
