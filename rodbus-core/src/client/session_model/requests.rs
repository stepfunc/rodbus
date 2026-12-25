// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The requests of every kind, and the events their sinks get

use alloc::collections::VecDeque;

use super::messages::{words, Event};
use crate::app::period::Period;
use crate::app::types::strategies::{packed_bits, packed_registers};
use crate::app::types::{AddressRange, Indexed, ReadBitsRange, ReadRegistersRange, UnitId};
use crate::client::*;

/// What the application asks for
#[derive(Clone, Debug)]
pub(super) enum Ask {
    Read(Block),
    WriteCoil(u16, bool),
    WriteRegister(u16, u16),
    WriteCoils(u16, Vec<bool>),
    WriteRegisters(u16, Vec<u16>),
    /// A run of a read set, whose blocks are its requests
    Run(Vec<Block>),
}

/// Addresses of the table that `function` reads
#[derive(Clone, Debug)]
pub(super) struct Block {
    pub(super) function: u8,
    pub(super) range: AddressRange,
}

impl Block {
    fn pdu(&self) -> Vec<u8> {
        words(self.function, self.range.start(), self.range.count())
    }
}

/// What a single coil is written as
fn coil(on: bool) -> u16 {
    if on {
        0xFF00
    } else {
        0
    }
}

impl Ask {
    /// The PDUs of its requests
    pub(super) fn pdus(&self) -> VecDeque<Vec<u8>> {
        let several = |function, start, count: usize, data: Vec<u8>| {
            let range = words(function, start, count.try_into().unwrap());
            [range, vec![data.len().try_into().unwrap()], data].concat()
        };
        let pdu = match self {
            Self::Run(blocks) => return blocks.iter().map(Block::pdu).collect(),
            Self::Read(block) => block.pdu(),
            Self::WriteCoil(index, on) => words(5, *index, coil(*on)),
            Self::WriteRegister(index, value) => words(6, *index, *value),
            Self::WriteCoils(start, x) => several(15, *start, x.len(), packed_bits(x)),
            Self::WriteRegisters(start, x) => several(16, *start, x.len(), packed_registers(x)),
        };
        [pdu].into()
    }
}

/// The sinks of one request, of which it uses the one for its kind
pub(super) struct Sinks {
    /// of the request, since a sink isn't told
    function: u8,
    bits: Results<Vec<Indexed<bool>>>,
    registers: Results<Vec<Indexed<u16>>>,
    coil: Results<Indexed<bool>>,
    register: Results<Indexed<u16>>,
    range: Results<AddressRange>,
    run: Results<RunEvent>,
}

impl Sinks {
    /// The sinks of a request of `function`
    pub(super) fn new(function: u8) -> Self {
        Self {
            function,
            bits: Results::new(),
            registers: Results::new(),
            coil: Results::new(),
            register: Results::new(),
            range: Results::new(),
            run: Results::new(),
        }
    }

    /// Stop waiting for the results
    pub(super) fn abandon(self) {
        self.run.abandon();
    }

    /// The events since the last call
    pub(super) fn take(&self) -> Vec<Event> {
        let values = |x| Event::Values(self.function, x);
        [
            events(&self.bits, |x| values(x.iter().map(bit).collect())),
            events(&self.registers, |x| {
                values(x.iter().map(register).collect())
            }),
            events(&self.coil, |x| values(vec![(x.index, coil(x.value))])),
            events(&self.register, |x| values(vec![register(&x)])),
            events(&self.range, |x| values(vec![(x.start(), x.count())])),
            events(&self.run, run_event),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    /// The request of `ask`
    pub(super) fn request(&self, unit: UnitId, timeout: Period, ask: &Ask) -> Request<Recorded> {
        match ask {
            Ask::Read(block) if block.function <= 2 => {
                let make = match block.function {
                    1 => Request::read_coils,
                    _ => Request::read_discrete_inputs,
                };
                let range = ReadBitsRange::new(block.range).unwrap();
                make(unit, timeout, range, self.bits.sink())
            }
            Ask::Read(block) => {
                let make = match block.function {
                    3 => Request::read_holding_registers,
                    _ => Request::read_input_registers,
                };
                let range = ReadRegistersRange::new(block.range).unwrap();
                make(unit, timeout, range, self.registers.sink())
            }
            Ask::WriteCoil(index, on) => {
                let coil = Indexed::new(*index, *on);
                Request::write_single_coil(unit, timeout, coil, self.coil.sink())
            }
            Ask::WriteRegister(index, value) => {
                let register = Indexed::new(*index, *value);
                Request::write_single_register(unit, timeout, register, self.register.sink())
            }
            Ask::WriteCoils(start, values) => {
                let write = WriteCoils::try_new(*start, values.iter().copied()).unwrap();
                Request::write_multiple_coils(unit, timeout, write, self.range.sink())
            }
            Ask::WriteRegisters(start, values) => {
                let write = WriteRegisters::try_new(*start, values.iter().copied()).unwrap();
                Request::write_multiple_registers(unit, timeout, write, self.range.sink())
            }
            Ask::Run(blocks) => {
                Request::read_set(unit, timeout, &read_set(blocks), self.run.sink())
            }
        }
    }
}

fn read_set(blocks: &[Block]) -> ReadSet {
    let add = |builder, block: &Block| {
        let add = match block.function {
            1 => ReadSetBuilder::coils,
            2 => ReadSetBuilder::discrete_inputs,
            3 => ReadSetBuilder::holding_registers,
            _ => ReadSetBuilder::input_registers,
        };
        add(builder, block.range.start(), block.range.count()).unwrap()
    };
    let builder = blocks.iter().fold(ReadSet::builder(), add);
    builder.build().unwrap()
}

fn events<T, F: Fn(T) -> Event>(sink: &Results<T>, event: F) -> Vec<Event> {
    let event = |x: Result<T, _>| {
        x.map_or_else(
            |err: crate::app::error::RequestError| Event::Failed(err.kind()),
            &event,
        )
    };
    sink.take().into_iter().map(event).collect()
}

fn bit(x: &Indexed<bool>) -> (u16, u16) {
    (x.index, x.value.into())
}

fn register(x: &Indexed<u16>) -> (u16, u16) {
    (x.index, x.value)
}

fn run_event(event: RunEvent) -> Event {
    let RunEvent::Response(values) = event else {
        return Event::Done;
    };
    let value = |x: &ReadSetValue| match x {
        ReadSetValue::Coil(x) => (1, bit(x)),
        ReadSetValue::DiscreteInput(x) => (2, bit(x)),
        ReadSetValue::HoldingRegister(x) => (3, register(x)),
        ReadSetValue::InputRegister(x) => (4, register(x)),
    };
    let (functions, values): (Vec<u8>, _) = values.iter().map(value).unzip();
    // a response is of one table
    assert!(functions.iter().all(|x| *x == functions[0]));
    Event::Values(functions[0], values)
}
