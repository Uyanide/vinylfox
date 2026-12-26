use std::fmt;
use std::io;

#[derive(Debug)]
pub enum Error {
    /// Output initialization failed.
    Output(String),
    /// The source cannot be played: its input kind, format, codec or channel layout.
    Unsupported(String),
    /// The input could not be opened.
    Open(io::Error),
    /// Reading or decoding the input failed.
    Decode(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Output(msg) => write!(f, "audio output: {msg}"),
            Self::Unsupported(what) => write!(f, "unsupported: {what}"),
            Self::Open(err) => write!(f, "cannot open: {err}"),
            Self::Decode(msg) => write!(f, "decode: {msg}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Open(err) => Some(err),
            _ => None,
        }
    }
}

impl From<symphonia::core::errors::Error> for Error {
    fn from(err: symphonia::core::errors::Error) -> Self {
        use symphonia::core::errors::Error as E;
        match err {
            E::Unsupported(what) => Self::Unsupported(what.into()),
            other => Self::Decode(other.to_string()),
        }
    }
}

impl From<cpal::Error> for Error {
    fn from(err: cpal::Error) -> Self {
        Self::Output(err.to_string())
    }
}
