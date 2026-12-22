// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::net::SocketAddr;
use std::num::NonZeroUsize;

use tokio::net::TcpListener;

use crate::decode::DecodeLevel;
use crate::server::{AddressFilter, RequestHandler, ServerHandle, ServerHandlerMap, ServerTask};
use crate::tcp::server::TcpOptions;

/// A Modbus TCP server, or a TLS one once `tls` or `tls_with_authorization` selects it
///
/// Set the options, then [`bind`](Self::bind) the server and run the task it returns:
///
/// ```no_run
/// # use rodbus::server::*;
/// # use rodbus::*;
/// # struct Handler;
/// # impl RequestHandler for Handler {}
/// # async fn start() -> std::io::Result<()> {
/// let map = ServerHandlerMap::single(UnitId::new(1), Handler.wrap());
/// let (handle, task) = TcpServer::new("127.0.0.1:502".parse().unwrap())
///     .bind(map)
///     .await?;
/// tokio::spawn(task.run());
/// // dropping the handle shuts the server down
/// # Ok(())
/// # }
/// ```
pub struct TcpServer {
    bind: Bind,
    pub(crate) options: TcpOptions,
}

/// Where a server gets its listener
#[derive(Debug)]
enum Bind {
    /// bound when the server is
    Address(SocketAddr),
    /// already bound
    Listener(TcpListener),
}

impl TcpServer {
    /// A server that listens on `addr`, which it binds in [`bind`](Self::bind)
    pub fn new(addr: SocketAddr) -> Self {
        Self::with(Bind::Address(addr))
    }

    /// A server that accepts connections on a listener that is already bound
    pub fn from_listener(listener: TcpListener) -> Self {
        Self::with(Bind::Listener(listener))
    }

    fn with(bind: Bind) -> Self {
        Self {
            bind,
            options: TcpOptions::new(),
        }
    }

    /// Set which client addresses may connect; the server closes a connection from any other
    /// before reading from it, or starting a TLS handshake
    ///
    /// Note: defaults to [`AddressFilter::Any`]
    #[must_use]
    pub fn filter(mut self, filter: AddressFilter) -> Self {
        self.options.filter = filter;
        self
    }

    /// Set the maximum number of concurrent sessions
    ///
    /// When a new connection would exceed it, the oldest session is closed. With TLS, a
    /// connection becomes a session once its handshake completes; handshakes run one at a time,
    /// each limited to 5 seconds.
    ///
    /// Note: defaults to 16
    #[must_use]
    pub fn max_sessions(mut self, max: NonZeroUsize) -> Self {
        self.options.max_sessions = max;
        self
    }

    /// Set the decode level, which [`ServerHandle::set_decode_level`] changes later
    ///
    /// Note: defaults to [`DecodeLevel::default()`]
    #[must_use]
    pub fn decode_level(mut self, level: DecodeLevel) -> Self {
        self.options.decode = level;
        self
    }

    /// Bind the address, unless the server was given a listener, and create the server's task
    /// for `handlers`, keyed by unit ID
    ///
    /// The server accepts connections once the returned [`ServerTask`] runs, and stops when the
    /// [`ServerHandle`] is dropped or [`ServerHandle::shutdown`] is called. Fails if the address
    /// can't be bound, for example when another process already uses it.
    pub async fn bind<T: RequestHandler>(
        self,
        handlers: ServerHandlerMap<T>,
    ) -> std::io::Result<(ServerHandle, ServerTask<T>)> {
        let listener = match self.bind {
            Bind::Address(addr) => TcpListener::bind(addr).await?,
            Bind::Listener(listener) => listener,
        };
        let span = self.options.connection.span(listener.local_addr().ok());
        let (handle, task) = self.options.build(listener, handlers);
        Ok((handle, ServerTask::tcp(task, span)))
    }
}

impl std::fmt::Debug for TcpServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TcpServer")
            .field("bind", &self.bind)
            .field("mode", &format_args!("{}", self.options.connection.mode()))
            .field("filter", &self.options.filter)
            .field("max_sessions", &self.options.max_sessions)
            .field("decode", &self.options.decode)
            .finish_non_exhaustive()
    }
}
