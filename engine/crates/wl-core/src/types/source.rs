//! Source ids (CORE-API section 4).
use super::ids::{is_kebab_id, GroupId, MusicianId, StemId};
use serde::{de, Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::str::FromStr;

/// A source id. Parses from and prints as the wire string: `in:<n>`, `grp:<id>`, `click`, `guide`, `fx:reverb`,
/// `fx:delay`, `house`, `mix:<musician_id>`, `solo`, `stem:<stem_id>`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Source {
    /// Device input n (1-based) after its input strip; a stereo pair is addressed by its first channel.
    Input(u32),
    /// A library stem group, after its house track level.
    Group(GroupId),
    /// The song's click stem plus the synthesised count-in.
    Click,
    /// The song's guide stem.
    Guide,
    /// A shared effect return.
    Fx(FxKind),
    /// The stereo sum of every stem group after its house level (never click or guide): the house mix for small
    /// devices, on a house output or in a mix (CORE-API 11, E2E fix wave).
    House,
    /// That musician's whole mix after its phone bus; outputs only.
    Mix(MusicianId),
    /// The engineer's listen bus (`solo.set`); outputs only.
    Solo,
    /// One stem of the playing song, before its level (`solo.set` only: it is never in a mix or a patch;
    /// CORE-API 11, 2026-11-30).
    Stem(StemId),
}

/// The two shared effects (CORE-API section 7).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FxKind {
    Reverb,
    Delay,
}

impl Source {
    /// `mix:*` and `solo` may only feed outputs, never a mix (CORE-API section 4, "outputs only").
    pub fn is_output_only(&self) -> bool {
        matches!(self, Source::Mix(_) | Source::Solo)
    }

    /// `solo.set` only, never a mix or a patch output (`stem:<id>`, CORE-API 11, 2026-11-30).
    pub fn is_listen_only(&self) -> bool {
        matches!(self, Source::Stem(_))
    }
}

/// A string that is not a source id (the `unknown_source` error code).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("unknown source id {0:?}")]
pub struct UnknownSource(pub String);

impl FromStr for Source {
    type Err = UnknownSource;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bad = || UnknownSource(s.to_string());
        match s {
            "click" => return Ok(Source::Click),
            "guide" => return Ok(Source::Guide),
            "solo" => return Ok(Source::Solo),
            "house" => return Ok(Source::House),
            _ => {}
        }
        let (kind, rest) = s.split_once(':').ok_or_else(bad)?;
        match kind {
            "in" => {
                // 1-based, no leading zeros, so that printing gives back the same string.
                let digits = !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) && !rest.starts_with('0');
                if !digits {
                    return Err(bad());
                }
                rest.parse().map(Source::Input).map_err(|_| bad())
            }
            // A stem id is the song's own (SONG-PACKAGE 3): any id without a ':' prints and parses back.
            "stem" if !rest.is_empty() && !rest.contains(':') => Ok(Source::Stem(rest.to_string())),
            "grp" if is_kebab_id(rest) => Ok(Source::Group(rest.to_string())),
            "mix" if is_kebab_id(rest) => Ok(Source::Mix(rest.to_string())),
            "fx" => match rest {
                "reverb" => Ok(Source::Fx(FxKind::Reverb)),
                "delay" => Ok(Source::Fx(FxKind::Delay)),
                _ => Err(bad()),
            },
            _ => Err(bad()),
        }
    }
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Source::Input(n) => write!(f, "in:{n}"),
            Source::Group(g) => write!(f, "grp:{g}"),
            Source::Click => f.write_str("click"),
            Source::Guide => f.write_str("guide"),
            Source::Fx(FxKind::Reverb) => f.write_str("fx:reverb"),
            Source::Fx(FxKind::Delay) => f.write_str("fx:delay"),
            Source::Mix(m) => write!(f, "mix:{m}"),
            Source::Solo => f.write_str("solo"),
            Source::House => f.write_str("house"),
            Source::Stem(id) => write!(f, "stem:{id}"),
        }
    }
}

impl Serialize for Source {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Source {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl de::Visitor<'_> for V {
            type Value = Source;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a source id (CORE-API section 4)")
            }
            fn visit_str<E: de::Error>(self, s: &str) -> Result<Source, E> {
                s.parse().map_err(E::custom)
            }
        }
        d.deserialize_str(V)
    }
}
