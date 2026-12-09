//! The per-musician hearing-safety envelope (CORE-API section 8): a gain on top of the master, before the limiter.
//! The limiter (wl-dsp, `ceiling_db`) holds the ceiling; this envelope does safe start, fade-in and "Fade all
//! ears". wl-audio keeps one per musician (phone bus and monitor output) on its audio thread.
//! Time is the engine clock (samples at 48 kHz).

use crate::timing::ms_to_samples;
use crate::types::limits::FADE_ALL_MS;
use crate::types::Safety;

/// What starts a ramp.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EnvelopeTrigger {
    /// The phone joined: safe start, then fade-in (while ears are faded: silent).
    Join,
    /// The phone reconnected: same as join.
    Reconnect,
    /// `unfade_all_ears`: safe start, then fade-in.
    Unfade,
    /// The device came back after a restart: safe start, then fade-in (ROUTING 1).
    DeviceRestart,
    /// `fade_all_ears`: to silence over 1000 ms, then latched silent until `Unfade`.
    FadeAll,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Shape {
    /// Nothing heard.
    Silent,
    /// Safe start: `from_db` below unity at `start`, rising linearly in dB to unity over `len` samples.
    Rise { start: u64, from_db: f64, len: u64 },
    /// Fade all: from `from_gain` at `start` linearly to silence over `len` samples.
    Fall { start: u64, from_gain: f64, len: u64 },
}

/// One musician's envelope. Starts silent: nothing is heard before a `Join` (or `Reconnect`).
/// Safe start: the gain starts `safe_start_db` below unity and rises to unity (0 dB) over `fade_in_ms` (linear in dB:
/// our reading). Fade all: from the gain at that moment to silence over `limits::FADE_ALL_MS` (linear in gain: our
/// reading), then silent. While faded, Join / Reconnect / DeviceRestart make it silent at once; only Unfade brings it back.
/// Settings outside their ranges are pulled into them (safe start -40..0 dB, fade-in 500..10000 ms), so a bad value
/// can never skip the safe start.
#[derive(Clone, Debug)]
pub struct Envelope {
    settings: Safety,
    latched: bool,
    shape: Shape,
}

impl Envelope {
    /// A silent envelope; `ears_faded` = the latched "Fade all ears" state at creation.
    pub fn new(settings: Safety, ears_faded: bool) -> Self {
        Envelope { settings, latched: ears_faded, shape: Shape::Silent }
    }

    /// New settings at engine sample `at`. A running fade-in starts a new rise from the level it reached at `at`,
    /// over the new length, so a shorter fade-in never jumps the level (review 13, finding 3).
    pub fn set_settings(&mut self, settings: Safety, at: u64) {
        self.settings = settings;
        if let Shape::Rise { start, from_db, len } = self.shape {
            let done = at.saturating_sub(start);
            if done < len {
                let reached_db = from_db * (1.0 - done as f64 / len as f64);
                self.shape = Shape::Rise { start: at, from_db: reached_db, len: Self::fade_in_len(&settings) };
            }
        }
    }

    fn fade_in_len(settings: &Safety) -> u64 {
        let ms = settings.fade_in_ms.clamp(*crate::types::limits::FADE_IN_MS.start(), *crate::types::limits::FADE_IN_MS.end());
        ms_to_samples(ms as f64)
    }

    fn safe_start_db(settings: &Safety) -> f64 {
        let range = crate::types::limits::SAFE_START_DB;
        let db = settings.safe_start_db;
        // NaN or out of range: the quietest start (never a louder one).
        if db.is_nan() { *range.start() as f64 } else { db.clamp(*range.start(), *range.end()) as f64 }
    }

    /// Starts the ramp `trigger` names, at engine sample `at`.
    pub fn trigger(&mut self, trigger: EnvelopeTrigger, at: u64) {
        match trigger {
            EnvelopeTrigger::FadeAll => {
                let from_gain = self.gain_f64(at);
                self.latched = true;
                self.shape = if from_gain > 0.0 {
                    Shape::Fall { start: at, from_gain, len: ms_to_samples(FADE_ALL_MS as f64).max(1) }
                } else {
                    Shape::Silent
                };
            }
            EnvelopeTrigger::Unfade => {
                self.latched = false;
                self.safe_start(at);
            }
            EnvelopeTrigger::Join | EnvelopeTrigger::Reconnect | EnvelopeTrigger::DeviceRestart => {
                if self.latched {
                    // A fade to silence that was running ends here: its rest is never heard by a listener that comes back.
                    self.shape = Shape::Silent;
                } else {
                    self.safe_start(at);
                }
            }
        }
    }

    fn safe_start(&mut self, at: u64) {
        self.shape = Shape::Rise {
            start: at,
            from_db: Self::safe_start_db(&self.settings),
            len: Self::fade_in_len(&self.settings),
        };
    }

    fn gain_f64(&self, at: u64) -> f64 {
        match self.shape {
            Shape::Silent => 0.0,
            Shape::Rise { start, from_db, len } => {
                let done = at.saturating_sub(start);
                if done >= len {
                    1.0
                } else {
                    let db = from_db * (1.0 - done as f64 / len as f64);
                    10f64.powf(db / 20.0)
                }
            }
            Shape::Fall { start, from_gain, len } => {
                let done = at.saturating_sub(start);
                if done >= len { 0.0 } else { from_gain * (1.0 - done as f64 / len as f64) }
            }
        }
    }

    /// Linear gain (0..=1) at engine sample `at` (at or after the last trigger).
    pub fn gain_at(&self, at: u64) -> f32 {
        self.gain_f64(at).clamp(0.0, 1.0) as f32
    }

    /// Fills `out` with the gain of samples `start .. start + out.len()` (no allocation).
    pub fn fill(&self, start: u64, out: &mut [f32]) {
        for (i, g) in out.iter_mut().enumerate() {
            *g = self.gain_at(start + i as u64);
        }
    }

    /// True while a fade-in or fade-out is running at `at` (packet flag bit1, CORE-API 6).
    pub fn fading_at(&self, at: u64) -> bool {
        match self.shape {
            Shape::Silent => false,
            Shape::Rise { start, len, .. } | Shape::Fall { start, len, .. } => at.saturating_sub(start) < len,
        }
    }

    /// True while latched silent by "Fade all ears".
    pub fn faded(&self) -> bool {
        self.latched
    }
}
