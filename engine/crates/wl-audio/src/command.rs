//! Commands into the engine: every CORE-API message that changes audio, already validated and resolved by the server.
use std::path::PathBuf;
use std::sync::Arc;
use wl_core::routing::ValidPatch;
use wl_core::transport::Catalog;
use wl_core::types::{
    Db, Device, FxKind, FxSet, GroupLevel, GroupMute, Mix, MusicianId, Rejection, Safety, SoloSet, SongId, StemId,
    StripActivity, StripSet, TransportCmd,
};

/// The engine's answer to one command.
pub type Reply = Result<(), Rejection>;
/// Await it for the answer, or drop it.
pub type ReplyRx = tokio::sync::oneshot::Receiver<Reply>;

/// One command. The server owns the authoritative state and sends resolved values (a whole `Mix`, a `ValidPatch`);
/// the engine refuses only what it alone can judge: transport rules, wl-dsp param rules, device errors.
#[derive(Clone, Debug)]
pub enum EngineCommand {
    /// `device.select`: open this device (ROUTING 1). Errors: `device_error` with reason `rate` (not 48 kHz; the
    /// message names the device's rate), `mismatch` (WASAPI / Core Audio endpoints on different hardware),
    /// `open_failed`.
    SelectDevice(Device),
    /// `routing.set` / `routing.confirm` after the server's checks: the new outputs and inputs.
    SetPatch(ValidPatch),
    /// `house.set_delay` (ROUTING 3): every `grp:*` on a house output, rounded to samples; a change while playing
    /// crossfades the old and new taps over 20 ms.
    SetHouseDelay { ms: f32 },
    /// `strip.set` (CORE-API 7): `not_found` for an unknown input or module, `out_of_range` for a bad param value.
    SetStrip(StripSet),
    /// `strip.activity`.
    SetStripActivity(StripActivity),
    /// `fx.set`: a param by its wl-dsp name (`out_of_range` outside its range, `not_found` for an unknown
    /// name), or `param: "flavor"` with a text value (reverb room / hall / plate, delay clean / tape).
    SetFx(FxSet),
    /// `strip.set_fx_send` (CORE-API 11, after wave A): the shared send of input `input` into an effect, null..+6 dB.
    /// `not_found` for an input the patch does not have.
    SetFxSend { input: u32, fx: FxKind, db: Db },
    /// `musician.add`: a new phone bus and mix, silent until `PhoneJoined`.
    AddMusician { musician_id: MusicianId, mix: Mix, safety: Safety },
    /// `musician.remove`.
    RemoveMusician { musician_id: MusicianId },
    /// Any mix change (5.1 / 5.3 `mix.*`) after `wl_core::mixer::MixState::apply`: the whole new mix.
    SetMix { musician_id: MusicianId, mix: Mix },
    /// `safety.set` resolved to the settings in force for this musician.
    SetSafety { musician_id: MusicianId, safety: Safety },
    /// A phone joined or reconnected: safe start and fade-in (CORE-API 8), unless ears are faded.
    PhoneJoined { musician_id: MusicianId },
    /// The phone's socket closed or timed out; its mix keeps running for its monitor output, if any.
    PhoneLeft { musician_id: MusicianId },
    /// `fade_all_ears`: every phone mix and monitor output to silence over 1000 ms, latched.
    FadeAllEars,
    /// `unfade_all_ears`: every mix back through safe start and fade-in.
    UnfadeAllEars,
    /// `tracks.set_group_level`.
    SetGroupLevel(GroupLevel),
    /// `tracks.set_group_mute`: the group silent in the house, its level kept (CORE-API 11, 2026-11-30).
    SetGroupMute(GroupMute),
    /// `tracks.set_stem` (CORE-API 11, 2026-11-30): one stem's level and mute, before its group, so the ears and the
    /// house change alike. `db` null = silence. `out_of_range` for a stem past the song's 64 stem channels.
    SetStemLevel { song_id: SongId, stem_id: StemId, db: Db, mute: bool },
    /// `tracks.reset_stems`, and a `tracks.keep_stems` the song now holds: back to the song's own levels and mutes.
    ClearStemLevels { song_id: SongId },
    /// `solo.set`: the `solo` bus (listen outputs) only; never changes a phone.
    Solo(SoloSet),
    /// `settings.player.cues` (CORE-API 11, 2026-11-30 player phase 5): the spoken cues' settings as the server
    /// resolved them. The engine reads the pack's words from `<library>/cues/<pack>/` and answers a missing pack or
    /// word as an alert.
    SetCues { on: bool, pack: Option<String>, db: Db },
    /// `pad.set` (CORE-API 11, 2026-11-30): the pad's settings as the server resolved them, and the library folder its
    /// WAVs are read from. The engine reads the file of the key that plays (the following song's, else its own) and
    /// the one the next song will need, and answers the key it has and any problem as `EngineEvent::Pad`.
    SetPad { on: bool, pad_id: Option<String>, key: String, db: Db, fade_ms: u32 },
    /// A 5.2 transport command; `by` names the sender for the push ("Ana (leader)"). Answered with the transport's
    /// error code (`busy`, `not_playing`, `not_found`).
    Transport { cmd: TransportCmd, by: String },
    /// A new catalog after a song or setlist save (swapped at a block boundary with its stem audio).
    SetCatalog(Arc<Catalog>),
    /// `library.set_path`: where stems stream from.
    SetLibrary(PathBuf),
    /// Ramp everything out and stop the engine threads.
    Shutdown,
}
