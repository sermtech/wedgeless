//! The shared gain-reduction smoother through its public interface (dsp/CONTRACT.md, Gain reduction helper).
use wl_dsp::fastmath;
use wl_dsp::gain_reduction::{DualRelease, GainReduction};

const SR: u32 = 48_000;

fn make(attack_ms: f32, release_ms: f32) -> GainReduction {
    let mut g = GainReduction::new();
    g.prepare(SR);
    g.set_times(attack_ms, release_ms);
    g
}

fn db_to_gain(db: f32) -> f32 {
    10f32.powf(-db / 20.0)
}

fn run(g: &mut GainReduction, wanted: f32, key_lost: bool, samples: usize) -> Vec<f32> {
    (0..samples).map(|_| g.next(wanted, key_lost)).collect()
}

#[test]
fn a_new_reducer_passes_audio_at_exactly_unity() {
    let mut g = GainReduction::new();
    assert_eq!(g.reduction_db(), 0.0);
    assert!(run(&mut g, 0.0, false, 100).iter().all(|&x| x == 1.0));
    assert_eq!(g.reduction_db(), 0.0);
}

#[test]
fn attack_and_release_follow_one_pole_time_constants_in_db() {
    let mut g = make(10.0, 100.0);
    run(&mut g, 20.0, false, 480);
    // One time constant (10 ms) reaches 1 - 1/e of the way.
    let expected = 20.0 * (1.0 - (-1.0f32).exp());
    assert!((g.reduction_db() - expected).abs() < 0.001, "{}", g.reduction_db());
    run(&mut g, 20.0, false, 48_000);
    assert!((g.reduction_db() - 20.0).abs() < 0.01);
    // Release is slower: one 100 ms constant takes it to 1/e of 20 dB.
    run(&mut g, 0.0, false, 4800);
    assert!((g.reduction_db() - 20.0 * (-1.0f32).exp()).abs() < 0.001, "{}", g.reduction_db());
}

#[test]
fn a_slow_attack_toward_a_small_reduction_still_moves_by_the_one_pole_curve() {
    // (attack ms, wanted dB, samples): one time constant, so 1 - 1/e of the wanted reduction.
    for (attack, wanted, samples) in [(100.0f32, 3.0f32, 4800usize), (10.0, 0.4, 480), (1000.0, 40.0, 48_000)] {
        let mut g = make(attack, 100.0);
        let gains = run(&mut g, wanted, false, samples);
        let expected = wanted * (1.0 - (-1.0f32).exp());
        assert!((g.reduction_db() - expected).abs() < 1e-3, "{attack} ms {wanted} dB: {}", g.reduction_db());
        assert!(gains.iter().all(|&x| x > 0.0 && x <= 1.0));
        assert!(gains[samples - 1] < 1.0, "{attack} ms {wanted} dB: the gain must have moved");
        // Left alone it keeps going and reaches the wanted reduction; release then lands on exactly 1.0.
        run(&mut g, wanted, false, samples * 12);
        assert!((g.reduction_db() - wanted).abs() < 1e-3, "{attack} ms {wanted} dB: {}", g.reduction_db());
        let released = run(&mut g, 0.0, false, 480_000);
        assert_eq!(*released.last().unwrap(), 1.0);
        assert_eq!(g.reduction_db(), 0.0);
    }
}

#[test]
fn more_reduction_uses_attack_and_less_uses_release() {
    let mut fast_attack = make(1.0, 500.0);
    let mut slow_attack = make(500.0, 1.0);
    run(&mut fast_attack, 12.0, false, 480);
    run(&mut slow_attack, 12.0, false, 480);
    assert!(fast_attack.reduction_db() > 11.0);
    assert!(slow_attack.reduction_db() < 2.0);
    run(&mut fast_attack, 0.0, false, 480);
    run(&mut slow_attack, 0.0, false, 480);
    assert!(fast_attack.reduction_db() > 8.0, "release 500 ms is slow");
    assert!(slow_attack.reduction_db() < 0.5, "release 1 ms is fast");
}

#[test]
fn the_returned_gain_matches_the_reduction_after_it_settles() {
    let mut g = make(5.0, 50.0);
    let gains = run(&mut g, 6.0, false, 48_000);
    assert!((gains[47_999] - db_to_gain(6.0)).abs() < 1e-3);
    assert!(gains.iter().all(|&x| x > 0.0 && x <= 1.0));
}

#[test]
fn key_loss_eases_to_exactly_unity_at_the_release_rate_with_no_step() {
    let mut g = make(5.0, 100.0);
    run(&mut g, 24.0, false, 48_000);
    assert!(g.reduction_db() > 23.9);
    // The wanted reduction is ignored while the key is lost.
    let gains = run(&mut g, 24.0, true, 96_000);
    let worst = std::iter::once(db_to_gain(24.0)).chain(gains.iter().copied()).collect::<Vec<_>>().windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
    assert!(worst < 0.002, "largest step {worst}");
    assert!(gains.windows(2).all(|w| w[1] >= w[0] - 1e-6), "gain only rises while the key is lost");
    assert_eq!(*gains.last().unwrap(), 1.0);
    assert_eq!(g.reduction_db(), 0.0);
    // It rises at the release rate: after about one 100 ms constant, 1/e of the reduction is left.
    let mut h = make(5.0, 100.0);
    run(&mut h, 24.0, false, 48_000);
    run(&mut h, 0.0, true, 4800);
    assert!((h.reduction_db() - 24.0 * (-1.0f32).exp()).abs() < 0.1, "{}", h.reduction_db());
}

#[test]
fn a_key_that_returns_resumes_reduction_from_where_it_was() {
    let mut g = make(5.0, 100.0);
    run(&mut g, 20.0, false, 48_000);
    run(&mut g, 20.0, true, 2400);
    let mid = g.reduction_db();
    assert!(mid > 5.0 && mid < 20.0);
    run(&mut g, 20.0, false, 48_000);
    assert!((g.reduction_db() - 20.0).abs() < 0.01);
}

#[test]
fn bad_wanted_values_count_as_no_reduction() {
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -6.0, -0.0] {
        let mut g = make(1.0, 10.0);
        let gains = run(&mut g, bad, false, 2000);
        assert!(gains.iter().all(|&x| x == 1.0), "wanted {bad}");
        assert_eq!(g.reduction_db(), 0.0);
    }
    // A bad value mid-stream releases like a zero request and stays finite.
    let mut g = make(1.0, 10.0);
    run(&mut g, 18.0, false, 4800);
    let gains = run(&mut g, f32::NAN, false, 48_000);
    assert!(gains.iter().all(|x| x.is_finite() && *x > 0.0 && *x <= 1.0));
    assert_eq!(*gains.last().unwrap(), 1.0);
}

#[test]
fn an_enormous_wanted_value_stays_finite_and_never_makes_a_nan() {
    let mut g = make(1.0, 10.0);
    let gains = run(&mut g, f32::MAX, false, 4800);
    assert!(gains.iter().all(|x| x.is_finite() && *x >= 0.0 && *x <= 1.0));
    assert!(g.reduction_db().is_finite());
    let released = run(&mut g, 0.0, false, 480_000);
    assert!(released.iter().all(|x| x.is_finite()));
    assert_eq!(*released.last().unwrap(), 1.0);
}

#[test]
fn zero_times_move_at_once_and_bad_times_are_ignored() {
    let mut g = make(0.0, 0.0);
    run(&mut g, 10.0, false, 64);
    assert_eq!(g.reduction_db(), 10.0);
    run(&mut g, 0.0, false, 64);
    assert_eq!(g.reduction_db(), 0.0);
    // Bad times keep the previous ones.
    let mut h = make(10.0, 100.0);
    h.set_times(f32::NAN, -5.0);
    h.set_times(f32::INFINITY, f32::NEG_INFINITY);
    run(&mut h, 20.0, false, 480);
    assert!((h.reduction_db() - 20.0 * (1.0 - (-1.0f32).exp())).abs() < 0.05);
}

#[test]
fn a_zero_sample_rate_is_not_a_crash_and_moves_at_once() {
    let mut g = GainReduction::new();
    g.prepare(0);
    g.set_times(10.0, 10.0);
    let gains = run(&mut g, 6.0, false, 64);
    assert!(gains.iter().all(|x| x.is_finite()));
    // reduction_db() reads back through the gain (dsp/CONTRACT.md), so it is 6 dB to within fastmath rounding.
    assert!((g.reduction_db() - 6.0).abs() < 1e-4, "{}", g.reduction_db());
}

#[test]
fn reduction_snaps_to_exactly_zero_below_a_thousandth_of_a_db() {
    let mut g = make(1.0, 10.0);
    run(&mut g, 10.0, false, 4800);
    let mut snapped_at = None;
    for i in 0..480_000 {
        g.next(0.0, false);
        if g.reduction_db() == 0.0 {
            snapped_at = Some(i);
            break;
        }
        assert!(g.reduction_db() >= 0.001, "a value below 0.001 dB must have snapped to 0: {}", g.reduction_db());
    }
    assert!(snapped_at.is_some());
}

#[test]
fn attack_and_release_reach_90_percent_within_2_31_time_constants_plus_2_samples_with_no_segment_lag() {
    // A 12 dB step, measured in dB of reduction from the returned gain, at 48 kHz.
    let reduction = |gain: f32| -20.0 * gain.log10();
    for ms in [0.1f32, 1.0, 10.0, 50.0, 200.0] {
        let tau = f64::from(ms) * f64::from(SR) / 1000.0;
        let mut g = make(ms, 2000.0);
        let gains = run(&mut g, 12.0, false, 48 * 2000);
        assert!(gains[0] < 1.0, "attack {ms} ms: the first sample already moves");
        let n90 = gains.iter().position(|&x| reduction(x) >= 10.8).unwrap() + 1;
        assert!(n90 as f64 <= 2.31 * tau + 2.0, "attack {ms} ms: 90% after {n90} samples");
        if tau >= 10.0 {
            assert!(n90 as f64 >= 2.25 * tau, "attack {ms} ms: not faster than the constant, {n90}");
        }
        let mut g = make(0.1, ms);
        run(&mut g, 12.0, false, 48_000);
        let gains = run(&mut g, 0.0, false, 48 * 2000);
        assert!(gains[0] > db_to_gain(12.0) * 1.000_001, "release {ms} ms: the first sample already moves");
        let n90 = gains.iter().position(|&x| reduction(x) <= 1.2).unwrap() + 1;
        assert!(n90 as f64 <= 2.31 * tau + 2.0, "release {ms} ms: 90% after {n90} samples");
        if tau >= 10.0 {
            assert!(n90 as f64 >= 2.25 * tau, "release {ms} ms: not faster than the constant, {n90}");
        }
    }
}

#[test]
fn the_gain_follows_the_one_pole_on_every_sample_and_never_steps() {
    // Sample n (from 1) is the one-pole's 30 * (1 - exp(-n / tau)) dB, tau = 960 samples, converted on that sample.
    let mut g = make(20.0, 20.0);
    let mut previous = 1.0f32;
    for n in 1..=4096 {
        let gain = g.next(30.0, false);
        let expected = 30.0 * (1.0 - (-f64::from(n) / 960.0).exp());
        let got = -20.0 * f64::from(gain).log10();
        assert!((got - expected).abs() < 1e-4, "sample {n}: {got} dB, the one-pole is at {expected}");
        assert!(gain <= previous && previous - gain < 0.01, "never a step");
        previous = gain;
    }
}

/// Settles at `db` of reduction with a fast attack and returns the gain there.
fn settle(g: &mut GainReduction, db: f32) -> f32 {
    *run(g, db, false, 48_000).last().unwrap()
}

/// Samples of an open slew at 48 kHz: max(1, round(ms * 48)).
fn slew_samples(ms: f32) -> usize {
    ((f64::from(ms) * 48.0).round() as usize).max(1)
}

/// The 1-based sample on which the gain first equals `end`.
fn landed(gains: &[f32], end: f32) -> usize {
    gains.iter().position(|&x| x == end).expect("lands on the wanted gain") + 1
}

#[test]
fn an_open_slew_rises_by_exactly_one_nth_per_sample_and_lands_exactly_on_the_wanted_gain() {
    // Slew (dsp/CONTRACT.md): toward less reduction the linear gain rises by min(1 / N, wanted - gain) per sample.
    for (wanted, key_lost) in [(0.0f32, false), (0.0, true), (6.0, false)] {
        let mut g = make(1.0, 100.0);
        g.set_open_ramp(Some(1.0));
        let start = settle(&mut g, 24.0);
        let end = fastmath::db_to_gain(-wanted);
        let gains = run(&mut g, if key_lost { 24.0 } else { wanted }, key_lost, 200);
        let step = 1.0 / 48.0;
        let n = landed(&gains, end);
        let expected = ((f64::from(end) - f64::from(start)) * 48.0).ceil() as usize;
        assert!(n + 1 >= expected && n <= expected + 1, "{wanted} dB: landed on sample {n}, expected {expected}");
        assert!((gains[0] - (start + step)).abs() < 1e-6, "{wanted} dB: the first sample moves one step from the current gain");
        for i in 1..n - 1 {
            assert!(((gains[i] - gains[i - 1]) - step).abs() < 1e-5, "{wanted} dB: a step of 1 / N at {i}");
        }
        assert!(gains[n - 1..].iter().all(|&x| x == end), "{wanted} dB: and stays there");
        assert_eq!(g.reduction_db(), -fastmath::gain_to_db(end));
        if wanted == 0.0 {
            assert_eq!(end, 1.0);
            assert_eq!(g.reduction_db(), 0.0);
        }
    }
}

#[test]
fn reduction_db_reports_the_current_gain_during_a_ramp() {
    let mut g = make(1.0, 100.0);
    g.set_open_ramp(Some(10.0));
    settle(&mut g, 30.0);
    for _ in 0..480 {
        let gain = g.next(0.0, false);
        assert_eq!(g.reduction_db(), -fastmath::gain_to_db(gain));
    }
    assert_eq!(g.reduction_db(), 0.0);
}

#[test]
fn from_any_gain_the_slew_reaches_the_wanted_gain_within_ms_plus_2_samples() {
    for ms in [0.0f32, 0.01, 0.05, 0.0625, 1.0, 10.0, 100.0, 2000.0] {
        let samples = slew_samples(ms);
        for from_db in [90.0f32, 20.0, 6.0, 0.5] {
            let mut g = make(0.1, 100.0);
            g.set_open_ramp(Some(ms));
            let start = settle(&mut g, from_db);
            let gains = run(&mut g, 0.0, false, samples + 10);
            let n = landed(&gains, 1.0);
            assert!(n <= samples + 2, "{ms} ms from {from_db} dB: open after {n} samples, allowed {}", samples + 2);
            let expected = ((1.0 - f64::from(start)) * samples as f64).ceil() as usize;
            assert!(n + 1 >= expected && n <= expected.max(1) + 1, "{ms} ms from {from_db} dB: open after {n}, expected {expected}");
        }
    }
}

#[test]
fn a_changed_ms_applies_from_the_next_sample_even_in_the_middle_of_an_opening() {
    let mut g = make(1.0, 100.0);
    g.set_open_ramp(Some(10.0));
    settle(&mut g, 40.0);
    let first = run(&mut g, 0.0, false, 100);
    assert!(((first[99] - first[98]) - 1.0 / 480.0).abs() < 1e-6, "10 ms: 1/480 per sample");
    g.set_open_ramp(Some(1.0));
    let rest = run(&mut g, 0.0, false, 100);
    assert!(((rest[0] - first[99]) - 1.0 / 48.0).abs() < 1e-6, "1 ms from the very next sample: {}", rest[0] - first[99]);
    assert!(landed(&rest, 1.0) <= 48 + 2, "and open within the new 1 ms + 2 samples");
}

#[test]
fn a_change_during_an_opening_continues_from_the_current_gain_and_more_reduction_hands_over_to_the_attack() {
    let mut g = make(5.0, 100.0);
    g.set_open_ramp(Some(10.0));
    let start = settle(&mut g, 24.0);
    let first = run(&mut g, 0.0, false, 100);
    let here = *first.last().unwrap();
    assert!(here > start && here < fastmath::db_to_gain(-6.0), "partway up");
    // Wanted 6 dB is still less than now: the same 1/480 slew goes on, from the current gain, and lands on its gain.
    let end = fastmath::db_to_gain(-6.0);
    let second = run(&mut g, 6.0, false, 600);
    assert!((second[0] - (here + 1.0 / 480.0)).abs() < 1e-6, "continues from the current gain");
    let n = landed(&second, end);
    let expected = ((f64::from(end) - f64::from(here)) * 480.0).ceil() as usize;
    assert!(n + 1 >= expected && n <= expected + 1, "landed after {n}, expected {expected}");
    assert!(second[n - 1..].iter().all(|&x| x == end));
    // Back up mid-opening to more reduction: the one-pole attack continues from the current gain with no step.
    let mut h = make(5.0, 100.0);
    h.set_open_ramp(Some(10.0));
    settle(&mut h, 24.0);
    let up = run(&mut h, 0.0, false, 240);
    let here = *up.last().unwrap();
    let down = run(&mut h, 24.0, false, 48_000);
    let red_here = -20.0 * here.log10();
    let red_next = -20.0 * down[0].log10();
    let expected = red_here + (24.0 - red_here) * (1.0 - (-1.0f32 / 240.0).exp());
    assert!((red_next - expected).abs() < 1e-3, "one attack step from the current gain: {red_next} vs {expected}");
    assert!(down.windows(2).all(|w| w[1] <= w[0] + 1e-7));
    assert!((h.reduction_db() - 24.0).abs() < 0.01);
}

#[test]
fn switching_between_the_slew_and_the_one_pole_continues_from_the_current_gain() {
    // None mid-release, then Some: the next sample slews on from where the one-pole left the gain.
    let mut g = make(1.0, 100.0);
    settle(&mut g, 20.0);
    let released = run(&mut g, 0.0, false, 2400);
    let here = *released.last().unwrap();
    assert!(here < 1.0);
    g.set_open_ramp(Some(1.0));
    let gains = run(&mut g, 0.0, false, 100);
    assert!((gains[0] - (here + 1.0 / 48.0)).abs() < 1e-6);
    assert!(landed(&gains, 1.0) <= 48);
    // Some, then None mid-opening: the next sample is one release step of the one-pole from the current gain.
    let mut g = make(1.0, 100.0);
    g.set_open_ramp(Some(10.0));
    settle(&mut g, 20.0);
    let up = run(&mut g, 0.0, false, 100);
    let here_db = -20.0 * f64::from(*up.last().unwrap()).log10();
    g.set_open_ramp(None);
    let rest = run(&mut g, 0.0, false, 48_000);
    let next_db = -20.0 * f64::from(rest[0]).log10();
    let expected = here_db * (-1.0f64 / 4800.0).exp();
    assert!((next_db - expected).abs() < 1e-3, "one release step from the current gain: {next_db} vs {expected}");
    assert_eq!(*rest.last().unwrap(), 1.0);
    settle(&mut g, 20.0);
    run(&mut g, 0.0, false, 4800);
    assert!((g.reduction_db() - 20.0 * (-1.0f32).exp()).abs() < 0.01, "one-pole release: {}", g.reduction_db());
}

#[test]
fn a_bad_open_ramp_ms_is_ignored() {
    let mut g = make(1.0, 100.0);
    g.set_open_ramp(Some(1.0));
    for bad in [f32::NAN, -1.0, f32::INFINITY, f32::NEG_INFINITY, -0.001] {
        g.set_open_ramp(Some(bad));
    }
    let start = settle(&mut g, 20.0);
    let gains = run(&mut g, 0.0, false, 60);
    assert!((gains[0] - (start + 1.0 / 48.0)).abs() < 1e-6, "still the 1 ms slew");
    // From the default (no slew) a bad ms keeps the one-pole release.
    let mut g = make(1.0, 100.0);
    g.set_open_ramp(Some(f32::NAN));
    settle(&mut g, 20.0);
    run(&mut g, 0.0, false, 4800);
    assert!((g.reduction_db() - 20.0 * (-1.0f32).exp()).abs() < 0.01, "{}", g.reduction_db());
}

#[test]
fn reset_to_settles_at_that_reduction_with_nothing_moving() {
    for db in [0.0f32, 6.0, 40.0, 90.0] {
        let mut g = make(1.0, 100.0);
        g.set_open_ramp(Some(10.0));
        settle(&mut g, 30.0);
        run(&mut g, 0.0, false, 10);
        g.reset_to(db);
        assert!((g.reduction_db() - db).abs() < 0.01, "reset_to({db}): {}", g.reduction_db());
        let held = fastmath::db_to_gain(-db);
        let gains = run(&mut g, db, false, 1000);
        assert!(gains.iter().all(|&x| x == held), "reset_to({db}): settled, nothing moves");
    }
    // Clamped at 0 and a non-finite value counts as 0.
    for bad in [-5.0f32, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut g = make(1.0, 100.0);
        settle(&mut g, 20.0);
        g.reset_to(bad);
        assert_eq!(g.reduction_db(), 0.0, "reset_to({bad})");
        assert_eq!(g.next(0.0, false), 1.0);
    }
    // From closed it opens like any other gain.
    let mut g = make(1.0, 100.0);
    g.set_open_ramp(Some(1.0));
    g.reset_to(90.0);
    let gains = run(&mut g, 0.0, false, 60);
    assert!(landed(&gains, 1.0) <= 48 + 2);
}

#[test]
fn reset_clears_a_running_slew_and_keeps_its_ms() {
    let mut g = make(1.0, 100.0);
    g.set_open_ramp(Some(1.0));
    settle(&mut g, 20.0);
    run(&mut g, 0.0, false, 10);
    g.reset();
    assert_eq!(g.next(0.0, false), 1.0);
    let start = settle(&mut g, 20.0);
    let gains = run(&mut g, 0.0, false, 60);
    assert!((gains[0] - (start + 1.0 / 48.0)).abs() < 1e-6);
    assert!(landed(&gains, 1.0) <= 48);
}

#[test]
fn reset_returns_to_unity_at_once_and_keeps_the_times() {
    let mut g = make(10.0, 100.0);
    run(&mut g, 20.0, false, 48_000);
    g.reset();
    assert_eq!(g.reduction_db(), 0.0);
    assert_eq!(g.next(0.0, false), 1.0);
    run(&mut g, 20.0, false, 480);
    assert!((g.reduction_db() - 20.0 * (1.0 - (-1.0f32).exp())).abs() < 0.05, "times survive reset");
}

// ---- DualRelease (dsp/CONTRACT.md, DualRelease) ----

fn dual(attack_ms: f32, release_ms: f32) -> DualRelease {
    let mut d = DualRelease::new();
    d.prepare(SR);
    d.set_times(attack_ms, release_ms);
    d
}

/// Samples from the end of a burst until the reduction is under 1 dB.
fn recovery<F: FnMut(f32) -> f32>(mut next: F, burst: usize) -> usize {
    for _ in 0..burst {
        next(20.0);
    }
    (0..10 * SR as usize).position(|_| next(0.0) < 1.0).unwrap()
}

#[test]
fn dual_release_recovers_fast_after_a_transient_and_slow_after_sustained_reduction() {
    let burst = (0.005 * SR as f32) as usize;
    let mut one_pole = make(1.0, 30.0);
    let single = recovery(|w| {
        one_pole.next(w, false);
        one_pole.reduction_db()
    }, burst);
    let mut d = dual(1.0, 30.0);
    let short = recovery(|w| {
        d.next(w, false);
        d.reduction_db()
    }, burst);
    assert!(short as f32 <= 1.2 * single as f32, "after 5 ms: {short} samples, the one-pole takes {single}");
    let mut d = dual(1.0, 30.0);
    let long = recovery(|w| {
        d.next(w, false);
        d.reduction_db()
    }, SR as usize);
    assert!(long >= 4 * short, "after 1 s: {long} samples, after 5 ms: {short}");
}

#[test]
fn dual_release_with_instant_attack_never_under_reduces() {
    let mut d = dual(0.0, 50.0);
    let mut state = 12345u64;
    for n in 0..200_000 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let wanted = if (state >> 60) < 4 { 0.0 } else { (state >> 40) as f32 / (1u64 << 24) as f32 * 30.0 };
        let gain = d.next(wanted, false);
        assert!(d.reduction_db() >= wanted, "sample {n}: {} dB for a wanted {wanted}", d.reduction_db());
        assert!(gain <= 1.0 && gain > 0.0);
    }
}

#[test]
fn dual_release_key_loss_eases_to_exact_unity_at_the_release_rate() {
    let release_ms = 100.0;
    for burst in [480usize, 96_000] {
        let mut d = dual(5.0, release_ms);
        for _ in 0..burst {
            d.next(20.0, false);
        }
        let start = d.reduction_db();
        let gains: Vec<f32> = (0..96_000).map(|_| d.next(20.0, true)).collect();
        let tau = (release_ms / 1000.0 * SR as f32) as usize;
        let ninety = gains.iter().position(|g| -fastmath::gain_to_db(*g) <= 0.1 * start).unwrap();
        assert!(ninety as f32 <= 2.31 * tau as f32 + 2.0, "burst {burst}: 90% after {ninety} samples");
        assert!(gains.windows(2).all(|w| w[1] >= w[0]), "burst {burst}: the gain only rises");
        let step = gains.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
        assert!(step < 0.01, "burst {burst}: step {step}");
        assert_eq!(*gains.last().unwrap(), 1.0, "burst {burst}: exactly unity");
        assert_eq!(d.reduction_db(), 0.0);
    }
}

#[test]
fn dual_release_snaps_to_exact_unity() {
    let mut d = dual(1.0, 10.0);
    for _ in 0..4800 {
        d.next(6.0, false);
    }
    let gains: Vec<f32> = (0..20 * SR as usize).map(|_| d.next(0.0, false)).collect();
    let first_unity = gains.iter().position(|g| *g == 1.0).unwrap();
    assert!(gains[first_unity..].iter().all(|g| *g == 1.0), "once at unity it stays there");
    assert!(gains[..first_unity].iter().all(|g| -fastmath::gain_to_db(*g) >= 0.0009), "it snaps from under 0.001 dB");
    assert_eq!(d.reduction_db(), 0.0);
    let mut fresh = DualRelease::new();
    assert_eq!(fresh.next(0.0, false), 1.0);
    assert_eq!(fresh.reduction_db(), 0.0);
}

#[test]
fn dual_release_reset_to_and_bad_inputs() {
    let mut d = dual(10.0, 100.0);
    d.reset_to(9.0);
    assert_eq!(d.reduction_db(), 9.0, "s = 0, f = 9");
    // f is the transient stage: with nothing wanted it releases at the release time, not the slow one.
    for _ in 0..4800 {
        d.next(0.0, false);
    }
    assert!((d.reduction_db() - 9.0 * (-1.0f32).exp()).abs() < 0.01, "{}", d.reduction_db());
    for bad in [f32::NAN, f32::NEG_INFINITY, -3.0] {
        d.reset_to(bad);
        assert_eq!(d.reduction_db(), 0.0, "reset_to({bad})");
    }
    d.reset_to(12.0);
    d.reset();
    assert_eq!(d.reduction_db(), 0.0);
    for bad in [f32::NAN, f32::NEG_INFINITY, -6.0] {
        let mut d = dual(1.0, 10.0);
        assert!((0..1000).all(|_| d.next(bad, false) == 1.0), "wanted {bad} counts as 0");
    }
    let mut huge = dual(0.0, 10.0);
    for wanted in [f32::INFINITY, f32::MAX, 1e30, 1e6] {
        let gain = huge.next(wanted, false);
        assert!(gain.is_finite() && (0.0..=1.0).contains(&gain), "wanted {wanted}: gain {gain}");
        assert!(huge.reduction_db().is_finite());
    }
    let mut times = dual(1.0, 10.0);
    times.set_times(f32::NAN, -5.0);
    let mut reference = dual(1.0, 10.0);
    for _ in 0..100 {
        assert_eq!(times.next(10.0, false), reference.next(10.0, false), "bad times are ignored");
    }
}
