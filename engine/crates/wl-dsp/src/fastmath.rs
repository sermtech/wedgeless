//! Per-sample dB conversions for dynamics (dsp/CONTRACT.md, real-time rules exception). Written by the dynamics lane.
//!
//! Both are polynomial with no libm call, finite for any input, within 0.01 dB of the exact value for -150..=+40 dB,
//! continuous and monotonic, and exact at 0 dB <-> 1.0. They may run every sample.

/// The dB range both functions cover; db_to_gain clamps its input to it and gain_to_db its output.
const MIN_DB: f32 = -150.0;
const MAX_DB: f32 = 40.0;
/// 10^-7.5 and 100: the gains at MIN_DB and MAX_DB.
const MIN_GAIN: f32 = 3.162_277_7e-8;
const MAX_GAIN: f32 = 100.0;
/// Octaves per dB: log2(10) / 20.
const OCTAVES_PER_DB: f64 = std::f64::consts::LOG2_10 / 20.0;
/// dB per octave: 20 * log10(2).
const DB_PER_OCTAVE: f64 = 20.0 * std::f64::consts::LOG10_2;
/// 2^f on 0..1 as 1 + f * (P1 + f * (P2 + ...)): the degree-5 interpolant at the Chebyshev-Lobatto points, so it is
/// exactly 1 at 0 and 2 at 1 (the octave seams meet). All coefficients are positive, so the evaluation is monotonic.
/// Largest relative error 1.6e-7 (0.0000014 dB).
const P1: f64 = 0.693_151_248_762_161_6;
const P2: f64 = 0.240_157_735_484_669_1;
const P3: f64 = 0.055_836_020_355_371_83;
const P4: f64 = 0.008_959_888_106_786_204;
const P5: f64 = 0.001_895_107_291_011_326_8;
/// log2(m) on 1..2 as LOG_SCALE * 2 * s * (1 + s^2 / 3 + ... + s^10 / 11), s = (m - 1) / (m + 1): the atanh series
/// scaled so it is exactly 1 at m = 2 (the octave seams meet). Largest error 1.2e-7 octave (0.0000007 dB).
const LOG_SCALE: f64 = 1.442_695_263_179_538;

/// Audio-safe. The linear gain for `db`, clamped to -150..=+40 dB; NaN gives 1.0. Exactly 1.0 at 0 dB.
pub fn db_to_gain(db: f32) -> f32 {
    if db.is_nan() {
        return 1.0;
    }
    let octaves = f64::from(db.clamp(MIN_DB, MAX_DB)) * OCTAVES_PER_DB;
    // Floor by truncation (no libm): octaves is within -25..=7.
    let mut whole = octaves as i64;
    if whole as f64 > octaves {
        whole -= 1;
    }
    let f = octaves - whole as f64;
    let mantissa = 1.0 + f * (P1 + f * (P2 + f * (P3 + f * (P4 + f * P5))));
    // 2^whole, built from its exponent bits; whole + 1023 is within 998..=1030.
    let scale = f64::from_bits(((whole + 1023) as u64) << 52);
    (mantissa * scale) as f32
}

/// Audio-safe. The dB of a linear gain, within -150..=+40: NaN, 0, a negative or anything below 10^-7.5 gives -150;
/// above 100 or +infinity gives +40. Exactly 0.0 at 1.0.
pub fn gain_to_db(gain: f32) -> f32 {
    // Also catches NaN, so every value past here is a normal positive number.
    if !(gain >= MIN_GAIN) {
        return MIN_DB;
    }
    if gain > MAX_GAIN {
        return MAX_DB;
    }
    let bits = gain.to_bits();
    let exponent = ((bits >> 23) & 0xff) as i32 - 127;
    let m = f64::from(f32::from_bits((bits & 0x007f_ffff) | 0x3f80_0000));
    let s = (m - 1.0) / (m + 1.0);
    let z = s * s;
    let series = 1.0 + z * (1.0 / 3.0 + z * (1.0 / 5.0 + z * (1.0 / 7.0 + z * (1.0 / 9.0 + z * (1.0 / 11.0)))));
    let octaves = f64::from(exponent) + LOG_SCALE * 2.0 * s * series;
    ((octaves * DB_PER_OCTAVE) as f32).clamp(MIN_DB, MAX_DB)
}
