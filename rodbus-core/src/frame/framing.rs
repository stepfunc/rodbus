// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use core::fmt::Write;
use core::ops::Range;

use crate::app::error::FrameParseError;
use crate::app::exception::ExceptionCode;
use crate::app::function::{as_exception, FunctionCode};
use crate::app::traits::{FormatError, Loggable, LoggableDisplay, Serialize};
use crate::app::types::UnitId;
use crate::decode::{DecodeLevel, FrameDecodeLevel};
use crate::driver::MonotonicTime;
use crate::frame::buffer::ReadBuffer;
use crate::frame::mbap::{MbapDisplay, MbapHeader, MbapParser};
#[cfg(feature = "serial")]
use crate::frame::rtu::DiscardReason;

use scursor::WriteCursor;

pub(crate) mod constants {
    /// The largest PDU (MODBUS Application Protocol Specification V1.1b3 4.1)
    pub(crate) const MAX_PDU_LENGTH: usize = 253;

    /// the maximum size of a TCP or serial frame
    pub(crate) const MAX_FRAME_LENGTH: usize = crate::frame::mbap::constants::MAX_FRAME_LENGTH;

    // an RTU frame fits in the buffer sized for the larger TCP frame
    #[cfg(feature = "serial")]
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

#[derive(Debug, Copy, Clone, PartialEq)]
pub(crate) enum FrameDestination {
    /// Normal unit ID
    UnitId(UnitId),
    /// Broadcast ID (only in RTU)
    #[cfg(feature = "serial")]
    Broadcast,
}

impl core::fmt::Display for FrameDestination {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::UnitId(unit_id) => write!(f, "{unit_id}"),
            #[cfg(feature = "serial")]
            Self::Broadcast => write!(f, "BCAST ({})", UnitId::broadcast()),
        }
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
    #[cfg(feature = "serial")]
    Rtu(FrameDestination),
}

impl FrameHeader {
    pub(crate) fn new_tcp_header(unit_id: UnitId, tx_id: TxId) -> Self {
        Self::Tcp { unit_id, tx_id }
    }

    /// The unit the frame is for, or broadcast (RTU only)
    pub(crate) fn destination(&self) -> FrameDestination {
        match self {
            Self::Tcp { unit_id, .. } => FrameDestination::UnitId(*unit_id),
            #[cfg(feature = "serial")]
            Self::Rtu(destination) => *destination,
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
    #[cfg(feature = "serial")]
    Rtu(crate::frame::rtu::RtuParser),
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
    /// Parsers don't log: the frame comes back with its type, which the reader logs
    pub(crate) fn parse(
        &mut self,
        cursor: &mut ReadBuffer,
    ) -> Result<Option<(Frame, FrameType)>, FrameParseError> {
        match self {
            #[cfg(feature = "serial")]
            FrameParser::Rtu(x) => Ok(x.parse(cursor)),
            FrameParser::Tcp(x) => x.parse(cursor),
        }
    }

    /// The bytes in `buffer` are seen at `now`, before a read adds to them: an RTU parser drops a
    /// partial frame that the line's silence ended by `now`, and times the silence anew from it
    fn observe(&mut self, buffer: &mut ReadBuffer, now: MonotonicTime) {
        match (self, buffer, now) {
            #[cfg(feature = "serial")]
            (FrameParser::Rtu(x), buffer, now) => x.observe(buffer, now),
            // MBAP frames carry their length, so time changes nothing
            (FrameParser::Tcp(_), _, _) => {}
        }
    }

    /// `buffer` holds no whole frame, and the reader is about to read more: an RTU parser drops a
    /// partial frame that the line's silence ended by `now`, and reports the start of a run of
    /// bytes it dropped
    fn waiting(&mut self, buffer: &mut ReadBuffer, now: MonotonicTime) {
        match (self, buffer, now) {
            #[cfg(feature = "serial")]
            (FrameParser::Rtu(x), buffer, now) => {
                x.expire(buffer, now);
                x.report_start();
            }
            (FrameParser::Tcp(_), _, _) => {}
        }
    }

    /// A request was sent, after every whole frame in `buffer` was taken: an RTU parser drops what
    /// is left
    fn request_sent(&mut self, buffer: &mut ReadBuffer) {
        match (self, buffer) {
            #[cfg(feature = "serial")]
            (FrameParser::Rtu(x), buffer) => x.discard_all(buffer, DiscardReason::RequestSent),
            (FrameParser::Tcp(_), _) => {}
        }
    }

    /// When the line's silence will end the partial frame in `buffer`, for an RTU parser holding
    /// one
    fn silent_at(&self, buffer: &ReadBuffer) -> Option<MonotonicTime> {
        match (self, buffer) {
            #[cfg(feature = "serial")]
            (FrameParser::Rtu(x), buffer) => x.silent_at(buffer.len()),
            (FrameParser::Tcp(_), _) => None,
        }
    }

    /// Log a frame the reader is about to return, which a parse just found
    fn received(&mut self, frame: &Frame, frame_type: &FrameType, level: FrameDecodeLevel) {
        match self {
            #[cfg(feature = "serial")]
            FrameParser::Rtu(x) => x.received(frame.header.destination()),
            FrameParser::Tcp(_) => {}
        }
        if level.enabled() {
            frame_type.log("RX", level, frame.payload());
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum FrameType {
    Mbap(MbapHeader),
    #[cfg(feature = "serial")]
    // destination and CRC
    Rtu(FrameDestination, u16),
}

impl FrameType {
    /// Log the frame's header and `bytes`, "TX" or "RX" given by `direction`
    fn log(&self, direction: &str, level: FrameDecodeLevel, bytes: &[u8]) {
        match self {
            FrameType::Mbap(header) => {
                tracing::info!(
                    "MBAP {direction} - {}",
                    MbapDisplay::new(level, *header, bytes)
                );
            }
            #[cfg(feature = "serial")]
            FrameType::Rtu(dest, crc) => {
                tracing::info!(
                    "RTU {direction} - {}",
                    crate::frame::rtu::RtuDisplay::new(level, *dest, bytes, *crc)
                );
            }
        }
    }
}

pub(crate) struct FrameInfo {
    /// Information about the frame header
    pub(crate) frame_type: FrameType,
    /// Range that represents where the PDU body (after function) resides within the buffer
    pub(crate) pdu_body: Range<usize>,
}

impl FrameInfo {
    pub(crate) fn new(frame_type: FrameType, pdu_body: Range<usize>) -> Self {
        Self {
            frame_type,
            pdu_body,
        }
    }
}

pub(crate) fn format<T: Serialize>(
    cursor: &mut WriteCursor,
    header: FrameHeader,
    function: FunctionField,
    body: &T,
) -> Result<FrameInfo, FormatError> {
    match header {
        FrameHeader::Tcp { unit_id, tx_id } => {
            crate::frame::mbap::format_mbap(cursor, unit_id, tx_id, function, body)
        }
        #[cfg(feature = "serial")]
        FrameHeader::Rtu(destination) => {
            crate::frame::rtu::format_rtu_pdu(cursor, destination, function, body)
        }
    }
}

/// Logs each frame a [`FrameWriter`] formats
pub(crate) trait TxLog: Copy {
    /// Log a frame of `function` with `body`, whose serialized body is `pdu_body` and whose
    /// bytes are `frame`
    fn sent<T: Loggable>(
        self,
        function: FunctionField,
        body: &T,
        pdu_body: &[u8],
        frame_type: FrameType,
        frame: &[u8],
    );
}

/// A session's decode level logs its frames as it is configured to
impl TxLog for DecodeLevel {
    fn sent<T: Loggable>(
        self,
        function: FunctionField,
        body: &T,
        pdu_body: &[u8],
        frame_type: FrameType,
        frame: &[u8],
    ) {
        if self.app.enabled() {
            tracing::info!(
                "PDU TX - {} {}",
                function,
                LoggableDisplay::new(body, pdu_body, self.app)
            );
        }

        if self.frame.enabled() {
            frame_type.log("TX", self.frame, frame);
        }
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

    pub(crate) fn format_reply<T, L>(
        &mut self,
        header: FrameHeader,
        function: FunctionCode,
        body: &T,
        log: L,
    ) -> Result<&[u8], FormatError>
    where
        T: Serialize + Loggable,
        L: TxLog,
    {
        match self.format_generic(header, FunctionField::Valid(function), body, log) {
            Ok(len) => Ok(self.frame(len)),
            Err(FormatError::Exception(ex)) => {
                self.format_ex(header, ExceptionFor::Function(function), ex, log)
            }
            Err(err) => Err(err),
        }
    }

    /// Format a request with `header`, returning its bytes
    pub(crate) fn format_request<T, L>(
        &mut self,
        header: FrameHeader,
        function: FunctionCode,
        body: &T,
        log: L,
    ) -> Result<&[u8], FormatError>
    where
        T: Serialize + Loggable,
        L: TxLog,
    {
        let len = self.format_generic(header, FunctionField::Valid(function), body, log)?;
        Ok(self.frame(len))
    }

    pub(crate) fn format_ex<L: TxLog>(
        &mut self,
        header: FrameHeader,
        function: ExceptionFor,
        ex: ExceptionCode,
        log: L,
    ) -> Result<&[u8], FormatError> {
        let len = self.format_generic(header, function.into(), &ex, log)?;

        Ok(self.frame(len))
    }

    /// The first `len` bytes of the buffer, where the last frame was formatted
    pub(crate) fn frame(&self, len: usize) -> &[u8] {
        self.buffer.get(..len).unwrap_or_default()
    }

    fn format_generic<T, L>(
        &mut self,
        header: FrameHeader,
        function: FunctionField,
        body: &T,
        log: L,
    ) -> Result<usize, FormatError>
    where
        T: Serialize + Loggable,
        L: TxLog,
    {
        let (frame_type, len, pdu_body) = {
            let mut cursor = WriteCursor::new(self.buffer.as_mut());
            let info = format(&mut cursor, header, function, body)?;
            let end = cursor.position();
            let pdu_body = self.buffer.get(info.pdu_body).unwrap_or_default();
            (info.frame_type, end, pdu_body)
        };

        log.sent(function, body, pdu_body, frame_type, self.frame(len));

        Ok(len)
    }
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
        self.parser.observe(&mut self.buffer, now);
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
        let Some((frame, frame_type)) = self.parser.parse(&mut self.buffer)? else {
            self.parser.waiting(&mut self.buffer, now);
            return Ok(None);
        };
        self.parser.received(&frame, &frame_type, level.frame);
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
        self.parser.request_sent(&mut self.buffer);
    }

    /// When the line's silence will end the partial RTU frame read so far, if there is one
    pub(crate) fn silent_at(&self) -> Option<MonotonicTime> {
        self.parser.silent_at(&self.buffer)
    }

    /// The parser, for the RTU reader tests to inspect
    #[cfg(all(test, feature = "serial"))]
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
        let header = FrameHeader::new_tcp_header(UnitId::new(1), TxId::new(7));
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

    // catches a line of another length, and a break after a last line that is full
    #[test]
    fn bytes_are_shown_in_hex_eighteen_to_a_line() {
        struct Hex<'a>(&'a [u8]);

        impl core::fmt::Display for Hex<'_> {
            fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
                format_bytes(f, self.0)
            }
        }

        const FIRST: &str = "\n00 01 02 03 04 05 06 07 08 09 0A 0B 0C 0D 0E 0F 10 11";
        let bytes: Vec<u8> = (0..36).collect();
        assert_eq!(Hex(&[]).to_string(), "");
        assert_eq!(Hex(&bytes[..18]).to_string(), FIRST);
        assert_eq!(Hex(&bytes[..19]).to_string(), format!("{FIRST}\n12"));
        let second = "\n12 13 14 15 16 17 18 19 1A 1B 1C 1D 1E 1F 20 21 22 23";
        assert_eq!(Hex(&bytes).to_string(), format!("{FIRST}{second}"));
    }

    /// A reply body that writes two bytes and then fails with its error
    struct FailsAfterTwoBytes(FormatError);

    impl Serialize for FailsAfterTwoBytes {
        fn serialize(&self, cursor: &mut WriteCursor) -> Result<(), FormatError> {
            cursor.write_u8(0x02)?;
            cursor.write_u8(0xAA)?;
            Err(self.0)
        }
    }

    impl Loggable for FailsAfterTwoBytes {
        fn log(
            &self,
            _bytes: &[u8],
            _level: crate::decode::AppDecodeLevel,
            _f: &mut core::fmt::Formatter,
        ) -> core::fmt::Result {
            Ok(())
        }
    }

    fn format_failing_reply(
        writer: &mut FrameWriter,
        header: FrameHeader,
        error: FormatError,
    ) -> Result<&[u8], FormatError> {
        writer.format_reply(
            header,
            FunctionCode::ReadHoldingRegisters,
            &FailsAfterTwoBytes(error),
            DecodeLevel::nothing(),
        )
    }

    #[test]
    fn format_reply_returns_a_body_error_that_isnt_an_exception() {
        let error = FormatError::Internal(crate::app::error::InternalError::BadSeekOperation);
        let header = FrameHeader::new_tcp_header(UnitId::new(1), TxId::new(7));
        assert_eq!(
            format_failing_reply(&mut FrameWriter::new(), header, error),
            Err(error)
        );
    }

    #[test]
    fn format_reply_replaces_a_partial_body_with_an_mbap_exception_frame() {
        let header = FrameHeader::new_tcp_header(UnitId::new(1), TxId::new(7));
        let error = FormatError::Exception(ExceptionCode::IllegalDataAddress);
        assert_eq!(
            format_failing_reply(&mut FrameWriter::new(), header, error),
            Ok(&[0x00, 0x07, 0x00, 0x00, 0x00, 0x03, 0x01, 0x83, 0x02][..])
        );
    }

    #[cfg(feature = "serial")]
    #[test]
    fn format_reply_replaces_a_partial_body_with_an_rtu_exception_frame() {
        let header = FrameHeader::new_rtu_header(FrameDestination::UnitId(UnitId::new(1)));
        let error = FormatError::Exception(ExceptionCode::IllegalDataAddress);
        // the CRC of 01 83 02 is 0xF1C0, low byte first
        assert_eq!(
            format_failing_reply(&mut FrameWriter::new(), header, error),
            Ok(&[0x01, 0x83, 0x02, 0xC0, 0xF1][..])
        );
    }
}
