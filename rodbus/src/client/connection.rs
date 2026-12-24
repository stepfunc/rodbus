// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The task that both kinds of client run, TCP or TLS and RTU, over the connection or port each
//! opens: what it tells its listener, asks of its retry strategy and logs, and in which order

use std::future::Future;
use std::pin::pin;
use std::time::Duration;

use crate::client::run_state::StopReason;
use crate::client::task::{ClientLoop, SessionEnd};
use crate::client::{BoxedListener, ClientState};
use crate::common::phys::PhysLayer;
use crate::retry::RetryStrategy;

/// What differs between the clients: how to open the connection or port, and which of the
/// channel's states its listener hears
pub(crate) trait Connection {
    /// What the listener is told
    type State;

    /// Open the connection or port. Dropped before it completes, it leaves nothing open
    fn open(&mut self) -> impl Future<Output = std::io::Result<PhysLayer>> + Send;

    /// What the listener is told when the channel is in `state`, if anything
    fn state(state: ClientState) -> Option<Self::State>;

    /// Log that opening failed with `err`, and that the channel waits `delay` before it tries again
    fn log_open_failed(&self, err: &std::io::Error, delay: Duration);

    /// Log that the channel waits `delay` before it opens again, after a session failed
    fn log_reopen(&self, delay: Duration);
}

/// A channel's task: it opens the connection or port, runs a session on it, and waits before it
/// opens the next
pub(crate) struct ChannelTask<C: Connection> {
    pub(crate) connection: C,
    pub(crate) retry: Box<dyn RetryStrategy>,
    /// runs the channel's sessions and answers its handles in between
    pub(crate) client_loop: ClientLoop,
    pub(crate) listener: Option<Box<dyn BoxedListener<C::State>>>,
}

impl<C: Connection> ChannelTask<C> {
    /// Run the channel until it's shut down, then fail everything still queued and tell the listener
    ///
    /// A channel already shut down is never reported as disabled.
    pub(crate) async fn run(&mut self) {
        if self.client_loop.stop() != Some(StopReason::Shutdown) {
            self.run_until_shutdown().await;
        }
        self.client_loop.shutdown().await;
        self.tell(ClientState::Shutdown).await;
    }

    /// Every channel starts disabled, and the listener is told that, and then of each disable that
    /// stops the channel, even if an enable has followed it already
    async fn run_until_shutdown(&mut self) {
        loop {
            self.tell(ClientState::Disabled).await;
            if self.client_loop.wait_for_enabled().await.is_err() {
                return;
            }
            tracing::info!("channel enabled");
            let Err(reason) = self.run_while_enabled().await;
            if reason == StopReason::Shutdown {
                return;
            }
            tracing::info!("channel disabled");
        }
    }

    /// `Err` is what stopped the channel
    async fn run_while_enabled(&mut self) -> Result<!, StopReason> {
        loop {
            let delay = self.open_and_run().await?;
            self.client_loop.wait_to_retry(delay).await?;
        }
    }

    /// Open the connection or port and run a session on it until it fails. Returns the delay
    /// before the next try; `Err` is what stopped the channel meanwhile.
    ///
    /// Requests fail with `NoConnection` while it opens. The retry strategy is reset once it's open,
    /// which for TLS is after the handshake.
    async fn open_and_run(&mut self) -> Result<Duration, StopReason> {
        self.tell(ClientState::Connecting).await;
        let (delay, state) = match self.open().await? {
            Ok(phys) => {
                self.tell(ClientState::Connected).await;
                self.retry.reset();
                let end = self.client_loop.run(phys).await;
                session_ended(&self.client_loop, end)?;
                let delay = Duration::from(self.retry.after_disconnect());
                self.connection.log_reopen(delay);
                (delay, ClientState::WaitAfterDisconnect(delay))
            }
            Err(err) => {
                let delay = Duration::from(self.retry.after_failed_connect());
                self.connection.log_open_failed(&err, delay);
                (delay, ClientState::WaitAfterFailedConnect(delay))
            }
        };
        self.tell(state).await;
        Ok(delay)
    }

    /// Open the connection or port, meanwhile failing requests with `NoConnection`. A disable or a
    /// shutdown abandons the attempt
    async fn open(&mut self) -> Result<std::io::Result<PhysLayer>, StopReason> {
        let attempt = pin!(self.connection.open());
        self.client_loop.offline_until(attempt).await
    }

    async fn tell(&mut self, state: ClientState) {
        if let (Some(listener), Some(state)) = (&mut self.listener, C::state(state)) {
            listener.update_boxed(state).await;
        }
    }
}

/// Why the session ended: `Ok` means it failed, and nothing stopped the channel meanwhile, since
/// failing the session's request can call back into code that disables it
fn session_ended(client: &ClientLoop, end: SessionEnd) -> Result<(), StopReason> {
    match end {
        SessionEnd::Stopped(reason) => Err(reason),
        SessionEnd::Io(_) | SessionEnd::Fault(_) => client.stop().map_or(Ok(()), Err),
    }
}
