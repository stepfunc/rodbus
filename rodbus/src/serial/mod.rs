// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use tokio_serial::SerialStream;
pub use tokio_serial::{DataBits, FlowControl, Parity, StopBits};

use crate::common::phys::PhysLayer;

pub(crate) mod client;
pub(crate) mod crc;
pub(crate) mod frame;
pub(crate) mod server;
pub(crate) mod timing;

/// Serial port settings
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct SerialSettings {
    /// Baud rate of the port, in bits per second
    ///
    /// The RTU timing comes from it: frames are sent at least 3.5 character times apart (1.75 ms
    /// above 19200 baud), and a partial frame is dropped after the longer of that gap and 50 ms of
    /// silence.
    pub baud_rate: u32,
    /// Number of data bits
    pub data_bits: DataBits,
    /// Types of flow control
    pub flow_control: FlowControl,
    /// Number of stop bits
    pub stop_bits: StopBits,
    /// Parity setting
    pub parity: Parity,
}

impl SerialSettings {
    pub(crate) fn apply(
        &self,
        builder: tokio_serial::SerialPortBuilder,
    ) -> tokio_serial::SerialPortBuilder {
        builder
            .baud_rate(self.baud_rate)
            .data_bits(self.data_bits)
            .flow_control(self.flow_control)
            .stop_bits(self.stop_bits)
            .parity(self.parity)
    }
}

// MODBUS over Serial Line Specification and Implementation Guide V1.02 2.5.1 makes even parity
// the default and requires two stop bits without parity
/// 9600 baud, 8 data bits, no parity, one stop bit and no flow control
///
/// The Modbus serial line specification makes even parity the default, and calls for two stop
/// bits when no parity is used. Set [`SerialSettings::parity`] or [`SerialSettings::stop_bits`]
/// explicitly where devices on the line expect that format.
impl Default for SerialSettings {
    fn default() -> Self {
        Self {
            baud_rate: 9600,
            data_bits: DataBits::Eight,
            flow_control: FlowControl::None,
            stop_bits: StopBits::One,
            parity: Parity::None,
        }
    }
}

/// Open the port at `path` with `settings`, keeping the baud rate it was configured with
pub(crate) fn open(path: &str, settings: SerialSettings) -> tokio_serial::Result<OpenPort> {
    let builder = settings.apply(tokio_serial::new(path, settings.baud_rate));
    let stream = SerialStream::open(&builder)?;
    Ok(OpenPort::Serial(stream, settings.baud_rate))
}

/// A port that just opened, made into a [`PhysLayer`] only once the task starts running it
pub(crate) enum OpenPort {
    /// a serial port and the baud rate it was configured with
    Serial(tokio_serial::SerialStream, u32),
    /// a port that is already a layer, such as an in-memory pipe
    #[cfg(test)]
    Phys(PhysLayer),
}

impl OpenPort {
    pub(crate) fn into_phys(self) -> PhysLayer {
        match self {
            Self::Serial(stream, baud_rate) => PhysLayer::new_serial(stream, baud_rate),
            #[cfg(test)]
            Self::Phys(phys) => phys,
        }
    }
}

/// Test support shared by the serial client, the serial server and the RTU framing
#[cfg(test)]
pub(crate) mod test_util {
    use std::time::Duration;

    use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

    use crate::RetryStrategy;

    /// `frame` followed by its CRC-16/MODBUS, low byte first, as an RTU frame ends
    ///
    /// This builds its CRC with the crc crate rather than the one the RTU framing uses, so tests
    /// don't check the framing against itself.
    pub(crate) fn with_crc(frame: &[u8]) -> Vec<u8> {
        let crc = crc::Crc::<u16>::new(&crc::CRC_16_MODBUS).checksum(frame);
        frame.iter().copied().chain(crc.to_le_bytes()).collect()
    }

    /// An RTU frame carrying `pdu` to or from `unit`
    pub(crate) fn rtu(unit: u8, pdu: &[u8]) -> Vec<u8> {
        with_crc(&[&[unit], pdu].concat())
    }

    /// How late tokio may wake a timer: it rounds deadlines up to the next millisecond
    pub(crate) const TIMER_RESOLUTION: Duration = Duration::from_millis(1);

    /// t3.5 at 9600 baud, in whole nanoseconds
    pub(crate) const T3_5_AT_9600: Duration = Duration::from_nanos(4_010_415);

    /// One character time at 9600 baud, in whole nanoseconds
    pub(crate) const CHAR_TIME_AT_9600: Duration = Duration::from_nanos(1_145_833);

    /// t3.5 at 1200 baud, in whole nanoseconds
    pub(crate) const T3_5_AT_1200: Duration = Duration::from_nanos(32_083_331);

    /// Check that `elapsed` is `expected`, to the timer's resolution
    pub(crate) fn assert_waited(elapsed: Duration, expected: Duration) {
        assert!(elapsed >= expected, "{elapsed:?} < {expected:?}");
        assert!(
            elapsed <= expected.checked_add(TIMER_RESOLUTION).unwrap(),
            "{elapsed:?} > {expected:?} + {TIMER_RESOLUTION:?}"
        );
    }

    /// A path that can't be opened, so every attempt to open the port fails
    pub(crate) const UNOPENABLE: &str = "/dev/rodbus-does-not-exist";

    /// The delay [`RecordingRetry`] returns for every retry
    pub(crate) const DELAY: Duration = Duration::from_secs(1);

    /// A call a task made on its [`RetryStrategy`]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum RetryCall {
        Reset,
        AfterFailedConnect,
        AfterDisconnect,
    }

    /// Records each call and always returns [`DELAY`]
    pub(crate) struct RecordingRetry {
        calls: UnboundedSender<RetryCall>,
    }

    impl RecordingRetry {
        /// A strategy that records the calls a task makes on it, and those calls
        pub(crate) fn boxed() -> (Box<dyn RetryStrategy>, UnboundedReceiver<RetryCall>) {
            let (calls, retry) = tokio::sync::mpsc::unbounded_channel();
            (Box::new(Self { calls }), retry)
        }

        fn record(&mut self, call: RetryCall) {
            self.calls.send(call).ok();
        }
    }

    impl RetryStrategy for RecordingRetry {
        fn reset(&mut self) {
            self.record(RetryCall::Reset);
        }

        fn after_failed_connect(&mut self) -> Duration {
            self.record(RetryCall::AfterFailedConnect);
            DELAY
        }

        fn after_disconnect(&mut self) -> Duration {
            self.record(RetryCall::AfterDisconnect);
            DELAY
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A pseudo-terminal's other end is a real port that `open` can reach by its path
    #[tokio::test]
    async fn open_keeps_the_configured_baud_rate() {
        use tokio_serial::SerialPort;

        let (_peer, port) = SerialStream::pair().unwrap();
        let path = port.name().unwrap();
        let settings = SerialSettings {
            baud_rate: 19200,
            ..SerialSettings::default()
        };

        let opened = open(&path, settings).unwrap();

        assert!(matches!(opened, OpenPort::Serial(_, 19200)));
    }
}
