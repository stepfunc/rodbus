// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::future::Future;
use std::io::Write;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpListener;

use crate::common::frame::{Frame, FramedReader};
use crate::common::time::MonotonicTime;
use crate::decode::{AppDecodeLevel, DecodeLevel, FrameDecodeLevel, PhysDecodeLevel};
use crate::error::FrameParseError;
use crate::retry::RetryStrategy;
use crate::server::{RequestHandler, ServerHandle, ServerHandlerMap};
use crate::types::Indexed;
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

/// Single coil writes and their bytes, from the example of MODBUS Application Protocol
/// Specification V1.1b3 6.5 with the coil both on and off
pub(crate) const SINGLE_COIL_WRITES: [(Indexed<bool>, [u8; 4]); 2] = [
    (
        Indexed {
            index: 0x00AC,
            value: true,
        },
        [0x00, 0xAC, 0xFF, 0x00],
    ),
    (
        Indexed {
            index: 0x00AC,
            value: false,
        },
        [0x00, 0xAC, 0x00, 0x00],
    ),
];

/// A single register write and its bytes, from the example of MODBUS Application Protocol
/// Specification V1.1b3 6.6
pub(crate) const SINGLE_REGISTER_WRITE: (Indexed<u16>, [u8; 4]) = (
    Indexed {
        index: 0x0001,
        value: 0x0003,
    },
    [0x00, 0x01, 0x00, 0x03],
);

/// The PDU of a read of the holding register at 0x10
pub(crate) const READ_REGISTER: [u8; 5] = [0x03, 0x00, 0x10, 0x00, 0x01];

/// The PDU of the response to [`READ_REGISTER`] when the register holds `value`
pub(crate) const fn register_value(value: u16) -> [u8; 4] {
    let [high, low] = value.to_be_bytes();
    [0x03, 0x02, high, low]
}

/// How long a test may run in wall-clock time before [`watchdog`] fails it
const WATCHDOG: Duration = Duration::from_secs(30);

/// How long a test may take to fail after [`WATCHDOG`] expires before the process is aborted
const ABORT_GRACE: Duration = Duration::from_secs(5);

/// Run a test body, failing it if it takes longer than [`WATCHDOG`] of wall-clock time
///
/// A paused clock can't bound a test: it only advances to pending timers, so a test waiting for
/// something that never happens would hang. A thread outside the runtime measures real time, and
/// it isn't a timer, so it doesn't change when a paused clock advances.
///
/// The test fails by panicking when the runtime next polls it. A test that never yields, such as
/// one busy-looping on a current-thread runtime, is never polled again, so the thread aborts the
/// process if the test still hasn't finished [`ABORT_GRACE`] after the watchdog expired.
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

/// Start the thread of a watchdog for the test running on this thread: once [`WATCHDOG`]
/// expires it calls `expired`, and it aborts the process if the test still hasn't finished
/// [`ABORT_GRACE`] later. The test finishes when the guard returned drops
pub(crate) fn arm<E: FnOnce() + Send + 'static>(expired: E) -> Finished {
    let name = std::thread::current()
        .name()
        .unwrap_or("<unnamed>")
        .to_owned();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let settled = Arc::new(AtomicBool::new(false));
    let finished = Finished {
        settled: settled.clone(),
        _wake: done_tx,
    };
    std::thread::spawn(move || {
        use std::sync::mpsc::RecvTimeoutError;
        if let Err(RecvTimeoutError::Timeout) = done_rx.recv_timeout(WATCHDOG) {
            expired();
            if let Err(RecvTimeoutError::Timeout) = done_rx.recv_timeout(ABORT_GRACE) {
                // the test may finish after the timeout, so only abort if it hasn't settled first
                if settled.swap(true, Ordering::SeqCst) {
                    return;
                }
                // the test harness captures eprintln!, and the capture is lost when aborting
                drop(writeln!(
                    std::io::stderr(),
                    "test {name} didn't finish within {WATCHDOG:?} of wall-clock time, \
                     and didn't fail within {ABORT_GRACE:?} more; aborting"
                ));
                std::process::abort();
            }
        }
    });
    finished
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

/// Settles a watchdog when the test finishes, panics or is dropped, so the watchdog thread
/// can't abort the process afterwards, then wakes the thread by dropping the sender
pub(crate) struct Finished {
    settled: Arc<AtomicBool>,
    _wake: std::sync::mpsc::Sender<()>,
}

impl Drop for Finished {
    fn drop(&mut self) {
        self.settled.store(true, Ordering::SeqCst);
    }
}

/// The framing a session runs over
#[derive(Copy, Clone, Debug, PartialEq)]
pub(crate) enum Link {
    Tcp,
    #[cfg(feature = "serial")]
    Rtu,
}

/// A frame carrying `pdu` to or from `unit` over `link`; `tx_id` is used by MBAP only
pub(crate) fn frame(link: Link, tx_id: u16, unit: u8, pdu: &[u8]) -> Vec<u8> {
    match link {
        Link::Tcp => mbap(tx_id, unit, pdu),
        #[cfg(feature = "serial")]
        Link::Rtu => crate::serial::test_util::rtu(unit, pdu),
    }
}

/// An MBAP frame carrying `pdu` to or from `unit`, with transaction id `tx_id`
pub(crate) fn mbap(tx_id: u16, unit: u8, pdu: &[u8]) -> Vec<u8> {
    let [tx_high, tx_low] = tx_id.to_be_bytes();
    // the length counts the unit id and the PDU
    let mut unit_and_pdu = vec![unit];
    unit_and_pdu.extend_from_slice(pdu);
    let [len_high, len_low] = u16::try_from(unit_and_pdu.len()).unwrap().to_be_bytes();
    let mut frame = vec![tx_high, tx_low, 0, 0, len_high, len_low];
    frame.extend_from_slice(&unit_and_pdu);
    frame
}

/// Copy as many of `bytes` as fit into `space`, as a read would; returns how many
pub(crate) fn copy_into(space: &mut [u8], bytes: &[u8]) -> usize {
    space
        .iter_mut()
        .zip(bytes)
        .map(|(dest, src)| *dest = *src)
        .count()
}

/// What `reader` produces once `bytes` arrive at `now`: each whole frame, up to the first error
///
/// Bytes past the reader's free space are read in parts, as they wait in a socket or a port's
/// receive buffer. Without bytes, the reader is only asked for a frame at `now`.
pub(crate) fn read_frames(
    reader: &mut FramedReader,
    mut bytes: &[u8],
    now: MonotonicTime,
    level: DecodeLevel,
) -> Vec<Result<Frame, FrameParseError>> {
    let mut frames = Vec::new();
    loop {
        let count = copy_into(reader.space(), bytes);
        assert!(count > 0 || bytes.is_empty(), "no space to read into");
        reader.received(count, now);
        bytes = &bytes[count..];
        while let Some(frame) = reader.next(now, level).transpose() {
            let failed = frame.is_err();
            frames.push(frame);
            if failed {
                return frames;
            }
        }
        if bytes.is_empty() {
            return frames;
        }
    }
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
