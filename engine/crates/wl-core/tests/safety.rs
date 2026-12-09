//! CORE-API section 8: safe start, fade-in and the latched "Fade all ears", per musician.
use wl_core::safety::{Envelope, EnvelopeTrigger::*};
use wl_core::types::Safety;

fn db(gain: f32) -> f32 {
    20.0 * gain.log10()
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.01
}

#[test]
fn join_starts_20_db_down_and_fades_in_to_the_saved_level_over_4_s() {
    let mut env = Envelope::new(Safety::DEFAULT, false);
    assert_eq!(env.gain_at(500), 0.0, "silent before a join");
    env.trigger(Join, 1000);
    assert!(close(db(env.gain_at(1000)), -20.0));
    assert!(close(db(env.gain_at(1000 + 96_000)), -10.0), "halfway in dB after 2 s");
    assert!(env.fading_at(1000 + 191_999));
    assert_eq!(env.gain_at(1000 + 192_000), 1.0);
    assert!(!env.fading_at(1000 + 192_000));
    let gains: Vec<f32> = (0..200).map(|i| env.gain_at(1000 + i * 1000)).collect();
    assert!(gains.windows(2).all(|w| w[1] >= w[0]), "never louder then quieter while fading in");
    let mut block = [0.0f32; 128];
    env.fill(1000 + 50_000, &mut block);
    assert!(block.iter().enumerate().all(|(i, g)| *g == env.gain_at(1000 + 50_000 + i as u64)));
}

#[test]
fn reconnect_unfade_and_device_restart_go_through_safe_start_again() {
    for trigger in [Reconnect, Unfade, DeviceRestart, Join] {
        let mut env = Envelope::new(Safety::DEFAULT, false);
        env.trigger(Join, 0);
        assert_eq!(env.gain_at(500_000), 1.0);
        env.trigger(trigger, 500_000);
        assert!(close(db(env.gain_at(500_000)), -20.0), "{trigger:?} restarts at the safe start");
        assert_eq!(env.gain_at(500_000 + 192_000), 1.0);
    }
}

#[test]
fn fade_all_ears_reaches_silence_in_1_s_and_stays_latched_until_unfade() {
    let mut env = Envelope::new(Safety::DEFAULT, false);
    env.trigger(Join, 0);
    env.trigger(FadeAll, 300_000);
    assert!(env.faded());
    assert_eq!(env.gain_at(300_000), 1.0);
    assert!(close(env.gain_at(324_000), 0.5));
    assert!(env.fading_at(347_999));
    assert_eq!(env.gain_at(348_000), 0.0);
    for trigger in [Join, Reconnect, DeviceRestart] {
        env.trigger(trigger, 400_000);
        assert_eq!(env.gain_at(400_000), 0.0, "{trigger:?} while faded stays silent");
        assert_eq!(env.gain_at(900_000), 0.0);
    }
    env.trigger(Unfade, 1_000_000);
    assert!(!env.faded());
    assert!(close(db(env.gain_at(1_000_000)), -20.0), "unfade comes back through the safe start");
    assert_eq!(env.gain_at(1_192_000), 1.0);
}

#[test]
fn a_listener_that_comes_back_during_the_fade_to_silence_hears_none_of_the_rest_of_it() {
    for trigger in [Join, Reconnect, DeviceRestart] {
        let mut env = Envelope::new(Safety::DEFAULT, false);
        env.trigger(Join, 0);
        env.trigger(FadeAll, 300_000);
        env.trigger(trigger, 310_000);
        for at in [310_000, 320_000, 348_000] {
            assert_eq!(env.gain_at(at), 0.0, "{trigger:?} 10000 samples into the fade, at {at}");
        }
        env.trigger(Unfade, 400_000);
        assert!(close(db(env.gain_at(400_000)), -20.0), "{trigger:?}: unfade comes back through the safe start");
    }
}

#[test]
fn a_phone_that_joins_while_ears_are_faded_stays_silent() {
    let mut env = Envelope::new(Safety::DEFAULT, true);
    assert!(env.faded());
    env.trigger(Join, 0);
    assert_eq!(env.gain_at(0), 0.0);
    assert_eq!(env.gain_at(10_000_000), 0.0);
    assert!(!env.fading_at(0));
}

#[test]
fn fade_all_during_a_fade_in_starts_from_the_current_gain() {
    let mut env = Envelope::new(Safety::DEFAULT, false);
    env.trigger(Join, 0);
    let now = env.gain_at(96_000); // about -10 dB
    env.trigger(FadeAll, 96_000);
    assert_eq!(env.gain_at(96_000), now, "no jump up");
    assert!(env.gain_at(96_001) <= now);
    assert_eq!(env.gain_at(96_000 + 48_000), 0.0);
}

#[test]
fn each_musician_uses_its_own_safe_start_and_fade_in() {
    let own = Safety { ceiling_db: -3.0, safe_start_db: -40.0, fade_in_ms: 500 };
    let mut env = Envelope::new(own, false);
    env.trigger(Join, 0);
    assert!(close(db(env.gain_at(0)), -40.0));
    assert_eq!(env.gain_at(24_000), 1.0, "500 ms fade-in");
    // New settings as the fade-in starts: the rise takes the new length.
    let mut env = Envelope::new(Safety::DEFAULT, false);
    env.trigger(Join, 0);
    env.set_settings(Safety { fade_in_ms: 8000, ..Safety::DEFAULT }, 0);
    assert!(close(db(env.gain_at(192_000)), -10.0), "now halfway through 8 s");
    assert_eq!(env.gain_at(384_000), 1.0);
}

#[test]
fn settings_outside_their_ranges_never_skip_the_safe_start_or_the_fade_in() {
    let bad = Safety { ceiling_db: -6.0, safe_start_db: f32::NAN, fade_in_ms: 0 };
    let mut env = Envelope::new(bad, false);
    env.trigger(Join, 0);
    assert!(close(db(env.gain_at(0)), -40.0), "NaN safe start: the quietest start");
    assert!(env.gain_at(23_999) < 1.0, "fade-in held to at least 500 ms");
    let deep = Safety { safe_start_db: -90.0, ..Safety::DEFAULT };
    let mut env = Envelope::new(deep, false);
    env.trigger(Join, 0);
    assert!(close(db(env.gain_at(0)), -40.0));
}
