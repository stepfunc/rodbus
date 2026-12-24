// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use alloc::vec::Vec;

use crate::client::read_set::set::{Block, InvalidReadSet, ReadSet, ReadTable};

/// How a [`ReadSetPlanner`] chooses requests
///
/// By default a request reads only what was added. A gap makes fewer requests, but only suits a
/// device that has the addresses in between: one that refuses them fails the whole set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadPlanOptions {
    max_bits: u16,
    max_registers: u16,
    bit_gap: u16,
    register_gap: u16,
}

impl Default for ReadPlanOptions {
    /// The largest requests the protocol allows, which read nothing that wasn't added
    fn default() -> Self {
        Self {
            max_bits: ReadTable::Coils.limit(),
            max_registers: ReadTable::HoldingRegisters.limit(),
            bit_gap: 0,
            register_gap: 0,
        }
    }
}

impl ReadPlanOptions {
    /// The most coils or discrete inputs one request reads: 2000, or fewer for a device that
    /// allows fewer
    pub fn max_bits(self, count: u16) -> Self {
        let max_bits = count.min(ReadTable::Coils.limit());
        Self { max_bits, ..self }
    }

    /// The most registers one request reads: 125, or fewer for a device that allows fewer
    pub fn max_registers(self, count: u16) -> Self {
        let max_registers = count.min(ReadTable::HoldingRegisters.limit());
        Self {
            max_registers,
            ..self
        }
    }

    /// How many coils or discrete inputs that weren't added a request may read to reach from one
    /// group to the next
    pub fn bit_gap(self, count: u16) -> Self {
        Self {
            bit_gap: count,
            ..self
        }
    }

    /// How many registers that weren't added a request may read to reach from one group to the
    /// next
    pub fn register_gap(self, count: u16) -> Self {
        Self {
            register_gap: count,
            ..self
        }
    }

    fn limit(self, table: ReadTable) -> u16 {
        if table.is_bits() {
            self.max_bits
        } else {
            self.max_registers
        }
    }

    fn gap(self, table: ReadTable) -> u16 {
        if table.is_bits() {
            self.bit_gap
        } else {
            self.register_gap
        }
    }

    /// `request` extended to read `next` too, which starts after it, if the options allow that
    fn extended(self, request: Block, next: Block) -> Option<Block> {
        let table = request.table;
        let gap = next.key().checked_sub(request.end())?;
        if table != next.table || gap > self.gap(table).into() {
            return None;
        }
        let count = next.end().checked_sub(request.key())?;
        let count = u16::try_from(count).ok()?;
        Block::new(table, request.range.start(), count, self.limit(table)).ok()
    }
}

/// Collects the values of a [`ReadSet`], and chooses its requests
///
/// Each add is a group of values that arrive in one response, such as the registers of one wide
/// value. Groups may share addresses, and those that do become one group.
#[derive(Clone, Debug)]
pub struct ReadSetPlanner {
    options: ReadPlanOptions,
    /// the groups added, where those that share an address are one. No two of these do
    groups: Vec<Block>,
}

impl ReadSet {
    /// Start a set in which each add is a group of values, and the library chooses the requests
    pub fn planner(options: ReadPlanOptions) -> ReadSetPlanner {
        ReadSetPlanner {
            options,
            groups: Vec::new(),
        }
    }
}

impl ReadSetPlanner {
    /// Add `count` coils from `start`
    pub fn coils(self, start: u16, count: u16) -> Result<Self, InvalidReadSet> {
        self.add(ReadTable::Coils, start, count)
    }

    /// Add `count` discrete inputs from `start`
    pub fn discrete_inputs(self, start: u16, count: u16) -> Result<Self, InvalidReadSet> {
        self.add(ReadTable::DiscreteInputs, start, count)
    }

    /// Add `count` holding registers from `start`
    pub fn holding_registers(self, start: u16, count: u16) -> Result<Self, InvalidReadSet> {
        self.add(ReadTable::HoldingRegisters, start, count)
    }

    /// Add `count` input registers from `start`
    pub fn input_registers(self, start: u16, count: u16) -> Result<Self, InvalidReadSet> {
        self.add(ReadTable::InputRegisters, start, count)
    }

    /// The set of the fewest requests that read every group whole, by table and then by address
    pub fn build(mut self) -> Result<ReadSet, InvalidReadSet> {
        self.groups.sort_unstable_by_key(|group| group.key());
        let mut requests: Vec<Block> = Vec::new();
        for group in &self.groups {
            let last = requests.last_mut();
            let extended = last.and_then(|last| {
                *last = self.options.extended(*last, *group)?;
                Some(())
            });
            if extended.is_none() {
                requests.push(*group);
            }
        }
        ReadSet::new(requests, self.groups)
    }

    fn add(mut self, table: ReadTable, start: u16, count: u16) -> Result<Self, InvalidReadSet> {
        let limit = self.options.limit(table);
        let new = Block::new(table, start, count, limit)?;
        // no two groups share an address, so those that share one with `new` are all that share
        // one with what they make together
        let shared = || self.groups.iter().filter(|group| group.overlaps(new));
        let start = shared().fold(start, |start, group| start.min(group.range.start()));
        let end = shared().fold(new.end(), |end, group| end.max(group.end()));
        let count = end.saturating_sub(table.key(start));
        // more than any request can read, if it doesn't fit
        let count = u16::try_from(count).unwrap_or(u16::MAX);
        let group = Block::new(table, start, count, limit)?;
        self.groups.retain(|other| !other.overlaps(group));
        self.groups.push(group);
        Ok(self)
    }
}
