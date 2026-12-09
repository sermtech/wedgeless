//! Error codes (CORE-API section 3) and the refusal a command gets.
use super::msg_server::ErrorReply;
use serde::{Deserialize, Serialize};

/// Every `error.code` of CORE-API section 3, spelled as on the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    #[error("bad_message")]
    BadMessage,
    #[error("unknown_type")]
    UnknownType,
    #[error("version_unsupported")]
    VersionUnsupported,
    #[error("not_allowed")]
    NotAllowed,
    #[error("stage_locked")]
    StageLocked,
    #[error("not_found")]
    NotFound,
    #[error("unknown_source")]
    UnknownSource,
    #[error("out_of_range")]
    OutOfRange,
    #[error("needs_confirm")]
    NeedsConfirm,
    #[error("busy")]
    Busy,
    #[error("not_playing")]
    NotPlaying,
    /// Carries a `reason` (DeviceErrorReason).
    #[error("device_error")]
    DeviceError,
    #[error("pin_wrong")]
    PinWrong,
    #[error("pin_locked")]
    PinLocked,
    /// `pin` for a role that has no PIN set (CORE-API 11, 2026-11-27 fix wave).
    #[error("pin_not_set")]
    PinNotSet,
    /// A `join` without a valid musician token gave no band password or a wrong one (CORE-API 11).
    #[error("password_wrong")]
    PasswordWrong,
    #[error("needs_review")]
    NeedsReview,
}

/// `device_error.reason` (CORE-API section 3, ROUTING section 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceErrorReason {
    Lost,
    Rate,
    Mismatch,
    OpenFailed,
}

/// A refused command, before it becomes an `error` reply: the code, a human message, and the extra fields some codes
/// carry (`needs_confirm {token, outputs}`, `device_error {reason}`).
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
#[error("{code}: {message}")]
pub struct Rejection {
    pub code: ErrorCode,
    pub message: String,
    pub token: Option<String>,
    pub outputs: Option<Vec<u32>>,
    pub reason: Option<DeviceErrorReason>,
}

impl Rejection {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Rejection { code, message: message.into(), token: None, outputs: None, reason: None }
    }

    /// A `device_error` with its reason (CORE-API section 3).
    pub fn device(reason: DeviceErrorReason, message: impl Into<String>) -> Self {
        Rejection { reason: Some(reason), ..Rejection::new(ErrorCode::DeviceError, message) }
    }

    /// The `error` reply to command `re` (CORE-API section 3).
    pub fn into_reply(self, re: Option<i64>) -> ErrorReply {
        ErrorReply {
            re,
            code: self.code,
            message: self.message,
            token: self.token,
            outputs: self.outputs,
            reason: self.reason,
        }
    }
}

impl From<ErrorCode> for Rejection {
    fn from(code: ErrorCode) -> Self {
        Rejection::new(code, code.to_string())
    }
}
