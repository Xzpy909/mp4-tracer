use std::{fmt, io};

/// Result alias used throughout the crate.
pub type Result<T> = std::result::Result<T, Error>;

/// Why a file or a part of it could not be read or written.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// Reading or writing failed.
    Io(io::Error),
    /// It is not an MP4 or MOV file.
    UnknownFormat,
    /// The file has no `moov` box, which says what is in it. That happens when
    /// a recording or a download was cut short.
    NoMovie,
    /// The file is shorter than it should be.
    UnexpectedEnd,
    /// The file is damaged. The text names the part concerned.
    Invalid(&'static str),
    /// The file uses a feature that is not supported, or cannot store what it was
    /// given.
    Unsupported(&'static str),
    /// What was given to write makes no sense. The text tells why.
    InvalidInput(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(error) => write!(f, "reading or writing failed: {error}"),
            Error::UnknownFormat => f.write_str("not an MP4 or MOV file"),
            Error::NoMovie => f.write_str("the file has no `moov` box, so it is incomplete"),
            Error::UnexpectedEnd => f.write_str("unexpected end of the file"),
            Error::Invalid(what) => write!(f, "invalid file: {what}"),
            Error::Unsupported(what) => write!(f, "not supported: {what}"),
            Error::InvalidInput(what) => write!(f, "cannot write this: {what}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Error {
        match error.kind() {
            io::ErrorKind::UnexpectedEof => Error::UnexpectedEnd,
            _ => Error::Io(error),
        }
    }
}
