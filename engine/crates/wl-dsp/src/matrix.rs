//! Orthonormal 8 x 8 mixing matrices for the reverb (dsp/CONTRACT.md, FX targets: matrix.rs). Textbook forms, written
//! here from their definitions (no code copied).

/// 1 / sqrt(8) = (1 / sqrt(2)) / 2.
const NORM8: f32 = std::f32::consts::FRAC_1_SQRT_2 * 0.5;

/// Audio-safe. Fast Walsh-Hadamard butterflies in natural order (out_i = sum_j (-1)^popcount(i & j) v_j), then x 1 / sqrt(8):
/// orthonormal and its own inverse.
#[inline]
pub fn hadamard8(v: &mut [f32; 8]) {
    let mut h = 1;
    while h < 8 {
        let mut i = 0;
        while i < 8 {
            for j in i..i + h {
                let (a, b) = (v[j], v[j + h]);
                v[j] = a + b;
                v[j + h] = a - b;
            }
            i += 2 * h;
        }
        h *= 2;
    }
    for x in v.iter_mut() {
        *x *= NORM8;
    }
}

/// Audio-safe. v_i - (2 / 8) x sum(v): the Householder reflection about the all-ones vector, orthonormal and its own inverse.
#[inline]
pub fn householder8(v: &mut [f32; 8]) {
    let s = v.iter().sum::<f32>() * 0.25;
    for x in v.iter_mut() {
        *x -= s;
    }
}
