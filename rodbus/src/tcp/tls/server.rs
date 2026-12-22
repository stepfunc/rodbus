// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::future::Future;
use std::net::SocketAddr;
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::Arc;

use der::asn1::{AnyRef, OctetStringRef, Utf8StringRef};
use der::{Decode, Reader, SliceReader, Tag, TagNumber, Tagged};
use sfio_rustls_config::ClientNameVerification;
use thiserror::Error;
use tokio::task::{JoinError, JoinSet};
use tokio::time::Sleep;
use tokio_rustls::rustls;
use tracing::Instrument;

use crate::common::phys::{PhysLayer, Socket};
use crate::server::session::RequestKind;
use crate::server::task::AuthorizationType;
use crate::server::{Authorization, AuthorizationHandler, TcpServer};
use crate::tcp::server::{Admission, TcpServerConnectionHandler};
use crate::tcp::tls::{
    handshake, handshake_timeout, CertificateMode, HandshakeError, MinTlsVersion, TlsError,
};
use crate::UnitId;

/// TLS configuration
#[derive(Clone)]
pub struct TlsServerConfig {
    inner: Arc<rustls::ServerConfig>,
}

impl std::fmt::Debug for TlsServerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TlsServerConfig").finish_non_exhaustive()
    }
}

impl TlsServerConfig {
    /// Create a TLS server config
    ///
    /// The server requires every client to present a certificate, validated as `certificate_mode`
    /// says. It doesn't check the client's name.
    ///
    /// * `peer_cert_path` - Path to the certificate(s) clients are validated against: the trusted
    ///   authority certificate(s) with [`CertificateMode::AuthorityBased`], or the client's own
    ///   certificate with [`CertificateMode::SelfSigned`]
    /// * `local_cert_path` - Path to the server's certificate
    /// * `private_key_path` - Path to the server's private key
    /// * `password` - Password of the private key, if it is encrypted
    /// * `min_tls_version` - Minimum TLS version the server accepts
    /// * `certificate_mode` - How the client's certificate is validated
    pub fn new(
        peer_cert_path: &Path,
        local_cert_path: &Path,
        private_key_path: &Path,
        password: Option<&str>,
        min_tls_version: MinTlsVersion,
        certificate_mode: CertificateMode,
    ) -> Result<Self, TlsError> {
        let config = match certificate_mode {
            CertificateMode::SelfSigned => sfio_rustls_config::server::self_signed(
                min_tls_version.into(),
                peer_cert_path,
                local_cert_path,
                private_key_path,
                password,
            )?,
            CertificateMode::AuthorityBased => sfio_rustls_config::server::authority(
                min_tls_version.into(),
                ClientNameVerification::None,
                peer_cert_path,
                local_cert_path,
                private_key_path,
                password,
            )?,
        };

        Ok(TlsServerConfig {
            inner: Arc::new(config),
        })
    }

    /// Run the server's side of a TLS handshake on `socket`, giving up at `timeout`, then, for an
    /// authorizing server, take the client's role
    pub(crate) async fn handle_connection<S: Socket>(
        &self,
        timeout: Sleep,
        socket: S,
        auth_handler: Option<Arc<dyn AuthorizationHandler>>,
    ) -> Result<(PhysLayer, AuthorizationType), Refused> {
        let acceptor = tokio_rustls::TlsAcceptor::from(self.inner.clone());
        let stream = handshake(timeout, || acceptor.accept(socket))
            .await
            .map_err(Refused::Handshake)?;
        let auth_type = authorization(stream.get_ref().1, auth_handler)?;
        let layer = S::into_tls_phys(tokio_rustls::TlsStream::from(stream));
        Ok((layer, auth_type))
    }
}

/// How the requests of the session over `connection` are authorized: not at all without an
/// `auth_handler`, and otherwise for the role in the client's certificate, which it must contain
fn authorization(
    connection: &rustls::ServerConnection,
    auth_handler: Option<Arc<dyn AuthorizationHandler>>,
) -> Result<AuthorizationType, Refused> {
    let Some(handler) = auth_handler else {
        return Ok(AuthorizationType::None);
    };

    let peer_cert = connection
        .peer_certificates()
        .and_then(|x| x.first())
        .ok_or(Refused::NoPeerCertificate)?;
    let role = extract_modbus_role(peer_cert)?;
    Ok(AuthorizationType::Handler(RoleAuthorizer::new(
        handler, role,
    )))
}

impl TcpServer {
    /// Serve "raw" TLS: the client certificate need not contain the Role extension, and any
    /// authenticated client may perform every operation the handlers allow
    ///
    /// The server closes a handshake that takes longer than 5 seconds, and runs at most
    /// [`max_handshakes`](Self::max_handshakes) at once. Replaces the TLS configuration and any
    /// authorization handler set before.
    #[must_use]
    pub fn tls(self, config: TlsServerConfig) -> Self {
        self.connect_with(TcpServerConnectionHandler::Tls(config, None))
    }

    /// Serve "Secure Modbus" TLS: the client certificate must contain the Role extension, and
    /// `handler` authorizes each request for that role
    ///
    /// The server closes a handshake that takes longer than 5 seconds, and runs at most
    /// [`max_handshakes`](Self::max_handshakes) at once. Replaces the TLS configuration and any
    /// authorization handler set before.
    #[must_use]
    pub fn tls_with_authorization(
        self,
        config: TlsServerConfig,
        handler: Arc<dyn AuthorizationHandler>,
    ) -> Self {
        self.connect_with(TcpServerConnectionHandler::Tls(config, Some(handler)))
    }

    /// Set how many TLS handshakes the server runs at once
    ///
    /// When the limit is reached, the server closes each new connection that needs a handshake
    /// until one finishes, and the client retries. Peers that stall their handshakes can hold
    /// every place, so on an untrusted network give the server a restrictive
    /// [`filter`](Self::filter). Applies once [`tls`](Self::tls) or
    /// [`tls_with_authorization`](Self::tls_with_authorization) selects TLS, whichever order
    /// they're called in.
    ///
    /// Note: defaults to 16
    #[must_use]
    pub fn max_handshakes(mut self, max: NonZeroUsize) -> Self {
        self.options.max_handshakes = max;
        self
    }

    fn connect_with(mut self, connection: TcpServerConnectionHandler) -> Self {
        self.options.connection = connection;
        self
    }
}

/// How many TLS handshakes a server built without [`TcpServer::max_handshakes`] runs at once
pub(crate) const DEFAULT_MAX_HANDSHAKES: NonZeroUsize = match NonZeroUsize::new(16) {
    Some(max) => max,
    None => NonZeroUsize::MIN,
};

/// The TLS handshakes a server runs for its new connections, at most a configured number at once
///
/// The server keeps accepting while the pool is full, and closes each new connection at once, so
/// that its client sees the refusal and retries instead of waiting in the listener's backlog.
/// Dropping the pool aborts its handshakes. Each runs in the span of the code that started it, so
/// its log names the server.
pub(crate) struct Handshakes {
    config: TlsServerConfig,
    /// what authorizes the requests of each session for its client's role, if the server
    /// requires one
    authorizer: Option<Arc<dyn AuthorizationHandler>>,
    /// each connection's handshake, which returns the session to start, if any
    tasks: JoinSet<Option<Admission>>,
    /// how many handshakes run at once
    pub(crate) max: NonZeroUsize,
    /// whether the pool refused a connection since it was last empty, so that the first refusal
    /// warns and the rest log at debug until every handshake has finished
    refusing: bool,
}

impl Handshakes {
    /// An empty pool of at most `max` handshakes with `config`, whose sessions `authorizer`
    /// authorizes, if there is one
    pub(crate) fn new(
        config: TlsServerConfig,
        authorizer: Option<Arc<dyn AuthorizationHandler>>,
        max: NonZeroUsize,
    ) -> Self {
        Self {
            config,
            authorizer,
            tasks: JoinSet::new(),
            max,
            refusing: false,
        }
    }

    /// Start the handshake of the connection from `peer`, or close the connection if the pool is
    /// full
    ///
    /// A handshake that has finished but wasn't joined yet still counts, so one is joined first,
    /// which may make room, and the session it produced, if any, is returned to be started, as
    /// [`Self::completed`]'s.
    #[must_use = "a handshake joined to make room may have produced a session"]
    pub(crate) fn accept<S: Socket>(&mut self, socket: S, peer: SocketAddr) -> Option<Admission> {
        let finished = self
            .tasks
            .try_join_next()
            .and_then(|result| self.joined(result));
        if self.is_full() {
            self.refuse(peer);
        } else {
            let handshake = self.handshake(socket, peer);
            self.tasks.spawn(handshake.in_current_span());
        }
        finished
    }

    /// The session of the next handshake to finish, if it produced one, freeing its place. Never
    /// completes while no handshake runs. Cancel safe.
    pub(crate) async fn completed(&mut self) -> Option<Admission> {
        let Some(result) = self.tasks.join_next().await else {
            return std::future::pending().await;
        };
        self.joined(result)
    }

    /// The session a joined handshake produced, if any: a refused connection was logged, and a
    /// panic was reported by its task. A pool left empty forgets its refusals, so the next one
    /// warns.
    fn joined(&mut self, result: Result<Option<Admission>, JoinError>) -> Option<Admission> {
        if self.tasks.is_empty() {
            self.refusing = false;
        }
        result.ok().flatten()
    }

    /// Abort the handshakes, and wait until their connections are closed
    pub(crate) async fn end(mut self) {
        self.tasks.shutdown().await;
    }

    fn is_full(&self) -> bool {
        self.tasks.len() >= self.max.get()
    }

    /// The handshake of the connection from `peer`, as a future that owns what it needs and
    /// returns the session to start, if any
    ///
    /// Its timeout runs from this call, not from when the future first runs.
    fn handshake<S: Socket>(
        &self,
        socket: S,
        peer: SocketAddr,
    ) -> impl Future<Output = Option<Admission>> + Send + 'static {
        let config = self.config.clone();
        let authorizer = self.authorizer.clone();
        let timeout = handshake_timeout();
        async move {
            match config.handle_connection(timeout, socket, authorizer).await {
                Ok((phys, auth)) => {
                    if let AuthorizationType::Handler(authorizer) = &auth {
                        tracing::info!("client role of {}: {}", peer, authorizer.role);
                    }
                    tracing::info!("completed TLS handshake with {}", peer);
                    Some((phys, auth, peer))
                }
                Err(err) => {
                    tracing::warn!("error from {}: {}", peer, err);
                    None
                }
            }
        }
    }

    /// Log the connection from `peer`, refused: the first refusal since the pool was last empty
    /// warns
    fn refuse(&mut self, peer: SocketAddr) {
        let max = self.max;
        if self.refusing {
            tracing::debug!(
                "{max} TLS handshakes running (max_handshakes), closing connection from {peer}"
            );
        } else {
            tracing::warn!(
                "{max} TLS handshakes running (max_handshakes), closing connection from {peer}; \
                 further connections refused before every handshake finishes are logged at \
                 debug level"
            );
            self.refusing = true;
        }
    }
}

/// Authorizes a session's requests for the role in its client's certificate
pub(crate) struct RoleAuthorizer {
    handler: Arc<dyn AuthorizationHandler>,
    role: String,
}

impl RoleAuthorizer {
    pub(crate) fn new(handler: Arc<dyn AuthorizationHandler>, role: String) -> Self {
        Self { handler, role }
    }

    /// Asks the handler whether the role may make `request` to `unit_id`, logging a denial
    pub(crate) fn is_authorized(&self, unit_id: UnitId, request: RequestKind) -> Authorization {
        let result = self.check(unit_id, request);
        if let Authorization::Deny = result {
            tracing::warn!(
                "Role \"{}\" not authorized for request: {}",
                self.role,
                request
            );
        }
        result
    }

    fn check(&self, unit_id: UnitId, request: RequestKind) -> Authorization {
        let handler = self.handler.as_ref();
        let role = self.role.as_str();
        match request {
            RequestKind::ReadCoils(range) => handler.read_coils(unit_id, range, role),
            RequestKind::ReadDiscreteInputs(range) => {
                handler.read_discrete_inputs(unit_id, range, role)
            }
            RequestKind::ReadHoldingRegisters(range) => {
                handler.read_holding_registers(unit_id, range, role)
            }
            RequestKind::ReadInputRegisters(range) => {
                handler.read_input_registers(unit_id, range, role)
            }
            RequestKind::WriteSingleCoil(index) => handler.write_single_coil(unit_id, index, role),
            RequestKind::WriteSingleRegister(index) => {
                handler.write_single_register(unit_id, index, role)
            }
            RequestKind::WriteMultipleCoils(range) => {
                handler.write_multiple_coils(unit_id, range, role)
            }
            RequestKind::WriteMultipleRegisters(range) => {
                handler.write_multiple_registers(unit_id, range, role)
            }
        }
    }
}

/// Why the server refused a TLS connection
#[derive(Debug, Error)]
pub(crate) enum Refused {
    /// The handshake didn't produce a session
    #[error(transparent)]
    Handshake(HandshakeError),
    /// The client presented no certificate to take its role from
    #[error("no peer certificate")]
    NoPeerCertificate,
    /// The Modbus role couldn't be read from the client's certificate: its value isn't one
    /// string, or the certificate is malformed
    #[error("unable to read the Modbus role from the peer certificate: {0}")]
    Certificate(der::Error),
    /// The client's certificate doesn't give one usable role
    #[error(transparent)]
    Role(RoleError),
}

/// The one Modbus role in the certificate `cert`, given as DER
fn extract_modbus_role(cert: &[u8]) -> Result<String, Refused> {
    let roles = modbus_roles(cert).map_err(Refused::Certificate)?;
    single_role(roles.into_iter())
        .map(str::to_string)
        .map_err(Refused::Role)
}

/// The content octets of the Modbus role extension's OID, 1.3.6.1.4.1.50316.802.1 (Modbus/TCP
/// Security R-21)
const ROLE_OID: [u8; 11] = [
    0x2b, 0x06, 0x01, 0x04, 0x01, 0x83, 0x89, 0x0c, 0x86, 0x22, 0x01,
];

/// The tag of a TBSCertificate's extensions field, `[3] EXPLICIT`
const EXTENSIONS: Tag = Tag::ContextSpecific {
    constructed: true,
    number: TagNumber(3),
};

/// The value of each Modbus role extension in the certificate `cert`
///
/// TLS verification has accepted the certificate, taking its serial number, names, key and
/// algorithm parameters as opaque bytes and passing over the extensions it doesn't know. Decoding
/// any of those here could refuse a certificate it accepted, so this reads only the tags and
/// lengths that lead to the extensions, and decodes nothing but a role extension's value. It
/// doesn't validate the certificate.
fn modbus_roles(cert: &[u8]) -> der::Result<Vec<&str>> {
    AnyRef::from_der(cert)?.sequence(|cert| {
        let roles = cert.sequence(tbs_roles)?;
        cert.tlv_bytes()?; // signatureAlgorithm
        cert.tlv_bytes()?; // signatureValue
        Ok(roles)
    })
}

/// The Modbus roles in the fields of a TBSCertificate
fn tbs_roles<'a>(tbs: &mut SliceReader<'a>) -> der::Result<Vec<&'a str>> {
    let mut roles = Vec::new();
    while !tbs.is_finished() {
        let field = AnyRef::decode(tbs)?;
        if field.tag() == EXTENSIONS {
            AnyRef::from_der(field.value())?.sequence(|list| {
                while !list.is_finished() {
                    roles.extend(list.sequence(extension_role)?);
                }
                Ok::<_, der::Error>(())
            })?;
        }
    }
    Ok(roles)
}

/// The role in the fields of one Extension, if it is a Modbus role extension
fn extension_role<'a>(extension: &mut SliceReader<'a>) -> der::Result<Option<&'a str>> {
    let id = AnyRef::decode(extension)?;
    // the critical flag, which TLS verification has acted on
    if Tag::peek(extension)? == Tag::Boolean {
        extension.tlv_bytes()?;
    }
    let value = extension.decode::<&OctetStringRef>()?;
    if id.tag() != Tag::ObjectIdentifier || id.value() != ROLE_OID {
        return Ok(None);
    }
    // the value is one UTF8String (Modbus/TCP Security R-22)
    let role = value.decode_into::<Utf8StringRef<'a>>()?;
    Ok(Some(role.as_str()))
}

/// Why a certificate's Modbus roles don't give one usable role
#[derive(Debug, PartialEq, Error)]
pub(crate) enum RoleError {
    /// The certificate has no Modbus role extension
    #[error("certificate doesn't have a Modbus role extension")]
    Missing,
    /// The certificate has more than one Modbus role extension
    #[error("certificate has more than one Modbus role extension")]
    Multiple,
    /// The role contains a NUL character
    #[error("certificate's Modbus role contains a NUL character")]
    ContainsNul,
}

/// The one role among a certificate's Modbus role extensions
///
/// The whole string is the role (Modbus/TCP Security R-65). A NUL would cut it short wherever the
/// role is handed on as a C string, so such a role is refused.
fn single_role<'a, I: Iterator<Item = &'a str>>(mut roles: I) -> Result<&'a str, RoleError> {
    let role = roles.next().ok_or(RoleError::Missing)?;
    if roles.next().is_some() {
        return Err(RoleError::Multiple);
    }
    if role.contains('\0') {
        return Err(RoleError::ContainsNul);
    }
    Ok(role)
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};
    use std::time::Duration;

    use tokio::io::DuplexStream;
    use tokio::time::Instant;

    use super::*;
    use crate::common::function::FunctionCode;
    use crate::common::test_support::watchdog;
    use crate::server::handler::test_util::{Check, Recorder, Target};
    use crate::tcp::accept::test_util::PIPE;
    use crate::tcp::tls::test_util::{
        authority_server, both_versions, handshake_as_client, handshake_with, operator,
        server_config, without_a_role, ROLE,
    };
    use crate::tcp::tls::TLS_HANDSHAKE_TIMEOUT;
    use crate::types::AddressRange;

    /// The address of the peer of every connection these tests make
    const PEER: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 1);

    // catches a request checked by another function's method, or for another unit, target or role,
    // and a decision that isn't the handler's
    #[test]
    fn each_request_is_checked_by_its_method_for_the_role() {
        const RANGE: AddressRange = AddressRange {
            start: 0x10,
            count: 2,
        };
        const DENIED: &[FunctionCode] = &[
            FunctionCode::ReadDiscreteInputs,
            FunctionCode::ReadInputRegisters,
            FunctionCode::WriteSingleRegister,
            FunctionCode::WriteMultipleRegisters,
        ];
        let (range, index) = (Target::Range(RANGE), Target::Index(0x20));
        let requests = [
            (
                RequestKind::ReadCoils(RANGE),
                FunctionCode::ReadCoils,
                range,
            ),
            (
                RequestKind::ReadDiscreteInputs(RANGE),
                FunctionCode::ReadDiscreteInputs,
                range,
            ),
            (
                RequestKind::ReadHoldingRegisters(RANGE),
                FunctionCode::ReadHoldingRegisters,
                range,
            ),
            (
                RequestKind::ReadInputRegisters(RANGE),
                FunctionCode::ReadInputRegisters,
                range,
            ),
            (
                RequestKind::WriteSingleCoil(0x20),
                FunctionCode::WriteSingleCoil,
                index,
            ),
            (
                RequestKind::WriteSingleRegister(0x20),
                FunctionCode::WriteSingleRegister,
                index,
            ),
            (
                RequestKind::WriteMultipleCoils(RANGE),
                FunctionCode::WriteMultipleCoils,
                range,
            ),
            (
                RequestKind::WriteMultipleRegisters(RANGE),
                FunctionCode::WriteMultipleRegisters,
                range,
            ),
        ];
        let (handler, checks) = Recorder::denying(DENIED);
        let authorizer = RoleAuthorizer::new(handler, ROLE.to_string());
        for (request, function, target) in requests {
            let expected = if DENIED.contains(&function) {
                Authorization::Deny
            } else {
                Authorization::Allow
            };
            let unit = UnitId::new(7);
            assert_eq!(
                authorizer.is_authorized(unit, request),
                expected,
                "{request:?}"
            );
            let check = Check {
                function,
                unit,
                target,
                role: ROLE.to_string(),
            };
            assert_eq!(std::mem::take(&mut *checks.lock().unwrap()), [check]);
        }
    }

    // catches a role that is trimmed or cut at a comma
    #[test]
    fn a_single_role_is_used_whole() {
        assert_eq!(
            single_role([" operator, admin "].into_iter()),
            Ok(" operator, admin ")
        );
    }

    #[test]
    fn a_role_containing_nul_is_refused() {
        assert_eq!(
            single_role(["admin\0operator"].into_iter()),
            Err(RoleError::ContainsNul)
        );
        assert_eq!(single_role(["\0"].into_iter()), Err(RoleError::ContainsNul));
    }

    #[test]
    fn exactly_one_role_is_required() {
        assert_eq!(single_role(std::iter::empty()), Err(RoleError::Missing));
        assert_eq!(
            single_role(["operator", "admin"].into_iter()),
            Err(RoleError::Multiple)
        );
    }

    /// A DER value with the tag `tag`
    fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        match u8::try_from(content.len()) {
            Ok(len) if len < 0x80 => out.push(len),
            Ok(len) => out.extend([0x81, len]),
            Err(_) => {
                out.push(0x82);
                out.extend(u16::try_from(content.len()).unwrap().to_be_bytes());
            }
        }
        out.extend(content);
        out
    }

    fn sequence(parts: &[&[u8]]) -> Vec<u8> {
        tlv(0x30, &parts.concat())
    }

    fn oid(content: &[u8]) -> Vec<u8> {
        tlv(0x06, content)
    }

    fn utf8(text: &str) -> Vec<u8> {
        tlv(0x0c, text.as_bytes())
    }

    /// A Name with the one attribute `value`, a common name
    fn name(value: &[u8]) -> Vec<u8> {
        let common_name = oid(&[0x55, 0x04, 0x03]);
        sequence(&[&tlv(0x31, &sequence(&[&common_name, value]))])
    }

    /// The parts of a certificate that the tests vary, each already encoded
    struct Certificate {
        serial: Vec<u8>,
        subject: Vec<u8>,
        /// `None` leaves the extensions field out
        extensions: Option<Vec<Vec<u8>>>,
    }

    impl Certificate {
        fn with_extensions(extensions: &[Vec<u8>]) -> Self {
            Self {
                serial: tlv(0x02, &[0x01]),
                subject: name(&utf8("client")),
                extensions: Some(extensions.to_vec()),
            }
        }

        /// The certificate in DER, with an Ed25519 key and a signature of the right length that
        /// nothing checks
        fn der(&self) -> Vec<u8> {
            let version = tlv(0xa0, &tlv(0x02, &[0x02]));
            let ed25519 = sequence(&[&oid(&[0x2b, 0x65, 0x70])]);
            let time = tlv(0x17, b"250101000000Z");
            let key = sequence(&[&ed25519, &tlv(0x03, &[0; 33])]);
            let extensions = self.extensions.as_ref().map_or(Vec::new(), |extensions| {
                tlv(0xa3, &tlv(0x30, &extensions.concat()))
            });
            let tbs = sequence(&[
                &version,
                &self.serial,
                &ed25519,
                &name(&utf8("authority")),
                &sequence(&[&time, &time]),
                &self.subject,
                &key,
                &extensions,
            ]);
            sequence(&[&tbs, &ed25519, &tlv(0x03, &[0; 65])])
        }
    }

    /// An Extension with the OID content `id`, the encoded `critical` field, which may be
    /// absent, and the contents `value`
    fn extension(id: &[u8], critical: &[u8], value: &[u8]) -> Vec<u8> {
        sequence(&[&oid(id), critical, &tlv(0x04, value)])
    }

    /// A Modbus role extension with the contents `value`
    fn role_extension(value: &[u8]) -> Vec<u8> {
        extension(&ROLE_OID, &[], value)
    }

    /// A subjectAltName extension with the one GeneralName `general_name`
    fn subject_alt_name(general_name: &[u8]) -> Vec<u8> {
        extension(&[0x55, 0x1d, 0x11], &[], &sequence(&[general_name]))
    }

    /// The roles the walk finds in a certificate with `extensions`
    fn roles_with(extensions: &[Vec<u8>]) -> der::Result<Vec<String>> {
        roles_of(&Certificate::with_extensions(extensions))
    }

    fn roles_of(certificate: &Certificate) -> der::Result<Vec<String>> {
        let der = certificate.der();
        let roles = modbus_roles(&der)?;
        Ok(roles.into_iter().map(str::to_string).collect())
    }

    fn one_role(role: &str) -> der::Result<Vec<String>> {
        Ok(vec![role.to_string()])
    }

    // catches decoding extensions the role doesn't need: these two forms of name made the
    // lookup refuse the certificate
    #[test]
    fn the_role_is_read_beside_a_subject_alt_name_of_any_form() {
        // otherName, a user principal name
        let upn = oid(&[0x2b, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37, 0x14, 0x02, 0x03]);
        let other_name = tlv(0xa0, &[upn, tlv(0xa0, &utf8("user@example.com"))].concat());
        let before_the_role = [
            subject_alt_name(&other_name),
            role_extension(&utf8("operator")),
        ];
        assert_eq!(roles_with(&before_the_role), one_role("operator"));

        let directory_name = tlv(0xa4, &name(&utf8("directory")));
        let after_the_role = [
            role_extension(&utf8("engineer")),
            subject_alt_name(&directory_name),
        ];
        assert_eq!(roles_with(&after_the_role), one_role("engineer"));
    }

    // catches decoding the serial number, a name or another extension's OID or contents as a
    // typed value: no typed decoder takes any of these
    #[test]
    fn the_role_is_read_whatever_the_other_fields_hold() {
        let role = role_extension(&utf8("operator"));

        let mut empty_serial = Certificate::with_extensions(std::slice::from_ref(&role));
        empty_serial.serial = tlv(0x02, &[]);
        assert_eq!(roles_of(&empty_serial), one_role("operator"));

        let mut universal_string = Certificate::with_extensions(std::slice::from_ref(&role));
        universal_string.subject = name(&tlv(0x1c, &[0, 0, 0, 0x61]));
        assert_eq!(roles_of(&universal_string), one_role("operator"));

        // an OID of 40 octets whose first arc is beyond any integer type, with contents that
        // aren't DER
        let mut long_oid = [0x81; 40];
        long_oid[39] = 0x01;
        let unknown = extension(&long_oid, &[], &[0xff]);
        assert_eq!(roles_with(&[unknown, role]), one_role("operator"));
    }

    // catches a walk that expects the value right after the OID
    #[test]
    fn the_role_is_read_past_an_encoded_critical_flag() {
        let not_critical = extension(&ROLE_OID, &[0x01, 0x01, 0x00], &utf8("operator"));
        assert_eq!(roles_with(&[not_critical]), one_role("operator"));
    }

    // catches a role taken from any extension holding a string, from an OID that only starts
    // like the role's or that the role's starts with, or from a search for the role's bytes
    // anywhere in the certificate
    #[test]
    fn only_a_role_extension_in_the_extensions_list_gives_a_role() {
        let (last, prefix) = ROLE_OID.split_last().unwrap();
        let sibling = [prefix, &[last.wrapping_add(1)]].concat();
        let child = [ROLE_OID.as_slice(), &[0x01]].concat();
        let nested = role_extension(&utf8("admin"));
        assert_eq!(
            roles_with(&[
                extension(&sibling, &[], &utf8("admin")),
                extension(prefix, &[], &utf8("admin")),
                extension(&child, &[], &utf8("admin")),
                extension(&sibling, &[], &nested),
            ]),
            Ok(vec![])
        );
    }

    // catches a missing or empty extensions field taken as a malformed certificate, which
    // would report the wrong reason for a certificate without a role
    #[test]
    fn a_certificate_without_extensions_has_no_roles() {
        let mut certificate = Certificate::with_extensions(&[]);
        assert_eq!(roles_of(&certificate), Ok(vec![]));
        certificate.extensions = None;
        assert_eq!(roles_of(&certificate), Ok(vec![]));
    }

    // catches a role taken from a value that isn't exactly one UTF8String
    #[test]
    fn a_role_value_that_isnt_one_utf8_string_is_refused() {
        let printable_string = tlv(0x13, b"operator");
        roles_with(&[role_extension(&printable_string)]).unwrap_err();
        let invalid_utf8 = tlv(0x0c, &[0xff]);
        roles_with(&[role_extension(&invalid_utf8)]).unwrap_err();
        let two_strings = [utf8("operator"), utf8("admin")].concat();
        roles_with(&[role_extension(&two_strings)]).unwrap_err();
        roles_with(&[role_extension(&[])]).unwrap_err();
    }

    // catches an empty string taken for a value with no string in it
    #[test]
    fn an_empty_role_is_a_role() {
        assert_eq!(roles_with(&[role_extension(&utf8(""))]), one_role(""));
    }

    // catches a walk that stops at the first role or reports equal roles once, and roles from
    // the walk that skip the rules of `single_role`
    #[test]
    fn a_certificate_with_two_role_extensions_is_refused() {
        let role = role_extension(&utf8("operator"));
        let dns_name = tlv(0x82, b"client.example.com");
        let certificate =
            Certificate::with_extensions(&[role.clone(), subject_alt_name(&dns_name), role]);
        match extract_modbus_role(&certificate.der()) {
            Err(Refused::Role(err)) => assert_eq!(err, RoleError::Multiple),
            other => panic!("{other:?}"),
        }
    }

    /// What the server made of a connection
    #[derive(Debug, PartialEq)]
    enum Admitted {
        /// A session whose requests aren't checked
        Unchecked,
        /// A session whose requests are checked for the role
        Checked(String),
        /// Refused for the certificate's role
        RefusedRole(RoleError),
    }

    /// Run the handshake of `client` with `server` and `authorizer`, and return what the server
    /// made of it
    async fn admit(
        server: TlsServerConfig,
        authorizer: Option<Arc<dyn AuthorizationHandler>>,
        client: rustls::ClientConfig,
    ) -> Admitted {
        let (client_io, server_io) = tokio::io::duplex(PIPE);
        let (connected, admitted) = tokio::join!(
            handshake_with(client, client_io),
            server.handle_connection(handshake_timeout(), server_io, authorizer)
        );
        connected.unwrap();
        match admitted {
            Ok((_, AuthorizationType::None)) => Admitted::Unchecked,
            Ok((_, AuthorizationType::Handler(authorizer))) => Admitted::Checked(authorizer.role),
            Err(Refused::Role(err)) => Admitted::RefusedRole(err),
            Err(err) => panic!("refused: {err}"),
        }
    }

    /// A pool of at most `max` handshakes with [`server_config`], which [`handshake_as_client`]
    /// completes a handshake with
    fn pool(max: NonZeroUsize) -> Handshakes {
        Handshakes::new(server_config(MinTlsVersion::V1_2), None, max)
    }

    /// The server's and the client's end of an in-memory connection
    fn pipe() -> (DuplexStream, DuplexStream) {
        tokio::io::duplex(PIPE)
    }

    // catches a timeout made when the handshake first runs: a server that runs it in a task can
    // poll it late, and the time until then would extend the peer's hold on its place
    #[tokio::test(start_paused = true)]
    async fn the_handshake_timeout_runs_from_when_the_handshake_is_made() {
        watchdog(async {
            // a peer that never sends its ClientHello
            let (socket, _client) = pipe();
            let start = Instant::now();
            let handshake = pool(NonZeroUsize::MIN).handshake(socket, PEER);
            tokio::time::sleep(Duration::from_secs(2)).await;
            assert!(handshake.await.is_none());
            assert_eq!(start.elapsed(), TLS_HANDSHAKE_TIMEOUT);
        })
        .await;
    }

    // catches a full pool that refuses a connection without first joining a handshake that has
    // finished, and one that drops the session of the handshake it joined. The accept loop
    // joins a finished handshake first unless it finished during the loop's last look, which a
    // current-thread test can't time, so this drives the pool directly.
    #[tokio::test(start_paused = true)]
    async fn a_full_pool_joins_a_finished_handshake_for_its_session_and_starts_the_next() {
        watchdog(async {
            let mut pool = pool(NonZeroUsize::MIN);
            let (socket, client) = pipe();
            assert!(pool.accept(socket, PEER).is_none());
            let _client = handshake_as_client(client, both_versions()).await.unwrap();
            // the paused clock only moves once nothing else can run, so the handshake's task has
            // finished
            tokio::time::sleep(Duration::from_millis(1)).await;

            let (socket, client) = pipe();
            assert!(pool.accept(socket, PEER).is_some());
            // the next connection's handshake took the place
            let _client = handshake_as_client(client, both_versions()).await.unwrap();
            assert!(pool.completed().await.is_some());
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn only_an_authorizing_server_takes_the_client_role_and_requires_one() {
        watchdog(async {
            let (authorizer, _) = Recorder::denying(&[]);
            let cases = [
                (
                    Some(authorizer.clone()),
                    operator(),
                    Admitted::Checked(ROLE.to_string()),
                ),
                (
                    Some(authorizer),
                    without_a_role(),
                    Admitted::RefusedRole(RoleError::Missing),
                ),
                (None, operator(), Admitted::Unchecked),
                (None, without_a_role(), Admitted::Unchecked),
            ];
            for (authorizer, client, expected) in cases {
                assert_eq!(
                    admit(authority_server(), authorizer, client).await,
                    expected
                );
            }
        })
        .await;
    }
}
