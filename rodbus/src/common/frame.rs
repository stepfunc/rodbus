// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use crate::common::phys::PhysLayer;
use std::ops::Range;

use crate::common::buffer::ReadBuffer;
use crate::common::function::{as_exception, FunctionCode};
use crate::common::time::MonotonicTime;
use crate::common::traits::{FormatError, Loggable, LoggableDisplay, Serialize};
use crate::error::{FrameParseError, RequestError};
use crate::tcp::frame::{MbapDisplay, MbapHeader, MbapParser};
use crate::types::UnitId;
use crate::{DecodeLevel, ExceptionCode, FrameDecodeLevel, PhysDecodeLevel};

use scursor::WriteCursor;

pub(crate) mod constants {
    /// The largest PDU (MODBUS Application Protocol Specification V1.1b3 4.1)
    pub(crate) const MAX_PDU_LENGTH: usize = 253;

    /// the maximum size of a TCP or serial frame
    pub(crate) const MAX_FRAME_LENGTH: usize = crate::tcp::frame::constants::MAX_FRAME_LENGTH;

    // an RTU frame fits in the buffer sized for the larger TCP frame
    #[cfg(feature = "serial")]
    #[expect(clippy::disallowed_macros, reason = "the assert runs at compile time")]
    const _: () = assert!(crate::serial::frame::constants::MAX_FRAME_LENGTH <= MAX_FRAME_LENGTH);
}

/// Why the reader returned no frame; each ends the session
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ReadError {
    /// Reading from the I/O failed, or the I/O reached its end
    Io(std::io::ErrorKind),
    /// The bytes received aren't a valid TCP frame; an RTU reader drops such bytes instead
    BadFrame(FrameParseError),
}

impl From<std::io::Error> for ReadError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.kind())
    }
}

impl From<FrameParseError> for ReadError {
    fn from(err: FrameParseError) -> Self {
        Self::BadFrame(err)
    }
}

impl From<ReadError> for RequestError {
    fn from(err: ReadError) -> Self {
        match err {
            ReadError::Io(kind) => Self::Io(kind),
            ReadError::BadFrame(err) => Self::BadFrame(err),
        }
    }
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

impl std::fmt::Display for TxId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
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

impl std::fmt::Display for FrameDestination {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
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
    Rtu(crate::serial::frame::RtuParser),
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

    /// Forget a partial frame
    ///
    /// A parse error leaves the state as it is: the reader is reset as a whole before it is used
    /// again
    pub(crate) fn reset(&mut self) {
        match self {
            #[cfg(feature = "serial")]
            FrameParser::Rtu(x) => x.reset(),
            FrameParser::Tcp(x) => x.reset(),
        }
    }

    /// The bytes in `buffer` are seen at `now`, before a read adds to them: an RTU parser drops a
    /// partial frame that the line's silence ended by `now`, and times the silence anew from it
    fn observe(&mut self, buffer: &mut ReadBuffer, now: MonotonicTime) {
        match self {
            #[cfg(feature = "serial")]
            FrameParser::Rtu(x) => x.observe(buffer, buffer.len(), now),
            FrameParser::Tcp(x) => x.observe(buffer, now),
        }
    }

    /// An RTU parser drops a partial frame in `buffer` that the line's silence ended by `now`
    fn expire(&mut self, buffer: &mut ReadBuffer, now: MonotonicTime) {
        match self {
            #[cfg(feature = "serial")]
            FrameParser::Rtu(x) => x.expire(buffer, now),
            FrameParser::Tcp(x) => x.expire(buffer, now),
        }
    }

    /// When the line's silence will end the partial frame in `buffer`, for an RTU parser holding
    /// one
    fn silent_at(&self, buffer: &ReadBuffer) -> Option<MonotonicTime> {
        match self {
            #[cfg(feature = "serial")]
            FrameParser::Rtu(x) => x.silent_at(buffer.len()),
            FrameParser::Tcp(x) => x.silent_at(buffer),
        }
    }

    /// The reader is about to read more: an RTU parser reports the start of a run of bytes it
    /// dropped
    fn reading(&mut self) {
        match self {
            #[cfg(feature = "serial")]
            FrameParser::Rtu(x) => x.report_start(),
            FrameParser::Tcp(_) => {}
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

    /// Read more bytes into `buffer`, which holds no whole frame
    async fn read_more(
        &mut self,
        buffer: &mut ReadBuffer,
        io: &mut PhysLayer,
        level: PhysDecodeLevel,
    ) -> Result<(), std::io::Error> {
        match self {
            #[cfg(feature = "serial")]
            FrameParser::Rtu(x) => x.read_more(buffer, io, level).await,
            FrameParser::Tcp(_) => buffer.read_some(io, level).await.map(|_| ()),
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
                    crate::serial::frame::RtuDisplay::new(level, *dest, bytes, *crc)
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
            crate::tcp::frame::format_mbap(cursor, unit_id, tx_id, function, body)
        }
        #[cfg(feature = "serial")]
        FrameHeader::Rtu(destination) => {
            crate::serial::frame::format_rtu_pdu(cursor, destination, function, body)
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

impl std::fmt::Display for FunctionField {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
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

    /// Forget a partial frame, so that the next connection starts clean
    pub(crate) fn reset(&mut self) {
        self.buffer.reset();
        self.parser.reset();
    }

    /// Read from `io` until a whole frame is buffered, and return it
    ///
    /// An error leaves the reader where it occurred, possibly partway through a frame, so reset
    /// it before reading again; sessions do when they end.
    pub(crate) async fn next_frame(
        &mut self,
        io: &mut PhysLayer,
        decode_level: DecodeLevel,
    ) -> Result<Frame, ReadError> {
        loop {
            if let Some(frame) = self.parse(decode_level.frame)? {
                return Ok(frame);
            }
            self.parser
                .read_more(&mut self.buffer, io, decode_level.physical)
                .await?;
        }
    }

    /// The next whole frame read so far, logged at `level`
    fn parse(&mut self, level: FrameDecodeLevel) -> Result<Option<Frame>, FrameParseError> {
        let Some((frame, frame_type)) = self.parser.parse(&mut self.buffer)? else {
            return Ok(None);
        };
        self.parser.received(&frame, &frame_type, level);
        Ok(Some(frame))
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
        let frame = self.parse(level.frame)?;
        if frame.is_none() {
            self.parser.expire(&mut self.buffer, now);
            self.parser.reading();
        }
        Ok(frame)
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
            _f: &mut std::fmt::Formatter,
        ) -> std::fmt::Result {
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
        let error = FormatError::Internal(crate::error::InternalError::BadByteCount(256));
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
