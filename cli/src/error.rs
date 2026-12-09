use std::fmt;
use std::path::PathBuf;

use crate::transport::{TransportError, TransportErrorKind};

pub mod exit_code {
    pub const OK: u8 = 0;
    pub const INVALID_INPUT: u8 = 2;
    pub const TRANSPORT_FAILURE: u8 = 3;
    pub const HTTP_STATUS_ERROR: u8 = 4;
    pub const OUTPUT_FAILED: u8 = 5;
    pub const ASSERTION_FAILED: u8 = 6;
    pub const CANCELLED: u8 = 130;
}

#[derive(Debug)]
pub enum NuntioError {
    InvalidArgument(String),
    Config {
        path: Option<PathBuf>,
        message: String,
    },
    Persistence(String),
    Tui(String),
    Io {
        path: PathBuf,
        message: String,
    },
    EnvParse {
        path: PathBuf,
        line: Option<usize>,
        message: String,
    },
    Selection {
        path: PathBuf,
        line: Option<usize>,
        message: String,
    },
    UnsupportedFeature {
        path: PathBuf,
        line: usize,
        feature: String,
        detail: String,
    },
    Resolution {
        path: PathBuf,
        line: Option<usize>,
        field: String,
        detail: String,
    },
    Transport(TransportError),
    Output(String),
    Cancelled,
    HttpStatus(u16),
    AssertionFailed {
        passed: usize,
        failed: usize,
        total: usize,
    },
}

impl NuntioError {
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::InvalidArgument(_)
            | Self::Config { .. }
            | Self::Persistence(_)
            | Self::Tui(_)
            | Self::Io { .. }
            | Self::EnvParse { .. }
            | Self::Selection { .. }
            | Self::UnsupportedFeature { .. }
            | Self::Resolution { .. } => exit_code::INVALID_INPUT,
            Self::Transport(err) => match err.kind {
                TransportErrorKind::Cancelled => exit_code::CANCELLED,
                TransportErrorKind::Setup => exit_code::INVALID_INPUT,
                _ => exit_code::TRANSPORT_FAILURE,
            },
            Self::HttpStatus(_) => exit_code::HTTP_STATUS_ERROR,
            Self::AssertionFailed { .. } => exit_code::ASSERTION_FAILED,
            Self::Output(_) => exit_code::OUTPUT_FAILED,
            Self::Cancelled => exit_code::CANCELLED,
        }
    }
}

impl fmt::Display for NuntioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidArgument(msg) => write!(f, "{msg}"),
            Self::Config { path, message } => match path {
                Some(p) => write!(f, "{}: {message}", p.display()),
                None => write!(f, "configuration error: {message}"),
            },
            Self::Persistence(msg) => write!(f, "persistence error: {msg}"),
            Self::Tui(msg) => write!(f, "{msg}"),
            Self::Io { path, message } => write!(f, "{}: {message}", path.display()),
            Self::EnvParse {
                path,
                line,
                message,
            } => match line {
                Some(l) => write!(f, "{}:{l}: {message}", path.display()),
                None => write!(f, "{}: {message}", path.display()),
            },
            Self::Selection {
                path,
                line,
                message,
            } => match line {
                Some(l) => write!(f, "{}:{l}: {message}", path.display()),
                None => write!(f, "{}: {message}", path.display()),
            },
            Self::UnsupportedFeature {
                path,
                line,
                feature,
                detail,
            } => write!(
                f,
                "{}:{line}: unsupported feature '{feature}': {detail}",
                path.display()
            ),
            Self::Resolution {
                path,
                line,
                field,
                detail,
            } => match line {
                Some(l) => write!(f, "{}:{l}: invalid {field}: {detail}", path.display()),
                None => write!(f, "{}: invalid {field}: {detail}", path.display()),
            },
            Self::Transport(err) => write!(f, "{err}"),
            Self::Output(msg) => write!(f, "output failed: {msg}"),
            Self::Cancelled => write!(f, "request cancelled"),
            Self::HttpStatus(status) => {
                write!(f, "HTTP request failed with status {status}")
            }
            Self::AssertionFailed {
                passed,
                failed,
                total,
            } => {
                write!(
                    f,
                    "{failed} of {total} assertion(s) failed ({passed} passed)"
                )
            }
        }
    }
}

impl std::error::Error for NuntioError {}

impl From<TransportError> for NuntioError {
    fn from(value: TransportError) -> Self {
        if value.kind == TransportErrorKind::Cancelled {
            Self::Cancelled
        } else {
            Self::Transport(value)
        }
    }
}
