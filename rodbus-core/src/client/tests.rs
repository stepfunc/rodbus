// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The client core over its harness, and its tokens driven by hand: what each poll offers, when,
//! and which requests it completes

use ::core::num::NonZeroUsize;
use ::core::time::Duration;

use super::*;
use crate::app::error::{AduParseError, FrameParseError, RequestErrorDetail};
use crate::app::exception::ExceptionCode;
use crate::app::period::Period;
use crate::app::types::UnitId;
use crate::driver::{EndReason, Fault, MonotonicTime, Read, Wait};
use crate::test_support::{at, fill, mbap, register_value, READ_REGISTER};

/// What a poll offered, to compare
#[derive(Debug, PartialEq)]
enum Polled {
    Transmit(Vec<u8>),
    Read {
        has_room: bool,
        deadline: Option<MonotonicTime>,
    },
    Until(MonotonicTime),
    Close(Fault),
}

impl From<Action<'_, Recorded>> for Polled {
    fn from(action: Action<'_, Recorded>) -> Self {
        match action {
            Action::Transmit { tx } => Polled::Transmit(tx.chunk().to_vec()),
            Action::Wait {
                wait: Wait::Read { read, deadline },
            } => Polled::Read {
                has_room: read.has_room(),
                deadline,
            },
            Action::Wait {
                wait: Wait::Until { deadline },
            } => Polled::Until(deadline),
            Action::Close { fault } => Polled::Close(fault),
        }
    }
}

/// A wait with room for a request and nothing due
const IDLE: Polled = Polled::Read {
    has_room: true,
    deadline: None,
};

/// A wait for the answer to a request until `deadline`
fn waits_until(deadline: MonotonicTime) -> Polled {
    Polled::Read {
        has_room: false,
        deadline: Some(deadline),
    }
}

/// What `client` offers when polled at `now`
fn poll(client: &mut Client<Recorded>, now: MonotonicTime) -> Polled {
    client.poll(now).into()
}

/// Hand `client` a request it has room for
fn send(client: &mut Client<Recorded>, request: Request<Recorded>) {
    assert!(client.send(request).is_ok(), "no room");
}

/// Write the request `client` offers at `offered`, which completes at `written`
fn write(client: &mut Client<Recorded>, offered: MonotonicTime, written: MonotonicTime) {
    match client.poll(offered) {
        Action::Transmit { tx } => tx.written(written),
        other => panic!("expected a request, got {:?}", Polled::from(other)),
    }
}

/// The read `client` offers when polled at `now`
fn wait_to_read(client: &mut Client<Recorded>, now: MonotonicTime) -> Read<'_, Client<Recorded>> {
    match client.poll(now) {
        Action::Wait {
            wait: Wait::Read { read, .. },
        } => read,
        other => panic!("expected a read, got {:?}", Polled::from(other)),
    }
}

/// Poll `client` at `polled` for a read, which completes with `bytes` at `completed`
fn feed(
    client: &mut Client<Recorded>,
    bytes: &[u8],
    polled: MonotonicTime,
    completed: MonotonicTime,
) {
    assert_eq!(
        fill(wait_to_read(client, polled), bytes, completed),
        bytes.len()
    );
}

// catches room for a request read before the poll that frees it, which leaves a queued request
// waiting for something else to wake the I/O loop, and transaction ids that don't count up from 0
#[test]
fn a_queued_request_is_written_as_soon_as_the_one_before_it_is_answered() {
    let reads = Reads::new();
    let mut harness = Harness::new(Client::tcp(None, NonZeroUsize::MIN));
    harness.send(read(&reads, 1));
    harness.send(read(&reads, 2));
    assert_eq!(harness.take_written(), mbap(0, 1, &READ_REGISTER));

    harness.receive(&mbap(0, 1, &register_value(0x1111)));
    assert_eq!(reads.take(), [holds(0x1111)]);
    assert_eq!(harness.take_written(), mbap(1, 2, &READ_REGISTER));
}

// catches the same after a timeout, and a deadline that's missed or taken early
#[test]
fn a_queued_request_is_written_as_soon_as_the_one_before_it_times_out() {
    let reads = Reads::new();
    let mut harness = Harness::new(Client::tcp(None, NonZeroUsize::MIN));
    harness.send(read(&reads, 1));
    harness.send(read(&reads, 2));
    harness.take_written();

    harness.advance(TIMEOUT.checked_sub(INSTANT).unwrap());
    assert_eq!(reads.take(), []);
    assert_eq!(harness.take_written(), []);

    harness.advance(INSTANT);
    assert_eq!(reads.take(), [Err(TIMED_OUT)]);
    assert_eq!(harness.take_written(), mbap(1, 2, &READ_REGISTER));
}

// catches a poll that runs the deadline before it processes what was read, which times out a
// request whose answer arrived in time
#[test]
fn an_answer_read_wins_over_a_deadline_due_at_the_same_poll() {
    let reads = Reads::new();
    let mut client = Client::tcp(None, NonZeroUsize::MIN);
    send(&mut client, read(&reads, 1));
    write(&mut client, at(0), at(0));

    let answer = mbap(0, 1, &register_value(0x1111));
    feed(&mut client, &answer, at(0), at(1000));
    assert_eq!(poll(&mut client, at(2000)), IDLE);
    assert_eq!(reads.take(), [holds(0x1111)]);
}

// catches a poll that runs the deadline between the frames it processes, transaction ids compared
// in part, the first frame's differing only in its high byte, and units that aren't compared
#[test]
fn an_answer_read_behind_other_frames_completes_at_the_deadline() {
    let reads = Reads::new();
    let mut client = Client::tcp(None, NonZeroUsize::MIN);
    send(&mut client, read(&reads, 1));
    write(&mut client, at(0), at(0));

    let other_transaction = mbap(0x0100, 1, &register_value(0x1111));
    let other_unit = mbap(0, 2, &register_value(0x1111));
    let answer = mbap(0, 1, &register_value(0x2222));
    let frames = [other_transaction, other_unit, answer].concat();
    feed(&mut client, &frames, at(0), at(1000));
    assert_eq!(poll(&mut client, at(1000)), IDLE);
    assert_eq!(reads.take(), [holds(0x2222)]);
}

// catches a deadline counted from when the request was made or offered rather than written
#[test]
fn the_response_timeout_starts_when_the_request_was_written() {
    let mut client = Client::tcp(None, NonZeroUsize::MIN);
    send(&mut client, read(&Reads::new(), 1));
    write(&mut client, at(0), at(5000));
    assert_eq!(poll(&mut client, at(5000)), waits_until(at(6000)));
}

// catches a timeout rounded to a whole millisecond, or to anything Tokio's timer needs
#[test]
fn a_response_timeout_is_kept_to_the_nanosecond() {
    let timeout = Period::saturating(Duration::from_nanos(1_000_001));
    let mut client = Client::tcp(None, NonZeroUsize::MIN);
    send(&mut client, read_within(&Reads::new(), 1, timeout));
    write(&mut client, at(5), at(5));
    let deadline = MonotonicTime::from_elapsed(Duration::from_nanos(6_000_001));
    assert_eq!(poll(&mut client, at(5)), waits_until(deadline));
}

// catches a deadline too far ahead to represent that falls back to one already due
#[test]
fn a_request_whose_deadline_cant_be_represented_waits_without_one() {
    let mut client = Client::tcp(None, NonZeroUsize::MIN);
    let timeout = Period::saturating(Duration::MAX);
    send(&mut client, read_within(&Reads::new(), 1, timeout));
    write(&mut client, at(0), at(1));
    let waits = Polled::Read {
        has_room: false,
        deadline: None,
    };
    assert_eq!(poll(&mut client, at(1)), waits);
}

// catches a request that counts as sent once it's offered, so one whose write was dropped is
// never written, or times out
#[test]
fn a_request_whose_write_was_dropped_is_offered_again() {
    let reads = Reads::new();
    let mut client = Client::tcp(None, NonZeroUsize::MIN);
    send(&mut client, read(&reads, 1));

    let request = Polled::Transmit(mbap(0, 1, &READ_REGISTER));
    assert_eq!(poll(&mut client, at(0)), request);
    assert_eq!(poll(&mut client, at(5000)), request);
    assert_eq!(reads.take(), []);
}

// catches a request taken while another is staged or sent, which would drop one of them, and one
// completed rather than handed back
#[test]
fn a_request_is_handed_back_while_another_is_staged_or_sent() {
    let reads = Reads::new();
    let mut client = Client::tcp(None, NonZeroUsize::MIN);
    assert_eq!(poll(&mut client, at(0)), IDLE);
    send(&mut client, read(&reads, 1));

    let refused = client.send(read(&reads, 2)).err().unwrap();
    write(&mut client, at(0), at(0));
    let refused = client.send(refused).err().unwrap();
    assert_eq!(refused.id, UnitId::new(2));
    assert_eq!(reads.take(), []);

    feed(
        &mut client,
        &mbap(0, 1, &register_value(0x1111)),
        at(0),
        at(0),
    );
    assert_eq!(poll(&mut client, at(0)), IDLE);
    assert_eq!(reads.take(), [holds(0x1111)]);
    // the refused request took no transaction id
    send(&mut client, refused);
    let request = Polled::Transmit(mbap(1, 2, &READ_REGISTER));
    assert_eq!(poll(&mut client, at(0)), request);
}

// catches a reader that drops a partial frame when a request is written, as an RTU one does, which
// takes the rest of the frame for the header of another
#[test]
fn a_late_answer_that_arrives_around_a_tcp_request_is_read_whole_and_skipped() {
    let reads = Reads::new();
    let mut client = Client::tcp(None, NonZeroUsize::MIN);
    send(&mut client, read(&reads, 1));
    write(&mut client, at(0), at(0));
    assert_eq!(poll(&mut client, at(1000)), IDLE);
    assert_eq!(reads.take(), [Err(TIMED_OUT)]);

    let late = mbap(0, 1, &register_value(0x1111));
    // the whole header and part of the PDU
    let (head, tail) = late.split_at_checked(9).unwrap();
    feed(&mut client, head, at(1000), at(1000));
    send(&mut client, read(&reads, 1));
    write(&mut client, at(1000), at(1000));

    let answer = mbap(1, 1, &register_value(0x2222));
    feed(&mut client, &[tail, &answer].concat(), at(1000), at(1001));
    assert_eq!(poll(&mut client, at(1001)), IDLE);
    assert_eq!(reads.take(), [holds(0x2222)]);
}

// catches a count that isn't of consecutive timeouts, that only some answers reset or a frame that
// answers nothing does, or that is off by one from the limit; and a last request that fails before
// the session ends, or with another error than its timeout
#[test]
fn the_session_closes_once_its_limit_of_consecutive_timeouts_is_reached() {
    let reads = Reads::new();
    let mut harness = Harness::new(Client::tcp(NonZeroUsize::new(2), NonZeroUsize::MIN));

    // an exception is an answer, and so is a response the request refuses: here one that counts
    // three bytes of values and holds two
    let exception = RequestErrorDetail::Exception(ExceptionCode::IllegalDataAddress).into();
    let refused = AduParseError::InsufficientBytesForByteCount(3, 2);
    let answers = [
        (vec![0x03, 0x02, 0x11, 0x11], holds(0x1111)),
        (vec![0x83, 0x02], Err(exception)),
        (
            vec![0x03, 0x03, 0x11, 0x11],
            Err(RequestErrorDetail::BadResponse(refused).into()),
        ),
    ];
    for (tx_id, (answer, result)) in [1, 3, 5].into_iter().zip(answers) {
        harness.send(read(&reads, 1));
        harness.advance(TIMEOUT);
        harness.send(read(&reads, 1));
        harness.receive(&mbap(tx_id, 1, &answer));
        assert_eq!(reads.take(), [Err(TIMED_OUT), result]);
    }

    harness.send(read(&reads, 1));
    harness.advance(TIMEOUT);
    // a late answer isn't one
    harness.receive(&mbap(6, 1, &register_value(0x1111)));
    assert_eq!(harness.closed(), None);
    harness.send(read(&reads, 1));
    // nor is a frame from another transaction, or from another unit
    harness.receive(&mbap(8, 1, &register_value(0x1111)));
    harness.receive(&mbap(7, 2, &register_value(0x1111)));
    assert_eq!(reads.take(), [Err(TIMED_OUT)]);
    harness.advance(TIMEOUT);
    let limit = Fault::max_timeouts(2);
    assert_eq!(harness.closed(), Some(limit));
    // the driver closes the connection before the last request fails
    assert_eq!(reads.take(), []);
    harness.end(EndReason::Fault(limit));
    assert_eq!(reads.take(), [Err(TIMED_OUT)]);
}

// catches a poll that closes the session before it completes the requests answered ahead of the
// bad header
#[test]
fn an_answer_ahead_of_a_bad_header_completes_before_the_session_closes() {
    let reads = Reads::new();
    let mut client = Client::tcp(None, NonZeroUsize::MIN);
    send(&mut client, read(&reads, 1));
    write(&mut client, at(0), at(0));

    // protocol id 1 isn't Modbus
    let bad_header = [0x00, 0x01, 0x00, 0x01, 0x00, 0x05, 0x01];
    let bytes = [&mbap(0, 1, &register_value(0x1111))[..], &bad_header].concat();
    feed(&mut client, &bytes, at(0), at(0));
    assert_eq!(
        poll(&mut client, at(0)),
        Polled::Close(Fault::from(FrameParseError::UnknownProtocolId(1)))
    );
    assert_eq!(reads.take(), [holds(0x1111)]);
}

// catches a header that's refused only while a request waits for its answer
#[test]
fn a_bad_header_read_while_idle_closes_the_session() {
    let mut harness = Harness::new(Client::tcp(None, NonZeroUsize::MIN));
    harness.receive(&[0x00, 0x00, 0xCA, 0xFE, 0x00, 0x01, 0x01]);
    assert_eq!(
        harness.closed(),
        Some(Fault::from(FrameParseError::UnknownProtocolId(0xCAFE)))
    );
}

// catches a poll that offers a staged request before it processes everything read with it, which
// writes to a connection that is about to close
#[test]
fn a_bad_header_read_with_a_request_closes_the_session_before_the_request_is_offered() {
    // protocol id 1 isn't Modbus
    let bad_header = [0x00, 0x01, 0x00, 0x01, 0x00, 0x05, 0x01];
    let fault = FrameParseError::UnknownProtocolId(1);
    // alone, and behind a frame that answers nothing
    for ahead in [vec![], mbap(7, 1, &register_value(0x1111))] {
        let reads = Reads::new();
        let mut client = Client::tcp(None, NonZeroUsize::MIN);
        feed(
            &mut client,
            &[&ahead[..], &bad_header].concat(),
            at(0),
            at(0),
        );
        send(&mut client, read(&reads, 1));

        let closed = Polled::Close(Fault::from(fault));
        assert_eq!(poll(&mut client, at(0)), closed);
        assert_eq!(reads.take(), []);
        client.end(EndReason::Fault(fault.into()));
        assert_eq!(
            reads.take(),
            [Err(RequestErrorDetail::BadFrame(fault).into())]
        );
    }
}

// catches an end that drops the request it finds without completing it, misses one, or fails it with
// another error than the one that ended the session
#[test]
fn the_end_completes_a_staged_or_a_sent_request_once_with_its_error() {
    #[cfg(feature = "std")]
    use std::io::ErrorKind;

    #[cfg(feature = "std")]
    fn io(kind: ErrorKind) -> (EndReason, RequestErrorDetail) {
        (
            EndReason::Io(kind.into()),
            RequestErrorDetail::Io(kind.into()),
        )
    }

    let reads = Reads::new();
    for (reason, detail) in [
        (EndReason::Disconnected, RequestErrorDetail::NoConnection),
        (EndReason::Shutdown, RequestErrorDetail::Shutdown),
        #[cfg(feature = "std")]
        io(ErrorKind::BrokenPipe),
        #[cfg(feature = "std")]
        io(ErrorKind::ConnectionReset),
        #[cfg(feature = "std")]
        io(ErrorKind::TimedOut),
        #[cfg(feature = "std")]
        io(ErrorKind::UnexpectedEof),
    ] {
        let error = detail.into();

        let mut staged = Client::tcp(None, NonZeroUsize::MIN);
        send(&mut staged, read(&reads, 1));
        staged.end(reason);
        assert_eq!(reads.take(), [Err(error)]);

        let mut sent = Client::tcp(None, NonZeroUsize::MIN);
        send(&mut sent, read(&reads, 1));
        write(&mut sent, at(0), at(0));
        sent.end(reason);
        assert_eq!(reads.take(), [Err(error)]);
    }
}

/// Over RTU: the silence around frames, answers that don't say which request they're for, and
/// broadcasts
mod rtu {
    use super::*;
    use crate::app::types::{AddressRange, Indexed};
    use crate::client::requests::write_multiple::{LimitedWrite, WriteMultiple};
    use crate::frame::timing::MIN_RTU_SILENCE;
    use crate::test_support::{plus, rtu, CHAR_TIME_AT_9600 as CHAR_TIME, T3_5_AT_9600 as T3_5};

    /// The baud rate, at which the silence is [`MIN_RTU_SILENCE`] and t3.5 and the character time
    /// are [`T3_5`] and [`CHAR_TIME`]
    const BAUD_RATE: u32 = 9600;

    /// How long a request of 8 bytes, as all of the tests' are, takes to send
    const SENDING: Duration = CHAR_TIME.saturating_mul(8);

    /// A session on a port that opened at the epoch
    fn rtu_client() -> Client<Recorded> {
        Client::rtu(BAUD_RATE, at(0))
    }

    /// Check that the request `client` holds is offered once the line has been quiet for t3.5 since
    /// `quiet_from`, and that it reads nothing meanwhile
    fn assert_offered_t3_5_after(
        client: &mut Client<Recorded>,
        quiet_from: MonotonicTime,
        request: Vec<u8>,
    ) {
        let gap_ends = plus(quiet_from, T3_5);
        let just_before = plus(quiet_from, T3_5.checked_sub(INSTANT).unwrap());
        assert_eq!(poll(client, quiet_from), Polled::Until(gap_ends));
        assert_eq!(poll(client, just_before), Polled::Until(gap_ends));
        assert_eq!(poll(client, gap_ends), Polled::Transmit(request));
    }

    /// A client whose read from unit 1 timed out, and which read `late` just before it wrote the
    /// next at 5100 ms, to the same unit
    fn wrote_after_reading(reads: &Reads, late: &[u8]) -> Client<Recorded> {
        let mut client = rtu_client();
        send(&mut client, read(reads, 1));
        write(&mut client, at(100), at(100));
        assert_eq!(poll(&mut client, at(5000)), IDLE);
        assert_eq!(reads.take(), [Err(TIMED_OUT)]);

        feed(&mut client, late, at(5000), at(5090));
        send(&mut client, read(reads, 1));
        write(&mut client, at(5100), at(5100));
        client
    }

    // catches a reader that keeps the head of a late answer when the next request is written, so
    // that its tail completes it and it passes for the request's own answer
    #[test]
    fn a_late_answer_read_in_part_before_a_request_is_written_doesnt_answer_it() {
        let reads = Reads::new();
        let late = rtu(1, &register_value(0x1111));
        let mut client = wrote_after_reading(&reads, &late[..3]);

        feed(&mut client, &late[3..], at(5100), at(5110));
        poll(&mut client, at(5110));
        assert_eq!(reads.take(), []);

        // once the silence dropped the tail
        let answer = rtu(1, &register_value(0x2222));
        feed(&mut client, &answer, at(5200), at(5200));
        assert_eq!(poll(&mut client, at(5200)), IDLE);
        assert_eq!(reads.take(), [holds(0x2222)]);
    }

    // catches a reader that keeps bytes that hide a whole late answer, which the parser finds only
    // once more arrive: here they read as the start of a longer frame from another unit
    #[test]
    fn a_late_answer_hidden_behind_other_bytes_doesnt_answer_the_next_request() {
        let reads = Reads::new();
        let late = [&[0x55, 0x03, 0x09][..], &rtu(1, &register_value(0x1111))].concat();
        let mut client = wrote_after_reading(&reads, &late);

        let answer = rtu(1, &register_value(0x2222));
        feed(&mut client, &answer, at(5100), at(5110));
        assert_eq!(poll(&mut client, at(5110)), IDLE);
        assert_eq!(reads.take(), [holds(0x2222)]);
    }

    // catches a reader that keeps the head of a longer late answer, which takes the request's own
    // answer as more of its values, so that the request times out
    #[test]
    fn an_answer_isnt_taken_as_the_rest_of_a_late_one_read_in_part() {
        let reads = Reads::new();
        // the head of a read of 125 registers
        let mut client = wrote_after_reading(&reads, &[0x01, 0x03, 0xFA, 0x00, 0x01, 0x00, 0x02]);

        let answer = rtu(1, &register_value(0x2222));
        feed(&mut client, &answer, at(5100), at(5110));
        assert_eq!(poll(&mut client, at(5110)), IDLE);
        assert_eq!(reads.take(), [holds(0x2222)]);
    }

    // catches a session that closes, or fails its request, on bytes that can't start a frame
    #[test]
    fn an_answer_behind_bytes_that_cant_start_a_frame_is_read() {
        let reads = Reads::new();
        let mut harness = Harness::new(rtu_client());
        harness.send(read(&reads, 2));
        harness.advance(T3_5);
        // each of these bytes starts a response whose CRC fails, so each is dropped on its own: the
        // first two read as exception responses (0xA5 has the exception bit set), the last as a
        // function 0x02 response with byte count 0x03
        harness.receive(&[0xA5, 0xA5, 0xA5]);
        harness.receive(&rtu(2, &register_value(0x2222)));
        assert_eq!(reads.take(), [holds(0x2222)]);
    }

    // catches a first request that doesn't wait for t3.5 after the port opened, and one that times
    // out while it waits
    #[test]
    fn a_first_request_waits_t3_5_after_the_port_opened_even_past_its_timeout() {
        let reads = Reads::new();
        let mut client = Client::rtu(BAUD_RATE, at(100));
        send(&mut client, read_within(&reads, 1, Period::from_millis(1)));
        assert_offered_t3_5_after(&mut client, at(100), rtu(1, &READ_REGISTER));
        assert_eq!(reads.take(), []);
    }

    // catches a gap that isn't counted from the last bytes received, or is counted from when the
    // read was polled for rather than completed
    #[test]
    fn a_request_waits_t3_5_after_the_last_bytes_received() {
        let mut client = rtu_client();
        feed(
            &mut client,
            &rtu(1, &register_value(0x1111)),
            at(100),
            at(200),
        );
        send(&mut client, read(&Reads::new(), 1));
        assert_offered_t3_5_after(&mut client, at(200), rtu(1, &READ_REGISTER));
    }

    // catches a next request that doesn't wait for the last one's estimated time on the line, and a
    // response timeout that starts before the end of it
    #[test]
    fn a_request_waits_t3_5_after_the_estimated_end_of_the_last_one() {
        let reads = Reads::new();
        let mut client = rtu_client();
        let timeout = Duration::from_millis(1);
        send(
            &mut client,
            read_within(&reads, 1, Period::saturating(timeout)),
        );
        write(&mut client, at(100), at(200));

        let sent = plus(at(200), SENDING);
        assert_eq!(poll(&mut client, at(200)), waits_until(plus(sent, timeout)));
        assert_eq!(poll(&mut client, plus(sent, timeout)), IDLE);
        assert_eq!(reads.take(), [Err(TIMED_OUT)]);

        send(&mut client, read(&reads, 1));
        assert_offered_t3_5_after(&mut client, sent, rtu(1, &READ_REGISTER));
    }

    // catches a wait while idle that has no deadline, so that a partial frame is kept past its
    // silence, or that has no room for a request
    #[test]
    fn an_idle_wait_with_a_partial_frame_has_room_and_ends_with_the_silence() {
        let mut client = rtu_client();
        feed(
            &mut client,
            &rtu(1, &register_value(0x1111))[..3],
            at(0),
            at(100),
        );
        let silence_ends = plus(at(100), MIN_RTU_SILENCE);
        let waits = Polled::Read {
            has_room: true,
            deadline: Some(silence_ends),
        };
        assert_eq!(poll(&mut client, at(100)), waits);
        assert_eq!(poll(&mut client, silence_ends), IDLE);
    }

    // catches a wait for only one of the two: past the response timeout for a partial frame's
    // silence, or past the silence for the timeout
    #[test]
    fn a_wait_ends_at_the_earlier_of_the_silence_and_the_response_timeout() {
        let mut client = rtu_client();
        send(&mut client, read(&Reads::new(), 1));
        write(&mut client, at(100), at(100));
        let times_out = plus(at(100), SENDING.checked_add(TIMEOUT).unwrap());

        let partial = &rtu(1, &register_value(0x1111))[..3];
        feed(&mut client, partial, at(100), at(500));
        let silence_ends = plus(at(500), MIN_RTU_SILENCE);
        assert_eq!(poll(&mut client, at(500)), waits_until(silence_ends));
        assert_eq!(poll(&mut client, silence_ends), waits_until(times_out));

        feed(&mut client, partial, silence_ends, at(1100));
        assert_eq!(poll(&mut client, at(1100)), waits_until(times_out));
    }

    /// Broadcast the write `make` makes, which is sent as `pdu`, and check that it completes with
    /// `wrote` once its timeout passed since the end of its transmission, and that the next request
    /// is written then
    fn assert_broadcast_completes<T, F>(make: F, pdu: &[u8], wrote: T)
    where
        T: ::core::fmt::Debug + PartialEq + 'static,
        F: FnOnce(UnitId, Period, Results<T>) -> Request<Recorded>,
    {
        let writes = Results::new();
        let mut harness = Harness::new(rtu_client());
        harness.send(make(
            UnitId::broadcast(),
            Period::saturating(TIMEOUT),
            writes.sink(),
        ));
        harness.send(read(&Reads::new(), 1));
        harness.advance(T3_5);
        let broadcast = rtu(0, pdu);
        assert_eq!(harness.take_written(), broadcast);

        // what a unit would answer, from a unit and from address 0
        let echo = &pdu[..5];
        harness.receive(&[rtu(1, echo), rtu(0, echo)].concat());
        let sending = CHAR_TIME.saturating_mul(broadcast.len().try_into().unwrap());
        let delay = sending.checked_add(TIMEOUT).unwrap();
        harness.advance(delay.checked_sub(INSTANT).unwrap());
        assert_eq!(writes.take(), []);
        assert_eq!(harness.take_written(), []);
        harness.advance(INSTANT);
        assert_eq!(writes.take(), [Ok(wrote)]);
        assert_eq!(harness.take_written(), rtu(1, &READ_REGISTER));
    }

    // catches a broadcast write that times out, that completes early or on a frame it reads, whose
    // delay isn't counted from the end of its transmission, or that holds the next request longer
    #[test]
    fn a_broadcast_write_completes_with_what_it_wrote_once_its_timeout_passed() {
        let coil = Indexed::new(0x10, true);
        assert_broadcast_completes(
            |unit, timeout, sink| Request::write_single_coil(unit, timeout, coil, sink),
            &[0x05, 0x00, 0x10, 0xFF, 0x00],
            coil,
        );
        let register = Indexed::new(0x10, 0x1234);
        assert_broadcast_completes(
            |unit, timeout, sink| Request::write_single_register(unit, timeout, register, sink),
            &[0x06, 0x00, 0x10, 0x12, 0x34],
            register,
        );
        let coils = WriteMultiple::try_new(0x10, vec![true, false]).unwrap();
        let coils = LimitedWrite::coils(coils).unwrap();
        assert_broadcast_completes(
            |unit, timeout, sink| Request::write_multiple_coils(unit, timeout, coils, sink),
            &[0x0F, 0x00, 0x10, 0x00, 0x02, 0x01, 0x01],
            AddressRange::try_new(0x10, 2).unwrap(),
        );
        let registers = WriteMultiple::try_new(0x10, vec![0x1234]).unwrap();
        let registers = LimitedWrite::registers(registers).unwrap();
        assert_broadcast_completes(
            |unit, timeout, sink| Request::write_multiple_registers(unit, timeout, registers, sink),
            &[0x10, 0x00, 0x10, 0x00, 0x01, 0x02, 0x12, 0x34],
            AddressRange::try_new(0x10, 1).unwrap(),
        );
    }

    /// Check that the write `make` makes times out unanswered to a unit, and to unit id 0 over TCP,
    /// which has no broadcast
    fn assert_times_out<T, F>(make: F)
    where
        T: ::core::fmt::Debug + PartialEq + 'static,
        F: Fn(UnitId, Period, Results<T>) -> Request<Recorded>,
    {
        for (client, unit) in [(rtu_client(), 1), (Client::tcp(None, NonZeroUsize::MIN), 0)] {
            let writes = Results::new();
            let mut harness = Harness::new(client);
            harness.send(make(
                UnitId::new(unit),
                Period::saturating(TIMEOUT),
                writes.sink(),
            ));
            harness.advance(Duration::from_secs(2));
            assert_eq!(writes.take(), [Err(TIMED_OUT)]);
        }
    }

    // catches a write that completes unanswered, as only a broadcast does, though it wasn't one
    #[test]
    fn a_write_that_isnt_a_broadcast_times_out() {
        let coil = Indexed::new(0x10, true);
        assert_times_out(|unit, timeout, sink| {
            Request::write_single_coil(unit, timeout, coil, sink)
        });
        let register = Indexed::new(0x10, 0x1234);
        assert_times_out(|unit, timeout, sink| {
            Request::write_single_register(unit, timeout, register, sink)
        });
        assert_times_out(|unit, timeout, sink| {
            let coils = WriteMultiple::try_new(0x10, vec![true, false]).unwrap();
            let coils = LimitedWrite::coils(coils).unwrap();
            Request::write_multiple_coils(unit, timeout, coils, sink)
        });
        assert_times_out(|unit, timeout, sink| {
            let registers = WriteMultiple::try_new(0x10, vec![0x1234]).unwrap();
            let registers = LimitedWrite::registers(registers).unwrap();
            Request::write_multiple_registers(unit, timeout, registers, sink)
        });
    }

    // catches an answer taken from another unit, or for a broadcast, from any address, a skipped
    // frame that restarts the timeout, and a broadcast read that completes as a broadcast write
    // does, with no values to give
    #[test]
    fn a_read_answered_only_from_other_addresses_times_out() {
        for unit in [2, 0] {
            let reads = Reads::new();
            let mut client = rtu_client();
            send(&mut client, read(&reads, unit));
            write(&mut client, at(100), at(100));

            let times_out = plus(at(100), SENDING.checked_add(TIMEOUT).unwrap());
            for from in [1, 0] {
                let other = rtu(from, &register_value(0x1111));
                feed(&mut client, &other, at(100), at(600));
                assert_eq!(poll(&mut client, at(600)), waits_until(times_out));
            }
            assert_eq!(poll(&mut client, times_out), IDLE);
            assert_eq!(reads.take(), [Err(TIMED_OUT)]);
        }
    }
}
