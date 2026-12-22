// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The tokens that pass I/O between a session core and the I/O loop: the bytes to write and the
//! space to read into, which each core's own `Action` hands out
//!
//! Each token borrows the core, so nothing else reaches it while a write or a read is underway,
//! and its methods consume it, so they can't be called out of order. Dropping a token loses
//! nothing: a staged frame keeps its place, and bytes read stay buffered.
//!
//! What differs between cores is behind [`CoreOps`], which stays private: the I/O loop reaches a
//! core only through the tokens' operations, each of which takes the token that allows it.

use crate::driver::MonotonicTime;

/// What the tokens need from a core
pub(crate) trait CoreOps {
    /// The bytes of the transmission the last poll offered, the same until [`Self::written`]
    fn staged(&self) -> &[u8];

    /// The bytes of the transmission the last poll offered were written at `now`
    fn written(&mut self, now: MonotonicTime);

    /// The space to read into
    fn space(&mut self) -> &mut [u8];

    /// `count` bytes were read into [`Self::space`], and the read completed at `now`
    fn received(&mut self, count: usize, now: MonotonicTime);
}

/// A client's or a server's session, borrowed by the I/O tokens: the bound of I/O helpers shared by
/// both roles
///
/// Its private supertrait seals it.
#[expect(
    private_bounds,
    reason = "the private supertrait seals Core and gives the tokens the raw I/O operations"
)]
pub trait Core: CoreOps {}

/// How the I/O loop waits before it polls the core again
///
/// This is the one action to race freely.
pub enum Wait<'a, C> {
    /// Read into the space `read` lends until bytes arrive, the deadline passes, or something
    /// else needs the core, and call [`Read::received`] with what was read. Dropping the read
    /// loses nothing
    #[non_exhaustive]
    Read {
        /// the read to make
        read: Read<'a, C>,
        /// when to poll again if nothing else happens first. If it's due already, poll again at
        /// once
        deadline: Option<MonotonicTime>,
    },
    /// Read nothing, and poll again at the deadline or when something else needs the core
    #[non_exhaustive]
    Until {
        /// when to poll again
        deadline: MonotonicTime,
    },
}

impl<C> core::fmt::Debug for Wait<'_, C> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Read { deadline, .. } => f
                .debug_struct("Read")
                .field("deadline", deadline)
                .finish_non_exhaustive(),
            Self::Until { deadline } => f
                .debug_struct("Until")
                .field("deadline", deadline)
                .finish_non_exhaustive(),
        }
    }
}

/// Borrow token for the bytes to write
///
/// Call [`Self::written`] once the write completes. Dropping the token leaves the bytes staged:
/// the next poll offers them again.
#[must_use]
pub struct Transmit<'a, C>(&'a mut C);

impl<C> core::fmt::Debug for Transmit<'_, C> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Transmit").finish_non_exhaustive()
    }
}

impl<'a, C> Transmit<'a, C> {
    /// Offer what `core` staged
    pub(crate) fn new(core: &'a mut C) -> Self {
        Self(core)
    }
}

impl<C: Core> Transmit<'_, C> {
    /// The bytes to write: the same on every call until [`Self::written`]
    pub fn chunk(&self) -> &[u8] {
        self.0.staged()
    }

    /// All of the bytes were written at `now`
    pub fn written(self, now: MonotonicTime) {
        self.0.written(now);
    }
}

/// Borrow token for a read
///
/// Dropping it loses nothing: the bytes read so far stay buffered.
#[must_use]
pub struct Read<'a, C>(&'a mut C);

impl<C> core::fmt::Debug for Read<'_, C> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Read").finish_non_exhaustive()
    }
}

impl<'a, C> Read<'a, C> {
    /// Lend the space `core` reads into
    pub(crate) fn new(core: &'a mut C) -> Self {
        Self(core)
    }

    /// The core, for what else it says about the read
    pub(crate) fn core(&self) -> &C {
        self.0
    }
}

impl<C: Core> Read<'_, C> {
    /// The space to read into
    pub fn space(&mut self) -> &mut [u8] {
        self.0.space()
    }

    /// `count` bytes were read into [`Self::space`], and the read completed at `now`; the next
    /// poll processes them
    pub fn received(self, count: usize, now: MonotonicTime) {
        self.0.received(count, now);
    }
}
