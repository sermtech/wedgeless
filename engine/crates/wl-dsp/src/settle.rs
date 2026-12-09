//! Settle: how long a module or a chain needs from the reset state before its output stays within SETTLE_TOLERANCE_DB of
//! endless running on the same steady input (dsp/CONTRACT.md, Settle). Pure helpers, control thread; every built-in
//! module computes its settle_samples through them.
use crate::filters::{MAX_FREQ_SHARE, MAX_SECOND_ORDER, Shape};
use std::f64::consts::PI;

pub const SETTLE_TOLERANCE_DB: f32 = 0.1;
/// 10^(0.1/20) - 1, rounded as the research used it.
pub const SETTLE_EPS: f64 = 0.0116;
/// Fitted (settle SPEC 4.2).
pub const REDUCER_ATTACK: f64 = 4.5;
/// Fitted (settle SPEC 4.2).
pub const REDUCER_GEOMEAN: f64 = 1.75;
/// Fitted: 2.75 x gain_reduction::SLOW_ATTACK_MS (settle SPEC 4.2, exp3).
pub const AUTO_RELEASE_MS: f64 = 412.5;
/// 40 dB of pole decay, ln(100) rounded.
pub const RING_NEPERS: f64 = 4.6;
pub const DEFAULT_SETTLE_CAP_MS: f32 = 500.0;
pub const MIN_SETTLE_CAP_MS: f32 = 20.0;
pub const MAX_SETTLE_CAP_MS: f32 = 2000.0;
/// The value of filters::MIN_HZ (private there): the lowest corner prewarp accepts.
const MIN_HZ: f64 = 1e-3;

/// 0 when ms is not finite or is <= 0; else round(ms x fs / 1000) + 2, saturating at u32::MAX.
pub fn frames(ms: f64, sample_rate: u32) -> u32 {
    if !ms.is_finite() || ms <= 0.0 {
        return 0;
    }
    // A float to int cast saturates.
    ((ms * f64::from(sample_rate) / 1000.0).round() as u32).saturating_add(2)
}

/// max(REDUCER_ATTACK, ln(depth_db / SETTLE_TOLERANCE_DB)) x a + REDUCER_GEOMEAN x sqrt(a x r); a non-finite or negative
/// input counts as 0, so depth_db 0 gives REDUCER_ATTACK x a + REDUCER_GEOMEAN x sqrt(a x r).
pub fn reducer_ms(attack_ms: f64, release_ms: f64, depth_db: f64) -> f64 {
    let clean = |ms: f64| if ms.is_finite() && ms > 0.0 { ms } else { 0.0 };
    let (a, r, d) = (clean(attack_ms), clean(release_ms), clean(depth_db));
    let nepers = if d > 0.0 { (d / f64::from(SETTLE_TOLERANCE_DB)).ln().max(REDUCER_ATTACK) } else { REDUCER_ATTACK };
    nepers * a + REDUCER_GEOMEAN * (a * r).sqrt()
}

/// The ring of a filters cascade: 0 for an empty shape; else RING_NEPERS x Q_max x M / (pi x f) x 1000, Q_max = 1 / min(k)
/// over the second-order sections (a first-order section counts as k = 2), M = shape.repeat, f = hz clamped to
/// MIN_HZ..=MAX_FREQ_SHARE x fs (the clamp filters::warm_frames applies, with no floor or ceiling on the result).
pub fn ring_ms(shape: &Shape, hz: f64, sample_rate: u32) -> f64 {
    if shape.is_empty() {
        return 0.0;
    }
    let fs = f64::from(sample_rate);
    let k_min = shape.k.iter().take(shape.seconds.min(MAX_SECOND_ORDER)).fold(2.0f64, |m, &k| m.min(k));
    let f = hz.max(MIN_HZ).min(MAX_FREQ_SHARE * fs);
    RING_NEPERS / k_min * f64::from(shape.repeat) / (PI * f) * 1000.0
}

/// The decay of a designed biquad's slowest pole (denominator z^2 + a1 z + a2): 0 when depth <= SETTLE_EPS or any input is
/// not finite; 1.0e6 when the largest |root| r is >= 1 (never for a realisable design); else
/// ln(depth / SETTLE_EPS) / (-ln r) / fs x 1000 (r = 0 gives 0).
pub fn pole_ms(depth: f64, a1: f64, a2: f64, sample_rate: u32) -> f64 {
    if !depth.is_finite() || !a1.is_finite() || !a2.is_finite() || depth <= SETTLE_EPS {
        return 0.0;
    }
    let disc = a1 * a1 - 4.0 * a2;
    // A complex pair has |root|^2 = a2; real roots (-a1 +- sqrt(disc)) / 2, the larger magnitude takes |a1|.
    let r = if disc < 0.0 { a2.sqrt() } else { (a1.abs() + disc.sqrt()) / 2.0 };
    if r >= 1.0 {
        return 1.0e6;
    }
    if r <= 0.0 {
        return 0.0;
    }
    (depth / SETTLE_EPS).ln() / -r.ln() / f64::from(sample_rate) * 1000.0
}

/// The time an exponential tail with this T60 needs to fall by SETTLE_EPS: t60_ms x ln(1 / SETTLE_EPS) / ln(1000)
/// (= 0.6452 x t60); 0 when t60_ms is not finite or is <= 0.
pub fn decay_ms(t60_ms: f64) -> f64 {
    if !t60_ms.is_finite() || t60_ms <= 0.0 {
        return 0.0;
    }
    t60_ms * (1.0 / SETTLE_EPS).ln() / 1000f64.ln()
}

/// The time a feedback delay needs until its repeats fall by SETTLE_EPS: time_ms x (1 + ceil(ln(SETTLE_EPS) / ln(feedback)))
/// for 0 < feedback < 1; time_ms for feedback <= 0; 0 for a non-finite input or time_ms <= 0; f64::MAX (never settles) for
/// feedback >= 1, which no module allows.
pub fn repeats_ms(time_ms: f64, feedback: f64) -> f64 {
    if !time_ms.is_finite() || !feedback.is_finite() || time_ms <= 0.0 {
        return 0.0;
    }
    if feedback <= 0.0 {
        return time_ms;
    }
    if feedback >= 1.0 {
        return f64::MAX;
    }
    time_ms * (1.0 + (SETTLE_EPS.ln() / feedback.ln()).ceil())
}
