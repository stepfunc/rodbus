// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use rodbus_core::app::constants::limits::{MAX_WRITE_COILS_COUNT, MAX_WRITE_REGISTERS_COUNT};
use rodbus_core::app::{AddressRange, InvalidRange};
use rodbus_core::client::{WriteCoils, WriteRegisters};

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

    /// Whether one request can carry the values, of which its function allows at most `limit`
    pub(crate) fn check_limit(&self, limit: u16) -> Result<(), InvalidRange> {
        if self.range.count() > limit {
            return Err(InvalidRange::CountTooLargeForType(self.values.len(), limit));
        }
        Ok(())
    }
}

impl WriteMultiple<bool> {
    /// The write as the core sends it
    pub(crate) fn encode(self) -> Result<WriteCoils, InvalidRange> {
        // the core stops at the first value past the limit, so only here is their count known
        self.check_limit(MAX_WRITE_COILS_COUNT)?;
        WriteCoils::try_new(self.range.start(), self.values)
    }
}

impl WriteMultiple<u16> {
    /// The write as the core sends it
    pub(crate) fn encode(self) -> Result<WriteRegisters, InvalidRange> {
        // as for coils
        self.check_limit(MAX_WRITE_REGISTERS_COUNT)?;
        WriteRegisters::try_new(self.range.start(), self.values)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn more_than_65535_values_are_rejected_with_their_count() {
        assert_eq!(
            WriteMultiple::try_new(0, vec![0u16; 65535]).map(|write| write.range.count()),
            Ok(65535)
        );
        for count in [65536, 70000] {
            assert_eq!(
                WriteMultiple::try_new(0, vec![0u16; count]),
                Err(InvalidRange::CountTooLargeForType(count, 65535))
            );
        }
    }

    #[test]
    fn no_values_and_values_past_the_last_address_are_rejected() {
        assert_eq!(
            WriteMultiple::<u16>::try_new(7, vec![]),
            Err(InvalidRange::CountOfZero)
        );
        assert_eq!(
            WriteMultiple::try_new(0xFFFF, vec![0u16; 2]),
            Err(InvalidRange::AddressOverflow(0xFFFF, 2))
        );
    }

    // catches the core's error passed on, which stops counting one past the limit
    #[test]
    fn a_write_past_its_limit_is_refused_with_the_count_of_all_its_values() {
        let coils = WriteMultiple::try_new(0, vec![true; 3000]).unwrap();
        assert_eq!(
            coils.encode().unwrap_err(),
            InvalidRange::CountTooLargeForType(3000, 1968)
        );
        let registers = WriteMultiple::try_new(0, vec![7u16; 200]).unwrap();
        assert_eq!(
            registers.encode().unwrap_err(),
            InvalidRange::CountTooLargeForType(200, 123)
        );
    }
}
