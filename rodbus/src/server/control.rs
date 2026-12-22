// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The handle of a server's task, and what the task and its sessions see of it: the decode level,
//! and whether to stop
//!
//! The handle sets the level and requests the stop, and never waits for the task. The task and
//! each session look at both wherever they write or wait, so neither has to reach the front of a
//! queue. The stop is a tree: each TCP session has its own under the server's, which the server
//! requests when it evicts the session, or when it ends.

use std::future::Future;

use tokio::sync::watch;
use tokio_util::sync::{CancellationToken, DropGuard};

use rodbus_core::app::Shutdown;
use rodbus_core::decode::DecodeLevel;

/// A server's handle and the task's half of its state, whose level starts at `decode`
pub(crate) fn pair(decode: DecodeLevel) -> (ServerHandle, ServerObserver) {
    let (level, receiver) = watch::channel(decode);
    let stop = CancellationToken::new();
    let observer = ServerObserver {
        level: receiver,
        stop: stop.clone(),
    };
    (ServerHandle { level, stop }, observer)
}

/// Handle to the server async task. The associated task is shutdown when the handle is dropped or
/// [`ServerHandle::shutdown`] is called.
#[derive(Debug)]
pub struct ServerHandle {
    level: watch::Sender<DecodeLevel>,
    /// the root of the server's stops
    stop: CancellationToken,
}

impl ServerHandle {
    /// Change the decoding level for future sessions and the active ones
    ///
    /// Each active session takes the latest level at its next step: at once while it waits for
    /// a request, or after the response it is writing. Fails once the server task and its
    /// sessions have ended.
    pub async fn set_decode_level(&mut self, level: DecodeLevel) -> Result<(), Shutdown> {
        if self.level.is_closed() {
            return Err(Shutdown);
        }
        let changed = self.level.send_if_modified(|current| {
            let changed = *current != level;
            *current = level;
            changed
        });
        if changed {
            tracing::info!("changed decoding level to {:?}", level);
        }
        Ok(())
    }

    /// Begin shutting down the server task, even while the [`ServerHandle`] is still alive
    ///
    /// The listener stops accepting connections, and each active session ends at its next write
    /// or wait. A response that is partially written is abandoned.
    ///
    /// Calling this more than once, or after the task has already terminated, has no effect.
    pub fn shutdown(&self) {
        self.stop.cancel();
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The task's half: the level a session steps with, and a stop, the server's or a session's own
pub(crate) struct ServerObserver {
    level: watch::Receiver<DecodeLevel>,
    stop: CancellationToken,
}

impl ServerObserver {
    /// What a session observes: the same level, and a stop of its own under this one, which
    /// dropping the guard requests
    pub(crate) fn session(&self) -> (DropGuard, Self) {
        let stop = self.stop.child_token();
        let observer = Self {
            level: self.level.clone(),
            stop: stop.clone(),
        };
        (stop.drop_guard(), observer)
    }

    /// The decode level the handle set last, which [`Self::changed`] then waits for a change to
    pub(crate) fn decode(&mut self) -> DecodeLevel {
        *self.level.borrow_and_update()
    }

    /// True once the stop was requested
    #[cfg(feature = "serial")]
    pub(crate) fn is_stopped(&self) -> bool {
        self.stop.is_cancelled()
    }

    /// Wait until the stop is requested
    pub(crate) async fn stopped(&self) {
        self.stop.cancelled().await;
    }

    /// Run `operation` to completion, unless the stop is requested first, in which case it's
    /// dropped
    pub(crate) async fn until_stopped<F: Future>(&mut self, operation: F) -> Option<F::Output> {
        // tokio-util's `run_until_cancelled` polls the operation first, so an operation that is
        // ready would win over a stop already requested
        tokio::select! {
            biased;
            () = self.stop.cancelled() => None,
            output = operation => Some(output),
        }
    }

    /// Sleep for `duration`, unless the stop is requested first
    #[cfg(feature = "serial")]
    pub(crate) async fn sleep_for(
        &mut self,
        duration: std::time::Duration,
    ) -> Result<(), Shutdown> {
        self.until_stopped(tokio::time::sleep(duration))
            .await
            .ok_or(Shutdown)
    }

    /// Wait until the handle sets a level after the one [`Self::decode`] returned, or the stop is
    /// requested, and fail for the stop
    pub(crate) async fn changed(&mut self) -> Result<(), Shutdown> {
        tokio::select! {
            biased;
            () = self.stop.cancelled() => Err(Shutdown),
            // the watch closes only with the handle, whose drop is a stop
            changed = self.level.changed() => changed.map_err(|_| Shutdown),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::test_support::decode_every_layer;

    // catches a setter that fails for a level that doesn't change or after a shutdown that left
    // something observing it, or that succeeds once nothing observes it, an observer that loses
    // a layer of the level, and a session observer of another watch, which sees only the level
    // set before the session started
    #[tokio::test]
    async fn set_decode_level_publishes_the_level_until_nothing_observes_it() {
        let (mut handle, mut observer) = pair(DecodeLevel::nothing());
        let (_stop, mut session) = observer.session();
        let level = decode_every_layer();

        assert_eq!(handle.set_decode_level(level).await, Ok(()));
        assert_eq!(observer.decode(), level);
        assert_eq!(session.decode(), level);
        assert_eq!(handle.set_decode_level(level).await, Ok(()));
        handle.shutdown();
        assert_eq!(handle.set_decode_level(level).await, Ok(()));

        // a session outlives the task
        drop(observer);
        assert_eq!(handle.set_decode_level(level).await, Ok(()));
        drop(session);
        assert_eq!(handle.set_decode_level(level).await, Err(Shutdown));
        assert_eq!(
            handle.set_decode_level(DecodeLevel::nothing()).await,
            Err(Shutdown)
        );
    }
}
