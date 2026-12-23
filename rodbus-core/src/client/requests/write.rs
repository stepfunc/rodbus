// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use core::fmt::Display;

use crate::app::error::{AduParseError, RequestError};
use crate::app::function::FunctionCode;
use crate::app::traits::{FormatError, Parse, Serialize};
use crate::app::types::{AddressRange, Indexed};
use crate::client::requests::write_multiple::LimitedWrite;
use crate::client::Complete;
use crate::decode::AppDecodeLevel;

use scursor::{ReadCursor, WriteCursor};

/// The length of what every write's response echoes from its request: an address and a value
/// (MODBUS Application Protocol Specification V1.1b3 6.5, 6.6), or a starting address and a
/// quantity (6.11, 6.12)
const ECHO_LENGTH: usize = 4;

/// What a write sends, part of which its response echoes
pub(crate) trait Echoed: Serialize {
    /// What the response echoes, which also completes the write
    type Echo: Parse + PartialEq + Display;

    fn echo(&self) -> Self::Echo;
}

/// The response to a write of one value echoes all of it
impl<T> Echoed for Indexed<T>
where
    T: Copy,
    Self: Serialize + Parse + PartialEq + Display,
{
    type Echo = Self;

    fn echo(&self) -> Self {
        *self
    }
}

/// The response to a write of multiple values echoes their range
impl<T> Echoed for LimitedWrite<T>
where
    Self: Serialize,
{
    type Echo = AddressRange;

    fn echo(&self) -> AddressRange {
        self.range()
    }
}

/// A write, and the sink its response completes
pub(crate) struct WriteRequest<W, P> {
    pub(crate) request: W,
    sink: P,
}

impl<W, P> WriteRequest<W, P>
where
    W: Echoed,
    P: Complete<Result<W::Echo, RequestError>>,
{
    pub(crate) fn new(request: W, sink: P) -> Self {
        Self { request, sink }
    }

    pub(crate) fn serialize(&self, cursor: &mut WriteCursor) -> Result<(), FormatError> {
        self.request.serialize(cursor)
    }

    pub(crate) fn fail(self, err: RequestError) {
        self.sink.complete(Err(err));
    }

    /// Complete a write that nothing answers, a broadcast, with what a response would echo
    pub(crate) fn complete_unanswered(self) {
        self.sink.complete(Ok(self.request.echo()));
    }

    /// Complete the request with what its response echoes, or the error in it, which is also
    /// returned
    pub(crate) fn handle_response(
        self,
        cursor: ReadCursor,
        function: FunctionCode,
        decode: AppDecodeLevel,
    ) -> Result<(), RequestError> {
        let sent = self.request.echo();
        let checked = check_echo(cursor, &sent).map_err(RequestError::from);

        if checked.is_ok() {
            if decode.data_headers() {
                info!("PDU RX - {} {}", function, sent);
            } else if decode.enabled() {
                info!("PDU RX - {}", function);
            }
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
