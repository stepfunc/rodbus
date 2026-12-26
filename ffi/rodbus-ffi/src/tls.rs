// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! TLS configurations, whose factories load the files

use std::ffi::CStr;
use std::path::Path;

use rodbus::client::{TcpClient, TlsError, TlsIdentityFiles};

use crate::ffi::{self, ParamError};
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

pub(crate) unsafe fn tls_client_config_destroy(config: *mut TlsClientConfig) {
    Config::destroy(config)
}

pub(crate) unsafe fn tls_server_config_destroy(config: *mut TlsServerConfig) {
    Config::destroy(config)
}

/// Connect `client` with TLS
pub(crate) fn with_tls(client: TcpClient, config: rodbus::client::TlsClientConfig) -> TcpClient {
    client.tls(config)
}

/// A class instance holding a configuration, or the error that its files gave
fn create<T: Clone>(config: Result<T, TlsError>) -> Result<*mut Config<T>, ParamError> {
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
