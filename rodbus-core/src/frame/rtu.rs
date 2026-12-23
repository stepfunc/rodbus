// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use crate::app::error::{FrameParseError, InternalError};
use crate::app::function::{as_exception, is_exception, FunctionCode};
use crate::app::traits::{FormatError, Serialize};
use crate::app::types::UnitId;
use crate::decode::FrameDecodeLevel;
use crate::driver::MonotonicTime;
use crate::frame::buffer::ReadBuffer;
use crate::frame::crc::crc;
use crate::frame::{
    format_bytes, Frame, FrameDestination, FrameHeader, FrameInfo, FrameParser, FrameType,
    FramedReader, FunctionField, Pdu, PduLength,
};

use core::num::NonZeroUsize;
use core::time::Duration;

use scursor::WriteCursor;

pub(crate) mod constants {
    pub(crate) const HEADER_LENGTH: usize = 1;
    pub(crate) const FUNCTION_CODE_LENGTH: usize = 1;
    pub(crate) const CRC_LENGTH: usize = 2;
    pub(crate) const MAX_FRAME_LENGTH: usize =
        HEADER_LENGTH + crate::frame::constants::MAX_PDU_LENGTH + CRC_LENGTH;
}

/// How to find the length of a PDU from its leading bytes
#[derive(Clone, Copy)]
enum LengthMode {
    /// The function code is followed by this many bytes
    Fixed(usize),
    /// The function code is followed by this many bytes, then a byte count, then that many bytes
    ByteCountAfter(usize),
}

/// Whether a reader reads requests or responses, which RTU frames differently
#[derive(Clone, Copy)]
enum Direction {
    Request,
    Response,
}

/// Why an RTU reader dropped received bytes while looking for a frame
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum DiscardReason {
    /// The bytes at the start of the buffer can't start a valid frame
    BadFrame(FrameParseError),
    /// The line went silent before the frame was complete
    Silence,
    /// A request was sent before the frame was complete, so the frame isn't its response
    RequestSent,
}

impl core::fmt::Display for DiscardReason {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        match self {
            Self::BadFrame(err) => err.fmt(f),
            Self::Silence => f.write_str("The line went silent before the frame was complete"),
            Self::RequestSent => f.write_str("A request was sent before the frame was complete"),
        }
    }
}

/// What an RTU reader reports about the bytes it drops
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum DiscardReport {
    /// It started dropping bytes, the first for this reason
    Started(DiscardReason),
    /// A frame followed this many dropped bytes
    Ended(NonZeroUsize),
}

/// What the bytes at the start of an RTU reader's buffer are
enum Candidate<'a> {
    /// They don't tell yet
    Incomplete,
    /// The first can't start a valid frame, for this reason; the rest follow it
    Bad(FrameParseError, &'a [u8]),
    /// A valid frame
    Frame {
        destination: FrameDestination,
        pdu: Pdu<'a>,
        crc: u16,
        /// how many bytes the whole frame takes
        length: usize,
    },
    /// The answer of another device, in this many bytes, which nobody here reads
    Answer(usize),
}

/// The unit and the function of a request to another device
#[derive(Clone, Copy)]
struct Asked {
    unit_id: UnitId,
    function: u8,
}

impl Asked {
    /// Whether `bytes` start as its answer does, or its exception
    fn may_be_answered_by(&self, bytes: &[u8]) -> bool {
        let [unit_id, function, ..] = bytes else {
            return false;
        };
        *unit_id == self.unit_id.value
            && (*function == self.function || *function == as_exception(self.function))
    }
}

/// Bytes an RTU reader dropped since it last read a frame
struct DiscardRun {
    /// how many, saturating
    count: NonZeroUsize,
    /// why the first was dropped, until the reader reports that the run started
    ///
    /// A parse can't log, so it leaves the start of a run for the reader to report right after
    unreported: Option<DiscardReason>,
}

/// Reads RTU frames, whose length depends on whether they carry requests or responses
///
/// RTU frames have no start marker, so bytes that can't start a valid frame, by their function
/// code, length or CRC (MODBUS over Serial Line V1.02 2.5.1.1 and 2.5.1.2), are dropped one at a
/// time until a frame starts, and a partial frame is dropped once the line goes silent.
pub(crate) struct RtuParser {
    direction: Direction,
    /// how long the line is silent before a partial frame is dropped
    silence: Duration,
    discarded: Option<DiscardRun>,
    /// when the last bytes arrived, from which the reader times the silence that ends a partial
    /// frame
    last_read: MonotonicTime,
    /// what the last request that wasn't for this server asked, until its answer comes
    asked: Option<Asked>,
    /// whether a frame with a reserved address was logged since the port opened
    reserved_logged: bool,
    /// everything reported, for the tests to check
    #[cfg(test)]
    reports: Vec<DiscardReport>,
}

impl RtuParser {
    /// A parser of the requests on a line at `baud_rate`
    pub(crate) fn new_request_parser(baud_rate: u32) -> Self {
        Self::new(Direction::Request, baud_rate)
    }

    /// A parser of the responses on a line at `baud_rate`
    pub(crate) fn new_response_parser(baud_rate: u32) -> Self {
        Self::new(Direction::Response, baud_rate)
    }

    fn new(direction: Direction, baud_rate: u32) -> Self {
        Self {
            direction,
            silence: crate::frame::timing::rtu_silence(baud_rate),
            discarded: None,
            // only read once bytes are buffered, which stamps it
            last_read: MonotonicTime::default(),
            asked: None,
            reserved_logged: false,
            #[cfg(test)]
            reports: Vec::new(),
        }
    }

    /// The request in a frame just read was to `unit_id`, which isn't served here, so the device that
    /// serves it may answer it
    ///
    /// Read as a request, an answer could hide the request behind it, or hold bytes that look like
    /// one. The specification tells frames apart by the silence between them (MODBUS over Serial Line
    /// V1.02 2.5.1.1), which an operating system's serial driver doesn't show.
    pub(crate) fn expect_answer(&mut self, unit_id: UnitId, function: u8) {
        self.asked = Some(Asked { unit_id, function });
    }

    /// What `bytes` start with, as a frame in this parser's direction, or the answer it expects
    ///
    /// Bytes can be both, since a frame of some lengths still has a good CRC with the zero that starts a
    /// broadcast behind it. So the shorter is meant. Of the same length, they may be the request again.
    fn next_candidate<'a>(&self, bytes: &'a [u8]) -> Candidate<'a> {
        let frame = Self::candidate(self.direction, bytes);
        if !self
            .asked
            .is_some_and(|asked| asked.may_be_answered_by(bytes))
        {
            return frame;
        }
        match (Self::candidate(Direction::Response, bytes), frame) {
            (Candidate::Frame { length: answer, .. }, frame @ Candidate::Frame { length, .. })
                if length <= answer =>
            {
                frame
            }
            (Candidate::Frame { length, .. }, _) => Candidate::Answer(length),
            (Candidate::Incomplete, Candidate::Bad(..)) => Candidate::Incomplete,
            (_, frame) => frame,
        }
    }

    /// How to find the length of the PDU, or `None` for a function code it can't be found for
    fn length_mode(direction: Direction, function_code: u8) -> Option<LengthMode> {
        // Check exception (only valid for responses)
        if matches!(direction, Direction::Response) && is_exception(function_code) {
            return Some(LengthMode::Fixed(1));
        }

        let mode = match (direction, FunctionCode::get(function_code)?) {
            (
                Direction::Request,
                FunctionCode::ReadCoils
                | FunctionCode::ReadDiscreteInputs
                | FunctionCode::ReadHoldingRegisters
                | FunctionCode::ReadInputRegisters
                | FunctionCode::WriteSingleCoil
                | FunctionCode::WriteSingleRegister,
            ) => LengthMode::Fixed(4),
            (
                Direction::Request,
                FunctionCode::WriteMultipleCoils | FunctionCode::WriteMultipleRegisters,
            ) => LengthMode::ByteCountAfter(4),
            (
                Direction::Response,
                FunctionCode::ReadCoils
                | FunctionCode::ReadDiscreteInputs
                | FunctionCode::ReadHoldingRegisters
                | FunctionCode::ReadInputRegisters,
            ) => LengthMode::ByteCountAfter(0),
            (
                Direction::Response,
                FunctionCode::WriteSingleCoil
                | FunctionCode::WriteSingleRegister
                | FunctionCode::WriteMultipleCoils
                | FunctionCode::WriteMultipleRegisters,
            ) => LengthMode::Fixed(4),
        };
        Some(mode)
    }

    /// The length of the PDU of the frame that starts `bytes`, or `None` until enough of the
    /// frame is buffered to tell
    fn pdu_length(
        direction: Direction,
        bytes: &[u8],
    ) -> Result<Option<PduLength>, FrameParseError> {
        let [_unit_id, function_code, body @ ..] = bytes else {
            return Ok(None);
        };

        // small constants and a byte count, so the sums never saturate; if one did, the result
        // would still be refused as too long
        let pdu_length = match Self::length_mode(direction, *function_code) {
            None => return Err(FrameParseError::UnknownFunctionCode(*function_code)),
            Some(LengthMode::Fixed(length)) => {
                constants::FUNCTION_CODE_LENGTH.saturating_add(length)
            }
            Some(LengthMode::ByteCountAfter(offset)) => match body.get(offset) {
                None => return Ok(None),
                Some(count) => constants::FUNCTION_CODE_LENGTH
                    .saturating_add(offset)
                    .saturating_add(1)
                    .saturating_add(usize::from(*count)),
            },
        };

        PduLength::new(pdu_length)
            .map(Some)
            .ok_or(FrameParseError::FrameLengthTooBig(
                pdu_length,
                crate::frame::constants::MAX_PDU_LENGTH,
            ))
    }

    /// What `bytes` start with, as a frame in this direction
    fn candidate(direction: Direction, bytes: &[u8]) -> Candidate<'_> {
        let [address, after_address @ ..] = bytes else {
            return Candidate::Incomplete;
        };
        let pdu_length = match Self::pdu_length(direction, bytes) {
            Ok(Some(pdu_length)) => pdu_length,
            Ok(None) => return Candidate::Incomplete,
            Err(err) => return Candidate::Bad(err, after_address),
        };
        let Some(pdu) = pdu_length.pdu(after_address) else {
            return Candidate::Incomplete;
        };
        let frame_length = constants::HEADER_LENGTH
            .saturating_add(pdu_length.get())
            .saturating_add(constants::CRC_LENGTH);
        let Some((adu, received)) = bytes
            .get(..frame_length)
            .and_then(<[u8]>::split_last_chunk::<{ constants::CRC_LENGTH }>)
        else {
            return Candidate::Incomplete;
        };
        let received = u16::from_le_bytes(*received);
        let expected = crc(adu);
        if received != expected {
            let err = FrameParseError::CrcValidationFailure(received, expected);
            return Candidate::Bad(err, after_address);
        }
        let unit_id = UnitId::new(*address);
        let destination = if unit_id == UnitId::broadcast() {
            FrameDestination::Broadcast
        } else {
            FrameDestination::UnitId(unit_id)
        };
        Candidate::Frame {
            destination,
            pdu,
            crc: received,
            length: frame_length,
        }
    }

    /// Read the frame at the start of the buffer once it is complete, first dropping the bytes
    /// that can't start one
    ///
    /// It doesn't log: the reader reports what it dropped through [`Self::report_start`] and
    /// [`Self::received`].
    #[cfg_attr(all(test, rodbus_no_panic), no_panic::no_panic)]
    pub(crate) fn parse(&mut self, cursor: &mut ReadBuffer) -> Option<(Frame, FrameType)> {
        let mut bytes = cursor.peek();
        // how many bytes at the start of the buffer can't start a frame, or are another's answer
        let mut dropped: usize = 0;
        loop {
            match self.next_candidate(bytes) {
                Candidate::Incomplete => {
                    cursor.consume(dropped);
                    return None;
                }
                Candidate::Bad(err, rest) => {
                    bytes = rest;
                    dropped = dropped.saturating_add(1);
                    self.discard(NonZeroUsize::MIN, DiscardReason::BadFrame(err));
                }
                Candidate::Answer(length) => {
                    self.asked = None;
                    bytes = bytes.get(length..).unwrap_or_default();
                    dropped = dropped.saturating_add(length);
                }
                Candidate::Frame {
                    destination,
                    pdu,
                    crc,
                    length,
                } => {
                    // copied before the bytes are consumed
                    let frame = Frame::new(FrameHeader::new_rtu_header(destination), pdu);
                    cursor.consume(dropped.saturating_add(length));
                    return Some((frame, FrameType::Rtu(destination, crc)));
                }
            }
        }
    }

    /// When the line will have been silent long enough to drop a partial frame of `buffered`
    /// bytes, if there is one
    pub(crate) fn silent_at(&self, buffered: usize) -> Option<MonotonicTime> {
        if buffered == 0 {
            return None;
        }
        self.last_read.checked_add(self.silence)
    }

    /// A read completed at `now`, whose bytes will follow the partial frame in `cursor`: the partial
    /// frame is dropped if the line was silent long enough, so bytes read after the silence never
    /// complete it, and the silence starts anew
    pub(crate) fn observe(&mut self, cursor: &mut ReadBuffer, now: MonotonicTime) {
        self.expire(cursor, now);
        self.last_read = now;
    }

    /// Drop the partial frame in `cursor` if the line has been silent long enough by `now`, without
    /// timing the silence anew
    pub(crate) fn expire(&mut self, cursor: &mut ReadBuffer, now: MonotonicTime) {
        if self
            .silent_at(cursor.len())
            .is_some_and(|silent_at| silent_at <= now)
        {
            self.discard_all(cursor, DiscardReason::Silence);
        }
    }

    /// Drop everything in `cursor`, for `reason`
    pub(crate) fn discard_all(&mut self, cursor: &mut ReadBuffer, reason: DiscardReason) {
        let buffered = cursor.len();
        cursor.consume(buffered);
        if let Some(count) = NonZeroUsize::new(buffered) {
            self.discard(count, reason);
        }
    }

    fn discard(&mut self, count: NonZeroUsize, reason: DiscardReason) {
        match &mut self.discarded {
            Some(run) => run.count = run.count.saturating_add(count.get()),
            None => {
                self.discarded = Some(DiscardRun {
                    count,
                    unreported: Some(reason),
                })
            }
        }
    }

    fn report(&mut self, report: DiscardReport) {
        match report {
            DiscardReport::Started(reason) => {
                warn!("discarding bytes until a frame starts: {}", reason)
            }
            DiscardReport::Ended(count) => {
                warn!("discarded {} bytes before a frame", count)
            }
        }
        // left out of the no-panic check, which links this build: a `Vec` can panic as it grows
        #[cfg(all(test, not(rodbus_no_panic)))]
        self.reports.push(report);
    }

    /// Report the start of a run of dropped bytes, once
    pub(crate) fn report_start(&mut self) {
        if let Some(reason) = self
            .discarded
            .as_mut()
            .and_then(|run| run.unreported.take())
        {
            self.report(DiscardReport::Started(reason));
        }
    }

    /// Note a frame the reader is about to return: it ends a run of dropped bytes
    pub(crate) fn received(&mut self, destination: FrameDestination) {
        // the parse that found the frame may also have started the run
        self.report_start();
        if let Some(run) = self.discarded.take() {
            self.report(DiscardReport::Ended(run.count));
        }
        // processed like any other (MODBUS over Serial Line V1.02 2.2 reserves 248-255 without
        // saying what a receiver does), and logged once, so a device using one can't flood the log
        if let FrameDestination::UnitId(unit_id) = destination {
            if unit_id.is_rtu_reserved() && !self.reserved_logged {
                self.reserved_logged = true;
                warn!(
                    "received a frame with the reserved unit ID {}, processing it anyway; others on this port won't be logged",
                    unit_id
                );
            }
        }
    }

    /// How many bytes were dropped since the last frame, and why the first was, until that is
    /// reported
    #[cfg(test)]
    pub(crate) fn discarded(&self) -> Option<(usize, Option<DiscardReason>)> {
        self.discarded
            .as_ref()
            .map(|run| (run.count.get(), run.unreported))
    }
}

impl FramedReader {
    /// A reader of the requests on a line at `baud_rate`
    pub(crate) fn rtu_request(baud_rate: u32) -> Self {
        Self::new(FrameParser::Rtu(RtuParser::new_request_parser(baud_rate)))
    }

    /// A reader of the responses on a line at `baud_rate`
    pub(crate) fn rtu_response(baud_rate: u32) -> Self {
        Self::new(FrameParser::Rtu(RtuParser::new_response_parser(baud_rate)))
    }
}

impl FrameDestination {
    /// The address byte that starts an RTU frame for this destination
    fn value(&self) -> u8 {
        match self {
            Self::UnitId(unit_id) => unit_id.value,
            Self::Broadcast => UnitId::broadcast().value,
        }
    }
}

impl FrameHeader {
    pub(crate) fn new_rtu_header(destination: FrameDestination) -> Self {
        Self::Rtu(destination)
    }
}

pub(crate) fn format_rtu_pdu<T: Serialize>(
    cursor: &mut WriteCursor,
    destination: FrameDestination,
    function: FunctionField,
    msg: &T,
) -> Result<FrameInfo, FormatError> {
    let start_frame = cursor.position();
    cursor.write_u8(destination.value())?;
    cursor.write_u8(function.get_value())?;
    let start_pdu_body = cursor.position();
    msg.serialize(cursor)?;
    let end_pdu_body = cursor.position();
    // Write the CRC
    let crc = crc(cursor
        .get(start_frame..end_pdu_body)
        .ok_or(InternalError::BadSeekOperation)?);
    cursor.write_u16_le(crc)?;

    Ok(FrameInfo::new(
        FrameType::Rtu(destination, crc),
        start_pdu_body..end_pdu_body,
    ))
}

/// What a frame with the PDU `payload` logs at `level`
pub(crate) fn display_rtu(
    level: FrameDecodeLevel,
    destination: FrameDestination,
    payload: &[u8],
    crc: u16,
) -> impl core::fmt::Display + '_ {
    core::fmt::from_fn(move |f| {
        write!(
            f,
            "dest: {destination} crc: {crc:#06X} (payload len = {})",
            payload.len(),
        )?;
        if level.payload_enabled() {
            format_bytes(f, payload)?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use crate::app::error::InternalError;
    use crate::app::function::FunctionCode;
    use crate::decode::{AppDecodeLevel, DecodeLevel, PhysDecodeLevel};
    use crate::frame::rtu_harness::*;
    use crate::frame::FramedReader;
    use crate::test_support::with_crc;

    use super::*;

    impl RtuParser {
        /// Everything reported so far
        pub(crate) fn reports(&self) -> &[DiscardReport] {
            &self.reports
        }
    }

    /// Makes a reader for a test
    type NewReader = fn() -> FramedReader;

    const READ_COILS_RESPONSE: &[u8] = &[
        UNIT_ID, // unit id
        0x01,    // function code
        0x03,    // byte count
        0xCD, 0x6B, 0x05, // output status
        0x44, 0x99, // crc
    ];

    const READ_DISCRETE_INPUTS_REQUEST: &[u8] = &[
        UNIT_ID, // unit id
        0x02,    // function code
        0x00, 0x10, // starting address
        0x00, 0x13, // qty of outputs
        0x3E, 0x19, // crc
    ];

    const READ_DISCRETE_INPUTS_RESPONSE: &[u8] = &[
        UNIT_ID, // unit id
        0x02,    // function code
        0x03,    // byte count
        0xCD, 0x6B, 0x05, // output status
        0x00, 0x99, // crc
    ];

    const READ_HOLDING_REGISTERS_REQUEST: &[u8] = &[
        UNIT_ID, // unit id
        0x03,    // function code
        0x00, 0x10, // starting address
        0x00, 0x03, // qty of registers
        0x02, 0x15, // crc
    ];

    const READ_HOLDING_REGISTERS_RESPONSE: &[u8] = &[
        UNIT_ID, // unit id
        0x03,    // function code
        0x06,    // byte count
        0x12, 0x34, 0x56, 0x78, 0x23, 0x45, // register values
        0x30, 0x60, // crc
    ];

    const READ_INPUT_REGISTERS_REQUEST: &[u8] = &[
        UNIT_ID, // unit id
        0x04,    // function code
        0x00, 0x10, // starting address
        0x00, 0x03, // qty of registers
        0xB7, 0xD5, // crc
    ];

    const READ_INPUT_REGISTERS_RESPONSE: &[u8] = &[
        UNIT_ID, // unit id
        0x04,    // function code
        0x06,    // byte count
        0x12, 0x34, 0x56, 0x78, 0x23, 0x45, // register values
        0x71, 0x86, // crc
    ];

    const WRITE_SINGLE_COIL_REQUEST: &[u8] = &[
        UNIT_ID, // unit id
        0x05,    // function code
        0x00, 0x10, // output address
        0xFF, 0x00, // output value
        0x8B, 0xE4, // crc
    ];

    const WRITE_SINGLE_COIL_RESPONSE: &[u8] = &[
        UNIT_ID, // unit id
        0x05,    // function code
        0x00, 0x10, // output address
        0xFF, 0x00, // output value
        0x8B, 0xE4, // crc
    ];

    const WRITE_SINGLE_REGISTER_REQUEST: &[u8] = &[
        UNIT_ID, // unit id
        0x06,    // function code
        0x00, 0x10, // output address
        0x12, 0x34, // output value
        0x83, 0x63, // crc
    ];

    const WRITE_SINGLE_REGISTER_RESPONSE: &[u8] = &[
        UNIT_ID, // unit id
        0x06,    // function code
        0x00, 0x10, // output address
        0x12, 0x34, // output value
        0x83, 0x63, // crc
    ];

    const WRITE_MULTIPLE_COILS_REQUEST: &[u8] = &[
        UNIT_ID, // unit id
        0x0F,    // function code
        0x00, 0x10, // starting address
        0x00, 0x0A, // qty of outputs
        0x02, // byte count
        0x12, 0x34, // output values
        0x00, 0x2E, // crc
    ];

    const WRITE_MULTIPLE_COILS_RESPONSE: &[u8] = &[
        UNIT_ID, // unit id
        0x0F,    // function code
        0x00, 0x10, // starting address
        0x00, 0x0A, // qty of outputs
        0xD2, 0x12, // crc
    ];

    const WRITE_MULTIPLE_REGISTERS_REQUEST: &[u8] = &[
        UNIT_ID, // unit id
        0x10,    // function code
        0x00, 0x10, // starting address
        0x00, 0x02, // qty of outputs
        0x04, // byte count
        0x12, 0x34, 0x56, 0x78, // output values
        0x07, 0x73, // crc
    ];

    const WRITE_MULTIPLE_REGISTERS_RESPONSE: &[u8] = &[
        UNIT_ID, // unit id
        0x10,    // function code
        0x00, 0x10, // starting address
        0x00, 0x02, // qty of outputs
        0x46, 0x16, // crc
    ];

    const ALL_REQUESTS: &[(FunctionCode, &[u8])] = &[
        (FunctionCode::ReadCoils, READ_COILS_REQUEST),
        (
            FunctionCode::ReadDiscreteInputs,
            READ_DISCRETE_INPUTS_REQUEST,
        ),
        (
            FunctionCode::ReadHoldingRegisters,
            READ_HOLDING_REGISTERS_REQUEST,
        ),
        (
            FunctionCode::ReadInputRegisters,
            READ_INPUT_REGISTERS_REQUEST,
        ),
        (FunctionCode::WriteSingleCoil, WRITE_SINGLE_COIL_REQUEST),
        (
            FunctionCode::WriteSingleRegister,
            WRITE_SINGLE_REGISTER_REQUEST,
        ),
        (
            FunctionCode::WriteMultipleCoils,
            WRITE_MULTIPLE_COILS_REQUEST,
        ),
        (
            FunctionCode::WriteMultipleRegisters,
            WRITE_MULTIPLE_REGISTERS_REQUEST,
        ),
    ];

    const ALL_RESPONSES: &[(FunctionCode, &[u8])] = &[
        (FunctionCode::ReadCoils, READ_COILS_RESPONSE),
        (
            FunctionCode::ReadDiscreteInputs,
            READ_DISCRETE_INPUTS_RESPONSE,
        ),
        (
            FunctionCode::ReadHoldingRegisters,
            READ_HOLDING_REGISTERS_RESPONSE,
        ),
        (
            FunctionCode::ReadInputRegisters,
            READ_INPUT_REGISTERS_RESPONSE,
        ),
        (FunctionCode::WriteSingleCoil, WRITE_SINGLE_COIL_RESPONSE),
        (
            FunctionCode::WriteSingleRegister,
            WRITE_SINGLE_REGISTER_RESPONSE,
        ),
        (
            FunctionCode::WriteMultipleCoils,
            WRITE_MULTIPLE_COILS_RESPONSE,
        ),
        (
            FunctionCode::WriteMultipleRegisters,
            WRITE_MULTIPLE_REGISTERS_RESPONSE,
        ),
    ];

    const BROADCAST_WRITE_SINGLE_REGISTER_REQUEST: &[u8] = &[
        0x00, // broadcast
        0x06, // function code
        0x00, 0x10, // output address
        0x12, 0x34, // output value
        0x84, 0xA9, // crc
    ];

    /// Requests to the reserved unit ids at both ends of the range
    const RESERVED_UNIT_ID_REQUESTS: &[&[u8]] = &[
        &[0xF8, 0x01, 0x00, 0x10, 0x00, 0x13, 0x68, 0x6B],
        &[0xFF, 0x01, 0x00, 0x10, 0x00, 0x13, 0x69, 0xDC],
    ];

    const EXCEPTION_RESPONSE: &[u8] = &[
        UNIT_ID, // unit id
        0x83,    // function code with the exception bit
        0x02,    // exception code
        0xB0, 0xF9, // crc
    ];

    /// The responses whose length follows from a byte count after the function code
    const READ_FUNCTION_CODES: [u8; 4] = [0x01, 0x02, 0x03, 0x04];

    /// The requests whose length follows from a byte count five bytes after the function code
    const WRITE_MULTIPLE_FUNCTION_CODES: [u8; 2] = [0x0F, 0x10];

    fn read_response(function: u8, byte_count: u8) -> Vec<u8> {
        let mut frame = vec![UNIT_ID, function, byte_count];
        frame.extend(core::iter::repeat_n(0xA5, byte_count.into()));
        with_crc(&frame)
    }

    /// A read response with the largest byte count
    fn largest_read_response(function: u8) -> Vec<u8> {
        read_response(function, 0xFB)
    }

    /// Framing doesn't check the quantity against the byte count
    fn write_request(function: u8, byte_count: u8) -> Vec<u8> {
        let mut frame = vec![UNIT_ID, function, 0x00, 0x10, 0x07, 0xB8, byte_count];
        frame.extend(core::iter::repeat_n(0xA5, byte_count.into()));
        with_crc(&frame)
    }

    fn request_frames() -> Vec<Vec<u8>> {
        let mut frames: Vec<Vec<u8>> = ALL_REQUESTS.iter().map(|(_, x)| x.to_vec()).collect();
        frames.push(BROADCAST_WRITE_SINGLE_REGISTER_REQUEST.to_vec());
        frames.extend(RESERVED_UNIT_ID_REQUESTS.iter().map(|x| x.to_vec()));
        for function in WRITE_MULTIPLE_FUNCTION_CODES {
            frames.push(write_request(function, 0));
            frames.push(write_request(function, 0xF7));
        }
        frames
    }

    fn response_frames() -> Vec<Vec<u8>> {
        let mut frames: Vec<Vec<u8>> = ALL_RESPONSES.iter().map(|(_, x)| x.to_vec()).collect();
        frames.push(EXCEPTION_RESPONSE.to_vec());
        for function in READ_FUNCTION_CODES {
            frames.push(read_response(function, 0));
            frames.push(read_response(function, 0xFB));
        }
        // a read of 125 registers
        frames.push(read_response(0x03, 0xFA));
        frames
    }

    /// The outcome of reading a valid frame that completes on the chunk at this index
    fn frame_on(chunk: usize, frame: &[u8]) -> Outcome {
        Outcome {
            chunk,
            destination: destination_of(frame),
            payload: pdu(frame),
        }
    }

    fn last_index(slice: &[u8]) -> usize {
        slice.len().checked_sub(1).unwrap()
    }

    fn read_chunks(mut reader: FramedReader, chunks: &[&[u8]]) -> Vec<Outcome> {
        read_chunks_with(&mut reader, DecodeLevel::nothing(), chunks)
    }

    fn assert_reads_whole_split_and_byte_by_byte(new_reader: fn() -> FramedReader, frame: &[u8]) {
        assert_eq!(read_chunks(new_reader(), &[frame]), [frame_on(0, frame)]);
        for split in 1..frame.len() {
            let (first, second) = frame.split_at_checked(split).unwrap();
            assert_eq!(
                read_chunks(new_reader(), &[first, second]),
                [frame_on(1, frame)],
                "split at {split}"
            );
        }
        assert_eq!(
            read_chunks(new_reader(), &bytes_of(frame)),
            [frame_on(last_index(frame), frame)]
        );
    }

    #[test]
    fn reads_requests_whole_at_every_split_and_byte_by_byte() {
        for frame in request_frames() {
            assert_reads_whole_split_and_byte_by_byte(request_reader, &frame);
        }
    }

    #[test]
    fn reads_responses_whole_at_every_split_and_byte_by_byte() {
        for frame in response_frames() {
            assert_reads_whole_split_and_byte_by_byte(response_reader, &frame);
        }
    }

    #[test]
    fn reads_every_exception_response() {
        for function in 0x80..=u8::MAX {
            for exception in [0x00, 0x04, 0xFF] {
                let frame = with_crc(&[UNIT_ID, function, exception]);
                assert_reads_whole_split_and_byte_by_byte(response_reader, &frame);
            }
        }
    }

    #[test]
    fn reads_a_largest_frame_that_straddles_the_end_of_the_read_buffer() {
        let largest = largest_read_response(0x03);
        let (head, tail) = largest.split_at_checked(128).unwrap();
        // the first read leaves the small frame consumed and the largest one started, so the
        // buffer fills up before the largest frame is complete and has to move it to the front
        let first: Vec<u8> = READ_COILS_RESPONSE.iter().chain(head).copied().collect();
        let mut chunks = vec![first.as_slice()];
        chunks.extend(bytes_of(tail));
        chunks.push(READ_COILS_RESPONSE);
        assert_eq!(
            read_chunks(response_reader(), &chunks),
            [
                frame_on(0, READ_COILS_RESPONSE),
                frame_on(tail.len(), &largest),
                frame_on(tail.len() + 1, READ_COILS_RESPONSE),
            ]
        );
    }

    #[test]
    fn waits_for_known_function_codes_and_drops_a_byte_for_the_others() {
        for function in 0..=u8::MAX {
            let known = KNOWN_FUNCTION_CODES.contains(&function);
            let unknown = started(bad_frame(FrameParseError::UnknownFunctionCode(function)));
            let readers: [(NewReader, bool); 2] = [
                (request_reader, known),
                (response_reader, known || function & 0x80 != 0),
            ];
            for (new_reader, known) in readers {
                let mut reader = new_reader();
                let (outcomes, warnings) = read_reported(&mut reader, &[&[UNIT_ID], &[function]]);
                assert_eq!(outcomes, []);
                // the address is dropped, and the function code alone can't tell yet
                let expected = Vec::from_iter((!known).then_some(unknown));
                assert_eq!(warnings, expected, "{function:#04X}");
                assert_eq!(dropped(&reader), usize::from(!known));
            }
        }
    }

    #[test]
    fn reads_the_frame_after_bytes_that_cant_start_one() {
        // the unit id isn't a function code, so each byte before the frame is dropped on its own
        let garbage = [UNIT_ID; 3];
        let readers: [(NewReader, &[u8]); 2] = [
            (request_reader, READ_COILS_REQUEST),
            (response_reader, READ_COILS_RESPONSE),
        ];
        for (new_reader, frame) in readers {
            let stream = [garbage.as_slice(), frame].concat();
            // in one read, the parse that drops the bytes also finds the frame
            let mut reader = new_reader();
            assert_eq!(
                read_chunks_with(&mut reader, DecodeLevel::nothing(), &[&stream]),
                [frame_on(0, frame)]
            );
            assert_eq!(dropped(&reader), 0);
            assert_eq!(
                read_chunks(new_reader(), &bytes_of(&stream)),
                [frame_on(last_index(&stream), frame)]
            );

            let mut reader = new_reader();
            assert_eq!(
                read_chunks_with(&mut reader, DecodeLevel::nothing(), &[&garbage]),
                []
            );
            assert_eq!(dropped(&reader), 2);
        }
    }

    #[test]
    fn drops_a_byte_for_a_response_byte_count_past_the_largest_pdu() {
        let too_big = FrameParseError::FrameLengthTooBig(MAX_PDU_LENGTH + 1, MAX_PDU_LENGTH);
        for function in READ_FUNCTION_CODES {
            let mut reader = response_reader();
            let frame = [UNIT_ID, function, 0xFC];
            let chunks = bytes_of(&frame);
            assert_eq!(read_reported(&mut reader, &chunks[..2]), (vec![], vec![]));
            // then `function, 0xFC` starts a frame that isn't complete yet
            assert_eq!(
                read_reported(&mut reader, &chunks[2..]),
                (vec![], vec![started(bad_frame(too_big))])
            );
            assert_eq!(dropped(&reader), 1);
        }
    }

    #[test]
    fn drops_a_byte_for_a_request_byte_count_past_the_largest_pdu() {
        let too_big = FrameParseError::FrameLengthTooBig(MAX_PDU_LENGTH + 1, MAX_PDU_LENGTH);
        for function in WRITE_MULTIPLE_FUNCTION_CODES {
            let mut reader = request_reader();
            let frame = [UNIT_ID, function, 0x00, 0x10, 0x07, 0xC0, 0xF8];
            let chunks = bytes_of(&frame);
            assert_eq!(read_reported(&mut reader, &chunks[..6]), (vec![], vec![]));
            // then function code 0x00 is unknown, and `0x00, 0x10, ...` isn't complete yet
            assert_eq!(
                read_reported(&mut reader, &chunks[6..]),
                (vec![], vec![started(bad_frame(too_big))])
            );
            assert_eq!(dropped(&reader), 2);
        }
    }

    /// What a fresh reader reports reading `chunks`, which hold no frame
    fn reported(new_reader: NewReader, chunks: &[&[u8]]) -> Vec<DiscardReport> {
        let (outcomes, reports) = read_reported(&mut new_reader(), chunks);
        assert_eq!(outcomes, []);
        reports
    }

    #[test]
    fn drops_a_byte_for_a_bad_crc_once_both_crc_bytes_arrive() {
        let mut frame = READ_COILS_REQUEST.to_vec();
        frame[6..].fill(0xFF);
        let crc = started(bad_frame(FrameParseError::CrcValidationFailure(
            0xFFFF, 0x197A,
        )));
        assert_eq!(reported(request_reader, &[&frame]), [crc]);
        assert_eq!(reported(request_reader, &bytes_of(&frame[..7])), []);
        assert_eq!(reported(request_reader, &bytes_of(&frame)), [crc]);
    }

    #[test]
    fn drops_bytes_after_a_good_frame() {
        let mut bad = READ_COILS_REQUEST.to_vec();
        bad[6..].fill(0xFF);
        let stream: Vec<u8> = WRITE_SINGLE_COIL_REQUEST
            .iter()
            .chain(&bad)
            .copied()
            .collect();
        assert_eq!(
            read_chunks(request_reader(), &[&stream]),
            [frame_on(0, WRITE_SINGLE_COIL_REQUEST)]
        );

        let mut unknown = WRITE_SINGLE_COIL_REQUEST.to_vec();
        unknown.extend([UNIT_ID, 0x07]);
        let mut reader = request_reader();
        assert_eq!(
            read_chunks_with(&mut reader, DecodeLevel::nothing(), &bytes_of(&unknown)),
            [frame_on(
                WRITE_SINGLE_COIL_REQUEST.len() - 1,
                WRITE_SINGLE_COIL_REQUEST
            )]
        );
        assert_eq!(dropped(&reader), 1);
    }

    #[test]
    fn the_count_of_dropped_bytes_saturates() {
        let mut parser = RtuParser::new_request_parser(BAUD_RATE);
        let reason = DiscardReason::Silence;
        parser.discard(NonZeroUsize::new(usize::MAX - 1).unwrap(), reason);
        parser.discard(NonZeroUsize::new(5).unwrap(), reason);
        assert_eq!(parser.discarded(), Some((usize::MAX, Some(reason))));
    }

    fn pdu(frame: &[u8]) -> Vec<u8> {
        frame.split_last_chunk::<2>().unwrap().0[1..].to_vec()
    }

    #[test]
    fn bytes_kept_after_a_dropped_partial_frame_start_the_silence_anew() {
        let (start, rest) = READ_COILS_RESPONSE.split_at_checked(3).unwrap();
        let mut timed = Timed::stalled(response_reader());
        assert_eq!(timed.receive(start, SILENCE), Vec::<Vec<u8>>::new());
        // just inside a silence counted from `start`, not from the stalled frame
        assert_eq!(
            timed.receive(rest, SILENCE * 2 - TICK),
            [pdu(READ_COILS_RESPONSE)]
        );
        assert_eq!(timed.dropped(), 0);
        assert_eq!(
            timed.reports(),
            [started(DiscardReason::Silence), ended(STALLED.len())]
        );
    }

    #[test]
    fn bytes_that_arrive_before_the_silence_ends_join_the_partial_frame() {
        let mut timed = Timed::stalled(response_reader());
        // the stalled frame announces more bytes than this frame has, so it takes them all
        assert_eq!(
            timed.receive(READ_COILS_RESPONSE, SILENCE - TICK),
            Vec::<Vec<u8>>::new()
        );
        assert_eq!(timed.dropped(), 0);
    }

    #[test]
    fn bytes_that_arrive_once_the_silence_has_ended_drop_the_partial_frame_and_are_kept() {
        for late in [Duration::ZERO, TICK] {
            let mut timed = Timed::stalled(response_reader());
            assert_eq!(
                timed.receive(READ_COILS_RESPONSE, SILENCE + late),
                [pdu(READ_COILS_RESPONSE)]
            );
            assert_eq!(
                timed.reports(),
                [started(DiscardReason::Silence), ended(STALLED.len())]
            );
        }
    }

    #[test]
    fn drops_a_partial_frame_once_the_line_has_been_silent() {
        let mut timed = Timed::stalled(response_reader());
        timed.assert_dropped_at(SILENCE, STALLED.len());
        timed.assert_silent_at(None);

        assert_eq!(
            timed.receive(READ_COILS_RESPONSE, SILENCE),
            [pdu(READ_COILS_RESPONSE)]
        );
        assert_eq!(timed.dropped(), 0);
    }

    #[test]
    fn each_byte_restarts_the_silence() {
        let mut timed = Timed::stalled(response_reader());
        let most = SILENCE - Duration::from_millis(10);
        assert_eq!(timed.receive(&[0xA5], most), Vec::<Vec<u8>>::new());
        timed.assert_dropped_at(most + SILENCE, 4);
    }

    #[test]
    fn bytes_that_arrive_after_the_silence_dont_complete_the_frame_it_ended() {
        let (start, rest) = READ_COILS_RESPONSE.split_at_checked(3).unwrap();
        let mut timed = Timed::new(response_reader());
        assert_eq!(timed.receive(start, Duration::ZERO), Vec::<Vec<u8>>::new());
        // the reader isn't asked for a frame while the line is silent, then the rest arrives with
        // a new frame
        assert_eq!(
            timed.receive(&[rest, EXCEPTION_RESPONSE].concat(), SILENCE),
            [pdu(EXCEPTION_RESPONSE)]
        );
    }

    #[test]
    fn a_frame_is_read_and_the_partial_frame_after_it_is_kept() {
        let mut timed = Timed::new(response_reader());
        assert_eq!(
            timed.receive(
                &[READ_COILS_RESPONSE, &EXCEPTION_RESPONSE[..2]].concat(),
                Duration::ZERO
            ),
            [pdu(READ_COILS_RESPONSE)]
        );
        assert_eq!(
            timed.receive(&EXCEPTION_RESPONSE[2..], Duration::ZERO),
            [pdu(EXCEPTION_RESPONSE)]
        );
        assert_eq!(timed.dropped(), 0);
    }

    #[test]
    fn the_silence_drops_everything_buffered_even_a_frame_inside_a_partial_one() {
        let mut timed = Timed::new(response_reader());
        // the frame arrives before the line goes silent, behind bytes that announce a longer one
        assert_eq!(
            timed.receive(
                &[STALLED.as_slice(), READ_COILS_RESPONSE].concat(),
                Duration::ZERO
            ),
            Vec::<Vec<u8>>::new()
        );
        timed.wait(SILENCE);
        assert_eq!(timed.reports(), [started(DiscardReason::Silence)]);
        assert_eq!(timed.dropped(), STALLED.len() + READ_COILS_RESPONSE.len());

        assert_eq!(
            timed.receive(READ_COILS_RESPONSE, SILENCE),
            [pdu(READ_COILS_RESPONSE)]
        );
        assert_eq!(
            timed.reports(),
            [started(DiscardReason::Silence), ended(11)]
        );
    }

    // catches a reader that keeps the bytes, or their silence, or drops them without a report
    #[test]
    fn a_sent_request_drops_the_partial_frame_before_it() {
        let mut timed = Timed::stalled(response_reader());
        timed.reader.request_sent();
        timed.assert_silent_at(None);

        assert_eq!(
            timed.receive(READ_COILS_RESPONSE, Duration::ZERO),
            [pdu(READ_COILS_RESPONSE)]
        );
        assert_eq!(
            timed.reports(),
            [started(DiscardReason::RequestSent), ended(STALLED.len())]
        );
    }

    #[test]
    fn a_reader_at_a_low_baud_rate_waits_for_its_longer_silence() {
        // t3.5 at 300 baud is longer than the shortest silence
        let silence = Duration::from_nanos(128_333_331);
        let mut timed = Timed::stalled(FramedReader::rtu_response(300));
        timed.assert_dropped_at(silence, STALLED.len());
    }

    #[test]
    fn an_empty_buffer_waits_without_a_deadline() {
        let mut timed = Timed::new(response_reader());
        assert_eq!(
            timed.receive(READ_COILS_RESPONSE, Duration::ZERO),
            [pdu(READ_COILS_RESPONSE)]
        );
        timed.assert_silent_at(None);
        timed.wait(SILENCE * 100);
        assert_eq!(timed.dropped(), 0);
    }

    #[test]
    fn decoding_does_not_change_what_is_read() {
        let decode_level = DecodeLevel::new(
            AppDecodeLevel::DataValues,
            FrameDecodeLevel::Payload,
            PhysDecodeLevel::Data,
        );
        for frame in request_frames() {
            assert_eq!(
                read_chunks_with(&mut request_reader(), decode_level, &[&frame]),
                [frame_on(0, &frame)]
            );
        }
        for frame in response_frames() {
            assert_eq!(
                read_chunks_with(&mut response_reader(), decode_level, &[&frame]),
                [frame_on(0, &frame)]
            );
        }
    }

    struct FailingMessage;

    impl Serialize for FailingMessage {
        fn serialize(&self, cursor: &mut WriteCursor) -> Result<(), FormatError> {
            cursor.write_u8(0xAA)?;
            Err(FormatError::Internal(InternalError::BadSeekOperation))
        }
    }

    #[test]
    fn can_format_request_frames() {
        for (fc, request) in ALL_REQUESTS {
            assert_frame_formatting(FunctionField::Valid(*fc), request, 0);
        }
    }

    #[test]
    fn can_format_response_frames() {
        for (fc, response) in ALL_RESPONSES {
            assert_frame_formatting(FunctionField::Valid(*fc), response, 0);
        }
    }

    #[test]
    fn formats_after_bytes_already_in_the_buffer() {
        assert_frame_formatting(
            FunctionField::Valid(FunctionCode::ReadCoils),
            READ_COILS_REQUEST,
            5,
        );
    }

    #[test]
    fn formats_broadcast_exception_and_unknown_function_frames() {
        assert_frame_formatting(
            FunctionField::Valid(FunctionCode::WriteSingleRegister),
            BROADCAST_WRITE_SINGLE_REGISTER_REQUEST,
            0,
        );
        assert_frame_formatting(
            FunctionField::Exception(FunctionCode::ReadHoldingRegisters),
            EXCEPTION_RESPONSE,
            0,
        );
        assert_frame_formatting(FunctionField::UnknownFunction(0x83), EXCEPTION_RESPONSE, 0);
    }

    #[test]
    fn formatting_reports_a_full_buffer() {
        let mut buffer: [u8; 7] = [0; 7];
        let mut cursor = WriteCursor::new(&mut buffer);
        let result = format_rtu_pdu(
            &mut cursor,
            FrameDestination::UnitId(UnitId::new(UNIT_ID)),
            FunctionField::Valid(FunctionCode::ReadCoils),
            &MockMessage {
                frame: READ_COILS_REQUEST,
            },
        );
        assert_eq!(
            result.err(),
            Some(FormatError::Internal(
                InternalError::InsufficientWriteSpace(2, 1)
            ))
        );
    }

    #[test]
    fn formatting_returns_the_message_error() {
        let mut buffer: [u8; 16] = [0; 16];
        let mut cursor = WriteCursor::new(&mut buffer);
        let result = format_rtu_pdu(
            &mut cursor,
            FrameDestination::UnitId(UnitId::new(UNIT_ID)),
            FunctionField::Valid(FunctionCode::ReadCoils),
            &FailingMessage,
        );
        assert_eq!(
            result.err(),
            Some(FormatError::Internal(InternalError::BadSeekOperation))
        );
    }
}
