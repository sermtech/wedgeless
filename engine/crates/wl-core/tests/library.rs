//! SONG-PACKAGE sections 1-5: song, setlist and group-list rules, checked with the fixtures.
mod common;

use common::*;
use std::collections::BTreeSet;
use wl_core::library::*;
use wl_core::types::*;

fn library() -> Library {
    doc("library-valid.json")
}

fn valid() -> Song {
    doc("song-valid.json")
}

#[test]
fn every_song_fixture_gives_exactly_its_rule() {
    let lib = library();
    assert_eq!(check_song(&valid(), &lib), Ok(vec![]));
    assert_eq!(
        check_song(&doc("song-invalid-click-to-house.json"), &lib),
        Err(SongProblem::ClickOrGuideRouted { stem: "click".into() })
    );
    assert_eq!(
        check_song(&doc("song-invalid-sections-overlap.json"), &lib),
        Err(SongProblem::SectionsOverlap { first: "verse-1".into(), second: "chorus-1".into() })
    );
    assert_eq!(
        check_song(&doc("song-invalid-unknown-group.json"), &lib),
        Err(SongProblem::UnknownGroup { stem: "ag-2".into(), group: "gtr".into() })
    );
    let review = check_song(&doc("song-needs-review.json"), &lib);
    assert_eq!(review, Err(SongProblem::NeedsReview { stems: vec!["cl".into()] }));
    assert_eq!(review.unwrap_err().code(), ErrorCode::NeedsReview);
    assert_eq!(SongProblem::Schema.code(), ErrorCode::BadMessage);
}

#[test]
fn click_and_guide_never_feed_a_group_or_the_house() {
    let lib = library();
    let mut s = valid();
    s.stems[1].group = Some("other".into()); // the guide
    assert_eq!(check_song(&s, &lib), Err(SongProblem::ClickOrGuideRouted { stem: "guide".into() }));
}

#[test]
fn a_role_less_stem_needs_review_but_any_other_broken_rule_comes_first() {
    let lib = library();
    let mut s: Song = doc("song-needs-review.json");
    s.stems.last_mut().unwrap().house = true; // still a review, never sent to the house without a role
    assert_eq!(check_song(&s, &lib), Err(SongProblem::NeedsReview { stems: vec!["cl".into()] }));
    s.tempo_map[0].bpm = 400.0;
    assert!(matches!(check_song(&s, &lib), Err(SongProblem::TempoMap(_))));
}

#[test]
fn each_song_rule_reports_its_own_problem() {
    let lib = library();
    let check = |change: &dyn Fn(&mut Song)| {
        let mut s = valid();
        change(&mut s);
        check_song(&s, &lib)
    };
    assert_eq!(check(&|s| s.schema = 2), Err(SongProblem::Schema));
    assert_eq!(check(&|s| s.id = "Gentle Hall".into()), Err(SongProblem::BadId("Gentle Hall".into())));
    assert_eq!(check(&|s| s.sample_rate = 44_100), Err(SongProblem::SampleRate));
    assert_eq!(check(&|s| s.length_samples = 0), Err(SongProblem::EmptyLength));
    assert!(matches!(check(&|s| s.tempo_map[0].at_sample = 0), Err(SongProblem::TempoMap(_))));
    assert_eq!(check(&|s| s.stems.clear()), Err(SongProblem::NoStems));
    assert_eq!(check(&|s| s.stems[2].channels = 3), Err(SongProblem::Channels { stem: "drums".into() }));
    assert_eq!(check(&|s| s.stems[3].id = "drums".into()), Err(SongProblem::DuplicateStem { stem: "drums".into() }));
    assert_eq!(check(&|s| s.stems[2].group = None), Err(SongProblem::MissingGroup { stem: "drums".into() }));
    assert_eq!(
        check(&|s| s.sections[6].end_sample = 8_400_001),
        Err(SongProblem::SectionRange { section: "outro".into() })
    );
    assert_eq!(
        check(&|s| s.sections[0].end_sample = s.sections[0].start_sample),
        Err(SongProblem::SectionRange { section: "intro".into() })
    );
    assert_eq!(
        check(&|s| s.sections[1].id = "intro".into()),
        Err(SongProblem::DuplicateSection { section: "intro".into() })
    );
    assert_eq!(
        check(&|s| s.sections.swap(1, 2)),
        Err(SongProblem::SectionsOverlap { first: "chorus-1".into(), second: "verse-1".into() }),
        "out of order"
    );
    assert_eq!(check(&|s| s.midi.program = Some(128)), Err(SongProblem::Program));
}

#[test]
fn a_section_start_off_the_bar_grid_is_allowed_with_a_warning() {
    let mut s = valid();
    s.sections[1].start_sample = 700_000;
    s.sections[0].end_sample = 700_000;
    assert_eq!(check_song(&s, &library()), Ok(vec![SongWarning::SectionOffBar { section: "verse-1".into() }]));
}

#[test]
fn the_default_library_is_the_fixture() {
    assert_eq!(default_library(), library());
}

#[test]
fn setlists_need_known_songs_sections_and_a_0_to_2_bar_count_in() {
    let ggf = valid();
    let mut pysp = valid();
    pysp.id = "paper-boats".into();
    let songs = [ggf, pysp];
    let find = |id: &str| songs.iter().find(|s| s.id == id);
    let list: Setlist = doc("setlist-valid.json");
    assert_eq!(check_setlist(&list, find), Ok(()));
    assert_eq!(
        check_setlist(&list, |id: &str| songs[..1].iter().find(|s| s.id == id)),
        Err(SetlistProblem::UnknownSong { index: 1, song_id: "paper-boats".into() })
    );
    let mut bad = list.clone();
    bad.items[0].count_in_bars = 3;
    assert_eq!(check_setlist(&bad, find), Err(SetlistProblem::CountIn { index: 0 }));
    let mut bad = list.clone();
    bad.items[1].start_section = Some("coda".into());
    assert_eq!(
        check_setlist(&bad, find),
        Err(SetlistProblem::UnknownSection { index: 1, song_id: "paper-boats".into(), section: "coda".into() })
    );
    let mut bad = list.clone();
    bad.schema = 0;
    assert_eq!(check_setlist(&bad, find), Err(SetlistProblem::Schema));
    let mut bad = list;
    bad.id = "Sunday!".into();
    assert_eq!(check_setlist(&bad, find), Err(SetlistProblem::BadId("Sunday!".into())));
}

#[test]
fn an_end_section_must_end_after_the_item_starts() {
    let ggf = valid();
    let mut pysp = valid();
    pysp.id = "paper-boats".into();
    let songs = [ggf, pysp];
    let find = |id: &str| songs.iter().find(|s| s.id == id);
    let mut list: Setlist = doc("setlist-valid.json");
    list.schema = 2;
    list.items[0].start_section = Some("chorus-1".into());
    list.items[0].end_section = Some("verse-2".into());
    assert_eq!(check_setlist(&list, find), Ok(()), "verse-2 ends at 4528000, after the start at 1968000");
    // verse-1 ends exactly where chorus-1 starts: the item would end before it started.
    list.items[0].end_section = Some("verse-1".into());
    assert_eq!(
        check_setlist(&list, find),
        Err(SetlistProblem::EndSectionNotAfterStart { index: 0, section: "verse-1".into() })
    );
    // Without a start_section the item starts at 0: only an end at 0 would be refused, and no section ends there.
    list.items[0].start_section = None;
    assert_eq!(check_setlist(&list, find), Ok(()));
    list.items[0].end_section = Some("intro".into());
    assert_eq!(check_setlist(&list, find), Ok(()));
}

#[test]
fn setlist_item_ids_are_1_to_32_kebab_characters_and_unique_in_the_list() {
    let ggf = valid();
    let mut pysp = valid();
    pysp.id = "paper-boats".into();
    let songs = [ggf, pysp];
    let find = |id: &str| songs.iter().find(|s| s.id == id);
    let list: Setlist = doc("setlist-valid.json");
    assert_eq!(check_setlist(&list, find), Ok(()));
    let mut bad = list.clone();
    bad.items[0].id = String::new();
    assert_eq!(check_setlist(&bad, find), Err(SetlistProblem::BadItemId { index: 0, id: String::new() }));
    let mut bad = list.clone();
    bad.items[1].id = "I 2".into();
    assert_eq!(check_setlist(&bad, find), Err(SetlistProblem::BadItemId { index: 1, id: "I 2".into() }));
    let mut bad = list.clone();
    bad.items[0].id = "i".repeat(33);
    assert_eq!(
        check_setlist(&bad, find),
        Err(SetlistProblem::BadItemId { index: 0, id: "i".repeat(33) }),
        "33 characters is one too many"
    );
    let mut bad = list;
    bad.items[1].id = "i1".into();
    assert_eq!(check_setlist(&bad, find), Err(SetlistProblem::DuplicateItemId { index: 1, id: "i1".into() }));
}

#[test]
fn a_row_without_an_id_gets_the_next_i_number_by_its_position() {
    let rows = |n: usize| (0..n).map(|_| item("gentle-hill", 0, None, Transition::Stop)).collect::<Vec<_>>();
    let mut list = Setlist { schema: 1, id: "sunday".into(), name: "Sunday".into(), items: rows(4) };
    // The second row kept the id it was given by an older save.
    list.items[1].id = "i1".into();
    list.fill_item_ids();
    let ids: Vec<String> = list.items.iter().map(|i| i.id.clone()).collect();
    assert_eq!(ids, ["i2", "i1", "i3", "i4"], "i1 is in use, so the first row takes i2; the rest keep their place");
    // Filling twice changes nothing.
    list.fill_item_ids();
    let again: Vec<String> = list.items.iter().map(|i| i.id.clone()).collect();
    assert_eq!(again, ids);
}

#[test]
fn group_ids_in_use_cannot_be_removed_but_names_can_change() {
    let lib = library();
    let in_use: BTreeSet<GroupId> = ["drums".to_string(), "bass".to_string()].into();
    let mut renamed = lib.groups.clone();
    renamed[0].name = "Kit".into();
    assert_eq!(check_groups_change(&lib, &renamed, &in_use), Ok(()));
    let without_drums: Vec<StemGroup> = lib.groups.iter().filter(|g| g.id != "drums").cloned().collect();
    assert_eq!(check_groups_change(&lib, &without_drums, &in_use), Err(ErrorCode::Busy));
    let without_other: Vec<StemGroup> = lib.groups.iter().filter(|g| g.id != "other").cloned().collect();
    assert_eq!(check_groups_change(&lib, &without_other, &in_use), Ok(()));
    let mut dup = lib.groups.clone();
    dup.push(StemGroup { id: "drums".into(), name: "Again".into() });
    assert_eq!(check_groups_change(&lib, &dup, &in_use), Err(ErrorCode::BadMessage));
    let mut bad = lib.groups.clone();
    bad.push(StemGroup { id: "Strings".into(), name: "Strings".into() });
    assert_eq!(check_groups_change(&lib, &bad, &in_use), Err(ErrorCode::BadMessage));
}

// ---- arrangements (CORE-API 11, 2026-11-30 player phase 5) ----

/// A block of an arrangement: a section, no trim, no early pickup.
fn block(id: &str, section: &str) -> ArrangementBlock {
    ArrangementBlock { id: id.into(), section_id: section.into(), from_bar: None, to_bar: None, early_beats: 0 }
}

/// The fixture song with one arrangement `id` of `blocks` (its sections are two bars of 4/4 at 72 bpm).
fn with_arrangement(id: &str, blocks: Vec<ArrangementBlock>) -> Song {
    let mut s = valid();
    s.arrangements = vec![Arrangement { id: id.into(), name: id.into(), blocks }];
    s
}

#[test]
fn a_song_with_an_arrangement_passes_and_its_blocks_may_repeat_a_section() {
    let lib = library();
    let s = with_arrangement("short", vec![block("b1", "intro"), block("b2", "chorus-1"), block("b3", "intro")]);
    assert_eq!(check_song(&s, &lib), Ok(vec![]));
}

#[test]
fn an_arrangement_block_naming_a_section_the_song_lacks_is_refused_with_the_block_named() {
    let lib = library();
    let s = with_arrangement("short", vec![block("b1", "intro"), block("b2", "nope")]);
    let problem = check_song(&s, &lib).unwrap_err();
    assert_eq!(problem.code(), ErrorCode::NotFound);
    let text = problem.to_string();
    assert!(text.contains("b2") && text.contains("nope"), "{text}");
    // A song edited so that a section an arrangement uses is gone says which block lost it.
    let mut s = with_arrangement("short", vec![block("b1", "chorus-1")]);
    s.sections.retain(|x| x.id != "chorus-1");
    let text = check_song(&s, &lib).unwrap_err().to_string();
    assert!(text.contains("b1") && text.contains("chorus-1"), "{text}");
}

#[test]
fn an_arrangement_without_blocks_or_with_bad_bars_or_ids_is_refused() {
    let lib = library();
    assert_eq!(
        check_song(&with_arrangement("short", vec![]), &lib),
        Err(SongProblem::EmptyArrangement { arrangement: "short".into() })
    );
    // The fixture's intro is four bars of 4/4: bar 5 is past it, and bar 2 to bar 1 trims nothing.
    let mut past = block("b1", "intro");
    past.to_bar = Some(5);
    assert_eq!(
        check_song(&with_arrangement("short", vec![past]), &lib),
        Err(SongProblem::BlockBars { arrangement: "short".into(), block: "b1".into() })
    );
    let mut backwards = block("b1", "intro");
    backwards.from_bar = Some(2);
    backwards.to_bar = Some(1);
    assert_eq!(
        check_song(&with_arrangement("short", vec![backwards]), &lib),
        Err(SongProblem::BlockBars { arrangement: "short".into(), block: "b1".into() })
    );
    let mut early = block("b1", "intro");
    early.early_beats = 5;
    assert_eq!(
        check_song(&with_arrangement("short", vec![early]), &lib),
        Err(SongProblem::EarlyBeats { arrangement: "short".into(), block: "b1".into() })
    );
    let dup = vec![block("b1", "intro"), block("b1", "chorus-1")];
    assert_eq!(
        check_song(&with_arrangement("short", dup), &lib),
        Err(SongProblem::DuplicateBlock { arrangement: "short".into(), block: "b1".into() })
    );
    let bad = vec![block("B 1", "intro")];
    assert_eq!(
        check_song(&with_arrangement("short", bad), &lib),
        Err(SongProblem::BadBlockId { arrangement: "short".into(), block: "B 1".into() })
    );
    let mut two = with_arrangement("short", vec![block("b1", "intro")]);
    two.arrangements.push(Arrangement { id: "short".into(), name: "again".into(), blocks: vec![block("b1", "intro")] });
    assert_eq!(check_song(&two, &lib), Err(SongProblem::DuplicateArrangement { arrangement: "short".into() }));
}

#[test]
fn a_setlist_row_with_an_arrangement_needs_schema_2_and_a_known_arrangement() {
    let ggf = with_arrangement("short", vec![block("b1", "intro")]);
    let songs = [ggf];
    let find = |id: &str| songs.iter().find(|s| s.id == id);
    let rows = vec![item("gentle-hill", 0, None, Transition::Stop)];
    let mut list = Setlist { schema: 1, id: "set".into(), name: "set".into(), items: rows };
    list.fill_item_ids();
    assert_eq!(list.schema_needed(), 1);
    list.items[0].arrangement_id = Some("short".into());
    assert_eq!(list.schema_needed(), 2, "an arrangement_id is a schema 2 value");
    assert_eq!(check_setlist(&list, find), Err(SetlistProblem::NeedsSchema2 { index: 0 }));
    let saved = list.as_saved();
    assert_eq!(saved.schema, 2);
    assert_eq!(check_setlist(&saved, find), Ok(()));
    let mut bad = saved.clone();
    bad.items[0].arrangement_id = Some("long".into());
    assert_eq!(
        check_setlist(&bad, find),
        Err(SetlistProblem::UnknownArrangement {
            index: 0,
            song_id: "gentle-hill".into(),
            arrangement: "long".into(),
        })
    );
}

#[test]
fn a_row_that_ends_its_song_at_a_section_cannot_also_play_an_arrangement() {
    let ggf = with_arrangement("short", vec![block("b1", "intro"), block("b2", "chorus-1")]);
    let songs = [ggf];
    let find = |id: &str| songs.iter().find(|s| s.id == id);
    let mut list = Setlist {
        schema: 2,
        id: "set".into(),
        name: "set".into(),
        items: vec![item("gentle-hill", 0, None, Transition::Stop)],
    };
    list.fill_item_ids();
    list.items[0].arrangement_id = Some("short".into());
    list.items[0].end_section = Some("intro".into());
    assert_eq!(check_setlist(&list, find), Err(SetlistProblem::EndSectionWithArrangement { index: 0 }));
}

#[test]
fn a_start_section_with_an_arrangement_must_be_a_section_of_a_block() {
    let ggf = with_arrangement("short", vec![block("b1", "intro")]);
    let songs = [ggf];
    let find = |id: &str| songs.iter().find(|s| s.id == id);
    let mut list = Setlist {
        schema: 2,
        id: "set".into(),
        name: "set".into(),
        items: vec![item("gentle-hill", 0, Some("intro"), Transition::Stop)],
    };
    list.fill_item_ids();
    list.items[0].arrangement_id = Some("short".into());
    assert_eq!(check_setlist(&list, find), Ok(()));
    // The song has a chorus-1 section, but the arrangement has no block for it.
    list.items[0].start_section = Some("chorus-1".into());
    assert_eq!(
        check_setlist(&list, find),
        Err(SetlistProblem::StartSectionOfNoBlock { index: 0, section: "chorus-1".into() })
    );
}
