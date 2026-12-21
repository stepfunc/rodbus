// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! Server sessions over RTU framing

use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::Instant;

use super::harness::*;
use crate::common::frame::ReadError;
use crate::common::phys::PhysLayer;
use crate::common::test_support::{decode_every_layer, Stop};
use crate::decode::DecodeLevel;
use crate::error::Shutdown;
use crate::serial::test_util::{rtu, with_crc, TIMER_RESOLUTION};
use crate::server::control::pair;
use crate::server::handler::{RequestHandler, ServerHandlerMap};
use crate::server::task::{SessionEnd, SessionTask};
use crate::server::ServerHandle;
use crate::UnitId;

/// Closes the requests' direction of the pipe, so the session ends, then checks that the session
/// wrote nothing after the replies already read
async fn assert_nothing_more_was_sent(mut peer: tokio::io::DuplexStream) {
    peer.shutdown().await.unwrap();
    let mut rest = Vec::new();
    peer.read_to_end(&mut rest).await.unwrap();
    assert_eq!(rest, []);
}

/// An RTU session serving [`Values`] as unit 1, and the server's handle
fn rtu_values_session() -> (ServerHandle, SessionTask<Values>) {
    let (handle, control) = pair(DecodeLevel::nothing());
    let session = SessionTask::rtu(
        Arc::new(ServerHandlerMap::single(UnitId::new(1), Values.wrap())),
        crate::serial::SerialSettings::default().baud_rate,
        control,
    );
    (handle, session)
}

#[tokio::test(start_paused = true)]
async fn a_request_begun_on_a_closed_port_isnt_completed_on_the_reopened_one() {
    crate::common::test_support::watchdog(async {
        let (_handle, mut session) = rtu_values_session();
        let (first, mut first_peer) = tokio::io::duplex(64);
        let (second_tx, second_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let ended = session.run(&mut PhysLayer::new_duplex(first)).await;
            let second = second_rx.await.unwrap();
            (ended, session.run(&mut PhysLayer::new_duplex(second)).await)
        });

        // a read of the register at 0x10, split across the two ports
        let split = with_crc(&[0x01, 0x03, 0x00, 0x10, 0x00, 0x01]);
        first_peer.write_all(&split[..3]).await.unwrap();
        drop(first_peer);

        let (second, mut second_peer) = tokio::io::duplex(64);
        second_tx.send(second).unwrap();
        second_peer.write_all(&split[3..]).await.unwrap();
        // the line goes silent, so the session drops whatever it holds
        tokio::time::sleep(Duration::from_secs(1)).await;
        // the first reply is to a read of the register at 0x20, sent afterwards
        second_peer
            .write_all(&with_crc(&[0x01, 0x03, 0x00, 0x20, 0x00, 0x01]))
            .await
            .unwrap();
        let mut response = [0u8; 7];
        second_peer.read_exact(&mut response).await.unwrap();
        assert_eq!(response.to_vec(), with_crc(&[0x01, 0x03, 0x02, 0x00, 0x20]));

        assert_nothing_more_was_sent(second_peer).await;
        let (first_ended, second_ended) = task.await.unwrap();
        assert_eq!(
            first_ended,
            SessionEnd::Read(ReadError::Io(std::io::ErrorKind::UnexpectedEof))
        );
        assert_eq!(
            second_ended,
            SessionEnd::Read(ReadError::Io(std::io::ErrorKind::UnexpectedEof))
        );
    })
    .await;
}

/// Write `garbage`, then a read of the register at 0x10, and check the session answers it
async fn answers_after(peer: &mut tokio::io::DuplexStream, garbage: &[u8]) {
    let request = with_crc(&[0x01, 0x03, 0x00, 0x10, 0x00, 0x01]);
    peer.write_all(garbage).await.unwrap();
    peer.write_all(&request).await.unwrap();
    let mut response = [0u8; 7];
    peer.read_exact(&mut response).await.unwrap();
    assert_eq!(response.to_vec(), with_crc(&[0x01, 0x03, 0x02, 0x00, 0x10]));
}

#[tokio::test(start_paused = true)]
async fn an_rtu_session_answers_requests_after_bytes_that_cant_start_a_frame() {
    crate::common::test_support::watchdog(async {
        let (_handle, mut session) = rtu_values_session();
        let (local, mut peer) = tokio::io::duplex(64);
        let task =
            tokio::spawn(async move { session.run(&mut PhysLayer::new_duplex(local)).await });

        // each of these bytes is dropped on its own: the first two because 0xA5 isn't a function
        // code, the last because the read of coils it would start with the request's unit id as
        // its function code fails its CRC
        answers_after(&mut peer, &[0xA5, 0xA5, 0xA5]).await;
        // the session is still running
        answers_after(&mut peer, &[0xA5]).await;

        assert_nothing_more_was_sent(peer).await;
        assert_eq!(
            task.await.unwrap(),
            SessionEnd::Read(ReadError::Io(std::io::ErrorKind::UnexpectedEof))
        );
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn an_rtu_session_drops_a_partial_request_once_the_line_is_silent() {
    crate::common::test_support::watchdog(async {
        let (_handle, mut session) = rtu_values_session();
        let (local, mut peer) = tokio::io::duplex(64);
        let task =
            tokio::spawn(async move { session.run(&mut PhysLayer::new_duplex(local)).await });

        // a write of registers that announces a 246-byte body, which never arrives
        let partial = [0x01, 0x10, 0x00, 0x10, 0x00, 0x7B, 0xF6];
        peer.write_all(&partial).await.unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        answers_after(&mut peer, &[]).await;

        assert_nothing_more_was_sent(peer).await;
        assert_eq!(
            task.await.unwrap(),
            SessionEnd::Read(ReadError::Io(std::io::ErrorKind::UnexpectedEof))
        );
    })
    .await;
}

// catches a wait for a request that doesn't watch the stop, which only a dropped handle, by
// closing the watch, would end
#[tokio::test(start_paused = true)]
async fn a_stop_ends_an_rtu_session_waiting_for_a_request() {
    crate::common::test_support::watchdog(async {
        for stop in Stop::ALL {
            let (handle, mut session) = rtu_values_session();
            // the port stays open and quiet
            let (local, _peer) = tokio::io::duplex(64);
            let task =
                tokio::spawn(async move { session.run(&mut PhysLayer::new_duplex(local)).await });
            // let the session wait for a request first
            tokio::time::sleep(Duration::from_secs(1)).await;
            let _handle = stop.apply(handle);
            assert_eq!(task.await.unwrap(), SessionEnd::Shutdown, "{stop:?}");
        }
    })
    .await;
}

/// How long the retry sleeps below last unless something ends them
const RETRY_DELAY: Duration = Duration::from_secs(3600);

/// When the retry sleeps below get a new level or lose the handle
const DURING_THE_SLEEP: Duration = Duration::from_secs(60);

// catches a sleep that a new level ends, like a stop
#[tokio::test(start_paused = true)]
async fn a_retry_sleep_lasts_its_duration_through_a_new_level() {
    crate::common::test_support::watchdog(async {
        let (mut handle, mut session) = rtu_values_session();
        let start = tokio::time::Instant::now();
        // the task returns the handle, so it outlives the sleep
        let handle = tokio::spawn(async move {
            tokio::time::sleep(DURING_THE_SLEEP).await;
            handle.set_decode_level(decode_every_layer()).await.unwrap();
            handle
        });
        assert_eq!(session.sleep_for(RETRY_DELAY).await, Ok(()));
        // the paused clock may round the timer up to the next millisecond
        assert_eq!(start.elapsed().as_secs(), RETRY_DELAY.as_secs());
        drop(handle.await.unwrap());
    })
    .await;
}

// catches a sleep that doesn't watch the stop, which only a dropped handle would end
#[tokio::test(start_paused = true)]
async fn a_stop_ends_a_retry_sleep() {
    crate::common::test_support::watchdog(async {
        for stop in Stop::ALL {
            let (handle, mut session) = rtu_values_session();
            let start = tokio::time::Instant::now();
            // the task returns what the stop leaves of the handle, so a shutdown's handle
            // outlives the sleep
            let kept = tokio::spawn(async move {
                tokio::time::sleep(DURING_THE_SLEEP).await;
                stop.apply(handle)
            });
            assert_eq!(
                session.sleep_for(RETRY_DELAY).await,
                Err(Shutdown),
                "{stop:?}"
            );
            assert_eq!(
                start.elapsed().as_secs(),
                DURING_THE_SLEEP.as_secs(),
                "{stop:?}"
            );
            drop(kept.await.unwrap());
        }
    })
    .await;
}

/// The baud rate of the timed sessions, slow enough that t3.5 and four character times wake
/// tokio's timer at different milliseconds
const BAUD_RATE: u32 = 1200;

/// t3.5 at [`BAUD_RATE`], in whole nanoseconds
const T3_5: Duration = Duration::from_nanos(32_083_331);

/// One character time at [`BAUD_RATE`], in whole nanoseconds
const CHAR_TIME: Duration = Duration::from_nanos(9_166_666);

/// An RTU session serving [`Values`] as unit 1 over a pipe of 64 bytes each way, timed as a
/// serial line at [`BAUD_RATE`], running in the background; returns the peer
fn timed_rtu_session() -> tokio::io::DuplexStream {
    let (handle, control) = pair(DecodeLevel::nothing());
    let mut session = SessionTask::rtu(
        Arc::new(ServerHandlerMap::single(UnitId::new(1), Values.wrap())),
        BAUD_RATE,
        control,
    );
    let (local, peer) = tokio::io::duplex(64);
    tokio::spawn(async move {
        let _handle = handle;
        session
            .run(&mut PhysLayer::new_serial_duplex(local, BAUD_RATE))
            .await
    });
    peer
}

/// Read a reply, check it's `expected`, and return when its first byte and its last arrived
async fn read_reply(peer: &mut tokio::io::DuplexStream, expected: &[u8]) -> (Instant, Instant) {
    let mut reply = vec![0u8; expected.len()];
    let (first, rest) = reply.split_first_mut().unwrap();
    *first = peer.read_u8().await.unwrap();
    let started = Instant::now();
    peer.read_exact(rest).await.unwrap();
    assert_eq!(reply, expected);
    (started, Instant::now())
}

/// Check that `elapsed` is `expected`, to the timer's resolution
fn assert_waited(elapsed: Duration, expected: Duration) {
    assert!(elapsed >= expected, "{elapsed:?} < {expected:?}");
    assert!(
        elapsed <= expected.checked_add(TIMER_RESOLUTION).unwrap(),
        "{elapsed:?} > {expected:?} + {TIMER_RESOLUTION:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn an_rtu_reply_starts_once_the_line_has_been_quiet_for_t3_5_after_the_request() {
    crate::common::test_support::watchdog(async {
        let mut peer = timed_rtu_session();
        // long after the port opened, so only the request decides the wait
        tokio::time::sleep(Duration::from_millis(100)).await;

        peer.write_all(&rtu(1, &READ_REGISTER_0X10)).await.unwrap();
        let sent = Instant::now();
        let (started, _) = read_reply(&mut peer, &rtu(1, &REGISTER_0X10)).await;
        assert_waited(started.duration_since(sent), T3_5);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_second_rtu_reply_waits_t3_5_after_the_estimated_end_of_the_first() {
    crate::common::test_support::watchdog(async {
        let mut peer = timed_rtu_session();
        tokio::time::sleep(Duration::from_millis(100)).await;

        // a read of 40 registers, whose 85-byte reply is longer than the pipe, then a read of one
        let first = rtu(1, &[0x03, 0x00, 0x10, 0x00, 0x28]);
        let values = (0x10u16..0x38).flat_map(u16::to_be_bytes);
        let first_reply = rtu(1, &[0x03, 80].into_iter().chain(values).collect::<Vec<_>>());
        peer.write_all(&[first, rtu(1, &READ_REGISTER_0X10)].concat())
            .await
            .unwrap();

        // the first reply's write stalls until the peer reads, so it ends long after it started
        tokio::time::sleep(Duration::from_millis(100)).await;
        let (_, first_ended) = read_reply(&mut peer, &first_reply).await;
        let (second_started, _) = read_reply(&mut peer, &rtu(1, &REGISTER_0X10)).await;
        // its last byte is still on the line one character time per byte after its write ended
        let length = u32::try_from(first_reply.len()).unwrap();
        let on_the_line = CHAR_TIME.checked_mul(length).unwrap();
        assert_waited(
            second_started.duration_since(first_ended),
            on_the_line.checked_add(T3_5).unwrap(),
        );
    })
    .await;
}

// catches a wait that reads before it looks at the stop, where a new level the handle set
// before the stop hid it while the core ran everything the read brought, and a wait that
// doesn't watch the stop
#[tokio::test(start_paused = true)]
async fn a_stop_ends_an_rtu_session_before_input_read_after_it() {
    crate::common::test_support::watchdog(async {
        for stop in Stop::ALL {
            let writes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let (mut handle, control) = pair(DecodeLevel::nothing());
            let mut session = SessionTask::rtu(
                Arc::new(ServerHandlerMap::single(
                    UnitId::new(1),
                    CountsWrites(writes.clone()).wrap(),
                )),
                crate::serial::SerialSettings::default().baud_rate,
                control,
            );
            let (local, mut peer) = tokio::io::duplex(1024);
            let task =
                tokio::spawn(async move { session.run(&mut PhysLayer::new_duplex(local)).await });
            // let the session wait for a request first
            tokio::time::sleep(Duration::from_secs(1)).await;

            // before the session runs again: a new level set, the stop, and eight broadcast
            // writes to read
            handle.set_decode_level(decode_every_layer()).await.unwrap();
            let _handle = stop.apply(handle);
            let broadcast = rtu(0, &[0x06, 0x00, 0x10, 0x00, 0x01]);
            peer.write_all(&broadcast.repeat(8)).await.unwrap();

            assert_eq!(task.await.unwrap(), SessionEnd::Shutdown, "{stop:?}");
            assert_eq!(
                writes.load(std::sync::atomic::Ordering::SeqCst),
                0,
                "{stop:?}"
            );
        }
    })
    .await;
}

// catches a wait for a reply's gap that doesn't watch the stop, which would end the session
// only once the gap ends
#[tokio::test(start_paused = true)]
async fn a_stop_ends_an_rtu_session_waiting_for_a_reply_gap_without_the_reply() {
    crate::common::test_support::watchdog(async {
        for stop in Stop::ALL {
            // t3.5 at 300 baud is about 128 ms
            let (handle, control) = pair(DecodeLevel::nothing());
            let mut session = SessionTask::rtu(
                Arc::new(ServerHandlerMap::single(UnitId::new(1), Values.wrap())),
                300,
                control,
            );
            let (local, mut peer) = tokio::io::duplex(64);
            let task =
                tokio::spawn(async move { session.run(&mut PhysLayer::new_duplex(local)).await });
            peer.write_all(&rtu(1, &READ_REGISTER_0X10)).await.unwrap();
            tokio::time::sleep(Duration::from_millis(10)).await;
            let stopped = Instant::now();

            let _handle = stop.apply(handle);
            assert_eq!(task.await.unwrap(), SessionEnd::Shutdown, "{stop:?}");
            assert_eq!(stopped.elapsed(), Duration::ZERO, "{stop:?}");
            let mut written = Vec::new();
            peer.read_to_end(&mut written).await.unwrap();
            assert_eq!(written, [], "{stop:?}");
        }
    })
    .await;
}
