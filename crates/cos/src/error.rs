//! Error types for the COS layer.

use std::fmt;

#[derive(Debug)]
pub enum Error {
    /// Underlying I/O failure.
    Io(std::io::Error),
    /// Syntax error at a byte offset.
    Syntax { offset: usize, msg: String },
    /// A filter is not implemented.
    UnsupportedFilter(String),
    /// A container filter (such as a security handler) rejected the data.
    Filter(String),
    /// The document is encrypted and requires a password.
    Encrypted,
    /// The supplied password did not unlock the document.
    Password,
    /// Feature not supported.
    Unsupported(String),
    /// Reference to an object that does not exist.
    MissingObject(u32),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "I/O error: {e}"),
            Error::Syntax { offset, msg } => write!(f, "syntax error at byte {offset}: {msg}"),
            Error::UnsupportedFilter(n) => write!(f, "unsupported filter: {n}"),
            Error::Filter(m) => write!(f, "filter failure: {m}"),
            Error::Encrypted => write!(f, "document is encrypted"),
            Error::Password => write!(f, "incorrect password"),
            Error::Unsupported(m) => write!(f, "unsupported: {m}"),
            Error::MissingObject(n) => write!(f, "object {n} is missing"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;
