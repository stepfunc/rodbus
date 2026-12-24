// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::io::ErrorKind;

use sfio_rustls_config::ProtocolVersions;
use thiserror::Error;
use tokio::time::{sleep, sleep_until, Instant};

pub(crate) mod client;
mod error;
#[cfg(test)]
mod handshake_tests;
pub(crate) mod server;

pub(crate) use client::*;
pub use error::*;
pub(crate) use server::*;

/// The Modbus role in the certificate `cert`, given as DER, for the fuzz target that parses any bytes
#[cfg(fuzzing)]
#[doc(hidden)]
pub fn fuzz_modbus_role(cert: &[u8]) -> Option<String> {
    server::extract_modbus_role(cert).ok()
}

/// Minimum TLS version to allow
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MinTlsVersion {
    /// Allow TLS 1.2 and TLS 1.3
    V1_2,
    /// Allow only TLS 1.3
    ///
    /// A peer that doesn't support TLS 1.3 fails the handshake.
    V1_3,
}

impl MinTlsVersion {
    fn versions(self) -> ProtocolVersions {
        match self {
            Self::V1_2 => ProtocolVersions::new().enable_v12().enable_v13(),
            Self::V1_3 => ProtocolVersions::v13_only(),
        }
    }
}

/// How long a TLS handshake may take, on either side of the connection, so that a peer that stalls
/// its handshake can't hold up whatever is waiting for it
///
/// A server runs its handshakes in a pool, so this bounds how long a stalled handshake holds its
/// place there
pub(crate) const TLS_HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Why a TLS handshake didn't produce a session
#[derive(Debug, Error)]
pub(crate) enum HandshakeError {
    /// The peer didn't complete the handshake within [`TLS_HANDSHAKE_TIMEOUT`]
    #[error("TLS handshake didn't complete within {} seconds", TLS_HANDSHAKE_TIMEOUT.as_secs())]
    Timeout,
    /// The handshake failed
    #[error("failed to establish TLS session: {0}")]
    Failed(std::io::Error),
}

/// A client's failed attempt to connect, which keeps why the handshake failed
impl From<HandshakeError> for std::io::Error {
    fn from(err: HandshakeError) -> Self {
        let kind = match &err {
            HandshakeError::Timeout => ErrorKind::TimedOut,
            HandshakeError::Failed(err) => err.kind(),
        };
        Self::new(kind, err)
    }
}

/// The deadline of a handshake that starts now, made before the handshake first runs so that a
/// delay in running it counts too
pub(crate) fn handshake_deadline() -> Instant {
    sleep(TLS_HANDSHAKE_TIMEOUT).deadline()
}

/// Run the handshake `start` begins, giving up if it doesn't complete before `deadline`
///
/// It takes the function that begins the handshake, not the handshake's future: a future passed
/// in would be held twice while it runs, as the argument and in the race. A handshake that is
/// complete when the deadline passes succeeds.
pub(crate) async fn handshake<S, H>(deadline: Instant, start: H) -> Result<S, HandshakeError>
where
    H: AsyncFnOnce() -> std::io::Result<S>,
{
    tokio::select! {
        biased;
        result = start() => result.map_err(HandshakeError::Failed),
        () = sleep_until(deadline) => Err(HandshakeError::Timeout),
    }
}

#[cfg(test)]
pub(crate) mod test_util {
    use std::net::{IpAddr, Ipv4Addr};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use sfio_rustls_config::ServerNameVerification;
    use tokio::io::{AsyncRead, AsyncWrite};
    use tokio_rustls::rustls;
    use tokio_rustls::rustls::pki_types::ServerName;

    use super::*;

    /// One of the repository's self-signed test certificates or keys
    pub(crate) fn cert(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../certs/self_signed")
            .join(name)
    }

    /// One of the repository's test certificates or keys issued by its test authority
    pub(crate) fn ca_chain(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../certs/ca_chain")
            .join(name)
    }

    /// The rodbus server under test presents entity1 and expects entity2
    pub(crate) fn server_config(min: MinTlsVersion) -> TlsServerConfig {
        TlsServerConfig::self_signed(
            &cert("entity2_cert.pem"),
            &cert("entity1_cert.pem"),
            &cert("entity1_key.pem"),
            None,
            min,
        )
        .unwrap()
    }

    /// The rodbus client under test presents entity2 and expects entity1
    pub(crate) fn client_config(min: MinTlsVersion) -> TlsClientConfig {
        TlsClientConfig::self_signed(
            &cert("entity1_cert.pem"),
            &cert("entity2_cert.pem"),
            &cert("entity2_key.pem"),
            None,
            min,
        )
        .unwrap()
    }

    /// A client that the server under test accepts, configured directly with `versions` so that
    /// rodbus's version mapping isn't involved
    pub(crate) fn peer_client_config(versions: ProtocolVersions) -> rustls::ClientConfig {
        sfio_rustls_config::client::self_signed(
            versions,
            &cert("entity1_cert.pem"),
            &cert("entity2_cert.pem"),
            &cert("entity2_key.pem"),
            None,
        )
        .unwrap()
    }

    /// Run a handshake over `socket` as a client offering `versions`
    pub(crate) async fn handshake_as_client<S: AsyncRead + AsyncWrite + Unpin>(
        socket: S,
        versions: ProtocolVersions,
    ) -> std::io::Result<tokio_rustls::client::TlsStream<S>> {
        // an IP address so that the client doesn't send SNI, as the rodbus client does
        let name = ServerName::IpAddress(IpAddr::V4(Ipv4Addr::UNSPECIFIED).into());
        tokio_rustls::TlsConnector::from(Arc::new(peer_client_config(versions)))
            .connect(name, socket)
            .await
    }

    pub(crate) fn both_versions() -> ProtocolVersions {
        ProtocolVersions::new().enable_v12().enable_v13()
    }

    /// The name in the certificate of [`authority_server`]
    const SERVER_NAME: &str = "test.com";

    /// The role in the certificate of [`operator`]
    pub(crate) const ROLE: &str = "operator";

    /// A server presenting the test authority's server certificate and accepting the clients it
    /// issued certificates to
    pub(crate) fn authority_server() -> TlsServerConfig {
        pki_server(&ca_chain("ca_cert.pem"), MinTlsVersion::V1_2)
    }

    /// A full-PKI server presenting the test authority's server certificate and trusting
    /// `authority`
    pub(crate) fn pki_server(authority: &Path, min: MinTlsVersion) -> TlsServerConfig {
        TlsServerConfig::full_pki(
            authority,
            &ca_chain("server_cert.pem"),
            &ca_chain("server_key.pem"),
            None,
            min,
        )
        .unwrap()
    }

    /// A client of [`authority_server`] presenting the certificate `cert` with key `key`
    fn authority_client(cert: &str, key: &str) -> rustls::ClientConfig {
        sfio_rustls_config::client::authority(
            both_versions(),
            ServerNameVerification::SanOrCommonName,
            &ca_chain("ca_cert.pem"),
            &ca_chain(cert),
            &ca_chain(key),
            None,
        )
        .unwrap()
    }

    /// A client whose certificate, issued by the test authority, has the role [`ROLE`]
    pub(crate) fn operator() -> rustls::ClientConfig {
        authority_client("client_cert.pem", "client_key.pem")
    }

    /// A client whose certificate, issued by the test authority, has no role
    pub(crate) fn without_a_role() -> rustls::ClientConfig {
        authority_client("server_cert.pem", "server_key.pem")
    }

    /// Run a handshake over `socket` as a client configured by `client`
    pub(crate) async fn handshake_with<S: AsyncRead + AsyncWrite + Unpin>(
        client: rustls::ClientConfig,
        socket: S,
    ) -> std::io::Result<tokio_rustls::client::TlsStream<S>> {
        let name = ServerName::try_from(SERVER_NAME).unwrap();
        tokio_rustls::TlsConnector::from(Arc::new(client))
            .connect(name, socket)
            .await
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::path::PathBuf;
    use std::time::Duration;

    use super::test_util::{ca_chain, cert};
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_handshake_that_never_completes_times_out() {
        let start = tokio::time::Instant::now();
        let result = handshake(
            handshake_deadline(),
            std::future::pending::<std::io::Result<()>>,
        )
        .await;
        assert_matches!(result, Err(HandshakeError::Timeout));
        assert_eq!(start.elapsed(), TLS_HANDSHAKE_TIMEOUT);
    }

    // catches a conversion that gives every failure one kind
    #[test]
    fn a_handshake_error_becomes_an_io_error_of_its_own_kind() {
        let kind = |err: HandshakeError| std::io::Error::from(err).kind();
        let reset = HandshakeError::Failed(ErrorKind::ConnectionReset.into());
        assert_eq!(kind(HandshakeError::Timeout), ErrorKind::TimedOut);
        assert_eq!(kind(reset), ErrorKind::ConnectionReset);
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_handshake_is_reported_at_once() {
        let start = tokio::time::Instant::now();
        let failure = std::io::ErrorKind::ConnectionReset;
        let result = handshake(handshake_deadline(), || async {
            std::io::Result::<()>::Err(failure.into())
        })
        .await;
        assert_matches!(result, Err(HandshakeError::Failed(err)) if err.kind() == failure);
        assert_eq!(start.elapsed(), Duration::ZERO);
    }

    // catches a race that looks at the timeout first, which would throw away a handshake that is
    // complete when it expires
    #[tokio::test(start_paused = true)]
    async fn a_handshake_complete_when_its_timeout_expires_succeeds() {
        let deadline = handshake_deadline();
        tokio::time::sleep(TLS_HANDSHAKE_TIMEOUT).await;
        let result = handshake(deadline, || async { std::io::Result::Ok(()) }).await;
        assert_eq!(result.ok(), Some(()));
    }

    /// Each way to build a TLS configuration
    #[derive(Debug, Clone, Copy)]
    enum Constructor {
        ClientFullPki,
        ClientSelfSigned,
        ServerFullPki,
        ServerSelfSigned,
    }

    /// Each constructor with files it accepts: the peer certificate, the local certificate and
    /// the private key
    fn constructors() -> [(Constructor, [PathBuf; 3]); 4] {
        let pki_client = [
            ca_chain("ca_cert.pem"),
            ca_chain("client_cert.pem"),
            ca_chain("client_key.pem"),
        ];
        let pki_server = [
            ca_chain("ca_cert.pem"),
            ca_chain("server_cert.pem"),
            ca_chain("server_key.pem"),
        ];
        let self_signed = [
            cert("entity1_cert.pem"),
            cert("entity2_cert.pem"),
            cert("entity2_key.pem"),
        ];
        [
            (Constructor::ClientFullPki, pki_client),
            (Constructor::ClientSelfSigned, self_signed.clone()),
            (Constructor::ServerFullPki, pki_server),
            (Constructor::ServerSelfSigned, self_signed),
        ]
    }

    fn build(
        constructor: Constructor,
        [peer, local, key]: &[PathBuf; 3],
        password: Option<&str>,
    ) -> Result<(), TlsError> {
        let min = MinTlsVersion::V1_2;
        match constructor {
            Constructor::ClientFullPki => {
                TlsClientConfig::full_pki(None, peer, local, key, password, min).map(drop)
            }
            Constructor::ClientSelfSigned => {
                TlsClientConfig::self_signed(peer, local, key, password, min).map(drop)
            }
            Constructor::ServerFullPki => {
                TlsServerConfig::full_pki(peer, local, key, password, min).map(drop)
            }
            Constructor::ServerSelfSigned => {
                TlsServerConfig::self_signed(peer, local, key, password, min).map(drop)
            }
        }
    }

    #[test]
    fn a_missing_file_is_a_bad_config_for_every_constructor() {
        for (constructor, files) in constructors() {
            assert!(build(constructor, &files, None).is_ok(), "{constructor:?}");
            for missing in 0..files.len() {
                let mut files = files.clone();
                files[missing] = cert("missing.pem");
                let err = build(constructor, &files, None).unwrap_err();
                assert!(
                    !err.is_invalid_dns_name(),
                    "{constructor:?} without file {missing}"
                );
            }
        }
    }

    // catches a constructor that drops the password: these keys aren't encrypted, and a password
    // makes it look for one that is
    #[test]
    fn every_constructor_uses_its_password() {
        for (constructor, files) in constructors() {
            assert!(
                build(constructor, &files, Some("password")).is_err(),
                "{constructor:?}"
            );
        }
    }

    #[test]
    fn a_server_name_that_isnt_a_dns_name_is_rejected() {
        let result = TlsClientConfig::full_pki(
            Some("not a name".to_string()),
            &ca_chain("ca_cert.pem"),
            &ca_chain("client_cert.pem"),
            &ca_chain("client_key.pem"),
            None,
            MinTlsVersion::V1_2,
        );
        assert!(result.unwrap_err().is_invalid_dns_name());
    }
}
