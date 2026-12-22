// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! What the synchronous harnesses of the session cores share: a clock that moves only when a test
//! advances it, the polls it allows at one instant, and the reads

use core::time::Duration;

use crate::common::core_test_support::{arm, copy_into, Finished};
use crate::common::time::MonotonicTime;
use crate::common::token::{Core, Read};

/// How many polls one instant may take before the harness fails the test as a core that makes no
/// progress: every poll that reads, handles or sends a request or writes a frame counts, and so
/// does one whose deadline is already due
///
/// The most a case takes is 31 requests sent together to a TCP server, which never offers a
/// deadline: for each a read (a full buffer holds at least the rest of one request), a handled
/// request and a written reply, 93 polls. The budget leaves ample room over that.
const BUDGET: usize = 256;

/// What one poll of a core did
pub(crate) enum Outcome {
    /// used something up: bytes sent, a request, a staged frame
    Progressed,
    /// waits until the deadline, if there is one
    Waits(Option<MonotonicTime>),
}

/// When a harness polls its core: over and over at one instant until it waits, then at the
/// deadlines it returns, as an I/O loop would
pub(crate) struct Pace {
    now: MonotonicTime,
    /// what is left of [`BUDGET`] at `now`
    budget: usize,
    /// the deadline of the core's last wait: the next time an I/O loop would poll it, unless bytes
    /// arrive first
    waits_until: Option<MonotonicTime>,
    /// aborts the process if the harness outlives the test's wall-clock bound, since nothing can
    /// make a call into the core that never returns fail
    _bound: Finished,
}

impl Pace {
    /// A clock at the epoch
    pub(crate) fn new() -> Self {
        Self {
            now: MonotonicTime::default(),
            budget: BUDGET,
            waits_until: None,
            _bound: arm(|| {}),
        }
    }

    /// `poll` the core at the current instant until it waits for more input or for a later time,
    /// and keep when that is
    pub(crate) fn drain<P: FnMut(MonotonicTime) -> Outcome>(&mut self, mut poll: P) {
        loop {
            match poll(self.now) {
                Outcome::Progressed => self.spend(),
                Outcome::Waits(Some(deadline)) if deadline <= self.now => self.spend(),
                Outcome::Waits(deadline) => {
                    self.waits_until = deadline;
                    return;
                }
            }
        }
    }

    /// The clock moves `by`, stopping at every deadline the core returns on the way, so what it
    /// does at a deadline happens at that time
    ///
    /// The core is polled only at those deadlines, since an I/O loop would be asleep between
    /// them: not when the advance starts, nor at its end unless a deadline falls there.
    pub(crate) fn advance<P: FnMut(MonotonicTime) -> Outcome>(
        &mut self,
        by: Duration,
        mut poll: P,
    ) {
        let until = self.now.checked_add(by).unwrap();
        while let Some(deadline) = self.waits_until.filter(|deadline| *deadline <= until) {
            self.move_to(deadline);
            self.drain(&mut poll);
        }
        self.move_to(until);
    }

    /// Spend one of the budget at the current instant, failing the test once it's spent
    fn spend(&mut self) {
        self.budget = self
            .budget
            .checked_sub(1)
            .expect("the core made no progress at one instant");
    }

    /// Move the clock to `time`, with the whole budget if it moved
    fn move_to(&mut self, time: MonotonicTime) {
        if time != self.now {
            self.now = time;
            self.budget = BUDGET;
        }
    }
}

/// Copy into the space `read` lends as many of `bytes` as fit, and complete the read at `now`.
/// Returns how many were read; without `bytes` the read is dropped
pub(crate) fn fill<C: Core>(mut read: Read<'_, C>, bytes: &[u8], now: MonotonicTime) -> usize {
    let space = read.space();
    assert_ne!(space.len(), 0, "the core lent no space to read into");
    let count = copy_into(space, bytes);
    if count > 0 {
        read.received(count, now);
    }
    count
}

/// The time `ms` milliseconds after the epoch
pub(crate) fn at(ms: u64) -> MonotonicTime {
    MonotonicTime::from_elapsed(Duration::from_millis(ms))
}

/// The time `after` past `time`
#[cfg(feature = "serial")]
pub(crate) fn plus(time: MonotonicTime, after: Duration) -> MonotonicTime {
    time.checked_add(after).unwrap()
}
