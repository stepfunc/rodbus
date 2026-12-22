// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use scursor::WriteError;
use thiserror::Error;

use crate::common::traits::FormatError;

/// The task processing requests has terminated
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
#[error("task shutdown")]
pub struct Shutdown;

/// Top level error type for the client API
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum RequestError {
    /// An I/O error occurred
    #[error("{}", std::io::Error::from(*.0))]
    Io(::std::io::ErrorKind),
    /// A Modbus exception was returned by the server
    #[error(transparent)]
    Exception(#[from] crate::exception::ExceptionCode),
    /// Request was not performed because it is invalid
    #[error(transparent)]
    BadRequest(#[from] InvalidRequest),
    /// Unable to parse a frame from the server
    #[error(transparent)]
    BadFrame(#[from] FrameParseError),
    /// Response ADU was invalid
    #[error(transparent)]
    BadResponse(#[from] AduParseError),
    /// An internal error occurred in the library itself
    ///
    /// These errors should never happen, but are trapped here for reporting purposes in case they ever do occur
    #[error(transparent)]
    Internal(#[from] InternalError),
    /// Timeout occurred before receiving a response from the server
    #[error("response timeout")]
    ResponseTimeout,
    /// The channel had no connection (or open serial port) for the request: it was disabled,
    /// connecting, or waiting to retry
    ///
    /// A request also fails with this if the channel is disabled before its response arrives. The
    /// server may have executed that request.
    #[error("no connection to server")]
    NoConnection,
    /// Task processing requests has been shutdown
    #[error("channel shutdown")]
    Shutdown,
}

impl From<WriteError> for RequestError {
    fn from(err: WriteError) -> Self {
        FormatError::from(err).into()
    }
}

impl From<std::io::Error> for RequestError {
    fn from(err: std::io::Error) -> Self {
        RequestError::Io(err.kind())
    }
}

impl<T> From<tokio::sync::mpsc::error::SendError<T>> for RequestError {
    fn from(_: tokio::sync::mpsc::error::SendError<T>) -> Self {
        RequestError::Shutdown
    }
}

impl<T> From<tokio::sync::mpsc::error::SendError<T>> for Shutdown {
    fn from(_: tokio::sync::mpsc::error::SendError<T>) -> Self {
        Shutdown
    }
}

impl From<tokio::sync::oneshot::error::RecvError> for RequestError {
    fn from(_: tokio::sync::oneshot::error::RecvError) -> Self {
        RequestError::Shutdown
    }
}

impl From<InvalidRange> for RequestError {
    fn from(x: InvalidRange) -> Self {
        RequestError::BadRequest(x.into())
    }
}

impl From<scursor::ReadError> for RequestError {
    fn from(x: scursor::ReadError) -> Self {
        RequestError::BadResponse(AduParseError::too_short(x))
    }
}

impl From<scursor::TrailingBytes> for RequestError {
    fn from(x: scursor::TrailingBytes) -> Self {
        RequestError::BadResponse(AduParseError::too_long(x))
    }
}

/// Errors that can be produced when validating start/count
#[derive(Copy, Clone, Debug, PartialEq, Eq, Error)]
pub enum InvalidRange {
    /// Count of zero not allowed
    #[error("range contains count == 0")]
    CountOfZero,
    /// Address in range overflows u16
    #[error("start == {0} and count = {1} would overflow u16 representation")]
    AddressOverflow(u16, u16),
    /// Count too large for type
    #[error("count of {0} is too large for the specified type (max == {1})")]
    CountTooLargeForType(u16, u16), // actual and limit
}

/// Errors that indicate faulty logic in the library itself if they occur
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum InternalError {
    /// Insufficient space for write operation
    #[error("attempted to write {0} bytes with {1} bytes remaining")]
    InsufficientWriteSpace(usize, usize), // written vs remaining space
    /// The calculated frame size exceeds what is allowed by the spec
    #[error("Frame length of {0} exceeds the maximum allowed length of {1}")]
    FrameTooBig(usize, usize), // calculate size vs allowed maximum
    /// Attempted to read more bytes than present
    #[error("attempted to read {0} bytes with only {1} remaining")]
    InsufficientBytesForRead(usize, usize), // requested vs remaining
    /// Cursor seek operation exceeded the bounds of the underlying buffer
    #[error("Cursor seek operation exceeded the bounds of the underlying buffer")]
    BadSeekOperation,
    /// Byte count would exceed maximum allowed size in the ADU of u8
    #[error("Byte count of in ADU {0} exceeds maximum size of u8")]
    BadByteCount(usize),
}

/// Errors that occur while parsing a frame off a stream (TCP or serial)
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd, Ord, Eq, Error)]
pub enum FrameParseError {
    /// Received TCP frame with the length field set to zero
    #[error("Received TCP frame with the length field set to zero")]
    MbapLengthZero,
    /// Received a frame whose length exceeds the max allowed size
    ///
    /// Not returned by requests over RTU: an RTU reader drops bytes that can't start a frame
    #[error("Received frame with length ({0}) that exceeds max allowed size ({1})")]
    FrameLengthTooBig(usize, usize), // actual size and the maximum size
    /// Received TCP frame within non-Modbus protocol id
    #[error("Received TCP frame with non-Modbus protocol id: {0}")]
    UnknownProtocolId(u16),
    /// Unknown function code in an RTU frame
    ///
    /// Not returned by requests: an RTU reader drops bytes that can't start a frame
    #[error(
        "Received unknown function code ({0:#04X}), cannot determine the length of the message"
    )]
    UnknownFunctionCode(u8),
    /// RTU CRC validation failed
    ///
    /// Not returned by requests: an RTU reader drops bytes that can't start a frame
    #[error("Received incorrect CRC value {0:#06X}, expected {1:#06X}")]
    CrcValidationFailure(u16, u16), // received CRC, expected CRC
}

/// Errors that occur while parsing requests and responses
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd, Ord, Eq, Error)]
pub enum AduParseError {
    /// Response is too short to be valid
    #[error("response is too short to be valid")]
    InsufficientBytes,
    /// Byte count doesn't match the actual number of bytes present
    #[error("byte count ({0}) doesn't match the actual number of bytes remaining ({1})")]
    InsufficientBytesForByteCount(usize, usize), // count / remaining
    /// Response contains extra trailing bytes
    #[error("response contains {0} extra trailing bytes")]
    TrailingBytes(usize),
    /// Parameter expected to be echoed in the reply did not match
    #[error("a parameter expected to be echoed in the reply did not match")]
    ReplyEchoMismatch,
    /// Unknown response function code was received
    #[error("received unknown response function code: {0}. Expected {1} or {2}")]
    UnknownResponseFunction(u8, u8, u8), // actual, expected, expected error
    /// Bad value for the coil state
    #[error("received coil state with unspecified value: 0x{0:04X}")]
    UnknownCoilState(u16),
}

impl AduParseError {
    /// The parse error for a request or response that ends before the bytes it needs
    pub(crate) fn too_short(_: scursor::ReadError) -> Self {
        AduParseError::InsufficientBytes
    }

    /// The parse error for a request or response with bytes left after the ones it needs
    pub(crate) fn too_long(err: scursor::TrailingBytes) -> Self {
        AduParseError::TrailingBytes(err.count.get())
    }
}

/// Errors that result because of bad request parameter
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum InvalidRequest {
    /// Request contained an invalid range
    #[error(transparent)]
    BadRange(#[from] InvalidRange),
    /// Count is too big to fit in a u16
    #[error("The requested count of objects exceeds the maximum value of u16: {0}")]
    CountTooBigForU16(usize),
    /// Count too big for specific request
    #[error("the request count of {0} exceeds maximum allowed count of {1} for this type")]
    CountTooBigForType(u16, u16),
}
