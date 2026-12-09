use wl_core::types::DeviceErrorReason;

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    /// The device could not be opened or was lost (ROUTING 1).
    #[error("device error ({reason:?}): {message}")]
    Device { reason: DeviceErrorReason, message: String },
    /// The engine has shut down.
    #[error("the engine is not running")]
    Stopped,
    #[error("engine thread: {0}")]
    Thread(#[from] std::io::Error),
}
