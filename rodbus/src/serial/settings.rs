// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use tokio_serial::{SerialPortBuilder, SerialStream};

/// How many data bits a character on the line has
///
/// Modbus RTU needs eight, since a frame carries whole bytes.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DataBits {
    /// Five data bits
    Five,
    /// Six data bits
    Six,
    /// Seven data bits
    Seven,
    /// Eight data bits
    Eight,
}

impl DataBits {
    fn to_port(self) -> tokio_serial::DataBits {
        match self {
            Self::Five => tokio_serial::DataBits::Five,
            Self::Six => tokio_serial::DataBits::Six,
            Self::Seven => tokio_serial::DataBits::Seven,
            Self::Eight => tokio_serial::DataBits::Eight,
        }
    }
}

/// How a device pauses the one sending to it
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum FlowControl {
    /// Nothing pauses the sender
    None,
    /// With XON and XOFF characters in the data
    Software,
    /// With the RTS and CTS lines
    Hardware,
}

impl FlowControl {
    fn to_port(self) -> tokio_serial::FlowControl {
        match self {
            Self::None => tokio_serial::FlowControl::None,
            Self::Software => tokio_serial::FlowControl::Software,
            Self::Hardware => tokio_serial::FlowControl::Hardware,
        }
    }
}

/// The parity bit that lets the receiver of a character detect an error in it
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Parity {
    /// Characters have no parity bit
    None,
    /// The bit makes the number of ones odd
    Odd,
    /// The bit makes the number of ones even
    Even,
}

impl Parity {
    fn to_port(self) -> tokio_serial::Parity {
        match self {
            Self::None => tokio_serial::Parity::None,
            Self::Odd => tokio_serial::Parity::Odd,
            Self::Even => tokio_serial::Parity::Even,
        }
    }
}

/// How many stop bits end a character
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum StopBits {
    /// One stop bit
    One,
    /// Two stop bits
    Two,
}

impl StopBits {
    fn to_port(self) -> tokio_serial::StopBits {
        match self {
            Self::One => tokio_serial::StopBits::One,
            Self::Two => tokio_serial::StopBits::Two,
        }
    }
}

/// Serial port settings
///
/// The default is 9600 baud, 8 data bits, no parity, one stop bit and no flow control. Each method
/// changes one setting:
///
/// ```
/// # use rodbus::{Parity, SerialSettings};
/// let settings = SerialSettings::default().baud_rate(19200).parity(Parity::Even);
/// ```
///
/// The Modbus serial line specification makes even parity the default, and calls for two stop bits
/// when no parity is used. Set [`parity`](Self::parity) or [`stop_bits`](Self::stop_bits) where
/// devices on the line expect that format.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct SerialSettings {
    pub(super) baud_rate: u32,
    data_bits: DataBits,
    flow_control: FlowControl,
    stop_bits: StopBits,
    parity: Parity,
}

impl SerialSettings {
    /// Set the baud rate of the port, in bits per second
    ///
    /// The RTU timing comes from it: frames are sent at least 3.5 character times apart (1.75 ms
    /// above 19200 baud), and a partial frame is dropped after the longer of that gap and 50 ms of
    /// silence.
    ///
    /// Note: defaults to 9600
    #[must_use]
    pub fn baud_rate(self, baud_rate: u32) -> Self {
        Self { baud_rate, ..self }
    }

    /// Set the number of data bits
    ///
    /// Note: defaults to [`DataBits::Eight`]
    #[must_use]
    pub fn data_bits(self, data_bits: DataBits) -> Self {
        Self { data_bits, ..self }
    }

    /// Set the flow control
    ///
    /// Note: defaults to [`FlowControl::None`]
    #[must_use]
    pub fn flow_control(self, flow_control: FlowControl) -> Self {
        Self {
            flow_control,
            ..self
        }
    }

    /// Set the number of stop bits
    ///
    /// Note: defaults to [`StopBits::One`]
    #[must_use]
    pub fn stop_bits(self, stop_bits: StopBits) -> Self {
        Self { stop_bits, ..self }
    }

    /// Set the parity
    ///
    /// Note: defaults to [`Parity::None`]
    #[must_use]
    pub fn parity(self, parity: Parity) -> Self {
        Self { parity, ..self }
    }

    fn builder(self, path: &str) -> SerialPortBuilder {
        tokio_serial::new(path, self.baud_rate)
            .data_bits(self.data_bits.to_port())
            .flow_control(self.flow_control.to_port())
            .stop_bits(self.stop_bits.to_port())
            .parity(self.parity.to_port())
    }
}

// MODBUS over Serial Line Specification and Implementation Guide V1.02 2.5.1 makes even parity
// the default and requires two stop bits without parity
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

/// Open the port at `path` with `settings`
pub(crate) fn open(path: &str, settings: SerialSettings) -> tokio_serial::Result<SerialStream> {
    SerialStream::open(&settings.builder(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    // catches a setter that sets another field or resets one, which one of the orders shows, and a
    // setting that isn't passed to the port
    #[test]
    fn the_port_is_configured_with_every_setting_in_whatever_order_they_are_set() {
        let mut setters: [fn(SerialSettings) -> SerialSettings; 5] = [
            |settings| settings.baud_rate(19200),
            |settings| settings.data_bits(DataBits::Seven),
            |settings| settings.flow_control(FlowControl::Hardware),
            |settings| settings.stop_bits(StopBits::Two),
            |settings| settings.parity(Parity::Even),
        ];
        let expected = tokio_serial::new("port", 19200)
            .data_bits(tokio_serial::DataBits::Seven)
            .flow_control(tokio_serial::FlowControl::Hardware)
            .stop_bits(tokio_serial::StopBits::Two)
            .parity(tokio_serial::Parity::Even);
        for _ in 0..2 {
            let settings = setters
                .iter()
                .fold(SerialSettings::default(), |settings, set| set(settings));
            assert_eq!(settings.builder("port"), expected);
            setters.reverse();
        }
    }

    // catches another default, and a value passed to the port as another
    #[test]
    fn the_port_is_configured_with_the_value_of_each_setting() {
        assert_eq!(
            SerialSettings::default().builder("port"),
            tokio_serial::new("port", 9600)
                .data_bits(tokio_serial::DataBits::Eight)
                .flow_control(tokio_serial::FlowControl::None)
                .stop_bits(tokio_serial::StopBits::One)
                .parity(tokio_serial::Parity::None)
        );
        assert_eq!(
            SerialSettings::default()
                .data_bits(DataBits::Five)
                .flow_control(FlowControl::Software)
                .parity(Parity::Odd)
                .builder("port"),
            tokio_serial::new("port", 9600)
                .data_bits(tokio_serial::DataBits::Five)
                .flow_control(tokio_serial::FlowControl::Software)
                .parity(tokio_serial::Parity::Odd)
        );
        assert_eq!(
            SerialSettings::default()
                .data_bits(DataBits::Six)
                .builder("port"),
            tokio_serial::new("port", 9600).data_bits(tokio_serial::DataBits::Six)
        );
    }

    /// A pseudo-terminal's other end is a real port that `open` can reach by its path
    #[cfg(unix)]
    #[tokio::test]
    async fn open_configures_the_port() {
        use tokio_serial::SerialPort;

        let (_peer, port) = SerialStream::pair().unwrap();
        let path = port.name().unwrap();

        let settings = SerialSettings::default()
            .baud_rate(19200)
            .stop_bits(StopBits::Two);

        let opened = open(&path, settings).unwrap();

        assert_eq!(opened.baud_rate().unwrap(), 19200);
        assert_eq!(opened.stop_bits().unwrap(), tokio_serial::StopBits::Two);
    }
}
