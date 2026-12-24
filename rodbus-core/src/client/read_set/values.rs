// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use alloc::boxed::Box;
use alloc::vec;

use crate::app::types::Indexed;
use crate::client::read_set::set::{Block, ReadSet, ReadTable};

/// The values of everything a [`ReadSet`] was built from, from one run of it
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

    /// Room for the values of every entry of `set`
    pub(crate) fn new(set: &ReadSet) -> Self {
        Self {
            set: set.clone(),
            values: vec![0; set.size()].into_boxed_slice(),
        }
    }

    /// The set these are the values of
    pub(crate) fn set(&self) -> &ReadSet {
        &self.set
    }

    /// Keep what was added of `values`, the response to `request`, and step over the rest
    pub(crate) fn keep<T, I>(&mut self, request: Block, mut values: I)
    where
        T: Into<u16>,
        I: Iterator<Item = Indexed<T>>,
    {
        // where the next value of the response is from
        let mut next = request.key();
        for entry in self.set.entries(request) {
            let gap = usize::try_from(entry.key.saturating_sub(next)).unwrap_or(usize::MAX);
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
            next = entry.key.saturating_add(entry.count.into());
        }
    }
}
