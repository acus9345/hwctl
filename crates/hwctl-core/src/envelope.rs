//! Structured JSON output envelope, error types, and process exit codes.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Current schema version for `Envelope`.
pub const ENVELOPE_VERSION: u32 = 1;

/// Standard process exit codes mapped from `HwError`.
pub mod exit_codes {
    pub const OK: i32 = 0;
    pub const INVALID_INPUT: i32 = 2;
    pub const NOT_FOUND: i32 = 3;
    pub const AMBIGUOUS_DEVICE: i32 = 4;
    pub const DEVICE_BLOCKED: i32 = 5;
    pub const APPLY_REQUIRED: i32 = 6;
    pub const TIMEOUT: i32 = 7;
    pub const UNSUPPORTED: i32 = 8;
    pub const IO_ERROR: i32 = 10;
    pub const BACKEND_ERROR: i32 = 11;
}

/// Top-level JSON response envelope emitted when `--json` / `HWCTL_JSON=1` is active.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Envelope<T> {
    pub v: u32,
    pub ok: bool,
    pub command: String,
    pub dry_run: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorBody>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

impl<T> Envelope<T> {
    /// Create a successful non-dry-run envelope.
    pub fn ok(command: impl Into<String>, data: T) -> Self {
        Self {
            v: ENVELOPE_VERSION,
            ok: true,
            command: command.into(),
            dry_run: false,
            data: Some(data),
            error: None,
            warnings: Vec::new(),
        }
    }

    /// Create a successful dry-run preview envelope.
    pub fn dry_run(command: impl Into<String>, data: T) -> Self {
        Self {
            v: ENVELOPE_VERSION,
            ok: true,
            command: command.into(),
            dry_run: true,
            data: Some(data),
            error: None,
            warnings: Vec::new(),
        }
    }

    /// Create an error envelope from an `HwError`.
    pub fn error(command: impl Into<String>, err: &HwError) -> Self {
        Self {
            v: ENVELOPE_VERSION,
            ok: false,
            command: command.into(),
            dry_run: false,
            data: None,
            error: Some(err.to_error_body()),
            warnings: Vec::new(),
        }
    }

    /// Attach a list of warnings to the envelope.
    pub fn with_warnings(mut self, warnings: Vec<String>) -> Self {
        self.warnings.extend(warnings);
        self
    }

    /// Attach a single warning to the envelope.
    pub fn with_warning(mut self, warning: impl Into<String>) -> Self {
        self.warnings.push(warning.into());
        self
    }
}

/// Structured error payload embedded in an error `Envelope`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ErrorBody {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<String>,
}

/// Unified domain error type shared across all `hwctl` crates.
#[derive(Debug, Error)]
pub enum HwError {
    #[error("{message}")]
    NotFound {
        message: String,
        hint: Option<String>,
    },

    #[error("ambiguous device selector '{selector}': matches {} candidates ({})", candidates.len(), candidates.join(", "))]
    AmbiguousDevice {
        selector: String,
        candidates: Vec<String>,
    },

    #[error("device '{device}' is blocked: {reason}")]
    DeviceBlocked {
        device: String,
        reason: String,
        hint: Option<String>,
    },

    #[error("action '{action}' requires --apply to execute")]
    ApplyRequired {
        action: String,
        hint: Option<String>,
    },

    #[error("operation '{operation}' timed out after {timeout_ms}ms")]
    Timeout { operation: String, timeout_ms: u64 },

    #[error("unsupported operation: {feature}")]
    Unsupported {
        feature: String,
        hint: Option<String>,
    },

    #[error("invalid input: {message}")]
    InvalidInput {
        message: String,
        hint: Option<String>,
    },

    #[error("I/O error: {message}")]
    Io {
        message: String,
        #[source]
        source: Option<std::io::Error>,
    },

    #[error("{subsystem} backend error: {message}")]
    Backend {
        subsystem: String,
        message: String,
        hint: Option<String>,
    },
}

/// Standard `Result` alias for `hwctl` operations.
pub type HwResult<T> = Result<T, HwError>;

impl HwError {
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::NotFound {
            message: message.into(),
            hint: None,
        }
    }

    pub fn not_found_with_hint(message: impl Into<String>, hint: impl Into<String>) -> Self {
        Self::NotFound {
            message: message.into(),
            hint: Some(hint.into()),
        }
    }

    pub fn ambiguous(selector: impl Into<String>, candidates: Vec<String>) -> Self {
        Self::AmbiguousDevice {
            selector: selector.into(),
            candidates,
        }
    }

    pub fn device_blocked(
        device: impl Into<String>,
        reason: impl Into<String>,
        hint: Option<String>,
    ) -> Self {
        Self::DeviceBlocked {
            device: device.into(),
            reason: reason.into(),
            hint,
        }
    }

    pub fn apply_required(action: impl Into<String>) -> Self {
        let action = action.into();
        let hint = format!("Re-run with --apply (or --confirm) to execute '{action}'.");
        Self::ApplyRequired {
            action,
            hint: Some(hint),
        }
    }

    pub fn timeout(operation: impl Into<String>, timeout_ms: u64) -> Self {
        Self::Timeout {
            operation: operation.into(),
            timeout_ms,
        }
    }

    pub fn unsupported(feature: impl Into<String>, hint: Option<String>) -> Self {
        Self::Unsupported {
            feature: feature.into(),
            hint,
        }
    }

    pub fn invalid_input(message: impl Into<String>) -> Self {
        Self::InvalidInput {
            message: message.into(),
            hint: None,
        }
    }

    pub fn invalid_input_with_hint(message: impl Into<String>, hint: impl Into<String>) -> Self {
        Self::InvalidInput {
            message: message.into(),
            hint: Some(hint.into()),
        }
    }

    pub fn io(message: impl Into<String>) -> Self {
        Self::Io {
            message: message.into(),
            source: None,
        }
    }

    pub fn backend(subsystem: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Backend {
            subsystem: subsystem.into(),
            message: message.into(),
            hint: None,
        }
    }

    pub fn backend_with_hint(
        subsystem: impl Into<String>,
        message: impl Into<String>,
        hint: impl Into<String>,
    ) -> Self {
        Self::Backend {
            subsystem: subsystem.into(),
            message: message.into(),
            hint: Some(hint.into()),
        }
    }

    /// Stable machine-readable error code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotFound { .. } => "NOT_FOUND",
            Self::AmbiguousDevice { .. } => "AMBIGUOUS_DEVICE",
            Self::DeviceBlocked { .. } => "DEVICE_BLOCKED",
            Self::ApplyRequired { .. } => "APPLY_REQUIRED",
            Self::Timeout { .. } => "TIMEOUT",
            Self::Unsupported { .. } => "UNSUPPORTED",
            Self::InvalidInput { .. } => "INVALID_INPUT",
            Self::Io { .. } => "IO_ERROR",
            Self::Backend { .. } => "BACKEND_ERROR",
        }
    }

    /// Actionable recovery hint for users and agents.
    pub fn hint(&self) -> Option<String> {
        match self {
            Self::NotFound { hint, .. }
            | Self::DeviceBlocked { hint, .. }
            | Self::ApplyRequired { hint, .. }
            | Self::Unsupported { hint, .. }
            | Self::InvalidInput { hint, .. }
            | Self::Backend { hint, .. } => hint.clone(),
            Self::AmbiguousDevice { .. } => {
                Some("Pass an exact canonical device ID (e.g. serial:COM3, usb:303a:1001) or set an alias with `hwctl alias set`.".to_string())
            }
            Self::Timeout { .. } => {
                Some("Increase --timeout-ms or verify the device is powered and responsive.".to_string())
            }
            Self::Io { .. } => None,
        }
    }

    /// Non-zero process exit code associated with this error variant.
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::InvalidInput { .. } => exit_codes::INVALID_INPUT,
            Self::NotFound { .. } => exit_codes::NOT_FOUND,
            Self::AmbiguousDevice { .. } => exit_codes::AMBIGUOUS_DEVICE,
            Self::DeviceBlocked { .. } => exit_codes::DEVICE_BLOCKED,
            Self::ApplyRequired { .. } => exit_codes::APPLY_REQUIRED,
            Self::Timeout { .. } => exit_codes::TIMEOUT,
            Self::Unsupported { .. } => exit_codes::UNSUPPORTED,
            Self::Io { .. } => exit_codes::IO_ERROR,
            Self::Backend { .. } => exit_codes::BACKEND_ERROR,
        }
    }

    /// Convert to a serializable `ErrorBody`.
    pub fn to_error_body(&self) -> ErrorBody {
        let candidates = match self {
            Self::AmbiguousDevice { candidates, .. } => candidates.clone(),
            _ => Vec::new(),
        };
        ErrorBody {
            code: self.code().to_string(),
            message: self.to_string(),
            hint: self.hint(),
            candidates,
        }
    }
}

impl From<std::io::Error> for HwError {
    fn from(err: std::io::Error) -> Self {
        Self::Io {
            message: err.to_string(),
            source: Some(err),
        }
    }
}
