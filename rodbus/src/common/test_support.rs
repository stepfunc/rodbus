// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::future::Future;
use std::net::SocketAddr;
use std::time::Duration;

use tokio::net::TcpListener;

use crate::common::core_test_support::{arm, WATCHDOG};
use crate::decode::{AppDecodeLevel, DecodeLevel, FrameDecodeLevel, PhysDecodeLevel};
use crate::retry::RetryStrategy;
use crate::server::{RequestHandler, ServerHandle, ServerHandlerMap};
use crate::UnitId;

/// A decode level other than [`DecodeLevel::nothing`] at every layer, so a level that loses one
/// of them on its way shows
pub(crate) fn decode_every_layer() -> DecodeLevel {
    DecodeLevel::new(
        AppDecodeLevel::DataValues,
        FrameDecodeLevel::Payload,
        PhysDecodeLevel::Data,
    )
}

/// Check that `retry` waits as the default strategy is documented to, from its first delay on
pub(crate) fn assert_default_retry(mut retry: Box<dyn RetryStrategy>) {
    let delays = [(); 6].map(|()| retry.after_failed_connect());
    assert_eq!(delays, [1, 2, 4, 8, 10, 10].map(Duration::from_secs));
    assert_eq!(retry.after_disconnect(), Duration::from_secs(1));
}

/// Run a test body, failing it if it takes longer than [`WATCHDOG`] of wall-clock time
///
/// A paused clock can't bound a test: it only advances to pending timers, so a test waiting for
/// something that never happens would hang. A thread outside the runtime measures real time, and
/// it isn't a timer, so it doesn't change when a paused clock advances.
///
/// The test fails by panicking when the runtime next polls it. A test that never yields, such as
/// one busy-looping on a current-thread runtime, is never polled again, so the thread aborts the
/// process if the test still hasn't finished a while after the watchdog expired, see [`arm`].
pub(crate) async fn watchdog<T, F: Future<Output = T>>(test: F) -> T {
    let (expired_tx, expired_rx) = tokio::sync::oneshot::channel::<()>();
    let _finished = arm(move || {
        // the test may have finished meanwhile and dropped the receiver
        let _: Result<(), ()> = expired_tx.send(());
    });
    tokio::select! {
        output = test => output,
        _ = expired_rx => panic!("the test didn't finish within {WATCHDOG:?} of wall-clock time"),
    }
}

/// Run a test on a current-thread runtime of its own with the clock paused, under a [`watchdog`]
///
/// The runtime has only the time driver: the tests run over in-memory pipes.
pub(crate) fn run_paused<T>(test: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .unwrap()
        .block_on(watchdog(test))
}

/// How a test stops a server
#[derive(Clone, Copy, Debug)]
pub(crate) enum Stop {
    Shutdown,
    DropHandle,
}

impl Stop {
    pub(crate) const ALL: [Self; 2] = [Self::Shutdown, Self::DropHandle];

    /// Stop the server through `handle`; a shutdown returns the handle, so that keeping it
    /// shows the shutdown alone stopped the server
    pub(crate) fn apply(self, handle: ServerHandle) -> Option<ServerHandle> {
        match self {
            Self::Shutdown => {
                handle.shutdown();
                Some(handle)
            }
            Self::DropHandle => None,
        }
    }
}

/// A handler that answers every request with the default exception
pub(crate) struct DefaultHandler;
impl RequestHandler for DefaultHandler {}

/// A [`DefaultHandler`] as unit 1
pub(crate) fn handlers() -> ServerHandlerMap<DefaultHandler> {
    ServerHandlerMap::single(UnitId::new(1), DefaultHandler.wrap())
}

/// A listener on a port of localhost that is free, and its address
pub(crate) async fn localhost_listener() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    (listener, addr)
}
