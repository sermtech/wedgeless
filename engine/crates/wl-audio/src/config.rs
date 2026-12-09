//! What the engine starts with.
use std::path::PathBuf;
use std::sync::Arc;
use wl_core::transport::Catalog;
use wl_core::types::SavedState;

/// The engine's starting point. Later changes come as `EngineCommand`s.
#[derive(Clone, Debug)]
pub struct EngineConfig {
    /// Frames per engine block: `wl_core::types::limits::BLOCK_FRAMES` (128).
    pub block_frames: u32,
    /// The saved state (CORE-API 1). The engine uses the audio parts: patch (device, inputs, outputs, house delay),
    /// strips, fx, mixes, safety, ears_faded (a faded start stays faded), group levels; it ignores PINs, tokens and
    /// MIDI. The server has validated the patch (`wl_core::routing::load_saved`) before passing it here.
    pub state: SavedState,
    /// What the transport can play.
    pub catalog: Arc<Catalog>,
    /// The library root; stems stream from `<library>/songs/<song_id>/stems/<file>` (SONG-PACKAGE 1).
    pub library: PathBuf,
    /// Packets each phone's queue holds; when full the engine drops the oldest (a slow socket never blocks audio).
    pub phone_queue: usize,
    /// Reports the audio thread hands the control thread (`REPORT_QUEUE`). A report the ring cannot take is counted,
    /// and the control thread rebuilds its transport mirror from the snapshot the audio thread sends for that block
    /// (CORE-API 11, 2026-11-30).
    pub report_queue: usize,
}
