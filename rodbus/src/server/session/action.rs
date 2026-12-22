// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! What a poll of the server core returns

use crate::common::end::Fault;
use crate::common::time::MonotonicTime;
use crate::common::token::{Transmit, Wait};
use crate::server::session::Server;

/// What [`Server::poll`] returns: the one thing for the I/O loop to do before it polls again
#[derive(Debug)]
#[must_use]
pub(crate) enum Action<'a> {
    /// Write the bytes `tx` offers, then call [`Transmit::written`].
    ///
    /// Race the write only against a request to stop, and end the connection after a write cut
    /// short.
    Transmit {
        /// the bytes to write
        tx: Transmit<'a, Server>,
    },
    /// A request is ready: handle it, and never race the handling
    Input {
        /// the input for the core
        input: Input<'a>,
    },
    /// Nothing to write or handle now: wait as `wait` says
    Wait {
        /// what to wait for
        wait: Wait<'a, Server>,
    },
    /// A malformed frame ends the session
    Close {
        /// what was wrong with the frame
        fault: Fault,
    },
}

/// Borrow token for input that is ready for the core
///
/// Dropping it leaves the input ready: the next poll hands it over again.
#[must_use]
pub(crate) struct Input<'a>(&'a mut Server);

impl core::fmt::Debug for Input<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Input").finish_non_exhaustive()
    }
}

impl<'a> Input<'a> {
    /// Hand over the request `server` holds
    pub(super) fn new(server: &'a mut Server) -> Self {
        Self(server)
    }

    /// The core, to handle the input
    pub(super) fn into_core(self) -> &'a mut Server {
        self.0
    }
}

/// What the server's phase decided at a poll
pub(super) enum Step {
    /// write the staged bytes
    Transmit,
    /// hand over the input the core holds
    Input,
    /// read until the deadline, if there is one
    Read(Option<MonotonicTime>),
    /// read nothing until the deadline
    Until(MonotonicTime),
    /// a malformed frame ends the session
    Close(Fault),
}
