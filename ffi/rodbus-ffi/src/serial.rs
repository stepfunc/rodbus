// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! Serial ports

pub(crate) use rodbus::SerialSettings;

use rodbus::client::{Channel, ClientTask, Listener, PortState, RtuClient};
use rodbus::server::{RtuServer, ServerHandle, ServerHandlerMap, ServerTask};
use rodbus::{DataBits, FlowControl, Parity, StopBits};

use crate::ffi::{self, ParamError};
use crate::{set, DeviceState, RtuClientSettings, RtuServerSettings};

pub(crate) fn serial_settings(
    settings: ffi::SerialPortSettings,
) -> Result<SerialSettings, ParamError> {
    Ok(settings.into())
}

pub(crate) fn rtu_client(
    settings: RtuClientSettings,
    listener: ffi::PortStateListener,
) -> (Channel, ClientTask) {
    let client = RtuClient::new(settings.path, settings.serial_settings);
    let client = set(
        client,
        settings.max_queued_requests,
        RtuClient::max_queued_requests,
    );
    let client = set(
        client,
        settings.retry_strategy.map(Into::into),
        RtuClient::retry,
    );
    let client = set(client, settings.decode_level, RtuClient::decode_level);
    client.listener(listener).task()
}

pub(crate) fn rtu_server(
    settings: RtuServerSettings,
    devices: ServerHandlerMap<DeviceState>,
) -> (ServerHandle, ServerTask<DeviceState>) {
    let server = RtuServer::new(settings.path, settings.serial_settings);
    let server = set(
        server,
        settings.retry_strategy.map(Into::into),
        RtuServer::retry,
    );
    let server = set(server, settings.decode_level, RtuServer::decode_level);
    server.task(devices)
}

impl From<ffi::SerialPortSettings> for SerialSettings {
    fn from(from: ffi::SerialPortSettings) -> Self {
        Self::default()
            .baud_rate(from.baud_rate())
            .data_bits(match from.data_bits() {
                ffi::DataBits::Five => DataBits::Five,
                ffi::DataBits::Six => DataBits::Six,
                ffi::DataBits::Seven => DataBits::Seven,
                ffi::DataBits::Eight => DataBits::Eight,
            })
            .flow_control(match from.flow_control() {
                ffi::FlowControl::None => FlowControl::None,
                ffi::FlowControl::Software => FlowControl::Software,
                ffi::FlowControl::Hardware => FlowControl::Hardware,
            })
            .parity(match from.parity() {
                ffi::Parity::None => Parity::None,
                ffi::Parity::Odd => Parity::Odd,
                ffi::Parity::Even => Parity::Even,
            })
            .stop_bits(match from.stop_bits() {
                ffi::StopBits::One => StopBits::One,
                ffi::StopBits::Two => StopBits::Two,
            })
    }
}

impl From<PortState> for ffi::PortState {
    fn from(x: PortState) -> Self {
        match x {
            PortState::Disabled => ffi::PortState::Disabled,
            PortState::Wait(_) => ffi::PortState::Wait,
            PortState::Open => ffi::PortState::Open,
            PortState::Shutdown => ffi::PortState::Shutdown,
        }
    }
}

impl Listener<PortState> for ffi::PortStateListener {
    async fn update(&mut self, value: PortState) {
        self.on_change(value.into());
    }
}
