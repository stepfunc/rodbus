// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::fmt::Display;

use crate::client::session::Complete;
use crate::common::function::FunctionCode;
use crate::common::traits::{FormatError, Parse, Serialize};
use crate::decode::AppDecodeLevel;
use crate::error::RequestError;

use scursor::{ReadCursor, WriteCursor};

/// A write of one value, and the sink its response completes
pub(crate) struct SingleWrite<T, P> {
    pub(crate) request: T,
    sink: P,
}

impl<T, P> SingleWrite<T, P>
where
    T: Serialize + Parse + PartialEq + Display + Copy,
    P: Complete<Result<T, RequestError>>,
{
    pub(crate) fn new(request: T, sink: P) -> Self {
        Self { request, sink }
    }

    pub(crate) fn serialize(&self, cursor: &mut WriteCursor) -> Result<(), FormatError> {
        self.request.serialize(cursor)
    }

    pub(crate) fn fail(self, err: RequestError) {
        self.sink.complete(Err(err));
    }

    /// Complete a write that nothing answers, a broadcast, with the value it wrote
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
        super::complete_echo(self.sink, cursor, &self.request, function, decode)
    }
}
