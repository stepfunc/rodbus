// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use crate::app::exception::ExceptionCode;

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
