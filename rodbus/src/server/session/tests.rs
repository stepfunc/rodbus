// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The server core's tokens, driven by hand: what each poll offers, and what dropping a token
//! leaves

use super::*;
use crate::common::core_harness::{at, fill};
use crate::common::core_test_support::mbap;
use crate::common::end::Fault;
use crate::common::time::MonotonicTime;
use crate::common::token::{Read, Wait};
use crate::error::FrameParseError;
use crate::exception::ExceptionCode;
use crate::server::{Authorization, RequestHandler};
use crate::types::{Indexed, UnitId};

/// Records the registers written to it
#[derive(Default)]
struct Registers {
    written: Vec<Indexed<u16>>,
}

impl RequestHandler for Registers {
    fn write_single_register(&mut self, value: Indexed<u16>) -> Result<(), ExceptionCode> {
        self.written.push(value);
        Ok(())
    }
}

/// Unit 1, served by a handler with nothing to lock or authorize
struct UnitOne<'a>(&'a mut Registers);

impl Units for UnitOne<'_> {
    type Handler = Registers;

    fn unit(&mut self, id: UnitId) -> Option<impl Unit<Handler = Registers> + '_> {
        (id == UnitId::new(1)).then_some(Unlocked(&mut *self.0))
    }

    #[cfg(feature = "serial")]
    fn with_each<F: FnMut(&mut Registers)>(&mut self, mut f: F) {
        f(self.0);
    }
}

struct Unlocked<'a>(&'a mut Registers);

impl Unit for Unlocked<'_> {
    type Handler = Registers;

    fn authorize(&self, _: RequestKind) -> Authorization {
        Authorization::Allow
    }

    fn with_handler<R, F: FnOnce(&mut Registers) -> R>(self, f: F) -> R {
        f(self.0)
    }
}

/// What a poll offered, to compare
#[derive(Debug, PartialEq)]
enum Polled {
    Transmit(Vec<u8>),
    Input,
    Read(Option<MonotonicTime>),
    Until(MonotonicTime),
    Close(Fault),
}

impl From<Action<'_>> for Polled {
    fn from(action: Action<'_>) -> Self {
        match action {
            Action::Transmit { tx } => Polled::Transmit(tx.chunk().to_vec()),
            Action::Input { .. } => Polled::Input,
            Action::Wait {
                wait: Wait::Read { deadline, .. },
            } => Polled::Read(deadline),
            Action::Wait {
                wait: Wait::Until(deadline),
            } => Polled::Until(deadline),
            Action::Close { fault } => Polled::Close(fault),
        }
    }
}

/// What `server` offers when polled at `now`
fn poll(server: &mut Server, now: MonotonicTime) -> Polled {
    server.poll(now).into()
}

/// The read `server` offers when polled at `now`
fn read(server: &mut Server, now: MonotonicTime) -> Read<'_, Server> {
    match server.poll(now) {
        Action::Wait {
            wait: Wait::Read { read, .. },
        } => read,
        other => panic!("expected a read, got {:?}", Polled::from(other)),
    }
}

/// Poll `server` at `polled` for a read, which completes with `bytes` at `completed`
fn feed(server: &mut Server, bytes: &[u8], polled: MonotonicTime, completed: MonotonicTime) {
    assert_eq!(fill(read(server, polled), bytes, completed), bytes.len());
}

/// Handle the input `server` offers at `now` with `handler` as unit 1
fn handle(server: &mut Server, now: MonotonicTime, handler: &mut Registers) {
    match server.poll(now) {
        Action::Input { input } => input.handle(&mut UnitOne(handler)).unwrap(),
        other => panic!("expected input, got {:?}", Polled::from(other)),
    }
}

/// Write the reply `server` offers at `now`
fn write(server: &mut Server, now: MonotonicTime) {
    match server.poll(now) {
        Action::Transmit { tx } => tx.written(now),
        other => panic!("expected a reply, got {:?}", Polled::from(other)),
    }
}

/// The PDU of a write of `value` to the holding register at `index`, which a successful write
/// echoes
fn write_register(index: u16, value: u16) -> Vec<u8> {
    [&[0x06][..], &index.to_be_bytes(), &value.to_be_bytes()].concat()
}

/// A write of a register to unit 1, and its reply
fn first_write() -> Vec<u8> {
    mbap(1, 1, &write_register(0x10, 0xAA))
}

/// Another write of a register to unit 1, and its reply
fn second_write() -> Vec<u8> {
    mbap(2, 1, &write_register(0x20, 0xBB))
}

// catches a core that takes the next request while a reply is staged, so the second write runs
// before the first is answered; one that drops a reply whose write was dropped, or the request
// read behind it; and one that parses only when bytes arrive, so a request read with the one
// before it waits for another read after that one's reply is written
#[test]
fn pipelined_requests_are_answered_in_turn_when_a_reply_is_offered_again() {
    let mut server = Server::tcp();
    let mut handler = Registers::default();
    feed(
        &mut server,
        &[first_write(), second_write()].concat(),
        at(0),
        at(0),
    );
    handle(&mut server, at(0), &mut handler);

    assert_eq!(poll(&mut server, at(0)), Polled::Transmit(first_write()));
    assert_eq!(poll(&mut server, at(1)), Polled::Transmit(first_write()));
    assert_eq!(handler.written, [Indexed::new(0x10, 0xAA)]);

    write(&mut server, at(1));
    handle(&mut server, at(1), &mut handler);
    assert_eq!(poll(&mut server, at(1)), Polled::Transmit(second_write()));
    assert_eq!(
        handler.written,
        [Indexed::new(0x10, 0xAA), Indexed::new(0x20, 0xBB)]
    );
}

// catches a core that gives up the request when it offers it, so a dropped input is lost, and
// one that runs it again
#[test]
fn an_input_that_is_dropped_is_offered_again_and_handled_once() {
    let mut server = Server::tcp();
    let mut handler = Registers::default();
    feed(&mut server, &first_write(), at(0), at(0));

    assert_eq!(poll(&mut server, at(0)), Polled::Input);
    handle(&mut server, at(1), &mut handler);
    assert_eq!(poll(&mut server, at(1)), Polled::Transmit(first_write()));
    assert_eq!(handler.written, [Indexed::new(0x10, 0xAA)]);
}

// catches a core that closes the session on a bad header before it answers the request read ahead of
// it, or that reports another fault than the header's
#[test]
fn a_request_ahead_of_a_bad_header_is_answered_before_the_session_closes() {
    let mut server = Server::tcp();
    let mut handler = Registers::default();
    // protocol id 1 isn't Modbus
    let bad_header = [0x00, 0x02, 0x00, 0x01, 0x00, 0x06, 0x01];
    let bytes = [&first_write()[..], &bad_header].concat();
    feed(&mut server, &bytes, at(0), at(0));
    handle(&mut server, at(0), &mut handler);
    assert_eq!(poll(&mut server, at(0)), Polled::Transmit(first_write()));
    write(&mut server, at(0));

    let fault = Fault::from(FrameParseError::UnknownProtocolId(1));
    assert_eq!(poll(&mut server, at(0)), Polled::Close(fault));
}

/// Over RTU: the line's silence ends partial requests, never whole ones
#[cfg(feature = "serial")]
mod rtu {
    use ::core::time::Duration;

    use super::*;
    use crate::common::core_harness::plus;
    use crate::common::core_test_support::{
        rtu, CHAR_TIME_AT_9600 as CHAR_TIME, READ_REGISTER, T3_5_AT_9600 as T3_5,
    };
    use crate::common::timing::MIN_RTU_SILENCE;

    /// The baud rate, at which the silence is [`MIN_RTU_SILENCE`] and t3.5 and the character time
    /// are [`T3_5`] and [`CHAR_TIME`]
    const BAUD_RATE: u32 = 9600;

    /// Long enough for the line to go silent and a reply to be written after it
    const QUIET: Duration = Duration::from_secs(1);

    /// A read of the holding register at 0x10 from unit 1
    fn read_register() -> Vec<u8> {
        rtu(1, &READ_REGISTER)
    }

    /// When the silence ends after bytes that arrived at 5 ms
    fn silence_ends() -> MonotonicTime {
        at(5).checked_add(MIN_RTU_SILENCE).unwrap()
    }

    /// The nanosecond before the silence ends
    fn just_before_the_silence_ends() -> MonotonicTime {
        at(5)
            .checked_add(
                MIN_RTU_SILENCE
                    .checked_sub(Duration::from_nanos(1))
                    .unwrap(),
            )
            .unwrap()
    }

    // catches a reader that checks the silence before it parses, which drops a whole request
    // read with the one before it once that one's reply takes longer than the silence
    #[test]
    fn a_whole_request_read_with_another_is_handed_over_however_late() {
        let mut server = Server::rtu(BAUD_RATE);
        let mut handler = Registers::default();
        let first = rtu(1, &write_register(0x10, 0xAA));
        let second = rtu(1, &write_register(0x20, 0xBB));
        feed(&mut server, &[first, second.clone()].concat(), at(0), at(0));
        handle(&mut server, at(0), &mut handler);
        let late = at(1000);
        write(&mut server, late);

        handle(&mut server, late, &mut handler);
        assert_eq!(poll(&mut server, at(2000)), Polled::Transmit(second));
    }

    // catches a partial request kept past its silence or dropped before it ends (the deadline is
    // inclusive), a wait without the silence's deadline, and a core that only drops a partial
    // request when more bytes arrive
    #[test]
    fn a_poll_when_the_silence_ends_drops_a_partial_request() {
        let mut server = Server::rtu(BAUD_RATE);
        let request = read_register();
        feed(&mut server, &request[..3], at(0), at(5));

        assert_eq!(poll(&mut server, at(5)), Polled::Read(Some(silence_ends())));
        assert_eq!(
            poll(&mut server, just_before_the_silence_ends()),
            Polled::Read(Some(silence_ends()))
        );
        assert_eq!(poll(&mut server, silence_ends()), Polled::Read(None));
    }

    // catches a read that completes a partial request the silence ended before the read
    // completed, and the silence timed from when the read was polled for rather than completed
    #[test]
    fn bytes_read_once_the_silence_ended_a_partial_request_dont_complete_it() {
        let request = read_register();
        let mut server = Server::rtu(BAUD_RATE);
        feed(&mut server, &request[..3], at(0), at(5));
        feed(&mut server, &request[3..], at(5), silence_ends());
        assert_eq!(
            poll(&mut server, silence_ends()),
            Polled::Read(Some(silence_ends().checked_add(MIN_RTU_SILENCE).unwrap()))
        );

        let mut server = Server::rtu(BAUD_RATE);
        feed(&mut server, &request[..3], at(0), at(5));
        feed(
            &mut server,
            &request[3..],
            at(5),
            just_before_the_silence_ends(),
        );
        assert_eq!(
            poll(&mut server, just_before_the_silence_ends()),
            Polled::Input
        );
    }

    // catches a reply written before the line has been quiet for t3.5 (the deadline is
    // inclusive), and a core that reads while the reply waits
    #[test]
    fn a_staged_reply_waits_for_the_gap_without_reading() {
        let mut server = Server::rtu(BAUD_RATE);
        let mut handler = Registers::default();
        let request = rtu(1, &write_register(0x10, 0xAA));
        feed(&mut server, &request, at(100), at(100));
        handle(&mut server, at(100), &mut handler);

        let gap_ends = plus(at(100), T3_5);
        assert_eq!(poll(&mut server, at(100)), Polled::Until(gap_ends));
        let just_before = plus(at(100), T3_5.checked_sub(Duration::from_nanos(1)).unwrap());
        assert_eq!(poll(&mut server, just_before), Polled::Until(gap_ends));
        assert_eq!(poll(&mut server, gap_ends), Polled::Transmit(request));
    }

    // catches a gap counted from when the reply was staged or polled for, rather than from when
    // the request was received
    #[test]
    fn a_reply_handled_after_the_gap_passed_is_offered_at_once() {
        let mut server = Server::rtu(BAUD_RATE);
        let mut handler = Registers::default();
        let request = rtu(1, &write_register(0x10, 0xAA));
        feed(&mut server, &request, at(100), at(100));
        handle(&mut server, at(200), &mut handler);

        assert_eq!(poll(&mut server, at(200)), Polled::Transmit(request));
    }

    // catches a next reply that doesn't wait for the last one's estimated time on the line
    #[test]
    fn a_reply_waits_t3_5_after_the_estimated_end_of_the_last_one() {
        let mut server = Server::rtu(BAUD_RATE);
        let mut handler = Registers::default();
        let first = rtu(1, &write_register(0x10, 0xAA));
        let second = rtu(1, &write_register(0x20, 0xBB));
        feed(&mut server, &[first, second.clone()].concat(), at(0), at(0));
        handle(&mut server, at(0), &mut handler);
        assert_eq!(
            poll(&mut server, at(5)),
            Polled::Transmit(rtu(1, &write_register(0x10, 0xAA)))
        );
        write(&mut server, at(100));
        handle(&mut server, at(100), &mut handler);

        let on_the_line = CHAR_TIME.checked_mul(8).unwrap();
        let gap_ends = plus(plus(at(100), on_the_line), T3_5);
        assert_eq!(poll(&mut server, at(100)), Polled::Until(gap_ends));
        assert_eq!(poll(&mut server, gap_ends), Polled::Transmit(second));
    }

    // catches a core that drops what is buffered behind a request that gets no reply, as a
    // broadcast write, so a request read with it is lost
    #[test]
    fn a_request_read_behind_a_broadcast_write_is_answered() {
        let mut server = Server::rtu(BAUD_RATE);
        let mut handler = Registers::default();
        let broadcast = rtu(0, &write_register(0x10, 0xAA));
        let request = rtu(1, &write_register(0x20, 0xBB));
        feed(
            &mut server,
            &[broadcast, request.clone()].concat(),
            at(0),
            at(0),
        );
        handle(&mut server, at(0), &mut handler);

        handle(&mut server, at(0), &mut handler);
        assert_eq!(poll(&mut server, at(100)), Polled::Transmit(request));
        assert_eq!(
            handler.written,
            [Indexed::new(0x10, 0xAA), Indexed::new(0x20, 0xBB)]
        );
    }

    // catches a reply's write that restarts the silence of a partial request read with the
    // request it answers, which would keep the partial request past its silence
    #[test]
    fn writing_a_reply_doesnt_restart_the_silence_of_a_partial_request_read_before_it() {
        let mut server = Server::rtu(BAUD_RATE);
        let mut handler = Registers::default();
        let request = rtu(1, &write_register(0x10, 0xAA));
        let partial = read_register()[..3].to_vec();
        feed(&mut server, &[request, partial].concat(), at(0), at(0));
        handle(&mut server, at(0), &mut handler);
        write(&mut server, at(100));

        assert_eq!(poll(&mut server, at(100)), Polled::Read(None));
    }

    // catches a reader that drops more than the byte that can't start a frame, or that waits for
    // the silence to drop it
    #[test]
    fn requests_after_bytes_that_cant_start_a_frame_are_answered() {
        let mut registers = Registers::default();
        let mut harness = Harness::new(Server::rtu(BAUD_RATE), UnitOne(&mut registers));
        // a write is also its reply
        let write = rtu(1, &write_register(0x10, 0xAA));
        // each of these bytes is dropped on its own: the first two because 0xA5 isn't a function
        // code, the last because the read of coils it would start with the request's unit id as its
        // function code fails its CRC
        harness.send(&[&[0xA5, 0xA5, 0xA5][..], &write].concat());
        harness.advance(T3_5);
        assert_eq!(harness.take_written(), write);

        // the session goes on and reads what is sent as soon as the reply is written: two requests
        // behind another such byte, each answered once the line has been quiet after the reply
        // before it
        harness.send(&[&[0xA5][..], &write, &write].concat());
        harness.advance(QUIET);
        assert_eq!(harness.take_written(), write.repeat(2));

        harness.advance(QUIET);
        assert_eq!(harness.take_written(), []);
    }
}
