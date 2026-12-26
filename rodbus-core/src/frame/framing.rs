// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use core::fmt::{from_fn, Write};
use core::ops::Range;

use crate::app::error::FrameParseError;
use crate::app::function::{as_exception, FunctionCode};
use crate::app::traits::{FormatError, Loggable, Serialize};
use crate::app::types::UnitId;
use crate::decode::{DecodeLevel, FrameDecodeLevel};
use crate::driver::MonotonicTime;
use crate::frame::buffer::ReadBuffer;
use crate::frame::mbap::{display_mbap, format_mbap, MbapParser};
use crate::frame::rtu::{display_rtu, format_rtu, DiscardReason, RtuParser};

use scursor::WriteCursor;

pub(crate) mod constants {
    /// The largest PDU (MODBUS Application Protocol Specification V1.1b3 4.1)
    pub(crate) const MAX_PDU_LENGTH: usize = 253;

    /// the maximum size of a TCP or serial frame
    pub(crate) const MAX_FRAME_LENGTH: usize = crate::frame::mbap::constants::MAX_FRAME_LENGTH;

    // an RTU frame fits in the buffer sized for the larger TCP frame
    #[expect(clippy::disallowed_macros, reason = "the assert runs at compile time")]
    const _: () = assert!(crate::frame::rtu::constants::MAX_FRAME_LENGTH <= MAX_FRAME_LENGTH);
}

/// The length of a PDU, which is never more than [`constants::MAX_PDU_LENGTH`]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PduLength(u8);

impl PduLength {
    /// The length, or `None` if it is longer than the largest PDU
    pub(crate) fn new(length: usize) -> Option<Self> {
        u8::try_from(length)
            .ok()
            .filter(|_| length <= constants::MAX_PDU_LENGTH)
            .map(Self)
    }

    pub(crate) fn get(self) -> usize {
        usize::from(self.0)
    }

    /// The PDU of this length that starts `bytes`, or `None` if they are fewer
    pub(crate) fn pdu(self, bytes: &[u8]) -> Option<Pdu<'_>> {
        Some(Pdu {
            length: self,
            bytes: bytes.get(..self.get())?,
        })
    }
}

impl From<PduLength> for u16 {
    fn from(length: PduLength) -> Self {
        u16::from(length.0)
    }
}

/// A PDU found by its [`PduLength`]
pub(crate) struct Pdu<'a> {
    length: PduLength,
    // exactly `length` bytes
    bytes: &'a [u8],
}

#[derive(PartialEq, Copy, Clone, Debug)]
pub(crate) struct TxId {
    value: u16,
}

impl TxId {
    pub(crate) fn new(value: u16) -> Self {
        TxId { value }
    }

    pub(crate) fn to_u16(self) -> u16 {
        self.value
    }

    /// The current id, moving on to the next one, which wraps from 0xFFFF to 0
    pub(crate) fn next(&mut self) -> TxId {
        let ret = self.value;
        self.value = self.value.wrapping_add(1);
        TxId::new(ret)
    }
}

impl Default for TxId {
    fn default() -> Self {
        TxId::new(0)
    }
}

impl core::fmt::Display for TxId {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{:#04X}", self.value)
    }
}

/// Who a frame is for, in the form its transport carries it
///
/// A reply is formatted for the transport its request's header names.
#[derive(Debug, Copy, Clone, PartialEq)]
pub(crate) enum FrameHeader {
    /// MBAP: the unit and the transaction id
    Tcp { unit_id: UnitId, tx_id: TxId },
    /// RTU: the address, which may be the broadcast address
    Rtu(UnitId),
}

impl FrameHeader {
    /// The unit the frame is for, which over TCP may be unit 0 like any other
    pub(crate) fn unit_id(self) -> UnitId {
        match self {
            Self::Tcp { unit_id, .. } | Self::Rtu(unit_id) => unit_id,
        }
    }

    /// Whether the frame is a broadcast, which every unit takes and nothing answers: only RTU has them
    pub(crate) fn is_broadcast(self) -> bool {
        self == Self::Rtu(UnitId::broadcast())
    }

    /// Log a frame with this header and the PDU `pdu`, "TX" or "RX" given by `direction`, if `level`
    /// shows frames
    fn log(self, direction: &str, level: FrameDecodeLevel, pdu: &[u8]) {
        if !level.enabled() {
            return;
        }
        match self {
            Self::Tcp { unit_id, tx_id } => {
                let frame = display_mbap(level, unit_id, tx_id, pdu);
                info!("MBAP {direction} - {frame}");
            }
            Self::Rtu(address) => {
                let frame = display_rtu(level, address, pdu);
                info!("RTU {direction} - {frame}");
            }
        }
    }
}

pub(crate) struct Frame {
    pub(crate) header: FrameHeader,
    // the number of bytes copied into `pdu`
    length: PduLength,
    pdu: [u8; constants::MAX_PDU_LENGTH],
}

impl Frame {
    /// A frame holding a copy of `pdu`, which always fits
    pub(crate) fn new(header: FrameHeader, pdu: Pdu<'_>) -> Frame {
        let mut buffer = [0; constants::MAX_PDU_LENGTH];
        for (dest, src) in buffer.iter_mut().zip(pdu.bytes) {
            *dest = *src;
        }
        Frame {
            header,
            length: pdu.length,
            pdu: buffer,
        }
    }

    pub(crate) fn payload(&self) -> &[u8] {
        // a PduLength is never longer than the buffer
        self.pdu.get(..self.length.get()).unwrap_or_default()
    }
}

///  Defines an interface for parsing frames (TCP or RTU)
pub(crate) enum FrameParser {
    Rtu(RtuParser),
    Tcp(MbapParser),
}

impl FrameParser {
    /// Parse bytes using the provided cursor. Advancing the cursor always implies that the bytes
    /// are consumed and can be discarded.
    ///
    /// - `Err` implies the bytes can't start a valid TCP frame; an RTU parser drops such bytes
    ///   and returns no error
    /// - `Ok(None)` implies that more data is required to complete parsing
    /// - `Ok(Some(..))` will contain a fully parsed frame and will advance the cursor appropriately
    ///
    /// The reader logs the frame. An RTU parser logs what it drops itself
    pub(crate) fn parse(
        &mut self,
        cursor: &mut ReadBuffer,
    ) -> Result<Option<Frame>, FrameParseError> {
        match self {
            FrameParser::Rtu(x) => Ok(x.parse(cursor)),
            FrameParser::Tcp(x) => x.parse(cursor),
        }
    }
}

/// Format a frame of `function` with `body`, returning where its PDU, the function code and the body, is
/// in the buffer
pub(crate) fn format<T: Serialize>(
    cursor: &mut WriteCursor,
    header: FrameHeader,
    function: FunctionField,
    body: &T,
) -> Result<Range<usize>, FormatError> {
    match header {
        FrameHeader::Tcp { unit_id, tx_id } => format_mbap(cursor, unit_id, tx_id, function, body),
        FrameHeader::Rtu(address) => format_rtu(cursor, address, function, body),
    }
}

/// Formats frames for whichever transport each one's header names: a reply is framed by its
/// request's header, and a request by the header its client chose
pub(crate) struct FrameWriter {
    buffer: [u8; constants::MAX_FRAME_LENGTH],
}

#[derive(Copy, Clone, Debug)]
pub(crate) enum FunctionField {
    Valid(FunctionCode),
    Exception(FunctionCode),
    UnknownFunction(u8),
}

impl core::fmt::Display for FunctionField {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        let value = self.get_value();
        match self {
            FunctionField::Valid(x) => {
                write!(f, "{x}")
            }
            FunctionField::Exception(x) => {
                write!(f, "Exception({value}) for {x}")
            }
            FunctionField::UnknownFunction(_) => {
                write!(f, "Unknown Function Exception: {value}")
            }
        }
    }
}

/// The function an exception reply answers: one this library knows, or the code of one it doesn't
#[derive(Copy, Clone, Debug)]
pub(crate) enum ExceptionFor {
    Function(FunctionCode),
    Unknown(u8),
}

impl From<ExceptionFor> for FunctionField {
    fn from(function: ExceptionFor) -> Self {
        match function {
            ExceptionFor::Function(x) => FunctionField::Exception(x),
            ExceptionFor::Unknown(x) => FunctionField::UnknownFunction(x),
        }
    }
}

impl FunctionField {
    pub(crate) fn get_value(&self) -> u8 {
        match self {
            FunctionField::Valid(x) => x.get_value(),
            FunctionField::Exception(x) => x.as_error(),
            FunctionField::UnknownFunction(x) => as_exception(*x),
        }
    }
}

impl FrameWriter {
    pub(crate) fn new() -> Self {
        Self {
            buffer: [0; constants::MAX_FRAME_LENGTH],
        }
    }

    /// The first `len` bytes of the buffer, where the last frame was formatted
    pub(crate) fn frame(&self, len: usize) -> &[u8] {
        self.buffer.get(..len).unwrap_or_default()
    }

    /// Format and log a frame of `function` with `body`, returning its length
    pub(crate) fn format<T: Serialize + Loggable>(
        &mut self,
        header: FrameHeader,
        function: FunctionField,
        body: &T,
        level: DecodeLevel,
    ) -> Result<usize, FormatError> {
        let frame = self.write(header, function, body)?;
        Ok(self.log(frame, body, level))
    }

    /// Format a frame of `function` with `body`, for [`Self::log`] to log
    pub(crate) fn write<T: Serialize>(
        &mut self,
        header: FrameHeader,
        function: FunctionField,
        body: &T,
    ) -> Result<Formatted, FormatError> {
        let mut cursor = WriteCursor::new(self.buffer.as_mut());
        let pdu = format(&mut cursor, header, function, body)?;
        Ok(Formatted {
            header,
            function,
            pdu,
            length: cursor.position(),
        })
    }

    /// Log `frame`, the last one formatted, whose body `body` displays, and return its length
    pub(crate) fn log<T: Loggable>(&self, frame: Formatted, body: &T, level: DecodeLevel) -> usize {
        let pdu = self.buffer.get(frame.pdu).unwrap_or_default();
        if level.application.enabled() {
            let pdu_body = pdu.get(1..).unwrap_or_default();
            info!(
                "PDU TX - {} {}",
                frame.function,
                from_fn(|f| body.log(pdu_body, level.application, f))
            );
        }
        frame.header.log("TX", level.frame, pdu);

        frame.length
    }
}

/// A frame in a [`FrameWriter`]'s buffer that hasn't been logged. Logging it gives its length
#[must_use]
pub(crate) struct Formatted {
    header: FrameHeader,
    function: FunctionField,
    /// Where the PDU is in the buffer
    pdu: Range<usize>,
    /// The length of the whole frame
    length: usize,
}

pub(crate) struct FramedReader {
    parser: FrameParser,
    buffer: ReadBuffer,
}

impl FramedReader {
    pub(crate) fn tcp() -> Self {
        Self::new(FrameParser::Tcp(MbapParser::new()))
    }

    pub(crate) fn new(parser: FrameParser) -> Self {
        Self {
            parser,
            buffer: ReadBuffer::new(),
        }
    }

    /// The space for the next read
    pub(crate) fn space(&mut self) -> &mut [u8] {
        self.buffer.free_space()
    }

    /// `count` bytes were read into [`Self::space`], and the read completed at `now`
    ///
    /// An RTU reader first drops a partial frame that the line's silence ended by `now`, so bytes
    /// read after the silence never complete it, then times the silence from `now`. A read of no
    /// bytes changes nothing.
    pub(crate) fn received(&mut self, count: usize, now: MonotonicTime) {
        if count == 0 {
            return;
        }
        // MBAP frames carry their length, so time changes nothing for them
        if let FrameParser::Rtu(x) = &mut self.parser {
            x.observe(&mut self.buffer, now);
        }
        self.buffer.filled(count);
    }

    /// The next whole frame read so far, logged at `level`, or `None` until more is read
    ///
    /// Without a whole frame, an RTU reader drops a partial frame that the line's silence ended
    /// by `now`. Whole frames are never dropped, however late they're asked for: the silence
    /// only ends what was still partial when bytes last arrived. The error is a TCP frame's bad
    /// header, which ends the session.
    pub(crate) fn next(
        &mut self,
        now: MonotonicTime,
        level: DecodeLevel,
    ) -> Result<Option<Frame>, FrameParseError> {
        let Some(frame) = self.parser.parse(&mut self.buffer)? else {
            if let FrameParser::Rtu(x) = &mut self.parser {
                x.expire(&mut self.buffer, now);
            }
            return Ok(None);
        };
        frame.header.log("RX", level.frame, frame.payload());
        Ok(Some(frame))
    }

    /// A client sent a request, once [`Self::next`] had returned every whole frame read so far
    ///
    /// What is left was received before the request, so it can't be part of its response. An RTU
    /// frame doesn't say which request it answers, so an RTU reader drops it: the rest of a late
    /// response would otherwise complete it, or the bytes would take the start of the right one as
    /// their own. A TCP reader keeps it, since the frame it starts names its request, and the bytes
    /// after it have to be found.
    pub(crate) fn request_sent(&mut self) {
        if let FrameParser::Rtu(x) = &mut self.parser {
            x.discard_all(&mut self.buffer, DiscardReason::RequestSent);
        }
    }

    /// The request in `frame` was to a unit that isn't served here: on a serial line the device that
    /// serves it may answer next, and an RTU reader skips its answer
    pub(crate) fn expect_answer(&mut self, frame: &Frame) {
        if let (FrameParser::Rtu(x), Some(function)) = (&mut self.parser, frame.payload().first()) {
            x.expect_answer(frame.header.unit_id(), *function);
        }
    }

    /// When the line's silence will end the partial RTU frame read so far, if there is one
    pub(crate) fn silent_at(&self) -> Option<MonotonicTime> {
        match &self.parser {
            FrameParser::Rtu(x) => x.silent_at(self.buffer.len()),
            FrameParser::Tcp(_) => None,
        }
    }

    /// The parser, for the RTU reader tests to inspect
    #[cfg(test)]
    pub(crate) fn parser(&self) -> &FrameParser {
        &self.parser
    }
}

/// How many bytes a line of decoded bytes shows
const BYTES_PER_DECODE_LINE: usize = 18;

/// Write `bytes` in hex, on lines of their own of [`BYTES_PER_DECODE_LINE`] each
pub(super) fn format_bytes(f: &mut core::fmt::Formatter, bytes: &[u8]) -> core::fmt::Result {
    let (lines, last) = bytes.as_chunks::<BYTES_PER_DECODE_LINE>();
    // the bytes after the whole lines, if there are any, make a shorter last line
    let last = (!last.is_empty()).then_some(last);
    for line in lines.iter().map(|line| line.as_slice()).chain(last) {
        writeln!(f)?;
        let mut first = true;
        for byte in line {
            if !first {
                f.write_char(' ')?;
            }
            first = false;
            write!(f, "{byte:02X?}")?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::error::InternalError;
    use crate::test_support::FailingMessage;

    #[test]
    fn pdu_length_refuses_a_length_longer_than_the_largest_pdu() {
        assert_eq!(PduLength::new(constants::MAX_PDU_LENGTH + 1), None);
        assert_eq!(PduLength::new(256), None);
        assert_eq!(PduLength::new(usize::MAX), None);
        assert_eq!(
            PduLength::new(constants::MAX_PDU_LENGTH).map(PduLength::get),
            Some(constants::MAX_PDU_LENGTH)
        );
        assert_eq!(PduLength::new(0).map(PduLength::get), Some(0));
    }

    #[test]
    fn a_frame_holds_exactly_the_pdu_its_length_reads() {
        let header = FrameHeader::Tcp {
            unit_id: UnitId::new(1),
            tx_id: TxId::new(7),
        };
        let bytes: Vec<u8> = (0..=u8::try_from(constants::MAX_PDU_LENGTH).unwrap()).collect();
        // more bytes than the largest PDU, but no length can read them all
        assert_eq!(PduLength::new(bytes.len()), None);

        let largest = PduLength::new(constants::MAX_PDU_LENGTH).unwrap();
        let frame = Frame::new(header, largest.pdu(&bytes).unwrap());
        assert_eq!(frame.payload(), &bytes[..constants::MAX_PDU_LENGTH]);

        let rest = &bytes[constants::MAX_PDU_LENGTH..];
        let frame = Frame::new(header, PduLength::new(0).unwrap().pdu(rest).unwrap());
        assert_eq!(frame.payload(), []);
        let frame = Frame::new(header, PduLength::new(1).unwrap().pdu(rest).unwrap());
        assert_eq!(frame.payload(), [0xFD]);
    }

    #[test]
    fn a_pdu_longer_than_the_bytes_is_not_there() {
        let bytes = [0x03, 0x02, 0x00];
        assert!(PduLength::new(4).unwrap().pdu(&bytes).is_none());
        assert!(PduLength::new(4).unwrap().pdu(&[]).is_none());
        assert!(PduLength::new(0).unwrap().pdu(&[]).is_some());
    }

    #[test]
    fn transaction_ids_count_up_and_wrap_to_zero() {
        let mut tx_id = TxId::new(0xFFFE);
        let ids: Vec<u16> = (0..4).map(|_| tx_id.next().to_u16()).collect();
        assert_eq!(ids, [0xFFFE, 0xFFFF, 0, 1]);
        let mut tx_id = TxId::default();
        assert_eq!(tx_id.next(), TxId::new(0));
        assert_eq!(tx_id.next(), TxId::new(1));
    }

    // catches a writer that sends what it formatted before a body failed, or loses the error
    #[test]
    fn a_body_that_fails_is_reported_with_its_error() {
        let header = FrameHeader::Tcp {
            unit_id: UnitId::new(1),
            tx_id: TxId::new(7),
        };
        let function = FunctionField::Valid(FunctionCode::ReadHoldingRegisters);
        let result =
            FrameWriter::new().format(header, function, &FailingMessage, DecodeLevel::nothing());
        assert_eq!(result, Err(InternalError::BadSeekOperation.into()));
    }
}
