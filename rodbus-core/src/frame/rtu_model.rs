// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! RTU frames written and read, against the tests' own encoder and a model of the reader
//!
//! The model holds the bytes that the reader hasn't used, and says after every read what they start with.

use core::time::Duration;

use proptest::prelude::*;

use crate::app::function::FunctionCode;
use crate::app::types::UnitId;
use crate::decode::DecodeLevel;
use crate::driver::MonotonicTime;
use crate::frame::rtu_harness::*;
use crate::frame::{FrameHeader, FramedReader, FunctionField};
use crate::test_support::{copy_into, split, with_crc};

#[derive(Clone, Copy, Debug)]
enum Direction {
    Request,
    Response,
}

impl Direction {
    fn reader(self, baud_rate: u32) -> FramedReader {
        match self {
            Direction::Request => FramedReader::rtu_request(baud_rate),
            Direction::Response => FramedReader::rtu_response(baud_rate),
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

/// What the bytes at the start of a stream are
enum Candidate {
    /// They don't tell yet
    Incomplete,
    /// They can't start a frame
    Bad,
    /// A frame this many bytes long
    Frame(usize),
}

/// What `bytes` start with, following Serial Line V1.02 2.5.1 for the frame: the address,
/// the PDU, a CRC sent low byte first, at most 256 bytes in all
fn candidate(direction: Direction, bytes: &[u8]) -> Candidate {
    let Some((_, pdu)) = bytes.split_first() else {
        return Candidate::Incomplete;
    };
    let length = match pdu_length(direction, pdu) {
        PduLength::NeedsByteCount => return Candidate::Incomplete,
        // the largest PDU on a serial line (Application Protocol V1.1b3 4.1)
        PduLength::Known(length) if length <= MAX_PDU_LENGTH => frame_length(length),
        PduLength::Unknown | PduLength::Known(_) => return Candidate::Bad,
    };
    let Some(frame) = bytes.get(..length) else {
        return Candidate::Incomplete;
    };
    if frame == with_crc(&frame[..length.checked_sub(2).unwrap()]) {
        Candidate::Frame(length)
    } else {
        Candidate::Bad
    }
}

/// The address and the PDU of a frame
type Read = (FrameHeader, Vec<u8>);

/// What a reader does: it reads each frame that starts where the last ended, drops a byte that can't
/// start one (Serial Line V1.02 2.5.1.1, 2.5.1.2), and drops a partial frame once the line is silent
struct Model {
    direction: Direction,
    /// how long the line is silent then
    silence: Duration,
    /// the bytes read and not used yet
    held: Vec<u8>,
    /// when the last of them was read
    last_read: Duration,
    /// how many bytes were dropped since the last frame
    dropped: usize,
}

impl Model {
    /// When the silence ends what is held
    fn silent_at(&self) -> Option<Duration> {
        let silent_at = self.last_read.saturating_add(self.silence);
        (!self.held.is_empty()).then_some(silent_at)
    }

    fn expire(&mut self, now: Duration) {
        if self.silent_at().is_some_and(|at| at <= now) {
            self.drop_first(self.held.len());
        }
    }

    fn drop_first(&mut self, count: usize) {
        self.held = self.held[count..].to_vec();
        self.dropped = self.dropped.checked_add(count).unwrap();
    }

    /// `bytes` were read by `now`. Those read after the silence don't complete what it ended
    fn received(&mut self, bytes: &[u8], now: Duration) {
        if !bytes.is_empty() {
            self.expire(now);
            self.held.extend(bytes);
            self.last_read = now;
        }
    }

    /// The frames held, however late they are asked for. The silence ends only what is left
    fn frames(&mut self, now: Duration) -> Vec<Read> {
        let mut frames = vec![];
        loop {
            match candidate(self.direction, &self.held) {
                Candidate::Incomplete => {
                    self.expire(now);
                    return frames;
                }
                Candidate::Bad => self.drop_first(1),
                Candidate::Frame(length) => {
                    let (frame, rest) = self.held.split_at_checked(length).unwrap();
                    let pdu = 1..length.checked_sub(2).unwrap();
                    let header = FrameHeader::Rtu(UnitId::new(frame[0]));
                    frames.push((header, frame[pdu].to_vec()));
                    self.held = rest.to_vec();
                    self.dropped = 0;
                }
            }
        }
    }
}

/// How long the line at `baud_rate` is silent before a partial frame is dropped: 3.5 characters of 11
/// bits, but at least 50 ms
fn silence(baud_rate: u32) -> Duration {
    let character = 11_000_000_000u64.checked_div(baud_rate.into()).unwrap();
    let t3_5 = character.checked_mul(35).unwrap() / 10;
    Duration::from_nanos(t3_5).max(Duration::from_millis(50))
}

/// Bytes that arrive together
#[derive(Clone, Debug)]
struct Arrival {
    bytes: Vec<u8>,
    /// how long after the last read they do
    pause: Duration,
    /// how long after that the reader is asked for frames
    late: Duration,
}

/// Check after each read what the reader returns, how much it dropped and when it's silent
fn check(direction: Direction, baud_rate: u32, arrivals: &[Arrival]) {
    let mut reader = direction.reader(baud_rate);
    let mut model = Model {
        direction,
        silence: silence(baud_rate),
        held: vec![],
        last_read: Duration::ZERO,
        dropped: 0,
    };
    let mut now = Duration::ZERO;
    for arrival in arrivals {
        now = now.max(model.last_read.checked_add(arrival.pause).unwrap());
        let mut rest = &arrival.bytes[..];
        loop {
            // as many reads as it takes
            let count = copy_into(reader.space(), rest);
            assert!(count > 0 || rest.is_empty(), "no space to read into");
            reader.received(count, MonotonicTime::from_elapsed(now));
            model.received(&rest[..count], now);
            rest = &rest[count..];

            now = now.checked_add(arrival.late).unwrap();
            assert_eq!(frames(&mut reader, now), model.frames(now));
            assert_eq!(dropped(&reader), model.dropped);
            let silent_at = model.silent_at().map(MonotonicTime::from_elapsed);
            assert_eq!(reader.silent_at(), silent_at);
            if rest.is_empty() {
                break;
            }
        }
    }
}

/// The frames that `reader` returns when it's asked `now`; an RTU reader never fails
fn frames(reader: &mut FramedReader, now: Duration) -> Vec<Read> {
    let now = MonotonicTime::from_elapsed(now);
    let next = || reader.next(now, DecodeLevel::nothing()).unwrap();
    core::iter::from_fn(next)
        .map(|frame| (frame.header, frame.payload().to_vec()))
        .collect()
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

/// Gives the frame for `direction` that starts `bytes` a valid CRC where the model says it ends, if
/// it tells the length, adding the bytes the frame lacks
fn plant_crc(direction: Direction, bytes: &mut Vec<u8>) {
    let PduLength::Known(pdu) = pdu_length(direction, &bytes[1..]) else {
        return;
    };
    let length = frame_length(pdu);
    if bytes.len() < length {
        bytes.resize(length, 0xA5);
    }
    let framed = with_crc(&bytes[..length.checked_sub(2).unwrap()]);
    for (byte, framed) in bytes[..length].iter_mut().zip(framed) {
        *byte = framed;
    }
}

/// Bytes that start like a frame: an address (often broadcast), a function code, five
/// bytes that cover the byte count of both directions, an arbitrary tail; with a valid CRC
/// planted where the model says the frame for `direction` ends about half the time; then
/// often cut short
fn frame_like(direction: Direction) -> impl Strategy<Value = Vec<u8>> {
    (
        prop_oneof![1 => Just(0u8), 4 => any::<u8>()],
        function_code(),
        prop::array::uniform5(byte_count()),
        prop::collection::vec(any::<u8>(), 0..=300),
        any::<bool>(),
        prop_oneof![2 => Just(usize::MAX), 2 => 0usize..=8, 1 => 0usize..=300],
    )
        .prop_map(move |(address, function, fields, tail, plant, cut)| {
            let mut bytes = vec![address, function];
            bytes.extend(fields);
            bytes.extend(tail);
            if plant {
                plant_crc(direction, &mut bytes);
            }
            bytes.truncate(cut);
            bytes
        })
}

/// A frame to send, by its fields
#[derive(Clone, Debug)]
struct Record {
    address: u8,
    function: u8,
    /// the PDU after the function code
    body: Vec<u8>,
}

impl Record {
    /// The frame, encoded here: the address, the PDU, and the CRC low byte first
    fn encode(&self) -> Vec<u8> {
        let mut adu = vec![self.address, self.function];
        adu.extend(&self.body);
        with_crc(&adu)
    }

    /// How `format_rtu` is told the function code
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
            }),
        (0x80u8..=u8::MAX, any::<u8>()).prop_map(move |(function, exception)| Record {
            address,
            function,
            body: vec![exception],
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

/// A frame, one that is cut short or has a byte changed, bytes that are none, or a read of nothing
fn piece(direction: Direction) -> impl Strategy<Value = Vec<u8>> {
    let frame = || record(direction).prop_map(|x| x.encode());
    let index = any::<prop::sample::Index>;
    prop_oneof![
        4 => frame(),
        1 => (frame(), index()).prop_map(|(mut frame, length)| {
            frame.truncate(length.index(frame.len()));
            frame
        }),
        1 => (frame(), index(), 1..=u8::MAX).prop_map(|(mut frame, byte, mask)| {
            let byte = byte.index(frame.len());
            frame[byte] ^= mask;
            frame
        }),
        3 => frame_like(direction),
        1 => prop::collection::vec(any::<u8>(), 1..=8),
        1 => Just(vec![]),
    ]
}

/// Pieces strung together, read one by one, a byte at a time or in any chunks
fn chunks(direction: Direction) -> impl Strategy<Value = Vec<Vec<u8>>> {
    let sizes = prop_oneof![
        Just(None),
        Just(Some(vec![1])),
        prop::collection::vec(1..=300usize, 1..=16).prop_map(Some),
    ];
    (prop::collection::vec(piece(direction), 1..=6), sizes).prop_map(|(pieces, sizes)| {
        let Some(sizes) = sizes else {
            return pieces;
        };
        let stream = pieces.concat();
        let chunks = split(&stream, &sizes);
        chunks.into_iter().map(<[u8]>::to_vec).collect()
    })
}

/// Mostly nothing, or around the `silence`
fn pause(silence: Duration) -> impl Strategy<Value = Duration> {
    prop_oneof![
        12 => Just(Duration::ZERO),
        1 => Just(silence.checked_sub(TICK).unwrap()),
        1 => Just(silence),
        1 => Just(silence.checked_mul(2).unwrap()),
    ]
}

/// A direction, a baud rate, and what arrives
fn streams() -> impl Strategy<Value = (Direction, u32, Vec<Arrival>)> {
    let direction = prop_oneof![Just(Direction::Request), Just(Direction::Response)];
    // t3.5 is more than 50 ms at the first two
    let baud_rate = prop::sample::select(vec![300, 768, 9600, 115_200]);
    (direction, baud_rate).prop_flat_map(|(direction, baud_rate)| {
        let pauses = (pause(silence(baud_rate)), pause(silence(baud_rate)));
        let pauses = prop::collection::vec(pauses, 1..=16);
        (chunks(direction), pauses).prop_map(move |(chunks, pauses)| {
            let arrivals = chunks.into_iter().zip(pauses.iter().cycle());
            let arrivals = arrivals.map(|(bytes, (pause, late))| Arrival {
                bytes,
                pause: *pause,
                late: *late,
            });
            (direction, baud_rate, arrivals.collect())
        })
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1024))]

    // catches a frame read by another length than the specification gives, or lost, or read late, a byte
    // dropped that could start one, and a silence that ends too early, too late or a whole frame
    #[test]
    fn any_stream_is_read_as_the_model_does((direction, baud_rate, arrivals) in streams()) {
        check(direction, baud_rate, &arrivals);
    }

    #[test]
    fn a_frame_is_written_as_its_fields_say(
        frame in prop_oneof![record(Direction::Request), record(Direction::Response)],
    ) {
        assert_frame_formatting(frame.function_field(), &frame.encode(), 0);
    }
}
