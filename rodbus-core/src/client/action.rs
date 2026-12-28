// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! What a poll of the client core returns

use crate::client::{Client, Completions};
use crate::driver::{Fault, MonotonicTime, Transmit, Wait};

/// What [`Client::poll`] returns: the one thing for the I/O loop to do before it polls again
#[must_use]
pub enum Action<'a, S: Completions> {
    /// Write the bytes `tx` offers, then call [`Transmit::written`].
    ///
    /// Race the write only against a request to stop, and end the connection after a write that
    /// failed or was cut short.
    #[non_exhaustive]
    Transmit {
        /// the bytes to write
        tx: Transmit<'a, Client<S>>,
    },
    /// Nothing to write now: wait as `wait` says
    #[non_exhaustive]
    Wait {
        /// what to wait for
        wait: Wait<'a, Client<S>>,
    },
    /// The session can't go on: end it with [`Client::end`]
    #[non_exhaustive]
    Close {
        /// why
        fault: Fault,
    },
}

impl<S: Completions> core::fmt::Debug for Action<'_, S> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Transmit { .. } => f.write_str("Transmit"),
            Self::Wait { wait } => f.debug_tuple("Wait").field(wait).finish(),
            Self::Close { fault } => f.debug_tuple("Close").field(fault).finish(),
        }
    }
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
