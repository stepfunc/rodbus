// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use crate::app::error::{AduParseError, RequestError};
use crate::app::function::FunctionCode;
use crate::app::traits::{FormatError, Serialize};
use crate::app::types::{AddressRange, BitIterator, RegisterIterator};
use crate::client::read_set::{Block, ReadSet, ReadSetValues};
use crate::client::requests::read::log_response;
use crate::client::Complete;
use crate::decode::AppDecodeLevel;

use scursor::{ReadCursor, WriteCursor};

/// A run of a [`ReadSet`]: the request it is at, the values kept from the responses before it, and
/// the sink that the values of the whole set complete
pub(crate) struct ReadSetRequest<P> {
    /// the request whose response comes next
    request: Block,
    /// how many requests of the set were answered before it
    answered: usize,
    values: ReadSetValues,
    sink: P,
}

impl<P> ReadSetRequest<P>
where
    P: Complete<Result<ReadSetValues, RequestError>>,
{
    pub(crate) fn new(set: &ReadSet, sink: P) -> Self {
        Self {
            request: set.first(),
            answered: 0,
            values: ReadSetValues::new(set),
            sink,
        }
    }

    pub(crate) fn range(&self) -> AddressRange {
        self.request.range
    }

    /// What the request after `in_flight` that wait for a response reads, if there is one
    pub(crate) fn block_after(&self, in_flight: u16) -> Option<Block> {
        let others = self.answered.checked_add(in_flight.into())?;
        self.values.set().request(others)
    }

    pub(crate) fn function(&self) -> FunctionCode {
        self.request.table.function()
    }

    pub(crate) fn serialize(&self, cursor: &mut WriteCursor) -> Result<(), FormatError> {
        self.request.range.serialize(cursor)
    }

    pub(crate) fn fail(self, err: RequestError) {
        self.sink.complete(Err(err));
    }

    /// Whether nothing waits for the values any more
    pub(crate) fn is_abandoned(&self) -> bool {
        self.sink.is_abandoned()
    }

    /// Keep what was added of the values in the response to the request that was sent, and return
    /// the run at its next request, or complete it if there is none. A response that isn't what
    /// the request asked for fails the whole run with the error returned
    pub(crate) fn handle_response(
        mut self,
        mut cursor: ReadCursor,
        function: FunctionCode,
        decode: AppDecodeLevel,
    ) -> Result<Option<Self>, RequestError> {
        if let Err(err) = self.keep(&mut cursor, function, decode) {
            self.sink.complete(Err(err.into()));
            return Err(err.into());
        }
        self.answered = self.answered.saturating_add(1);
        let Some(next) = self.values.set().request(self.answered) else {
            self.sink.complete(Ok(self.values));
            return Ok(None);
        };
        self.request = next;
        Ok(Some(self))
    }

    /// Parse the response as the response to any read, and keep what was added of its values
    fn keep(
        &mut self,
        cursor: &mut ReadCursor,
        function: FunctionCode,
        decode: AppDecodeLevel,
    ) -> Result<(), AduParseError> {
        let request = self.request;
        if request.table.is_bits() {
            let values = BitIterator::parse_counted(request.range, cursor)?;
            log_response(decode, function, request.range, values);
            self.values.keep(request, values);
        } else {
            let values = RegisterIterator::parse_counted(request.range, cursor)?;
            log_response(decode, function, request.range, values);
            self.values.keep(request, values);
        }
        Ok(())
    }
}
