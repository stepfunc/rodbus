// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! A server session, sent requests and any other bytes, split anywhere
//!
//! Over TCP the harness reads the same stream of bytes itself, so it knows every request in it and
//! expects exactly the replies and the writes they call for, whatever the bytes are, and the session to
//! end at the first header that isn't Modbus.
//!
//! On a serial line only the silence says where a frame starts again after bytes that aren't one. So
//! the harness expects an exact reply to a whole request sent on a line it knows is clear, behind noise
//! or after another unit's answer too. After anything else it expects that what the session sends is one
//! valid frame from a unit it serves, and that it does nothing unless a whole valid frame arrived. The
//! pause before each reply is exact. The last thing in every case is a silence and a read, which must be
//! answered.
//!
//! The application's calls are checked too: how often a value is written, and what the authorizer is
//! asked. Time passes while the session reads and writes, and before it's polled. In every case the
//! session never gets stuck, and everything it logs is formatted.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::time::Duration;

use arbitrary::Arbitrary;
use rodbus_core::app::{AddressRange, ExceptionCode, Indexed, UnitId};
use rodbus_core::driver::Wait;
use rodbus_core::server::{
    Action, Authorization, RequestHandler, RequestKind, Server, Unit, Units, WriteCoils,
    WriteRegisters,
};

use crate::log::{self, Level};
use crate::wire::{
    coils, crc, frames, mbap, open_rtu, pack, padded, rtu, unpack, values, words, Address, Count,
    Pace, Pipe, Stream,
};

/// What the harness does in one run
#[derive(Arbitrary, Debug)]
pub struct Case {
    serial: bool,
    fast_line: bool,
    /// a function the authorizer denies
    denied: u8,
    /// an address at which every handler fails
    broken: Address,
    /// the exception it fails with
    exception: u8,
    log: Level,
    pace: Pace,
    steps: Vec<Step>,
}

#[derive(Arbitrary, Debug)]
enum Step {
    /// a request whose fields fit together
    Request {
        tx_id: u16,
        unit: u8,
        request: Request,
    },
    /// any PDU in a valid frame
    Pdu {
        tx_id: u16,
        unit: u8,
        pdu: Vec<u8>,
        padding: u8,
    },
    /// a request with one byte changed
    Damaged {
        unit: u8,
        request: Request,
        index: u8,
        mask: u8,
    },
    /// on a clear serial line, a read of unit 7's registers and its answer, which holds a request
    Exchange { unit: u8, request: Request },
    /// on a clear serial line, a request right behind bytes that can't start a frame
    Noise {
        length: u8,
        unit: u8,
        request: Request,
    },
    /// any bytes
    Raw(Vec<u8>),
    /// nothing for this many milliseconds
    Silence(u16),
}

#[derive(Arbitrary, Debug)]
enum Request {
    Read {
        function: u8,
        start: Address,
        count: Count,
    },
    WriteCoil {
        address: Address,
        on: bool,
    },
    WriteRegister {
        address: Address,
        value: u16,
    },
    WriteCoils {
        start: Address,
        count: Count,
        seed: u8,
    },
    WriteRegisters {
        start: Address,
        count: Count,
        seed: u8,
    },
}

impl Request {
    fn pdu(&self) -> Vec<u8> {
        let (function, body) = match self {
            Self::Read {
                function,
                start,
                count,
            } => (function % 4 + 1, words(start.0, count.0).to_vec()),
            Self::WriteCoil { address, on } => {
                (5, words(address.0, if *on { 0xFF00 } else { 0 }).to_vec())
            }
            Self::WriteRegister { address, value } => (6, words(address.0, *value).to_vec()),
            Self::WriteCoils { start, count, seed } => {
                let data = pack(&coils(&values(*count, *seed)));
                (15, multiple(start.0, count.0, &data))
            }
            Self::WriteRegisters { start, count, seed } => {
                let values = values(*count, *seed);
                let data: Vec<u8> = values.iter().flat_map(|x| x.to_be_bytes()).collect();
                (16, multiple(start.0, count.0, &data))
            }
        };
        let mut pdu = vec![function];
        pdu.extend(body);
        // no longer than the largest PDU
        pdu.truncate(253);
        pdu
    }
}

/// The body of a write of `count` values packed in `bytes`
fn multiple(start: u16, count: u16, bytes: &[u8]) -> Vec<u8> {
    let mut body = words(start, count).to_vec();
    body.push(bytes.len() as u8);
    body.extend(bytes);
    body
}

/// One of the units a session serves, 1, 2 and 255, or one it doesn't, or the broadcast address
fn unit(choice: u8) -> u8 {
    [1, 2, 255, 7, 0][usize::from(choice % 5)]
}

/// The values of a unit: those written, and otherwise one that depends on the address
#[derive(Clone, Debug, PartialEq)]
struct Memory {
    broken: u16,
    exception: u8,
    coils: BTreeMap<u16, bool>,
    registers: BTreeMap<u16, u16>,
    /// how many values were written
    written: usize,
    /// what the authorizer was asked about: a function, a start and a count
    asked: RefCell<Vec<(u8, u16, u16)>>,
}

impl Memory {
    fn new(broken: u16, exception: u8) -> Self {
        Self {
            broken,
            exception,
            coils: BTreeMap::new(),
            registers: BTreeMap::new(),
            written: 0,
            asked: RefCell::default(),
        }
    }

    fn coil(&self, address: u16) -> bool {
        self.coils
            .get(&address)
            .copied()
            .unwrap_or(address.is_multiple_of(3))
    }

    fn register(&self, address: u16) -> u16 {
        self.registers
            .get(&address)
            .copied()
            .unwrap_or(address.wrapping_mul(31))
    }

    fn check(&self, address: u16) -> Result<(), ExceptionCode> {
        if address == self.broken {
            Err(ExceptionCode::from(self.exception))
        } else {
            Ok(())
        }
    }
}

impl RequestHandler for Memory {
    fn read_coil(&self, address: u16) -> Result<bool, ExceptionCode> {
        self.check(address).map(|()| self.coil(address))
    }

    fn read_discrete_input(&self, address: u16) -> Result<bool, ExceptionCode> {
        self.check(address).map(|()| address.is_multiple_of(5))
    }

    fn read_holding_register(&self, address: u16) -> Result<u16, ExceptionCode> {
        self.check(address).map(|()| self.register(address))
    }

    fn read_input_register(&self, address: u16) -> Result<u16, ExceptionCode> {
        self.check(address).map(|()| !address)
    }

    fn write_single_coil(&mut self, coil: Indexed<bool>) -> Result<(), ExceptionCode> {
        self.check(coil.index)?;
        self.coils.insert(coil.index, coil.value);
        self.written += 1;
        Ok(())
    }

    fn write_single_register(&mut self, register: Indexed<u16>) -> Result<(), ExceptionCode> {
        self.check(register.index)?;
        self.registers.insert(register.index, register.value);
        self.written += 1;
        Ok(())
    }

    fn write_multiple_coils(&mut self, write: WriteCoils) -> Result<(), ExceptionCode> {
        assert_eq!(write.iterator.count(), usize::from(write.range.count()));
        for coil in write.iterator {
            self.write_single_coil(coil)?;
        }
        Ok(())
    }

    fn write_multiple_registers(&mut self, write: WriteRegisters) -> Result<(), ExceptionCode> {
        assert_eq!(write.iterator.count(), usize::from(write.range.count()));
        for register in write.iterator {
            self.write_single_register(register)?;
        }
        Ok(())
    }
}

/// The units a session serves
struct Served {
    units: BTreeMap<u8, Memory>,
    denied: u8,
}

struct One<'a> {
    memory: &'a mut Memory,
    denied: u8,
}

impl Units for Served {
    type Handler = Memory;

    fn unit(&mut self, id: UnitId) -> Option<impl Unit<Handler = Memory> + '_> {
        let denied = self.denied;
        self.units
            .get_mut(&id.value)
            .map(|memory| One { memory, denied })
    }

    fn with_each<F: FnMut(&mut Memory)>(&mut self, f: F) {
        self.units.values_mut().for_each(f);
    }
}

impl Unit for One<'_> {
    type Handler = Memory;

    fn authorize(&self, request: RequestKind) -> Authorization {
        let range = |x: AddressRange| (x.start(), x.count());
        let (function, (start, count)) = match request {
            RequestKind::ReadCoils(x) => (1, range(x)),
            RequestKind::ReadDiscreteInputs(x) => (2, range(x)),
            RequestKind::ReadHoldingRegisters(x) => (3, range(x)),
            RequestKind::ReadInputRegisters(x) => (4, range(x)),
            RequestKind::WriteSingleCoil(address) => (5, (address, 1)),
            RequestKind::WriteSingleRegister(address) => (6, (address, 1)),
            RequestKind::WriteMultipleCoils(x) => (15, range(x)),
            RequestKind::WriteMultipleRegisters(x) => (16, range(x)),
            _ => panic!("a request of an unknown kind: {request:?}"),
        };
        let asked = &self.memory.asked;
        asked.borrow_mut().push((function, start, count));
        if function == self.denied {
            Authorization::Deny
        } else {
            Authorization::Allow
        }
    }

    fn with_handler<R, F: FnOnce(&mut Memory) -> R>(self, f: F) -> R {
        f(self.memory)
    }
}

const ILLEGAL_FUNCTION: u8 = 1;
const ILLEGAL_DATA_ADDRESS: u8 = 2;
const ILLEGAL_DATA_VALUE: u8 = 3;

/// What follows the function code of the reply to `pdu`, or its exception code, once the request was
/// applied to `memory` (MODBUS Application Protocol Specification V1.1b3 6 and 7). The authorizer
/// denies the function `denied`, or isn't asked if it's `None`
fn answer(
    function: u8,
    body: &[u8],
    memory: &mut Memory,
    denied: Option<u8>,
) -> Result<Vec<u8>, u8> {
    let (max, value_bits) = match function {
        1 | 2 => (2000, 1),
        3 | 4 => (125, 16),
        5 | 6 => (1, 0),
        15 => (1968, 1),
        16 => (123, 16),
        _ => return Err(ILLEGAL_FUNCTION),
    };
    let (head, data) = body.split_first_chunk::<4>().ok_or(ILLEGAL_DATA_VALUE)?;
    let start = u16::from_be_bytes([head[0], head[1]]);
    let field = u16::from_be_bytes([head[2], head[3]]);
    let count = if value_bits == 0 { 1 } else { field };
    let size = (usize::from(count) * value_bits).div_ceil(8);
    let fits = match function {
        5 => data.is_empty() && matches!(field, 0 | 0xFF00),
        15 | 16 => data
            .split_first()
            .is_some_and(|(n, x)| usize::from(*n) == size && x.len() == size),
        _ => data.is_empty(),
    };
    if !(1..=max).contains(&count) || !fits {
        return Err(ILLEGAL_DATA_VALUE);
    }
    let end = usize::from(start) + usize::from(count);
    if end > 0x10000 {
        return Err(ILLEGAL_DATA_ADDRESS);
    }
    if denied.is_some() {
        memory.asked.get_mut().push((function, start, count));
    }
    if Some(function) == denied {
        return Err(ILLEGAL_FUNCTION);
    }
    let addresses = || (usize::from(start)..end).map(|x| x as u16);
    // a write of several values applies those before the address that fails
    let working = || addresses().take_while(|x| *x != memory.broken);
    let fails = working().count() < usize::from(count);
    let mut reply = Vec::new();
    match function {
        1 | 2 => {
            let value = |x| {
                if function == 1 {
                    memory.coil(x)
                } else {
                    x.is_multiple_of(5)
                }
            };
            reply.push(size as u8);
            reply.extend(pack(&addresses().map(value).collect::<Vec<_>>()));
        }
        3 | 4 => {
            let value = |x| {
                if function == 3 {
                    memory.register(x)
                } else {
                    !x
                }
            };
            reply.push(size as u8);
            reply.extend(addresses().flat_map(|x| value(x).to_be_bytes()));
        }
        5 | 15 => {
            let values = match function {
                5 => vec![field != 0],
                _ => unpack(&data[1..], usize::from(count)),
            };
            let written: Vec<_> = working().zip(values).collect();
            memory.written += written.len();
            memory.coils.extend(written);
            reply.extend(head);
        }
        _ => {
            let values = match function {
                6 => vec![field],
                _ => data[1..]
                    .chunks(2)
                    .map(|x| u16::from_be_bytes([x[0], x[1]]))
                    .collect(),
            };
            let written: Vec<_> = working().zip(values).collect();
            memory.written += written.len();
            memory.registers.extend(written);
            reply.extend(head);
        }
    }
    if fails {
        return Err(memory.exception);
    }
    Ok(reply)
}

/// The PDU of the reply to `pdu`, if one is due, once it was applied to `units`
fn reply(unit: u8, pdu: &[u8], units: &mut BTreeMap<u8, Memory>, denied: u8) -> Option<Vec<u8>> {
    let memory = units.get_mut(&unit)?;
    let (function, body) = pdu.split_first()?;
    Some(match answer(*function, body, memory, Some(denied)) {
        Ok(body) => [&[*function], body.as_slice()].concat(),
        Err(exception) => vec![function | 0x80, exception],
    })
}

/// Whether a session finds the end of the request `pdu` by its function and byte count
fn is_whole(pdu: &[u8]) -> bool {
    match pdu {
        [1..=6, _, _, _, _] => true,
        [15 | 16, _, _, _, _, count, data @ ..] => usize::from(*count) == data.len(),
        _ => false,
    }
}

/// A session, and what the harness expects of it
struct Harness {
    serial: bool,
    server: Server,
    served: Served,
    pipe: Pipe,
    /// each frame the session sent since the last check
    sent: Vec<Vec<u8>>,
    closed: bool,
    /// what the units should hold
    expected: BTreeMap<u8, Memory>,
    /// what was sent over TCP and isn't yet a whole request
    stream: Stream,
    /// whether the harness knows that the session holds nothing of an earlier frame, on a serial line
    clear: bool,
    /// what was sent on a serial line since it was clear
    arrived: Vec<u8>,
}

/// Longer than the silence that ends a partial frame at any rate a case uses, and than any reply takes
const LONG_SILENCE: Duration = Duration::from_secs(5);

impl Harness {
    fn new(case: &Case) -> Self {
        let baud_rate = case
            .serial
            .then_some(if case.fast_line { 115_200 } else { 1200 });
        let mut server = baud_rate.map_or_else(Server::tcp, Server::rtu);
        server.set_decode_level(log::install(&case.log));
        let units: BTreeMap<_, _> = [1, 2, 255]
            .map(|id| (id, Memory::new(case.broken.0, case.exception)))
            .into();
        Self {
            serial: case.serial,
            server,
            pipe: Pipe::new(&case.pace, baud_rate),
            sent: Vec::new(),
            closed: false,
            expected: units.clone(),
            served: Served {
                units,
                denied: case.denied,
            },
            stream: Stream::default(),
            clear: true,
            arrived: Vec::new(),
        }
    }

    /// Do what the session asks for until it waits for something to happen by `end`
    fn run_until(&mut self, end: Duration) {
        let end = self.pipe.after(end);
        while !self.closed {
            let skip = self.pipe.count_poll();
            let now = self.pipe.now;
            match self.server.poll(now) {
                Action::Transmit { .. } | Action::Input { .. } if skip => {}
                Action::Transmit { tx, .. } => {
                    self.sent.push(tx.chunk().to_vec());
                    self.pipe.write(tx.chunk().len());
                    tx.written(self.pipe.now);
                }
                Action::Input { input, .. } => input.handle(&mut self.served).unwrap(),
                Action::Wait {
                    wait: Wait::Read { read, deadline, .. },
                    ..
                } => {
                    if self.pipe.read(read, skip).is_some() {
                        continue;
                    }
                    match deadline {
                        Some(deadline) if deadline <= end => self.pipe.wait_until(deadline),
                        _ => return self.pipe.wait_until(end),
                    }
                }
                // a reply waits for the line however long the harness waits
                Action::Wait {
                    wait: Wait::Until { deadline, .. },
                    ..
                } => {
                    assert!(self.serial, "a pause over TCP");
                    self.pipe.wait_for_line(deadline);
                }
                Action::Close { .. } => self.closed = true,
            }
        }
    }

    fn step(&mut self, step: &Step) {
        match step {
            Step::Request {
                tx_id,
                unit: id,
                request,
            } => self.pdu(*tx_id, unit(*id), &request.pdu()),
            Step::Pdu {
                tx_id,
                unit: id,
                pdu,
                padding,
            } => {
                self.pdu(*tx_id, unit(*id), &padded(pdu, *padding));
            }
            Step::Damaged {
                unit: id,
                request,
                index,
                mask,
            } => {
                let pdu = request.pdu();
                let mut frame = match self.serial {
                    true => rtu(unit(*id), &pdu),
                    false => mbap(0, unit(*id), &pdu),
                };
                let index = usize::from(*index) % frame.len();
                frame[index] ^= mask;
                self.bytes(&frame);
            }
            Step::Exchange { unit: id, request } => self.exchange(unit(*id), &request.pdu()),
            Step::Noise {
                length,
                unit: id,
                request,
            } => {
                self.noise(length % 8 + 1, unit(*id), &request.pdu());
            }
            Step::Raw(bytes) => self.bytes(bytes),
            Step::Silence(ms) => {
                let silence = Duration::from_millis((*ms).into());
                self.run_until(silence);
                self.check_sent(None);
                if silence >= LONG_SILENCE {
                    self.cleared();
                }
            }
        }
    }

    /// Send `pdu` in a valid frame
    fn pdu(&mut self, tx_id: u16, unit: u8, pdu: &[u8]) {
        if !self.serial {
            return self.bytes(&mbap(tx_id, unit, pdu));
        }
        if !(self.clear && is_whole(pdu)) {
            return self.bytes(&rtu(unit, pdu));
        }
        self.request(&[], unit, pdu);
    }

    /// Send a request on a clear serial line, right behind `noise`, which can't start a frame
    fn request(&mut self, noise: &[u8], unit: u8, pdu: &[u8]) {
        let mut reply = reply(unit, pdu, &mut self.expected, self.served.denied);
        // every unit applies a broadcast write, authorized or not, and none answers
        if unit == 0 && matches!(pdu[0], 5 | 6 | 15 | 16) {
            for memory in self.expected.values_mut() {
                let _ = answer(pdu[0], &pdu[1..], memory, None);
            }
            reply = None;
        }
        self.pipe.push(&[noise, &rtu(unit, pdu)].concat());
        self.run_until(Duration::ZERO);
        self.check_sent(Some(reply.into_iter().map(|pdu| rtu(unit, &pdu)).collect()));
    }

    /// Have unit 7 answer a read of its registers with a request to `unit`, which nobody may run
    fn exchange(&mut self, unit: u8, pdu: &[u8]) {
        let mut registers = rtu(unit, pdu);
        registers.resize(registers.len().next_multiple_of(2), 0);
        if !(self.serial && self.clear) || registers.len() > 250 {
            return;
        }
        let mut answer = vec![3, registers.len() as u8];
        answer.extend(&registers);
        let answer = rtu(7, &answer);
        // its first bytes may happen to be a request to unit 7, which would be read as one
        if crc(&answer[..8]) == [0, 0] {
            return;
        }
        let count = (registers.len() / 2) as u16;
        self.request(&[], 7, &[&[3], words(0, count).as_slice()].concat());
        self.pipe.push(&answer);
        self.run_until(Duration::ZERO);
        self.check_sent(Some(Vec::new()));
    }

    /// Send a request right behind bytes that can't start a frame
    fn noise(&mut self, length: u8, unit: u8, pdu: &[u8]) {
        // no function has this code, and with it the last byte starts at most a read
        let noise = vec![0xAA; length.into()];
        // the noise may happen to make another frame
        let alone = frames(&[noise.as_slice(), &rtu(unit, pdu)].concat()).len() == 1;
        if self.serial && self.clear && is_whole(pdu) && alone {
            self.request(&noise, unit, pdu);
        }
    }

    /// The serial line was silent for so long that the session holds nothing of an earlier frame
    fn cleared(&mut self) {
        self.clear = true;
        self.arrived.clear();
    }

    /// Send bytes that may be anything
    fn bytes(&mut self, bytes: &[u8]) {
        self.pipe.push(bytes);
        self.run_until(Duration::ZERO);
        if self.serial {
            self.clear = false;
            self.arrived.extend(bytes);
            return self.check_sent(None);
        }
        self.stream.extend(bytes);
        let mut replies = Vec::new();
        let bad = loop {
            match self.stream.next() {
                Ok(Some(adu)) => {
                    let pdu = reply(adu.unit, &adu.pdu, &mut self.expected, self.served.denied);
                    replies.extend(pdu.map(|pdu| mbap(adu.tx_id, adu.unit, &pdu)));
                }
                Ok(None) => break false,
                Err(_) => break true,
            }
        };
        assert_eq!(
            self.closed, bad,
            "the session is open or closed when it shouldn't be"
        );
        self.check_sent(Some(replies));
    }

    /// Check what the session sent since the last check, exactly if it's known what it should be
    fn check_sent(&mut self, expected: Option<Vec<Vec<u8>>>) {
        let sent = std::mem::take(&mut self.sent);
        let replied = !sent.is_empty();
        match expected {
            Some(expected) => assert_eq!(sent, expected, "the wrong replies"),
            None if !self.serial => assert!(sent.is_empty(), "a reply to nothing: {sent:02X?}"),
            None => {
                for frame in sent {
                    let (unit, pdu) = open_rtu(&frame);
                    assert!(
                        self.expected.contains_key(&unit),
                        "a reply from unit {unit}"
                    );
                    assert!((2..=253).contains(&pdu.len()), "a reply of a wrong length");
                }
            }
        }
        if (replied || self.served.units != self.expected) && self.serial && !self.clear {
            // only a whole valid frame to a unit served, or to all, may have run
            let frames = frames(&self.arrived);
            let ran = |(unit, _): &(u8, _)| *unit == 0 || self.expected.contains_key(unit);
            assert!(frames.iter().any(ran), "no request ran");
            // which one did is unknown, so go on from what it did
            self.expected.clone_from(&self.served.units);
        }
        assert_eq!(self.served.units, self.expected, "the wrong writes");
    }
}

/// Run `case`, and panic if the session misbehaves
pub fn run(case: &Case) {
    let mut harness = Harness::new(case);
    for step in &case.steps {
        harness.step(step);
        if harness.closed {
            assert!(!harness.serial, "a session on a serial line closed");
            return;
        }
    }
    harness.run_until(LONG_SILENCE);
    harness.check_sent(None);
    harness.cleared();
    harness.stream = Stream::default();
    if harness.serial {
        harness.pdu(0, 2, &[4, 0, 9, 0, 2]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_model_answers_as_the_standard_says() {
        let memory = &mut Memory::new(100, 4);
        assert_eq!(
            answer(1, &[0, 0, 0, 10], memory, None),
            Ok(vec![2, 0b0100_1001, 0b10])
        );
        assert_eq!(
            answer(3, &[0, 1, 0, 2], memory, None),
            Ok(vec![4, 0, 31, 0, 62])
        );
        assert_eq!(
            answer(3, &[0, 1, 0, 126], memory, None),
            Err(ILLEGAL_DATA_VALUE)
        );
        assert_eq!(
            answer(3, &[0xFF, 0xFF, 0, 2], memory, None),
            Err(ILLEGAL_DATA_ADDRESS)
        );
        assert_eq!(answer(3, &[0, 100, 0, 1], memory, None), Err(4));
        assert_eq!(
            answer(3, &[0, 1, 0, 2], memory, Some(3)),
            Err(ILLEGAL_FUNCTION)
        );
        assert_eq!(
            answer(15, &[0, 1, 0, 2, 1, 0b01], memory, None),
            Ok(vec![0, 1, 0, 2])
        );
        assert_eq!(answer(1, &[0, 1, 0, 2], memory, None), Ok(vec![1, 0b01]));
        assert_eq!(answer(7, &[], memory, None), Err(ILLEGAL_FUNCTION));
    }
}
