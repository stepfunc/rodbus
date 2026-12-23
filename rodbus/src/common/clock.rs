// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! Tokio's clock, which the I/O code reads the sessions' [`MonotonicTime`] from and waits for
//! their deadlines on

use std::future::Future;
use std::time::Duration;

use tokio::time::error::Elapsed;

use rodbus_core::driver::MonotonicTime;

/// The longest a [`sleep`] lasts, about 30 years: Tokio can't represent every time to wait for, such
/// as the end of a request's response timeout of [`Duration::MAX`]. A session that wakes this early
/// finds nothing due and waits again
const MAX_DELAY: Duration = Duration::from_secs(946_080_000);

/// Wait for `delay`, or for [`MAX_DELAY`] if it's longer
pub(crate) async fn sleep(delay: Duration) {
    tokio::time::sleep(delay.min(MAX_DELAY)).await;
}

/// Wait for `future` for up to `limit`, or for [`MAX_DELAY`] if that's shorter
pub(crate) async fn timeout<F: Future>(limit: Duration, future: F) -> Result<F::Output, Elapsed> {
    tokio::time::timeout(limit.min(MAX_DELAY), future).await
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
        MonotonicTime::from_elapsed(
            tokio::time::Instant::now().saturating_duration_since(self.epoch),
        )
    }

    /// Wait until `time`, or for [`MAX_DELAY`] if it's further ahead than that. A time already
    /// reached returns at once, without a sleep: Tokio rounds a sleep up to its next millisecond,
    /// so a session waiting until the time it was polled at would wait a tick
    pub(crate) async fn sleep_until(&self, time: MonotonicTime) {
        let delay = time.elapsed().saturating_sub(self.now().elapsed());
        if !delay.is_zero() {
            sleep(delay).await;
        }
    }

    /// Wait until `deadline`, as [`Self::sleep_until`] does, or forever without one
    pub(crate) async fn wait(&self, deadline: Option<MonotonicTime>) {
        match deadline {
            Some(deadline) => self.sleep_until(deadline).await,
            None => std::future::pending().await,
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

    // catches a time too far ahead for Tokio that isn't waited for at all, which would time out a
    // request with a huge timeout at once, and one given to Tokio as it is
    #[tokio::test(start_paused = true)]
    async fn a_wait_for_a_time_too_far_ahead_to_represent_lasts_the_longest_delay() {
        let clock = TokioClock::new();
        let started = tokio::time::Instant::now();

        clock
            .wait(Some(MonotonicTime::from_elapsed(Duration::MAX)))
            .await;
        assert_eq!(started.elapsed(), MAX_DELAY);
    }

    // catches a longest delay counted from the clock's start rather than from now, which would cut
    // short every wait on a clock older than that
    #[tokio::test(start_paused = true)]
    async fn a_clock_older_than_the_longest_delay_still_waits_until_a_deadline() {
        let clock = TokioClock::new();
        tokio::time::advance(MAX_DELAY.saturating_mul(2)).await;
        let deadline = MonotonicTime::from_elapsed(
            clock.now().elapsed().saturating_add(Duration::from_secs(5)),
        );

        clock.wait(Some(deadline)).await;
        assert_eq!(clock.now(), deadline);
    }
}
