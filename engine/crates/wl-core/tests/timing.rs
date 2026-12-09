//! SONG-PACKAGE section 4: the bar/beat grid and the count-in, sample-exact.
mod common;

use common::*;
use wl_core::timing::{BarBeat, CountInClick, Grid, Timeline};
use wl_core::types::*;

fn timeline(song: &Song) -> Timeline {
    Timeline::new(song).unwrap()
}

#[test]
fn lines_at_140_bpm_are_rounded_from_the_segment_start_never_accumulated() {
    // B = 48000 * 60 / 140 = 20571.43 samples; bar = 82285.71.
    let s = song("fast", 1000, &[(1000, 140.0, 4, 4)], 30_000_000, &[]);
    let tl = timeline(&s);
    let beat = |pos| tl.line_at_or_after(pos, Grid::Beat).unwrap();
    let bar = |pos| tl.line_at_or_after(pos, Grid::Bar).unwrap();
    assert_eq!(beat(1001), 21_571); // 21571.43
    assert_eq!(beat(21_572), 42_143); // 42142.86
    assert_eq!(beat(42_144), 62_714); // 62714.29
    assert_eq!(beat(140_000), 145_000); // beat 7 is exact: 1000 + 144000
    assert_eq!(bar(1001), 83_286); // 83285.71
    assert_eq!(bar(83_287), 165_571); // 165571.43
    // Beat 1000 is round(1000 + 1000 * B) = 20572429; adding a rounded beat 1000 times would give 20572000.
    assert_eq!(beat(20_552_000), 20_572_429);
    assert_eq!(beat(20_572_429), 20_572_429, "a line is at or after itself");
    assert_eq!(beat(20_572_430), 20_593_000); // beat 1001: 1000 + 20592000 exactly (7 * 143)
}

#[test]
fn six_eight_counts_eighth_notes() {
    // 6/8 at 120 = 120 eighths a minute: beat 24000, bar 6 * 24000 = 144000.
    let s = song("six-eight", 48_000, &[(48_000, 120.0, 6, 8)], 4_800_000, &[]);
    let tl = timeline(&s);
    assert_eq!(tl.line_at_or_after(48_001, Grid::Bar), Some(192_000));
    assert_eq!(tl.line_at_or_after(48_001, Grid::Beat), Some(72_000));
    assert_eq!(tl.bar_beat(48_000 + 5 * 24_000), BarBeat { bar: 1, beat: 6 });
    assert_eq!(tl.bar_beat(192_000), BarBeat { bar: 2, beat: 1 });
    let plan = tl.count_in(48_000, 1);
    assert_eq!(plan.clicks.len(), 6, "one click per eighth");
    assert!(plan.clicks.windows(2).all(|w| w[1].at - w[0].at == 24_000));
    assert_eq!(plan.clicks.iter().filter(|c| c.accent).count(), 1);
}

#[test]
fn a_tempo_change_on_a_bar_line_restarts_the_grid_from_its_own_start() {
    // 120 bpm 4/4 (bar 96000) for two bars, then 60 bpm 3/4 (beat 48000, bar 144000) from bar 3 at 192000.
    let s = song("change", 0, &[(0, 120.0, 4, 4), (192_000, 60.0, 3, 4)], 2_000_000, &[]);
    let tl = timeline(&s);
    assert_eq!(tl.line_at_or_after(100_000, Grid::Bar), Some(192_000));
    assert_eq!(tl.line_at_or_after(192_001, Grid::Beat), Some(240_000));
    assert_eq!(tl.line_at_or_after(192_001, Grid::Bar), Some(336_000));
    assert_eq!(tl.bar_beat(192_000), BarBeat { bar: 3, beat: 1 });
    assert_eq!(tl.bar_beat(240_000), BarBeat { bar: 3, beat: 2 });
    assert_eq!(tl.bar_beat(336_000), BarBeat { bar: 4, beat: 1 });
    assert_eq!(tl.tempo_at(191_999).bpm, 120.0);
    assert_eq!(tl.tempo_at(192_000).bpm, 60.0);
    assert!(tl.is_bar_line(192_000) && tl.is_bar_line(336_000) && !tl.is_bar_line(288_000));
}

#[test]
fn a_tempo_map_that_breaks_a_rule_is_bad_message() {
    let ok = song("ok", 0, &[(0, 120.0, 4, 4), (192_000, 90.0, 4, 4)], 2_000_000, &[]);
    assert!(Timeline::new(&ok).is_ok());
    let cases: Vec<(&str, Song)> = vec![
        ("empty", song("x", 0, &[], 2_000_000, &[])),
        ("first entry not at the downbeat", song("x", 100, &[(0, 120.0, 4, 4)], 2_000_000, &[])),
        ("later entry off a bar line", song("x", 0, &[(0, 120.0, 4, 4), (190_000, 90.0, 4, 4)], 2_000_000, &[])),
        ("later entry on a beat, not a bar", song("x", 0, &[(0, 120.0, 4, 4), (120_000, 90.0, 4, 4)], 2_000_000, &[])),
        ("not sorted", song("x", 0, &[(0, 120.0, 4, 4), (0, 90.0, 4, 4)], 2_000_000, &[])),
        ("bpm below 20", song("x", 0, &[(0, 19.9, 4, 4)], 2_000_000, &[])),
        ("bpm above 300", song("x", 0, &[(0, 300.1, 4, 4)], 2_000_000, &[])),
        ("bpm NaN", song("x", 0, &[(0, f64::NAN, 4, 4)], 2_000_000, &[])),
        ("denominator 3", song("x", 0, &[(0, 120.0, 4, 3)], 2_000_000, &[])),
        ("numerator 0", song("x", 0, &[(0, 120.0, 0, 4)], 2_000_000, &[])),
    ];
    for (what, s) in cases {
        assert_eq!(Timeline::new(&s).err(), Some(ErrorCode::BadMessage), "{what}");
    }
    for bpm in [20.0, 300.0] {
        assert!(Timeline::new(&song("x", 0, &[(0, bpm, 4, 4)], 2_000_000, &[])).is_ok(), "bpm {bpm} is in range");
    }
}

#[test]
fn before_the_first_downbeat_there_are_no_lines_and_past_the_end_there_are_none() {
    let tl = timeline(&doc::<Song>("song-valid.json")); // 72 bpm 4/4, downbeat 48000, bar 160000
    assert_eq!(tl.line_at_or_after(0, Grid::Beat), Some(48_000));
    assert_eq!(tl.line_at_or_after(48_000, Grid::Bar), Some(48_000));
    assert_eq!(tl.bar_beat(0), BarBeat { bar: 0, beat: 3 }, "the pickup bar is bar 0");
    assert_eq!(tl.bar_beat(48_000), BarBeat { bar: 1, beat: 1 });
    assert_eq!(tl.bar_beat(48_000 + 160_000 + 3 * 40_000), BarBeat { bar: 2, beat: 4 });
    // The last bar line inside the song: 48000 + 52 * 160000 = 8368000; the next one is past 8400000.
    assert_eq!(tl.line_at_or_after(8_368_000, Grid::Bar), Some(8_368_000));
    assert_eq!(tl.line_at_or_after(8_368_001, Grid::Bar), None);
}

#[test]
fn sections_are_found_by_position_id_and_kind() {
    let tl = timeline(&doc::<Song>("song-valid.json"));
    assert_eq!(tl.section_at(0), None, "the pre-roll is in no section");
    assert_eq!(tl.section_at(48_000), Some(0));
    assert_eq!(tl.section_at(687_999), Some(0));
    assert_eq!(tl.section_at(688_000), Some(1));
    assert_eq!(tl.section_index("chorus-2"), Some(4));
    assert_eq!(tl.section_index("nope"), None);
    assert_eq!(tl.next_section_of_kind(700_000, SectionKind::Chorus), Some(2));
    assert_eq!(tl.next_section_of_kind(1_968_000, SectionKind::Chorus), Some(4), "starts AFTER pos");
    assert_eq!(tl.next_section_of_kind(4_528_000, SectionKind::Chorus), None);
}

#[test]
fn the_count_in_ends_on_the_start_bar_line_with_the_pickup_under_it() {
    let tl = timeline(&doc::<Song>("song-valid.json")); // beat 40000, pickup 48000 before bar 1
    let plan = tl.count_in(0, 1);
    assert_eq!((plan.downbeat, plan.lead_in, plan.stems_at), (48_000, 160_000, 112_000));
    let at: Vec<u64> = plan.clicks.iter().map(|c| c.at).collect();
    assert_eq!(at, vec![0, 40_000, 80_000, 120_000], "the last click is a beat before the bar line");
    assert_eq!(plan.clicks.iter().map(|c| c.accent).collect::<Vec<_>>(), vec![true, false, false, false]);

    let two = tl.count_in(688_000, 2);
    assert_eq!((two.downbeat, two.lead_in, two.stems_at), (688_000, 320_000, 320_000));
    assert_eq!(two.clicks.len(), 8);
    assert_eq!(two.clicks[4], CountInClick { at: 160_000, accent: true });

    // From mid-bar: the count-in ends on the next bar line and the rest of the bar plays under it.
    let mid = tl.count_in(48_000 + 20_000, 1);
    assert_eq!((mid.downbeat, mid.lead_in, mid.stems_at), (208_000, 160_000, 20_000));

    let none = tl.count_in(0, 0);
    assert_eq!((none.lead_in, none.stems_at, none.clicks.len()), (48_000, 0, 0));
}

#[test]
fn a_pickup_longer_than_the_count_in_delays_the_count_in_and_is_never_cut() {
    // 72 bpm, 200000 samples of pickup (5 beats) before bar 1; one count-in bar is 160000.
    let s = song("long-pickup", 200_000, &[(200_000, 72.0, 4, 4)], 4_000_000, &[]);
    let plan = timeline(&s).count_in(0, 1);
    assert_eq!((plan.downbeat, plan.lead_in, plan.stems_at), (200_000, 200_000, 0), "stems start at once");
    let at: Vec<u64> = plan.clicks.iter().map(|c| c.at).collect();
    assert_eq!(at, vec![40_000, 80_000, 120_000, 160_000], "the count-in starts later and still ends on bar 1");
}
