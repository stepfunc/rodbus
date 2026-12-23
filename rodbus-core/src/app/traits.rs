// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use crate::app::error::*;
use crate::app::exception::ExceptionCode;
use crate::decode::AppDecodeLevel;

use scursor::{ReadCursor, WriteCursor, WriteError};
use thiserror::Error;

pub(crate) trait Serialize {
    fn serialize(&self, cursor: &mut WriteCursor) -> Result<(), FormatError>;
}

/// Why a frame couldn't be formatted
#[derive(Copy, Clone, Debug, PartialEq, Eq, Error)]
pub(crate) enum FormatError {
    /// A handler answered with an exception, which goes out instead of the reply, whatever was already
    /// written of it
    #[error(transparent)]
    Exception(#[from] ExceptionCode),
    /// The frame didn't fit the writer, or the cursor was misused
    #[error(transparent)]
    Internal(#[from] InternalError),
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

#[doc(hidden)]
impl From<FormatError> for RequestError {
    fn from(err: FormatError) -> Self {
        match err {
            FormatError::Exception(ex) => ex.into(),
            FormatError::Internal(err) => RequestErrorDetail::Internal(err).into(),
        }
    }
}

pub(crate) trait Loggable {
    /// Write what follows the function in the log of a message with this body, whose bytes are
    /// `bytes`. It isn't called when `level` shows nothing
    fn log(
        &self,
        bytes: &[u8],
        level: AppDecodeLevel,
        f: &mut core::fmt::Formatter,
    ) -> core::fmt::Result;
}

pub(crate) trait Parse: Sized {
    fn parse(cursor: &mut ReadCursor) -> Result<Self, AduParseError>;
}

impl Loggable for ExceptionCode {
    fn log(
        &self,
        _bytes: &[u8],
        _level: AppDecodeLevel,
        f: &mut core::fmt::Formatter,
    ) -> core::fmt::Result {
        write!(f, "{self:?}")
    }
}
