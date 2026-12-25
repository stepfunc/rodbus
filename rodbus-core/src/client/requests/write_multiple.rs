// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use core::fmt;

use crate::app::constants::limits::{MAX_WRITE_COILS_COUNT, MAX_WRITE_REGISTERS_COUNT};
use crate::app::error::InvalidRange;
use crate::app::traits::{FormatError, Serialize};
use crate::app::types::{
    display_block, write_coils_byte_count, write_registers_byte_count, AddressRange, Bits,
    LimitedRange, Registers,
};
use crate::decode::AppDecodeLevel;

use scursor::WriteCursor;

/// The most bytes of values that a write carries: 123 registers, or 1968 coils
const MAX_VALUE_BYTES: usize = 246;

/// A write of consecutive coils, whose values are already encoded as they are sent
///
/// It holds the most that one request can carry, 1968 coils, whatever it was made from, so making one
/// never allocates.
#[derive(Clone, Copy, Debug)]
pub struct WriteCoils(Encoded);

impl WriteCoils {
    /// Start a write at `start`, whose values are then added one by one
    pub fn builder(start: u16) -> WriteCoilsBuilder {
        WriteCoilsBuilder(Builder::new(start))
    }

    /// A write of `values` to consecutive coils from `start`
    ///
    /// Fails if there are no values, more than 1968, or values for addresses past 0xFFFF. It
    /// stops at the first value that can't be written.
    pub fn try_new<I>(start: u16, values: I) -> Result<Self, InvalidRange>
    where
        I: IntoIterator<Item = bool>,
    {
        let mut builder = Self::builder(start);
        for value in values {
            builder.push(value)?;
        }
        builder.build()
    }

    pub(crate) fn range(&self) -> AddressRange {
        self.0.range.get()
    }

    /// Write the range and, if `level` shows them, the values to a log line
    pub(crate) fn log(&self, level: AppDecodeLevel, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let values = Bits::new(self.range(), self.0.values());
        write!(f, "{}", display_block(level, self.range(), values))
    }
}

impl Serialize for WriteCoils {
    fn serialize(&self, cursor: &mut WriteCursor) -> Result<(), FormatError> {
        self.0.serialize(cursor)
    }
}

/// Collects the values of a [`WriteCoils`]
#[derive(Clone, Debug)]
pub struct WriteCoilsBuilder(Builder);

impl WriteCoilsBuilder {
    /// Add the value for the next address
    ///
    /// Fails if the write already has 1968 values or reaches address 0xFFFF. It then stays as it
    /// was, and can still be built.
    #[inline]
    pub fn push(&mut self, value: bool) -> Result<(), InvalidRange> {
        let next = self.0.next_count()?;
        let Builder { count, bytes, .. } = &mut self.0;
        let byte = bytes.get_mut(usize::from(*count / 8));
        let bit = u8::from(value) << (*count % 8);
        let byte = byte.ok_or(too_many(MAX_WRITE_COILS_COUNT))?;
        *byte |= bit;
        *count = next;
        Ok(())
    }

    /// The write of the values added, which fails if there are none
    #[inline]
    pub fn build(self) -> Result<WriteCoils, InvalidRange> {
        self.0.build(write_coils_byte_count).map(WriteCoils)
    }
}

/// A write of consecutive registers, whose values are already encoded as they are sent
///
/// It holds the most that one request can carry, 123 registers, whatever it was made from, so making one
/// never allocates.
#[derive(Clone, Copy, Debug)]
pub struct WriteRegisters(Encoded);

impl WriteRegisters {
    /// Start a write at `start`, whose values are then added one by one
    pub fn builder(start: u16) -> WriteRegistersBuilder {
        WriteRegistersBuilder(Builder::new(start))
    }

    /// A write of `values` to consecutive registers from `start`
    ///
    /// Fails if there are no values, more than 123, or values for addresses past 0xFFFF. It
    /// stops at the first value that can't be written.
    pub fn try_new<I>(start: u16, values: I) -> Result<Self, InvalidRange>
    where
        I: IntoIterator<Item = u16>,
    {
        let mut builder = Self::builder(start);
        for value in values {
            builder.push(value)?;
        }
        builder.build()
    }

    pub(crate) fn range(&self) -> AddressRange {
        self.0.range.get()
    }

    /// Write the range and, if `level` shows them, the values to a log line
    pub(crate) fn log(&self, level: AppDecodeLevel, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let values = Registers::new(self.range(), self.0.values());
        write!(f, "{}", display_block(level, self.range(), values))
    }
}

impl Serialize for WriteRegisters {
    fn serialize(&self, cursor: &mut WriteCursor) -> Result<(), FormatError> {
        self.0.serialize(cursor)
    }
}

/// Collects the values of a [`WriteRegisters`]
#[derive(Clone, Debug)]
pub struct WriteRegistersBuilder(Builder);

impl WriteRegistersBuilder {
    /// Add the value for the next address
    ///
    /// Fails if the write already has 123 values or reaches address 0xFFFF. It then stays as it
    /// was, and can still be built.
    #[inline]
    pub fn push(&mut self, value: u16) -> Result<(), InvalidRange> {
        let next = self.0.next_count()?;
        let Builder { count, bytes, .. } = &mut self.0;
        let (registers, _) = bytes.as_chunks_mut();
        let register = registers.get_mut(usize::from(*count));
        *register.ok_or(too_many(MAX_WRITE_REGISTERS_COUNT))? = value.to_be_bytes();
        *count = next;
        Ok(())
    }

    /// The write of the values added, which fails if there are none
    #[inline]
    pub fn build(self) -> Result<WriteRegisters, InvalidRange> {
        self.0.build(write_registers_byte_count).map(WriteRegisters)
    }
}

/// The values of a write as they are sent, and the range they are for
#[derive(Clone, Copy)]
struct Encoded {
    range: LimitedRange,
    /// the values, then zeros
    bytes: [u8; MAX_VALUE_BYTES],
}

/// The range alone: the values may be sensitive
impl fmt::Debug for Encoded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.range.get())
    }
}

impl Encoded {
    /// Exactly the bytes that the values of the range take
    fn values(&self) -> &[u8] {
        let count = usize::from(self.range.byte_count());
        self.bytes.get(..count).unwrap_or_default()
    }
}

impl Serialize for Encoded {
    fn serialize(&self, cursor: &mut WriteCursor) -> Result<(), FormatError> {
        self.range.get().serialize(cursor)?;
        cursor.write_u8(self.range.byte_count())?;
        cursor.write_bytes(self.values())?;
        Ok(())
    }
}

/// A write whose values are still being added
#[derive(Clone)]
struct Builder {
    start: u16,
    count: u16,
    /// the values added, then zeros
    bytes: [u8; MAX_VALUE_BYTES],
}

/// The addresses alone: the values may be sensitive
impl fmt::Debug for Builder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "start: {}, count: {}", self.start, self.count)
    }
}

impl Builder {
    fn new(start: u16) -> Self {
        Self {
            start,
            count: 0,
            bytes: [0; MAX_VALUE_BYTES],
        }
    }

    /// The count with one more value, if there is an address for it
    #[inline]
    fn next_count(&self) -> Result<u16, InvalidRange> {
        let next = self.count.saturating_add(1);
        match self.start.checked_add(self.count) {
            Some(_) => Ok(next),
            None => Err(InvalidRange::AddressOverflow(self.start, next)),
        }
    }

    #[inline]
    fn build<F>(self, byte_count: F) -> Result<Encoded, InvalidRange>
    where
        F: FnOnce(u16) -> Result<u8, InvalidRange>,
    {
        let range = AddressRange::try_new(self.start, self.count)?;
        Ok(Encoded {
            range: LimitedRange::new(range, byte_count)?,
            bytes: self.bytes,
        })
    }
}

/// The error for the first value past `limit`: how many more would follow isn't known
fn too_many(limit: u16) -> InvalidRange {
    InvalidRange::CountTooLargeForType(usize::from(limit).saturating_add(1), limit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::traits::FormatError;
    use crate::app::types::UnitId;
    use crate::client::requests::write::WriteRequest;
    use crate::client::{Recorded, RequestDetails, Results};
    use crate::decode::DecodeLevel;
    use crate::frame::{FrameHeader, FrameWriter, FunctionField, TxId};

    /// The length of the frame `request` is formatted into with `header`
    fn frame_length(
        header: FrameHeader,
        request: &RequestDetails<Recorded>,
    ) -> Result<usize, FormatError> {
        let function = FunctionField::Valid(request.function());
        FrameWriter::new().format(header, function, request, DecodeLevel::nothing())
    }

    /// The most values each write carries: 1968 coils in 246 bytes, and 123 registers in 246 bytes,
    /// both in a PDU of 252 bytes
    fn largest_writes() -> [RequestDetails<Recorded>; 2] {
        let coils = WriteCoils::try_new(0, [true; 1968]).unwrap();
        let registers = WriteRegisters::try_new(0, [0; 123]).unwrap();
        [
            RequestDetails::WriteMultipleCoils(WriteRequest::new(coils, Results::new())),
            RequestDetails::WriteMultipleRegisters(WriteRequest::new(registers, Results::new())),
        ]
    }

    /// The limits are what keep every request that can be made within the largest PDU, 253 bytes
    #[test]
    fn the_largest_writes_fit_an_mbap_frame() {
        for request in largest_writes() {
            // the MBAP header is 7 bytes
            let header = FrameHeader::Tcp {
                unit_id: UnitId::new(1),
                tx_id: TxId::new(0),
            };
            assert_eq!(frame_length(header, &request), Ok(259));
        }
    }

    #[test]
    fn the_largest_writes_fit_an_rtu_frame() {
        for request in largest_writes() {
            // the unit address before the PDU and the CRC after it
            let header = FrameHeader::Rtu(UnitId::new(1));
            assert_eq!(frame_length(header, &request), Ok(255));
        }
    }

    #[test]
    fn a_write_needs_at_least_one_value() {
        assert_eq!(
            WriteRegisters::builder(0).build().unwrap_err(),
            InvalidRange::CountOfZero
        );
        assert_eq!(
            WriteCoils::try_new(7, []).unwrap_err(),
            InvalidRange::CountOfZero
        );
    }

    // catches a write made of the values that fit, and one that goes on past the first that doesn't
    #[test]
    fn values_that_do_not_all_fit_make_no_write() {
        let mut registers = 0..200;
        assert_eq!(
            WriteRegisters::try_new(0, registers.by_ref()).unwrap_err(),
            InvalidRange::CountTooLargeForType(124, 123)
        );
        assert_eq!(registers.next(), Some(124));
        let mut coils = core::iter::repeat_n(true, 4);
        assert_eq!(
            WriteCoils::try_new(0xFFFF, coils.by_ref()).unwrap_err(),
            InvalidRange::AddressOverflow(0xFFFF, 2)
        );
        assert_eq!(coils.count(), 2);
    }

    #[test]
    fn a_register_past_the_last_address_is_refused_when_it_is_added() {
        let mut registers = WriteRegisters::builder(0xFFFF);
        registers.push(0x1234).unwrap();
        assert_eq!(
            registers.push(0x5678),
            Err(InvalidRange::AddressOverflow(0xFFFF, 2))
        );
        assert_eq!(registers.build().unwrap().0.values(), &[0x12, 0x34]);
    }

    #[test]
    fn the_last_coil_fits_and_a_refused_one_leaves_the_padding_clear() {
        let mut coils = WriteCoils::builder(0xFFF7);
        for value in [true, false, true, false, true, false, true, false, true] {
            coils.push(value).unwrap();
        }
        assert_eq!(
            coils.push(true),
            Err(InvalidRange::AddressOverflow(0xFFF7, 10))
        );
        let write = coils.build().unwrap();
        assert_eq!(write.range(), AddressRange::try_new(0xFFF7, 9).unwrap());
        assert_eq!(write.0.values(), &[0x55, 1]);
    }

    #[test]
    fn a_full_write_is_still_complete_after_a_push_is_refused() {
        let mut registers = WriteRegisters::builder(1);
        for _ in 0..123 {
            registers.push(0x1234).unwrap();
        }
        assert_eq!(
            registers.push(1),
            Err(InvalidRange::CountTooLargeForType(124, 123))
        );
        let write = registers.build().unwrap();
        assert_eq!(write.range(), AddressRange::try_new(1, 123).unwrap());
        assert_eq!(write.0.values(), [0x12, 0x34].repeat(123));
        let mut coils = WriteCoils::builder(1);
        for _ in 0..1968 {
            coils.push(true).unwrap();
        }
        assert_eq!(
            coils.push(false),
            Err(InvalidRange::CountTooLargeForType(1969, 1968))
        );
        let write = coils.build().unwrap();
        assert_eq!(write.range(), AddressRange::try_new(1, 1968).unwrap());
        assert_eq!(write.0.values(), &[0xFF; 246]);
    }
}
