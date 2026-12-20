// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! A synchronous harness for the server core, which polls it as the I/O loop does: it writes
//! every reply at once, hands every request to the units at once, and moves its clock only when
//! a test advances it

#[cfg(feature = "serial")]
use std::time::Duration;

use crate::common::time::MonotonicTime;
use crate::common::token::{Action, Wait};
use crate::server::session::{Server, Units};

/// How many requests handled and polls at a deadline already due one instant may take before the
/// harness fails the test as a core that makes no progress. The most a case takes is 31 requests
/// sent together over TCP, one each, and a TCP core never offers a deadline
const BUDGET: usize = 64;

/// A server core, the units it hands its requests, the time, and the bytes it wrote
pub(crate) struct Harness<U> {
    server: Server,
    units: U,
    now: MonotonicTime,
    written: Vec<u8>,
}

impl<U: Units> Harness<U> {
    /// `server`, serving `units`, at the epoch
    pub(crate) fn new(server: Server, units: U) -> Self {
        Self {
            server,
            units,
            now: MonotonicTime::default(),
            written: Vec::new(),
        }
    }

    /// `bytes` arrive at the current instant; returns once the core has read them all and waits
    /// for more or for a later time
    pub(crate) fn send(&mut self, bytes: &[u8]) {
        self.run(bytes, self.now);
    }

    /// The clock moves `by`, stopping at every deadline the core returns on the way, so what it
    /// does at a deadline happens at that time
    #[cfg(feature = "serial")]
    pub(crate) fn advance(&mut self, by: Duration) {
        let until = self.now.checked_add(by).unwrap();
        self.run(&[], until);
    }

    /// The bytes the core wrote since the last call
    pub(crate) fn take_written(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.written)
    }

    /// Poll the core and do what it asks, reading `bytes` into the space it lends and moving the
    /// clock to each deadline it returns up to `until`; returns once it waits past `until`
    ///
    /// A core that spends [`BUDGET`] at one instant fails the test.
    fn run(&mut self, mut bytes: &[u8], until: MonotonicTime) {
        let mut budget = BUDGET;
        loop {
            match self.poll(&mut bytes) {
                Polled::Moved => {}
                Polled::Handled => spend(&mut budget),
                Polled::Waits(Some(deadline)) if deadline <= self.now => spend(&mut budget),
                Polled::Waits(Some(deadline)) if deadline <= until => {
                    self.now = deadline;
                    budget = BUDGET;
                }
                Polled::Waits(_) if self.now < until => {
                    self.now = until;
                    budget = BUDGET;
                }
                Polled::Waits(_) => return,
            }
        }
    }

    /// Poll the core once and do what it asks, reading what it has room for of `bytes`
    ///
    /// A core that closes the session, stops reading before `bytes` are in or fails to format a
    /// reply fails the test.
    fn poll(&mut self, bytes: &mut &[u8]) -> Polled {
        match self.server.poll(self.now) {
            Action::Transmit { tx } => {
                self.written.extend_from_slice(tx.chunk());
                tx.written(self.now);
                Polled::Moved
            }
            Action::Input { input } => {
                input.handle(&mut self.units).unwrap();
                Polled::Handled
            }
            Action::Wait {
                wait: Wait::Read { mut read, .. },
            } if !bytes.is_empty() => {
                let space = read.space();
                let count = space.len().min(bytes.len());
                assert_ne!(count, 0, "the core lent no space to read into");
                for (dest, src) in space.iter_mut().zip(*bytes) {
                    *dest = *src;
                }
                read.received(count, self.now);
                *bytes = &bytes[count..];
                Polled::Moved
            }
            Action::Wait {
                wait: Wait::Read { deadline, .. },
            } => Polled::Waits(deadline),
            Action::Wait {
                wait: Wait::Until(deadline),
            } => {
                assert_eq!(*bytes, [], "the core stopped reading what was sent");
                Polled::Waits(Some(deadline))
            }
            Action::Close { fault } => panic!("the core closed the session: {fault:?}"),
        }
    }
}

/// What one poll of the core did
enum Polled {
    /// wrote a reply, or read bytes sent
    Moved,
    /// handled a request
    Handled,
    /// waits until the deadline, if there is one
    Waits(Option<MonotonicTime>),
}

/// Spend one of `budget`, failing the test once it's spent
fn spend(budget: &mut usize) {
    *budget = budget
        .checked_sub(1)
        .expect("the core made no progress at one instant");
}
