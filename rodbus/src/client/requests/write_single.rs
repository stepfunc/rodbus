// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::fmt::Display;

use crate::client::message::Promise;
use crate::common::function::FunctionCode;
use crate::common::traits::{FormatError, Parse, Serialize};
use crate::decode::AppDecodeLevel;
use crate::error::RequestError;

use scursor::{ReadCursor, WriteCursor};

pub(crate) struct SingleWrite<T>
where
    T: Serialize + Parse + PartialEq + Display + Copy + 'static,
{
    pub(crate) request: T,
    promise: Promise<T>,
}

impl<T> SingleWrite<T>
where
    T: Serialize + Parse + PartialEq + Display + Copy + 'static,
{
    pub(crate) fn new(request: T, promise: Promise<T>) -> Self {
        Self { request, promise }
    }

    pub(crate) fn serialize(&self, cursor: &mut WriteCursor) -> Result<(), FormatError> {
        self.request.serialize(cursor)
    }

    pub(crate) fn fail(self, err: RequestError) {
        self.promise.complete(Err(err));
    }

    /// Complete a write that nothing answers, a broadcast, with the value it wrote
    pub(crate) fn complete_unanswered(self) {
        self.promise.complete(Ok(self.request));
    }

    /// Complete the request with what its response echoes, or the error in it, which is also
    /// returned
    pub(crate) fn handle_response(
        self,
        cursor: ReadCursor,
        function: FunctionCode,
        decode: AppDecodeLevel,
    ) -> Result<(), RequestError> {
        let response = super::parse_echo(cursor, &self.request);

        if let Ok(echo) = &response {
            if decode.data_headers() {
                tracing::info!("PDU RX - {} {}", function, echo);
            } else if decode.enabled() {
                tracing::info!("PDU RX - {}", function);
            }
        }

        self.promise.complete(response);
        response.map(|_| ())
    }
}
