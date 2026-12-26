// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use core::fmt::Formatter;

use crate::app::exception::ExceptionCode;
use crate::app::traits::Loggable;
use crate::app::types::{display_block, ReadRange};
use crate::decode::AppDecodeLevel;
use crate::server::request::{Request, WriteRequest};

use scursor::ReadCursor;

/// The reply to a read of `range`, whose values `getter` gives by their address
pub(crate) struct ReadReply<R, T> {
    pub(crate) range: R,
    pub(crate) getter: T,
}

impl<R, T> ReadReply<R, T> {
    pub(crate) fn new<V>(range: R, getter: T) -> Self
    where
        T: Fn(u16) -> Result<V, ExceptionCode>,
    {
        Self { range, getter }
    }
}

/// The reply to a request that succeeded, for the log. It takes a read's values from the reply's
/// bytes, so it doesn't need the handler
pub(crate) struct ReplyTo<'a>(pub(crate) &'a Request<'a>);

impl Loggable for ReplyTo<'_> {
    fn log(&self, bytes: &[u8], level: AppDecodeLevel, f: &mut Formatter) -> core::fmt::Result {
        match self.0 {
            Request::ReadCoils(range) | Request::ReadDiscreteInputs(range) => {
                log_values(range, bytes, level, f)
            }
            Request::ReadHoldingRegisters(range) | Request::ReadInputRegisters(range) => {
                log_values(range, bytes, level, f)
            }
            Request::Write(WriteRequest::SingleCoil(x)) => write!(f, "{x}"),
            Request::Write(WriteRequest::SingleRegister(x)) => write!(f, "{x}"),
            Request::Write(WriteRequest::MultipleCoils(x)) => write!(f, "{}", x.range()),
            Request::Write(WriteRequest::MultipleRegisters(x)) => write!(f, "{}", x.range()),
        }
    }
}

/// Log the values in `bytes`, the reply to a read of `range`
fn log_values<R: ReadRange>(
    range: &R,
    bytes: &[u8],
    level: AppDecodeLevel,
    f: &mut Formatter,
) -> core::fmt::Result {
    let mut cursor = ReadCursor::new(bytes);
    match range.parse(&mut cursor) {
        Ok(values) => write!(f, "{}", display_block(level, range.addresses(), values)),
        Err(_) => Ok(()),
    }
}
