// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use thiserror::Error;

/// Why a TLS configuration couldn't be created, which its text says
#[derive(Debug, Error)]
#[error(transparent)]
pub struct TlsError(pub(super) TlsErrorKind);

#[derive(Debug, Error)]
pub(super) enum TlsErrorKind {
    #[error("invalid DNS name")]
    InvalidDnsName,
    #[error("bad config: {0}")]
    Config(sfio_rustls_config::Error),
}

impl TlsError {
    pub(super) fn invalid_dns_name() -> Self {
        Self(TlsErrorKind::InvalidDnsName)
    }

    pub(super) fn config(err: sfio_rustls_config::Error) -> Self {
        Self(TlsErrorKind::Config(err))
    }

    /// Whether the server name isn't a DNS name, which the bindings report as an error of its own
    #[cfg(feature = "ffi")]
    #[doc(hidden)]
    pub fn is_invalid_dns_name(&self) -> bool {
        matches!(self.0, TlsErrorKind::InvalidDnsName)
    }
}
