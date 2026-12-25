// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The client core over its harness, and its tokens driven by hand, for what the model of a session
//! (`session_model`) doesn't generate or state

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

// catches a poll that runs the deadline before it processes what was read, which times out a
// request whose answer arrived in time
#[test]
fn an_answer_read_wins_over_a_deadline_due_at_the_same_poll() {
    let reads = Reads::new();
    let mut client = tcp_client();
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
    let mut client = tcp_client();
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

// catches a timeout rounded to a whole millisecond, or to anything Tokio's timer needs
#[test]
fn a_response_timeout_is_kept_to_the_nanosecond() {
    let timeout = Period::saturating(Duration::from_nanos(1_000_001));
    let mut client = tcp_client();
    send(&mut client, read_within(&Reads::new(), 1, timeout));
    write(&mut client, at(5), at(5));
    let deadline = MonotonicTime::from_elapsed(Duration::from_nanos(6_000_001));
    assert_eq!(poll(&mut client, at(5)), waits_until(deadline));
}

// catches a deadline too far ahead to represent that falls back to one already due
#[test]
fn a_request_whose_deadline_cant_be_represented_waits_without_one() {
    let mut client = tcp_client();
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
    let mut client = tcp_client();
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
    let mut client = tcp_client();
    assert_eq!(poll(&mut client, at(0)), IDLE);
    send(&mut client, read(&reads, 1));

    let results = Results::new();
    let registers = WriteRegisters::try_new(7, [0x0123, 0x4567]).unwrap();
    let setpoint = Request::write_multiple_registers(
        UnitId::new(2),
        Period::from_secs(1),
        registers,
        results.sink(),
    );
    let refused = client.send(setpoint).err().unwrap();
    write(&mut client, at(0), at(0));
    let refused = client.send(refused).err().unwrap();
    assert_eq!(refused.id, UnitId::new(2));
    assert_eq!(reads.take(), []);
    assert_eq!(results.take(), []);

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
    let request = Polled::Transmit(mbap(1, 2, &[16, 0, 7, 0, 2, 4, 1, 0x23, 0x45, 0x67]));
    assert_eq!(poll(&mut client, at(0)), request);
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
    let mut client = tcp_client();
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
        let mut client = tcp_client();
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

        let mut staged = tcp_client();
        send(&mut staged, read(&reads, 1));
        staged.end(reason);
        assert_eq!(reads.take(), [Err(error)]);

        let mut sent = tcp_client();
        send(&mut sent, read(&reads, 1));
        write(&mut sent, at(0), at(0));
        sent.end(reason);
        assert_eq!(reads.take(), [Err(error)]);
    }
}

/// Over RTU: the silence after the port opened, and answers that don't say which request they're for
mod rtu {
    use super::*;
    use crate::test_support::{plus, rtu, T3_5_AT_9600 as T3_5};

    /// The baud rate, at which t3.5 is [`T3_5`]
    const BAUD_RATE: u32 = 9600;

    /// A session on a port that opened at the epoch
    fn rtu_client() -> Client<Recorded> {
        Client::rtu(BAUD_RATE, at(0))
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
        let gap_ends = plus(at(100), T3_5);
        let just_before = plus(at(100), T3_5.checked_sub(INSTANT).unwrap());
        assert_eq!(poll(&mut client, just_before), Polled::Until(gap_ends));
        let request = Polled::Transmit(rtu(1, &READ_REGISTER));
        assert_eq!(poll(&mut client, gap_ends), request);
        assert_eq!(reads.take(), []);
    }
}
