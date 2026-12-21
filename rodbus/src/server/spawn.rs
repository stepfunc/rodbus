// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The task that runs a server, and the functions that created and spawned it before the
//! builders

use std::future::Future;
use std::net::SocketAddr;
use std::num::NonZeroUsize;

use tracing::{Instrument, Span};

use crate::decode::DecodeLevel;
#[cfg(feature = "serial")]
use crate::server::RtuServer;
use crate::server::{AddressFilter, RequestHandler, ServerHandle, ServerHandlerMap, TcpServer};
#[cfg(feature = "enable-tls")]
use crate::server::{AuthorizationHandler, TlsServerConfig};
use crate::tcp::server::{ServerTask as TcpServerTask, TcpOptions, TcpServerConnectionHandler};

/// A server's task, which serves nothing until it runs
///
/// [`TcpServer::bind`] and [`RtuServer::task`](crate::server::RtuServer::task) return it with
/// its [`ServerHandle`]. Drive it to completion by awaiting [`ServerTask::run`], typically from
/// within [`tokio::spawn`]. The task completes when the associated [`ServerHandle`] is dropped
/// or [`ServerHandle::shutdown`] is called.
///
/// The task runs in the server's tracing span: `Modbus-Server-TCP` or `Modbus-Server-TLS` with
/// the address it listens on, or `Modbus-Server-RTU` with the serial port. A task from one of the
/// `create_*_server_task` functions has no span, so the caller can instrument
/// [`run`](ServerTask::run) with their own.
pub struct ServerTask<T: RequestHandler> {
    inner: ServerTaskInner<T>,
    span: Span,
}

impl<T: RequestHandler> std::fmt::Debug for ServerTask<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerTask").finish_non_exhaustive()
    }
}

/// Each task observes the state its [`ServerHandle`] sets
enum ServerTaskInner<T: RequestHandler> {
    Tcp(Box<TcpServerTask<T>>),
    #[cfg(feature = "serial")]
    Rtu(Box<crate::serial::server::RtuServerTask<T>>),
    #[cfg(test)]
    Memory(Box<TcpServerTask<T, crate::tcp::accept::test_util::FaultyListener>>),
}

impl<T: RequestHandler> ServerTask<T> {
    pub(crate) fn tcp(task: TcpServerTask<T>, span: Span) -> Self {
        Self {
            inner: ServerTaskInner::Tcp(Box::new(task)),
            span,
        }
    }

    #[cfg(feature = "serial")]
    pub(crate) fn rtu(task: crate::serial::server::RtuServerTask<T>, span: Span) -> Self {
        Self {
            inner: ServerTaskInner::Rtu(Box::new(task)),
            span,
        }
    }

    #[cfg(test)]
    pub(crate) fn memory(
        task: TcpServerTask<T, crate::tcp::accept::test_util::FaultyListener>,
    ) -> Self {
        Self {
            inner: ServerTaskInner::Memory(Box::new(task)),
            span: Span::none(),
        }
    }

    /// Run the server task until the associated [`ServerHandle`] is dropped or
    /// [`ServerHandle::shutdown`] is called.
    pub fn run(self) -> impl Future<Output = ()> + Send {
        self.inner.run().instrument(self.span)
    }
}

impl<T: RequestHandler> ServerTaskInner<T> {
    async fn run(self) {
        match self {
            Self::Tcp(mut task) => task.run().await,
            #[cfg(test)]
            Self::Memory(mut task) => task.run().await,
            #[cfg(feature = "serial")]
            Self::Rtu(mut task) => task.run().await,
        }
        tracing::info!("server shutdown");
    }
}

/// The maximum number of sessions the functions below take, where zero is treated as one
fn max_sessions_from(max_sessions: usize) -> NonZeroUsize {
    NonZeroUsize::new(max_sessions).unwrap_or_else(|| {
        tracing::warn!("Max sessions to 0, defaulting to 1");
        NonZeroUsize::MIN
    })
}

/// A task without a span, as the `create_*_server_task` functions return it
fn create_tcp<T: RequestHandler>(
    options: TcpOptions,
    listener: tokio::net::TcpListener,
    handlers: ServerHandlerMap<T>,
) -> (ServerHandle, ServerTask<T>) {
    let (handle, task) = options.build(listener, handlers);
    (handle, ServerTask::tcp(task, Span::none()))
}

/// Spawns a TCP server task onto the runtime. This method can only
/// be called from within the runtime context. Use `Runtime::enter()`
/// to create a context on the current thread if necessary.
///
/// Each incoming connection will spawn a new task to handle it.
///
/// * `max_sessions` - Maximum number of concurrent sessions. When a new connection would exceed it,
///   the oldest session is closed. Zero is treated as one.
/// * `addr` - A socket address to bind to
/// * `handlers` - A map of handlers keyed by a unit id
/// * `filter` - Address filter which may be used to restrict the connecting IP address
/// * `decode` - Decode log level
///
/// `WARNING`: This function must be called from within the context of the Tokio runtime or it will panic.
#[doc(hidden)]
pub async fn spawn_tcp_server_task<T: RequestHandler>(
    max_sessions: usize,
    addr: SocketAddr,
    handlers: ServerHandlerMap<T>,
    filter: AddressFilter,
    decode: DecodeLevel,
) -> Result<ServerHandle, std::io::Error> {
    let (handle, task) = TcpServer::new(addr)
        .max_sessions(max_sessions_from(max_sessions))
        .filter(filter)
        .decode_level(decode)
        .bind(handlers)
        .await?;
    tokio::spawn(task.run());
    Ok(handle)
}

/// Creates a TCP server task for a pre-bound listener, but does **not** spawn it.
///
/// It is the caller's responsibility to run the returned [`ServerTask`] on a runtime, e.g.
/// `tokio::spawn(task.run())`. Each incoming connection will spawn a new task to handle it.
///
/// * `max_sessions` - Maximum number of concurrent sessions. When a new connection would exceed it,
///   the oldest session is closed. Zero is treated as one.
/// * `listener` - A pre-bound TCP listener
/// * `handlers` - A map of handlers keyed by a unit id
/// * `filter` - Address filter which may be used to restrict the connecting IP address
/// * `decode` - Decode log level
#[doc(hidden)]
pub fn create_tcp_server_task<T: RequestHandler>(
    max_sessions: usize,
    listener: tokio::net::TcpListener,
    handlers: ServerHandlerMap<T>,
    filter: AddressFilter,
    decode: DecodeLevel,
) -> (ServerHandle, ServerTask<T>) {
    let options = TcpOptions {
        max_sessions: max_sessions_from(max_sessions),
        filter,
        decode,
        connection: TcpServerConnectionHandler::Tcp,
    };
    create_tcp(options, listener, handlers)
}

/// Spawns a RTU server task onto the runtime.
///
/// * `path` - Path to the serial device. Generally `/dev/tty0` on Linux and `COM1` on Windows.
/// * `settings` - Serial port settings
/// * `retry` - A boxed trait object that controls when opening the serial port is retried after a failure
/// * `handlers` - A map of handlers keyed by a unit id
/// * `decode` - Decode log level
///
/// `WARNING`: This function must be called from within the context of the Tokio runtime or it will panic.
#[cfg(feature = "serial")]
#[doc(hidden)]
pub fn spawn_rtu_server_task<T: RequestHandler>(
    path: &str,
    settings: crate::serial::SerialSettings,
    retry: Box<dyn crate::retry::RetryStrategy>,
    handlers: ServerHandlerMap<T>,
    decode: DecodeLevel,
) -> Result<ServerHandle, std::io::Error> {
    let (handle, task) = RtuServer::new(path, settings)
        .retry(retry)
        .decode_level(decode)
        .task(handlers);
    tokio::spawn(task.run());
    Ok(handle)
}

/// Creates an RTU server task, but does **not** spawn it or open the serial port.
///
/// It is the caller's responsibility to run the returned [`ServerTask`] on a runtime, e.g.
/// `tokio::spawn(task.run())`.
///
/// * `path` - Path to the serial device. Generally `/dev/tty0` on Linux and `COM1` on Windows.
/// * `settings` - Serial port settings
/// * `retry` - A boxed trait object that controls when opening the serial port is retried after a failure
/// * `handlers` - A map of handlers keyed by a unit id
/// * `decode` - Decode log level
#[cfg(feature = "serial")]
#[doc(hidden)]
pub fn create_rtu_server_task<T: RequestHandler>(
    path: &str,
    settings: crate::serial::SerialSettings,
    retry: Box<dyn crate::retry::RetryStrategy>,
    handlers: ServerHandlerMap<T>,
    decode: DecodeLevel,
) -> (ServerHandle, ServerTask<T>) {
    let (handle, task) = RtuServer::new(path, settings)
        .retry(retry)
        .decode_level(decode)
        .build(handlers);
    (handle, ServerTask::rtu(task, Span::none()))
}

/// Spawns a "raw" TLS server task onto the runtime. This TLS server does NOT require that
/// the client certificate contain the Role extension and allows all operations for any authenticated
/// client.
///
/// Each incoming connection will spawn a new task to handle it.
///
/// * `max_sessions` - Maximum number of concurrent sessions. A connection becomes a session once its
///   TLS handshake completes; if that exceeds the maximum, the oldest session is closed. Handshakes
///   run one at a time, each limited to 5 seconds. Zero is treated as one.
/// * `addr` - A socket address to bind to
/// * `handlers` - A map of handlers keyed by a unit id
/// * `filter` - Address filter which may be used to restrict the connecting IP address
/// * `tls_config` - TLS configuration
/// * `decode` - Decode log level
///
/// `WARNING`: This function must be called from within the context of the Tokio runtime or it will panic.
#[cfg(feature = "enable-tls")]
#[doc(hidden)]
pub async fn spawn_tls_server_task<T: RequestHandler>(
    max_sessions: usize,
    addr: SocketAddr,
    handlers: ServerHandlerMap<T>,
    tls_config: TlsServerConfig,
    filter: AddressFilter,
    decode: DecodeLevel,
) -> Result<ServerHandle, std::io::Error> {
    let (handle, task) = TcpServer::new(addr)
        .max_sessions(max_sessions_from(max_sessions))
        .filter(filter)
        .decode_level(decode)
        .tls(tls_config)
        .bind(handlers)
        .await?;
    tokio::spawn(task.run());
    Ok(handle)
}

/// Creates a "raw" TLS server task for a pre-bound listener, but does **not** spawn it.
///
/// This TLS server does not require that the client certificate contain the Role extension and
/// allows all operations for any authenticated client. It is the caller's responsibility to run
/// the returned [`ServerTask`] on a runtime, e.g. `tokio::spawn(task.run())`.
///
/// * `max_sessions` - Maximum number of concurrent sessions. A connection becomes a session once its
///   TLS handshake completes; if that exceeds the maximum, the oldest session is closed. Handshakes
///   run one at a time, each limited to 5 seconds. Zero is treated as one.
/// * `listener` - A pre-bound TCP listener
/// * `handlers` - A map of handlers keyed by a unit id
/// * `tls_config` - TLS configuration
/// * `filter` - Address filter which may be used to restrict the connecting IP address
/// * `decode` - Decode log level
#[cfg(feature = "enable-tls")]
#[doc(hidden)]
pub fn create_tls_server_task<T: RequestHandler>(
    max_sessions: usize,
    listener: tokio::net::TcpListener,
    handlers: ServerHandlerMap<T>,
    tls_config: TlsServerConfig,
    filter: AddressFilter,
    decode: DecodeLevel,
) -> (ServerHandle, ServerTask<T>) {
    let options = TcpOptions {
        max_sessions: max_sessions_from(max_sessions),
        filter,
        decode,
        connection: TcpServerConnectionHandler::Tls(tls_config, None),
    };
    create_tcp(options, listener, handlers)
}

/// Spawns a "Secure Modbus" TLS server task onto the runtime. This TLS server requires that
/// the client certificate contain the Role extension and checks the authorization of requests against
/// the supplied handler.
///
///
/// Each incoming connection will spawn a new task to handle it.
///
/// * `max_sessions` - Maximum number of concurrent sessions. A connection becomes a session once its
///   TLS handshake completes; if that exceeds the maximum, the oldest session is closed. Handshakes
///   run one at a time, each limited to 5 seconds. Zero is treated as one.
/// * `addr` - A socket address to bind to
/// * `handlers` - A map of handlers keyed by a unit id
/// * `auth_handler` - Handler used to authorize requests
/// * `tls_config` - TLS configuration
/// * `filter` - Address filter which may be used to restrict the connecting IP address
/// * `decode` - Decode log level
///
/// `WARNING`: This function must be called from within the context of the Tokio runtime or it will panic.
#[cfg(feature = "enable-tls")]
#[doc(hidden)]
pub async fn spawn_tls_server_task_with_authz<T: RequestHandler>(
    max_sessions: usize,
    addr: SocketAddr,
    handlers: ServerHandlerMap<T>,
    auth_handler: std::sync::Arc<dyn AuthorizationHandler>,
    tls_config: TlsServerConfig,
    filter: AddressFilter,
    decode: DecodeLevel,
) -> Result<ServerHandle, std::io::Error> {
    let (handle, task) = TcpServer::new(addr)
        .max_sessions(max_sessions_from(max_sessions))
        .filter(filter)
        .decode_level(decode)
        .tls_with_authorization(tls_config, auth_handler)
        .bind(handlers)
        .await?;
    tokio::spawn(task.run());
    Ok(handle)
}

/// Creates a "Secure Modbus" TLS server task for a pre-bound listener, but does **not** spawn it.
///
/// This TLS server requires that the client certificate contain the Role extension and checks the
/// authorization of requests against the supplied handler. It is the caller's responsibility to
/// run the returned [`ServerTask`] on a runtime, e.g. `tokio::spawn(task.run())`.
///
/// * `max_sessions` - Maximum number of concurrent sessions. A connection becomes a session once its
///   TLS handshake completes; if that exceeds the maximum, the oldest session is closed. Handshakes
///   run one at a time, each limited to 5 seconds. Zero is treated as one.
/// * `listener` - A pre-bound TCP listener
/// * `handlers` - A map of handlers keyed by a unit id
/// * `auth_handler` - Handler used to authorize requests
/// * `tls_config` - TLS configuration
/// * `filter` - Address filter which may be used to restrict the connecting IP address
/// * `decode` - Decode log level
#[cfg(feature = "enable-tls")]
#[doc(hidden)]
pub fn create_tls_server_task_with_authz<T: RequestHandler>(
    max_sessions: usize,
    listener: tokio::net::TcpListener,
    handlers: ServerHandlerMap<T>,
    auth_handler: std::sync::Arc<dyn AuthorizationHandler>,
    tls_config: TlsServerConfig,
    filter: AddressFilter,
    decode: DecodeLevel,
) -> (ServerHandle, ServerTask<T>) {
    let options = TcpOptions {
        max_sessions: max_sessions_from(max_sessions),
        filter,
        decode,
        connection: TcpServerConnectionHandler::Tls(tls_config, Some(auth_handler)),
    };
    create_tcp(options, listener, handlers)
}
