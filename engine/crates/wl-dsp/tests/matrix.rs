//! The reverb's mixing matrices (dsp/CONTRACT.md, FX targets: matrix.rs).
use wl_dsp::matrix::{hadamard8, householder8};

/// Seeded vectors in -1..1 (xorshift), with a spread of scales.
fn vectors() -> Vec<[f32; 8]> {
    let mut s: u64 = 0x2545_F491_4F6C_DD1D;
    let mut next = || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        ((s >> 40) as f32 / (1u64 << 23) as f32) * 2.0 - 1.0
    };
    (0..1000)
        .map(|i| {
            let scale = [1.0f32, 1e-3, 1e3, 0.25][i % 4];
            std::array::from_fn(|_| next() * scale)
        })
        .collect()
}

fn energy(v: &[f32; 8]) -> f64 {
    v.iter().map(|&x| f64::from(x) * f64::from(x)).sum()
}

fn check(name: &str, f: fn(&mut [f32; 8])) {
    for v in vectors() {
        let e = energy(&v);
        let mut once = v;
        f(&mut once);
        assert!((energy(&once) - e).abs() <= 1e-6 * e, "{name}: energy {} vs {e}", energy(&once));
        let mut twice = once;
        f(&mut twice);
        let norm = e.sqrt();
        for i in 0..8 {
            assert!(f64::from((twice[i] - v[i]).abs()) <= 1e-6 * norm, "{name}: twice is not the identity at {i}: {} vs {}", twice[i], v[i]);
        }
    }
}

#[test]
fn hadamard8_is_orthonormal_and_its_own_inverse() {
    check("hadamard8", hadamard8);
}

#[test]
fn householder8_is_orthonormal_and_its_own_inverse() {
    check("householder8", householder8);
}

#[test]
fn hadamard8_is_the_natural_order_walsh_hadamard_matrix() {
    // Column j of the matrix is the image of the unit vector e_j: (-1)^popcount(i & j) / sqrt(8).
    for j in 0..8 {
        let mut v = [0.0f32; 8];
        v[j] = 1.0;
        hadamard8(&mut v);
        for (i, &x) in v.iter().enumerate() {
            let want = if (i & j).count_ones() % 2 == 0 { 1.0 } else { -1.0 } / 8f32.sqrt();
            assert!((x - want).abs() <= 1e-7, "row {i}, column {j}: {x} vs {want}");
        }
    }
}

#[test]
fn householder8_of_a_constant_vector_is_its_negative() {
    let mut v = [1.0f32; 8];
    householder8(&mut v);
    assert_eq!(v, [-1.0; 8]);
    for c in [0.3f32, -0.7, 1e-4, 123.4] {
        let mut v = [c; 8];
        householder8(&mut v);
        assert!(v.iter().all(|&x| (x + c).abs() <= 1e-6 * c.abs()), "{c}: {v:?}");
    }
    // A vector with zero sum is unchanged.
    let mut v = [1.0f32, -1.0, 2.0, -2.0, 0.5, -0.5, 3.0, -3.0];
    let before = v;
    householder8(&mut v);
    assert_eq!(v, before);
}
