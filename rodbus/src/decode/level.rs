// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use rodbus_core::decode::{AppDecodeLevel, FrameDecodeLevel};

/// Controls the decoding of transmitted and received data at the application, frame, and physical layer
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub struct DecodeLevel {
    /// Controls decoding of the application layer (PDU)
    pub application: AppDecodeLevel,
    /// Controls decoding of frames (MBAP / Serial PDU)
    pub frame: FrameDecodeLevel,
    /// Controls the logging of physical layer read/write
    pub physical: PhysDecodeLevel,
}

/// Controls how data transmitted at the physical layer (TCP, serial, etc) is logged
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum PhysDecodeLevel {
    /// Log nothing
    #[default]
    Nothing,
    /// Log only the length of data that is sent and received
    Length,
    /// Log the length and the actual data that is sent and received
    Data,
}

impl DecodeLevel {
    /// construct a `DecodeLevel` with nothing enabled
    pub fn nothing() -> Self {
        Self::default()
    }

    /// construct a `DecodeLevel` from its fields
    pub fn new(pdu: AppDecodeLevel, adu: FrameDecodeLevel, physical: PhysDecodeLevel) -> Self {
        DecodeLevel {
            application: pdu,
            frame: adu,
            physical,
        }
    }

    /// Change the application decode level
    pub fn application(mut self, level: AppDecodeLevel) -> Self {
        self.application = level;
        self
    }

    /// Change the frame decode level
    pub fn frame(mut self, level: FrameDecodeLevel) -> Self {
        self.frame = level;
        self
    }

    /// Change the physical layer decode level
    pub fn physical(mut self, level: PhysDecodeLevel) -> Self {
        self.physical = level;
        self
    }

    /// What the session core logs, which leaves the physical layer to the I/O code
    pub(crate) fn core(self) -> rodbus_core::decode::DecodeLevel {
        rodbus_core::decode::DecodeLevel::new(self.application, self.frame)
    }
}

impl From<AppDecodeLevel> for DecodeLevel {
    fn from(pdu: AppDecodeLevel) -> Self {
        Self {
            application: pdu,
            frame: FrameDecodeLevel::Nothing,
            physical: PhysDecodeLevel::Nothing,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_setter_changes_only_its_own_level() {
        use AppDecodeLevel as App;
        use FrameDecodeLevel::{Header, Payload};
        use PhysDecodeLevel::{Data, Length};

        let level = DecodeLevel::new(App::Values, Payload, Data);
        assert_eq!(
            level.application(App::Header),
            DecodeLevel::new(App::Header, Payload, Data)
        );
        assert_eq!(
            level.frame(Header),
            DecodeLevel::new(App::Values, Header, Data)
        );
        assert_eq!(
            level.physical(Length),
            DecodeLevel::new(App::Values, Payload, Length)
        );
        assert_eq!(
            DecodeLevel::from(App::Header),
            DecodeLevel::new(
                App::Header,
                FrameDecodeLevel::Nothing,
                PhysDecodeLevel::Nothing
            )
        );
    }
}
