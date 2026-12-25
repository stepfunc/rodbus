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
use crate::frame::mbap_harness::{read_chunks, MockBody, Outcome};
use crate::frame::{FrameHeader, FramedReader, FunctionField, TxId};
use crate::test_support::{mbap, split};

/// The transaction id, protocol id, length and unit id
const HEADER_LENGTH: usize = 7;

/// The length field of a frame carrying the largest PDU: the unit id and 253 bytes
const LARGEST_LENGTH: u16 = 254;

/// Take what `held` starts with: a frame once all of it is there, or the error of a bad header
///
/// An unknown protocol id is refused first, then a length too big to be a frame, then a length of zero,
/// which can't count the unit id
fn next(held: &mut Vec<u8>) -> Option<Outcome> {
    let [tx_high, tx_low, protocol_high, protocol_low, length_high, length_low, unit] =
        *held.first_chunk::<HEADER_LENGTH>()?;
    let protocol_id = u16::from_be_bytes([protocol_high, protocol_low]);
    let length = u16::from_be_bytes([length_high, length_low]);
    if protocol_id != 0 {
        return Some(Outcome::Error(FrameParseError::UnknownProtocolId(
            protocol_id,
        )));
    }
    if length > LARGEST_LENGTH {
        let error = FrameParseError::FrameLengthTooBig(length.into(), LARGEST_LENGTH.into());
        return Some(Outcome::Error(error));
    }
    if length == 0 {
        return Some(Outcome::Error(FrameParseError::MbapLengthZero));
    }
    // the length counts what follows it
    let (frame, rest) = held.split_at_checked(usize::from(length).saturating_add(6))?;
    let payload = frame[HEADER_LENGTH..].to_vec();
    *held = rest.to_vec();
    Some(Outcome::Frame {
        header: FrameHeader::Tcp {
            unit_id: UnitId::new(unit),
            tx_id: TxId::new(u16::from_be_bytes([tx_high, tx_low])),
        },
        payload,
    })
}

/// Check what the reader returns after each chunk, up to the first bad header, which ends the session
fn check(stream: &[u8], sizes: &[usize]) {
    let mut reader = FramedReader::tcp();
    let mut held = vec![];
    for chunk in split(stream, sizes) {
        held.extend(chunk);
        let mut expected = vec![];
        while let Some(outcome) = next(&mut held) {
            let ends = matches!(outcome, Outcome::Error(_));
            expected.push((0, outcome));
            if ends {
                assert_eq!(read_chunks(&mut reader, &[chunk]), expected);
                return;
            }
        }
        assert_eq!(read_chunks(&mut reader, &[chunk]), expected);
    }
}

/// The bytes after the unit id, often none or as many as there can be
fn pdu() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![Just(0usize), Just(253), 0..=253usize]
        .prop_flat_map(|length| prop::collection::vec(any::<u8>(), length))
}

/// Modbus's id of zero, one whose low byte alone is zero, or any
fn protocol_id() -> impl Strategy<Value = u16> {
    prop_oneof![4 => Just(0u16), 1 => Just(0x0100), 1 => any::<u16>()]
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

/// The function field that `format_mbap` writes as `function`, if there is one
fn function_field(function: u8) -> Option<FunctionField> {
    match FunctionCode::get(function) {
        Some(code) => Some(FunctionField::Valid(code)),
        None if function & 0x80 != 0 => Some(FunctionField::UnknownFunction(function & 0x7F)),
        None => None,
    }
}

/// Every function code that a frame is written with
fn function_codes() -> Vec<u8> {
    (0..=u8::MAX)
        .filter(|code| function_field(*code).is_some())
        .collect()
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
        code in prop::sample::select(function_codes()),
        body in prop_oneof![Just(0), Just(252), 0..=252usize]
            .prop_flat_map(|length| prop::collection::vec(any::<u8>(), length)),
    ) {
        let function = function_field(code).unwrap();
        let mut buffer = [0; 260];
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
