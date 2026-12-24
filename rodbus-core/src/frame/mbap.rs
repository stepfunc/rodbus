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
use crate::frame::{format_bytes, Frame, FrameHeader, FunctionField, PduLength, TxId};

use core::ops::Range;

use scursor::WriteCursor;

pub(crate) mod constants {
    pub(crate) const HEADER_LENGTH: usize = 7;
    pub(crate) const MAX_FRAME_LENGTH: usize =
        HEADER_LENGTH + crate::frame::constants::MAX_PDU_LENGTH;
    // cannot be < 1 b/c of the unit identifier
    pub(crate) const MAX_LENGTH_FIELD: usize = crate::frame::constants::MAX_PDU_LENGTH + 1;
}

/// What was read of the next frame
///
/// A header is consumed before its PDU arrives, which leaves the next read room for a whole frame.
/// Left in the buffer until then, it would cost frames sent back to back an extra read at some sizes.
#[derive(Clone, Copy)]
enum ParseState {
    Begin,
    /// the header, and the length of the PDU that follows it
    Header(FrameHeader, PduLength),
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

    fn parse_header(
        header: [u8; constants::HEADER_LENGTH],
    ) -> Result<(FrameHeader, PduLength), FrameParseError> {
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

        let header = FrameHeader::Tcp {
            unit_id: UnitId::new(unit_id),
            tx_id: TxId::new(u16::from_be_bytes([tx_id_0, tx_id_1])),
        };
        Ok((header, pdu_length))
    }

    #[cfg_attr(all(test, rodbus_no_panic), no_panic::no_panic)]
    pub(crate) fn parse(
        &mut self,
        cursor: &mut ReadBuffer,
    ) -> Result<Option<Frame>, FrameParseError> {
        let (header, pdu_length) = match self.state {
            ParseState::Header(header, pdu_length) => (header, pdu_length),
            ParseState::Begin => {
                let Some(header) = cursor.peek().first_chunk().copied() else {
                    return Ok(None);
                };
                // a refused header is consumed too
                cursor.consume(constants::HEADER_LENGTH);
                let (header, pdu_length) = Self::parse_header(header)?;
                self.state = ParseState::Header(header, pdu_length);
                (header, pdu_length)
            }
        };

        let Some(pdu) = pdu_length.pdu(cursor.peek()) else {
            return Ok(None);
        };
        // copied before the bytes are consumed
        let frame = Frame::new(header, pdu);
        cursor.consume(pdu_length.get());
        self.state = ParseState::Begin;
        Ok(Some(frame))
    }
}

pub(crate) fn format_mbap<T: Serialize>(
    cursor: &mut WriteCursor,
    unit_id: UnitId,
    tx_id: TxId,
    function: FunctionField,
    msg: &T,
) -> Result<Range<usize>, FormatError> {
    // Write header
    cursor.write_u16_be(tx_id.to_u16())?;
    cursor.write_u16_be(0)?; // protocol id
    let len_pos = cursor.position();
    cursor.skip(2)?; // write the length later
    cursor.write_u8(unit_id.value)?; // unit id

    let start_function = cursor.position();
    cursor.write_u8(function.get_value())?;
    msg.serialize(cursor)?;
    let end_pdu = cursor.position();

    // the PDU: the function code and the body
    let pdu = start_function..end_pdu;
    let pdu_length = cursor
        .get(pdu.clone())
        .ok_or(InternalError::BadSeekOperation)?
        .len();
    let pdu_length = PduLength::new(pdu_length).ok_or(InternalError::FrameTooBig(
        pdu_length.saturating_add(1),
        constants::MAX_LENGTH_FIELD,
    ))?;
    // the length field counts the unit id too. A PDU length fits in a byte, so this never saturates
    let length_field = u16::from(pdu_length).saturating_add(1);

    // seek back and write the length, restore to the end of the pdu
    cursor.seek_to(len_pos)?;
    cursor.write_u16_be(length_field)?;
    cursor.seek_to(end_pdu)?;

    Ok(pdu)
}

/// What a frame to `unit_id` with the PDU `pdu` logs at `level`
pub(crate) fn display_mbap(
    level: FrameDecodeLevel,
    unit_id: UnitId,
    tx_id: TxId,
    pdu: &[u8],
) -> impl core::fmt::Display + '_ {
    core::fmt::from_fn(move |f| {
        write!(
            f,
            "tx_id: {tx_id} unit: {unit_id} len: {}",
            // the length field, which counts the unit id too
            pdu.len().saturating_add(1)
        )?;
        if level.payload_enabled() {
            format_bytes(f, pdu)?;
        }
        Ok(())
    })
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
                    header: FrameHeader::Tcp {
                        unit_id: UnitId::new(0x2A),
                        tx_id: TxId::new(0x0007)
                    },
                    payload: vec![0x01, 0xCA, 0xFE],
                },
            )]
        );
    }
}
