// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use alloc::vec::Vec;

use crate::app::error::{InvalidRange, InvalidRequest, RequestError};
use crate::app::function::FunctionCode;
use crate::app::traits::{FormatError, Serialize};
use crate::app::types::{
    write_coils_byte_count, write_registers_byte_count, AddressIterator, AddressRange, Indexed,
    LimitedRange,
};
use crate::client::Complete;
use crate::decode::AppDecodeLevel;

use scursor::{ReadCursor, WriteCursor};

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

pub(crate) struct WriteMultipleIterator<'a, T> {
    addresses: AddressIterator,
    values: core::slice::Iter<'a, T>,
}

impl<T> WriteMultiple<T> {
    /// The `values` to write to consecutive addresses from `start`
    ///
    /// Fails if there are no values, more than 65535, or values for addresses past 0xFFFF.
    pub fn try_new(start: u16, values: Vec<T>) -> Result<Self, InvalidRequest> {
        let count = match u16::try_from(values.len()) {
            Ok(x) => x,
            Err(_) => return Err(InvalidRequest::CountTooBigForU16(values.len())),
        };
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
        write!(f, "{}", self.range())?;
        if level.data_values() {
            for x in self.iter() {
                write!(f, "\n{x}")?;
            }
        }
        Ok(())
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

/// A write of multiple values, and the sink its response completes
pub(crate) struct MultipleWriteRequest<T, P> {
    pub(crate) request: LimitedWrite<T>,
    sink: P,
}

impl<T, P> MultipleWriteRequest<T, P>
where
    LimitedWrite<T>: Serialize,
    P: Complete<Result<AddressRange, RequestError>>,
{
    pub(crate) fn new(request: LimitedWrite<T>, sink: P) -> Self {
        Self { request, sink }
    }

    pub(crate) fn serialize(&self, cursor: &mut WriteCursor) -> Result<(), FormatError> {
        self.request.serialize(cursor)
    }

    pub(crate) fn fail(self, err: RequestError) {
        self.sink.complete(Err(err));
    }

    /// Complete a write that nothing answers, a broadcast, with the range it wrote
    pub(crate) fn complete_unanswered(self) {
        self.sink.complete(Ok(self.request.range()));
    }

    /// Complete the request with what its response echoes, or the error in it, which is also
    /// returned
    pub(crate) fn handle_response(
        self,
        cursor: ReadCursor,
        function: FunctionCode,
        decode: AppDecodeLevel,
    ) -> Result<(), RequestError> {
        super::complete_echo(self.sink, cursor, self.request.range(), function, decode)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::types::UnitId;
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
            RequestDetails::WriteMultipleCoils(MultipleWriteRequest::new(
                LimitedWrite::coils(coils).unwrap(),
                Results::new(),
            )),
            RequestDetails::WriteMultipleRegisters(MultipleWriteRequest::new(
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
            Err(InvalidRequest::CountTooBigForU16(65536))
        );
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
