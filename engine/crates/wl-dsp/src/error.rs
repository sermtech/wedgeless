//! The one error type of the engine's control side. The audio side never returns errors.
use std::fmt;

#[derive(Clone, Debug, PartialEq)]
pub enum DspError {
    /// A chain, module or parameter description is invalid. Every problem is listed.
    InvalidSpec(Vec<String>),
    UnknownModuleType(String),
    /// Board and plugin sources are valid in saved chains but cannot run in this engine yet.
    UnsupportedSource { module: String, source: String },
    UnknownChannel(usize),
    UnknownModule(String),
    UnknownParam { module: String, param: String },
    BadValue { what: String, value: String },
    ModulePrepareFailed { module: String, reason: String },
    /// The chain would pass the CPU refuse level. The old chain keeps playing.
    /// partitions: how many partitions the engine may use (EngineConfig.max_partitions).
    CpuOverload { needed_pct: f32, available_pct: f32, refuse_pct: f32, partitions: usize },
    /// The audio side did not accept a command because its queue is full. Nothing changed.
    QueueFull,
    NothingToUndo(usize),
}

impl fmt::Display for DspError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSpec(problems) => write!(f, "invalid chain: {}", problems.join("; ")),
            Self::UnknownModuleType(t) => write!(f, "unknown module type {t:?}"),
            Self::UnsupportedSource { module, source } => {
                write!(f, "module {module:?}: source {source} cannot run in this engine yet")
            }
            Self::UnknownChannel(c) => write!(f, "unknown channel index {c}"),
            Self::UnknownModule(m) => write!(f, "unknown module {m:?}"),
            Self::UnknownParam { module, param } => write!(f, "module {module:?} has no parameter {param:?}"),
            Self::BadValue { what, value } => write!(f, "bad value for {what}: {value}"),
            Self::ModulePrepareFailed { module, reason } => write!(f, "module {module:?} failed to prepare: {reason}"),
            Self::CpuOverload { needed_pct, available_pct, refuse_pct, partitions: 1 } => write!(
                f,
                "not enough CPU: this chain needs {needed_pct:.1}% and {available_pct:.1}% is free under the {refuse_pct:.0}% limit"
            ),
            Self::CpuOverload { needed_pct, available_pct, refuse_pct, partitions } => write!(
                f,
                "not enough CPU: this chain needs {needed_pct:.1}% and {available_pct:.1}% is free under the {refuse_pct:.0}% limit \
                 of each of {partitions} partitions"
            ),
            Self::QueueFull => write!(f, "the audio engine is busy: nothing changed, try again"),
            Self::NothingToUndo(c) => write!(f, "channel {c} has nothing to undo"),
        }
    }
}

impl std::error::Error for DspError {}
