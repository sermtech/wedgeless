//! Personal mixes, safety settings and effect settings (CORE-API 5.1, 5.4, 7, 8). Rules: `crate::mixer`.
use super::ids::{Db, MusicianId};
use super::source::Source;
use super::ParamMap;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// One musician's personal mix (CORE-API 5.4 `Mix`). The server's `mixer::MixState` owns these; the engine renders.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Mix {
    /// What this mix hears, by source (`in:n`, `grp:id`, `click`, `guide`, `fx:*`, `house`; never `mix:*` or
    /// `solo`). Written with the keys in the order of their wire strings, the order a `delta` has them in, so a
    /// client that lists a mix by its keys sees the same order after every push.
    #[serde(serialize_with = "super::serde_util::sends_by_name")]
    pub sends: BTreeMap<Source, SendState>,
    /// The sources "More me" raises; a new musician starts with none.
    pub me: Vec<Source>,
    /// null..0 dB, applied BEFORE the limiter.
    pub master_db: Db,
    pub tone: Tone,
    /// This musician's limiter ceiling (-12..0 dBFS), kept equal to its safety setting.
    pub ceiling_db: f32,
    pub buffer: BufferMode,
}

/// One send of a mix. `db` null..+10, `pan` -1..1.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SendState {
    pub db: Db,
    pub mute: bool,
    pub pan: f32,
}

/// The phone bus tone tilt (CORE-API 5.1 `set_tone`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tone {
    Warmer,
    Natural,
    Brighter,
}

impl Tone {
    /// Tilt of the phone bus EQ: -3 / 0 / +3 dB (CORE-API 5.1).
    pub fn tilt_db(self) -> f32 {
        match self {
            Tone::Warmer => -3.0,
            Tone::Natural => 0.0,
            Tone::Brighter => 3.0,
        }
    }
}

/// The phone's jitter buffer target (CORE-API 5.1 `set_buffer`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BufferMode {
    Safer,
    Balanced,
    Faster,
}

/// Hearing-safety settings of one musician (CORE-API section 8; `S` in 5.4).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Safety {
    /// -12..0 dBFS.
    pub ceiling_db: f32,
    /// -40..0 dB below the saved master.
    pub safe_start_db: f32,
    /// 500..10000 ms.
    pub fade_in_ms: u32,
}

impl Safety {
    /// The defaults of CORE-API section 8 (our assumption; the engineer changes them).
    pub const DEFAULT: Safety = Safety { ceiling_db: -6.0, safe_start_db: -20.0, fade_in_ms: 4000 };
}

/// `safety` in the engineer's state: `{default: S, <musician_id>: S}`. A musician id "default" would collide, so the
/// server never makes one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SafetyBook {
    pub default: Safety,
    #[serde(flatten)]
    pub musicians: BTreeMap<MusicianId, Safety>,
}

impl SafetyBook {
    /// The settings in force for a musician: its own, else the default.
    pub fn for_musician(&self, musician_id: &str) -> Safety {
        self.musicians.get(musician_id).copied().unwrap_or(self.default)
    }
}

/// `fx` in the engineer's state: `{reverb: {flavor, params}, delay: {flavor, params}}` (CORE-API 5.4, 7).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FxState {
    pub reverb: FxUnit<ReverbFlavor>,
    pub delay: FxUnit<DelayFlavor>,
}

/// One input's shared sends into the two effects, null..+6 dB (`strip.set_fx_send`, CORE-API 7 and 11); null = none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FxSends {
    pub reverb: Db,
    pub delay: Db,
}

impl FxSends {
    /// The send into `fx`.
    pub fn get(&self, fx: super::source::FxKind) -> Db {
        match fx {
            super::source::FxKind::Reverb => self.reverb,
            super::source::FxKind::Delay => self.delay,
        }
    }

    /// Sets the send into `fx`.
    pub fn set(&mut self, fx: super::source::FxKind, db: Db) {
        match fx {
            super::source::FxKind::Reverb => self.reverb = db,
            super::source::FxKind::Delay => self.delay = db,
        }
    }
}

/// One shared effect: its flavor and its wl-dsp params.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FxUnit<F> {
    pub flavor: F,
    pub params: ParamMap,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReverbFlavor {
    Room,
    Hall,
    Plate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DelayFlavor {
    Clean,
    Tape,
}
