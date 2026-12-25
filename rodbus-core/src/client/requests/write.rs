// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use core::fmt::Display;

use crate::app::error::{AduParseError, RequestError};
use crate::app::function::FunctionCode;
use crate::app::traits::{FormatError, Parse, Serialize};
use crate::app::types::AddressRange;
use crate::client::requests::write_multiple::{WriteCoils, WriteRegisters};
use crate::client::Complete;
use crate::decode::AppDecodeLevel;

use scursor::{ReadCursor, WriteCursor};

/// The length of what every write's response echoes from its request: an address and a value
/// (MODBUS Application Protocol Specification V1.1b3 6.5, 6.6), or a starting address and a
/// quantity (6.11, 6.12)
const ECHO_LENGTH: usize = 4;

/// A write, and the sink its response completes
pub(crate) struct WriteRequest<W, P> {
    pub(crate) request: W,
    sink: P,
}

impl<W, P> WriteRequest<W, P> {
    pub(crate) fn new(request: W, sink: P) -> Self {
        Self { request, sink }
    }

    pub(crate) fn serialize(&self, cursor: &mut WriteCursor) -> Result<(), FormatError>
    where
        W: Serialize,
    {
        self.request.serialize(cursor)
    }
}

impl<P> WriteRequest<WriteCoils, P> {
    /// The write without its values, which its response doesn't echo
    pub(crate) fn into_echo(self) -> WriteRequest<AddressRange, P> {
        WriteRequest::new(self.request.range(), self.sink)
    }
}

impl<P> WriteRequest<WriteRegisters, P> {
    /// As for coils
    pub(crate) fn into_echo(self) -> WriteRequest<AddressRange, P> {
        WriteRequest::new(self.request.range(), self.sink)
    }
}

impl<W, P> WriteRequest<W, P>
where
    W: Parse + PartialEq + Display,
    P: Complete<Result<W, RequestError>>,
{
    pub(crate) fn fail(self, err: RequestError) {
        self.sink.complete(Err(err));
    }

    /// Complete a write that nothing answers, a broadcast, with what a response would echo
    pub(crate) fn complete_unanswered(self) {
        self.sink.complete(Ok(self.request));
    }

    /// Complete the request with what its response echoes, or the error in it, which is also
    /// returned
    pub(crate) fn handle_response(
        self,
        cursor: ReadCursor,
        function: FunctionCode,
        decode: AppDecodeLevel,
    ) -> Result<(), RequestError> {
        let sent = self.request;
        let checked = check_echo(cursor, &sent).map_err(RequestError::from);

        if checked.is_ok() && decode.enabled() {
            info!("PDU RX - {} {}", function, sent);
        }

        self.sink.complete(checked.map(|()| sent));
        checked
    }
}

/// Check the echo that answers a write, which must be all the response holds, decode by its
/// [`Parse`] impl and equal what the request sent
///
/// The response's length is checked first, as the server checks a request's length before its
/// values, then the values the [`Parse`] impl checks, then the comparison. An echo that decodes to something
/// no request sends, such as a range of no values, is a mismatch like any other.
pub(crate) fn check_echo<T: Parse + PartialEq>(
    mut cursor: ReadCursor,
    sent: &T,
) -> Result<(), AduParseError> {
    let mut echo = ReadCursor::new(cursor.read_bytes(ECHO_LENGTH)?);
    cursor.expect_empty()?;
    if T::parse(&mut echo)? != *sent {
        return Err(AduParseError::ReplyEchoMismatch);
    }
    Ok(())
}
