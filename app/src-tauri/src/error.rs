//! The error type every command returns. Serialised exactly as the contract says:
//! `{ "code": ErrorCode, "message": string, "detail"?: string }`.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ErrorCode {
    RuntimeMissing,
    RuntimeStopped,
    RuntimeUnusable,
    PortInUse,
    InvalidSetting,
    NotFound,
    Busy,
    DiskFull,
    Io,
    Internal,
    /// No provisioned stack on this PC: only the installer (or Repair) sets one up.
    NotSetUp,
    /// The user stopped the setup; nothing was changed.
    Cancelled,
    /// The user's own Suwayomi doesn't answer at its address.
    ReaderUnreachable,
    /// The user's own Suwayomi wants a login Biboo doesn't have (or that was refused).
    ReaderLogin,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct AppError {
    pub code: ErrorCode,
    /// Plain language for the user.
    pub message: String,
    /// Technical text, only shown behind "Show details".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Dotted settings path (`advanced.readerPort`) for `invalidSetting` / `portInUse`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
}

pub type AppResult<T> = Result<T, AppError>;

impl AppError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            detail: None,
            field: None,
        }
    }

    pub fn with_field(mut self, field: impl Into<String>) -> Self {
        self.field = Some(field.into());
        self
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        let detail = detail.into();
        if !detail.is_empty() {
            self.detail = Some(detail);
        }
        self
    }

    pub fn internal(detail: impl Into<String>) -> Self {
        Self::new(ErrorCode::Internal, "Something went wrong inside Biboo.").with_detail(detail)
    }

    pub fn io(context: &str, err: impl std::fmt::Display) -> Self {
        Self::new(
            ErrorCode::Io,
            "Biboo couldn't read or write one of its files.",
        )
        .with_detail(format!("{context}: {err}"))
    }

    pub fn not_found(what: impl Into<String>) -> Self {
        Self::new(ErrorCode::NotFound, "That item no longer exists.").with_detail(what)
    }

    pub fn busy() -> Self {
        Self::new(
            ErrorCode::Busy,
            "Biboo is busy with another task. Try again in a moment.",
        )
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidSetting, message)
    }
}

impl From<std::io::Error> for AppError {
    fn from(err: std::io::Error) -> Self {
        if is_disk_full(&err) {
            return Self::new(
                ErrorCode::DiskFull,
                "Your disk is full. Free up some space and try again.",
            )
            .with_detail(err.to_string());
        }
        Self::io("file operation", err)
    }
}

impl From<serde_json::Error> for AppError {
    fn from(err: serde_json::Error) -> Self {
        Self::internal(format!("json: {err}"))
    }
}

/// ERROR_DISK_FULL (112) / ERROR_HANDLE_DISK_FULL (39) on Windows, ENOSPC (28) elsewhere.
pub fn is_disk_full(err: &std::io::Error) -> bool {
    if err.kind() == std::io::ErrorKind::StorageFull {
        return true;
    }
    if cfg!(windows) {
        matches!(err.raw_os_error(), Some(112) | Some(39))
    } else {
        err.raw_os_error() == Some(28)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serialises_to_contract_shape() {
        let e = AppError::new(ErrorCode::PortInUse, "That number is taken.");
        let v = serde_json::to_value(&e).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"code": "portInUse", "message": "That number is taken."})
        );
        let e = e.with_detail("127.0.0.1:4567 busy");
        let v = serde_json::to_value(&e).unwrap();
        assert_eq!(v["detail"], "127.0.0.1:4567 busy");
        let v = serde_json::to_value(e.with_field("advanced.readerPort")).unwrap();
        assert_eq!(v["field"], "advanced.readerPort");
    }

    #[test]
    fn all_codes_are_camel_case() {
        let codes = [
            (ErrorCode::RuntimeMissing, "runtimeMissing"),
            (ErrorCode::RuntimeStopped, "runtimeStopped"),
            (ErrorCode::RuntimeUnusable, "runtimeUnusable"),
            (ErrorCode::PortInUse, "portInUse"),
            (ErrorCode::InvalidSetting, "invalidSetting"),
            (ErrorCode::NotFound, "notFound"),
            (ErrorCode::Busy, "busy"),
            (ErrorCode::DiskFull, "diskFull"),
            (ErrorCode::Io, "io"),
            (ErrorCode::Internal, "internal"),
            (ErrorCode::NotSetUp, "notSetUp"),
            (ErrorCode::Cancelled, "cancelled"),
        ];
        for (code, s) in codes {
            assert_eq!(serde_json::to_value(code).unwrap(), s);
        }
    }
}
