// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use alloc::boxed::Box;
use alloc::vec;
use core::fmt;
use core::iter::from_fn;

use scursor::ReadCursor;

use crate::app::error::AduParseError;
use crate::app::types::{Bits, Indexed, Registers};
use crate::client::read_set::set::{Block, ReadSet, ReadTable};
use crate::client::requests::read::log_response;
use crate::decode::AppDecodeLevel;

/// One value of a [`ReadSet`], with its address
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadSetValue {
    /// A coil
    Coil(Indexed<bool>),
    /// A discrete input
    DiscreteInput(Indexed<bool>),
    /// A holding register
    HoldingRegister(Indexed<u16>),
    /// An input register
    InputRegister(Indexed<u16>),
}

/// The response to one request of a run of a [`ReadSet`], borrowed from the message that holds it
///
/// It gives only the values that were added to the set, not those that the request read on the way
/// from one address to the next.
#[derive(Clone, Copy)]
pub struct ReadSetResponse<'a> {
    set: &'a ReadSet,
    request: Block,
    values: Values<Bits<'a>, Registers<'a>>,
}

/// Everything that a request read, or an iterator over it
#[derive(Clone, Copy)]
enum Values<B, R> {
    Bits(B),
    Registers(R),
}

/// The values that were added to the set
impl fmt::Debug for ReadSetResponse<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl<'a> ReadSetResponse<'a> {
    /// Parse and log the response to `request` of `set`, as the response to any read
    pub(crate) fn parse(
        set: &'a ReadSet,
        request: Block,
        cursor: &'a mut ReadCursor,
        decode: AppDecodeLevel,
    ) -> Result<Self, AduParseError> {
        let Block { table, range } = request;
        let values = if table.is_bits() {
            let values = Bits::parse_counted(range, cursor)?;
            log_response(decode, table.function(), range, values);
            Values::Bits(values)
        } else {
            let values = Registers::parse_counted(range, cursor)?;
            log_response(decode, table.function(), range, values);
            Values::Registers(values)
        };
        Ok(Self {
            set,
            request,
            values,
        })
    }

    /// Each value in ascending address order, from the first
    // `use` leaves out the borrow of `self`, which the iterator can outlive
    pub fn iter(&self) -> impl Iterator<Item = ReadSetValue> + 'a + use<'a> {
        let table = self.request.table;
        let mut values = match self.values {
            Values::Bits(x) => Values::Bits(x.iter()),
            Values::Registers(x) => Values::Registers(x.iter()),
        };
        // the value after the next `gap`
        let mut after = move |gap| {
            Some(match (&mut values, table) {
                (Values::Bits(x), ReadTable::Coils) => ReadSetValue::Coil(x.nth(gap)?),
                (Values::Bits(x), _) => ReadSetValue::DiscreteInput(x.nth(gap)?),
                (Values::Registers(x), ReadTable::HoldingRegisters) => {
                    ReadSetValue::HoldingRegister(x.nth(gap)?)
                }
                (Values::Registers(x), _) => ReadSetValue::InputRegister(x.nth(gap)?),
            })
        };
        let mut entries = self.set.entries(self.request);
        // how many values of the current entry are still to come
        let mut left = 0u16;
        from_fn(move || {
            let mut gap = 0;
            if left == 0 {
                let (before, entry) = entries.next()?;
                (gap, left) = (before, entry.count);
            }
            left = left.saturating_sub(1);
            after(gap)
        })
    }
}

/// The values of everything a [`ReadSet`] was built from
///
/// Look a value up by what it is and its address. Every address that was added has a value, and
/// no other address has one, even if a request read it on the way from one address to the next.
#[derive(Clone, Debug)]
pub struct ReadSetValues {
    set: ReadSet,
    /// the values of every entry of the set, each at the entry's place: a register, or 1 for a
    /// coil or a discrete input that is on
    values: Box<[u16]>,
}

impl ReadSetValues {
    /// Storage for the values of every run of `set`, each of them zero or off until it is updated
    ///
    /// This allocates, and [`Self::update`] doesn't.
    pub fn new(set: &ReadSet) -> Self {
        Self {
            set: set.clone(),
            values: vec![0; set.size()].into_boxed_slice(),
        }
    }

    /// Replace the values that `response` holds, which is from a run of the set this was made for
    ///
    /// Update it with every response of a run, and use it only once the run succeeded: until then,
    /// and after a run that failed, values of that run are among those of an earlier one.
    pub fn update(&mut self, response: ReadSetResponse<'_>) {
        match response.values {
            Values::Bits(values) => self.keep(response.request, values.iter()),
            Values::Registers(values) => self.keep(response.request, values.iter()),
        }
    }

    /// The coil at `address`, or `None` if it wasn't added to the set
    pub fn coil(&self, address: u16) -> Option<bool> {
        self.registers(ReadTable::Coils, address).map(|[x]| x != 0)
    }

    /// The discrete input at `address`, or `None` if it wasn't added to the set
    pub fn discrete_input(&self, address: u16) -> Option<bool> {
        self.registers(ReadTable::DiscreteInputs, address)
            .map(|[x]| x != 0)
    }

    /// The holding register at `address`, or `None` if it wasn't added to the set
    pub fn holding_register(&self, address: u16) -> Option<u16> {
        self.registers(ReadTable::HoldingRegisters, address)
            .map(|[x]| x)
    }

    /// The input register at `address`, or `None` if it wasn't added to the set
    pub fn input_register(&self, address: u16) -> Option<u16> {
        self.registers(ReadTable::InputRegisters, address)
            .map(|[x]| x)
    }

    /// The `N` holding registers from `address`, or `None` unless they were added together: by
    /// one add, or by adds that share an address
    pub fn holding_registers<const N: usize>(&self, address: u16) -> Option<[u16; N]> {
        self.registers(ReadTable::HoldingRegisters, address)
    }

    /// The `N` input registers from `address`, or `None` unless they were added together: by one
    /// add, or by adds that share an address
    pub fn input_registers<const N: usize>(&self, address: u16) -> Option<[u16; N]> {
        self.registers(ReadTable::InputRegisters, address)
    }

    fn registers<const N: usize>(&self, table: ReadTable, address: u16) -> Option<[u16; N]> {
        let at = self.set.find(table, address, N)?;
        self.values.get(at..)?.first_chunk().copied()
    }

    /// Keep what was added of `values`, the response to `request`, and step over the rest
    fn keep<T, I>(&mut self, request: Block, mut values: I)
    where
        T: Into<u16>,
        I: Iterator<Item = Indexed<T>>,
    {
        for (gap, entry) in self.set.entries(request) {
            for _ in 0..gap {
                values.next();
            }
            let kept = self.values.get_mut(entry.at..).unwrap_or_default();
            for (to, from) in kept
                .iter_mut()
                .take(entry.count.into())
                .zip(values.by_ref())
            {
                *to = from.value.into();
            }
        }
    }
}
