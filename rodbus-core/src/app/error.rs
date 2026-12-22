// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use thiserror::Error;

use crate::app::exception::ExceptionCode;
use crate::driver::IoFault;

/// The task processing requests has terminated
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
#[error("task shutdown")]
pub struct Shutdown;

/// Why a client request failed
///
/// Match on its [`kind`](Self::kind); its text also gives the cause.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct RequestError(pub(crate) RequestErrorDetail);

/// What kind of [`RequestError`] occurred
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RequestErrorKind {
    /// The server answered with a Modbus exception
    Exception(ExceptionCode),
    /// The request is invalid, and wasn't sent
    BadRequest,
    /// The bytes received weren't a valid frame, which closes the connection
    BadFrame,
    /// The response is malformed or doesn't match the request
    BadResponse,
    /// An internal error occurred in the library itself
    ///
    /// This should never happen, but is reported in case it ever does
    Internal,
    /// No response arrived within the request's timeout
    ResponseTimeout,
    /// The channel had no connection (or open serial port) for the request: it was disabled,
    /// connecting, or waiting to retry
    ///
    /// A request also fails with this if the channel is disabled before its response arrives. The
    /// server may have executed that request.
    NoConnection,
    /// The channel was shut down
    Shutdown,
    /// Reading from or writing to the connection (or serial port) failed, which closes it
    Io,
}

impl RequestError {
    /// What kind of error this is
    pub fn kind(&self) -> RequestErrorKind {
        match self.0 {
            RequestErrorDetail::Exception(ex) => RequestErrorKind::Exception(ex),
            RequestErrorDetail::BadRequest(_) => RequestErrorKind::BadRequest,
            RequestErrorDetail::BadFrame(_) => RequestErrorKind::BadFrame,
            RequestErrorDetail::BadResponse(_) => RequestErrorKind::BadResponse,
            RequestErrorDetail::Internal(_) => RequestErrorKind::Internal,
            RequestErrorDetail::ResponseTimeout => RequestErrorKind::ResponseTimeout,
            RequestErrorDetail::NoConnection => RequestErrorKind::NoConnection,
            RequestErrorDetail::Shutdown => RequestErrorKind::Shutdown,
            RequestErrorDetail::Io(_) => RequestErrorKind::Io,
        }
    }
}

/// What a [`RequestError`] holds: its kind, and the cause its text gives
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub(crate) enum RequestErrorDetail {
    #[error(transparent)]
    Exception(ExceptionCode),
    #[error(transparent)]
    BadRequest(InvalidRequest),
    #[error(transparent)]
    BadFrame(FrameParseError),
    #[error(transparent)]
    BadResponse(AduParseError),
    #[error(transparent)]
    Internal(InternalError),
    #[error("response timeout")]
    ResponseTimeout,
    #[error("no connection to server")]
    NoConnection,
    #[error("channel shutdown")]
    Shutdown,
    #[error("{0}")]
    Io(IoFault),
}

#[doc(hidden)]
impl From<RequestErrorDetail> for RequestError {
    fn from(detail: RequestErrorDetail) -> Self {
        Self(detail)
    }
}

impl From<Shutdown> for RequestError {
    fn from(_: Shutdown) -> Self {
        Self(RequestErrorDetail::Shutdown)
    }
}

impl From<ExceptionCode> for RequestError {
    fn from(ex: ExceptionCode) -> Self {
        Self(RequestErrorDetail::Exception(ex))
    }
}

impl From<InvalidRequest> for RequestError {
    fn from(err: InvalidRequest) -> Self {
        Self(RequestErrorDetail::BadRequest(err))
    }
}

impl From<InvalidRange> for RequestError {
    fn from(err: InvalidRange) -> Self {
        InvalidRequest::from(err).into()
    }
}

#[doc(hidden)]
impl From<AduParseError> for RequestError {
    fn from(err: AduParseError) -> Self {
        Self(RequestErrorDetail::BadResponse(err))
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
pub(crate) enum InternalError {
    /// Insufficient space for write operation
    #[error("attempted to write {0} bytes with {1} bytes remaining")]
    InsufficientWriteSpace(usize, usize), // written vs remaining space
    /// The calculated frame size exceeds what is allowed by the spec
    #[error("Frame length of {0} exceeds the maximum allowed length of {1}")]
    FrameTooBig(usize, usize), // calculate size vs allowed maximum
    /// Cursor seek operation exceeded the bounds of the underlying buffer
    #[error("Cursor seek operation exceeded the bounds of the underlying buffer")]
    BadSeekOperation,
}

/// Errors that occur while parsing a frame off a stream (TCP or serial)
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd, Ord, Eq, Error)]
pub(crate) enum FrameParseError {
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
pub(crate) enum AduParseError {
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

/// A request or response that ends before the bytes it needs
impl From<scursor::ReadError> for AduParseError {
    fn from(_: scursor::ReadError) -> Self {
        Self::InsufficientBytes
    }
}

/// A request or response with bytes left after the ones it needs
impl From<scursor::TrailingBytes> for AduParseError {
    fn from(err: scursor::TrailingBytes) -> Self {
        Self::TrailingBytes(err.count.get())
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::{EndReason, Fault};

    #[test]
    fn a_session_that_ends_gives_its_requests_the_kind_for_its_reason() {
        let bad_frame = Fault::from(FrameParseError::MbapLengthZero);
        for (reason, expected) in [
            (EndReason::Disconnected, RequestErrorKind::NoConnection),
            (EndReason::Disabled, RequestErrorKind::NoConnection),
            (EndReason::Shutdown, RequestErrorKind::Shutdown),
            (EndReason::Fault(bad_frame), RequestErrorKind::BadFrame),
            (
                EndReason::Fault(Fault::max_timeouts(3)),
                RequestErrorKind::NoConnection,
            ),
            #[cfg(feature = "std")]
            (
                EndReason::Io(std::io::ErrorKind::BrokenPipe.into()),
                RequestErrorKind::Io,
            ),
        ] {
            assert_eq!(RequestError(reason.into()).kind(), expected, "{reason:?}");
        }
    }

    #[test]
    fn the_kind_of_an_error_that_isnt_a_sessions_end() {
        let exception = ExceptionCode::IllegalDataAddress;
        let internal = RequestErrorDetail::Internal(InternalError::BadSeekOperation);
        for (error, expected) in [
            (exception.into(), RequestErrorKind::Exception(exception)),
            (
                InvalidRange::CountOfZero.into(),
                RequestErrorKind::BadRequest,
            ),
            (
                AduParseError::InsufficientBytes.into(),
                RequestErrorKind::BadResponse,
            ),
            (internal.into(), RequestErrorKind::Internal),
            (
                RequestErrorDetail::ResponseTimeout.into(),
                RequestErrorKind::ResponseTimeout,
            ),
        ] {
            let error: RequestError = error;
            assert_eq!(error.kind(), expected);
        }
    }
}
