// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The I/O loop over a serial line

use super::*;
use crate::serial::test_util::{rtu, CHAR_TIME_AT_9600, T3_5_AT_9600, TIMER_RESOLUTION};

/// The baud rate of the sessions under test
const BAUD_RATE: u32 = 9600;

impl Setup {
    fn rtu() -> Self {
        Self::new(ClientFraming::Rtu {
            baud_rate: BAUD_RATE,
        })
    }
}

/// Check that a request of 8 bytes timed out `elapsed` after it was made on a line that just
/// opened: once the gap before the request, the time to send it and [`TIMEOUT`] passed
fn assert_timed_out(elapsed: Duration) {
    // each of the two waits, for the gap and for the answer, may end a timer's resolution late
    const LATE: Duration = TIMER_RESOLUTION.saturating_mul(2);
    let expected = T3_5_AT_9600
        .saturating_add(CHAR_TIME_AT_9600.saturating_mul(8))
        .saturating_add(TIMEOUT);
    let latest = expected.saturating_add(LATE);
    assert!(elapsed >= expected, "{elapsed:?} < {expected:?}");
    assert!(elapsed <= latest, "{elapsed:?} > {latest:?}");
}

// catches a loop that takes the queue before the read, so that a late response already waiting on
// the port is read only once the next request is written, and answers it
#[tokio::test(start_paused = true)]
async fn a_response_waiting_on_the_port_doesnt_answer_a_request_queued_with_it() {
    watchdog(async {
        let (channel, client_loop) = Setup::rtu().build();
        let request = read_register(&channel, 1);
        // the request is queued before the loop first runs
        tokio::task::yield_now().await;
        let mut session = Session::run(client_loop, PIPE);
        session.send(&rtu(1, &register_value(0x1111))).await;

        session.expect(&rtu(1, &READ_REGISTER)).await;
        session.send(&rtu(1, &register_value(0x2222))).await;
        assert_eq!(request.await.unwrap(), Ok(vec![Indexed::new(0x10, 0x2222)]));
    })
    .await;
}

// catches a loop that waits for the line to go quiet, or starts the wait for the deadline again,
// each time it reads
#[tokio::test(start_paused = true)]
async fn a_request_times_out_under_continuing_noise() {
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
        assert_eq!(result, Err(RequestError::ResponseTimeout));
        // while the noise went on
        assert_timed_out(completed.duration_since(start));
    })
    .await;
}
