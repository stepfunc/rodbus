// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::time::Duration;

use crate::Period;

/// Trait that controls how the channel retries failed connect (TCP/TLS) or open (serial) attempts
///
/// Implement it for delays that [`doubling_retry_strategy`] doesn't give, such as random ones, so
/// that many clients don't reconnect at once.
pub trait RetryStrategy: Send {
    /// Reset internal state. Called when a connection is successful or a port is opened
    fn reset(&mut self);
    /// Return the next delay before making another connection/open attempt
    fn after_failed_connect(&mut self) -> Period;
    /// Return the delay to wait after a disconnect before attempting to reconnect/open
    fn after_disconnect(&mut self) -> Period;
}

/// Return the default [`RetryStrategy`], a [`doubling_retry_strategy`] from 1 to 10 seconds
///
/// It waits 1 second after a disconnect or a first failure, and doubles the wait after each
/// further failure, up to 10 seconds.
pub fn default_retry_strategy() -> Box<dyn RetryStrategy> {
    doubling_retry_strategy(Period::from_secs(1), Period::from_secs(10))
}

/// Return a [`RetryStrategy`] that doubles on failure up to a maximum value
///
/// If `min` is greater than `max`, the two are swapped.
pub fn doubling_retry_strategy(min: Period, max: Period) -> Box<dyn RetryStrategy> {
    Box::new(Doubling::new(min, max))
}

struct Doubling {
    min: Period,
    max: Period,
    current: Period,
}

impl Doubling {
    fn new(min: Period, max: Period) -> Self {
        let (min, max) = if Duration::from(min) <= Duration::from(max) {
            (min, max)
        } else {
            (max, min)
        };
        Doubling {
            min,
            max,
            current: min,
        }
    }
}

impl RetryStrategy for Doubling {
    fn reset(&mut self) {
        self.current = self.min;
    }

    fn after_failed_connect(&mut self) -> Period {
        let ret = self.current;
        let doubled = Duration::from(ret).saturating_mul(2);
        self.current = Period::saturating(doubled.min(self.max.into()));
        ret
    }

    fn after_disconnect(&mut self) -> Period {
        self.min
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delays_double_up_to_the_maximum_and_reset() {
        let mut retry = Doubling::new(Period::from_secs(1), Period::from_secs(5));
        let delays: Vec<_> = (0..5).map(|_| retry.after_failed_connect()).collect();
        assert_eq!(delays, [1, 2, 4, 5, 5].map(Period::from_secs));
        assert_eq!(retry.after_disconnect(), Period::from_secs(1));
        retry.reset();
        assert_eq!(retry.after_failed_connect(), Period::from_secs(1));
    }

    #[test]
    fn reversed_bounds_are_swapped() {
        // less than a second apart, so a comparison in whole seconds is caught
        let mut retry = Doubling::new(Period::from_millis(4), Period::from_millis(1));
        assert_eq!(retry.after_failed_connect(), Period::from_millis(1));
        assert_eq!(retry.after_failed_connect(), Period::from_millis(2));
        assert_eq!(retry.after_failed_connect(), Period::from_millis(4));
        assert_eq!(retry.after_failed_connect(), Period::from_millis(4));
        assert_eq!(retry.after_disconnect(), Period::from_millis(1));
    }

    #[test]
    fn doubling_stops_at_the_largest_duration() {
        let max = Period::saturating(Duration::MAX);
        let mut retry = Doubling::new(max, max);
        assert_eq!(retry.after_failed_connect(), max);
        assert_eq!(retry.after_failed_connect(), max);

        let half = Duration::MAX / 2;
        let mut retry = Doubling::new(Period::saturating(half), max);
        assert_eq!(retry.after_failed_connect(), Period::saturating(half));
        assert_eq!(retry.after_failed_connect(), Period::saturating(half * 2));
        assert_eq!(retry.after_failed_connect(), max);
    }

    // catches a doubling that skips the maximum when it overflows
    #[test]
    fn a_doubling_that_overflows_stops_at_the_maximum() {
        let max = Period::saturating(Duration::MAX - Duration::from_secs(1));
        let min = Period::saturating(Duration::MAX / 2 + Duration::from_secs(1));
        let mut retry = Doubling::new(min, max);
        assert_eq!(retry.after_failed_connect(), min);
        assert_eq!(retry.after_failed_connect(), max);
    }
}
