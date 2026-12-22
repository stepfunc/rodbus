// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! A synchronous harness for the server core, which polls it as the I/O loop does: it writes
//! every reply at once, hands every request to the units at once, and moves its clock only when
//! a test advances it

#[cfg(feature = "serial")]
use core::time::Duration;

use crate::common::core_harness::{fill, Outcome, Pace};
use crate::common::time::MonotonicTime;
use crate::common::token::Wait;
use crate::server::session::{Action, Server, Units};

/// A server core, the units it hands its requests, the bytes it wrote, and the time
pub(crate) struct Harness<U> {
    session: Session<U>,
    pace: Pace,
}

/// A server core and what it's run with
struct Session<U> {
    server: Server,
    units: U,
    written: Vec<u8>,
}

impl<U: Units> Harness<U> {
    /// `server`, serving `units`, at the epoch
    pub(crate) fn new(server: Server, units: U) -> Self {
        let mut harness = Self {
            session: Session {
                server,
                units,
                written: Vec::new(),
            },
            pace: Pace::new(),
        };
        // an I/O loop polls a new core once before it waits
        harness.send(&[]);
        harness
    }

    /// `bytes` arrive at the current instant; returns once the core has read them all and waits
    /// for more or for a later time
    pub(crate) fn send(&mut self, mut bytes: &[u8]) {
        let Self { session, pace } = self;
        pace.drain(|now| session.poll(now, &mut bytes));
    }

    /// The clock moves `by`, as [`Pace::advance`] moves it
    #[cfg(feature = "serial")]
    pub(crate) fn advance(&mut self, by: Duration) {
        let Self { session, pace } = self;
        pace.advance(by, |now| session.poll(now, &mut &[][..]));
    }

    /// The bytes the core wrote since the last call
    pub(crate) fn take_written(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.session.written)
    }
}

impl<U: Units> Session<U> {
    /// Poll the core once at `now` and do what it asks, reading what it has room for of `bytes`
    ///
    /// A core that closes the session, lends no space to read into, stops reading before `bytes`
    /// are in or fails to format a reply fails the test.
    fn poll(&mut self, now: MonotonicTime, bytes: &mut &[u8]) -> Outcome {
        match self.server.poll(now) {
            Action::Transmit { tx } => {
                self.written.extend_from_slice(tx.chunk());
                tx.written(now);
                Outcome::Progressed
            }
            Action::Input { input } => {
                input.handle(&mut self.units).unwrap();
                Outcome::Progressed
            }
            Action::Wait {
                wait: Wait::Read { read, deadline },
            } => {
                let count = fill(read, bytes, now);
                if count == 0 {
                    return Outcome::Waits(deadline);
                }
                *bytes = &bytes[count..];
                Outcome::Progressed
            }
            Action::Wait {
                wait: Wait::Until(deadline),
            } => {
                // a correct RTU core does this when a test sends bytes behind a reply waiting for
                // its gap
                assert_eq!(
                    *bytes,
                    [],
                    "bytes were sent while the core waits to write a reply without reading"
                );
                Outcome::Waits(Some(deadline))
            }
            Action::Close { fault } => panic!("the core closed the session: {fault:?}"),
        }
    }
}
