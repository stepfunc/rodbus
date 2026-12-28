// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::ffi::CStr;
use std::num::NonZeroUsize;
use std::time::Duration;

use rodbus::client::{
    Channel, ClientState, ClientTask, Endpoint, FfiChannel, FfiChannelError, Listener,
    RequestParam, TcpClient, WriteMultiple,
};
use rodbus::{AddressRange, ChannelLoggingMode, DecodeLevel, Period, UnitId};

use crate::ffi::{self, ParamError};
use crate::slot::Config;
use crate::{
    Runtime, RuntimeHandle, SerialSettings, TlsClientConfig, rtu_client, runtime_handle,
    serial_settings, with_tls,
};

pub type TcpClientConfig = Config<TcpClientSettings>;
pub type RtuClientConfig = Config<RtuClientSettings>;

/// What a [`TcpClientConfig`] holds, where an option that isn't set keeps the default of [`TcpClient`]
#[derive(Clone)]
pub struct TcpClientSettings {
    endpoint: Endpoint,
    max_queued_requests: Option<NonZeroUsize>,
    retry_strategy: Option<ffi::RetryStrategy>,
    decode_level: Option<DecodeLevel>,
    connect_timeout: Option<Period>,
    no_delay: Option<bool>,
    max_response_timeouts: Option<NonZeroUsize>,
    channel_logging: Option<ChannelLoggingMode>,
}

impl TcpClientSettings {
    fn new(endpoint: Endpoint) -> Self {
        Self {
            endpoint,
            max_queued_requests: None,
            retry_strategy: None,
            decode_level: None,
            connect_timeout: None,
            no_delay: None,
            max_response_timeouts: None,
            channel_logging: None,
        }
    }

    fn client(self) -> TcpClient {
        let client = TcpClient::new(self.endpoint);
        let client = set(
            client,
            self.max_queued_requests,
            TcpClient::max_queued_requests,
        );
        let client = set(
            client,
            self.retry_strategy.map(Into::into),
            TcpClient::retry,
        );
        let client = set(client, self.decode_level, TcpClient::decode_level);
        let client = set(client, self.connect_timeout, TcpClient::connect_timeout);
        let client = set(client, self.no_delay, TcpClient::no_delay);
        let client = set(
            client,
            self.max_response_timeouts,
            TcpClient::max_response_timeouts,
        );
        set(client, self.channel_logging, TcpClient::channel_logging)
    }
}

/// What an [`RtuClientConfig`] holds, where an option that isn't set keeps the default of
/// `RtuClient`
///
/// There is none in a library built without serial support, since the serial settings have no values.
#[derive(Clone)]
pub struct RtuClientSettings {
    #[cfg_attr(
        not(feature = "serial"),
        expect(dead_code, reason = "only the serial library opens the port")
    )]
    pub(crate) path: String,
    pub(crate) serial_settings: SerialSettings,
    pub(crate) max_queued_requests: Option<NonZeroUsize>,
    pub(crate) retry_strategy: Option<ffi::RetryStrategy>,
    pub(crate) decode_level: Option<DecodeLevel>,
}

impl RtuClientSettings {
    fn new(path: String, serial_settings: SerialSettings) -> Self {
        Self {
            path,
            serial_settings,
            max_queued_requests: None,
            retry_strategy: None,
            decode_level: None,
        }
    }
}

/// Set an option of a client or a server with `setter`, if the application set it
pub(crate) fn set<B, T, F: FnOnce(B, T) -> B>(builder: B, value: Option<T>, setter: F) -> B {
    match value {
        Some(value) => setter(builder, value),
        None => builder,
    }
}

/// A count that must be at least one, where zero is treated as one
pub(crate) fn at_least_one(count: u16) -> NonZeroUsize {
    NonZeroUsize::new(count.into()).unwrap_or(NonZeroUsize::MIN)
}

pub(crate) unsafe fn tcp_client_config_create(
    host: &CStr,
    port: u16,
) -> Result<*mut TcpClientConfig, ParamError> {
    let endpoint = Endpoint::new(host.to_str()?, port)?;
    Ok(Config::create(TcpClientSettings::new(endpoint)))
}

pub(crate) unsafe fn tcp_client_config_destroy(config: *mut TcpClientConfig) {
    unsafe { Config::destroy(config) }
}

pub(crate) unsafe fn tcp_client_config_set_max_queued_requests(
    config: *mut TcpClientConfig,
    max: u16,
) {
    unsafe { Config::update(config, |x| x.max_queued_requests = Some(at_least_one(max))) }
}

pub(crate) unsafe fn tcp_client_config_set_retry_strategy(
    config: *mut TcpClientConfig,
    strategy: ffi::RetryStrategy,
) {
    unsafe { Config::update(config, |x| x.retry_strategy = Some(strategy)) }
}

pub(crate) unsafe fn tcp_client_config_set_decode_level(
    config: *mut TcpClientConfig,
    level: ffi::DecodeLevel,
) {
    unsafe { Config::update(config, |x| x.decode_level = Some(level.into())) }
}

pub(crate) unsafe fn tcp_client_config_set_connect_timeout(
    config: *mut TcpClientConfig,
    timeout: Duration,
) {
    let timeout = (!timeout.is_zero()).then(|| Period::saturating(timeout));
    unsafe { Config::update(config, |x| x.connect_timeout = timeout) }
}

pub(crate) unsafe fn tcp_client_config_set_no_delay(config: *mut TcpClientConfig, value: bool) {
    unsafe { Config::update(config, |x| x.no_delay = Some(value)) }
}

pub(crate) unsafe fn tcp_client_config_set_max_response_timeouts(
    config: *mut TcpClientConfig,
    max: u16,
) {
    unsafe {
        Config::update(config, |x| {
            x.max_response_timeouts = NonZeroUsize::new(max.into())
        })
    }
}

pub(crate) unsafe fn tcp_client_config_set_channel_logging(
    config: *mut TcpClientConfig,
    mode: ffi::ChannelLoggingMode,
) {
    unsafe { Config::update(config, |x| x.channel_logging = Some(mode.into())) }
}

pub(crate) unsafe fn rtu_client_config_create(
    path: &CStr,
    settings: ffi::SerialSettings,
) -> Result<*mut RtuClientConfig, ParamError> {
    let settings = serial_settings(settings)?;
    let path = path.to_str()?.to_owned();
    Ok(Config::create(RtuClientSettings::new(path, settings)))
}

pub(crate) unsafe fn rtu_client_config_destroy(config: *mut RtuClientConfig) {
    unsafe { Config::destroy(config) }
}

pub(crate) unsafe fn rtu_client_config_set_max_queued_requests(
    config: *mut RtuClientConfig,
    max: u16,
) {
    unsafe { Config::update(config, |x| x.max_queued_requests = Some(at_least_one(max))) }
}

pub(crate) unsafe fn rtu_client_config_set_retry_strategy(
    config: *mut RtuClientConfig,
    strategy: ffi::RetryStrategy,
) {
    unsafe { Config::update(config, |x| x.retry_strategy = Some(strategy)) }
}

pub(crate) unsafe fn rtu_client_config_set_decode_level(
    config: *mut RtuClientConfig,
    level: ffi::DecodeLevel,
) {
    unsafe { Config::update(config, |x| x.decode_level = Some(level.into())) }
}

pub(crate) unsafe fn tls_client_config_destroy(config: *mut TlsClientConfig) {
    unsafe { Config::destroy(config) }
}

pub struct Client {
    inner: FfiChannel,
}

impl Drop for Client {
    fn drop(&mut self) {
        // destroying the binding object shuts the client down, as its documentation says
        self.inner.shutdown();
    }
}

/// Spawn the task of a client and wrap its channel
fn spawn_client(
    runtime: &RuntimeHandle,
    (channel, task): (Channel, ClientTask),
) -> Result<*mut Client, ParamError> {
    runtime.spawn(task.run())?;

    Ok(Box::into_raw(Box::new(Client {
        inner: FfiChannel::new(channel),
    })))
}

pub(crate) unsafe fn client_create_tcp(
    runtime: *mut Runtime,
    config: *mut TcpClientConfig,
    listener: ffi::ClientStateListener,
) -> Result<*mut Client, ParamError> {
    let runtime = unsafe { runtime_handle(runtime) }?;
    let client = unsafe { Config::copy(config) }?.client();
    spawn_client(&runtime, client.listener(listener).task())
}

pub(crate) unsafe fn client_create_tls(
    runtime: *mut Runtime,
    config: *mut TcpClientConfig,
    tls_config: *mut TlsClientConfig,
    listener: ffi::ClientStateListener,
) -> Result<*mut Client, ParamError> {
    let runtime = unsafe { runtime_handle(runtime) }?;
    let client = unsafe { Config::copy(config) }?.client();
    let client = with_tls(client, unsafe { Config::copy(tls_config) }?);
    spawn_client(&runtime, client.listener(listener).task())
}

pub(crate) unsafe fn client_create_rtu(
    runtime: *mut Runtime,
    config: *mut RtuClientConfig,
    listener: ffi::PortStateListener,
) -> Result<*mut Client, ParamError> {
    let runtime = unsafe { runtime_handle(runtime) }?;
    spawn_client(
        &runtime,
        rtu_client(unsafe { Config::copy(config) }?, listener),
    )
}

pub(crate) unsafe fn client_destroy(client: *mut Client) {
    if !client.is_null() {
        drop(unsafe { Box::from_raw(client) });
    };
}

pub(crate) unsafe fn client_shutdown(client: *mut Client) {
    if let Some(client) = unsafe { client.as_ref() } {
        client.inner.shutdown();
    }
}

pub(crate) unsafe fn client_read_coils(
    client: *mut Client,
    param: ffi::RequestParam,
    range: ffi::AddressRange,
    callback: ffi::BitReadCallback,
) -> Result<(), ParamError> {
    let client = unsafe { client.as_ref() }.ok_or(ParamError::NullParameter)?;
    let range = AddressRange::try_new(range.start, range.count)?;
    client
        .inner
        .read_coils(param.into(), range, |res| callback.complete(res))?;
    Ok(())
}

pub(crate) unsafe fn client_read_discrete_inputs(
    client: *mut Client,
    param: ffi::RequestParam,
    range: ffi::AddressRange,
    callback: ffi::BitReadCallback,
) -> Result<(), ParamError> {
    let client = unsafe { client.as_ref() }.ok_or(ParamError::NullParameter)?;
    let range = AddressRange::try_new(range.start, range.count)?;
    client
        .inner
        .read_discrete_inputs(param.into(), range, |res| callback.complete(res))?;
    Ok(())
}

pub(crate) unsafe fn client_read_holding_registers(
    client: *mut Client,
    param: ffi::RequestParam,
    range: ffi::AddressRange,
    callback: ffi::RegisterReadCallback,
) -> Result<(), ParamError> {
    let client = unsafe { client.as_ref() }.ok_or(ParamError::NullParameter)?;
    let range = AddressRange::try_new(range.start, range.count)?;
    client
        .inner
        .read_holding_registers(param.into(), range, |res| callback.complete(res))?;
    Ok(())
}

pub(crate) unsafe fn client_read_input_registers(
    client: *mut Client,
    param: ffi::RequestParam,
    range: ffi::AddressRange,
    callback: ffi::RegisterReadCallback,
) -> Result<(), ParamError> {
    let client = unsafe { client.as_ref() }.ok_or(ParamError::NullParameter)?;
    let range = AddressRange::try_new(range.start, range.count)?;
    client
        .inner
        .read_input_registers(param.into(), range, |res| callback.complete(res))?;
    Ok(())
}

pub(crate) unsafe fn client_write_single_coil(
    client: *mut Client,
    param: ffi::RequestParam,
    bit: ffi::BitValue,
    callback: ffi::WriteCallback,
) -> Result<(), ParamError> {
    let client = unsafe { client.as_ref() }.ok_or(ParamError::NullParameter)?;
    client
        .inner
        .write_single_coil(param.into(), bit.into(), |res| callback.complete(res))?;
    Ok(())
}

pub(crate) unsafe fn client_write_single_register(
    client: *mut Client,
    param: ffi::RequestParam,
    register: ffi::RegisterValue,
    callback: ffi::WriteCallback,
) -> Result<(), ParamError> {
    let client = unsafe { client.as_ref() }.ok_or(ParamError::NullParameter)?;
    client
        .inner
        .write_single_register(param.into(), register.into(), |res| callback.complete(res))?;
    Ok(())
}

pub(crate) unsafe fn client_write_multiple_coils(
    client: *mut Client,
    param: ffi::RequestParam,
    start: u16,
    items: *mut crate::BitList,
    callback: ffi::WriteCallback,
) -> Result<(), ParamError> {
    let client = unsafe { client.as_ref() }.ok_or(ParamError::NullParameter)?;
    let items = unsafe { items.as_ref() }.ok_or(ParamError::NullParameter)?;
    let args = WriteMultiple::try_new(start, items.inner.clone())?;
    client
        .inner
        .write_multiple_coils(param.into(), args, |res| callback.complete(res))?;
    Ok(())
}

pub(crate) unsafe fn client_write_multiple_registers(
    client: *mut Client,
    param: ffi::RequestParam,
    start: u16,
    items: *mut crate::RegisterList,
    callback: ffi::WriteCallback,
) -> Result<(), ParamError> {
    let client = unsafe { client.as_ref() }.ok_or(ParamError::NullParameter)?;
    let items = unsafe { items.as_ref() }.ok_or(ParamError::NullParameter)?;
    let args = WriteMultiple::try_new(start, items.inner.clone())?;
    client
        .inner
        .write_multiple_registers(param.into(), args, |res| callback.complete(res))?;
    Ok(())
}

pub(crate) unsafe fn client_enable(client: *mut Client) {
    if let Some(client) = unsafe { client.as_ref() } {
        client.inner.enable();
    }
}

pub(crate) unsafe fn client_disable(client: *mut Client) {
    if let Some(client) = unsafe { client.as_ref() } {
        client.inner.disable();
    }
}

pub(crate) unsafe fn client_set_decode_level(client: *mut Client, level: ffi::DecodeLevel) {
    if let Some(client) = unsafe { client.as_ref() } {
        client.inner.set_decode_level(level.into());
    }
}

impl From<ffi::ChannelLoggingMode> for ChannelLoggingMode {
    fn from(mode: ffi::ChannelLoggingMode) -> Self {
        match mode {
            ffi::ChannelLoggingMode::Verbose => Self::Verbose,
            ffi::ChannelLoggingMode::StateChanges => Self::StateChanges,
        }
    }
}

impl From<ClientState> for ffi::ClientState {
    fn from(x: ClientState) -> Self {
        match x {
            ClientState::Disabled => ffi::ClientState::Disabled,
            ClientState::Connecting => ffi::ClientState::Connecting,
            ClientState::Connected => ffi::ClientState::Connected,
            ClientState::WaitAfterFailedConnect(_) => ffi::ClientState::WaitAfterFailedConnect,
            ClientState::WaitAfterDisconnect(_) => ffi::ClientState::WaitAfterDisconnect,
            ClientState::Shutdown => ffi::ClientState::Shutdown,
        }
    }
}

impl Listener<ClientState> for ffi::ClientStateListener {
    async fn update(&mut self, value: ClientState) {
        self.on_change(value.into());
    }
}

impl From<FfiChannelError> for ParamError {
    fn from(err: FfiChannelError) -> Self {
        match err {
            FfiChannelError::ChannelFull => ParamError::TooManyRequests,
            FfiChannelError::ChannelClosed => ParamError::Shutdown,
            FfiChannelError::BadRange(err) => err.into(),
        }
    }
}

impl From<ffi::RequestParam> for RequestParam {
    fn from(value: ffi::RequestParam) -> Self {
        Self::new(
            UnitId::new(value.unit_id),
            Period::saturating(value.timeout()),
        )
    }
}
