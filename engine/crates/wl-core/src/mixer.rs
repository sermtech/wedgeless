//! Personal mixes (CORE-API 5.1, 5.3, 7): the server owns a `MixState`, applies every mix message to it, replies
//! with the applied value, saves it, and sends the new `Mix` to the engine. Gains for the engine come from
//! `send_gains` and `master_gain`.

use crate::types::limits::{CEILING_DB, MASTER_MAX_DB, MORE_ME_DOWN_DB, MORE_ME_UP_DB, PAN, SEND_MAX_DB};
use crate::types::{BufferMode, Db, ErrorCode, Mix, MixCmd, MusicianId, SendState, Source, Tone};
use std::collections::{BTreeMap, BTreeSet};

/// The send level every input, stem group, click and guide starts at in a new mix (CORE-API 11, E2E fix wave: -10 dB
/// was too quiet to tell from silence).
pub const START_SEND_DB: f32 = -6.0;
/// The master a new mix starts at (the safety envelope fades it in on join and the phone bus limiter holds the
/// ceiling).
pub const START_MASTER_DB: f32 = 0.0;

/// What a mix change replies with: `Db` = `ok {applied_db}` (set_send, set_master), `Pos` = `ok {applied_pos}`
/// (set_pan), `Done` = a bare `ok`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Applied {
    Db(Db),
    Pos(f32),
    Done,
}

/// Every musician's mix, its default mix ("Engineer's mix", CORE-API 11) and the sources a mix may use.
#[derive(Clone, Debug, PartialEq)]
pub struct MixState {
    mixes: BTreeMap<MusicianId, Mix>,
    defaults: BTreeMap<MusicianId, Mix>,
    known: BTreeSet<Source>,
}

impl MixState {
    /// From the saved mixes, with no saved defaults. Call `set_known_sources` before the first `apply`.
    pub fn new(mixes: BTreeMap<MusicianId, Mix>) -> Self {
        Self::with_defaults(mixes, BTreeMap::new())
    }

    /// From the saved mixes and default mixes (`SavedState.default_mixes`). A musician with no saved default gets
    /// its current mix as the default (our reading); defaults of unknown musicians are dropped.
    pub fn with_defaults(mixes: BTreeMap<MusicianId, Mix>, mut defaults: BTreeMap<MusicianId, Mix>) -> Self {
        defaults.retain(|id, _| mixes.contains_key(id));
        for (id, mix) in &mixes {
            defaults.entry(id.clone()).or_insert_with(|| mix.clone());
        }
        MixState { mixes, defaults, known: BTreeSet::new() }
    }

    /// Every musician's default mix, to save as `SavedState.default_mixes`.
    pub fn defaults(&self) -> &BTreeMap<MusicianId, Mix> {
        &self.defaults
    }

    /// The sources a mix may use: `in:n` of every patch input, `grp:id` of every library group, `click`, `guide`,
    /// `fx:reverb`, `fx:delay`, `house`. Anything else in a mix message is `unknown_source` (`mix:*` and `solo` always are).
    pub fn set_known_sources(&mut self, sources: BTreeSet<Source>) {
        self.known = sources;
    }

    /// Removes from every mix (and default mix) the sends of sources that are no longer known, e.g. an input the
    /// patch dropped, so a mix never plays a channel the patch no longer names.
    pub fn prune_unknown(&mut self) {
        for mix in self.mixes.values_mut().chain(self.defaults.values_mut()) {
            mix.sends.retain(|s, _| self.known.contains(s));
            mix.me.retain(|s| self.known.contains(s));
        }
    }

    /// Adds a new musician's mix: no "Me" sources, `ceiling_db` from its safety settings, every input, stem group,
    /// click and guide at `START_SEND_DB` (unmuted, centred), the effect returns off (a silent send; `house` has
    /// none until a client sets it), master `START_MASTER_DB`, tone natural, buffer balanced. Returns it.
    /// A musician that already has a mix keeps it (only its ceiling follows `ceiling_db`). A new mix is also the
    /// musician's default.
    pub fn add(&mut self, musician_id: &str, ceiling_db: f32) -> &Mix {
        let sends: BTreeMap<Source, SendState> = self
            .known
            .iter()
            .filter(|s| !s.is_output_only() && **s != Source::House)
            .map(|s| {
                let db = if matches!(s, Source::Fx(_)) { None } else { Some(START_SEND_DB) };
                (s.clone(), SendState { db, mute: false, pan: 0.0 })
            })
            .collect();
        let mix = self.mixes.entry(musician_id.to_string()).or_insert_with(|| Mix {
            sends,
            me: Vec::new(),
            master_db: Some(START_MASTER_DB),
            tone: Tone::Natural,
            ceiling_db,
            buffer: BufferMode::Balanced,
        });
        mix.ceiling_db = ceiling_db;
        if !self.defaults.contains_key(musician_id) {
            self.defaults.insert(musician_id.to_string(), mix.clone());
        }
        mix
    }

    pub fn remove(&mut self, musician_id: &str) -> Option<Mix> {
        self.defaults.remove(musician_id);
        self.mixes.remove(musician_id)
    }

    pub fn get(&self, musician_id: &str) -> Option<&Mix> {
        self.mixes.get(musician_id)
    }

    /// Puts one musician's mix back as it was (a change the engine refused), leaving every other musician's mix as
    /// it is. A musician that has none keeps none.
    pub fn put(&mut self, musician_id: &str, mix: Mix) {
        if let Some(slot) = self.mixes.get_mut(musician_id) {
            *slot = mix;
        }
    }

    pub fn all(&self) -> &BTreeMap<MusicianId, Mix> {
        &self.mixes
    }

    /// Keeps `Mix.ceiling_db` equal to the musician's safety ceiling after `safety.set`. `out_of_range` outside
    /// -12..0 (the limiter's range), `not_found` for an unknown musician.
    pub fn set_ceiling(&mut self, musician_id: &str, ceiling_db: f32) -> Result<(), ErrorCode> {
        if !CEILING_DB.contains(&ceiling_db) {
            return Err(ErrorCode::OutOfRange);
        }
        let mix = self.mixes.get_mut(musician_id).ok_or(ErrorCode::NotFound)?;
        mix.ceiling_db = ceiling_db;
        Ok(())
    }

    fn check_source(&self, source: &Source) -> Result<(), ErrorCode> {
        if source.is_output_only() || !self.known.contains(source) {
            return Err(ErrorCode::UnknownSource);
        }
        Ok(())
    }

    /// Applies one mix message to `musician_id`'s mix and only that mix. Errors: `not_found` (no such musician, or
    /// `more_me` with no "Me" sources), `unknown_source`, `out_of_range` (send above +10, master above 0, pan outside
    /// -1..1, step not +1/-1). `more_me`: see `more_me`. `reset_mix` restores the default mix but keeps the
    /// musician's current ceiling (its safety setting) and buffer mode (the phone's network); `mix.set_default`
    /// saves the current mix as the default. A refused message changes nothing.
    pub fn apply(&mut self, musician_id: &str, cmd: &MixCmd) -> Result<Applied, ErrorCode> {
        if !self.mixes.contains_key(musician_id) {
            return Err(ErrorCode::NotFound);
        }
        match cmd {
            MixCmd::SetSend(c) => self.check_source(&c.source)?,
            MixCmd::SetMute(c) => self.check_source(&c.source)?,
            MixCmd::SetPan(c) => self.check_source(&c.source)?,
            MixCmd::SetMe(c) => c.sources.iter().try_for_each(|s| self.check_source(s))?,
            _ => {}
        }
        match cmd {
            MixCmd::SetDefault => {
                let mix = self.mixes[musician_id].clone();
                self.defaults.insert(musician_id.to_string(), mix);
                return Ok(Applied::Done);
            }
            MixCmd::ResetMix => {
                let current = &self.mixes[musician_id];
                let mut mix = self.defaults.get(musician_id).cloned().unwrap_or_else(|| current.clone());
                mix.ceiling_db = current.ceiling_db;
                mix.buffer = current.buffer;
                self.mixes.insert(musician_id.to_string(), mix);
                return Ok(Applied::Done);
            }
            _ => {}
        }
        let mix = self.mixes.get_mut(musician_id).ok_or(ErrorCode::NotFound)?;
        let silent = SendState { db: None, mute: false, pan: 0.0 };
        match cmd {
            MixCmd::SetSend(c) => {
                if c.db.is_some_and(|db| !db.is_finite() || db > SEND_MAX_DB) {
                    return Err(ErrorCode::OutOfRange);
                }
                mix.sends.entry(c.source.clone()).or_insert(silent).db = c.db;
                Ok(Applied::Db(c.db))
            }
            MixCmd::SetMute(c) => {
                mix.sends.entry(c.source.clone()).or_insert(silent).mute = c.on;
                Ok(Applied::Done)
            }
            MixCmd::SetPan(c) => {
                if !c.pos.is_finite() || !PAN.contains(&c.pos) {
                    return Err(ErrorCode::OutOfRange);
                }
                mix.sends.entry(c.source.clone()).or_insert(silent).pan = c.pos;
                Ok(Applied::Pos(c.pos))
            }
            MixCmd::SetMaster(c) => {
                if c.db.is_some_and(|db| !db.is_finite() || db > MASTER_MAX_DB) {
                    return Err(ErrorCode::OutOfRange);
                }
                mix.master_db = c.db;
                Ok(Applied::Db(c.db))
            }
            MixCmd::SetMe(c) => {
                let mut me: Vec<Source> = Vec::with_capacity(c.sources.len());
                for s in &c.sources {
                    if !me.contains(s) {
                        me.push(s.clone());
                    }
                }
                mix.me = me;
                Ok(Applied::Done)
            }
            MixCmd::MoreMe(c) => more_me(mix, c.step).map(|_| Applied::Done),
            MixCmd::SetTone(c) => {
                mix.tone = c.tone;
                Ok(Applied::Done)
            }
            MixCmd::SetBuffer(c) => {
                mix.buffer = c.mode;
                Ok(Applied::Done)
            }
            MixCmd::ResetMix | MixCmd::SetDefault => Ok(Applied::Done),
        }
    }
}

/// "More me" (CORE-API 5.1, 8): per step every "Me" source +2 dB and every other send -1 dB (step -1 reverses),
/// each kept inside its range (sends null..+10; a send at null stays null). `not_found` when no "Me" sources are
/// set, `out_of_range` for a step other than +1 or -1.
pub fn more_me(mix: &mut Mix, step: i32) -> Result<(), ErrorCode> {
    if step != 1 && step != -1 {
        return Err(ErrorCode::OutOfRange);
    }
    if mix.me.is_empty() {
        return Err(ErrorCode::NotFound);
    }
    let sign = step as f32;
    for (source, send) in mix.sends.iter_mut() {
        let delta = if mix.me.contains(source) { MORE_ME_UP_DB * sign } else { -MORE_ME_DOWN_DB * sign };
        if let Some(db) = send.db {
            send.db = Some((db + delta).min(SEND_MAX_DB));
        }
    }
    Ok(())
}

fn db_to_gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// Linear [left, right] gain of `source` in `mix`: send level, mute and pan (constant-power pan law: our reading);
/// 0 for a source the mix does not have. The master and the safety envelope are applied separately.
pub fn send_gains(mix: &Mix, source: &Source) -> [f32; 2] {
    let Some(send) = mix.sends.get(source) else { return [0.0, 0.0] };
    let Some(db) = send.db.filter(|db| db.is_finite() && !send.mute) else { return [0.0, 0.0] };
    let gain = db_to_gain(db.min(SEND_MAX_DB));
    let pan = if send.pan.is_finite() { send.pan.clamp(-1.0, 1.0) } else { 0.0 };
    let theta = (pan + 1.0) * std::f32::consts::FRAC_PI_4;
    [gain * theta.cos(), gain * theta.sin()]
}

/// Linear master gain (null = 0). Applied before the limiter, which holds the ceiling. Never above unity (0 dB).
pub fn master_gain(mix: &Mix) -> f32 {
    match mix.master_db {
        Some(db) if db.is_finite() => db_to_gain(db.min(MASTER_MAX_DB)),
        _ => 0.0,
    }
}
