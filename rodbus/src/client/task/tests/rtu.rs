// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! Client sessions over RTU framing

use super::*;
use crate::common::frame::FrameDestination;
use crate::serial::test_util::{
    assert_waited, rtu, CHAR_TIME_AT_9600, T3_5_AT_9600, TIMER_RESOLUTION,
};

/// The baud rate of the sessions under test, and of the lines they run over
pub(super) const BAUD_RATE: u32 = 9600;

impl Setup {
    pub(super) fn rtu() -> Self {
        Self::new(ClientFraming::rtu(BAUD_RATE))
    }
}

impl Session {
    /// [`Self::expect`], returning when the bytes had all been read
    async fn expect_at(&mut self, expected: &[u8]) -> Instant {
        self.expect(expected).await;
        Instant::now()
    }
}

/// How long a frame of `length` bytes takes to send at [`BAUD_RATE`]
pub(super) fn on_the_line(length: usize) -> Duration {
    let length = u32::try_from(length).unwrap();
    CHAR_TIME_AT_9600.checked_mul(length).unwrap()
}

/// How long after a broadcast `frame` was written the client's next request may follow
fn turnaround(frame: &[u8]) -> Duration {
    on_the_line(frame.len()).checked_add(TIMEOUT).unwrap()
}

/// Check that a request of 8 bytes timed out `elapsed` after it was made on a line that just
/// opened: once [`TIMEOUT`] passed, give or take the gap before the request and the time to send
/// it
fn assert_timed_out(elapsed: Duration) {
    // each of the two waits may end a timer's resolution late
    const LATEST: Duration = TIMEOUT
        .saturating_add(T3_5_AT_9600)
        .saturating_add(CHAR_TIME_AT_9600.saturating_mul(8))
        .saturating_add(TIMER_RESOLUTION.saturating_mul(2));
    assert!(elapsed >= TIMEOUT, "{elapsed:?} < {TIMEOUT:?}");
    assert!(elapsed <= LATEST, "{elapsed:?} > {LATEST:?}");
}

#[tokio::test(start_paused = true)]
async fn an_rtu_request_that_cant_be_sent_fails_at_its_deadline() {
    a_request_that_cant_be_sent_fails_at_its_deadline(Setup::rtu()).await;
}

#[test]
fn an_rtu_frame_answers_only_from_the_same_unit() {
    // a request to a unit, and a frame read from that unit, carry its address
    let to = |unit| FrameHeader::new_rtu_header(FrameDestination::UnitId(unit));
    let unit = UnitId::new(2);
    assert!(answers(to(unit), to(unit)));
    assert!(!answers(to(UnitId::new(1)), to(unit)));
    // nothing answers a broadcast: a frame from address 0 is read as a broadcast
    let broadcast = to(UnitId::broadcast());
    assert!(!answers(
        FrameHeader::new_rtu_header(FrameDestination::Broadcast),
        broadcast
    ));
    assert!(!answers(to(UnitId::new(1)), broadcast));
}

#[tokio::test(start_paused = true)]
async fn an_rtu_response_after_bytes_that_cant_start_a_frame_is_read() {
    watchdog(async {
        let (channel, mut session) = Setup::rtu().spawn();
        let request = read_register(&channel, 2);

        session.read::<8>().await;
        // each of these bytes starts a response whose CRC fails, so each is dropped on its own: the
        // first two read as exception responses (0xA5 has the exception bit set), the last as a
        // function 0x02 response with byte count 0x03
        session.send(&[0xA5, 0xA5, 0xA5]).await;
        session.send(&rtu(2, &register_value(0x2222))).await;

        assert_eq!(request.await.unwrap(), Ok(vec![Indexed::new(0x10, 0x2222)]));
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn an_rtu_request_times_out_under_continuing_noise_and_the_session_carries_on() {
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

        // once the line goes silent, the same session reads the next response
        tokio::time::sleep(Duration::from_secs(1)).await;
        let request = read_register(&channel, 2);
        session.read::<8>().await;
        session.send(&rtu(2, &register_value(0x2222))).await;
        assert_eq!(request.await.unwrap(), Ok(vec![Indexed::new(0x10, 0x2222)]));

        drop(channel);
        assert_eq!(
            session.ended().await,
            SessionEnd::Stopped(StateChange::Shutdown)
        );
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn an_rtu_client_drops_a_partial_frame_once_the_line_is_silent() {
    watchdog(async {
        let (channel, mut session) = Setup::rtu().spawn();
        // while idle, a read response that announces more bytes than ever arrive
        session.send(&[0x02, 0x03, 0xFB]).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        let request = read_register(&channel, 2);

        session.read::<8>().await;
        session.send(&rtu(2, &register_value(0x2222))).await;

        assert_eq!(request.await.unwrap(), Ok(vec![Indexed::new(0x10, 0x2222)]));
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn an_rtu_request_answered_only_by_another_unit_times_out() {
    watchdog(async {
        let (channel, mut session) = Setup::rtu().spawn();
        let start = Instant::now();
        let request = read_register(&channel, 2);

        session.read::<8>().await;
        session.send(&rtu(1, &register_value(0x1111))).await;

        assert_eq!(request.await.unwrap(), Err(RequestError::ResponseTimeout));
        assert_timed_out(start.elapsed());
    })
    .await;
}

// Serial Line V1.02 2.1, 2.4.1: nothing answers a broadcast, and the master waits the turnaround
// delay, here the request's timeout from the end of the transmission, before its next request
#[tokio::test(start_paused = true)]
async fn a_broadcast_write_succeeds_with_what_it_wrote_once_its_timeout_passes() {
    watchdog(async {
        let (channel, mut session) = Setup::rtu().spawn();
        let param = RequestParam::new(UnitId::broadcast(), TIMEOUT);

        let request = rtu(0, &[0x05, 0x00, 0x10, 0xFF, 0x00]);
        let (result, written) = tokio::join!(
            channel.write_single_coil(param, Indexed::new(0x10, true)),
            async {
                let written = session.expect_at(&request).await;
                // a stray frame during the delay doesn't end it
                session.send(&rtu(1, &[0x05, 0x00, 0x10, 0xFF, 0x00])).await;
                written
            }
        );
        assert_eq!(result, Ok(Indexed::new(0x10, true)));
        assert_waited(written.elapsed(), turnaround(&request));

        let request = rtu(0, &[0x06, 0x00, 0x10, 0x12, 0x34]);
        let (result, written) = tokio::join!(
            channel.write_single_register(param, Indexed::new(0x10, 0x1234)),
            session.expect_at(&request)
        );
        assert_eq!(result, Ok(Indexed::new(0x10, 0x1234)));
        assert_waited(written.elapsed(), turnaround(&request));

        let coils = WriteMultiple::from(0x10, vec![true, false]).unwrap();
        let request = rtu(0, &[0x0F, 0x00, 0x10, 0x00, 0x02, 0x01, 0x01]);
        let (result, written) = tokio::join!(
            channel.write_multiple_coils(param, coils),
            session.expect_at(&request)
        );
        assert_eq!(result, Ok(AddressRange::try_from(0x10, 2).unwrap()));
        assert_waited(written.elapsed(), turnaround(&request));

        let registers = WriteMultiple::from(0x10, vec![0x1234]).unwrap();
        let request = rtu(0, &[0x10, 0x00, 0x10, 0x00, 0x01, 0x02, 0x12, 0x34]);
        let (result, written) = tokio::join!(
            channel.write_multiple_registers(param, registers),
            session.expect_at(&request)
        );
        assert_eq!(result, Ok(AddressRange::try_from(0x10, 1).unwrap()));
        assert_waited(written.elapsed(), turnaround(&request));
    })
    .await;
}

// Serial Line V1.02 2.4.1: the turnaround delay follows the broadcast, so time spent sending it
// doesn't count against it
#[tokio::test(start_paused = true)]
async fn the_next_request_waits_the_turnaround_delay_after_a_broadcast_is_sent() {
    const SENDING: Duration = Duration::from_millis(300);
    watchdog(async {
        let (channel, mut session) = Setup::rtu().capacity(SMALL_PIPE).spawn();
        let start = Instant::now();
        let write = {
            let channel = channel.clone();
            tokio::spawn(async move {
                let param = RequestParam::new(UnitId::broadcast(), TIMEOUT);
                channel
                    .write_single_register(param, Indexed::new(0x10, 0x1234))
                    .await
            })
        };
        // the pipe holds only part of the frame, so the write lasts until the peer reads it
        tokio::time::sleep(SENDING).await;
        let next = read_register(&channel, 1);
        let broadcast = rtu(0, &[0x06, 0x00, 0x10, 0x12, 0x34]);
        session.expect(&broadcast).await;

        session.expect(&rtu(1, &READ_REGISTER)).await;
        let expected = SENDING.checked_add(turnaround(&broadcast)).unwrap();
        assert_waited(start.elapsed(), expected);
        assert_eq!(write.await.unwrap(), Ok(Indexed::new(0x10, 0x1234)));
        drop(next);
    })
    .await;
}

// a read can't be broadcast, so it keeps its deadline from when it started
#[tokio::test(start_paused = true)]
async fn a_broadcast_read_that_is_slow_to_send_still_times_out_at_its_deadline() {
    watchdog(async {
        let (channel, mut session) = Setup::rtu().capacity(SMALL_PIPE).spawn();
        let start = Instant::now();
        let request = read_register(&channel, 0);
        // the pipe holds only part of the frame, so the write lasts until the peer reads it
        tokio::time::sleep(TIMEOUT / 2).await;
        session.expect(&rtu(0, &READ_REGISTER)).await;

        assert_eq!(request.await.unwrap(), Err(RequestError::ResponseTimeout));
        assert_eq!(start.elapsed(), TIMEOUT);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_broadcast_read_goes_to_address_zero_and_times_out() {
    watchdog(async {
        let (channel, mut session) = Setup::rtu().spawn();
        let start = Instant::now();
        let request = read_register(&channel, 0);

        session.expect(&rtu(0, &READ_REGISTER)).await;
        // replies partway to the deadline must not restart it
        tokio::time::sleep(TIMEOUT / 2).await;
        // a stray reply from unit 1, then a reply from address 0
        session.send(&rtu(1, &register_value(0x1111))).await;
        session.send(&rtu(0, &register_value(0x2222))).await;

        assert_eq!(request.await.unwrap(), Err(RequestError::ResponseTimeout));
        assert_timed_out(start.elapsed());
    })
    .await;
}
