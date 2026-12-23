// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! Test support shared by the RTU framing's unit tests and its model tests: readers of requests and
//! of responses, what they read and report, and frames to write

use core::num::NonZeroUsize;
use core::time::Duration;
use std::assert_matches;

use scursor::WriteCursor;

use crate::app::error::FrameParseError;
use crate::app::traits::{FormatError, Serialize};
use crate::app::types::UnitId;
use crate::decode::DecodeLevel;
use crate::driver::MonotonicTime;
use crate::frame::rtu::{format_rtu_pdu, DiscardReason, DiscardReport, RtuParser};
use crate::frame::timing::MIN_RTU_SILENCE;
use crate::frame::{
    Frame, FrameDestination, FrameHeader, FrameParser, FrameType, FramedReader, FunctionField,
};
use crate::test_support::read_frames;

pub(super) const UNIT_ID: u8 = 0x2A;

/// The baud rate of the readers under test, at which a partial frame is dropped after
/// [`SILENCE`]
pub(super) const BAUD_RATE: u32 = 9600;

/// How long the line is silent before a reader at [`BAUD_RATE`] drops a partial frame
pub(super) const SILENCE: Duration = MIN_RTU_SILENCE;

/// A read response that announces more bytes than ever arrive
pub(super) const STALLED: [u8; 3] = [UNIT_ID, 0x03, 0xFB];

/// The smallest time a silence can fall short or run over by
pub(super) const TICK: Duration = Duration::from_nanos(1);

pub(super) const READ_COILS_REQUEST: &[u8] = &[
    UNIT_ID, // unit id
    0x01,    // function code
    0x00, 0x10, // starting address
    0x00, 0x13, // qty of outputs
    0x7A, 0x19, // crc
];

/// The function codes the parser knows the request and response lengths of
pub(super) const KNOWN_FUNCTION_CODES: [u8; 8] = [0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x0F, 0x10];

/// The largest PDU, function code included
pub(super) const MAX_PDU_LENGTH: usize = 253;

pub(super) fn request_reader() -> FramedReader {
    FramedReader::rtu_request(BAUD_RATE)
}

pub(super) fn response_reader() -> FramedReader {
    FramedReader::rtu_response(BAUD_RATE)
}

fn rtu_parser(reader: &FramedReader) -> &RtuParser {
    match reader.parser() {
        FrameParser::Rtu(parser) => parser,
        FrameParser::Tcp(_) => panic!("not an RTU reader"),
    }
}

/// How many bytes `reader` dropped since its last frame
pub(super) fn dropped(reader: &FramedReader) -> usize {
    rtu_parser(reader).discarded().map_or(0, |(count, _)| count)
}

pub(super) fn started(reason: DiscardReason) -> DiscardReport {
    DiscardReport::Started(reason)
}

pub(super) fn ended(count: usize) -> DiscardReport {
    DiscardReport::Ended(NonZeroUsize::new(count).unwrap())
}

pub(super) fn bad_frame(error: FrameParseError) -> DiscardReason {
    DiscardReason::BadFrame(error)
}

/// A frame completed by the chunk at this index
#[derive(Debug, PartialEq)]
pub(super) struct Outcome {
    pub(super) chunk: usize,
    pub(super) destination: FrameDestination,
    pub(super) payload: Vec<u8>,
}

/// The destination of `frame`, from the address it starts with
pub(super) fn destination_of(frame: &[u8]) -> FrameDestination {
    match frame[0] {
        0 => FrameDestination::Broadcast,
        id => FrameDestination::UnitId(UnitId::new(id)),
    }
}

pub(super) fn bytes_of(stream: &[u8]) -> Vec<&[u8]> {
    stream.iter().map(core::slice::from_ref).collect()
}

/// What reading `chunks` with `reader` produces, and what it reports doing so
pub(super) fn read_reported(
    reader: &mut FramedReader,
    chunks: &[&[u8]],
) -> (Vec<Outcome>, Vec<DiscardReport>) {
    let before = rtu_parser(reader).reports().len();
    let outcomes = read_chunks_with(reader, DecodeLevel::nothing(), chunks);
    (outcomes, rtu_parser(reader).reports()[before..].to_vec())
}

/// Feeds the reader one chunk per read, all at one instant, and collects the frames it reads
pub(super) fn read_chunks_with(
    reader: &mut FramedReader,
    decode_level: DecodeLevel,
    chunks: &[&[u8]],
) -> Vec<Outcome> {
    let mut outcomes = Vec::new();
    for (chunk, bytes) in chunks.iter().enumerate() {
        for frame in frames_at(reader, decode_level, bytes, MonotonicTime::default()) {
            assert_matches!(frame.header, FrameHeader::Rtu(_));
            outcomes.push(Outcome {
                chunk,
                destination: frame.header.destination(),
                payload: frame.payload().to_vec(),
            });
        }
    }
    outcomes
}

/// The frames `reader` reads once `bytes` arrive at `now`; an RTU reader never fails
fn frames_at(
    reader: &mut FramedReader,
    decode_level: DecodeLevel,
    bytes: &[u8],
    now: MonotonicTime,
) -> Vec<Frame> {
    read_frames(reader, bytes, now, decode_level)
        .into_iter()
        .map(|frame| frame.unwrap_or_else(|err| panic!("{err:?}")))
        .collect()
}

/// An RTU reader given bytes and the time they arrive, `at` after the epoch
pub(super) struct Timed {
    pub(super) reader: FramedReader,
}

impl Timed {
    pub(super) fn new(reader: FramedReader) -> Self {
        Self { reader }
    }

    /// `reader` holds [`STALLED`], which arrived at the epoch
    pub(super) fn stalled(reader: FramedReader) -> Self {
        let mut timed = Self::new(reader);
        assert_eq!(
            timed.receive(&STALLED, Duration::ZERO),
            Vec::<Vec<u8>>::new()
        );
        timed
    }

    /// `bytes` arrive; returns the PDUs of the frames they complete
    pub(super) fn receive(&mut self, bytes: &[u8], at: Duration) -> Vec<Vec<u8>> {
        let now = MonotonicTime::from_elapsed(at);
        frames_at(&mut self.reader, DecodeLevel::nothing(), bytes, now)
            .iter()
            .map(|frame| frame.payload().to_vec())
            .collect()
    }

    /// The reader is asked for a frame while nothing arrives, and has none
    pub(super) fn wait(&mut self, at: Duration) {
        assert_eq!(self.receive(&[], at), Vec::<Vec<u8>>::new());
    }

    /// When the line's silence will end the partial frame, as the time after the epoch
    pub(super) fn assert_silent_at(&self, at: Option<Duration>) {
        assert_eq!(self.reader.silent_at(), at.map(MonotonicTime::from_elapsed));
    }

    /// The silence drops the partial frame of `length` bytes `at` this time and not before
    pub(super) fn assert_dropped_at(&mut self, at: Duration, length: usize) {
        self.assert_silent_at(Some(at));
        self.wait(at.checked_sub(TICK).unwrap());
        assert_eq!(self.dropped(), 0);
        self.wait(at);
        assert_eq!(self.dropped(), length);
    }

    /// How many bytes were dropped since the last frame
    pub(super) fn dropped(&self) -> usize {
        dropped(&self.reader)
    }

    pub(super) fn reports(&self) -> &[DiscardReport] {
        rtu_parser(&self.reader).reports()
    }
}

pub(super) struct MockMessage<'a> {
    pub(super) frame: &'a [u8],
}

impl<'a> Serialize for MockMessage<'a> {
    fn serialize(&self, cursor: &mut WriteCursor) -> Result<(), FormatError> {
        // the frame without its unit id, function code and CRC
        let body = self
            .frame
            .get(2..)
            .and_then(<[u8]>::split_last_chunk::<2>)
            .map(|(body, _)| body)
            .unwrap_or_default();
        for byte in body {
            cursor.write_u8(*byte)?;
        }
        Ok(())
    }
}

/// Formats `frame`'s unit id, function and body after `offset` bytes, checks the bytes written
/// and the frame info, and returns the bytes written
pub(super) fn assert_frame_formatting(
    function: FunctionField,
    frame: &[u8],
    offset: usize,
) -> Vec<u8> {
    let mut buffer: [u8; 300] = [0; 300];
    let mut cursor = WriteCursor::new(&mut buffer);
    cursor.skip(offset).unwrap();
    let destination = destination_of(frame);
    let msg = MockMessage { frame };
    let info = format_rtu_pdu(&mut cursor, destination, function, &msg).unwrap();
    let end = cursor.position();
    assert_eq!(&buffer[offset..end], frame);
    let crc = u16::from_le_bytes(*frame.split_last_chunk::<2>().unwrap().1);
    match info.frame_type {
        FrameType::Rtu(x, y) => assert_eq!((x, y), (destination, crc)),
        FrameType::Mbap(_) => panic!("not an RTU frame"),
    }
    // after the unit id and function code, before the CRC
    assert_eq!(
        info.pdu_body,
        offset.checked_add(2).unwrap()..end.checked_sub(2).unwrap()
    );
    buffer[offset..end].to_vec()
}
