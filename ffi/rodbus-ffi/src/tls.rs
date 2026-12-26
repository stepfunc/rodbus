// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! TLS configurations, whose factories load the files

use std::ffi::CStr;
use std::num::NonZeroUsize;
use std::path::Path;

use rodbus::client::{TcpClient, TlsError, TlsIdentityFiles};
use rodbus::server::{Authorization, AuthorizationHandler, TcpServer};
use rodbus::UnitId;

use crate::ffi::{self, ParamError};
use crate::set;
use crate::slot::Config;

pub type TlsClientConfig = Config<rodbus::client::TlsClientConfig>;
pub type TlsServerConfig = Config<rodbus::server::TlsServerConfig>;

pub(crate) unsafe fn tls_client_config_trust_ca(
    server_name: &CStr,
    ca_cert_path: &CStr,
    identity: ffi::TlsIdentityFiles,
    min_version: ffi::MinTlsVersion,
) -> Result<*mut TlsClientConfig, ParamError> {
    create(rodbus::client::TlsClientConfig::trust_ca(
        server_name.to_str()?,
        path(ca_cert_path)?,
        &identity.try_into()?,
        min_version.into(),
    ))
}

pub(crate) unsafe fn tls_client_config_trust_ca_any_name(
    ca_cert_path: &CStr,
    identity: ffi::TlsIdentityFiles,
    min_version: ffi::MinTlsVersion,
) -> Result<*mut TlsClientConfig, ParamError> {
    create(rodbus::client::TlsClientConfig::trust_ca_any_name(
        path(ca_cert_path)?,
        &identity.try_into()?,
        min_version.into(),
    ))
}

pub(crate) unsafe fn tls_client_config_pin_certificate(
    server_cert_path: &CStr,
    identity: ffi::TlsIdentityFiles,
    min_version: ffi::MinTlsVersion,
) -> Result<*mut TlsClientConfig, ParamError> {
    create(rodbus::client::TlsClientConfig::pin_certificate(
        path(server_cert_path)?,
        &identity.try_into()?,
        min_version.into(),
    ))
}

pub(crate) unsafe fn tls_server_config_trust_ca(
    ca_cert_path: &CStr,
    identity: ffi::TlsIdentityFiles,
    min_version: ffi::MinTlsVersion,
) -> Result<*mut TlsServerConfig, ParamError> {
    create(rodbus::server::TlsServerConfig::trust_ca(
        path(ca_cert_path)?,
        &identity.try_into()?,
        min_version.into(),
    ))
}

pub(crate) unsafe fn tls_server_config_pin_certificate(
    client_cert_path: &CStr,
    identity: ffi::TlsIdentityFiles,
    min_version: ffi::MinTlsVersion,
) -> Result<*mut TlsServerConfig, ParamError> {
    create(rodbus::server::TlsServerConfig::pin_certificate(
        path(client_cert_path)?,
        &identity.try_into()?,
        min_version.into(),
    ))
}

/// Connect `client` with TLS
pub(crate) fn with_tls(client: TcpClient, config: rodbus::client::TlsClientConfig) -> TcpClient {
    client.tls(config)
}

/// Serve with TLS, to clients that `handler` authorizes if there is one
pub(crate) fn with_server_tls(
    server: TcpServer,
    max_handshakes: Option<NonZeroUsize>,
    config: rodbus::server::TlsServerConfig,
    handler: Option<ffi::AuthorizationHandler>,
) -> TcpServer {
    let server = set(server, max_handshakes, TcpServer::max_handshakes);
    match handler {
        Some(handler) => {
            server.tls_with_authorization(config, AuthorizationHandlerWrapper::new(handler).wrap())
        }
        None => server.tls(config),
    }
}

/// A class instance holding a configuration, or the error that its files gave
fn create<T>(config: Result<T, TlsError>) -> Result<*mut Config<T>, ParamError> {
    match config {
        Ok(config) => Ok(Config::create(config)),
        Err(err) => {
            tracing::error!("TLS error: {err}");
            Err(err.into())
        }
    }
}

fn path(path: &CStr) -> Result<&Path, ParamError> {
    Ok(Path::new(path.to_str()?))
}

impl TryFrom<ffi::TlsIdentityFiles> for TlsIdentityFiles {
    type Error = ParamError;

    fn try_from(files: ffi::TlsIdentityFiles) -> Result<Self, Self::Error> {
        let certificate = path(files.certificate_path())?;
        let private_key = path(files.private_key_path())?;
        Ok(match files.password().to_str()? {
            "" => Self::new(certificate, private_key),
            password => Self::with_password(certificate, private_key, password),
        })
    }
}

impl From<TlsError> for ParamError {
    fn from(error: TlsError) -> Self {
        if error.is_invalid_dns_name() {
            Self::InvalidServerName
        } else {
            Self::BadTlsConfig
        }
    }
}

impl From<ffi::MinTlsVersion> for rodbus::client::MinTlsVersion {
    fn from(from: ffi::MinTlsVersion) -> Self {
        match from {
            ffi::MinTlsVersion::V12 => Self::V1_2,
            ffi::MinTlsVersion::V13 => Self::V1_3,
        }
    }
}

struct AuthorizationHandlerWrapper {
    inner: ffi::AuthorizationHandler,
}

impl AuthorizationHandlerWrapper {
    fn new(inner: ffi::AuthorizationHandler) -> Self {
        Self { inner }
    }
}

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
