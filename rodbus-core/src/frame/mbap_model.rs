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
use crate::frame::mbap::constants::{HEADER_LENGTH, MAX_FRAME_LENGTH};
use crate::frame::mbap::format_mbap;
use crate::frame::mbap_harness::{read_chunks, MockBody, Outcome};
use crate::frame::{FrameHeader, FramedReader, FunctionField, TxId};
use crate::test_support::mbap;

/// The length field of a frame carrying the largest PDU: the unit id and 253 bytes
const LARGEST_LENGTH: u16 = 254;

#[derive(Clone, Debug)]
struct MbapFrame {
    tx_id: u16,
    unit: u8,
    /// the function code and the rest of the PDU, if the frame has any
    pdu: Option<(u8, Vec<u8>)>,
}

impl MbapFrame {
    fn pdu(&self) -> Vec<u8> {
        match &self.pdu {
            None => Vec::new(),
            Some((function, body)) => core::iter::once(*function)
                .chain(body.iter().copied())
                .collect(),
        }
    }

    fn encode(&self) -> Vec<u8> {
        mbap(self.tx_id, self.unit, &self.pdu())
    }

    fn read(&self) -> Outcome {
        Outcome::Frame {
            header: FrameHeader::new_tcp_header(UnitId::new(self.unit), TxId::new(self.tx_id)),
            payload: self.pdu(),
        }
    }
}

fn frame() -> impl Strategy<Value = MbapFrame> {
    let body = prop_oneof![Just(0usize), Just(252), 0usize..=252]
        .prop_flat_map(|len| prop::collection::vec(any::<u8>(), len));
    (
        any::<u16>(),
        any::<u8>(),
        prop::option::weighted(0.8, (any::<u8>(), body)),
    )
        .prop_map(|(tx_id, unit, pdu)| MbapFrame { tx_id, unit, pdu })
}

fn chunk_sizes() -> impl Strategy<Value = Vec<usize>> {
    prop::collection::vec(prop_oneof![Just(1usize), 1usize..=300], 1..=8)
}

fn protocol_id() -> impl Strategy<Value = u16> {
    prop_oneof![Just(0u16), any::<u16>()]
}

fn length_field() -> impl Strategy<Value = u16> {
    prop_oneof![
        Just(0u16),
        Just(1),
        Just(LARGEST_LENGTH),
        Just(LARGEST_LENGTH.checked_add(1).unwrap()),
        any::<u16>(),
    ]
}

fn header(tx_id: u16, protocol_id: u16, length: u16, unit: u8) -> [u8; 7] {
    let [tx_high, tx_low] = tx_id.to_be_bytes();
    let [protocol_high, protocol_low] = protocol_id.to_be_bytes();
    let [length_high, length_low] = length.to_be_bytes();
    [
        tx_high,
        tx_low,
        protocol_high,
        protocol_low,
        length_high,
        length_low,
        unit,
    ]
}

/// A stream of valid frames, frame headers with any fields, and arbitrary bytes, or only
/// arbitrary bytes
fn stream() -> impl Strategy<Value = Vec<u8>> {
    let piece = prop_oneof![
        frame().prop_map(|frame| frame.encode()),
        (any::<u16>(), protocol_id(), length_field(), any::<u8>()).prop_map(
            |(tx_id, protocol, length, unit)| header(tx_id, protocol, length, unit).to_vec()
        ),
        prop::collection::vec(any::<u8>(), 0..=16),
    ];
    prop_oneof![
        prop::collection::vec(any::<u8>(), 0..=600),
        prop::collection::vec(piece, 0..=8).prop_map(|pieces| {
            let mut stream = pieces.concat();
            stream.truncate(600);
            stream
        }),
    ]
}

/// The function field that `format_mbap` writes as `function`, if there is one
fn function_field(function: u8) -> Option<FunctionField> {
    match FunctionCode::get(function) {
        Some(code) => Some(FunctionField::Valid(code)),
        None if function & 0x80 != 0 => Some(FunctionField::UnknownFunction(function & 0x7F)),
        None => None,
    }
}

/// `format_mbap` writes the same bytes as the test's encoder
fn check_format_mbap(frame: &MbapFrame) {
    let Some((function, body)) = &frame.pdu else {
        return;
    };
    let Some(function) = function_field(*function) else {
        return;
    };
    let mut buffer = [0; MAX_FRAME_LENGTH];
    let mut cursor = WriteCursor::new(&mut buffer);
    format_mbap(
        &mut cursor,
        UnitId::new(frame.unit),
        TxId::new(frame.tx_id),
        function,
        &MockBody { body },
    )
    .unwrap();
    let len = cursor.position();
    assert_eq!(&buffer[..len], frame.encode());
}

/// Splits `stream` into chunks of the given sizes, starting over at the first when they run out
fn split<'a>(mut stream: &'a [u8], sizes: &[usize]) -> Vec<&'a [u8]> {
    let mut chunks = Vec::new();
    for size in sizes.iter().cycle() {
        if stream.is_empty() {
            break;
        }
        let (chunk, rest) = stream.split_at_checked(*size).unwrap_or((stream, &[]));
        chunks.push(chunk);
        stream = rest;
    }
    chunks
}

/// The index of the chunk holding the byte at `offset` of the stream the chunks split
fn chunk_holding(chunks: &[&[u8]], offset: usize) -> usize {
    let mut end: usize = 0;
    chunks
        .iter()
        .position(|chunk| {
            end = end.checked_add(chunk.len()).unwrap();
            offset < end
        })
        .unwrap()
}

/// Reading the frames, written in chunks of the given sizes, gives each frame on the
/// chunk holding its last byte
fn check_reads_frames(reader: &mut FramedReader, frames: &[MbapFrame], sizes: &[usize]) {
    let stream: Vec<u8> = frames.iter().flat_map(MbapFrame::encode).collect();
    let chunks = split(&stream, sizes);
    let mut end: usize = 0;
    let expected: Vec<(usize, Outcome)> = frames
        .iter()
        .map(|frame| {
            end = end.checked_add(frame.encode().len()).unwrap();
            let last = end.checked_sub(1).unwrap();
            (chunk_holding(&chunks, last), frame.read())
        })
        .collect();
    assert_eq!(read_chunks(reader, &chunks), expected);
}

/// What the reader produces for the frame header, with this much of the body after it.
///
/// It refuses an unknown protocol id first, then a length too big to be a frame, then a
/// length of zero, which can't count the unit id; otherwise it reads a frame whose PDU is
/// the rest of the length, once all of it has arrived. A refused header ends the
/// session, so how much of the stream it consumed isn't pinned.
fn check_header(header: [u8; 7], split_at: usize, body: &[u8], next: &MbapFrame) {
    let [_, _, protocol_high, protocol_low, length_high, length_low, _] = header;
    let protocol_id = u16::from_be_bytes([protocol_high, protocol_low]);
    let length = u16::from_be_bytes([length_high, length_low]);
    let refused = if protocol_id != 0 {
        Some(FrameParseError::UnknownProtocolId(protocol_id))
    } else if length > LARGEST_LENGTH {
        Some(FrameParseError::FrameLengthTooBig(
            length.into(),
            LARGEST_LENGTH.into(),
        ))
    } else if length == 0 {
        Some(FrameParseError::MbapLengthZero)
    } else {
        None
    };

    let (first, second) = header.split_at_checked(split_at).unwrap();
    let mut chunks = vec![first, second];
    let mut reader = FramedReader::tcp();
    match refused {
        Some(error) => {
            assert_eq!(
                read_chunks(&mut reader, &chunks),
                [(1, Outcome::Error(error))]
            );
        }
        None => {
            let pdu_length = usize::from(length).checked_sub(1).unwrap();
            let pdu = &body[..pdu_length];
            // all but the last byte of the PDU, then the last byte
            if let Some((last, rest)) = pdu.split_last() {
                chunks.push(rest);
                chunks.push(core::slice::from_ref(last));
            }
            let [tx_high, tx_low, _, _, _, _, unit] = header;
            let frame = Outcome::Frame {
                header: FrameHeader::new_tcp_header(
                    UnitId::new(unit),
                    TxId::new(u16::from_be_bytes([tx_high, tx_low])),
                ),
                payload: pdu.to_vec(),
            };
            let last = chunks.len().checked_sub(1).unwrap();
            assert_eq!(read_chunks(&mut reader, &chunks), [(last, frame)]);
        }
    }

    // the reader starts over after the frame
    check_reads_frames(&mut reader, core::slice::from_ref(next), &[usize::MAX]);
}

/// Reading the stream in chunks gives what reading it at once does, each frame or error
/// on the chunk holding its last byte
fn check_chunking_doesnt_matter(stream: &[u8], sizes: &[usize]) {
    let at_once = read_chunks(&mut FramedReader::tcp(), &[stream]);
    let chunks = split(stream, sizes);
    let mut end: usize = 0;
    let expected: Vec<(usize, Outcome)> = at_once
        .into_iter()
        .map(|(chunk, outcome)| {
            assert_eq!(chunk, 0);
            let len = match &outcome {
                Outcome::Frame { payload, .. } => payload.len(),
                Outcome::Error(_) => 0,
            };
            end = end
                .checked_add(HEADER_LENGTH)
                .and_then(|end| end.checked_add(len))
                .unwrap();
            let last = end.checked_sub(1).unwrap();
            (chunk_holding(&chunks, last), outcome)
        })
        .collect();
    assert_eq!(read_chunks(&mut FramedReader::tcp(), &chunks), expected);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn reads_frames_however_the_stream_is_chunked(
        frames in prop::collection::vec(frame(), 1..=8),
        sizes in chunk_sizes(),
    ) {
        for frame in &frames {
            check_format_mbap(frame);
        }
        check_reads_frames(&mut FramedReader::tcp(), &frames, &sizes);
    }

    #[test]
    fn validates_the_header_before_reading_the_pdu(
        tx_id in any::<u16>(),
        protocol_id in protocol_id(),
        length in length_field(),
        unit in any::<u8>(),
        split_at in 1usize..HEADER_LENGTH,
        body in prop::collection::vec(any::<u8>(), 253),
        next in frame(),
    ) {
        check_header(header(tx_id, protocol_id, length, unit), split_at, &body, &next);
    }

    #[test]
    fn any_stream_reads_the_same_in_chunks_as_at_once(
        stream in stream(),
        sizes in chunk_sizes(),
    ) {
        check_chunking_doesnt_matter(&stream, &sizes);
    }
}
