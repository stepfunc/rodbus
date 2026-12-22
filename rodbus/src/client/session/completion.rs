// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! How the client core reports the result of a request to whoever made it, without knowing how
//! they wait for it

use crate::error::RequestError;
use crate::types::{BitIterator, RegisterIterator};

/// Where the result of one request goes
///
/// Completing consumes the sink, so a result is reported at most once. A sink can also be dropped
/// without being completed: what its waiter sees then is up to the family.
pub(crate) trait Complete<T> {
    /// Report the request's result
    fn complete(self, result: T);
}

/// A family of sinks, so that a single type parameter of the client covers the results of every
/// kind of request
///
/// A read's values are lent to its sink from the frame that holds them, so a sink that keeps them
/// decides how.
pub(crate) trait Completions {
    /// The sink of a write's result
    type Sink<T: 'static>: Complete<Result<T, RequestError>>;
    /// The sink of a read of coils or discrete inputs
    type Bits: for<'a> Complete<Result<BitIterator<'a>, RequestError>>;
    /// The sink of a read of holding or input registers
    type Registers: for<'a> Complete<Result<RegisterIterator<'a>, RequestError>>;
}
