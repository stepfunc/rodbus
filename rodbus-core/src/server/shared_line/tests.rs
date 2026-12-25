// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use core::time::Duration;

use proptest::prelude::*;

use super::line::{check, Reads, TIMEOUT};
use super::turns::*;
use crate::app::types::Indexed;
use crate::server::{Harness, Registers, Server, UnitOne};
use crate::test_support::{rtu, T3_5_AT_9600};

fn reads() -> impl Strategy<Value = Reads> {
    prop_oneof![
        Just(Reads::Frames),
        Just(Reads::Bytes),
        (1..30usize).prop_map(Reads::Torn),
    ]
}

/// A pause that ends every frame on the line, but not a partial request, up to one that does both
fn gap() -> impl Strategy<Value = Duration> {
    prop_oneof![
        3 => (0..40u64).prop_map(|ms| T3_5_AT_9600.saturating_add(Duration::from_millis(ms))),
        1 => Just(TIMEOUT),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1024))]

    // catches a server that reads other devices' answers as requests, so one hides the request
    // behind it or runs a write that it spells; one that expects an answer that never comes and takes
    // the next request for it; one that stops expecting an answer that arrives in parts, or late; and
    // one that replies while the line isn't quiet, or later than it could
    #[test]
    fn a_server_runs_the_masters_requests_to_it_and_nothing_else(
        turns in prop::collection::vec(turn(), 1..=12),
        reads in reads(),
        gap in gap(),
    ) {
        // the end of a torn frame can't arrive after the silence that drops its start
        let torn = matches!(reads, Reads::Torn(_));
        let gap = if torn && gap == TIMEOUT { T3_5_AT_9600 } else { gap };
        check(&turns, reads, gap);
    }
}

// catches a server that stops expecting an answer at the next request, whoever that is for: this
// one comes after the master moved on to unit 1
#[test]
fn an_answer_that_comes_after_a_request_to_the_server_is_skipped() {
    let mut registers = Registers::default();
    let mut harness = Harness::new(Server::rtu(9600), UnitOne(&mut registers));
    let ours = write_register(OURS, 0x10, 7);
    harness.send(&read(4));
    harness.advance(TIMEOUT);
    harness.send(&ours);
    harness.advance(TIMEOUT);
    let spelled = write_register(OURS, SPELLED, 0xBEEF);
    harness.send(&rtu(2, &[&[0x03, 0x08][..], &spelled].concat()));
    harness.advance(TIMEOUT);
    harness.send(&ours);
    harness.advance(TIMEOUT);
    assert_eq!(harness.take_written(), ours.repeat(2));
}

// catches a server that takes any frame of a unit for the answer it owes: the start of this read has
// the CRC of an answer of one register, but the unit was last asked to write one
#[test]
fn a_request_that_starts_like_an_answer_to_another_function_is_read_whole() {
    let write = write_register(4, 0x10, 1);
    let read = rtu(4, &[0x03, 0x02, 0xBC, 0x00, 0x04]);
    assert!(starts_with_another(&read));
    let spelled = write_register(OURS, SPELLED, 0xBEEF);
    let answer = rtu(4, &[&[0x03, 0x08][..], &spelled].concat());
    let turns = [other(write.clone(), write), other(read, answer), OURS_7];
    check(&turns, Reads::Frames, T3_5_AT_9600);
}

/// A read of `count` registers of unit 2
fn read(count: u8) -> Vec<u8> {
    rtu(2, &[0x03, 0x00, 0x00, 0x00, count])
}

/// The master writes 7 to unit 1
const OURS_7: Turn = Turn::Write(Write::Ours(7));

fn other(request: Vec<u8>, answer: Vec<u8>) -> Turn {
    Turn::Other(Other {
        request,
        again: false,
        moves_on: None,
        stutters: false,
        answer: Some(answer),
    })
}

// catches a server that loses the request behind an answer whose CRC makes it look like the start of
// a longer request
#[test]
fn a_request_behind_an_answer_that_looks_unfinished_is_answered() {
    let answer = rtu(2, &[0x03, 0x02, 0x44, 0x05]);
    check(
        &[other(read(1), answer), OURS_7],
        Reads::Frames,
        T3_5_AT_9600,
    );
}

// catches a server that doesn't expect an exception: the first byte of this one's CRC reads as the
// function of a longer request
#[test]
fn a_request_behind_an_exception_that_looks_unfinished_is_answered() {
    let request = rtu(8, &[0x03, 0x00, 0x00, 0x00, 0x01]);
    let exception = rtu(8, &[0x83, 0x02]);
    assert_eq!(exception[3], 0x10);
    check(
        &[other(request, exception), OURS_7],
        Reads::Frames,
        T3_5_AT_9600,
    );
}

// catches a server that looks for a request in the answer to another
#[test]
fn a_write_spelled_by_another_devices_registers_isnt_run() {
    let spelled = write_register(OURS, SPELLED, 0xBEEF);
    let answer = rtu(2, &[&[0x03, 0x08][..], &spelled].concat());
    for reads in [Reads::Frames, Reads::Bytes, Reads::Torn(6)] {
        let turns = [other(read(4), answer.clone()), OURS_7];
        check(&turns, reads, T3_5_AT_9600);
    }
}

// catches a server that takes the first byte of a broadcast read with an answer as the answer's end:
// an answer of one register and a zero always have the CRC of a request
#[test]
fn a_broadcast_read_with_an_answer_is_run() {
    let mut registers = Registers::default();
    let mut harness = Harness::new(Server::rtu(9600), UnitOne(&mut registers));
    harness.send(&read(1));
    harness.send(&[rtu(2, &[0x03, 0x02, 1, 2]), write_register(0, 0x10, 7)].concat());
    drop(harness);
    assert_eq!(registers.written, [Indexed::new(0x10, 7)]);
}

// catches a server that takes a request sent again for the answer to the first: with a byte count's
// worth of address, or a zero behind it, one has the CRC of the other
#[test]
fn a_request_sent_again_isnt_taken_for_its_answer() {
    let spelled = write_register(OURS, SPELLED, 0xBEEF);
    let answer = rtu(2, &[&[0x03, 0x08][..], &spelled].concat());
    for address in [3, 4] {
        let again = Turn::Other(Other {
            request: rtu(2, &[0x03, address, 0x00, 0x00, 0x04]),
            again: true,
            moves_on: None,
            stutters: false,
            answer: Some(answer.clone()),
        });
        check(&[again, OURS_7], Reads::Frames, T3_5_AT_9600);
    }

    let mut registers = Registers::default();
    let mut harness = Harness::new(Server::rtu(9600), UnitOne(&mut registers));
    let request = rtu(2, &[0x03, 0x04, 0x00, 0x00, 0x02]);
    harness.send(&request);
    harness.advance(TIMEOUT);
    harness.send(&[request, write_register(0, 0x10, 7)].concat());
    drop(harness);
    assert_eq!(registers.written, [Indexed::new(0x10, 7)]);
}

// catches a server that expects an answer only until the line goes silent, since a device may take
// longer than that to answer
#[test]
fn an_answer_that_comes_after_the_silence_is_skipped() {
    let answer = rtu(2, &[0x03, 0x02, 0x44, 0x05]);
    let mut registers = Registers::default();
    let mut harness = Harness::new(Server::rtu(9600), UnitOne(&mut registers));
    harness.send(&read(1));
    harness.advance(TIMEOUT);
    harness.send(&answer);
    harness.advance(T3_5_AT_9600);
    let ours = write_register(OURS, 0x10, 7);
    harness.send(&ours);
    harness.advance(T3_5_AT_9600);
    assert_eq!(harness.take_written(), ours);
}
