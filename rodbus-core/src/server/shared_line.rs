// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! An RTU server on a line with other devices, whose requests and answers it hears too
//!
//! The server serves unit 1. A master takes turns with units 1, 2 and 8 and with all of them, and
//! units 2 and 8 answer it, refuse, or stay silent. The server has to run the master's writes to it
//! and to all units, each once and in order, answer the ones to it, and do nothing else, however the
//! bytes are cut into reads. Some of the other devices' registers spell a whole write to unit 1.
//!
//! The line carries only what the devices sent. RTU doesn't tell frames apart by their content
//! alone, so a frame whose first bytes also have the CRC of a shorter one isn't generated.

use std::mem;
use std::time::Duration;

use proptest::prelude::*;

use super::*;
use crate::app::types::Indexed;
use crate::test_support::{copy_into, rtu, with_crc, CHAR_TIME_AT_9600, T3_5_AT_9600};

/// The unit the server serves
const OURS: u8 = 1;

/// The register that only the writes spelled in other devices' answers name
const SPELLED: u16 = 0x77;

/// Longer than the silence that ends a partial request, as a master waits for a device that's gone
const TIMEOUT: Duration = Duration::from_millis(200);

/// One turn of the master
#[derive(Clone, Debug)]
enum Turn {
    /// it writes this to a register of unit 1, which answers with the same bytes
    Ours(u16),
    /// it writes this to a register of every unit, which nobody answers
    Broadcast(u16),
    /// it sends a request to another unit, which answers, unless it's gone
    Other {
        request: Vec<u8>,
        /// whether it sent the request before, without an answer
        again: bool,
        answer: Option<Vec<u8>>,
    },
}

/// The frame of a write of `value` to the register at `index` of `unit`
fn write_register(unit: u8, index: u16, value: u16) -> Vec<u8> {
    let [index_high, index_low] = index.to_be_bytes();
    let [high, low] = value.to_be_bytes();
    rtu(unit, &[0x06, index_high, index_low, high, low])
}

/// Whether some of the first bytes of `frame` are a whole frame too, by their CRC
fn starts_with_another(frame: &[u8]) -> bool {
    (2..frame.len()).any(|length| {
        let shorter = with_crc(&frame[..length]);
        shorter.len() < frame.len() && frame.starts_with(&shorter)
    })
}

/// The values of `count` registers, or a write to unit 1 among them where it fits
fn registers(count: usize) -> impl Strategy<Value = Vec<u8>> {
    let spelled = write_register(OURS, SPELLED, 0xBEEF);
    let size = count.saturating_mul(2);
    let last = size.saturating_sub(spelled.len());
    let at = (0..=last, any::<bool>());
    (prop::collection::vec(any::<u8>(), size), at).prop_map(move |(mut data, (at, spell))| {
        if let Some(space) = data
            .get_mut(at..)
            .filter(|x| spell && x.len() >= spelled.len())
        {
            copy_into(space, &spelled);
        }
        data
    })
}

/// A read of 1 to 40 registers of `unit`, or of as many bytes of bits, or a write of them, and what the
/// unit answers
fn exchange(unit: u8) -> impl Strategy<Value = (Vec<u8>, Vec<u8>)> {
    let function = prop::sample::select(vec![0x01u8, 0x02, 0x03, 0x04, 0x0F, 0x10]);
    let count = prop_oneof![1usize..=5, 1usize..=40];
    (count, function, any::<u16>()).prop_flat_map(move |(count, function, address)| {
        registers(count).prop_map(move |data| {
            let bytes = u8::try_from(data.len()).unwrap();
            let bits = matches!(function, 0x01 | 0x02 | 0x0F);
            let quantity = if bits {
                count.saturating_mul(16)
            } else {
                count
            };
            let [high, low] = address.to_be_bytes();
            let [quantity_high, quantity_low] = u16::try_from(quantity).unwrap().to_be_bytes();
            let start = [function, high, low, quantity_high, quantity_low];
            if matches!(function, 0x0F | 0x10) {
                let request = [&start[..], &[bytes], &data].concat();
                (rtu(unit, &request), rtu(unit, &start))
            } else {
                let answer = [&[function, bytes][..], &data].concat();
                (rtu(unit, &start), rtu(unit, &answer))
            }
        })
    })
}

/// A write of one register or coil of `unit`, which the unit answers with the same bytes
fn single_write(unit: u8) -> impl Strategy<Value = (Vec<u8>, Vec<u8>)> {
    let register = (any::<u16>(), any::<u16>())
        .prop_map(move |(index, value)| write_register(unit, index, value));
    let coil =
        any::<[u8; 2]>().prop_map(move |[high, low]| rtu(unit, &[0x05, high, low, 0xFF, 0x00]));
    prop_oneof![register, coil].prop_map(|request| (request.clone(), request))
}

fn turn() -> impl Strategy<Value = Turn> {
    let other = prop::sample::select(vec![2u8, 8]).prop_flat_map(|unit| {
        let exchange = prop_oneof![4 => exchange(unit), 1 => single_write(unit)];
        (exchange, 0..10u8, 0..4u8).prop_map(move |((request, answer), how, again)| {
            let answer = match how {
                0 => None,
                1 => Some(rtu(unit, &[request[1] | 0x80, 0x02])),
                _ => Some(answer),
            };
            Turn::Other {
                request,
                again: again == 0,
                answer,
            }
        })
    });
    let other = other.prop_filter("a frame that starts with another", |turn| match turn {
        Turn::Other {
            request, answer, ..
        } => !starts_with_another(request) && !answer.as_deref().is_some_and(starts_with_another),
        _ => true,
    });
    prop_oneof![
        3 => any::<u16>().prop_map(Turn::Ours),
        1 => any::<u16>().prop_map(Turn::Broadcast),
        6 => other,
    ]
}

/// How the line's bytes reach the server
#[derive(Clone, Copy, Debug)]
enum Reads {
    /// a frame at a time
    Frames,
    /// a byte at a time
    Bytes,
    /// up to this many bytes at the end of a frame, or all of it, with the start of the next, if the
    /// server has nothing to write in between
    Torn(usize),
}

/// The master's turns, as the frames the server hears; it's `true` for those the server answers
fn frames(turns: &[Turn]) -> Vec<(Vec<u8>, bool)> {
    let mut frames = Vec::new();
    for turn in turns {
        match turn {
            Turn::Ours(value) => frames.push((write_register(OURS, 0x10, *value), true)),
            Turn::Broadcast(value) => frames.push((write_register(0, 0x10, *value), false)),
            Turn::Other {
                request,
                again,
                answer,
            } => {
                frames.extend(again.then(|| (request.clone(), false)));
                frames.push((request.clone(), false));
                frames.extend(answer.clone().map(|answer| (answer, false)));
            }
        }
    }
    frames
}

/// Run a server on the line `turns` make, and compare what it does with what the master asked of it
fn check(turns: &[Turn], reads: Reads, gap: Duration) {
    let mut registers = Registers::default();
    let mut harness = Harness::new(Server::rtu(9600), UnitOne(&mut registers));
    let mut written = Vec::new();
    // the end of a frame that arrives late
    let mut late = Vec::new();
    for (frame, answered) in frames(turns) {
        let mut bytes = mem::take(&mut late);
        bytes.extend_from_slice(&frame);
        match reads {
            Reads::Torn(at) if !answered => {
                let first = bytes.len().saturating_sub(at.min(frame.len()));
                harness.send(&bytes[..first]);
                late = bytes[first..].to_vec();
            }
            Reads::Frames | Reads::Torn(_) => harness.send(&bytes),
            Reads::Bytes => bytes.iter().for_each(|byte| harness.send(&[*byte])),
        }
        harness.advance(gap);
        if answered {
            // the answer takes as long on the line as the request, then the master leaves a gap
            harness.advance(CHAR_TIME_AT_9600.saturating_mul(8));
            harness.advance(T3_5_AT_9600);
            written.extend(frame);
        }
    }
    harness.send(&late);
    harness.advance(TIMEOUT);
    assert_eq!(harness.take_written(), written);
    drop(harness);

    let expected: Vec<_> = turns
        .iter()
        .filter_map(|turn| match turn {
            Turn::Ours(value) | Turn::Broadcast(value) => Some(Indexed::new(0x10, *value)),
            Turn::Other { .. } => None,
        })
        .collect();
    assert_eq!(registers.written, expected);
}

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
    // the next request for it; and one that stops expecting an answer that arrives in parts
    #[test]
    fn a_server_runs_the_masters_requests_to_it_and_nothing_else(
        turns in prop::collection::vec(turn(), 1..=12),
        reads in reads(),
        gap in gap(),
    ) {
        // the end of a torn frame can't arrive after the silence that drops its start
        let gap = if matches!(reads, Reads::Torn(_)) { T3_5_AT_9600 } else { gap };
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
    let turns = [
        other(write.clone(), write),
        other(read, answer),
        Turn::Ours(7),
    ];
    check(&turns, Reads::Frames, T3_5_AT_9600);
}

/// A read of `count` registers of unit 2
fn read(count: u8) -> Vec<u8> {
    rtu(2, &[0x03, 0x00, 0x00, 0x00, count])
}

fn other(request: Vec<u8>, answer: Vec<u8>) -> Turn {
    Turn::Other {
        request,
        again: false,
        answer: Some(answer),
    }
}

// catches a server that loses the request behind an answer whose CRC makes it look like the start of
// a longer request
#[test]
fn a_request_behind_an_answer_that_looks_unfinished_is_answered() {
    let answer = rtu(2, &[0x03, 0x02, 0x44, 0x05]);
    check(
        &[other(read(1), answer), Turn::Ours(7)],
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
        &[other(request, exception), Turn::Ours(7)],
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
        let turns = [other(read(4), answer.clone()), Turn::Ours(7)];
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
        let again = Turn::Other {
            request: rtu(2, &[0x03, address, 0x00, 0x00, 0x04]),
            again: true,
            answer: Some(answer.clone()),
        };
        check(&[again, Turn::Ours(7)], Reads::Frames, T3_5_AT_9600);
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
