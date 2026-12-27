// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::future::Future;
use std::net::SocketAddr;

use tracing::{Instrument, Span};

use crate::server::RequestHandler;
#[cfg(doc)]
use crate::server::{ServerHandle, TcpServerHandle};
use crate::tcp::server::ServerTask as TcpServerTask;

/// A server's task, which serves nothing until it runs
///
/// [`TcpServer::bind`](crate::server::TcpServer::bind) and `RtuServer::task`, which needs the
/// `serial` feature, return it with its handle, a [`TcpServerHandle`] or a [`ServerHandle`]. Drive
/// it to completion by awaiting [`ServerTask::run`], typically from within [`tokio::spawn`]. The
/// task completes when that handle is dropped or its `shutdown` is called.
///
/// The task runs in the server's tracing span: `Modbus-Server-TCP` or `Modbus-Server-TLS` with
/// the address it listens on, or `Modbus-Server-RTU` with the serial port. To log the server
/// under a span of your own, instrument [`run`](ServerTask::run) with it.
#[must_use = "a ServerTask does nothing unless you call .run()"]
pub struct ServerTask<T: RequestHandler> {
    inner: ServerTaskInner<T>,
}

impl<T: RequestHandler> std::fmt::Debug for ServerTask<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerTask").finish_non_exhaustive()
    }
}

/// Each task observes the state its [`ServerHandle`] sets
enum ServerTaskInner<T: RequestHandler> {
    /// with the address it listens on
    Tcp(SocketAddr, Box<TcpServerTask<T>>),
    #[cfg(feature = "serial")]
    Rtu(Box<crate::serial::server::RtuServerTask<T>>),
    #[cfg(test)]
    Memory(Box<TcpServerTask<T, crate::tcp::accept::test_util::FaultyListener>>),
}

impl<T: RequestHandler> ServerTask<T> {
    pub(crate) fn tcp(listen: SocketAddr, task: TcpServerTask<T>) -> Self {
        Self {
            inner: ServerTaskInner::Tcp(listen, Box::new(task)),
        }
    }

    #[cfg(feature = "serial")]
    pub(crate) fn rtu(task: crate::serial::server::RtuServerTask<T>) -> Self {
        Self {
            inner: ServerTaskInner::Rtu(Box::new(task)),
        }
    }

    #[cfg(test)]
    pub(crate) fn memory(
        task: TcpServerTask<T, crate::tcp::accept::test_util::FaultyListener>,
    ) -> Self {
        Self {
            inner: ServerTaskInner::Memory(Box::new(task)),
        }
    }

    /// Run the server task until its handle is dropped or the handle's `shutdown` is called.
    ///
    /// It completes once every session has ended, so no handler is running or called after it. A
    /// handler that is running when the server is stopped delays it until that handler returns, and
    /// so does a session waiting to lock its handler, so don't hold a handler's lock while waiting
    /// for the task.
    pub fn run(self) -> impl Future<Output = ()> + Send
    where
        T: Send + 'static,
    {
        let Self { inner } = self;
        async move {
            // made at the first poll, so that a span instrumenting this future is its parent
            let span = inner.span();
            inner.run().instrument(span).await;
        }
    }
}

impl<T: RequestHandler> ServerTaskInner<T> {
    fn span(&self) -> Span {
        match self {
            Self::Tcp(listen, task) => task.span(*listen),
            #[cfg(test)]
            Self::Memory(_) => Span::none(),
            #[cfg(feature = "serial")]
            Self::Rtu(task) => task.span(),
        }
    }

    async fn run(self)
    where
        T: Send + 'static,
    {
        match self {
            Self::Tcp(_, task) => task.run().await,
            #[cfg(test)]
            Self::Memory(task) => task.run().await,
            #[cfg(feature = "serial")]
            Self::Rtu(mut task) => task.run().await,
        }
        tracing::info!("server shutdown");
    }
}
