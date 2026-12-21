// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! Time for the sessions: the protocol logic takes a [`MonotonicTime`] as an argument and returns
//! deadlines, and the I/O code reads it from a [`TokioClock`]

use std::time::Duration;

/// A point in time, as the time elapsed since an epoch the I/O code chooses; the default is the
/// epoch
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct MonotonicTime(Duration);

impl MonotonicTime {
    /// The time `elapsed` after the epoch
    #[cfg(test)]
    pub(crate) const fn from_elapsed(elapsed: Duration) -> Self {
        Self(elapsed)
    }

    /// The time `duration` after this one, if it can be represented
    #[cfg(feature = "serial")]
    pub(crate) fn checked_add(self, duration: Duration) -> Option<Self> {
        self.0.checked_add(duration).map(Self)
    }
}

/// Tokio's clock, read as the time elapsed since it was created
#[derive(Copy, Clone, Debug)]
pub(crate) struct TokioClock {
    epoch: tokio::time::Instant,
}

impl TokioClock {
    /// A clock whose epoch is now
    pub(crate) fn new() -> Self {
        Self {
            epoch: tokio::time::Instant::now(),
        }
    }

    /// The time now
    pub(crate) fn now(&self) -> MonotonicTime {
        MonotonicTime(tokio::time::Instant::now().saturating_duration_since(self.epoch))
    }

    /// The Tokio instant of `time`, if it can be represented
    pub(crate) fn instant(&self, time: MonotonicTime) -> Option<tokio::time::Instant> {
        self.epoch.checked_add(time.0)
    }

    /// Wait until `time`, or not at all for a time past what Tokio can represent
    pub(crate) async fn sleep_until(&self, time: MonotonicTime) {
        if let Some(instant) = self.instant(time) {
            tokio::time::sleep_until(instant).await;
        }
    }

    /// Wait until `deadline`, or forever without one. A deadline already reached returns at once,
    /// without a sleep: Tokio rounds a sleep up to its next millisecond, so a session waiting
    /// until the time it was polled at would wait a tick
    pub(crate) async fn wait(&self, deadline: Option<MonotonicTime>) {
        let Some(deadline) = deadline else {
            return std::future::pending().await;
        };
        if deadline > self.now() {
            self.sleep_until(deadline).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // catches a wait that sleeps until a deadline already reached, which tokio rounds up to its
    // next millisecond
    #[tokio::test(start_paused = true)]
    async fn a_wait_until_now_returns_at_once() {
        let clock = TokioClock::new();
        // off the timer's millisecond grid, where a sleep would end at the next tick
        tokio::time::advance(Duration::from_micros(500)).await;
        let now = tokio::time::Instant::now();

        clock.wait(Some(clock.now())).await;
        assert_eq!(tokio::time::Instant::now(), now);
    }
}
