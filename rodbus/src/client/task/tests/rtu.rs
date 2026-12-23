// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The I/O loop over a serial line

use super::*;
use crate::common::test_support::{rtu, CHAR_TIME_AT_9600, T3_5_AT_9600};
use crate::serial::test_util::{assert_waited, TIMER_RESOLUTION};

/// The baud rate of the sessions under test
const BAUD_RATE: u32 = 9600;

impl Setup {
    pub(super) fn rtu() -> Self {
        Self::new(ClientFraming::Rtu {
            baud_rate: BAUD_RATE,
        })
    }
}

/// How long a frame of 8 bytes, as all of the tests' requests are, takes to send at [`BAUD_RATE`]
const SENDING: Duration = CHAR_TIME_AT_9600.saturating_mul(8);

/// Check that a request of 8 bytes timed out `elapsed` after it was made on a line that just
/// opened: once the gap before the request, the time to send it and [`TIMEOUT`] passed
fn assert_timed_out(elapsed: Duration) {
    // each of the two waits, for the gap and for the answer, may end a timer's resolution late
    const LATE: Duration = TIMER_RESOLUTION.saturating_mul(2);
    let expected = T3_5_AT_9600.saturating_add(SENDING).saturating_add(TIMEOUT);
    let latest = expected.saturating_add(LATE);
    assert!(elapsed >= expected, "{elapsed:?} < {expected:?}");
    assert!(elapsed <= latest, "{elapsed:?} > {latest:?}");
}

// catches a loop that takes the queue before the read, so that a late response already waiting on
// the port is read only once the next request is written, and answers it; and one that times the
// gap before a later request from anything but the session's start
#[tokio::test(start_paused = true)]
async fn a_response_waiting_on_the_port_doesnt_answer_a_request_and_the_next_waits_for_the_gap() {
    watchdog(async {
        let (channel, client_loop) = Setup::rtu().build();
        let request = read_register(&channel, 1);
        // the request is queued before the loop first runs
        tokio::task::yield_now().await;
        let mut session = Session::run(client_loop, PIPE);
        session.send(&rtu(1, &register_value(0x1111))).await;

        let written = session.expect(&rtu(1, &READ_REGISTER)).await;
        let _next = read_register(&channel, 2);
        session.send(&rtu(1, &register_value(0x2222))).await;
        assert_eq!(request.await.unwrap(), Ok(vec![Indexed::new(0x10, 0x2222)]));

        let next_written = session.expect(&rtu(2, &READ_REGISTER)).await;
        let expected = SENDING.saturating_add(T3_5_AT_9600);
        assert_waited(next_written.duration_since(written), expected);
    })
    .await;
}

// catches a loop that waits for the line to go quiet, or starts the wait for the deadline again,
// each time it reads, and one that ends the session when the silence ends a partial frame
#[tokio::test(start_paused = true)]
async fn a_request_times_out_under_continuing_noise_and_the_session_carries_on() {
    watchdog(async {
        let (channel, mut session) = Setup::rtu().spawn();
        let start = Instant::now();
        let request = {
            let request = read_register(&channel, 2);
            tokio::spawn(async move { (request.await.unwrap(), Instant::now()) })
        };
        session.read::<8>().await;
        // a read response announcing 251 bytes, then a byte every 20 ms past the deadline, so
        // the line never goes silent and the frame never completes
        session.send(&[0x02, 0x03, 0xFB]).await;
        while start.elapsed() < TIMEOUT + Duration::from_millis(200) {
            tokio::time::sleep(Duration::from_millis(20)).await;
            session.send(&[0x55]).await;
        }
        let (result, completed) = request.await.unwrap();
        assert_eq!(
            result.map_err(|err| err.kind()),
            Err(RequestErrorKind::ResponseTimeout)
        );
        // while the noise went on
        assert_timed_out(completed.duration_since(start));

        // once the line goes silent, the same session reads the next response
        tokio::time::sleep(Duration::from_secs(1)).await;
        let result = session
            .exchange(
                read_register(&channel, 2),
                &rtu(2, &READ_REGISTER),
                &rtu(2, &register_value(0x2222)),
            )
            .await;
        assert_eq!(result.unwrap(), Ok(vec![Indexed::new(0x10, 0x2222)]));
    })
    .await;
}

// catches a loop that reports a write complete from when it started, which cuts the turnaround
// delay after a broadcast short by the time it took to write
#[tokio::test(start_paused = true)]
async fn a_broadcast_that_is_slow_to_write_holds_the_next_request_for_its_whole_timeout() {
    watchdog(async {
        let (channel, mut session) = Setup::rtu().capacity(SMALL_PIPE).spawn();
        let broadcast = {
            let channel = channel.clone();
            tokio::spawn(async move {
                let param = RequestParam::new(UnitId::broadcast(), Period::saturating(TIMEOUT));
                channel
                    .write_single_register(param, Indexed::new(0x10, 0x1234))
                    .await
            })
        };
        // the pipe holds only part of the frame, so the write lasts until the peer reads it
        tokio::time::sleep(Duration::from_millis(300)).await;
        let _next = read_register(&channel, 0xFF);
        let pdu = [0x06, 0x00, 0x10, 0x12, 0x34];
        let written = session.expect(&rtu(0, &pdu)).await;

        let next_written = session.expect(&rtu(0xFF, &READ_REGISTER)).await;
        let expected = SENDING.saturating_add(TIMEOUT);
        assert_waited(next_written.duration_since(written), expected);
        assert_eq!(broadcast.await.unwrap(), Ok(Indexed::new(0x10, 0x1234)));
    })
    .await;
}

// catches a gap before a request that a stop doesn't end
#[tokio::test(start_paused = true)]
async fn a_stop_ends_the_gap_before_a_request() {
    watchdog(async {
        for reason in [StopReason::Disable, StopReason::Shutdown] {
            let (channel, session) = Setup::rtu().spawn();
            let request = read_register(&channel, 1);
            // the port just opened, so the request waits for t3.5
            tokio::time::sleep(Duration::from_millis(1)).await;
            assert_stopped_at_once(reason, &channel, session, request).await;
        }
    })
    .await;
}
