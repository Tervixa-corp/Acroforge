//! Errors raised while rendering.

use std::fmt;

#[derive(Debug)]
pub enum Error {
    Cos(acroforge_cos::Error),
    UnsupportedImage(String),
    BadContent(String),
    NoPages,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Cos(e) => write!(f, "{e}"),
            Error::UnsupportedImage(m) => write!(f, "unsupported image: {m}"),
            Error::BadContent(m) => write!(f, "bad content stream: {m}"),
            Error::NoPages => write!(f, "document has no pages"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Cos(e) => Some(e),
            _ => None,
        }
    }
}

impl From<acroforge_cos::Error> for Error {
    fn from(e: acroforge_cos::Error) -> Self {
        Error::Cos(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;
