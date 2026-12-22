// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! Timing on a serial line: the silence between RTU frames

use core::time::Duration;

use crate::driver::MonotonicTime;

/// Keeps the frames sent on a serial port apart by at least t3.5 of silence on the line
///
/// MODBUS over Serial Line V1.02 2.5.1.1 separates RTU frames by a silent interval of at least
/// t3.5, whichever device sent them, so the silence is measured from the last byte on the line:
/// the last byte received, or the end of the last transmission. A write returns once the driver
/// has buffered the bytes, not once they are sent, so a transmission is assumed to end one
/// character time per byte after its write completed. What was on the line before the port opened
/// is unknown, so the first frame also waits until the line has been quiet for t3.5 since then,
/// as the initial state of Figure 14 in the same clause does.
pub(crate) struct InterFrameGap {
    /// t3.5, the minimum silence between two frames
    t3_5: Duration,
    /// how long one character takes to send
    char_time: Duration,
    /// when the line went, or is expected to go, quiet: at first, when the port opened
    quiet_from: MonotonicTime,
}

impl InterFrameGap {
    /// Timing for a port that `opened`
    pub(crate) fn new(baud_rate: u32, opened: MonotonicTime) -> Self {
        Self {
            t3_5: inter_frame_delay(baud_rate),
            char_time: character_time(baud_rate),
            quiet_from: opened,
        }
    }

    /// Record that `length` bytes were received at `now`
    pub(crate) fn after_read(&mut self, length: usize, now: MonotonicTime) {
        if length > 0 {
            self.line_busy_until(now);
        }
    }

    /// Record that a write of `length` bytes completed at `now`; returns when their transmission is
    /// expected to end
    pub(crate) fn after_write(&mut self, length: usize, now: MonotonicTime) -> MonotonicTime {
        let length = u32::try_from(length).unwrap_or(u32::MAX);
        // a frame takes at most seconds to send, so the sum is always representable
        let end = now
            .checked_add(self.char_time.saturating_mul(length))
            .unwrap_or(now);
        self.line_busy_until(end);
        end
    }

    /// When the next frame may start
    pub(crate) fn ready_at(&self) -> MonotonicTime {
        // t3.5 is at most a few character times, so the sum is always representable
        self.quiet_from
            .checked_add(self.t3_5)
            .unwrap_or(self.quiet_from)
    }

    /// The line stays busy until at least `time`; bytes received during a transmission, such as
    /// the echo of a two-wire bus, never shorten it
    fn line_busy_until(&mut self, time: MonotonicTime) {
        self.quiet_from = self.quiet_from.max(time);
    }
}

/// The shortest silence after which an RTU reader drops a partial frame
///
/// A host sees bytes when its driver delivers them, often in bursts with gaps well above t3.5
/// inside one frame, so a silence of t3.5 alone would drop frames that are still arriving.
pub(crate) const MIN_RTU_SILENCE: Duration = Duration::from_millis(50);

/// How long the line at `baud_rate` is silent before an RTU reader drops a partial frame: t3.5,
/// but never less than [`MIN_RTU_SILENCE`]
pub(crate) fn rtu_silence(baud_rate: u32) -> Duration {
    inter_frame_delay(baud_rate).max(MIN_RTU_SILENCE)
}

/// The delay used above [`MAX_TIMED_BAUD_RATE`], or for a baud rate of zero
const FIXED_INTER_FRAME_DELAY: Duration = Duration::from_micros(1750);

/// The character time for a baud rate of zero, the one for which
/// [`FIXED_INTER_FRAME_DELAY`] is 3.5 character times
const FIXED_CHARACTER_TIME: Duration = Duration::from_micros(500);

/// Above this baud rate t3.5 is fixed, as MODBUS over Serial Line V1.02 2.5.1.1 recommends
const MAX_TIMED_BAUD_RATE: u32 = 19200;

/// How long one character takes to send at `baud_rate`, or [`FIXED_CHARACTER_TIME`]
fn character_time(baud_rate: u32) -> Duration {
    // Modbus RTU uses 11-bit characters (1 start, 8 data, 1 parity or stop, 1 stop)
    const NUM_BITS_IN_CHAR: u64 = 11;

    Duration::from_secs(NUM_BITS_IN_CHAR)
        .checked_div(baud_rate)
        .unwrap_or(FIXED_CHARACTER_TIME)
}

/// t3.5, 3.5 character times at `baud_rate`, or [`FIXED_INTER_FRAME_DELAY`]
fn inter_frame_delay(baud_rate: u32) -> Duration {
    if baud_rate > MAX_TIMED_BAUD_RATE {
        return FIXED_INTER_FRAME_DELAY;
    }

    // multiply by 3.5
    character_time(baud_rate)
        .checked_mul(35)
        .and_then(|x| x.checked_div(10))
        .unwrap_or(FIXED_INTER_FRAME_DELAY)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::CHAR_TIME_AT_9600;

    #[test]
    fn the_inter_frame_delay_is_3_5_character_times_up_to_19200_baud() {
        assert_eq!(inter_frame_delay(300), Duration::from_nanos(128_333_331));
        assert_eq!(inter_frame_delay(9600), Duration::from_nanos(4_010_415));
        assert_eq!(inter_frame_delay(19200), Duration::from_nanos(2_005_206));
    }

    #[test]
    fn the_inter_frame_delay_is_fixed_above_19200_baud_and_for_a_baud_rate_of_zero() {
        for baud_rate in [19201, 115_200, u32::MAX, 0] {
            assert_eq!(inter_frame_delay(baud_rate), Duration::from_micros(1750));
        }
    }

    #[test]
    fn a_character_is_11_bit_times_at_any_baud_rate_and_500_us_for_a_baud_rate_of_zero() {
        assert_eq!(character_time(9600), CHAR_TIME_AT_9600);
        assert_eq!(character_time(115_200), Duration::from_nanos(95_486));
        assert_eq!(character_time(0), Duration::from_micros(500));
    }
}
