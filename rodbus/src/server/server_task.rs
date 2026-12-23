// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::future::Future;

use tracing::{Instrument, Span};

use crate::server::RequestHandler;
#[cfg(doc)]
use crate::server::ServerHandle;
use crate::tcp::server::ServerTask as TcpServerTask;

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
#[must_use = "a ServerTask does nothing unless you call .run()"]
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
