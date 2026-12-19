// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The tokens that pass I/O between a session core and the I/O loop: what `poll` returns, the
//! bytes to write, the space to read into, and the input to handle
//!
//! Each token borrows the core, so nothing else reaches it while a write or a read is underway,
//! and its methods consume it, so they can't be called out of order. Dropping a token loses
//! nothing: a reply keeps its place, held input stays held, bytes read stay buffered. Each core
//! handles its own [`Input`].

use crate::common::time::MonotonicTime;
use crate::error::FrameParseError;

/// What the tokens need from a core
pub(crate) trait Core: Sized {
    /// Run the core's phase at `now`. A phase that takes input first processes what was read so
    /// far, and only then waits
    fn step(&mut self, now: MonotonicTime) -> Step;

    /// The bytes of the transmission the last step offered, the same until [`Self::written`]
    fn staged(&self) -> &[u8];

    /// The bytes of the transmission the last step offered were written at `now`
    fn written(&mut self, now: MonotonicTime);

    /// The space to read into
    fn space(&mut self) -> &mut [u8];

    /// `count` bytes were read into [`Self::space`], and the read completed at `now`
    fn received(&mut self, count: usize, now: MonotonicTime);
}

/// What a core's phase decided at a poll
pub(crate) enum Step {
    /// write the staged bytes
    Transmit,
    /// hand over the input the core holds
    Input,
    /// read until the deadline, if there is one
    Read(Option<MonotonicTime>),
    /// read nothing until the deadline
    Until(MonotonicTime),
    /// a malformed frame ends the session
    Close(FrameParseError),
}

/// What a core's `poll` returns: the one thing for the I/O loop to do before it polls again
#[must_use]
pub(crate) enum Action<'a, C> {
    /// Write the bytes `tx` offers, then call [`Transmit::written`].
    ///
    /// Race the write only against a request to stop, and end the connection after a write cut
    /// short.
    Transmit {
        /// the bytes to write
        tx: Transmit<'a, C>,
    },
    /// A request is ready: handle it, and never race the handling
    Input {
        /// the input for the core
        input: Input<'a, C>,
    },
    /// Nothing to write or handle now: wait as `wait` says
    Wait {
        /// what to wait for
        wait: Wait<'a, C>,
    },
    /// A malformed frame ends the session
    Close {
        /// what was wrong with the frame
        fault: FrameParseError,
    },
}

/// How the I/O loop waits before it polls the core again
///
/// This is the one action to race freely.
pub(crate) enum Wait<'a, C> {
    /// Read into the space `read` lends until bytes arrive, the deadline passes, or something
    /// else needs the core, and call [`Read::received`] with what was read. Dropping the read
    /// loses nothing
    Read {
        /// the read to make
        read: Read<'a, C>,
        /// when to poll again if nothing else happens first. If it's due already, poll again at
        /// once
        deadline: Option<MonotonicTime>,
    },
    /// Read nothing, and poll again at the deadline or when something else needs the core
    Until(MonotonicTime),
}

/// Poll `core` at `now`
pub(crate) fn poll<C: Core>(core: &mut C, now: MonotonicTime) -> Action<'_, C> {
    match core.step(now) {
        Step::Transmit => Action::Transmit { tx: Transmit(core) },
        Step::Input => Action::Input { input: Input(core) },
        Step::Read(deadline) => Action::Wait {
            wait: Wait::Read {
                read: Read(core),
                deadline,
            },
        },
        Step::Until(deadline) => Action::Wait {
            wait: Wait::Until(deadline),
        },
        Step::Close(fault) => Action::Close { fault },
    }
}

/// Borrow token for the bytes to write
///
/// Call [`Self::written`] once the write completes. Dropping the token leaves the bytes staged:
/// the next poll offers them again.
#[must_use]
pub(crate) struct Transmit<'a, C>(&'a mut C);

impl<C: Core> Transmit<'_, C> {
    /// The bytes to write: the same on every call until [`Self::written`]
    pub(crate) fn chunk(&self) -> &[u8] {
        self.0.staged()
    }

    /// All of the bytes were written at `now`
    pub(crate) fn written(self, now: MonotonicTime) {
        self.0.written(now);
    }
}

/// Borrow token for input that is ready for the core
///
/// Dropping it leaves the input ready: the next poll hands it over again.
#[must_use]
pub(crate) struct Input<'a, C>(&'a mut C);

impl<'a, C> Input<'a, C> {
    /// The core, to handle the input
    pub(crate) fn into_core(self) -> &'a mut C {
        self.0
    }
}

/// Borrow token for a read
///
/// Dropping it loses nothing: the bytes read so far stay buffered.
#[must_use]
pub(crate) struct Read<'a, C>(&'a mut C);

impl<C: Core> Read<'_, C> {
    /// The space to read into
    pub(crate) fn space(&mut self) -> &mut [u8] {
        self.0.space()
    }

    /// `count` bytes were read into [`Self::space`], and the read completed at `now`; the next
    /// poll processes them
    pub(crate) fn received(self, count: usize, now: MonotonicTime) {
        self.0.received(count, now);
    }
}

impl<C> std::fmt::Debug for Action<'_, C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transmit { .. } => f.write_str("Transmit"),
            Self::Input { .. } => f.write_str("Input"),
            Self::Wait { wait } => f.debug_struct("Wait").field("wait", wait).finish(),
            Self::Close { fault } => f.debug_struct("Close").field("fault", fault).finish(),
        }
    }
}

impl<C> std::fmt::Debug for Wait<'_, C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Read { deadline, .. } => f
                .debug_struct("Read")
                .field("deadline", deadline)
                .finish_non_exhaustive(),
            Self::Until(deadline) => f.debug_tuple("Until").field(deadline).finish(),
        }
    }
}
