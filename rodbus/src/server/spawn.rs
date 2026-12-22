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

use rodbus_core::decode::DecodeLevel;

#[cfg(feature = "serial")]
use crate::server::RtuServer;
use crate::server::{AddressFilter, RequestHandler, ServerHandle, ServerHandlerMap};
#[cfg(feature = "enable-tls")]
use crate::server::{AuthorizationHandler, TlsServerConfig};
#[cfg(feature = "enable-tls")]
use crate::tcp::server::TcpServerConnectionHandler;
use crate::tcp::server::{ServerTask as TcpServerTask, TcpOptions};

/// A server's task, which serves nothing until it runs
///
/// [`TcpServer::bind`](crate::server::TcpServer::bind) and `RtuServer::task`, which needs the
/// `serial` feature, return it with its [`ServerHandle`]. Drive it to completion by awaiting
/// [`ServerTask::run`], typically from within [`tokio::spawn`]. The task completes when the
/// associated [`ServerHandle`] is dropped or [`ServerHandle::shutdown`] is called.
///
/// The task runs in the server's tracing span: `Modbus-Server-TCP` or `Modbus-Server-TLS` with
/// the address it listens on, or `Modbus-Server-RTU` with the serial port. `bind` or `task` creates
/// it, as a child of the span that is current in that call. To log the server under a span of
/// your own, call `task` or await `bind` inside that span: one that instruments
/// [`run`](ServerTask::run) isn't its parent.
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
    ///
    /// It completes once every session has ended, so no handler is running or called after it. A
    /// handler that is running when the server is stopped delays it until that handler returns, and
    /// so does a session waiting to lock its handler, so don't hold a handler's lock while waiting
    /// for the task.
    pub fn run(self) -> impl Future<Output = ()> + Send
    where
        T: Send + 'static,
    {
        self.inner.run().instrument(self.span)
    }
}

impl<T: RequestHandler> ServerTaskInner<T> {
    async fn run(self)
    where
        T: Send + 'static,
    {
        match self {
            Self::Tcp(task) => task.run().await,
            #[cfg(test)]
            Self::Memory(task) => task.run().await,
            #[cfg(feature = "serial")]
            Self::Rtu(mut task) => task.run().await,
        }
        tracing::info!("server shutdown");
    }
}

/// The maximum number of sessions the functions below take, where zero is treated as one
fn max_sessions_from(max_sessions: usize) -> NonZeroUsize {
    NonZeroUsize::new(max_sessions).unwrap_or_else(|| {
        // the target the warning had before these functions moved here
        tracing::warn!(target: "rodbus::tcp::server", "Max sessions to 0, defaulting to 1");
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

/// Binds `addr` and spawns a TCP server, as `TcpServer::new(addr)` with these settings does
/// once bound and spawned. A `max_sessions` of zero is treated as one.
///
/// `WARNING`: This function must be called from within the context of the Tokio runtime or it will panic.
#[doc(hidden)]
pub async fn spawn_tcp_server_task<T: RequestHandler + Send + 'static>(
    max_sessions: usize,
    addr: SocketAddr,
    handlers: ServerHandlerMap<T>,
    filter: AddressFilter,
    decode: DecodeLevel,
) -> Result<ServerHandle, std::io::Error> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let (handle, task) = create_tcp_server_task(max_sessions, listener, handlers, filter, decode);
    tokio::spawn(
        task.run()
            .instrument(tracing::info_span!("Modbus-Server-TCP", "listen" = ?addr)),
    );
    Ok(handle)
}

/// Creates a TCP server task for a pre-bound listener, as `TcpServer::from_listener` with these
/// settings and `bind` do, but with no tracing span. A `max_sessions` of zero is treated as one.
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
        ..TcpOptions::new()
    };
    create_tcp(options, listener, handlers)
}

/// Spawns an RTU server task, as `RtuServer::new(path, settings)` with these settings does once
/// its task is spawned.
///
/// `WARNING`: This function must be called from within the context of the Tokio runtime or it will panic.
#[cfg(feature = "serial")]
#[doc(hidden)]
pub fn spawn_rtu_server_task<T: RequestHandler + Send + 'static>(
    path: &str,
    settings: crate::serial::SerialSettings,
    retry: Box<dyn crate::retry::RetryStrategy>,
    handlers: ServerHandlerMap<T>,
    decode: DecodeLevel,
) -> Result<ServerHandle, std::io::Error> {
    let (handle, task) = create_rtu_server_task(path, settings, retry, handlers, decode);
    tokio::spawn(
        task.run()
            .instrument(tracing::info_span!("Modbus-Server-RTU", "port" = ?path)),
    );
    Ok(handle)
}

/// Creates an RTU server task, as `RtuServer::new(path, settings)` with these settings and
/// `task` do, but with no tracing span. The port opens once the task runs.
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

/// Binds `addr` and spawns a "raw" TLS server, as `TcpServer::new(addr)` with these settings and
/// `tls(tls_config)` does once bound and spawned. A `max_sessions` of zero is treated as one.
///
/// `WARNING`: This function must be called from within the context of the Tokio runtime or it will panic.
#[cfg(feature = "enable-tls")]
#[doc(hidden)]
pub async fn spawn_tls_server_task<T: RequestHandler + Send + 'static>(
    max_sessions: usize,
    addr: SocketAddr,
    handlers: ServerHandlerMap<T>,
    tls_config: TlsServerConfig,
    filter: AddressFilter,
    decode: DecodeLevel,
) -> Result<ServerHandle, std::io::Error> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let (handle, task) =
        create_tls_server_task(max_sessions, listener, handlers, tls_config, filter, decode);
    tokio::spawn(
        task.run()
            .instrument(tracing::info_span!("Modbus-Server-TLS", "listen" = ?addr)),
    );
    Ok(handle)
}

/// Creates a "raw" TLS server task for a pre-bound listener, as `TcpServer::from_listener` with
/// these settings, `tls(tls_config)` and `bind` do, but with no tracing span. A `max_sessions`
/// of zero is treated as one.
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
        ..TcpOptions::new()
    };
    create_tcp(options, listener, handlers)
}

/// Binds `addr` and spawns a "Secure Modbus" TLS server, as `TcpServer::new(addr)` with these
/// settings and `tls_with_authorization(tls_config, auth_handler)` does once bound and spawned.
/// A `max_sessions` of zero is treated as one.
///
/// `WARNING`: This function must be called from within the context of the Tokio runtime or it will panic.
#[cfg(feature = "enable-tls")]
#[doc(hidden)]
pub async fn spawn_tls_server_task_with_authz<T: RequestHandler + Send + 'static>(
    max_sessions: usize,
    addr: SocketAddr,
    handlers: ServerHandlerMap<T>,
    auth_handler: std::sync::Arc<dyn AuthorizationHandler>,
    tls_config: TlsServerConfig,
    filter: AddressFilter,
    decode: DecodeLevel,
) -> Result<ServerHandle, std::io::Error> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let (handle, task) = create_tls_server_task_with_authz(
        max_sessions,
        listener,
        handlers,
        auth_handler,
        tls_config,
        filter,
        decode,
    );
    tokio::spawn(
        task.run()
            .instrument(tracing::info_span!("Modbus-Server-TLS", "listen" = ?addr)),
    );
    Ok(handle)
}

/// Creates a "Secure Modbus" TLS server task for a pre-bound listener, as
/// `TcpServer::from_listener` with these settings,
/// `tls_with_authorization(tls_config, auth_handler)` and `bind` do, but with no tracing span. A
/// `max_sessions` of zero is treated as one.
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
        ..TcpOptions::new()
    };
    create_tcp(options, listener, handlers)
}
