// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! Whether a channel may communicate: disabled, enabled, or shut down for good
//!
//! The handles set it and never wait for the task. The task reads it wherever it waits, so a
//! disable or a shutdown ends a session, a connection attempt or a retry delay without having to
//! reach the front of the handles' queue.

use std::future::Future;

use thiserror::Error;
use tokio::sync::watch;

use rodbus_core::app::Shutdown;

/// Create the run state of a channel, which starts disabled: the handles' half and the task's
pub(crate) fn run_state() -> (RunControl, RunObserver) {
    let initial = RunState {
        mode: Mode::Disabled,
        stops: 0,
    };
    let (tx, rx) = watch::channel(initial);
    let observer = RunObserver {
        inner: rx,
        seen: initial.stops,
    };
    (RunControl { inner: tx }, observer)
}

/// What stops a channel's session, or its waiting to open the next one
#[derive(Copy, Clone, Debug, PartialEq, Eq, Error)]
pub(crate) enum StopReason {
    /// the channel was disabled, and can be enabled again
    #[error("Channel was disabled")]
    Disable,
    /// the channel was shut down, or every handle was dropped
    #[error("Shutdown was requested")]
    Shutdown,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Mode {
    Disabled,
    Enabled,
    Shutdown,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct RunState {
    mode: Mode,
    /// how many times a disable found the channel enabled. It wraps, and is only ever compared
    /// for equality: a disable followed by an enable, both made before the task looks, leaves the
    /// mode as it was, and the count is what tells the task that it was asked to stop
    stops: u64,
}

/// The handles' half of a channel's run state. Dropping every clone is a shutdown
#[derive(Clone)]
pub(crate) struct RunControl {
    inner: watch::Sender<RunState>,
}

/// The task's half of a channel's run state
#[derive(Clone)]
pub(crate) struct RunObserver {
    inner: watch::Receiver<RunState>,
    /// the value of [`RunState::stops`] when the task was last allowed to run
    seen: u64,
}

impl RunControl {
    /// Let the channel run, unless it's enabled already or shut down
    pub(crate) fn enable(&self) {
        self.set(Mode::Enabled);
    }

    /// Stop whatever the channel is doing, unless it's disabled already or shut down
    pub(crate) fn disable(&self) {
        self.set(Mode::Disabled);
    }

    /// Shut the channel down for good
    pub(crate) fn shutdown(&self) {
        self.set(Mode::Shutdown);
    }

    /// The one writer of the state. Nothing leaves `Shutdown`, a mode set again changes nothing
    /// and wakes nobody, and a disable, which then always finds the channel enabled, is counted
    fn set(&self, mode: Mode) {
        self.inner.send_if_modified(|state| {
            if state.mode == Mode::Shutdown || state.mode == mode {
                return false;
            }
            if mode == Mode::Disabled {
                state.stops = state.stops.wrapping_add(1);
            }
            state.mode = mode;
            true
        });
    }

    /// True once [`Self::shutdown`] was called on any clone
    pub(crate) fn is_shutdown(&self) -> bool {
        self.inner.borrow().mode == Mode::Shutdown
    }
}

impl RunObserver {
    /// What stops the task now, if anything: a shutdown, or a disable, including one that an
    /// enable has followed since the task was last allowed to run
    pub(crate) fn stop(&self) -> Option<StopReason> {
        let state = self.get();
        match state.mode {
            Mode::Shutdown => Some(StopReason::Shutdown),
            Mode::Disabled => Some(StopReason::Disable),
            Mode::Enabled if state.stops != self.seen => Some(StopReason::Disable),
            Mode::Enabled => None,
        }
    }

    /// Wait until something stops the task, and return what [`Self::stop`] then does, without
    /// borrowing the observer
    pub(crate) fn stopped(&self) -> impl Future<Output = StopReason> + use<> {
        let mut observer = self.clone();
        async move { observer.next_stop().await }
    }

    async fn next_stop(&mut self) -> StopReason {
        loop {
            if let Some(reason) = self.stop() {
                return reason;
            }
            // fails only once every control is dropped, which `stop` then returns as a shutdown
            drop(self.inner.changed().await);
        }
    }

    /// Wait until the channel is enabled, and allow the task to run: the stops made until now
    /// are the ones it has seen. Fails once the channel is shut down
    pub(crate) async fn enabled(&mut self) -> Result<(), Shutdown> {
        loop {
            drop(
                self.inner
                    .wait_for(|state| state.mode != Mode::Disabled)
                    .await,
            );
            if self.begin() {
                return Ok(());
            }
            if self.stop() == Some(StopReason::Shutdown) {
                return Err(Shutdown);
            }
        }
    }

    /// Allow the task to run if the channel is enabled now, without waiting, as
    /// [`Self::enabled`] does: the mode and the count are read from one snapshot
    pub(crate) fn begin(&mut self) -> bool {
        let state = self.get();
        let enabled = state.mode == Mode::Enabled;
        if enabled {
            self.seen = state.stops;
        }
        enabled
    }

    /// The current state, which is shut down once every control is dropped, whatever the last
    /// value was. A copy, so nothing borrows the watch across an await or a callback
    fn get(&self) -> RunState {
        let state = *self.inner.borrow();
        // `has_changed` fails only once the watch is closed
        if self.inner.has_changed().is_err() {
            return RunState {
                mode: Mode::Shutdown,
                ..state
            };
        }
        state
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::task::Poll;

    use tokio_test::task::spawn;

    use super::*;

    /// The output of a future that must be ready when first polled
    fn now<F: Future>(future: F) -> F::Output {
        match spawn(future).poll() {
            Poll::Ready(output) => output,
            Poll::Pending => panic!("not ready"),
        }
    }

    /// A channel enabled and allowed to run
    fn running() -> (RunControl, RunObserver) {
        let (control, mut observer) = run_state();
        control.enable();
        assert_eq!(now(observer.enabled()), Ok(()));
        (control, observer)
    }

    // catches an enable that writes whatever the state is, which would restart a channel that
    // was shut down
    #[test]
    fn an_enable_after_a_shutdown_leaves_it_shut_down() {
        let (control, mut observer) = run_state();
        control.shutdown();
        control.enable();
        assert_eq!(observer.stop(), Some(StopReason::Shutdown));
        assert_eq!(now(observer.enabled()), Err(Shutdown));
        assert!(control.is_shutdown());
    }

    // catches an `enabled` that checks only the value its wait returned: the last value of a
    // watch closed while enabled satisfies that wait
    #[test]
    fn dropping_every_control_while_enabled_is_a_shutdown() {
        let (control, mut observer) = running();
        let clone = control.clone();
        drop(control);
        assert_eq!(observer.stop(), None);
        drop(clone);
        assert_eq!(now(observer.stopped()), StopReason::Shutdown);
        assert_eq!(now(observer.enabled()), Err(Shutdown));
    }

    // catches a `stopped` that reports the value its wait returned, which is `Disabled` here, and
    // a check of the value alone
    #[test]
    fn dropping_every_control_while_disabled_is_a_shutdown() {
        let (control, observer) = run_state();
        drop(control);
        assert_eq!(observer.stop(), Some(StopReason::Shutdown));
        assert_eq!(now(observer.stopped()), StopReason::Shutdown);
    }

    // catches a state without the count, which reads the same after the pair as before it, and
    // a count marked as seen where the stop is read, which would report the one disable again or
    // leave the next run stopped at once
    #[test]
    fn a_disable_then_an_enable_stops_the_run_once_and_allows_the_next() {
        let (control, mut observer) = running();
        control.disable();
        control.enable();
        assert_eq!(observer.stop(), Some(StopReason::Disable));
        assert_eq!(now(observer.stopped()), StopReason::Disable);
        assert_eq!(now(observer.stopped()), StopReason::Disable);

        assert_eq!(now(observer.enabled()), Ok(()));
        assert_eq!(observer.stop(), None);
        assert!(spawn(observer.stopped()).poll().is_pending());
    }

    // catches an `enabled` that returns for an enable a disable has already followed
    #[test]
    fn an_enable_then_a_disable_starts_nothing() {
        let (control, mut observer) = run_state();
        control.enable();
        control.disable();
        assert!(spawn(observer.enabled()).poll().is_pending());
    }

    // catches a `stop` that compares the count before the mode, which would report the disable
    // and so a channel that can be enabled again
    #[test]
    fn a_shutdown_after_a_disable_not_yet_seen_reads_as_a_shutdown() {
        let (control, observer) = running();
        control.disable();
        control.shutdown();
        assert_eq!(observer.stop(), Some(StopReason::Shutdown));
        assert_eq!(now(observer.stopped()), StopReason::Shutdown);
    }

    // catches an enable that counts as a stop, or resets a running channel
    #[test]
    fn a_redundant_enable_leaves_a_running_channel_running() {
        let (control, observer) = running();
        control.enable();
        assert_eq!(observer.stop(), None);
    }
}
