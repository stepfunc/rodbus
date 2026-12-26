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
    use proptest::prelude::*;

    use super::*;
    use crate::app::traits::FormatError;
    use crate::app::types::strategies::{packed_bits, packed_registers};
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
        FrameWriter::new().format_and_log(header, function, request, DecodeLevel::nothing())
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

    /// A start, often near the last address or about `limit` before the end, and a few values, or about
    /// `limit` of them, or many more
    fn starts_and_values<T: Arbitrary>(limit: u16) -> impl Strategy<Value = (u16, Vec<T>)> {
        let most = usize::from(limit);
        let around = most..=most.saturating_add(2);
        let count = prop_oneof![1..=20usize, around, Just(most.saturating_add(100))];
        let values = count.prop_flat_map(|count| prop::collection::vec(any::<T>(), count));
        let last = 0u16.wrapping_sub(limit);
        let near = last.saturating_sub(1)..=last.saturating_add(1);
        (prop_oneof![any::<u16>(), 0xFFF0..=u16::MAX, near], values)
    }

    /// Whether `err` is why a write from `start` with `room` values has none for another: it's full, or at
    /// the last address, or both
    fn is_refusal(err: InvalidRange, start: u16, room: usize, limit: u16) -> bool {
        let next = u16::try_from(room).unwrap().saturating_add(1);
        let at_the_end = start.checked_add(next.saturating_sub(1)).is_none();
        next > limit && err == InvalidRange::CountTooLargeForType(next.into(), limit)
            || at_the_end && err == InvalidRange::AddressOverflow(start, next)
    }

    /// What a builder answered to each value, and what it built then
    type Built = (Vec<Result<(), InvalidRange>>, Encoded);

    /// Check what became of `values` written from `start`: in a builder that was offered all of them, and
    /// in a write `made` of all of them, with how many of them it left
    fn check<T>(
        (start, values): (u16, &[T]),
        limit: u16,
        packed: fn(&[T]) -> Vec<u8>,
        (answers, built): Built,
        (made, left): (Result<Encoded, InvalidRange>, usize),
    ) {
        let addresses = usize::from(u16::MAX.abs_diff(start)).saturating_add(1);
        let room = values.len().min(limit.into()).min(addresses);
        let (added, refused) = answers.split_at_checked(room).unwrap();
        assert!(added.iter().all(Result::is_ok));
        // a refused value changes nothing, so the next is refused as well
        let is_refusal = |err| is_refusal(err, start, room, limit);
        assert!(refused.iter().all(|x| is_refusal(x.unwrap_err())));

        let count = u16::try_from(room).unwrap();
        assert_eq!(
            built.range.get(),
            AddressRange::try_new(start, count).unwrap()
        );
        assert_eq!(built.values(), packed(&values[..room]));

        assert_eq!(left, refused.len().saturating_sub(1));
        match made {
            Ok(made) => {
                assert!(refused.is_empty());
                assert_eq!(made.range.get(), built.range.get());
                assert_eq!(made.values(), built.values());
            }
            Err(err) => assert!(is_refusal(err)),
        }
    }

    // both catch a limit that is off by one, a value that is cut off rather than refused, one that is
    // refused too late to leave the write as it was, and values packed in the wrong place
    proptest! {
        #[test]
        fn coils_are_added_until_one_has_no_room((start, values) in starts_and_values(1968)) {
            let mut builder = WriteCoils::builder(start);
            let answers = values.iter().map(|x| builder.push(*x)).collect();
            let mut left = values.iter().copied();
            let made = WriteCoils::try_new(start, left.by_ref()).map(|x| x.0);
            let built = (answers, builder.build().unwrap().0);
            check((start, &values), 1968, packed_bits, built, (made, left.count()));
        }

        #[test]
        fn registers_are_added_until_one_has_no_room((start, values) in starts_and_values(123)) {
            let mut builder = WriteRegisters::builder(start);
            let answers = values.iter().map(|x| builder.push(*x)).collect();
            let mut left = values.iter().copied();
            let made = WriteRegisters::try_new(start, left.by_ref()).map(|x| x.0);
            let built = (answers, builder.build().unwrap().0);
            check((start, &values), 123, packed_registers, built, (made, left.count()));
        }
    }
}
