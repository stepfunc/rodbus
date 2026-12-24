// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use core::fmt::Display;

use crate::app::error::{AduParseError, RequestError};
use crate::app::function::FunctionCode;
use crate::app::traits::{FormatError, Serialize};
use crate::app::types::{
    display_block, AddressRange, BitIterator, ReadBitsRange, ReadRegistersRange, RegisterIterator,
};
use crate::client::Complete;
use crate::decode::AppDecodeLevel;

use scursor::{ReadCursor, WriteCursor};

/// The validated range of a read, which tells the reads of bits and of registers apart
pub(crate) trait ReadRange: Copy {
    /// The values of a response, borrowed from its frame
    type Iter<'a>: Iterator<Item: Display> + Copy;

    /// The addresses to read
    fn addresses(self) -> AddressRange;

    /// The values from a response's byte count and the bytes that follow it
    fn parse<'a>(self, cursor: &'a mut ReadCursor) -> Result<Self::Iter<'a>, AduParseError>;
}

impl ReadRange for ReadBitsRange {
    type Iter<'a> = BitIterator<'a>;

    fn addresses(self) -> AddressRange {
        self.get()
    }

    fn parse<'a>(self, cursor: &'a mut ReadCursor) -> Result<Self::Iter<'a>, AduParseError> {
        BitIterator::parse_counted(self.get(), cursor)
    }
}

impl ReadRange for ReadRegistersRange {
    type Iter<'a> = RegisterIterator<'a>;

    fn addresses(self) -> AddressRange {
        self.get()
    }

    fn parse<'a>(self, cursor: &'a mut ReadCursor) -> Result<Self::Iter<'a>, AduParseError> {
        RegisterIterator::parse_counted(self.get(), cursor)
    }
}

/// A read of bits or of registers, and the sink its response completes
pub(crate) struct ReadRequest<R: ReadRange, P> {
    pub(crate) range: R,
    sink: P,
}

impl<R: ReadRange, P> ReadRequest<R, P> {
    pub(crate) fn new(range: R, sink: P) -> Self {
        Self { range, sink }
    }
}

impl<R, P> ReadRequest<R, P>
where
    R: ReadRange,
    P: for<'a> Complete<Result<R::Iter<'a>, RequestError>>,
{
    pub(crate) fn serialize(&self, cursor: &mut WriteCursor) -> Result<(), FormatError> {
        self.range.addresses().serialize(cursor)
    }

    pub(crate) fn fail(self, err: RequestError) {
        self.sink.complete(Err(err));
    }

    /// Complete the request with the values of its response, or the error in it, which is also
    /// returned
    pub(crate) fn handle_response(
        self,
        mut cursor: ReadCursor,
        function: FunctionCode,
        decode: AppDecodeLevel,
    ) -> Result<(), RequestError> {
        let response = self.range.parse(&mut cursor).map_err(Into::into);

        if let Ok(values) = response {
            if decode.enabled() {
                info!(
                    "PDU RX - {} {}",
                    function,
                    display_block(decode, self.range.addresses(), values)
                );
            }
        }

        self.sink.complete(response);
        response.map(|_| ())
    }
}
