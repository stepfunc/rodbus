// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use alloc::vec::Vec;

use crate::app::error::InvalidRange;
use crate::app::types::{
    display_block, write_coils_byte_count, write_registers_byte_count, AddressIterator,
    AddressRange, Indexed, LimitedRange,
};
use crate::decode::AppDecodeLevel;

/// Collection of values and starting address
///
/// Used when making write multiple coil/register requests
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteMultiple<T> {
    /// starting address, with a count of the values' length
    range: AddressRange,
    /// vector of values
    values: Vec<T>,
}

#[derive(Clone)]
pub(crate) struct WriteMultipleIterator<'a, T> {
    addresses: AddressIterator,
    values: core::slice::Iter<'a, T>,
}

impl<T> WriteMultiple<T> {
    /// The `values` to write to consecutive addresses from `start`
    ///
    /// Fails if there are no values, more than 65535, or values for addresses past 0xFFFF.
    pub fn try_new(start: u16, values: Vec<T>) -> Result<Self, InvalidRange> {
        let count = u16::try_from(values.len())
            .map_err(|_| InvalidRange::CountTooLargeForType(values.len(), u16::MAX))?;
        let range = AddressRange::try_new(start, count)?;
        Ok(Self { range, values })
    }
}

impl<T> Iterator for WriteMultipleIterator<'_, T>
where
    T: Copy,
{
    type Item = Indexed<T>;

    fn next(&mut self) -> Option<Self::Item> {
        let value = *self.values.next()?;
        Some(Indexed::new(self.addresses.next()?, value))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.values.size_hint()
    }
}

impl<T: Copy> ExactSizeIterator for WriteMultipleIterator<'_, T> {}

/// The values of a [`WriteMultiple`] with its range checked against the limit of its function,
/// the only form a request is made from
pub struct LimitedWrite<T> {
    /// the range of the [`WriteMultiple`], whose count is the number of values
    range: LimitedRange,
    values: Vec<T>,
}

/// The range alone: the values may be sensitive
impl<T> core::fmt::Debug for LimitedWrite<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("LimitedWrite")
            .field("range", &self.range())
            .finish_non_exhaustive()
    }
}

impl<T> LimitedWrite<T> {
    /// The range written
    pub(crate) fn range(&self) -> AddressRange {
        self.range.get()
    }

    /// The count of the bytes the values take
    pub(crate) fn byte_count(&self) -> u8 {
        self.range.byte_count()
    }

    /// The values written, one for each address of the range
    pub(crate) fn values(&self) -> &[T] {
        &self.values
    }

    /// The values written, each with its address
    pub(crate) fn iter(&self) -> WriteMultipleIterator<'_, T> {
        WriteMultipleIterator {
            addresses: self.range.get().iter(),
            values: self.values.iter(),
        }
    }
}

impl<T: Copy> LimitedWrite<T>
where
    Indexed<T>: core::fmt::Display,
{
    /// Write the range and, if `level` shows them, the values to a log line
    pub(crate) fn log(
        &self,
        level: AppDecodeLevel,
        f: &mut core::fmt::Formatter<'_>,
    ) -> core::fmt::Result {
        write!(f, "{}", display_block(level, self.range(), self.iter()))
    }
}

impl LimitedWrite<bool> {
    /// A write of multiple coils, of at most 1968
    // MODBUS Application Protocol Specification V1.1b3 6.11
    pub fn coils(write: WriteMultiple<bool>) -> Result<Self, InvalidRange> {
        Ok(Self {
            range: LimitedRange::new(write.range, write_coils_byte_count)?,
            values: write.values,
        })
    }
}

impl LimitedWrite<u16> {
    /// A write of multiple registers, of at most 123
    // MODBUS Application Protocol Specification V1.1b3 6.12
    pub fn registers(write: WriteMultiple<u16>) -> Result<Self, InvalidRange> {
        Ok(Self {
            range: LimitedRange::new(write.range, write_registers_byte_count)?,
            values: write.values,
        })
    }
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
        let coils = WriteMultiple::try_new(0, vec![true; 1968]).unwrap();
        let registers = WriteMultiple::try_new(0, vec![0u16; 123]).unwrap();
        [
            RequestDetails::WriteMultipleCoils(WriteRequest::new(
                LimitedWrite::coils(coils).unwrap(),
                Results::new(),
            )),
            RequestDetails::WriteMultipleRegisters(WriteRequest::new(
                LimitedWrite::registers(registers).unwrap(),
                Results::new(),
            )),
        ]
    }

    /// The limits are what keep every request that can be made within the largest PDU, 253 bytes
    #[test]
    fn the_largest_writes_fit_an_mbap_frame() {
        for request in largest_writes() {
            // the MBAP header is 7 bytes
            let header = FrameHeader::new_tcp_header(UnitId::new(1), TxId::new(0));
            assert_eq!(frame_length(header, &request), Ok(259));
        }
    }

    #[test]
    fn the_largest_writes_fit_an_rtu_frame() {
        for request in largest_writes() {
            // the unit address before the PDU and the CRC after it
            let header =
                FrameHeader::new_rtu_header(crate::frame::FrameDestination::UnitId(UnitId::new(1)));
            assert_eq!(frame_length(header, &request), Ok(255));
        }
    }

    #[test]
    fn more_than_65535_values_are_rejected_with_their_count() {
        assert_eq!(
            WriteMultiple::try_new(0, vec![0u16; 65535]).map(|write| write.range.count()),
            Ok(65535)
        );
        assert_eq!(
            WriteMultiple::try_new(0, vec![0u16; 65536]),
            Err(InvalidRange::CountTooLargeForType(65536, 65535))
        );
    }

    // catches a write that gives another error than a read of the same range
    #[test]
    fn no_values_and_values_past_the_last_address_are_rejected_as_for_a_read() {
        for (start, count) in [(7, 0), (0xFFFF, 2)] {
            let read = AddressRange::try_new(start, count).unwrap_err();
            let write = WriteMultiple::try_new(start, vec![0u16; count.into()]);
            assert_eq!(write, Err(read));
        }
    }

    #[test]
    fn values_at_the_top_of_the_address_space() {
        let request = WriteMultiple::try_new(0xFFFE, vec![0x1234u16, 0x5678]).unwrap();
        let request = LimitedWrite::registers(request).unwrap();
        let mut values = request.iter();
        assert_eq!(values.size_hint(), (2, Some(2)));
        assert_eq!(values.next(), Some(Indexed::new(0xFFFE, 0x1234)));
        assert_eq!(values.size_hint(), (1, Some(1)));
        assert_eq!(values.next(), Some(Indexed::new(0xFFFF, 0x5678)));
        assert_eq!(values.size_hint(), (0, Some(0)));
        assert_eq!(values.next(), None);
        assert_eq!(values.next(), None);
        assert_eq!(values.size_hint(), (0, Some(0)));
    }
}
