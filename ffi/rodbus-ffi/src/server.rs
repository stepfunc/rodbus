// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use crate::ffi;
use crate::Database;
use rodbus::server::ServerHandle;
use rodbus::{ExceptionCode, Indexed, UnitId};
use std::ffi::CStr;
use std::net::{IpAddr, SocketAddr};
use std::num::NonZeroUsize;
use std::sync::Mutex;

use rodbus::server::*;
use rodbus::server::{RequestHandler, ServerHandlerMap};

struct RequestHandlerWrapper {
    database: Database,
    write_handler: ffi::WriteHandler,
}

impl RequestHandlerWrapper {
    pub(crate) fn new(handler: ffi::WriteHandler) -> Self {
        Self {
            database: Database::new(),
            write_handler: handler,
        }
    }
}

pub struct DeviceMap {
    inner: ServerHandlerMap<RequestHandlerWrapper>,
}

impl DeviceMap {
    /// Take every endpoint, once the server that serves them exists
    fn take(&mut self) -> ServerHandlerMap<RequestHandlerWrapper> {
        std::mem::replace(&mut self.inner, ServerHandlerMap::new())
    }
}

impl RequestHandler for RequestHandlerWrapper {
    fn read_coil(&self, address: u16) -> Result<bool, ExceptionCode> {
        match self.database.coils.get(&address) {
            Some(x) => Ok(*x),
            None => Err(ExceptionCode::IllegalDataAddress),
        }
    }

    fn read_discrete_input(&self, address: u16) -> Result<bool, ExceptionCode> {
        match self.database.discrete_input.get(&address) {
            Some(x) => Ok(*x),
            None => Err(ExceptionCode::IllegalDataAddress),
        }
    }

    fn read_holding_register(&self, address: u16) -> Result<u16, ExceptionCode> {
        match self.database.holding_registers.get(&address) {
            Some(x) => Ok(*x),
            None => Err(ExceptionCode::IllegalDataAddress),
        }
    }

    fn read_input_register(&self, address: u16) -> Result<u16, ExceptionCode> {
        match self.database.input_registers.get(&address) {
            Some(x) => Ok(*x),
            None => Err(ExceptionCode::IllegalDataAddress),
        }
    }

    fn write_single_coil(&mut self, value: Indexed<bool>) -> Result<(), ExceptionCode> {
        match self
            .write_handler
            .write_single_coil(value.index, value.value, &mut self.database)
        {
            Some(x) => x.convert_to_result(),
            None => Err(ExceptionCode::IllegalFunction),
        }
    }

    fn write_single_register(&mut self, value: Indexed<u16>) -> Result<(), ExceptionCode> {
        match self
            .write_handler
            .write_single_register(value.index, value.value, &mut self.database)
        {
            Some(x) => x.convert_to_result(),
            None => Err(ExceptionCode::IllegalFunction),
        }
    }

    fn write_multiple_coils(&mut self, values: WriteCoils) -> Result<(), ExceptionCode> {
        let mut iterator = crate::BitValueIterator::new(values.iterator);

        match self.write_handler.write_multiple_coils(
            values.range.start(),
            &mut iterator,
            &mut self.database,
        ) {
            Some(x) => x.convert_to_result(),
            None => Err(ExceptionCode::IllegalFunction),
        }
    }

    fn write_multiple_registers(&mut self, values: WriteRegisters) -> Result<(), ExceptionCode> {
        let mut iterator = crate::RegisterValueIterator::new(values.iterator);

        match self.write_handler.write_multiple_registers(
            values.range.start(),
            &mut iterator,
            &mut self.database,
        ) {
            Some(x) => x.convert_to_result(),
            None => Err(ExceptionCode::IllegalFunction),
        }
    }
}

#[cfg(feature = "tls")]
struct AuthorizationHandlerWrapper {
    inner: ffi::AuthorizationHandler,
}

#[cfg(feature = "tls")]
impl AuthorizationHandlerWrapper {
    fn new(inner: ffi::AuthorizationHandler) -> Self {
        Self { inner }
    }
}

#[cfg(feature = "tls")]
impl AuthorizationHandler for AuthorizationHandlerWrapper {
    fn read_coils(
        &self,
        unit_id: UnitId,
        range: rodbus::AddressRange,
        role: &str,
    ) -> Authorization {
        let role = unsafe { &std::ffi::CString::from_vec_unchecked(role.into()) };
        self.inner
            .read_coils(unit_id.value, range.into(), role)
            .map(|result| result.into())
            .unwrap_or(Authorization::Deny)
    }

    fn read_discrete_inputs(
        &self,
        unit_id: UnitId,
        range: rodbus::AddressRange,
        role: &str,
    ) -> Authorization {
        let role = unsafe { &std::ffi::CString::from_vec_unchecked(role.into()) };
        self.inner
            .read_discrete_inputs(unit_id.value, range.into(), role)
            .map(|result| result.into())
            .unwrap_or(Authorization::Deny)
    }

    fn read_holding_registers(
        &self,
        unit_id: UnitId,
        range: rodbus::AddressRange,
        role: &str,
    ) -> Authorization {
        let role = unsafe { &std::ffi::CString::from_vec_unchecked(role.into()) };
        self.inner
            .read_holding_registers(unit_id.value, range.into(), role)
            .map(|result| result.into())
            .unwrap_or(Authorization::Deny)
    }

    fn read_input_registers(
        &self,
        unit_id: UnitId,
        range: rodbus::AddressRange,
        role: &str,
    ) -> Authorization {
        let role = unsafe { &std::ffi::CString::from_vec_unchecked(role.into()) };
        self.inner
            .read_input_registers(unit_id.value, range.into(), role)
            .map(|result| result.into())
            .unwrap_or(Authorization::Deny)
    }

    fn write_single_coil(&self, unit_id: UnitId, idx: u16, role: &str) -> Authorization {
        let role = unsafe { &std::ffi::CString::from_vec_unchecked(role.into()) };
        self.inner
            .write_single_coil(unit_id.value, idx, role)
            .map(|result| result.into())
            .unwrap_or(Authorization::Deny)
    }

    fn write_single_register(&self, unit_id: UnitId, idx: u16, role: &str) -> Authorization {
        let role = unsafe { &std::ffi::CString::from_vec_unchecked(role.into()) };
        self.inner
            .write_single_register(unit_id.value, idx, role)
            .map(|result| result.into())
            .unwrap_or(Authorization::Deny)
    }

    fn write_multiple_coils(
        &self,
        unit_id: UnitId,
        range: rodbus::AddressRange,
        role: &str,
    ) -> Authorization {
        let role = unsafe { &std::ffi::CString::from_vec_unchecked(role.into()) };
        self.inner
            .write_multiple_coils(unit_id.value, range.into(), role)
            .map(|result| result.into())
            .unwrap_or(Authorization::Deny)
    }

    fn write_multiple_registers(
        &self,
        unit_id: UnitId,
        range: rodbus::AddressRange,
        role: &str,
    ) -> Authorization {
        let role = unsafe { &std::ffi::CString::from_vec_unchecked(role.into()) };
        self.inner
            .write_multiple_registers(unit_id.value, range.into(), role)
            .map(|result| result.into())
            .unwrap_or(Authorization::Deny)
    }
}

pub struct Server {
    inner: ServerHandle,
    /// Taken by a shutdown. In .NET and Java, a handler here is reachable for the garbage collector, and
    /// it may refer to its server, which would then never be collected.
    map: Mutex<Option<ServerHandlerMap<RequestHandlerWrapper>>>,
}

impl Server {
    fn create(inner: ServerHandle, map: ServerHandlerMap<RequestHandlerWrapper>) -> *mut Self {
        let map = Mutex::new(Some(map));
        Box::into_raw(Box::new(Self { inner, map }))
    }

    fn shutdown(&self) {
        self.inner.shutdown();
        // dropped once the lock is released, since destroying a handler calls the application
        let map = self.map.lock().unwrap().take();
        drop(map);
    }

    /// The handler of the unit `id`, without keeping the map locked while it's used
    fn handler(
        &self,
        id: UnitId,
    ) -> Result<ServerHandlerType<RequestHandlerWrapper>, ffi::ParamError> {
        let map = self.map.lock().unwrap();
        let map = map.as_ref().ok_or(ffi::ParamError::Shutdown)?;
        map.get(id).cloned().ok_or(ffi::ParamError::InvalidUnitId)
    }
}

pub(crate) unsafe fn device_map_create() -> *mut DeviceMap {
    Box::into_raw(Box::new(DeviceMap {
        inner: ServerHandlerMap::new(),
    }))
}

pub(crate) unsafe fn device_map_destroy(map: *mut DeviceMap) {
    if !map.is_null() {
        drop(Box::from_raw(map));
    }
}

pub(crate) unsafe fn device_map_add_endpoint(
    map: *mut DeviceMap,
    unit_id: u8,
    handler: ffi::WriteHandler,
    configure: ffi::DatabaseCallback,
) -> bool {
    let map = match map.as_mut() {
        Some(x) => x,
        None => return false,
    };

    let unit_id = UnitId::new(unit_id);
    if map.inner.get(unit_id).is_some() {
        return false;
    }

    let mut handler = RequestHandlerWrapper::new(handler);

    configure.callback(&mut handler.database);

    map.inner.add(unit_id, handler.wrap());

    true
}

fn get_socket_addr(ip: &std::ffi::CStr, port: u16) -> Result<SocketAddr, ffi::ParamError> {
    let ip = ip.to_str().map_err(|_| ffi::ParamError::InvalidIpAddress)?;
    let ip = ip.parse::<IpAddr>()?;
    Ok(SocketAddr::new(ip, port))
}

/// Bind `server` and spawn its task, which serves `endpoints` in up to `max_sessions` sessions,
/// where zero is treated as one
fn spawn_tcp_server(
    runtime: &crate::RuntimeHandle,
    server: TcpServer,
    max_sessions: u16,
    endpoints: &mut crate::DeviceMap,
) -> Result<*mut crate::Server, ffi::ParamError> {
    let server =
        server.max_sessions(NonZeroUsize::new(max_sessions.into()).unwrap_or(NonZeroUsize::MIN));
    let handlers = endpoints.inner.clone();
    let create_server = async move {
        let (handle, task) = server.bind(handlers).await?;
        if max_sessions == 0 {
            tracing::warn!("Max sessions to 0, defaulting to 1");
        }
        tokio::spawn(task.run());
        Ok::<_, std::io::Error>(handle)
    };

    let inner = runtime
        .block_on(create_server)?
        .map_err(|_| ffi::ParamError::ServerBindError)?;

    let map = endpoints.take();
    Ok(Server::create(inner, map))
}

pub(crate) unsafe fn server_create_tcp(
    runtime: *mut crate::Runtime,
    ip_addr: &std::ffi::CStr,
    port: u16,
    filter: *mut crate::AddressFilter,
    max_sessions: u16,
    endpoints: *mut crate::DeviceMap,
    decode_level: ffi::DecodeLevel,
) -> Result<*mut crate::Server, ffi::ParamError> {
    let runtime = crate::runtime_handle(runtime)?;
    let filter = filter.as_ref().ok_or(ffi::ParamError::NullParameter)?;
    let address = get_socket_addr(ip_addr, port)?;
    let endpoints = endpoints.as_mut().ok_or(ffi::ParamError::NullParameter)?;

    let server = TcpServer::new(address)
        .filter(filter.into())
        .decode_level(decode_level.into());
    spawn_tcp_server(&runtime, server, max_sessions, endpoints)
}

#[cfg(not(feature = "serial"))]
pub(crate) unsafe fn server_create_rtu(
    _runtime: *mut crate::Runtime,
    _path: &std::ffi::CStr,
    _serial_params: ffi::SerialPortSettings,
    _port_retry_delay: ffi::RetryStrategy,
    _endpoints: *mut crate::DeviceMap,
    _decode_level: ffi::DecodeLevel,
) -> Result<*mut crate::Server, ffi::ParamError> {
    Err(ffi::ParamError::NoSupport)
}

#[cfg(feature = "serial")]
pub(crate) unsafe fn server_create_rtu(
    runtime: *mut crate::Runtime,
    path: &std::ffi::CStr,
    serial_params: ffi::SerialPortSettings,
    retry: ffi::RetryStrategy,
    endpoints: *mut crate::DeviceMap,
    decode_level: ffi::DecodeLevel,
) -> Result<*mut crate::Server, ffi::ParamError> {
    let runtime = crate::runtime_handle(runtime)?;
    let endpoints = endpoints.as_mut().ok_or(ffi::ParamError::NullParameter)?;
    let (handle, task) = RtuServer::new(path.to_string_lossy(), serial_params.into())
        .retry(retry.into())
        .decode_level(decode_level.into())
        .task(endpoints.inner.clone());
    runtime.spawn(task.run())?;

    let map = endpoints.take();
    Ok(Server::create(handle, map))
}

pub(crate) unsafe fn server_create_tls(
    runtime: *mut crate::Runtime,
    ip_addr: &std::ffi::CStr,
    port: u16,
    filter: *mut crate::AddressFilter,
    max_sessions: u16,
    endpoints: *mut crate::DeviceMap,
    tls_config: ffi::TlsServerConfig,
    decode_level: ffi::DecodeLevel,
) -> Result<*mut crate::Server, ffi::ParamError> {
    server_create_tls_impl(
        runtime,
        ip_addr,
        port,
        filter,
        max_sessions,
        endpoints,
        tls_config,
        None,
        decode_level,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn server_create_tls_with_authz(
    runtime: *mut crate::Runtime,
    ip_addr: &std::ffi::CStr,
    port: u16,
    filter: *mut crate::AddressFilter,
    max_sessions: u16,
    endpoints: *mut crate::DeviceMap,
    tls_config: ffi::TlsServerConfig,
    auth_handler: ffi::AuthorizationHandler,
    decode_level: ffi::DecodeLevel,
) -> Result<*mut crate::Server, ffi::ParamError> {
    server_create_tls_impl(
        runtime,
        ip_addr,
        port,
        filter,
        max_sessions,
        endpoints,
        tls_config,
        Some(auth_handler),
        decode_level,
    )
}

#[cfg(not(feature = "tls"))]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn server_create_tls_impl(
    _runtime: *mut crate::Runtime,
    _ip_addr: &std::ffi::CStr,
    _port: u16,
    _filter: *mut crate::AddressFilter,
    _max_sessions: u16,
    _endpoints: *mut crate::DeviceMap,
    _tls_config: ffi::TlsServerConfig,
    _auth_handler: Option<ffi::AuthorizationHandler>,
    _decode_level: ffi::DecodeLevel,
) -> Result<*mut crate::Server, ffi::ParamError> {
    Err(ffi::ParamError::NoSupport)
}

#[cfg(feature = "tls")]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn server_create_tls_impl(
    runtime: *mut crate::Runtime,
    ip_addr: &std::ffi::CStr,
    port: u16,
    filter: *mut crate::AddressFilter,
    max_sessions: u16,
    endpoints: *mut crate::DeviceMap,
    tls_config: ffi::TlsServerConfig,
    auth_handler: Option<ffi::AuthorizationHandler>,
    decode_level: ffi::DecodeLevel,
) -> Result<*mut crate::Server, ffi::ParamError> {
    use std::path::Path;

    let runtime = crate::runtime_handle(runtime)?;
    let filter = filter.as_ref().ok_or(ffi::ParamError::NullParameter)?;
    let address = get_socket_addr(ip_addr, port)?;
    let endpoints = endpoints.as_mut().ok_or(ffi::ParamError::NullParameter)?;

    let password = tls_config.password().to_string_lossy();
    let optional_password = match password.as_ref() {
        "" => None,
        password => Some(password),
    };

    let create = match tls_config.certificate_mode() {
        ffi::CertificateMode::AuthorityBased => TlsServerConfig::full_pki,
        ffi::CertificateMode::SelfSigned => TlsServerConfig::self_signed,
    };
    let tls_config = create(
        Path::new(tls_config.peer_cert_path().to_string_lossy().as_ref()),
        Path::new(tls_config.local_cert_path().to_string_lossy().as_ref()),
        Path::new(tls_config.private_key_path().to_string_lossy().as_ref()),
        optional_password,
        tls_config.min_tls_version().into(),
    )
    .map_err(|err| {
        tracing::error!("TLS error: {}", err);
        err
    })?;

    let server = TcpServer::new(address)
        .filter(filter.into())
        .decode_level(decode_level.into());
    let server = match auth_handler {
        Some(auth) => {
            server.tls_with_authorization(tls_config, AuthorizationHandlerWrapper::new(auth).wrap())
        }
        None => server.tls(tls_config),
    };
    spawn_tcp_server(&runtime, server, max_sessions, endpoints)
}

pub(crate) unsafe fn server_destroy(server: *mut crate::Server) {
    if !server.is_null() {
        drop(Box::from_raw(server));
    }
}

pub(crate) unsafe fn server_shutdown(server: *mut crate::Server) {
    if let Some(server) = server.as_ref() {
        server.shutdown();
    }
}

pub(crate) unsafe fn server_update_database(
    server: *mut crate::Server,
    unit_id: u8,
    transaction: ffi::DatabaseCallback,
) -> Result<(), ffi::ParamError> {
    let server = server.as_ref().ok_or(ffi::ParamError::NullParameter)?;
    let handler = server.handler(UnitId::new(unit_id))?;

    {
        let mut lock = handler.lock().unwrap();
        transaction.callback(&mut lock.database);
    }

    Ok(())
}

pub(crate) unsafe fn server_set_decode_level(
    server: *mut crate::Server,
    level: ffi::DecodeLevel,
) -> Result<(), ffi::ParamError> {
    let server = server.as_ref().ok_or(ffi::ParamError::NullParameter)?;
    server.inner.set_decode_level(level.into());
    Ok(())
}

pub enum AddressFilter {
    Any,
    WildcardIpv4(WildcardIPv4),
    AnyOf(std::collections::HashSet<std::net::IpAddr>),
}

pub fn address_filter_any() -> *mut AddressFilter {
    Box::into_raw(Box::new(AddressFilter::Any))
}

fn parse_address_filter(s: &str) -> Result<AddressFilter, ffi::ParamError> {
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

impl From<BadIpv4Wildcard> for ffi::ParamError {
    fn from(_: BadIpv4Wildcard) -> Self {
        ffi::ParamError::InvalidIpAddress
    }
}

pub fn address_filter_create(address: &CStr) -> Result<*mut AddressFilter, ffi::ParamError> {
    let address = parse_address_filter(address.to_string_lossy().as_ref())?;
    Ok(Box::into_raw(Box::new(address)))
}

pub unsafe fn address_filter_add(
    address_filter: *mut AddressFilter,
    address: &CStr,
) -> Result<(), ffi::ParamError> {
    let address_filter = address_filter
        .as_mut()
        .ok_or(ffi::ParamError::NullParameter)?;
    let address = address.to_string_lossy().parse()?;

    match address_filter {
        AddressFilter::Any => {
            // can't add addresses to an "any" specification
            return Err(ffi::ParamError::InvalidIpAddress);
        }
        AddressFilter::AnyOf(set) => {
            set.insert(address);
        }
        AddressFilter::WildcardIpv4(_) => {
            // can't add addresses to a wildcard specification
            return Err(ffi::ParamError::InvalidIpAddress);
        }
    }
    Ok(())
}

pub unsafe fn address_filter_destroy(address_filter: *mut AddressFilter) {
    if !address_filter.is_null() {
        drop(Box::from_raw(address_filter));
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
