//! Stem roles from file names.
//!
//! ORIGIN: track-name rules (words normalised, then pattern matching) and a reviewed test table of stem names (340
//! names, data/track_roles_table.json).
//! The first rule whose pattern matches whole words of the name wins; a rule with no role leaves the name unrecognised.
//!
//! MAPPING from the table's role names to Wedgeless roles (SONG-PACKAGE section 3), tested over the 340 names:
//!
//! | Table role | Wedgeless role |
//! |---|---|
//! | playback.click | guide when the words hold guide, cue or count; else click |
//! | playback.tracks, fx.reverb, fx.delay | fx |
//! | drums.kick, snare, toms, overheads, room | drums |
//! | drums.hihat | drums when the words hold hat or aux drums; else percussion (perc, shaker, tamb, djembe, ...) |
//! | bass.amp, bass.di | bass |
//! | keys.piano, keys.organ | keys |
//! | keys.synth | synth when the words hold synth, moog, nord or sampler; else keys |
//! | keys.pads | pad |
//! | guitars.* | guitar |
//! | vocals.* | vocals |
//! | other.brass, other.solo, other.strings | other |
//! | no role (null) | no role |

use fancy_regex::Regex;
use std::sync::LazyLock;
use wl_core::types::StemRole;

const VOCAL: &str = r"(?:vox|vocals?)";
const VOICE_PART: &str = r"(?:backing|background|backup|back|bg|harmony|alto|alt|tenor|ten|soprano|sop)";

/// (table role, pattern over the normalised words), in the table's order.
fn rules() -> Vec<(Option<&'static str>, String)> {
    let r = |role: &'static str, p: &str| (Some(role), p.to_string());
    vec![
        r("playback.click", r"clicks?|clk|metronome|cues?|guides?|counts?|smpte|timecode|scratch"),
        (None, r"bass close|main pair".to_string()),
        r("playback.tracks", r"loops?|backing tracks?"),
        r("fx.reverb", r"reverb|verb"),
        r("fx.delay", r"delay"),
        r("other.brass", r"sax|saxophone"),
        r("other.solo", r"pipes|flute|whistle"),
        r("drums.toms", r"tenor drum"),
        r(
            "vocals.choir",
            &format!(r"tenors|basses|sopranos|altos|choirs?|oohs?|gangs?|bass {VOCAL}|{VOCAL} bass"),
        ),
        r("vocals.lead", &format!(r"lead vox|lead vocal|vox lead|ld {VOCAL}")),
        r(
            "vocals.backing",
            &format!(
                r"bgvs?|bvs|group vocals?|echo vox|\d+ (?:nd|rd|th) {VOCAL}|{VOCAL} (?:fx|chops?|0*(?:[2-9]|[1-9]\d))|{VOICE_PART} {VOCAL}|{VOCAL} {VOICE_PART}|adlib|bbox|beatbox"
            ),
        ),
        r("vocals.lead", VOCAL),
        r("drums.room", r"drums? room"),
        r(
            "drums.hihat",
            r"hi ?hat|hat|aux drums|perc|percussion|percusion|shaker|tamb|tambourine|djembe|cajon|congas?|marimba|glockenspiel|timpani",
        ),
        r("drums.kick", r"kick|kik"),
        r("drums.snare", r"snare|snr"),
        r("drums.toms", r"toms?|rack tom|floor tom"),
        r("drums.overheads", r"oh|overheads?"),
        r("drums.kick", r"drums?"),
        r("bass.amp", r"bass (?:amp|mic)"),
        r("bass.di", r"bass"),
        r("keys.piano", r"piano|grand|rhodes|wurli|una corda"),
        r("guitars.rhythm", r"(?:electric|elect|elec|eg) (?:6|12) strings?"),
        r(
            "guitars.acoustic",
            r"ag|a gtr|ac (?:gtr|guitars?)|(?:acoustic|acc) (?:gtr|guitars?)|(?:6|12) strings?|ukulele|uke|banjo",
        ),
        r("guitars.lead", r"lap steel|gtr lead|(?:lead|ld) (?:gtr|guitar)"),
        r("guitars.rhythm", r"eg|gtr|guitars?"),
        r("keys.organ", r"organ|b 3|hammond|leslie"),
        r("keys.synth", r"keys?|synths?|moog|nord|sampler"),
        r("keys.pads", r"pads?"),
        r("other.strings", r"strings?|violin|viola|cello"),
        r("other.brass", r"brass|horns?|trumpet|trombone"),
        r("guitars.acoustic", r"acoustic|acc"),
        r("guitars.rhythm", r"electric|elect|elec"),
        r("vocals.lead", r"ld"),
        r("vocals.backing", r"backing|background|backup|bg|harmony|alto|tenor|ten|soprano|sop"),
        r("drums.room", r"rooms?"),
        r("playback.tracks", r"tracks|fx|sfx|extras"),
    ]
}

fn whole_words(pattern: &str) -> Regex {
    Regex::new(&format!("(?<![a-z0-9])(?:{pattern})(?![a-z0-9])")).expect("role pattern")
}

static COMPILED: LazyLock<Vec<(Option<&'static str>, Regex)>> =
    LazyLock::new(|| rules().into_iter().map(|(role, p)| (role, whole_words(&p))).collect());

static NUMBER_PREFIX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?!(?:6|12)[ _-]?string(?![a-z]))\d+[._ ]+").expect("number prefix")
});
static CAMEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?<=[a-z])(?=[A-Z])").expect("camel"));
static LETTER_DIGIT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?<=[A-Za-z])(?=\d)|(?<=\d)(?=[A-Za-z])").expect("letter digit"));
static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[a-z0-9]+").expect("word"));

/// Lower-case words of a track name without its number prefix: "07_LeadVox1" is "lead vox 1".
fn words(name: &str) -> String {
    let name = NUMBER_PREFIX.replace(name, "");
    let name = CAMEL.replace_all(&name, " ");
    let name = LETTER_DIGIT.replace_all(&name, " ");
    let lower = name.to_lowercase();
    WORD.find_iter(&lower).map(|m| m.expect("word match").as_str().to_string()).collect::<Vec<_>>().join(" ")
}

fn has_word(words: &str, pattern: &str) -> bool {
    whole_words(pattern).is_match(words).expect("word test")
}

/// The table's own role name for a stem name (the file name without its extension); None when no rule knows it.
fn table_role(name: &str) -> Option<&'static str> {
    let w = words(name);
    for (role, re) in COMPILED.iter() {
        if re.is_match(&w).expect("rule match") {
            return *role;
        }
    }
    None
}

/// Wedgeless rules after the table's (CORE-API 11, 2026-11-27): trig / trigger -> drums, singer -> vocals. None for
/// any other name.
pub(crate) fn wedgeless_role(name: &str) -> Option<StemRole> {
    let w = words(name);
    if has_word(&w, r"trigs?|triggers?") {
        Some(StemRole::Drums)
    } else if has_word(&w, r"singers?") {
        Some(StemRole::Vocals)
    } else {
        None
    }
}

/// The Wedgeless role a stem file name implies (mapping in the module doc); None when the rules do not recognise it.
pub fn role_from_name(name: &str) -> Option<StemRole> {
    let af = table_role(name)?;
    let w = words(name);
    Some(match af {
        "playback.click" if has_word(&w, r"guides?|cues?|counts?") => StemRole::Guide,
        "playback.click" => StemRole::Click,
        "playback.tracks" | "fx.reverb" | "fx.delay" => StemRole::Fx,
        "drums.hihat" if has_word(&w, r"hi ?hat|hat|aux drums") => StemRole::Drums,
        "drums.hihat" => StemRole::Percussion,
        "bass.amp" | "bass.di" => StemRole::Bass,
        "keys.synth" if has_word(&w, r"synths?|moog|nord|sampler") => StemRole::Synth,
        "keys.piano" | "keys.organ" | "keys.synth" => StemRole::Keys,
        "keys.pads" => StemRole::Pad,
        other if other.starts_with("drums.") => StemRole::Drums,
        other if other.starts_with("guitars.") => StemRole::Guitar,
        other if other.starts_with("vocals.") => StemRole::Vocals,
        other if other.starts_with("other.") => StemRole::Other,
        other => unreachable!("unmapped table role {other}"),
    })
}
