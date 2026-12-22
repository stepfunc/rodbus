// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The loop that both kinds of client run, TCP or TLS and RTU, over the connection or port each
//! opens

use std::future::Future;
use std::time::Duration;

use crate::client::run_state::StopReason;
use crate::client::task::{ClientLoop, SessionEnd};
use crate::common::phys::PhysLayer;
use crate::maybe_async::MaybeAsync;

/// What differs between the clients: how to open the connection or port, and what to tell the
/// listener and the retry strategy
pub(crate) trait Connection {
    /// The loop that runs the channel's sessions and answers its handles in between
    fn client(&mut self) -> &mut ClientLoop;

    /// Tell the listener that the channel was disabled, or shut down
    fn stopped(&mut self, reason: StopReason) -> MaybeAsync<()>;

    /// Open the connection or port and tell the listener, or fail with the delay before trying
    /// again, having told it of the failure, or with what stopped the channel meanwhile
    fn open(&mut self) -> impl Future<Output = Result<PhysLayer, OpenError>> + Send;

    /// Tell the listener that the session failed, and return the delay before opening again
    fn failed(&mut self) -> impl Future<Output = Duration> + Send;
}

/// Why [`Connection::open`] opened nothing
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum OpenError {
    /// it failed: try again after this delay
    Retry(Duration),
    /// the channel was disabled or shut down
    Stop(StopReason),
}

/// Run a channel until it's shut down, then fail everything still queued and tell the listener
///
/// A channel already shut down is never reported as disabled.
pub(crate) async fn run_connection<C: Connection>(connection: &mut C) {
    if connection.client().stop() != Some(StopReason::Shutdown) {
        run_until_shutdown(connection).await;
    }
    connection.client().shutdown().await;
    connection.stopped(StopReason::Shutdown).get().await;
}

/// Every channel starts disabled, and the listener is told that, and then of each disable that
/// stops the channel, even if an enable has followed it already
async fn run_until_shutdown<C: Connection>(connection: &mut C) {
    loop {
        connection.stopped(StopReason::Disable).get().await;
        if connection.client().wait_for_enabled().await.is_err() {
            return;
        }
        tracing::info!("channel enabled");
        if run_while_enabled(connection).await == StopReason::Shutdown {
            return;
        }
        tracing::info!("channel disabled");
    }
}

async fn run_while_enabled<C: Connection>(connection: &mut C) -> StopReason {
    loop {
        if let Err(reason) = open_and_run(connection).await {
            return reason;
        }
    }
}

/// Open the connection or port and run a session on it, then wait before the next try. `Ok` means
/// open again; `Err` is what stopped the channel meanwhile.
async fn open_and_run<C: Connection>(connection: &mut C) -> Result<(), StopReason> {
    let delay = match connection.open().await {
        Ok(phys) => {
            run_session(connection.client(), phys).await?;
            connection.failed().await
        }
        Err(OpenError::Retry(delay)) => delay,
        Err(OpenError::Stop(reason)) => return Err(reason),
    };
    connection.client().wait_to_retry(delay).await
}

/// Run a session over `phys` and close it. `Ok` means the session failed, and nothing stopped the
/// channel meanwhile: failing the session's request can call back into code that disables it.
async fn run_session(client: &mut ClientLoop, mut phys: PhysLayer) -> Result<(), StopReason> {
    match client.run(&mut phys).await {
        SessionEnd::Stopped(reason) => Err(reason),
        SessionEnd::Io(_) | SessionEnd::Fault(_) => client.stop().map_or(Ok(()), Err),
    }
}
