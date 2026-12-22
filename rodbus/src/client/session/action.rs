// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! What a poll of the client core returns

use crate::client::session::{Client, Completions};
use crate::common::time::MonotonicTime;
use crate::common::token::{Transmit, Wait};
use crate::error::FrameParseError;

/// What [`Client::poll`] returns: the one thing for the I/O loop to do before it polls again
#[must_use]
pub(crate) enum Action<'a, S: Completions> {
    /// Write the bytes `tx` offers, then call [`Transmit::written`].
    ///
    /// End the connection after a write that failed or was cut short.
    Transmit {
        /// the bytes to write
        tx: Transmit<'a, Client<S>>,
    },
    /// Nothing to write now: wait as `wait` says
    Wait {
        /// what to wait for
        wait: Wait<'a, Client<S>>,
    },
    /// The session can't go on: end it with [`Client::end`]
    Close {
        /// why
        fault: Fault,
    },
}

/// What ends a session from inside the core
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Fault {
    /// The bytes received aren't a valid TCP frame; an RTU session drops such bytes instead
    BadFrame(FrameParseError),
    /// This many requests in a row timed out, the session's limit
    MaxTimeouts(usize),
}

/// What the core decided at a poll, unless a [`Fault`] ends the session
pub(super) enum Step {
    /// write the staged request
    Transmit,
    /// read until the deadline, if there is one
    Read(Option<MonotonicTime>),
    /// read nothing until the deadline
    Until(MonotonicTime),
}
