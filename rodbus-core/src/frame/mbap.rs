// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use crate::app::error::{FrameParseError, InternalError};
use crate::app::traits::{FormatError, Serialize};
use crate::app::types::UnitId;
use crate::decode::FrameDecodeLevel;
use crate::frame::buffer::ReadBuffer;
use crate::frame::{
    format_bytes, Frame, FrameHeader, FrameInfo, FrameType, FunctionField, PduLength, TxId,
};

use scursor::WriteCursor;

pub(crate) mod constants {
    pub(crate) const HEADER_LENGTH: usize = 7;
    pub(crate) const MAX_FRAME_LENGTH: usize =
        HEADER_LENGTH + crate::frame::constants::MAX_PDU_LENGTH;
    // cannot be < 1 b/c of the unit identifier
    pub(crate) const MAX_LENGTH_FIELD: usize = crate::frame::constants::MAX_PDU_LENGTH + 1;
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MbapHeader {
    tx_id: TxId,
    unit_id: UnitId,
    /// the length of the PDU that follows the header
    pdu_length: PduLength,
}

impl MbapHeader {
    /// The length field, which counts the unit id and the PDU
    fn length_field(&self) -> u16 {
        // a PDU length fits in a byte, so this never saturates
        u16::from(self.pdu_length).saturating_add(1)
    }
}

#[derive(Clone, Copy)]
enum ParseState {
    Begin,
    Header(MbapHeader),
}

pub(crate) struct MbapParser {
    state: ParseState,
}

impl MbapParser {
    pub(crate) fn new() -> Self {
        Self {
            state: ParseState::Begin,
        }
    }

    fn parse_header(header: [u8; constants::HEADER_LENGTH]) -> Result<MbapHeader, FrameParseError> {
        let [tx_id_0, tx_id_1, protocol_id_0, protocol_id_1, length_0, length_1, unit_id] = header;
        let protocol_id = u16::from_be_bytes([protocol_id_0, protocol_id_1]);
        let length = usize::from(u16::from_be_bytes([length_0, length_1]));

        if protocol_id != 0 {
            return Err(FrameParseError::UnknownProtocolId(protocol_id));
        }

        // The PDU length is the function code + body
        // It must be > 0 b/c the 1-byte unit identifier counts towards length field
        let pdu_length = length
            .checked_sub(1)
            .ok_or(FrameParseError::MbapLengthZero)?;
        let pdu_length = PduLength::new(pdu_length).ok_or(FrameParseError::FrameLengthTooBig(
            length,
            constants::MAX_LENGTH_FIELD,
        ))?;

        Ok(MbapHeader {
            tx_id: TxId::new(u16::from_be_bytes([tx_id_0, tx_id_1])),
            unit_id: UnitId::new(unit_id),
            pdu_length,
        })
    }

    #[cfg_attr(all(test, rodbus_no_panic), no_panic::no_panic)]
    pub(crate) fn parse(
        &mut self,
        cursor: &mut ReadBuffer,
    ) -> Result<Option<(Frame, FrameType)>, FrameParseError> {
        let header = match self.state {
            ParseState::Header(header) => header,
            ParseState::Begin => {
                let Some(header) = cursor.peek().first_chunk().copied() else {
                    return Ok(None);
                };
                // a refused header is consumed too
                cursor.consume(constants::HEADER_LENGTH);
                let header = Self::parse_header(header)?;
                self.state = ParseState::Header(header);
                header
            }
        };

        let Some(pdu) = header.pdu_length.pdu(cursor.peek()) else {
            return Ok(None);
        };
        // copied before the bytes are consumed
        let frame = Frame::new(
            FrameHeader::new_tcp_header(header.unit_id, header.tx_id),
            pdu,
        );
        cursor.consume(header.pdu_length.get());
        self.state = ParseState::Begin;
        Ok(Some((frame, FrameType::Mbap(header))))
    }
}

pub(crate) fn format_mbap<T: Serialize>(
    cursor: &mut WriteCursor,
    unit_id: UnitId,
    tx_id: TxId,
    function: FunctionField,
    msg: &T,
) -> Result<FrameInfo, FormatError> {
    // Write header
    cursor.write_u16_be(tx_id.to_u16())?;
    cursor.write_u16_be(0)?; // protocol id
    let len_pos = cursor.position();
    cursor.skip(2)?; // write the length later
    cursor.write_u8(unit_id.value)?; // unit id

    let start_function = cursor.position();
    cursor.write_u8(function.get_value())?;
    let start_pdu_body = cursor.position();
    msg.serialize(cursor)?;
    let end_pdu = cursor.position();

    // the PDU: the function code and the body
    let pdu_length = cursor
        .get(start_function..end_pdu)
        .ok_or(InternalError::BadSeekOperation)?
        .len();
    let header = MbapHeader {
        tx_id,
        unit_id,
        pdu_length: PduLength::new(pdu_length).ok_or(InternalError::FrameTooBig(
            pdu_length.saturating_add(1),
            constants::MAX_LENGTH_FIELD,
        ))?,
    };

    // seek back and write the length, restore to the end of the pdu
    cursor.seek_to(len_pos)?;
    cursor.write_u16_be(header.length_field())?;
    cursor.seek_to(end_pdu)?;

    Ok(FrameInfo::new(
        FrameType::Mbap(header),
        start_pdu_body..end_pdu,
    ))
}

pub(crate) struct MbapDisplay<'a> {
    level: FrameDecodeLevel,
    header: MbapHeader,
    bytes: &'a [u8],
}

impl<'a> MbapDisplay<'a> {
    pub(crate) fn new(level: FrameDecodeLevel, header: MbapHeader, bytes: &'a [u8]) -> Self {
        MbapDisplay {
            level,
            header,
            bytes,
        }
    }
}

impl<'a> core::fmt::Display for MbapDisplay<'a> {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        write!(
            f,
            "tx_id: {} unit: {} len: {}",
            self.header.tx_id,
            self.header.unit_id,
            self.header.length_field()
        )?;
        if self.level.payload_enabled() {
            format_bytes(f, self.bytes)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::app::function::FunctionCode;
    use crate::frame::mbap_harness::{read_chunks, MockBody, Outcome};
    use crate::frame::FramedReader;

    use super::*;

    //                            |   tx id  |  proto id |  length  | unit | fc | body      |
    const SIMPLE_FRAME: &[u8] = &[0x00, 0x07, 0x00, 0x00, 0x00, 0x04, 0x2A, 0x01, 0xCA, 0xFE];

    #[test]
    fn correctly_formats_frame() {
        let mut buffer: [u8; 256] = [0; 256];
        let mut cursor = WriteCursor::new(&mut buffer);
        let msg = MockBody {
            body: &[0xCA, 0xFE],
        };
        format_mbap(
            &mut cursor,
            UnitId::new(42),
            TxId::new(7),
            FunctionField::Valid(FunctionCode::ReadCoils),
            &msg,
        )
        .unwrap();
        let pos = cursor.position();
        assert_eq!(&buffer[..pos], SIMPLE_FRAME)
    }

    #[test]
    fn can_parse_frame_from_stream() {
        assert_eq!(
            read_chunks(&mut FramedReader::tcp(), &[SIMPLE_FRAME]),
            [(
                0,
                Outcome::Frame {
                    header: FrameHeader::new_tcp_header(UnitId::new(0x2A), TxId::new(0x0007)),
                    payload: vec![0x01, 0xCA, 0xFE],
                },
            )]
        );
    }
}
