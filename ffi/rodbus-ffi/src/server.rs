// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::CStr;
use std::net::{IpAddr, SocketAddr};
use std::num::NonZeroUsize;
use std::sync::{Arc, Weak};

use rodbus::server::{
    BadIpv4Wildcard, IllegalAddressConversion, RequestHandler, ServerHandle, ServerHandlerMap,
    ServerHandlerType, ServerTask, TcpServer, WildcardIPv4,
};
use rodbus::{Bits, DecodeLevel, ExceptionCode, Indexed, Registers, UnitId};

use crate::ffi::{self, ParamError};
use crate::slot::{Config, Slot};
use crate::{
    at_least_one, rtu_server, runtime_handle, serial_settings, set, with_server_tls, Database,
    Runtime, RuntimeHandle, SerialSettings, TlsServerConfig,
};

pub type TcpServerConfig = Config<TcpServerSettings>;
pub type RtuServerConfig = Config<RtuServerSettings>;
pub type DeviceMap = Slot<Devices>;

/// What a [`TcpServerConfig`] holds, where an option that isn't set keeps the default of [`TcpServer`]
#[derive(Clone)]
pub struct TcpServerSettings {
    address: SocketAddr,
    /// a null filter is an error of the start, since it must not mean any address
    filter: Option<Result<rodbus::server::AddressFilter, ParamError>>,
    max_sessions: Option<NonZeroUsize>,
    max_handshakes: Option<NonZeroUsize>,
    decode_level: Option<DecodeLevel>,
}

impl TcpServerSettings {
    fn new(address: SocketAddr) -> Self {
        Self {
            address,
            filter: None,
            max_sessions: None,
            max_handshakes: None,
            decode_level: None,
        }
    }

    /// The server without its options for TLS
    fn server(self) -> Result<TcpServer, ParamError> {
        let server = TcpServer::new(self.address);
        let server = set(server, self.filter.transpose()?, TcpServer::filter);
        let server = set(server, self.max_sessions, TcpServer::max_sessions);
        Ok(set(server, self.decode_level, TcpServer::decode_level))
    }
}

/// What an [`RtuServerConfig`] holds, where an option that isn't set keeps the default of
/// `RtuServer`
///
/// There is none in a library built without serial support, since the serial settings have no values.
#[derive(Clone)]
pub struct RtuServerSettings {
    pub(crate) path: String,
    pub(crate) serial_settings: SerialSettings,
    pub(crate) retry_strategy: Option<ffi::RetryStrategy>,
    pub(crate) decode_level: Option<DecodeLevel>,
}

impl RtuServerSettings {
    fn new(path: String, serial_settings: SerialSettings) -> Self {
        Self {
            path,
            serial_settings,
            retry_strategy: None,
            decode_level: None,
        }
    }
}

pub(crate) unsafe fn tcp_server_config_create(
    address: &CStr,
    port: u16,
) -> Result<*mut TcpServerConfig, ParamError> {
    let address = address.to_str()?.parse::<IpAddr>()?;
    let address = SocketAddr::new(address, port);
    Ok(Config::create(TcpServerSettings::new(address)))
}

pub(crate) unsafe fn tcp_server_config_destroy(config: *mut TcpServerConfig) {
    unsafe { Config::destroy(config) }
}

pub(crate) unsafe fn tcp_server_config_set_filter(
    config: *mut TcpServerConfig,
    filter: *mut AddressFilter,
) {
    let filter = unsafe { filter.as_ref() }.ok_or(ParamError::NullParameter);
    unsafe { Config::update(config, |x| x.filter = Some(filter.map(Into::into))) }
}

pub(crate) unsafe fn tcp_server_config_set_max_sessions(config: *mut TcpServerConfig, max: u16) {
    unsafe { Config::update(config, |x| x.max_sessions = Some(at_least_one(max))) }
}

pub(crate) unsafe fn tcp_server_config_set_max_handshakes(config: *mut TcpServerConfig, max: u16) {
    unsafe { Config::update(config, |x| x.max_handshakes = Some(at_least_one(max))) }
}

pub(crate) unsafe fn tcp_server_config_set_decode_level(
    config: *mut TcpServerConfig,
    level: ffi::DecodeLevel,
) {
    unsafe { Config::update(config, |x| x.decode_level = Some(level.into())) }
}

pub(crate) unsafe fn rtu_server_config_create(
    path: &CStr,
    settings: ffi::SerialPortSettings,
) -> Result<*mut RtuServerConfig, ParamError> {
    let settings = serial_settings(settings)?;
    let path = path.to_str()?.to_owned();
    Ok(Config::create(RtuServerSettings::new(path, settings)))
}

pub(crate) unsafe fn rtu_server_config_destroy(config: *mut RtuServerConfig) {
    unsafe { Config::destroy(config) }
}

pub(crate) unsafe fn rtu_server_config_set_retry_strategy(
    config: *mut RtuServerConfig,
    strategy: ffi::RetryStrategy,
) {
    unsafe { Config::update(config, |x| x.retry_strategy = Some(strategy)) }
}

pub(crate) unsafe fn rtu_server_config_set_decode_level(
    config: *mut RtuServerConfig,
    level: ffi::DecodeLevel,
) {
    unsafe { Config::update(config, |x| x.decode_level = Some(level.into())) }
}

pub(crate) unsafe fn tls_server_config_destroy(config: *mut TlsServerConfig) {
    unsafe { Config::destroy(config) }
}

/// What the mutex of a device protects
pub struct DeviceState {
    database: Database,
    /// Held by the map, then by the server's task, so that a [`Device`] keeps only the database. In
    /// .NET and Java, a handler that native code holds is never collected, nor is what it refers to.
    write_handler: Weak<ffi::WriteHandler>,
}

impl DeviceState {
    /// Run the write handler, then `store` the request's values if it says so
    fn write<C, S>(&mut self, call: C, store: S) -> Result<(), ExceptionCode>
    where
        C: FnOnce(&ffi::WriteHandler, &mut Database) -> Option<ffi::WriteResult>,
        S: FnOnce(&mut Database) -> Result<(), ExceptionCode>,
    {
        let result = {
            // declared first, so it still covers the handler's destructor if this is the last reference
            let _access = DatabaseAccess::enter();
            // there is none only once the runtime has dropped the server's task
            let handler = self
                .write_handler
                .upgrade()
                .ok_or(ExceptionCode::ServerDeviceFailure)?;
            call(&handler, &mut self.database)
        };
        // a callback that isn't written means that the device doesn't support the request
        let result = result.ok_or(ExceptionCode::IllegalFunction)?;
        match result.outcome() {
            ffi::WriteOutcome::Store => store(&mut self.database),
            ffi::WriteOutcome::Handled => Ok(()),
            ffi::WriteOutcome::Exception => Err(result.exception_code()),
        }
    }
}

/// Store every value, or none of them if a point doesn't exist
fn store<T, I>(points: &mut HashMap<u16, T>, values: I) -> Result<(), ExceptionCode>
where
    I: Iterator<Item = Indexed<T>> + Clone,
{
    if !values.clone().all(|x| points.contains_key(&x.index)) {
        return Err(ExceptionCode::IllegalDataAddress);
    }
    for x in values {
        if let Some(point) = points.get_mut(&x.index) {
            *point = x.value;
        }
    }
    Ok(())
}

impl RequestHandler for DeviceState {
    fn read_coil(&self, address: u16) -> Result<bool, ExceptionCode> {
        self.database.coils.get(&address).to_result()
    }

    fn read_discrete_input(&self, address: u16) -> Result<bool, ExceptionCode> {
        self.database.discrete_input.get(&address).to_result()
    }

    fn read_holding_register(&self, address: u16) -> Result<u16, ExceptionCode> {
        self.database.holding_registers.get(&address).to_result()
    }

    fn read_input_register(&self, address: u16) -> Result<u16, ExceptionCode> {
        self.database.input_registers.get(&address).to_result()
    }

    fn write_single_coil(&mut self, value: Indexed<bool>) -> Result<(), ExceptionCode> {
        self.write(
            |handler, database| handler.write_single_coil(value.index, value.value, database),
            |database| store(&mut database.coils, std::iter::once(value)),
        )
    }

    fn write_single_register(&mut self, value: Indexed<u16>) -> Result<(), ExceptionCode> {
        self.write(
            |handler, database| handler.write_single_register(value.index, value.value, database),
            |database| store(&mut database.holding_registers, std::iter::once(value)),
        )
    }

    fn write_multiple_coils(&mut self, values: Bits) -> Result<(), ExceptionCode> {
        let mut iterator = crate::BitValueIterator::new(values.iter());
        self.write(
            |handler, database| {
                handler.write_multiple_coils(values.range().start(), &mut iterator, database)
            },
            |database| store(&mut database.coils, values.iter()),
        )
    }

    fn write_multiple_registers(&mut self, values: Registers) -> Result<(), ExceptionCode> {
        let mut iterator = crate::RegisterValueIterator::new(values.iter());
        self.write(
            |handler, database| {
                handler.write_multiple_registers(values.range().start(), &mut iterator, database)
            },
            |database| store(&mut database.holding_registers, values.iter()),
        )
    }
}

thread_local! {
    static ACCESSING_DATABASE: Cell<bool> = const { Cell::new(false) };
}

/// Marks this thread as running a write handler or a transaction, in which another transaction would
/// wait for a lock that this thread holds, or that a thread waiting for this one does
struct DatabaseAccess;

impl DatabaseAccess {
    /// `None` if the thread is marked already, which it then stays when this returns
    fn enter() -> Option<Self> {
        if ACCESSING_DATABASE.replace(true) {
            return None;
        }
        Some(Self)
    }
}

impl Drop for DatabaseAccess {
    fn drop(&mut self) {
        ACCESSING_DATABASE.set(false);
    }
}

/// What a [`DeviceMap`] holds until a server takes it
#[derive(Clone)]
pub struct Devices {
    map: ServerHandlerMap<DeviceState>,
    /// what keeps the write handlers alive
    handlers: Vec<Arc<ffi::WriteHandler>>,
}

impl Devices {
    fn new() -> Self {
        Self {
            map: ServerHandlerMap::new(),
            handlers: Vec::new(),
        }
    }

    fn add(
        &mut self,
        unit_id: UnitId,
        handler: &Arc<ffi::WriteHandler>,
    ) -> Result<Device, ParamError> {
        if self.map.get(unit_id).is_some() {
            return Err(ParamError::DuplicateUnitId);
        }
        let state = DeviceState {
            database: Database::new(),
            write_handler: Arc::downgrade(handler),
        }
        .wrap();
        self.map.add(unit_id, state.clone());
        self.handlers.push(handler.clone());
        Ok(Device { state })
    }
}

pub(crate) unsafe fn device_map_create() -> *mut DeviceMap {
    Slot::create(Devices::new())
}

pub(crate) unsafe fn device_map_destroy(map: *mut DeviceMap) {
    unsafe { Slot::destroy(map) }
}

pub(crate) unsafe fn device_map_add_device(
    map: *mut DeviceMap,
    unit_id: u8,
    handler: ffi::WriteHandler,
) -> Result<*mut Device, ParamError> {
    // a refused handler is destroyed when this returns, not while the map is borrowed
    let handler = Arc::new(handler);
    let device =
        unsafe { Slot::with(map, |devices| devices.add(UnitId::new(unit_id), &handler)) }??;
    Ok(Box::into_raw(Box::new(device)))
}

pub struct Device {
    state: ServerHandlerType<DeviceState>,
}

pub(crate) unsafe fn device_destroy(device: *mut Device) {
    if !device.is_null() {
        drop(unsafe { Box::from_raw(device) });
    }
}

pub(crate) unsafe fn device_transaction(
    device: *mut Device,
    transaction: ffi::DatabaseTransaction,
) -> Result<(), ParamError> {
    let device = unsafe { device.as_ref() }.ok_or(ParamError::NullParameter)?;
    let _access = DatabaseAccess::enter().ok_or(ParamError::NestedTransaction)?;
    let mut state = device.state.lock().unwrap();
    transaction.execute(&mut state.database);
    Ok(())
}

pub struct Server {
    inner: ServerHandle,
    /// zero for a serial port
    port: u16,
}

pub(crate) unsafe fn server_start_tcp(
    runtime: *mut Runtime,
    config: *mut TcpServerConfig,
    map: *mut DeviceMap,
) -> Result<*mut Server, ParamError> {
    let server = unsafe { Config::copy(config) }?.server()?;
    unsafe { start_tcp_server(runtime, server, map) }
}

pub(crate) unsafe fn server_start_tls(
    runtime: *mut Runtime,
    config: *mut TcpServerConfig,
    tls_config: *mut TlsServerConfig,
    map: *mut DeviceMap,
) -> Result<*mut Server, ParamError> {
    unsafe { start_tls_server(runtime, config, tls_config, map, None) }
}

pub(crate) unsafe fn server_start_tls_with_authorization(
    runtime: *mut Runtime,
    config: *mut TcpServerConfig,
    tls_config: *mut TlsServerConfig,
    map: *mut DeviceMap,
    handler: ffi::AuthorizationHandler,
) -> Result<*mut Server, ParamError> {
    unsafe { start_tls_server(runtime, config, tls_config, map, Some(handler)) }
}

pub(crate) unsafe fn server_start_rtu(
    runtime: *mut Runtime,
    config: *mut RtuServerConfig,
    map: *mut DeviceMap,
) -> Result<*mut Server, ParamError> {
    let runtime = unsafe { runtime_handle(runtime) }?;
    let settings = unsafe { Config::copy(config) }?;
    let devices = unsafe { Slot::with(map, |x| x.clone()) }?;
    let (handle, task) = rtu_server(settings, devices.map);
    let server = Server {
        inner: handle,
        port: 0,
    };
    unsafe { run(&runtime, server, task, devices.handlers, map) }
}

/// Start a server that authorizes each request if there is a `handler`, and none otherwise
unsafe fn start_tls_server(
    runtime: *mut Runtime,
    config: *mut TcpServerConfig,
    tls_config: *mut TlsServerConfig,
    map: *mut DeviceMap,
    handler: Option<ffi::AuthorizationHandler>,
) -> Result<*mut Server, ParamError> {
    let settings = unsafe { Config::copy(config) }?;
    let max_handshakes = settings.max_handshakes;
    let tls_config = unsafe { Config::copy(tls_config) }?;
    let server = with_server_tls(settings.server()?, max_handshakes, tls_config, handler);
    unsafe { start_tcp_server(runtime, server, map) }
}

/// Bind `server`, then start it with the devices of `map`
unsafe fn start_tcp_server(
    runtime: *mut Runtime,
    server: TcpServer,
    map: *mut DeviceMap,
) -> Result<*mut Server, ParamError> {
    let runtime = unsafe { runtime_handle(runtime) }?;
    let devices = unsafe { Slot::with(map, |x| x.clone()) }?;
    let (handle, task) = runtime
        .block_on(server.bind(devices.map))?
        .map_err(|_| ParamError::ServerBindError)?;
    let server = Server {
        port: handle.local_addr().port(),
        inner: handle.into(),
    };
    unsafe { run(&runtime, server, task, devices.handlers, map) }
}

/// Spawn the task of `server`, which keeps the write `handlers` alive until it ends, and use up `map`
unsafe fn run(
    runtime: &RuntimeHandle,
    server: Server,
    task: ServerTask<DeviceState>,
    handlers: Vec<Arc<ffi::WriteHandler>>,
    map: *mut DeviceMap,
) -> Result<*mut Server, ParamError> {
    runtime.spawn(async move {
        task.run().await;
        drop(handlers);
    })?;
    // last, so that a start that fails leaves the map as it was
    drop(unsafe { Slot::take(map) }?);
    Ok(Box::into_raw(Box::new(server)))
}

pub(crate) unsafe fn server_destroy(server: *mut Server) {
    if !server.is_null() {
        drop(unsafe { Box::from_raw(server) });
    }
}

pub(crate) unsafe fn server_shutdown(server: *mut Server) {
    if let Some(server) = unsafe { server.as_ref() } {
        server.inner.shutdown();
    }
}

pub(crate) unsafe fn server_get_local_port(server: *mut Server) -> u16 {
    unsafe { server.as_ref() }.map_or(0, |server| server.port)
}

pub(crate) unsafe fn server_set_decode_level(server: *mut Server, level: ffi::DecodeLevel) {
    if let Some(server) = unsafe { server.as_ref() } {
        server.inner.set_decode_level(level.into());
    }
}

pub enum AddressFilter {
    Any,
    WildcardIpv4(WildcardIPv4),
    AnyOf(std::collections::HashSet<std::net::IpAddr>),
}

pub fn address_filter_any() -> *mut AddressFilter {
    Box::into_raw(Box::new(AddressFilter::Any))
}

fn parse_address_filter(s: &str) -> Result<AddressFilter, ParamError> {
    // first try to parse it as a normal IP
    match s.parse::<IpAddr>() {
        Ok(x) => {
            let mut set = std::collections::HashSet::new();
            set.insert(x);
            Ok(AddressFilter::AnyOf(set))
        }
        Err(_) => {
            // now try to parse as a wildcard
            let wc: WildcardIPv4 = s.parse()?;
            Ok(AddressFilter::WildcardIpv4(wc))
        }
    }
}

impl From<BadIpv4Wildcard> for ParamError {
    fn from(_: BadIpv4Wildcard) -> Self {
        ParamError::InvalidIpAddress
    }
}

pub fn address_filter_create(address: &CStr) -> Result<*mut AddressFilter, ParamError> {
    let address = parse_address_filter(address.to_str()?)?;
    Ok(Box::into_raw(Box::new(address)))
}

pub unsafe fn address_filter_add(
    address_filter: *mut AddressFilter,
    address: &CStr,
) -> Result<(), ParamError> {
    let address_filter = unsafe { address_filter.as_mut() }.ok_or(ParamError::NullParameter)?;
    let address = address.to_str()?.parse()?;

    match address_filter {
        AddressFilter::Any => {
            // can't add addresses to an "any" specification
            return Err(ParamError::InvalidIpAddress);
        }
        AddressFilter::AnyOf(set) => {
            set.insert(address);
        }
        AddressFilter::WildcardIpv4(_) => {
            // can't add addresses to a wildcard specification
            return Err(ParamError::InvalidIpAddress);
        }
    }
    Ok(())
}

pub unsafe fn address_filter_destroy(address_filter: *mut AddressFilter) {
    if !address_filter.is_null() {
        drop(unsafe { Box::from_raw(address_filter) });
    }
}

impl From<&AddressFilter> for rodbus::server::AddressFilter {
    fn from(from: &AddressFilter) -> Self {
        match from {
            AddressFilter::Any => rodbus::server::AddressFilter::Any,
            AddressFilter::AnyOf(set) => rodbus::server::AddressFilter::AnyOf(set.clone()),
            AddressFilter::WildcardIpv4(wc) => rodbus::server::AddressFilter::WildcardIpv4(*wc),
        }
    }
}
