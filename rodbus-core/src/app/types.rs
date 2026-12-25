// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use core::fmt::Display;

use crate::app::bits::num_bytes_for_bits;
use crate::app::constants::limits::{
    MAX_READ_COILS_COUNT, MAX_READ_REGISTERS_COUNT, MAX_WRITE_COILS_COUNT,
    MAX_WRITE_REGISTERS_COUNT,
};
use crate::app::error::{AduParseError, InvalidRange};
use crate::decode::AppDecodeLevel;

use scursor::ReadCursor;

/// Modbus unit identifier, just a type-safe wrapper around `u8`
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd, Ord, Eq)]
pub struct UnitId {
    /// underlying raw value
    pub value: u8,
}

/// The contiguous addresses a request reads or writes: at least one, and none past 0xFFFF
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AddressRange {
    start: u16,
    count: u16,
}

/// A range within the limit of a function that carries its values in a counted block, and the
/// count of the bytes those values take, which the limit keeps within the byte that carries it
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct LimitedRange {
    range: AddressRange,
    byte_count: u8,
}

impl LimitedRange {
    /// The range of a request a client makes, once `byte_count` allows its count
    #[cfg_attr(all(test, rodbus_no_panic), no_panic::no_panic)]
    pub(crate) fn new<F>(range: AddressRange, byte_count: F) -> Result<Self, InvalidRange>
    where
        F: FnOnce(u16) -> Result<u8, InvalidRange>,
    {
        let byte_count = byte_count(range.count)?;
        Ok(Self { range, byte_count })
    }

    /// The range of a request a server received, whose count `byte_count` checks before its
    /// addresses are checked, so [`InvalidRange::AddressOverflow`] means the count was allowed
    pub(crate) fn received<F>(start: u16, count: u16, byte_count: F) -> Result<Self, InvalidRange>
    where
        F: FnOnce(u16) -> Result<u8, InvalidRange>,
    {
        let byte_count = byte_count(count)?;
        let range = AddressRange::try_new(start, count)?;
        Ok(Self { range, byte_count })
    }

    /// The range
    pub(crate) fn get(self) -> AddressRange {
        self.range
    }

    /// The count of the bytes the values of the range take
    pub(crate) fn byte_count(self) -> u8 {
        self.byte_count
    }
}

/// Specialized wrapper around an address
/// range only valid for ReadCoils / ReadDiscreteInputs
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReadBitsRange {
    inner: LimitedRange,
}

impl ReadBitsRange {
    /// The range of a read of coils or discrete inputs, of at most 2000
    // MODBUS Application Protocol Specification V1.1b3 6.1, 6.2
    pub fn new(range: AddressRange) -> Result<Self, InvalidRange> {
        let inner = LimitedRange::new(range, read_bits_byte_count)?;
        Ok(Self { inner })
    }

    /// The range of a read of coils or discrete inputs a server received
    pub(crate) fn received(start: u16, count: u16) -> Result<Self, InvalidRange> {
        let inner = LimitedRange::received(start, count, read_bits_byte_count)?;
        Ok(Self { inner })
    }

    /// retrieve the underlying [AddressRange]
    pub(crate) fn get(self) -> AddressRange {
        self.inner.get()
    }

    /// The count of the bytes the bits read pack into
    pub(crate) fn byte_count(self) -> u8 {
        self.inner.byte_count()
    }
}

/// Specialized wrapper around an `AddressRange`
/// only valid for ReadHoldingRegisters / ReadInputRegisters
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReadRegistersRange {
    inner: LimitedRange,
}

impl ReadRegistersRange {
    /// The range of a read of registers, of at most 125
    // MODBUS Application Protocol Specification V1.1b3 6.3, 6.4
    pub fn new(range: AddressRange) -> Result<Self, InvalidRange> {
        let inner = LimitedRange::new(range, read_registers_byte_count)?;
        Ok(Self { inner })
    }

    /// The range of a read of registers a server received
    pub(crate) fn received(start: u16, count: u16) -> Result<Self, InvalidRange> {
        let inner = LimitedRange::received(start, count, read_registers_byte_count)?;
        Ok(Self { inner })
    }

    /// Retrieve the underlying [AddressRange]
    pub(crate) fn get(self) -> AddressRange {
        self.inner.get()
    }

    /// The count of the bytes the registers read take
    pub(crate) fn byte_count(self) -> u8 {
        self.inner.byte_count()
    }
}

/// The validated range of a read, which tells the reads of bits and of registers apart
pub(crate) trait ReadRange: Copy {
    /// The values of a response, borrowed from its frame
    type Values<'a>: IntoIterator<Item: Display> + Copy;

    /// The addresses to read
    fn addresses(self) -> AddressRange;

    /// The values from a response's byte count and the bytes that follow it
    fn parse<'a>(self, cursor: &'a mut ReadCursor) -> Result<Self::Values<'a>, AduParseError>;
}

impl ReadRange for ReadBitsRange {
    type Values<'a> = Bits<'a>;

    fn addresses(self) -> AddressRange {
        self.get()
    }

    fn parse<'a>(self, cursor: &'a mut ReadCursor) -> Result<Self::Values<'a>, AduParseError> {
        Bits::parse_counted(self.get(), cursor)
    }
}

impl ReadRange for ReadRegistersRange {
    type Values<'a> = Registers<'a>;

    fn addresses(self) -> AddressRange {
        self.get()
    }

    fn parse<'a>(self, cursor: &'a mut ReadCursor) -> Result<Self::Values<'a>, AduParseError> {
        Registers::parse_counted(self.get(), cursor)
    }
}

/// The number of bytes `count` registers take, two each
pub(crate) fn num_bytes_for_registers(count: u16) -> usize {
    usize::from(count).saturating_mul(2)
}

/// The count of the bytes `count` coils or discrete inputs take, if one read may carry them
fn read_bits_byte_count(count: u16) -> Result<u8, InvalidRange> {
    limited_byte_count(count, MAX_READ_COILS_COUNT, num_bytes_for_bits(count))
}

/// The count of the bytes `count` registers take, if one read may carry them
fn read_registers_byte_count(count: u16) -> Result<u8, InvalidRange> {
    let num_bytes = num_bytes_for_registers(count);
    limited_byte_count(count, MAX_READ_REGISTERS_COUNT, num_bytes)
}

/// The count of the bytes `count` coils take, if one write may carry them
pub(crate) fn write_coils_byte_count(count: u16) -> Result<u8, InvalidRange> {
    limited_byte_count(count, MAX_WRITE_COILS_COUNT, num_bytes_for_bits(count))
}

/// The count of the bytes `count` registers take, if one write may carry them
pub(crate) fn write_registers_byte_count(count: u16) -> Result<u8, InvalidRange> {
    let num_bytes = num_bytes_for_registers(count);
    limited_byte_count(count, MAX_WRITE_REGISTERS_COUNT, num_bytes)
}

/// The byte count of `count` values that take `num_bytes`, for a function that carries at most
/// `limit` of them. Every limit keeps that within a byte, so a byte count that isn't is refused
/// for the quantity, as one past the limit is
fn limited_byte_count(count: u16, limit: u16, num_bytes: usize) -> Result<u8, InvalidRange> {
    let too_large = InvalidRange::CountTooLargeForType(count.into(), limit);
    if count > limit {
        return Err(too_large);
    }
    u8::try_from(num_bytes).map_err(|_| too_large)
}

/// Value and its address
///
/// Modbus messages that carry a block of values (read responses and write multiple requests)
/// encode a starting address and the values in address order, but not a per-value address.
/// The library computes `index` from the starting address and the value's position
/// as a convenience.
///
/// The values of a successful read are always in ascending, contiguous address order,
/// and contain exactly `range.count()` values starting at `range.start()`. A response
/// containing too few or too many values fails the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Indexed<T> {
    /// Address of the value
    pub index: u16,
    /// Associated value
    pub value: T,
}

/// The values of consecutive coils or discrete inputs, borrowed from the message that holds them
///
/// A server's handler gets them for a write of several coils. In rodbus-core, so does the sink of a
/// client's read. Each value is decoded as it is iterated over.
#[derive(Debug, Copy, Clone)]
pub struct Bits<'a> {
    range: AddressRange,
    /// eight bits to a byte, the first in the lowest bit: exactly the bytes the range needs
    bytes: &'a [u8],
}

/// The values of consecutive holding or input registers, borrowed from the message that holds them
///
/// A server's handler gets them for a write of several registers. In rodbus-core, so does the sink of a
/// client's read. Each value is decoded as it is iterated over.
#[derive(Debug, Copy, Clone)]
pub struct Registers<'a> {
    range: AddressRange,
    /// two bytes to a register, the high one first: exactly the bytes the range needs
    bytes: &'a [u8],
}

/// Iterates over [`Bits`] in ascending address order
#[derive(Debug, Clone)]
pub struct BitIterator<'a> {
    bytes: &'a [u8],
    addresses: AddressIterator,
    /// the position of the next bit in `bytes`
    pos: u16,
}

/// Iterates over [`Registers`] in ascending address order
#[derive(Debug, Clone)]
pub struct RegisterIterator<'a> {
    /// the values not yet yielded
    bytes: &'a [u8],
    addresses: AddressIterator,
}

impl core::fmt::Display for UnitId {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{:#04X}", self.value)
    }
}

/// The `len` bytes a block of values needs, after the byte count that precedes them (read
/// responses and writes of multiple values)
///
/// The count must match the bytes that follow it, then those bytes must be the length needed.
/// They are checked apart, so that [`AduParseError::InsufficientBytesForByteCount`] keeps its
/// meaning: the count and the bytes actually present disagree.
pub(crate) fn read_counted<'a>(
    cursor: &mut ReadCursor<'a>,
    len: usize,
) -> Result<&'a [u8], AduParseError> {
    let advertised = usize::from(cursor.read_u8()?);
    let remaining = cursor.remaining();
    if advertised != remaining {
        return Err(AduParseError::InsufficientBytesForByteCount(
            advertised, remaining,
        ));
    }
    let bytes = cursor.read_bytes(len)?;
    cursor.expect_empty()?;
    Ok(bytes)
}

impl<'a> Bits<'a> {
    /// The bits of `range` from `bytes`, which are exactly the ones they need
    pub(crate) fn new(range: AddressRange, bytes: &'a [u8]) -> Self {
        Self { range, bytes }
    }

    /// The bits of `range` from a block preceded by its byte count, as [`read_counted`] checks it
    pub(crate) fn parse_counted(
        range: AddressRange,
        cursor: &'a mut ReadCursor,
    ) -> Result<Self, AduParseError> {
        let bytes = read_counted(cursor, num_bytes_for_bits(range.count))?;
        Ok(Self::new(range, bytes))
    }

    /// The addresses of the values
    pub fn range(&self) -> AddressRange {
        self.range
    }

    /// Each value with its address, from the first
    pub fn iter(&self) -> BitIterator<'a> {
        BitIterator {
            bytes: self.bytes,
            addresses: self.range.iter(),
            pos: 0,
        }
    }
}

impl<'a> IntoIterator for Bits<'a> {
    type Item = Indexed<bool>;
    type IntoIter = BitIterator<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a> IntoIterator for &Bits<'a> {
    type Item = Indexed<bool>;
    type IntoIter = BitIterator<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a> Registers<'a> {
    /// The registers of `range` from `bytes`, which are exactly the ones they need
    pub(crate) fn new(range: AddressRange, bytes: &'a [u8]) -> Self {
        Self { range, bytes }
    }

    /// The registers of `range` from a block preceded by its byte count, as [`read_counted`]
    /// checks it
    pub(crate) fn parse_counted(
        range: AddressRange,
        cursor: &'a mut ReadCursor,
    ) -> Result<Self, AduParseError> {
        let bytes = read_counted(cursor, num_bytes_for_registers(range.count))?;
        Ok(Self::new(range, bytes))
    }

    /// The addresses of the values
    pub fn range(&self) -> AddressRange {
        self.range
    }

    /// Each value with its address, from the first
    pub fn iter(&self) -> RegisterIterator<'a> {
        RegisterIterator {
            bytes: self.bytes,
            addresses: self.range.iter(),
        }
    }
}

impl<'a> IntoIterator for Registers<'a> {
    type Item = Indexed<u16>;
    type IntoIter = RegisterIterator<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a> IntoIterator for &Registers<'a> {
    type Item = Indexed<u16>;
    type IntoIter = RegisterIterator<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// `range`, and each of its `values` on a line of its own if `level` shows them
pub(crate) fn display_block<I>(
    level: AppDecodeLevel,
    range: AddressRange,
    values: I,
) -> impl Display
where
    I: IntoIterator<Item: Display> + Clone,
{
    core::fmt::from_fn(move |f| {
        write!(f, "{range}")?;
        if level.values() {
            for x in values.clone() {
                write!(f, "\n{x}")?;
            }
        }
        Ok(())
    })
}

impl<'a> Iterator for BitIterator<'a> {
    type Item = Indexed<bool>;

    fn next(&mut self) -> Option<Self::Item> {
        let address = self.addresses.next()?;
        let byte = self.bytes.get(usize::from(self.pos / 8))?;
        let value = (*byte & (1 << (self.pos % 8))) != 0;
        // never wraps, since there are at most 65535 addresses, and a check here slows down the
        // loops that copy bits
        self.pos = self.pos.wrapping_add(1);
        Some(Indexed::new(address, value))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.addresses.size_hint()
    }
}

impl ExactSizeIterator for BitIterator<'_> {}

impl<'a> Iterator for RegisterIterator<'a> {
    type Item = Indexed<u16>;

    fn next(&mut self) -> Option<Self::Item> {
        let address = self.addresses.next()?;
        let (value, rest) = self.bytes.split_first_chunk()?;
        self.bytes = rest;
        Some(Indexed::new(address, u16::from_be_bytes(*value)))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.addresses.size_hint()
    }

    /// The same as the provided method, but both sides of the zip know their length, so nothing is
    /// checked for each register
    fn collect<B: FromIterator<Self::Item>>(self) -> B {
        let AddressIterator { next, left } = self.addresses;
        let (values, _) = self.bytes.as_chunks();
        (0..left)
            .zip(values)
            // wraps only after 0xFFFF, when none are left
            .map(|(i, value)| Indexed::new(next.wrapping_add(i), u16::from_be_bytes(*value)))
            .collect()
    }
}

impl ExactSizeIterator for RegisterIterator<'_> {}

impl<T> From<(u16, T)> for Indexed<T>
where
    T: Copy,
{
    fn from(tuple: (u16, T)) -> Self {
        let (index, value) = tuple;
        Self::new(index, value)
    }
}

pub(crate) fn coil_from_u16(value: u16) -> Result<bool, AduParseError> {
    match value {
        crate::app::constants::coil::ON => Ok(true),
        crate::app::constants::coil::OFF => Ok(false),
        _ => Err(AduParseError::UnknownCoilState(value)),
    }
}

pub(crate) fn coil_to_u16(value: bool) -> u16 {
    if value {
        crate::app::constants::coil::ON
    } else {
        crate::app::constants::coil::OFF
    }
}

impl AddressRange {
    /// The range of `count` addresses from `start`
    ///
    /// Fails with [`InvalidRange::CountOfZero`] if `count` is zero, or with
    /// [`InvalidRange::AddressOverflow`] if the range runs past address 0xFFFF.
    // no_panic can't mark a `const fn`: its proof is in the harnesses that call this
    pub const fn try_new(start: u16, count: u16) -> Result<Self, InvalidRange> {
        // the last address of the range
        let Some(last) = count.checked_sub(1) else {
            return Err(InvalidRange::CountOfZero);
        };

        if start.checked_add(last).is_none() {
            return Err(InvalidRange::AddressOverflow(start, count));
        }

        Ok(Self { start, count })
    }

    /// The first address
    pub const fn start(self) -> u16 {
        self.start
    }

    /// How many addresses the range holds, at least one
    pub const fn count(self) -> u16 {
        self.count
    }

    /// Converts to std::ops::Range
    pub fn to_std_range(self) -> core::ops::Range<usize> {
        let start = usize::from(self.start);
        start..start.saturating_add(usize::from(self.count))
    }

    pub(crate) fn iter(&self) -> AddressIterator {
        AddressIterator {
            next: self.start,
            left: self.count,
        }
    }
}

impl core::fmt::Display for AddressRange {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "start: {:#06X} qty: {}", self.start, self.count)
    }
}

/// The addresses of a range not yet yielded
#[derive(Debug, Clone)]
pub(crate) struct AddressIterator {
    next: u16,
    /// How many are left, never more than there are from `next` through 0xFFFF
    left: u16,
}

impl Iterator for AddressIterator {
    type Item = u16;

    fn next(&mut self) -> Option<Self::Item> {
        self.left = self.left.checked_sub(1)?;
        let address = self.next;
        // wraps only after 0xFFFF, when none are left
        self.next = address.wrapping_add(1);
        Some(address)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let left = usize::from(self.left);
        (left, Some(left))
    }
}

impl<T> Indexed<T> {
    /// Create a new indexed value
    pub fn new(index: u16, value: T) -> Self {
        Indexed { index, value }
    }
}

impl core::fmt::Display for Indexed<bool> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "idx: {:#06X} value: {}",
            self.index,
            i32::from(self.value)
        )
    }
}

impl core::fmt::Display for Indexed<u16> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "idx: {:#06X} value: {:#06X}", self.index, self.value)
    }
}

impl UnitId {
    /// Create a new UnitId
    pub fn new(value: u8) -> Self {
        Self { value }
    }

    /// Broadcast address (only in RTU)
    ///
    /// Nothing answers a broadcast, so once it is sent an RTU client waits the request's response
    /// timeout as the turnaround delay and then completes a write successfully with what it
    /// wrote; give broadcasts a short timeout, typically 100 to 200 ms. A read can't be broadcast,
    /// and one sent to this address fails with a response timeout. Over TCP, unit id 0 is an
    /// ordinary unit id.
    // the turnaround delay is MODBUS over Serial Line V1.02 2.4.1
    pub fn broadcast() -> Self {
        Self { value: 0x00 }
    }

    /// Returns true if the address is reserved in RTU mode
    ///
    /// Users should *not* use reserved addresses in RTU mode.
    pub fn is_rtu_reserved(&self) -> bool {
        self.value >= 248
    }
}

/// Create the default UnitId of `0xFF`
impl Default for UnitId {
    fn default() -> Self {
        Self { value: 0xFF }
    }
}

/// Generators and models for property tests
#[cfg(test)]
pub(crate) mod strategies {
    use core::ops::RangeInclusive;

    use proptest::prelude::*;

    use super::AddressRange;

    /// A valid range of a count from `counts`, often the least or the most, ending at the top of the address space, a little
    /// below it, or anywhere
    pub(crate) fn ranges(counts: RangeInclusive<u16>) -> impl Strategy<Value = AddressRange> {
        let (least, most) = (*counts.start(), *counts.end());
        let counts = prop_oneof![1 => Just(least), 1 => Just(most), 6 => counts];
        let gaps = prop_oneof![1 => Just(0u16), 2 => 0u16..=16, 2 => any::<u16>()];
        (counts, gaps).prop_map(|(count, gap)| {
            // the start of the range that ends at 0xFFFF, counted in u32
            let highest = 0x1_0000u32.checked_sub(u32::from(count)).unwrap();
            let start = u16::try_from(highest).unwrap().saturating_sub(gap);
            AddressRange::try_new(start, count).unwrap()
        })
    }

    /// A range of a count from `counts`, as [`ranges`] makes it, with a random value for each
    /// address
    pub(crate) fn values<T: Arbitrary>(
        counts: RangeInclusive<u16>,
    ) -> impl Strategy<Value = (u16, Vec<T>)> {
        ranges(counts).prop_flat_map(|range| {
            let values = prop::collection::vec(any::<T>(), usize::from(range.count));
            (Just(range.start), values)
        })
    }

    /// `bits` eight to a byte, the first in its lowest bit, and the last byte padded with zeros
    pub(crate) fn packed_bits(bits: &[bool]) -> Vec<u8> {
        let (bytes, last) = bits.as_chunks::<8>();
        bytes
            .iter()
            .map(<[bool; 8]>::as_slice)
            .chain(Some(last).filter(|last| !last.is_empty()))
            .map(|chunk| {
                chunk
                    .iter()
                    .rev()
                    .fold(0, |byte, &bit| (byte << 1) | u8::from(bit))
            })
            .collect()
    }

    /// `values` high byte first
    pub(crate) fn packed_registers(values: &[u16]) -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| [value / 256, value % 256])
            .map(|byte| u8::try_from(byte).unwrap())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use crate::app::bits::div_ceil;
    use crate::app::error::*;
    use crate::app::traits::Parse;

    use super::*;

    /// What checking a range for each function that limits its count gives, with the byte count of
    /// its values
    #[derive(Debug, PartialEq)]
    struct Limited {
        read_bits: Result<(AddressRange, u8), InvalidRange>,
        read_registers: Result<(AddressRange, u8), InvalidRange>,
        write_coils: Result<(AddressRange, u8), InvalidRange>,
        write_registers: Result<(AddressRange, u8), InvalidRange>,
    }

    /// What a range gives: its start and count, a client's request for each function, as a `std`
    /// range, and its addresses with the next two calls after the last
    #[derive(Debug, PartialEq)]
    struct Made {
        start: u16,
        count: u16,
        requested: Limited,
        std_range: core::ops::Range<usize>,
        addresses: Vec<u16>,
        after_the_last: [Option<u16>; 2],
    }

    /// What a start and count give: a range, a server's check of a request for each function that
    /// carries them, and a write's echo parsed from their four bytes
    #[derive(Debug, PartialEq)]
    struct Outcome {
        made: Result<Made, InvalidRange>,
        received: Limited,
        echoed: Result<AddressRange, AduParseError>,
        unparsed_bytes: usize,
    }

    /// The model of a range checked: its last address is counted in `u32`, so it can't wrap
    fn model_checked(start: u16, count: u16) -> Result<AddressRange, InvalidRange> {
        let Some(before_last) = count.checked_sub(1) else {
            return Err(InvalidRange::CountOfZero);
        };
        let last = u32::from(start)
            .checked_add(u32::from(before_last))
            .unwrap();
        if last > 0xFFFF {
            return Err(InvalidRange::AddressOverflow(start, count));
        }
        Ok(AddressRange { start, count })
    }

    /// The model of a range checked for a function that carries at most `limit` values: the
    /// count against the limit first
    fn model_limited(start: u16, count: u16, limit: u16) -> Result<AddressRange, InvalidRange> {
        if count > limit {
            return Err(InvalidRange::CountTooLargeForType(count.into(), limit));
        }
        model_checked(start, count)
    }

    /// The model of a range checked for a function that carries at most `limit` bits, with the
    /// count of the bytes they take, eight to a byte and the last one partial
    fn model_bits(start: u16, count: u16, limit: u16) -> Result<(AddressRange, u8), InvalidRange> {
        let bytes = div_ceil::<8>(usize::from(count));
        model_limited(start, count, limit).map(|range| (range, u8::try_from(bytes).unwrap()))
    }

    /// The model of a range checked for a function that carries at most `limit` registers, with
    /// the count of the bytes they take, two each
    fn model_registers(
        start: u16,
        count: u16,
        limit: u16,
    ) -> Result<(AddressRange, u8), InvalidRange> {
        let bytes = u32::from(count) * 2;
        model_limited(start, count, limit).map(|range| (range, u8::try_from(bytes).unwrap()))
    }

    // MODBUS Application Protocol Specification V1.1b3 6.1, 6.3, 6.11, 6.12 for the limits and
    // byte counts
    fn model_every_limit(start: u16, count: u16) -> Limited {
        Limited {
            read_bits: model_bits(start, count, 2000),
            read_registers: model_registers(start, count, 125),
            write_coils: model_bits(start, count, 1968),
            write_registers: model_registers(start, count, 123),
        }
    }

    fn model(start: u16, count: u16) -> Outcome {
        let first = u32::from(start);
        let end = first.checked_add(u32::from(count)).unwrap();
        let std_end = usize::from(start).checked_add(usize::from(count)).unwrap();
        let checked = model_checked(start, count);
        Outcome {
            made: checked.map(|_| Made {
                start,
                count,
                requested: model_every_limit(start, count),
                std_range: usize::from(start)..std_end,
                addresses: (first..end)
                    .map(|address| u16::try_from(address).unwrap())
                    .collect(),
                after_the_last: [None, None],
            }),
            received: model_every_limit(start, count),
            // decoded big-endian; one that isn't valid can't equal the request's
            echoed: checked.map_err(|_| AduParseError::ReplyEchoMismatch),
            unparsed_bytes: 0,
        }
    }

    fn made(range: AddressRange) -> Made {
        let limited = |x: LimitedRange| (x.get(), x.byte_count());
        let mut iterator = range.iter();
        let addresses = iterator.by_ref().collect();
        Made {
            start: range.start(),
            count: range.count(),
            requested: Limited {
                read_bits: ReadBitsRange::new(range).map(|x| limited(x.inner)),
                read_registers: ReadRegistersRange::new(range).map(|x| limited(x.inner)),
                write_coils: LimitedRange::new(range, write_coils_byte_count).map(limited),
                write_registers: LimitedRange::new(range, write_registers_byte_count).map(limited),
            },
            std_range: range.to_std_range(),
            addresses,
            after_the_last: [iterator.next(), iterator.next()],
        }
    }

    fn received(start: u16, count: u16) -> Limited {
        let limited = |x: LimitedRange| (x.get(), x.byte_count());
        Limited {
            read_bits: ReadBitsRange::received(start, count).map(|x| limited(x.inner)),
            read_registers: ReadRegistersRange::received(start, count).map(|x| limited(x.inner)),
            write_coils: LimitedRange::received(start, count, write_coils_byte_count).map(limited),
            write_registers: LimitedRange::received(start, count, write_registers_byte_count)
                .map(limited),
        }
    }

    fn outcome(start: u16, count: u16) -> Outcome {
        let [start_hi, start_lo] = start.to_be_bytes();
        let [count_hi, count_lo] = count.to_be_bytes();
        let bytes = [start_hi, start_lo, count_hi, count_lo];
        let mut cursor = ReadCursor::new(&bytes);
        let echoed = AddressRange::parse(&mut cursor);
        Outcome {
            made: AddressRange::try_new(start, count).map(made),
            received: received(start, count),
            echoed,
            unparsed_bytes: cursor.remaining(),
        }
    }

    /// `start` and `count` give what the model says
    fn check(start: u16, count: u16) {
        assert_eq!(outcome(start, count), model(start, count));
    }

    #[test]
    fn ranges_at_the_edges_behave_as_modelled() {
        for (start, count) in [
            // addresses in order, to the last address; none, and past the last, refused
            (0, 3),
            (0xFFFF, 1),
            (0xFFFE, 2),
            (7, 0),
            (0xFFFF, 2),
            // the largest count; a count of zero from the first address; a start and count whose
            // bytes all differ
            (0, 0xFFFF),
            (0, 0),
            (0x1234, 0x0056),
            // the largest count from the last address
            (0xFFFF, 0xFFFF),
            // MODBUS Application Protocol Specification V1.1b3 6.1-6.4, 6.11, 6.12: each limit
            // and one past it; past its limit and past 0xFFFF, refused for its count
            (0, 2000),
            (0, 2001),
            (0, 125),
            (0, 126),
            (0, 1968),
            (0, 1969),
            (0, 123),
            (0, 124),
            (0xFFF0, 2001),
            (0xFFF0, 126),
            (0xFFF0, 1969),
            (0xFFF0, 124),
        ] {
            check(start, count);
        }
    }

    #[test]
    fn the_count_of_addresses_left_is_exact() {
        let mut iterator = AddressRange::try_new(0xFFFE, 2).unwrap().iter();
        assert_eq!(iterator.size_hint(), (2, Some(2)));
        assert_eq!(iterator.next(), Some(0xFFFE));
        assert_eq!(iterator.size_hint(), (1, Some(1)));
        assert_eq!(iterator.next(), Some(0xFFFF));
        assert_eq!(iterator.size_hint(), (0, Some(0)));
        assert_eq!(iterator.next(), None);
        assert_eq!(iterator.size_hint(), (0, Some(0)));
    }

    #[test]
    fn correctly_iterates_over_low_order_bits() {
        check_bits(
            AddressRange::try_new(1, 3).unwrap(),
            &[0x03],
            &[
                Indexed::new(1, true),
                Indexed::new(2, true),
                Indexed::new(3, false),
            ],
        );
    }

    #[test]
    fn correctly_iterates_over_registers() {
        check_registers(
            AddressRange::try_new(1, 2).unwrap(),
            &[0xFF, 0xFF, 0x01, 0xCC],
            &[Indexed::new(1, 0xFFFF), Indexed::new(2, 0x01CC)],
        );
    }

    #[test]
    fn broadcast_address() {
        assert_eq!(UnitId::broadcast(), UnitId::new(0x00));
    }

    #[test]
    fn rtu_reserved_address() {
        assert!(UnitId::new(248).is_rtu_reserved());
        assert!(UnitId::new(255).is_rtu_reserved());
        assert!(!UnitId::new(41).is_rtu_reserved());
    }

    #[test]
    fn bits_across_a_byte_boundary() {
        // ten bits from 0xFFF0; the padding bits of the last byte are set but not read
        let expected: Vec<_> = [
            true, false, false, false, false, false, false, true, false, true,
        ]
        .into_iter()
        .zip(0xFFF0..)
        .map(|(value, address)| Indexed::new(address, value))
        .collect();
        check_bits(
            AddressRange::try_new(0xFFF0, 10).unwrap(),
            &[0b1000_0001, 0b1111_1110],
            &expected,
        );
    }

    /// `values` yields `expected` and stays exhausted after it, its exact size hint counting down to
    /// zero
    fn check_iteration<T, I>(mut values: I, expected: &[Indexed<T>])
    where
        T: Copy + PartialEq + core::fmt::Debug,
        I: ExactSizeIterator<Item = Indexed<T>> + Clone,
    {
        assert_eq!(values.clone().collect::<Vec<_>>(), expected);
        for (remaining, value) in (1..=expected.len()).rev().zip(expected) {
            assert_eq!(values.size_hint(), (remaining, Some(remaining)));
            assert_eq!(values.next(), Some(*value));
        }
        assert_eq!(values.size_hint(), (0, Some(0)));
        assert_eq!(values.next(), None);
        assert_eq!(values.next(), None);
        assert_eq!(values.size_hint(), (0, Some(0)));
    }

    /// The byte count of `bytes`, then `bytes`
    fn counted(bytes: &[u8]) -> Vec<u8> {
        let count = u8::try_from(bytes.len()).unwrap();
        [&[count], bytes].concat()
    }

    /// `parse` fails on `bytes` without their last byte, and with a byte added, with a byte count
    /// that matches
    fn check_length_errors(
        bytes: &[u8],
        parse: impl Fn(&mut ReadCursor) -> Result<(), AduParseError>,
    ) {
        let (_, short) = bytes.split_last().unwrap();
        assert_eq!(
            parse(&mut ReadCursor::new(&counted(short))),
            Err(AduParseError::InsufficientBytes)
        );
        let long: Vec<u8> = bytes.iter().copied().chain([0xFF]).collect();
        assert_eq!(
            parse(&mut ReadCursor::new(&counted(&long))),
            Err(AduParseError::TrailingBytes(1))
        );
    }

    /// The bits of `range` parsed from exactly the `bytes` they need are `expected`
    fn check_bits(range: AddressRange, bytes: &[u8], expected: &[Indexed<bool>]) {
        let block = counted(bytes);
        let mut cursor = ReadCursor::new(&block);
        check_iteration(
            Bits::parse_counted(range, &mut cursor).unwrap().iter(),
            expected,
        );
        check_length_errors(bytes, |cursor| {
            Bits::parse_counted(range, cursor).map(|_| ())
        });
    }

    /// The registers of `range` parsed from exactly the `bytes` they need are `expected`
    fn check_registers(range: AddressRange, bytes: &[u8], expected: &[Indexed<u16>]) {
        let block = counted(bytes);
        let mut cursor = ReadCursor::new(&block);
        check_iteration(
            Registers::parse_counted(range, &mut cursor).unwrap().iter(),
            expected,
        );
        check_length_errors(bytes, |cursor| {
            Registers::parse_counted(range, cursor).map(|_| ())
        });
    }

    #[test]
    fn a_full_read_up_to_the_last_address_is_collected() {
        let range = AddressRange::try_new(0xFFFF - 124, 125).unwrap();
        let bytes: Vec<u8> = (0..125u16).flat_map(u16::to_be_bytes).collect();
        let registers: Vec<_> = Registers::new(range, &bytes).iter().collect();
        let expected: Vec<_> = (0xFFFF - 124..=0xFFFF)
            .zip(0..)
            .map(Indexed::from)
            .collect();
        assert_eq!(registers, expected);
    }

    mod properties {
        use proptest::prelude::*;

        use super::*;

        /// The address `offset` values past `start`, counted in `u32`
        fn address(start: u16, offset: usize) -> u16 {
            let address = u32::from(start)
                .checked_add(u32::try_from(offset).unwrap())
                .unwrap();
            u16::try_from(address).unwrap()
        }

        /// The bits of `range` from `bytes`: each byte holds eight, the first in its lowest bit
        fn model_bits(range: AddressRange, bytes: &[u8]) -> Vec<Indexed<bool>> {
            bytes
                .iter()
                .flat_map(|byte| (0..8).map(move |bit| (byte >> bit) & 1 == 1))
                .take(range.count.into())
                .enumerate()
                .map(|(offset, value)| Indexed::new(address(range.start, offset), value))
                .collect()
        }

        /// The registers of `range` from `bytes`: each pair of bytes holds one, high byte first
        fn model_registers(range: AddressRange, bytes: &[u8]) -> Vec<Indexed<u16>> {
            bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&[high, low]| (u16::from(high) << 8) | u16::from(low))
                .take(range.count.into())
                .enumerate()
                .map(|(offset, value)| Indexed::new(address(range.start, offset), value))
                .collect()
        }

        /// A range of a count from `counts`, and as many random bytes as its values need at
        /// `bits_per_value` each
        fn ranges_and_bytes(
            counts: core::ops::RangeInclusive<u16>,
            bits_per_value: usize,
        ) -> impl Strategy<Value = (AddressRange, Vec<u8>)> {
            strategies::ranges(counts).prop_flat_map(move |range| {
                let bits = usize::from(range.count)
                    .checked_mul(bits_per_value)
                    .unwrap();
                let bytes = prop::collection::vec(any::<u8>(), div_ceil::<8>(bits));
                (Just(range), bytes)
            })
        }

        /// The limits of MODBUS Application Protocol Specification V1.1b3 6.1, 6.3, 6.11 and
        /// 6.12, each with the counts one below and one above it
        static LIMITS_AND_NEIGHBORS: [u16; 11] =
            [122, 123, 124, 125, 126, 1967, 1968, 1969, 1999, 2000, 2001];

        /// Any count, or one of the limits or around them
        fn counts() -> impl Strategy<Value = u16> {
            prop_oneof![
                any::<u16>(),
                0..=2100u16,
                Just(0),
                prop::sample::select(&LIMITS_AND_NEIGHBORS[..]),
            ]
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(1024))]

            // starts biased to the top of the address space, counts to the limits and around them
            #[test]
            fn any_start_and_count_behave_as_modelled(
                (start, count) in counts().prop_flat_map(|count| {
                    // the ranges that end with the last address, and one address earlier and later
                    let last = 0u16.wrapping_sub(count);
                    let near = last.saturating_sub(1)..=last.saturating_add(1);
                    let start = prop_oneof![any::<u16>(), 0xFF00..=u16::MAX, Just(0), near];
                    (start, Just(count))
                }),
            ) {
                check(start, count);
            }
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(256))]

            // MODBUS Application Protocol Specification V1.1b3 6.1, 6.2
            #[test]
            fn bits_are_read_from_the_lowest_bit_of_each_byte_first(
                (range, bytes) in ranges_and_bytes(1..=2000, 1),
            ) {
                check_bits(range, &bytes, &model_bits(range, &bytes));
            }

            // MODBUS Application Protocol Specification V1.1b3 6.3, 6.4
            #[test]
            fn registers_are_read_big_endian(
                (range, bytes) in ranges_and_bytes(1..=125, 16),
            ) {
                check_registers(range, &bytes, &model_registers(range, &bytes));
            }

            #[test]
            fn the_registers_not_yet_yielded_are_collected(
                (range, bytes) in ranges_and_bytes(1..=125, 16),
                yielded in 0..=126usize,
            ) {
                let mut registers = Registers::new(range, &bytes).iter();
                registers.by_ref().take(yielded).for_each(drop);
                let expected: Vec<_> = model_registers(range, &bytes)
                    .into_iter()
                    .skip(yielded)
                    .collect();
                prop_assert_eq!(registers.collect::<Vec<_>>(), expected);
            }
        }
    }
}
