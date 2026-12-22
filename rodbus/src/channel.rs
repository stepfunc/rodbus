// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use tokio::sync::{mpsc, oneshot};

use crate::client::run_state::{run_state, RunControl, RunObserver};
use crate::error::{RequestError, Shutdown};

/// Create a queue from a channel's handles to its task, with the channel's run state, which starts
/// disabled
///
/// It holds up to `capacity` items, clamped to what tokio supports: at least 1 and at most
/// [`tokio::sync::Semaphore::MAX_PERMITS`].
pub(crate) fn bounded<T>(capacity: usize) -> (Sender<T>, Receiver<T>) {
    let capacity = capacity.clamp(1, tokio::sync::Semaphore::MAX_PERMITS);
    let (inner, queue) = mpsc::channel(capacity);
    let (control, run) = run_state();
    (Sender { inner, control }, Receiver { run, queue })
}

/// Sending half of [`bounded`], which also enables, disables and shuts down the channel. Dropping
/// every clone shuts it down too
pub(crate) struct Sender<T> {
    inner: mpsc::Sender<T>,
    control: RunControl,
}

/// Receiving half of [`bounded`], owned by the task: two fields, so the task can wait on both at
/// once
pub(crate) struct Receiver<T> {
    /// the channel's run state, as its task observes it
    pub(crate) run: RunObserver,
    /// what the handles sent. It gives `None` once every sender is dropped, which is a shutdown
    pub(crate) queue: mpsc::Receiver<T>,
}

impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            control: self.control.clone(),
        }
    }
}

impl<T> std::fmt::Debug for Sender<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sender")
            .field("inner", &self.inner)
            .field("shutdown", &self.control.is_shutdown())
            .finish()
    }
}

impl<T> Sender<T> {
    /// The channel's run state: enables it, disables it and shuts it down
    pub(crate) fn control(&self) -> &RunControl {
        &self.control
    }

    /// Queue `value`, waiting for room. Fails once shutdown was requested
    pub(crate) async fn send(&self, value: T) -> Result<(), Shutdown> {
        // without this, a call made right after a shutdown would be accepted while the task hasn't
        // yet closed its queue
        if self.control.is_shutdown() {
            return Err(Shutdown);
        }
        self.inner.send(value).await?;
        Ok(())
    }

    /// Queue the value `build` makes if there is room now, calling `build` only then
    ///
    /// Refused with `Full` while the queue is full, and with `Closed` once shutdown was requested
    /// or the task ended.
    #[cfg(feature = "ffi")]
    pub(crate) fn try_send_with<F: FnOnce() -> T>(
        &self,
        build: F,
    ) -> Result<(), mpsc::error::TrySendError<()>> {
        // as in `send`: the task may not have closed its queue yet
        if self.control.is_shutdown() {
            return Err(mpsc::error::TrySendError::Closed(()));
        }
        self.inner.try_reserve()?.send(build());
        Ok(())
    }

    /// Wait for the reply to a request already sent, or fail with `Shutdown` if none can come
    ///
    /// The request carries the sending half of `reply`. Waiting for `reply` alone could hang once a
    /// runtime is torn down under the task: a request sent as its receiver drops can stay in the
    /// queue for as long as a handle lives (tokio-rs/tokio#7714), and its sender with it. So this
    /// waits for the queue to close too.
    pub(crate) async fn reply<R>(
        &self,
        mut reply: oneshot::Receiver<Result<R, RequestError>>,
    ) -> Result<R, RequestError> {
        tokio::select! {
            biased;
            result = &mut reply => result?,
            // the reply may have been sent since it was polled above
            () = self.inner.closed() => reply.try_recv().unwrap_or(Err(RequestError::Shutdown)),
        }
    }
}

impl<T> Receiver<T> {
    /// The next item if one is queued now, without waiting for one
    pub(crate) async fn recv_ready(&mut self) -> Option<T> {
        // `recv` polled once rather than `try_recv`, which can block the thread
        tokio::select! {
            biased;
            item = self.queue.recv() => item,
            () = std::future::ready(()) => None,
        }
    }

    pub(crate) async fn close_and_drain(&mut self) {
        self.queue.close();
        while self.queue.recv().await.is_some() {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::test_support::watchdog;

    #[test]
    fn a_capacity_of_zero_holds_one_item() {
        let (tx, _rx) = bounded::<u8>(0);
        assert_eq!(tx.inner.max_capacity(), 1);
        assert_eq!(tx.inner.try_send(1), Ok(()));
        assert_eq!(
            tx.inner.try_send(2),
            Err(tokio::sync::mpsc::error::TrySendError::Full(2))
        );
    }

    #[test]
    fn a_capacity_is_kept_up_to_the_largest_tokio_supports() {
        assert_eq!(bounded::<u8>(16).0.inner.max_capacity(), 16);
        let largest = tokio::sync::Semaphore::MAX_PERMITS;
        assert_eq!(bounded::<u8>(largest).0.inner.max_capacity(), largest);
        assert_eq!(bounded::<u8>(usize::MAX).0.inner.max_capacity(), largest);
    }

    #[tokio::test]
    async fn items_arrive_in_order() {
        let (tx, mut rx) = bounded(2);
        tx.send(1).await.unwrap();
        tx.send(2).await.unwrap();
        assert_eq!(rx.queue.recv().await, Some(1));
        assert_eq!(rx.queue.recv().await, Some(2));
        drop(tx);
        assert_eq!(rx.queue.recv().await, None);
    }

    // catches a send without the shutdown check, since the task hasn't closed its queue yet, and
    // a shutdown that only the handle it was requested on knows of
    #[tokio::test]
    async fn a_send_after_a_shutdown_on_another_clone_fails_without_queuing() {
        let (tx, mut rx) = bounded(1);
        tx.clone().control().shutdown();
        assert_eq!(tx.send(1).await, Err(Shutdown));
        assert_eq!(rx.queue.try_recv(), Err(mpsc::error::TryRecvError::Empty));
    }

    type Reply = oneshot::Sender<Result<u8, RequestError>>;

    // The runtime-teardown case: the task's receiver is dropped without a drain, then a caller
    // that had already reserved a slot publishes its request, which nothing will ever drop.
    // Catches a `reply` that waits only for the answer, which would hang here.
    #[tokio::test]
    async fn a_reply_fails_when_the_receiver_is_dropped_without_a_drain() {
        watchdog(async {
            let (tx, rx) = bounded::<Reply>(1);
            let permit = tx.inner.reserve().await.unwrap();
            drop(rx);
            let (reply, caller) = oneshot::channel();
            permit.send(reply);
            assert_eq!(tx.reply(caller).await, Err(RequestError::Shutdown));
        })
        .await;
    }

    // catches a `reply` that looks for the close first, or takes the close for the answer
    #[tokio::test]
    async fn a_reply_sent_before_the_queue_closed_is_returned() {
        watchdog(async {
            let (tx, mut rx) = bounded::<Reply>(1);
            let (reply, caller) = oneshot::channel();
            tx.send(reply).await.unwrap();
            rx.queue.recv().await.unwrap().send(Ok(7)).unwrap();
            drop(rx);
            assert_eq!(tx.reply(caller).await, Ok(7));
        })
        .await;
    }
}
