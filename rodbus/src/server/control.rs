// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The handle of a server's task, and what the task and its sessions see of it: the decode level,
//! and whether to stop
//!
//! The handle sets the state and never waits for the task. The task and each session read it
//! wherever they write or wait, so a stop or a new level doesn't have to reach the front of a
//! queue.

use std::future::Future;

use tokio::sync::watch;

use crate::decode::DecodeLevel;
use crate::error::Shutdown;

/// A server's handle and the task's half of its state, which starts at `decode`
pub(crate) fn pair(decode: DecodeLevel) -> (ServerHandle, ServerObserver) {
    let (tx, rx) = watch::channel(State {
        decode,
        stop: false,
    });
    (ServerHandle { tx }, ServerObserver { rx })
}

/// What the handle has set
#[derive(Clone, Copy, Debug)]
struct State {
    decode: DecodeLevel,
    /// set once, by [`ServerHandle::shutdown`]
    stop: bool,
}

/// Handle to the server async task. The associated task is shutdown when the handle is dropped or
/// [`ServerHandle::shutdown`] is called.
#[derive(Debug)]
pub struct ServerHandle {
    tx: watch::Sender<State>,
}

impl ServerHandle {
    /// Change the decoding level for future sessions and the active ones
    ///
    /// Each active session takes the latest level at its next step: at once while it waits for
    /// a request, or after the response it is writing. Fails once the server task and its
    /// sessions have ended.
    pub async fn set_decode_level(&mut self, level: DecodeLevel) -> Result<(), Shutdown> {
        if self.tx.is_closed() {
            return Err(Shutdown);
        }
        let changed = self.tx.send_if_modified(|state| {
            let changed = state.decode != level;
            state.decode = level;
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
        // plain `send` loses the value when no observer exists, and a second call would wake
        // every observer again
        self.tx.send_if_modified(|state| {
            let changed = !state.stop;
            state.stop = true;
            changed
        });
    }
}

/// The task's half: the level a session steps with, and the stop, which dropping the handle is
/// too
///
/// Every wait checks the current value, so a clone made after a stop, or one whose earlier
/// waits saw a change, doesn't miss it.
#[derive(Clone)]
pub(crate) struct ServerObserver {
    rx: watch::Receiver<State>,
}

impl ServerObserver {
    /// The decode level the handle set last
    pub(crate) fn decode(&self) -> DecodeLevel {
        self.rx.borrow().decode
    }

    /// True once the handle asked to stop or was dropped
    #[cfg(feature = "serial")]
    pub(crate) fn is_stopped(&self) -> bool {
        // `has_changed` fails only once the handle is gone
        self.rx.borrow().stop || self.rx.has_changed().is_err()
    }

    /// Wait until the handle asks to stop or is dropped
    pub(crate) async fn stopped(&mut self) {
        // an error means the handle is gone, which is a stop too
        drop(self.rx.wait_for(|state| state.stop).await);
    }

    /// Run `operation` to completion, unless the handle asks to stop or is dropped first, in
    /// which case it's dropped
    pub(crate) async fn until_stopped<F: Future>(&mut self, operation: F) -> Option<F::Output> {
        tokio::select! {
            biased;
            () = self.stopped() => None,
            output = operation => Some(output),
        }
    }

    /// Wait until the decode level is no longer `current` or the handle asks to stop or is
    /// dropped, and fail for the stop
    pub(crate) async fn changed_from(&mut self, current: DecodeLevel) -> Result<(), Shutdown> {
        let stop = match self
            .rx
            .wait_for(|state| state.stop || state.decode != current)
            .await
        {
            Ok(state) => state.stop,
            Err(_) => true,
        };
        // a handle that set a level and was dropped before the wait looked leaves that level as
        // the last value, which the wait returns without an error
        if stop || self.rx.has_changed().is_err() {
            return Err(Shutdown);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use tokio_test::{assert_pending, assert_ready, assert_ready_eq};

    use super::*;
    use crate::decode::AppDecodeLevel;

    /// A level other than [`DecodeLevel::nothing`]
    fn data_values() -> DecodeLevel {
        DecodeLevel::nothing().application(AppDecodeLevel::DataValues)
    }

    // catches a setter that fails for a level that doesn't change, or that succeeds once nothing
    // observes it
    #[tokio::test]
    async fn set_decode_level_publishes_the_level_until_nothing_observes_it() {
        let (mut handle, observer) = pair(DecodeLevel::nothing());
        let level = data_values();

        assert_eq!(handle.set_decode_level(level).await, Ok(()));
        assert_eq!(observer.clone().decode(), level);
        assert_eq!(handle.set_decode_level(level).await, Ok(()));

        drop(observer);
        assert_eq!(handle.set_decode_level(level).await, Err(Shutdown));
        assert_eq!(
            handle.set_decode_level(DecodeLevel::nothing()).await,
            Err(Shutdown)
        );
    }

    // catches a wait that trusts a value the closed watch still returns
    #[test]
    fn a_handle_dropped_after_setting_a_level_is_a_stop_for_a_wait_on_the_old_one() {
        let (mut handle, mut observer) = pair(DecodeLevel::nothing());
        let mut wait = tokio_test::task::spawn(observer.changed_from(DecodeLevel::nothing()));
        assert_pending!(wait.poll());

        assert_ready!(tokio_test::task::spawn(handle.set_decode_level(data_values())).poll())
            .unwrap();
        drop(handle);

        assert_ready_eq!(wait.poll(), Err(Shutdown));
    }

    // catches a stop that only a change reaches, which an observer cloned after it never sees
    #[test]
    fn an_observer_cloned_after_a_shutdown_sees_it() {
        let (handle, observer) = pair(DecodeLevel::nothing());
        handle.shutdown();
        let mut clone = observer.clone();

        assert_ready!(tokio_test::task::spawn(clone.stopped()).poll());
        assert_ready_eq!(
            tokio_test::task::spawn(clone.changed_from(DecodeLevel::nothing())).poll(),
            Err(Shutdown)
        );
        assert_ready_eq!(
            tokio_test::task::spawn(clone.until_stopped(std::future::ready(()))).poll(),
            None
        );
        // the handle outlived the shutdown
        drop(handle);
    }
}
