// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! What stands in for serial ports in a library built without them: nothing with one can be created

use rodbus::client::{Channel, ClientTask};

use crate::ffi::{self, ParamError};
use crate::RtuClientSettings;

#[derive(Clone)]
pub(crate) struct SerialSettings(!);

pub(crate) fn serial_settings(
    _settings: ffi::SerialPortSettings,
) -> Result<SerialSettings, ParamError> {
    Err(ParamError::NoSupport)
}

/// Never called, since there are no settings
pub(crate) fn rtu_client(
    settings: RtuClientSettings,
    _listener: ffi::PortStateListener,
) -> (Channel, ClientTask) {
    settings.serial_settings.0
}
