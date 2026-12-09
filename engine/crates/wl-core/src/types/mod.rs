//! Serde types for every contract document and message (docs/contracts, BINDING). Field names and enum spellings
//! are the wire format; rules (ranges, cross-checks) live in the logic modules, so a fixture that breaks a rule still
//! parses here.

mod error;
mod ids;
pub mod limits;
mod midi;
mod mix;
mod msg_client;
mod msg_server;
mod patch;
mod serde_util;
mod song;
mod source;
mod state;

pub use error::*;
pub use ids::*;
pub use midi::*;
pub use mix::*;
pub use msg_client::*;
pub use msg_server::*;
pub use patch::*;
pub use song::*;
pub use source::*;
pub use state::*;

/// An input strip is an wl-dsp chain document, schema 1 (CORE-API section 7).
pub use wl_dsp::model::{ChainSpec, ParamMap, ParamValue};
