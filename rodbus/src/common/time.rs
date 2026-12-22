// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! Time for the sessions, which read no clock: the protocol logic takes a [`MonotonicTime`] as an
//! argument and returns deadlines

use core::time::Duration;

/// A point in time, as the time elapsed since an epoch the I/O code chooses; the default is the
/// epoch
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct MonotonicTime(Duration);

impl MonotonicTime {
    /// The time `elapsed` after the epoch
    pub(crate) const fn from_elapsed(elapsed: Duration) -> Self {
        Self(elapsed)
    }

    /// The time elapsed since the epoch
    pub(crate) const fn elapsed(self) -> Duration {
        self.0
    }

    /// The time `duration` after this one, if it can be represented
    pub(crate) fn checked_add(self, duration: Duration) -> Option<Self> {
        self.0.checked_add(duration).map(Self)
    }
}
