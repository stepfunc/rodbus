// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use core::time::Duration;

/// A length of time of at least [`Period::MIN`], such as a response timeout or a retry delay
///
/// Every constructor raises a shorter value to [`Period::MIN`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Period(Duration);

impl Period {
    /// The shortest period, 1 millisecond, which shorter ones are raised to
    pub const MIN: Duration = Duration::from_millis(1);

    /// Construct from a duration, raising it to [`Period::MIN`] if it is shorter
    pub const fn saturating(value: Duration) -> Self {
        // Duration's comparison operators are not const; as_nanos() is lossless (u128).
        if value.as_nanos() < Self::MIN.as_nanos() {
            return Self(Self::MIN);
        }
        Self(value)
    }

    /// Construct from a count of seconds, raising zero to [`Period::MIN`]
    pub const fn from_secs(secs: u64) -> Self {
        Self::saturating(Duration::from_secs(secs))
    }

    /// Construct from a count of milliseconds, raising zero to [`Period::MIN`]
    pub const fn from_millis(millis: u64) -> Self {
        Self::saturating(Duration::from_millis(millis))
    }
}

impl From<Period> for Duration {
    fn from(value: Period) -> Self {
        value.0
    }
}

impl core::fmt::Display for Period {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        write!(f, "{:?}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saturating(value: Duration) -> Duration {
        Period::saturating(value).into()
    }

    fn from_millis(value: u64) -> Duration {
        Period::from_millis(value).into()
    }

    fn from_secs(value: u64) -> Duration {
        Period::from_secs(value).into()
    }

    // catches another minimum, a value below it that's kept (zero or 999,999 ns), a longer one rounded to
    // the millisecond, and a long one that's capped
    #[test]
    fn saturating_only_raises_values_below_the_minimum() {
        let millisecond = Duration::from_nanos(1_000_000);
        assert_eq!(saturating(Duration::ZERO), millisecond);
        assert_eq!(saturating(Duration::from_nanos(999_999)), millisecond);
        assert_eq!(saturating(millisecond), millisecond);
        assert_eq!(
            saturating(Duration::from_nanos(1_000_001)),
            Duration::from_nanos(1_000_001)
        );
        assert_eq!(saturating(Duration::MAX), Duration::MAX);
    }

    // catches zero that's kept, a count taken as another unit, and a long value that's capped
    #[test]
    fn from_millis_only_raises_zero() {
        assert_eq!(from_millis(0), Period::MIN);
        assert_eq!(from_millis(7300), Duration::from_nanos(7_300_000_000));
        assert_eq!(from_millis(u64::MAX), Duration::from_millis(u64::MAX));
    }

    // catches zero that's kept, a count taken as another unit, and a long value that's capped
    #[test]
    fn from_secs_only_raises_zero() {
        assert_eq!(from_secs(0), Period::MIN);
        assert_eq!(from_secs(1), Duration::from_nanos(1_000_000_000));
        assert_eq!(from_secs(u64::MAX), Duration::from_secs(u64::MAX));
    }
}
