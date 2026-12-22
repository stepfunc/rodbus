// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use core::fmt::Display;

use crate::client::session::Complete;
use crate::common::function::FunctionCode;
use crate::common::traits::{FormatError, Serialize};
use crate::decode::AppDecodeLevel;
use crate::error::{AduParseError, RequestError};
use crate::types::AddressRange;

use scursor::{ReadCursor, WriteCursor};

/// What tells the reads of bits and of registers apart: the range a request may read, the
/// values the response holds, and how they are parsed and logged
pub(crate) trait ReadKind {
    /// The validated range a request reads
    type Range: Copy;
    /// The values of a response, borrowed from its frame
    type Iter<'a>: Copy;

    /// The addresses `range` reads
    fn addresses(range: Self::Range) -> AddressRange;

    /// The values of `range` from a response's byte count and the bytes that follow it
    fn parse<'a>(
        range: AddressRange,
        cursor: &'a mut ReadCursor,
    ) -> Result<Self::Iter<'a>, AduParseError>;

    /// The values as the decode level logs them
    ///
    /// Implementations name the iterator `Self::Iter<'_>`, as here: its lifetime then appears only
    /// in a projection on both sides, which the returned `impl Display` needs to match
    fn display(level: AppDecodeLevel, iter: Self::Iter<'_>) -> impl Display;
}

/// A read of bits or of registers, and the sink its response completes
pub(crate) struct ReadRequest<K: ReadKind, P> {
    pub(crate) request: K::Range,
    sink: P,
}

impl<K: ReadKind, P> ReadRequest<K, P> {
    pub(crate) fn new(request: K::Range, sink: P) -> Self {
        Self { request, sink }
    }
}

impl<K, P> ReadRequest<K, P>
where
    K: ReadKind,
    P: for<'a> Complete<Result<K::Iter<'a>, RequestError>>,
{
    pub(crate) fn serialize(&self, cursor: &mut WriteCursor) -> Result<(), FormatError> {
        K::addresses(self.request).serialize(cursor)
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
        let response = K::parse(K::addresses(self.request), &mut cursor).map_err(Into::into);

        if let Ok(values) = response {
            if decode.enabled() {
                tracing::info!("PDU RX - {} {}", function, K::display(decode, values));
            }
        }

        self.sink.complete(response);
        response.map(|_| ())
    }
}
