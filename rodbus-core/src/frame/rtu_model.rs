// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! RTU parsers and readers against a model of the framing

use core::time::Duration;

use proptest::prelude::*;

use crate::app::error::FrameParseError;
use crate::app::function::FunctionCode;
use crate::app::types::UnitId;
use crate::frame::buffer::ReadBuffer;
use crate::frame::rtu::{DiscardReason, DiscardReport, RtuParser};
use crate::frame::rtu_harness::*;
use crate::frame::{FrameDestination, FrameHeader, FrameType, FramedReader, FunctionField};
use crate::test_support::with_crc;

/// The largest RTU frame: the address, the largest PDU and the CRC
const MAX_RTU_FRAME_LENGTH: usize = 256;

#[derive(Clone, Copy, Debug)]
enum Direction {
    Request,
    Response,
}

impl Direction {
    fn parser(self) -> RtuParser {
        match self {
            Direction::Request => RtuParser::new_request_parser(BAUD_RATE),
            Direction::Response => RtuParser::new_response_parser(BAUD_RATE),
        }
    }
}

/// What the PDU's leading bytes say about its length
#[derive(Clone, Copy, Debug, PartialEq)]
enum PduLength {
    /// The function code has no length for this direction
    Unknown,
    /// The length depends on a byte count that hasn't arrived
    NeedsByteCount,
    /// The PDU is this long, function code included
    Known(usize),
}

/// The PDU length the MODBUS Application Protocol Specification V1.1b3 gives for the PDU
/// that starts `pdu`: 6.1-6.6, 6.11 and 6.12 for the requests and responses, 7 for
/// exception responses
fn pdu_length(direction: Direction, pdu: &[u8]) -> PduLength {
    let byte_count_at = |index: usize| match pdu.get(index) {
        // the fields up to the byte count, the byte count, then that many bytes
        Some(count) => {
            let length = index.checked_add(1).unwrap();
            PduLength::Known(length.checked_add(usize::from(*count)).unwrap())
        }
        None => PduLength::NeedsByteCount,
    };
    match (direction, pdu.first().copied()) {
        (_, None) => PduLength::NeedsByteCount,
        // function code, an address, and a quantity or value
        (Direction::Request, Some(0x01..=0x06)) => PduLength::Known(5),
        // function code, address, quantity, byte count
        (Direction::Request, Some(0x0F | 0x10)) => byte_count_at(5),
        // function code and exception code
        (Direction::Response, Some(0x80..=0xFF)) => PduLength::Known(2),
        // function code, byte count
        (Direction::Response, Some(0x01..=0x04)) => byte_count_at(1),
        // function code, address, and a quantity or value
        (Direction::Response, Some(0x05 | 0x06 | 0x0F | 0x10)) => PduLength::Known(5),
        _ => PduLength::Unknown,
    }
}

/// The address, the PDU and the CRC
fn frame_length(pdu_length: usize) -> usize {
    pdu_length.checked_add(3).unwrap()
}

/// The fields of a parsed frame
#[derive(Debug, PartialEq)]
struct ParsedFrame {
    header: FrameHeader,
    frame_type: Option<(FrameDestination, u16)>,
    payload: Vec<u8>,
}

/// What a parse returns
#[derive(Debug, PartialEq)]
enum Parsed {
    Incomplete,
    Frame(ParsedFrame),
}

/// What the bytes at the start of a stream are
enum Candidate {
    /// They don't tell yet
    Incomplete,
    /// They can't start a frame, which the first `usize` of them tell
    Bad(FrameParseError, usize),
    /// A frame this many bytes long
    Frame(ParsedFrame, usize),
}

/// What `bytes` start with, following Serial Line V1.02 2.5.1 for the frame: the address,
/// the PDU, a CRC sent low byte first, at most 256 bytes in all
fn candidate(direction: Direction, bytes: &[u8]) -> Candidate {
    let Some((address, pdu)) = bytes.split_first() else {
        return Candidate::Incomplete;
    };
    let pdu_length = match pdu_length(direction, pdu) {
        PduLength::Unknown => {
            // the address and the function code
            return Candidate::Bad(FrameParseError::UnknownFunctionCode(pdu[0]), 2);
        }
        PduLength::NeedsByteCount => return Candidate::Incomplete,
        PduLength::Known(length) => length,
    };
    // the largest PDU on a serial line (Application Protocol V1.1b3 4.1)
    if pdu_length > MAX_PDU_LENGTH {
        let error = FrameParseError::FrameLengthTooBig(pdu_length, MAX_PDU_LENGTH);
        // only a byte count makes a PDU that long, which tells once it arrives: after
        // the address, the function code, and for a request the address and quantity
        let through_byte_count = match direction {
            Direction::Request => 7,
            Direction::Response => 3,
        };
        return Candidate::Bad(error, through_byte_count);
    }
    let length = frame_length(pdu_length);
    if bytes.len() < length {
        return Candidate::Incomplete;
    }
    let (adu, received) = bytes[..length].split_last_chunk::<2>().unwrap();
    let received = u16::from_le_bytes(*received);
    let expected = u16::from_le_bytes(*with_crc(adu).last_chunk().unwrap());
    if received != expected {
        let error = FrameParseError::CrcValidationFailure(received, expected);
        return Candidate::Bad(error, length);
    }
    // address 0 is the broadcast address (Serial Line V1.02 2.2)
    let destination = match address {
        0 => FrameDestination::Broadcast,
        id => FrameDestination::UnitId(UnitId::new(*id)),
    };
    let frame = ParsedFrame {
        header: FrameHeader::new_rtu_header(destination),
        frame_type: Some((destination, received)),
        payload: adu[1..].to_vec(),
    };
    Candidate::Frame(frame, length)
}

/// What a reader does with a stream while the line isn't silent: it reads each frame that
/// starts where the last ended, and drops a byte that can't start one (Serial Line V1.02
/// 2.5.1.1, 2.5.1.2)
struct Model {
    /// the frames, each with the bytes dropped before it, and the index of the last
    /// byte the reader needs to return it: the frame's last, or a later one an earlier
    /// candidate needed to be refused
    frames: Vec<ModelFrame>,
    /// how many bytes it consumed
    consumed: usize,
    /// how many it dropped since the last frame, and why the first
    discarded: Option<(usize, DiscardReason)>,
}

struct ModelFrame {
    frame: ParsedFrame,
    dropped_before: Option<(usize, DiscardReason)>,
    returned_at: usize,
}

/// The [`Model`] of reading up to `max_frames` frames from `bytes`
fn model(direction: Direction, bytes: &[u8], max_frames: usize) -> Model {
    let mut model = Model {
        frames: Vec::new(),
        consumed: 0,
        discarded: None,
    };
    // how many bytes the candidates so far needed
    let mut needed: usize = 0;
    while model.frames.len() < max_frames {
        match candidate(direction, &bytes[model.consumed..]) {
            Candidate::Incomplete => break,
            Candidate::Bad(error, examined) => {
                needed = needed.max(model.consumed.checked_add(examined).unwrap());
                model.consumed = model.consumed.checked_add(1).unwrap();
                model.discarded = Some(match model.discarded {
                    None => (1, DiscardReason::BadFrame(error)),
                    Some((count, reason)) => (count.checked_add(1).unwrap(), reason),
                });
            }
            Candidate::Frame(frame, length) => {
                model.consumed = model.consumed.checked_add(length).unwrap();
                needed = needed.max(model.consumed);
                model.frames.push(ModelFrame {
                    frame,
                    dropped_before: model.discarded.take(),
                    returned_at: needed.checked_sub(1).unwrap(),
                });
            }
        }
    }
    model
}

/// Checks one parse of what of `bytes` fits in a fresh buffer against the [`Model`]
fn check(bytes: &[u8]) -> Result<(), TestCaseError> {
    for direction in [Direction::Request, Direction::Response] {
        let mut parser = direction.parser();
        let mut buffer = ReadBuffer::new();
        let taken = buffer.fill(bytes);
        let parsed = match parser.parse(&mut buffer) {
            None => Parsed::Incomplete,
            Some((frame, frame_type)) => Parsed::Frame(ParsedFrame {
                header: frame.header,
                frame_type: match frame_type {
                    FrameType::Rtu(destination, crc) => Some((destination, crc)),
                    FrameType::Mbap(_) => None,
                },
                payload: frame.payload().to_vec(),
            }),
        };
        let consumed = taken.checked_sub(buffer.len()).unwrap();
        // a full frame always fits, so a buffer that holds one never waits
        if parsed == Parsed::Incomplete {
            prop_assert!(buffer.len() < MAX_RTU_FRAME_LENGTH, "{:?}", direction);
        }

        // a parse leaves what it dropped before a frame for the reader to log
        let model = model(direction, &bytes[..taken], 1);
        let (expected, discarded) = match model.frames.into_iter().next() {
            Some(modelled) => (Parsed::Frame(modelled.frame), modelled.dropped_before),
            None => (Parsed::Incomplete, model.discarded),
        };
        // a parse leaves the start of a run for the reader to report
        let discarded = discarded.map(|(count, reason)| (count, Some(reason)));
        prop_assert_eq!(
            (parsed, consumed, parser.discarded()),
            (expected, model.consumed, discarded),
            "{:?}",
            direction
        );
    }
    Ok(())
}

/// A byte that, at a byte count's position, is often at a length boundary
fn byte_count() -> impl Strategy<Value = u8> {
    prop_oneof![
        prop::sample::select(vec![0x00, 0xF7, 0xF8, 0xFA, 0xFB, 0xFC, 0xFF]),
        any::<u8>(),
    ]
}

fn function_code() -> impl Strategy<Value = u8> {
    prop_oneof![
        prop::sample::select(KNOWN_FUNCTION_CODES.to_vec()),
        0x80..=u8::MAX,
        any::<u8>(),
    ]
}

/// Bytes that start like a frame: an address (often broadcast), a function code, five
/// bytes that cover the byte count of both directions, an arbitrary tail; with a valid CRC
/// planted where the model says the frame for `direction` ends about half the time; then
/// often cut short
fn frame_like() -> impl Strategy<Value = Vec<u8>> {
    (
        prop_oneof![Just(Direction::Request), Just(Direction::Response)],
        prop_oneof![1 => Just(0u8), 4 => any::<u8>()],
        function_code(),
        prop::array::uniform5(byte_count()),
        prop::collection::vec(any::<u8>(), 0..=300),
        any::<bool>(),
        prop_oneof![2 => Just(usize::MAX), 2 => 0usize..=8, 1 => 0usize..=300],
    )
        .prop_map(|(direction, address, function, fields, tail, plant, cut)| {
            let mut bytes = vec![address, function];
            bytes.extend(fields);
            bytes.extend(tail);
            if plant {
                if let PduLength::Known(pdu) = pdu_length(direction, &bytes[1..]) {
                    let length = frame_length(pdu);
                    if bytes.len() < length {
                        bytes.resize(length, 0xA5);
                    }
                    let framed = with_crc(&bytes[..length.checked_sub(2).unwrap()]);
                    for (byte, framed) in bytes[..length].iter_mut().zip(framed) {
                        *byte = framed;
                    }
                }
            }
            bytes.truncate(cut);
            bytes
        })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1024))]

    #[test]
    fn rtu_parsers_frame_by_the_length_the_spec_gives(bytes in frame_like()) {
        check(&bytes)?;
    }
}

impl Direction {
    fn reader(self) -> FramedReader {
        match self {
            Direction::Request => request_reader(),
            Direction::Response => response_reader(),
        }
    }
}

fn direction() -> impl Strategy<Value = Direction> {
    prop_oneof![Just(Direction::Request), Just(Direction::Response)]
}

/// A frame to send, by its fields
#[derive(Clone, Debug)]
struct Record {
    address: u8,
    function: u8,
    /// the PDU after the function code
    body: Vec<u8>,
    /// where in the frame the byte count is, for a PDU whose length depends on one
    byte_count_at: Option<usize>,
}

impl Record {
    /// The frame, encoded here: the address, the PDU, and the CRC low byte first
    fn encode(&self) -> Vec<u8> {
        let mut adu = vec![self.address, self.function];
        adu.extend(&self.body);
        with_crc(&adu)
    }

    /// The PDU: the function code and the body
    fn pdu(&self) -> Vec<u8> {
        let mut pdu = vec![self.function];
        pdu.extend(&self.body);
        pdu
    }

    /// How `format_rtu_pdu` is told the function code
    fn function_field(&self) -> FunctionField {
        let exception = self.function & 0x80 != 0;
        match FunctionCode::get(self.function & 0x7F) {
            Some(code) if exception => FunctionField::Exception(code),
            Some(code) => FunctionField::Valid(code),
            // only exceptions are generated with unknown function codes
            None => FunctionField::UnknownFunction(self.function),
        }
    }
}

/// Any address, often broadcast or reserved
fn address() -> impl Strategy<Value = u8> {
    prop_oneof![1 => Just(0u8), 1 => 248u8..=u8::MAX, 3 => any::<u8>()]
}

/// A byte count up to `max` (often 0 or `max`), followed by that many bytes
fn counted_bytes(max: usize, boundaries: Vec<usize>) -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![prop::sample::select(boundaries), 0..=max]
        .prop_flat_map(|count| prop::collection::vec(any::<u8>(), count))
        .prop_map(|bytes| {
            let mut counted = vec![u8::try_from(bytes.len()).unwrap()];
            counted.extend(bytes);
            counted
        })
}

/// The requests of Application Protocol V1.1b3 6.1-6.6, 6.11 and 6.12
fn request(address: u8) -> BoxedStrategy<Record> {
    prop_oneof![
        (0x01u8..=0x06, prop::array::uniform4(any::<u8>())).prop_map(move |(function, fields)| {
            Record {
                address,
                function,
                body: fields.to_vec(),
                byte_count_at: None,
            }
        }),
        (
            prop::sample::select(vec![0x0Fu8, 0x10]),
            prop::array::uniform4(any::<u8>()),
            counted_bytes(0xF7, vec![0, 0xF7]),
        )
            .prop_map(move |(function, fields, counted)| {
                let mut body = fields.to_vec();
                body.extend(counted);
                Record {
                    address,
                    function,
                    body,
                    // after the address, the function code, the address and quantity
                    byte_count_at: Some(6),
                }
            }),
    ]
    .boxed()
}

/// The responses of Application Protocol V1.1b3 6.1-6.6, 6.11 and 6.12, and exception
/// responses (7)
fn response(address: u8) -> BoxedStrategy<Record> {
    prop_oneof![
        (0x01u8..=0x04, counted_bytes(0xFB, vec![0, 0xFA, 0xFB])).prop_map(
            move |(function, body)| Record {
                address,
                function,
                body,
                // after the address and the function code
                byte_count_at: Some(2),
            }
        ),
        (
            prop::sample::select(vec![0x05u8, 0x06, 0x0F, 0x10]),
            prop::array::uniform4(any::<u8>()),
        )
            .prop_map(move |(function, fields)| Record {
                address,
                function,
                body: fields.to_vec(),
                byte_count_at: None,
            }),
        (0x80u8..=u8::MAX, any::<u8>()).prop_map(move |(function, exception)| Record {
            address,
            function,
            body: vec![exception],
            byte_count_at: None,
        }),
    ]
    .boxed()
}

fn record(direction: Direction) -> impl Strategy<Value = Record> {
    address().prop_flat_map(move |address| match direction {
        Direction::Request => request(address),
        Direction::Response => response(address),
    })
}

/// How a stream arrives
#[derive(Clone, Debug)]
enum Reads {
    Whole,
    ByteByByte,
    /// in chunks of these lengths, repeated until the stream ends
    Chunks(Vec<usize>),
}

impl Reads {
    fn split<'a>(&self, stream: &'a [u8]) -> Vec<&'a [u8]> {
        match self {
            Reads::Whole => vec![stream],
            Reads::ByteByByte => bytes_of(stream),
            Reads::Chunks(lengths) => {
                let mut chunks = Vec::new();
                let mut rest = stream;
                for length in lengths.iter().cycle() {
                    if rest.is_empty() {
                        break;
                    }
                    let (chunk, tail) = rest.split_at_checked(*length).unwrap_or((rest, &[]));
                    chunks.push(chunk);
                    rest = tail;
                }
                chunks
            }
        }
    }
}

fn reads() -> impl Strategy<Value = Reads> {
    prop_oneof![
        Just(Reads::Whole),
        Just(Reads::ByteByByte),
        prop::collection::vec(1usize..=300, 1..16).prop_map(Reads::Chunks),
    ]
}

/// The index of the chunk that holds the stream's byte at `index`
fn chunk_holding(chunks: &[&[u8]], index: usize) -> usize {
    let mut end: usize = 0;
    chunks
        .iter()
        .position(|chunk| {
            end = end.checked_add(chunk.len()).unwrap();
            index < end
        })
        .unwrap()
}

/// A byte to change in one of the frames: the frame, the byte, and the bits to flip
type Corruption = (prop::sample::Index, prop::sample::Index, u8);

fn corruption() -> impl Strategy<Value = Corruption> {
    (
        any::<prop::sample::Index>(),
        any::<prop::sample::Index>(),
        1u8..=u8::MAX,
    )
}

/// The frames of `records`, each formatted by `format_rtu_pdu`, with the corrupted one
/// changed in a byte other than its function code and byte count, and its index
fn formatted(records: &[Record], corruption: Option<Corruption>) -> (Vec<Vec<u8>>, Option<usize>) {
    let mut frames: Vec<Vec<u8>> = records
        .iter()
        .map(|x| assert_frame_formatting(x.function_field(), &x.encode(), 0))
        .collect();
    let corrupted = corruption.map(|(frame, byte, mask)| {
        let frame = frame.index(frames.len());
        // the length doesn't depend on any of these
        let positions: Vec<usize> = (0..frames[frame].len())
            .filter(|x| *x != 1 && Some(*x) != records[frame].byte_count_at)
            .collect();
        frames[frame][*byte.get(&positions)] ^= mask;
        frame
    });
    (frames, corrupted)
}

/// The payload of each frame the [`Model`] reads from `bytes`
fn modelled_payloads(direction: Direction, bytes: &[u8]) -> Vec<Vec<u8>> {
    model(direction, bytes, usize::MAX)
        .frames
        .into_iter()
        .map(|x| x.frame.payload)
        .collect()
}

/// Reads the [`formatted`] frames back to back, and checks the reader as
/// [`check_stream`] does
fn check_frames(
    direction: Direction,
    records: &[Record],
    corruption: Option<Corruption>,
    reads: &Reads,
) -> Result<(), TestCaseError> {
    let (frames, corrupted) = formatted(records, corruption);
    let stream = frames.concat();
    // the model reads every frame before the corrupted one, and with none, every frame
    let payloads = modelled_payloads(direction, &stream);
    let pdus: Vec<Vec<u8>> = records.iter().map(Record::pdu).collect();
    match corrupted {
        Some(index) => prop_assert_eq!(payloads.get(..index), pdus.get(..index)),
        None => prop_assert_eq!(&payloads, &pdus),
    }
    check_stream(direction, &stream, reads)?;
    Ok(())
}

/// Reads `stream` in `reads`, and checks the reader returns what the [`Model`] reads from
/// it, each frame on the read that holds the last byte it needs, and reports what it drops
/// as [`modelled_reports`] says; returns the reports
fn check_stream(
    direction: Direction,
    stream: &[u8],
    reads: &Reads,
) -> Result<Vec<DiscardReport>, TestCaseError> {
    let chunks = reads.split(stream);
    let Model {
        frames: modelled,
        discarded: trailing,
        ..
    } = model(direction, stream, usize::MAX);
    let expected_reports = modelled_reports(&modelled, trailing);
    let expected: Vec<Outcome> = modelled
        .into_iter()
        .map(|x| Outcome {
            chunk: chunk_holding(&chunks, x.returned_at),
            destination: x.frame.header.destination(),
            payload: x.frame.payload,
        })
        .collect();
    let read = read_reported(&mut direction.reader(), &chunks);
    prop_assert_eq!(&read, &(expected, expected_reports));
    Ok(read.1)
}

/// What a reader reports reading the [`Model`]'s frames: a run of dropped bytes is
/// reported when it starts and when the frame after it ends it, and a run the stream ends
/// in is reported started, as the reader reports it before it waits for more bytes
fn modelled_reports(
    frames: &[ModelFrame],
    trailing: Option<(usize, DiscardReason)>,
) -> Vec<DiscardReport> {
    let mut reports = Vec::new();
    for (count, reason) in frames.iter().filter_map(|x| x.dropped_before) {
        reports.push(started(reason));
        reports.push(ended(count));
    }
    if let Some((_, reason)) = trailing {
        reports.push(started(reason));
    }
    reports
}

/// Reads the [`formatted`] frames with the line silent after each, and checks the reader
/// returns every frame but the corrupted one, and what the [`Model`] reads from that one
/// alone, as the silence drops what is left of it
fn check_silences(
    direction: Direction,
    records: &[Record],
    corruption: Option<Corruption>,
) -> Result<(), TestCaseError> {
    let (frames, corrupted) = formatted(records, corruption);
    let mut timed = Timed::new(direction.reader());
    let mut now = Duration::ZERO;
    let mut read = Vec::new();
    let mut expected = Vec::new();
    for (index, (record, frame)) in records.iter().zip(&frames).enumerate() {
        read.extend(timed.receive(frame, now));
        now = now.checked_add(SILENCE).unwrap();
        if corrupted == Some(index) {
            expected.extend(modelled_payloads(direction, frame));
        } else {
            expected.push(record.pdu());
        }
    }
    prop_assert_eq!(read, expected);
    Ok(())
}

fn frames() -> impl Strategy<Value = (Direction, Vec<Record>)> {
    direction().prop_flat_map(|direction| {
        (
            Just(direction),
            prop::collection::vec(record(direction), 1..=8),
        )
    })
}

/// The outcomes without the read each came on
fn ignoring_reads(outcomes: Vec<Outcome>) -> Vec<Outcome> {
    outcomes
        .into_iter()
        .map(|x| Outcome { chunk: 0, ..x })
        .collect()
}

/// Up to 600 bytes: arbitrary ones, or frames of either direction and arbitrary bytes
/// strung together, often with a byte changed
fn stream() -> impl Strategy<Value = Vec<u8>> {
    let segment = prop_oneof![
        record(Direction::Request).prop_map(|x| x.encode()),
        record(Direction::Response).prop_map(|x| x.encode()),
        prop::collection::vec(any::<u8>(), 0..=8),
    ];
    let strung = (
        prop::collection::vec(segment, 0..=6),
        prop::option::of((any::<prop::sample::Index>(), 1u8..=u8::MAX)),
    )
        .prop_map(|(segments, change)| {
            let mut stream = segments.concat();
            if let Some((byte, mask)) = change {
                if !stream.is_empty() {
                    let byte = byte.index(stream.len());
                    stream[byte] ^= mask;
                }
            }
            stream.truncate(600);
            stream
        });
    prop_oneof![prop::collection::vec(any::<u8>(), 0..=600), strung]
}

/// Any chunking reads the same frames, and reports the same dropped bytes, as one read
fn check_chunking(bytes: &[u8], reads: &Reads) -> Result<(), TestCaseError> {
    for direction in [Direction::Request, Direction::Response] {
        let (whole, whole_reports) = read_reported(&mut direction.reader(), &[bytes]);
        let (chunked, chunked_reports) =
            read_reported(&mut direction.reader(), &reads.split(bytes));
        prop_assert_eq!(
            (ignoring_reads(chunked), chunked_reports),
            (ignoring_reads(whole), whole_reports),
            "{:?}",
            direction
        );
    }
    Ok(())
}

#[test]
fn a_frame_ends_a_run_of_dropped_bytes_and_the_next_dropped_byte_starts_another() {
    // 0xA5 isn't a function code, so each of these bytes is dropped on its own
    let noise = [0xA5; 6];
    let stream = [
        noise.as_slice(),
        READ_COILS_REQUEST,
        &noise[..2],
        READ_COILS_REQUEST,
    ]
    .concat();
    let unknown = started(bad_frame(FrameParseError::UnknownFunctionCode(0xA5)));
    for reads in [Reads::Whole, Reads::ByteByByte] {
        let reports = check_stream(Direction::Request, &stream, &reads);
        assert_eq!(
            reports.unwrap(),
            [unknown, ended(6), unknown, ended(2)],
            "{reads:?}"
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn rtu_readers_read_generated_frames_however_they_arrive(
        (direction, records) in frames(),
        corruption in prop::option::of(corruption()),
        reads in reads(),
    ) {
        check_frames(direction, &records, corruption, &reads)?;
    }

    #[test]
    fn rtu_readers_recover_from_a_corrupted_frame_when_the_line_goes_silent(
        (direction, records) in frames(),
        corruption in prop::option::of(corruption()),
    ) {
        check_silences(direction, &records, corruption)?;
    }

    #[test]
    fn rtu_readers_read_any_bytes_the_same_however_they_arrive(
        bytes in stream(),
        reads in reads(),
    ) {
        check_chunking(&bytes, &reads)?;
    }
}
