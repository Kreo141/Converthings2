use std::path::PathBuf;
use thiserror::Error;

/// Deterministic CLI exit codes.
pub mod exit_code {
    pub const SUCCESS: i32 = 0;
    pub const GENERAL_ERROR: i32 = 1;
    pub const USAGE_ERROR: i32 = 2;
    pub const UNSUPPORTED_CONVERSION: i32 = 3;
    pub const MISSING_BACKEND: i32 = 4;
    pub const INVALID_INPUT: i32 = 5;
    pub const OUTPUT_EXISTS: i32 = 6;
    pub const PARTIAL_BATCH_FAILURE: i32 = 7;
    pub const INTERRUPTED: i32 = 130;
}

/// Top-level error type for all `converthings` operations.
#[derive(Debug, Error)]
pub enum ConvertError {
    #[error("input file not found: {0}")]
    InputNotFound(PathBuf),

    #[error("invalid or unrecognized input ({path}): {reason}")]
    InvalidInput { path: PathBuf, reason: String },

    #[error("conversion rejected ({from} -> {to}): {reason}{suggestion_suffix}")]
    UnsupportedConversion {
        from: String,
        to: String,
        reason: String,
        suggestion_suffix: String,
    },

    #[error("required external tool '{tool}' not found. {install_hint}")]
    MissingBackend { tool: String, install_hint: String },

    #[error("destination already exists: {0} (use --overwrite or --skip-existing)")]
    OutputExists(PathBuf),

    #[error("invalid CLI arguments: {0}")]
    Usage(String),

    #[error("operation cancelled by user (Ctrl+C)")]
    Cancelled,

    #[error("conversion failed ({context}): {message}")]
    ConversionFailed { context: String, message: String },

    #[error("I/O error ({context}): {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
}

impl ConvertError {
    pub fn unsupported(
        from: impl Into<String>,
        to: impl Into<String>,
        reason: impl Into<String>,
        suggestions: &[&str],
    ) -> Self {
        let reason = reason.into();
        let suggestion_suffix = if suggestions.is_empty() {
            String::new()
        } else {
            let sep = if reason.ends_with(['.', '!', '?']) {
                " "
            } else {
                ". "
            };
            format!("{sep}Valid targets include: {}.", suggestions.join(", "))
        };
        Self::UnsupportedConversion {
            from: from.into(),
            to: to.into(),
            reason,
            suggestion_suffix,
        }
    }

    pub fn io(context: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }

    pub fn failed(context: impl Into<String>, message: impl Into<String>) -> Self {
        Self::ConversionFailed {
            context: context.into(),
            message: message.into(),
        }
    }

    /// Map the error to a deterministic process exit code.
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Usage(_) => exit_code::USAGE_ERROR,
            Self::UnsupportedConversion { .. } => exit_code::UNSUPPORTED_CONVERSION,
            Self::MissingBackend { .. } => exit_code::MISSING_BACKEND,
            Self::InputNotFound(_) | Self::InvalidInput { .. } => exit_code::INVALID_INPUT,
            Self::OutputExists(_) => exit_code::OUTPUT_EXISTS,
            Self::Cancelled => exit_code::INTERRUPTED,
            Self::ConversionFailed { .. } | Self::Io { .. } => exit_code::GENERAL_ERROR,
        }
    }
}

pub type Result<T> = std::result::Result<T, ConvertError>;
