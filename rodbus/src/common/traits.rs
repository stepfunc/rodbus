// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use crate::decode::AppDecodeLevel;
use crate::error::*;
use crate::ExceptionCode;

use scursor::{ReadCursor, WriteCursor, WriteError};

pub(crate) trait Serialize {
    fn serialize(&self, cursor: &mut WriteCursor) -> Result<(), FormatError>;
}

/// Why a frame couldn't be formatted
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum FormatError {
    /// A reply's handler answered with an exception part way through the body
    Exception(ExceptionCode),
    /// The frame didn't fit the writer, or the cursor was misused
    Internal(InternalError),
}

impl std::fmt::Display for FormatError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::Exception(ex) => ex.fmt(f),
            Self::Internal(err) => err.fmt(f),
        }
    }
}

impl From<ExceptionCode> for FormatError {
    fn from(ex: ExceptionCode) -> Self {
        Self::Exception(ex)
    }
}

impl From<InternalError> for FormatError {
    fn from(err: InternalError) -> Self {
        Self::Internal(err)
    }
}

impl From<WriteError> for FormatError {
    fn from(err: WriteError) -> Self {
        Self::Internal(match err {
            WriteError::WriteOverflow { remaining, written } => {
                InternalError::InsufficientWriteSpace(written, remaining)
            }
            WriteError::NumericOverflow | WriteError::BadSeek { .. } => {
                InternalError::BadSeekOperation
            }
        })
    }
}

impl From<FormatError> for RequestError {
    fn from(err: FormatError) -> Self {
        match err {
            FormatError::Exception(ex) => Self::Exception(ex),
            FormatError::Internal(err) => Self::Internal(err),
        }
    }
}

pub(crate) trait Loggable {
    fn log(
        &self,
        bytes: &[u8],
        level: AppDecodeLevel,
        f: &mut std::fmt::Formatter,
    ) -> std::fmt::Result;
}

pub(crate) struct LoggableDisplay<'a, 'b> {
    loggable: &'a dyn Loggable,
    bytes: &'b [u8],
    level: AppDecodeLevel,
}

impl<'a, 'b> LoggableDisplay<'a, 'b> {
    pub(crate) fn new(loggable: &'a dyn Loggable, bytes: &'b [u8], level: AppDecodeLevel) -> Self {
        Self {
            loggable,
            bytes,
            level,
        }
    }
}

impl std::fmt::Display for LoggableDisplay<'_, '_> {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        self.loggable.log(self.bytes, self.level, f)
    }
}

pub(crate) trait Parse: Sized {
    fn parse(cursor: &mut ReadCursor) -> Result<Self, RequestError>;
}

impl Loggable for ExceptionCode {
    fn log(
        &self,
        _bytes: &[u8],
        _level: AppDecodeLevel,
        f: &mut std::fmt::Formatter,
    ) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
