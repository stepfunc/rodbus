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

use crate::common::test_support::{arm, Finished};
use crate::common::time::MonotonicTime;
use crate::common::token::{Action, Read, Wait};
use crate::server::session::{Server, Units};

/// How many polls one instant may take before the harness fails the test as a core that makes no
/// progress: every poll that reads, handles a request or writes a reply counts, and so does one
/// whose deadline is already due
///
/// The most a case takes is 31 requests sent together over TCP, which never offers a deadline:
/// for each a read (a full buffer holds at least the rest of one request), a handled request and
/// a written reply, 93 polls. The budget leaves ample room over that.
const BUDGET: usize = 256;

/// A server core, the units it hands its requests, the time, and the bytes it wrote
pub(crate) struct Harness<U> {
    server: Server,
    units: U,
    now: MonotonicTime,
    /// what is left of [`BUDGET`] at `now`
    budget: usize,
    /// the deadline of the core's last wait: the next time an I/O loop would poll it, unless bytes
    /// arrive first
    #[cfg(feature = "serial")]
    waits_until: Option<MonotonicTime>,
    written: Vec<u8>,
    /// aborts the process if the harness outlives the test's wall-clock bound, since nothing can
    /// make a call into the core that never returns fail
    _bound: Finished,
}

impl<U: Units> Harness<U> {
    /// `server`, serving `units`, at the epoch
    pub(crate) fn new(server: Server, units: U) -> Self {
        let mut harness = Self {
            server,
            units,
            now: MonotonicTime::default(),
            budget: BUDGET,
            #[cfg(feature = "serial")]
            waits_until: None,
            written: Vec::new(),
            _bound: arm(|| {}),
        };
        // an I/O loop polls a new core once before it waits
        harness.drain(&[]);
        harness
    }

    /// `bytes` arrive at the current instant; returns once the core has read them all and waits
    /// for more or for a later time
    pub(crate) fn send(&mut self, bytes: &[u8]) {
        self.drain(bytes);
    }

    /// The clock moves `by`, stopping at every deadline the core returns on the way, so what it
    /// does at a deadline happens at that time
    ///
    /// The core is polled only at those deadlines, since an I/O loop would be asleep between
    /// them: not when the advance starts, nor at its end unless a deadline falls there.
    #[cfg(feature = "serial")]
    pub(crate) fn advance(&mut self, by: Duration) {
        let until = self.now.checked_add(by).unwrap();
        while let Some(deadline) = self.waits_until.filter(|deadline| *deadline <= until) {
            self.move_to(deadline);
            self.drain(&[]);
        }
        self.move_to(until);
    }

    /// The bytes the core wrote since the last call
    pub(crate) fn take_written(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.written)
    }

    /// Poll the core at the current instant and do what it asks, reading `bytes` into the space
    /// it lends, until it waits for more or for a later time, and keep when that is
    fn drain(&mut self, mut bytes: &[u8]) {
        loop {
            match self.poll(&mut bytes) {
                Outcome::Progressed => self.spend(),
                Outcome::Waits(Some(deadline)) if deadline <= self.now => self.spend(),
                #[cfg(feature = "serial")]
                Outcome::Waits(deadline) => {
                    self.waits_until = deadline;
                    return;
                }
                // only an RTU core waits for a time
                #[cfg(not(feature = "serial"))]
                Outcome::Waits(_) => return,
            }
        }
    }

    /// Poll the core once and do what it asks, reading what it has room for of `bytes`
    ///
    /// A core that closes the session, lends no space to read into, stops reading before `bytes`
    /// are in or fails to format a reply fails the test.
    fn poll(&mut self, bytes: &mut &[u8]) -> Outcome {
        match self.server.poll(self.now) {
            Action::Transmit { tx } => {
                self.written.extend_from_slice(tx.chunk());
                tx.written(self.now);
                Outcome::Progressed
            }
            Action::Input { input } => {
                input.handle(&mut self.units).unwrap();
                Outcome::Progressed
            }
            Action::Wait {
                wait: Wait::Read { mut read, deadline },
            } => {
                assert_ne!(read.space().len(), 0, "the core lent no space to read into");
                if bytes.is_empty() {
                    return Outcome::Waits(deadline);
                }
                let count = fill(read, bytes, self.now);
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

    /// Spend one of the budget at the current instant, failing the test once it's spent
    fn spend(&mut self) {
        self.budget = self
            .budget
            .checked_sub(1)
            .expect("the core made no progress at one instant");
    }

    /// Move the clock to `time`, with the whole budget if it moved
    #[cfg(feature = "serial")]
    fn move_to(&mut self, time: MonotonicTime) {
        if time != self.now {
            self.now = time;
            self.budget = BUDGET;
        }
    }
}

/// What one poll of the core did
enum Outcome {
    /// read bytes sent, handled a request or wrote a reply
    Progressed,
    /// waits until the deadline, if there is one
    Waits(Option<MonotonicTime>),
}

/// Copy into the space `read` lends as many of `bytes` as fit, and complete the read at `now`.
/// Returns how many were read
pub(crate) fn fill(mut read: Read<'_, Server>, bytes: &[u8], now: MonotonicTime) -> usize {
    let count = read
        .space()
        .iter_mut()
        .zip(bytes)
        .map(|(dest, src)| *dest = *src)
        .count();
    read.received(count, now);
    count
}
