// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! MBAP frames written and read, checked against the tests' own encoder and reading of the header

use proptest::prelude::*;
use scursor::WriteCursor;

use crate::app::error::FrameParseError;
use crate::app::function::FunctionCode;
use crate::app::types::UnitId;
use crate::frame::mbap::format_mbap;
use crate::frame::mbap_harness::{MockBody, Outcome, read_chunks};
use crate::frame::{FrameHeader, FramedReader, FunctionField, TxId};
use crate::test_support::{mbap, split};

/// The transaction id, protocol id, length and unit id
const HEADER_LENGTH: usize = 7;

/// The length field of a frame carrying the largest PDU: the unit id and 253 bytes
const LARGEST_LENGTH: u16 = 254;

/// What a stream starts with
enum Next<'a> {
    /// not all of a frame, or of its header
    Incomplete,
    /// a frame, and what follows it
    Frame(Outcome, &'a [u8]),
    /// a header that is refused, with an error for each thing wrong with it
    Refused(Vec<FrameParseError>),
}

fn next(stream: &[u8]) -> Next<'_> {
    let Some(header) = stream.first_chunk::<HEADER_LENGTH>() else {
        return Next::Incomplete;
    };
    let [
        tx_high,
        tx_low,
        protocol_high,
        protocol_low,
        length_high,
        length_low,
        unit,
    ] = *header;
    let protocol_id = u16::from_be_bytes([protocol_high, protocol_low]);
    let length = u16::from_be_bytes([length_high, length_low]);
    let too_big = FrameParseError::FrameLengthTooBig(length.into(), LARGEST_LENGTH.into());
    let errors = [
        (
            protocol_id != 0,
            FrameParseError::UnknownProtocolId(protocol_id),
        ),
        (length > LARGEST_LENGTH, too_big),
        // it can't count the unit id
        (length == 0, FrameParseError::MbapLengthZero),
    ];
    let errors: Vec<_> = errors.into_iter().filter(|x| x.0).map(|x| x.1).collect();
    if !errors.is_empty() {
        return Next::Refused(errors);
    }
    // the length counts what follows it
    let end = usize::from(length).saturating_add(6);
    let Some((frame, rest)) = stream.split_at_checked(end) else {
        return Next::Incomplete;
    };
    let header = FrameHeader::Tcp {
        unit_id: UnitId::new(unit),
        tx_id: TxId::new(u16::from_be_bytes([tx_high, tx_low])),
    };
    let payload = frame[HEADER_LENGTH..].to_vec();
    Next::Frame(Outcome::Frame { header, payload }, rest)
}

/// Check what the reader returns and after which chunk, up to the first bad header, which ends the
/// session
fn check(stream: &[u8], sizes: &[usize]) {
    let chunks = split(stream, sizes);
    let (mut expected, mut errors) = (vec![], vec![]);
    let mut held = vec![];
    for (index, chunk) in chunks.iter().enumerate() {
        held.extend(*chunk);
        while let Next::Frame(frame, rest) = next(&held) {
            expected.push((index, frame));
            held = rest.to_vec();
        }
        if let Next::Refused(refused) = next(&held) {
            errors = refused
                .into_iter()
                .map(|x| (index, Outcome::Error(x)))
                .collect();
            break;
        }
    }
    let mut outcomes = read_chunks(&mut FramedReader::tcp(), &chunks);
    if !errors.is_empty() {
        // any of what is wrong with the header may be the reason
        assert!(errors.contains(&outcomes.pop().unwrap()));
    }
    assert_eq!(outcomes, expected);
}

/// The bytes after the unit id, often none, only a function code, or as many as there can be
fn pdu() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![Just(0usize), Just(1), Just(253), 0..=253usize]
        .prop_flat_map(|length| prop::collection::vec(any::<u8>(), length))
}

/// Modbus's id of zero, one of whose bytes alone isn't zero, or any
fn protocol_id() -> impl Strategy<Value = u16> {
    prop_oneof![4 => Just(0u16), 1 => Just(1), 1 => Just(0x0100), 1 => any::<u16>()]
}

fn length_field() -> impl Strategy<Value = u16> {
    let around = LARGEST_LENGTH..=LARGEST_LENGTH.saturating_add(1);
    prop_oneof![0..=1u16, around, any::<u16>()]
}

/// A stream of frames, headers with any fields, and arbitrary bytes
fn stream() -> impl Strategy<Value = Vec<u8>> {
    let piece = prop_oneof![
        8 => (any::<u16>(), any::<u8>(), pdu()).prop_map(|(tx_id, unit, pdu)| mbap(tx_id, unit, &pdu)),
        2 => (any::<u16>(), protocol_id(), length_field(), any::<u8>()).prop_map(
            |(tx_id, protocol_id, length, unit)| {
                let words = [tx_id, protocol_id, length].map(u16::to_be_bytes);
                [&words.concat()[..], &[unit]].concat()
            },
        ),
        1 => prop::collection::vec(any::<u8>(), 0..=16),
    ];
    prop::collection::vec(piece, 1..=8).prop_map(|pieces| pieces.concat())
}

/// Every function code that a frame is written with, and how `format_mbap` is told it
fn functions() -> Vec<(u8, FunctionField)> {
    let known = (0..0x80u8).filter_map(|code| Some((code, FunctionCode::get(code)?)));
    let valid = known
        .clone()
        .map(|(code, x)| (code, FunctionField::Valid(x)));
    let exceptions = known.map(|(code, x)| (code | 0x80, FunctionField::Exception(x)));
    let unknown = (0..0x80u8).map(|code| (code | 0x80, FunctionField::UnknownFunction(code)));
    valid.chain(exceptions).chain(unknown).collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1024))]

    // catches a header that's refused too early, too late or for the wrong field, a length that's off by
    // one, and a frame that's lost, or read before or after the read that completes it
    #[test]
    fn any_stream_is_read_as_its_headers_say(
        stream in stream(),
        sizes in prop::collection::vec(prop_oneof![Just(1), 1..=300usize], 1..=8),
    ) {
        check(&stream, &sizes);
    }

    #[test]
    fn a_frame_is_written_as_its_fields_say(
        tx_id in any::<u16>(),
        unit in any::<u8>(),
        (code, function) in prop::sample::select(functions()),
        body in prop_oneof![Just(0), Just(252), 0..=252usize]
            .prop_flat_map(|length| prop::collection::vec(any::<u8>(), length)),
    ) {
        // whatever was there is overwritten
        let mut buffer = [0xA5; 260];
        let mut cursor = WriteCursor::new(&mut buffer);
        let body = &body[..];
        let (unit_id, tx) = (UnitId::new(unit), TxId::new(tx_id));
        let pdu = format_mbap(&mut cursor, unit_id, tx, function, &MockBody { body }).unwrap();
        let length = cursor.position();
        let frame = mbap(tx_id, unit, &[&[code], body].concat());
        prop_assert_eq!(&buffer[..length], frame);
        prop_assert_eq!(pdu, HEADER_LENGTH..length);
    }
}
