// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::fmt;
use core::iter::once;

use thiserror::Error;

use crate::app::constants::limits::{MAX_READ_COILS_COUNT, MAX_READ_REGISTERS_COUNT};
use crate::app::error::InvalidRange;
use crate::app::function::FunctionCode;
use crate::app::types::AddressRange;

// `Arc` keeps a set `Send` and `Sync`, which a multi-threaded runtime needs. It exists only on
// targets with atomic pointer operations. Targets without them are single-core and have no
// threads, so `Rc` does the same job there, and a set is `!Send`.
#[cfg(target_has_atomic = "ptr")]
type Shared<T> = alloc::sync::Arc<T>;
#[cfg(not(target_has_atomic = "ptr"))]
type Shared<T> = alloc::rc::Rc<T>;

/// The reads of one poll of a device, which a channel runs with one call
///
/// Build it once and run it as often as needed: it never changes, and a clone shares it. Each add
/// to [`ReadSet::builder`] is one request. With [`ReadSet::planner`], the library chooses the
/// requests for the values added.
///
/// Look its values up by address in a [`ReadSetValues`](crate::client::ReadSetValues). They aren't a
/// snapshot of the device at one instant: it can change between two requests of the set.
///
/// Its `Debug` form lists the requests in the order they are sent.
#[derive(Clone)]
pub struct ReadSet {
    inner: Shared<Inner>,
}

impl fmt::Debug for ReadSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.requests()).finish()
    }
}

struct Inner {
    /// the request sent first, which every set has
    first: Block,
    /// the requests after it, in the order sent
    rest: Box<[Block]>,
    /// what was added, by table and address. Each lies in one request, and no two share an address
    entries: Box<[Entry]>,
}

/// Why a [`ReadSet`] can't be built
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum InvalidReadSet {
    /// Nothing was added
    #[error("a read set needs at least one read")]
    Empty,
    /// No addresses, addresses past 0xFFFF, or more values than one request can read. A planner
    /// counts the values added before that the new ones share an address with, too
    #[error(transparent)]
    Range(#[from] InvalidRange),
    /// Two requests of a [`ReadSetBuilder`] for the same kind of value have an address in common:
    /// the earlier one, and the one being added
    #[error("two reads overlap: {0} and {1}")]
    Overlap(AddressRange, AddressRange),
}

/// Collects the reads of a [`ReadSet`], each of which is one request
#[derive(Clone, Debug, Default)]
pub struct ReadSetBuilder {
    reads: Vec<Block>,
}

impl ReadSetBuilder {
    /// Add a request for `count` coils from `start`
    pub fn coils(self, start: u16, count: u16) -> Result<Self, InvalidReadSet> {
        self.add(ReadTable::Coils, start, count)
    }

    /// Add a request for `count` discrete inputs from `start`
    pub fn discrete_inputs(self, start: u16, count: u16) -> Result<Self, InvalidReadSet> {
        self.add(ReadTable::DiscreteInputs, start, count)
    }

    /// Add a request for `count` holding registers from `start`
    pub fn holding_registers(self, start: u16, count: u16) -> Result<Self, InvalidReadSet> {
        self.add(ReadTable::HoldingRegisters, start, count)
    }

    /// Add a request for `count` input registers from `start`
    pub fn input_registers(self, start: u16, count: u16) -> Result<Self, InvalidReadSet> {
        self.add(ReadTable::InputRegisters, start, count)
    }

    /// The set of the requests added, which are sent in the order added
    pub fn build(self) -> Result<ReadSet, InvalidReadSet> {
        ReadSet::new(self.reads.clone(), self.reads)
    }

    fn add(mut self, table: ReadTable, start: u16, count: u16) -> Result<Self, InvalidReadSet> {
        let new = Block::new(table, start, count, table.limit())?;
        if let Some(earlier) = self.reads.iter().find(|read| read.overlaps(new)) {
            return Err(InvalidReadSet::Overlap(earlier.range, new.range));
        }
        self.reads.push(new);
        Ok(self)
    }
}

impl ReadSet {
    /// Start a set in which each add is one request
    pub fn builder() -> ReadSetBuilder {
        ReadSetBuilder::default()
    }

    /// The set that sends `requests` in that order for `groups`, the addresses added. No two
    /// groups share an address, and each lies in one request
    pub(super) fn new(
        requests: Vec<Block>,
        mut groups: Vec<Block>,
    ) -> Result<Self, InvalidReadSet> {
        let mut requests = requests.into_iter();
        let first = requests.next().ok_or(InvalidReadSet::Empty)?;
        groups.sort_unstable_by_key(|group| group.key());
        let mut size = 0usize;
        let entries = groups.into_iter().map(|block| {
            let (at, count) = (size, block.range.count());
            size = at.saturating_add(count.into());
            let key = block.key();
            Entry { key, count, at }
        });
        let inner = Inner {
            first,
            rest: requests.collect(),
            entries: entries.collect(),
        };
        Ok(Self {
            inner: Shared::new(inner),
        })
    }

    /// The requests in the order they are sent, each as the kind of value it reads and its range
    pub(crate) fn requests(&self) -> impl Iterator<Item = (ReadTable, AddressRange)> + '_ {
        let requests = once(&self.inner.first).chain(&self.inner.rest);
        requests.map(|request| (request.table, request.range))
    }

    /// The request sent first
    pub(crate) fn first(&self) -> Block {
        self.inner.first
    }

    /// The request sent after `others` before it, if there is one
    pub(crate) fn request(&self, others: usize) -> Option<Block> {
        match others.checked_sub(1) {
            None => Some(self.inner.first),
            Some(index) => self.inner.rest.get(index).copied(),
        }
    }

    /// How many values were added, of all four tables
    pub(crate) fn size(&self) -> usize {
        let last = self.inner.entries.last();
        last.map_or(0, |entry| entry.at.saturating_add(entry.count.into()))
    }

    /// What was added of the addresses `request` reads, each with how many addresses it skips to get
    /// there. They are neighbors, since every entry lies in one request
    pub(crate) fn entries(&self, request: Block) -> impl Iterator<Item = (usize, &Entry)> {
        let entries = &self.inner.entries;
        let (mut next, end) = (request.key(), request.end());
        let first = entries.partition_point(|entry| entry.key < next);
        let rest = entries.get(first..).unwrap_or_default();
        let entries = rest.iter().take_while(move |entry| entry.key < end);
        entries.map(move |entry| {
            let gap = usize::try_from(entry.key.saturating_sub(next)).unwrap_or(usize::MAX);
            next = entry.key.saturating_add(entry.count.into());
            (gap, entry)
        })
    }

    /// Where the first of `count` values from `address` of `table` is among all the values added,
    /// if they were added together
    pub(crate) fn find(&self, table: ReadTable, address: u16, count: usize) -> Option<usize> {
        let key = table.key(address);
        let entries = &self.inner.entries;
        let after = entries.partition_point(|entry| entry.key <= key);
        let entry = entries.get(after.checked_sub(1)?)?;
        // an entry never runs past the last address of its table, so one that holds the key is of
        // the same table
        let position = usize::try_from(key.checked_sub(entry.key)?).ok()?;
        let end = position.checked_add(count)?;
        if end > usize::from(entry.count) {
            return None;
        }
        entry.at.checked_add(position)
    }
}

/// What a request of a [`ReadSet`] reads: one of the four kinds of value a device holds, each with
/// addresses of its own
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadTable {
    /// Coils
    Coils,
    /// Discrete inputs
    DiscreteInputs,
    /// Holding registers
    HoldingRegisters,
    /// Input registers
    InputRegisters,
}

impl ReadTable {
    /// Where `address` of this table is among the addresses of all four, in one order
    pub(super) fn key(self, address: u16) -> u32 {
        let first: u32 = match self {
            Self::Coils => 0,
            Self::DiscreteInputs => 0x1_0000,
            Self::HoldingRegisters => 0x2_0000,
            Self::InputRegisters => 0x3_0000,
        };
        first | u32::from(address)
    }

    /// Whether a value is a bit, not a register
    pub(crate) fn is_bits(self) -> bool {
        matches!(self, Self::Coils | Self::DiscreteInputs)
    }

    /// The function that reads this table
    pub(crate) const fn function(self) -> FunctionCode {
        match self {
            Self::Coils => FunctionCode::ReadCoils,
            Self::DiscreteInputs => FunctionCode::ReadDiscreteInputs,
            Self::HoldingRegisters => FunctionCode::ReadHoldingRegisters,
            Self::InputRegisters => FunctionCode::ReadInputRegisters,
        }
    }

    /// The most values of this table that one request can read
    // MODBUS Application Protocol Specification V1.1b3 6.1 to 6.4
    pub(super) fn limit(self) -> u16 {
        if self.is_bits() {
            MAX_READ_COILS_COUNT
        } else {
            MAX_READ_REGISTERS_COUNT
        }
    }
}

/// Some addresses of one table: what a request reads, or what one add or several asked for
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Block {
    pub(crate) table: ReadTable,
    pub(crate) range: AddressRange,
}

impl Block {
    /// `count` addresses of `table` from `start`, at most `limit`
    pub(super) fn new(
        table: ReadTable,
        start: u16,
        count: u16,
        limit: u16,
    ) -> Result<Self, InvalidRange> {
        let range = AddressRange::try_new(start, count)?;
        if count > limit {
            return Err(InvalidRange::CountTooLargeForType(count.into(), limit));
        }
        Ok(Self { table, range })
    }

    /// Where its first address is among the addresses of all four tables
    pub(crate) fn key(self) -> u32 {
        self.table.key(self.range.start())
    }

    /// The key after its last address
    pub(super) fn end(self) -> u32 {
        self.key().saturating_add(self.range.count().into())
    }

    /// Whether the two have an address in common. A block never runs past the last address of
    /// its table, so two that do are of one table
    pub(super) fn overlaps(self, other: Self) -> bool {
        self.key() < other.end() && other.key() < self.end()
    }
}

/// Addresses that were added together, and where their values are kept
#[derive(Clone, Copy, Debug)]
pub(crate) struct Entry {
    /// where its first address is among the addresses of all four tables
    pub(crate) key: u32,
    /// how many addresses it has
    pub(crate) count: u16,
    /// where the value of its first address is among all the values added
    pub(crate) at: usize,
}
