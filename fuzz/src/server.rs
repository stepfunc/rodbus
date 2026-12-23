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
//! the harness expects an exact reply to a whole request sent on a line it knows is clear, and after
//! anything else only that what the session sends is one valid frame from a unit it serves. The last
//! thing in every case is a silence and a read, which must be answered.
//!
//! In every case the session never gets stuck, and everything it logs is formatted.

use std::collections::BTreeMap;
use std::time::Duration;

use arbitrary::Arbitrary;
use rodbus_core::app::{ExceptionCode, Indexed, UnitId};
use rodbus_core::driver::Wait;
use rodbus_core::server::{
    Action, Authorization, RequestHandler, RequestKind, Server, Unit, Units, WriteCoils,
    WriteRegisters,
};

use crate::log::{self, Level};
use crate::wire::{
    coils, mbap, open_rtu, pack, padded, rtu, unpack, values, words, Address, Count, Pace, Pipe,
    Stream,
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
}

impl Memory {
    fn new(broken: u16, exception: u8) -> Self {
        Self {
            broken,
            exception,
            coils: BTreeMap::new(),
            registers: BTreeMap::new(),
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
        Ok(())
    }

    fn write_single_register(&mut self, register: Indexed<u16>) -> Result<(), ExceptionCode> {
        self.check(register.index)?;
        self.registers.insert(register.index, register.value);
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
        let function = match request {
            RequestKind::ReadCoils(_) => 1,
            RequestKind::ReadDiscreteInputs(_) => 2,
            RequestKind::ReadHoldingRegisters(_) => 3,
            RequestKind::ReadInputRegisters(_) => 4,
            RequestKind::WriteSingleCoil(_) => 5,
            RequestKind::WriteSingleRegister(_) => 6,
            RequestKind::WriteMultipleCoils(_) => 15,
            RequestKind::WriteMultipleRegisters(_) => 16,
            _ => panic!("a request of an unknown kind: {request:?}"),
        };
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
/// applied to `memory` (MODBUS Application Protocol Specification V1.1b3 6 and 7)
fn answer(function: u8, body: &[u8], memory: &mut Memory, denied: u8) -> Result<Vec<u8>, u8> {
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
    if function == denied {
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
    Some(match answer(*function, body, memory, denied) {
        Ok(body) => [&[*function], body.as_slice()].concat(),
        Err(exception) => vec![function | 0x80, exception],
    })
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
}

/// Longer than the silence that ends a partial frame at any rate a case uses, and than any reply takes
const LONG_SILENCE: Duration = Duration::from_secs(5);

impl Harness {
    fn new(case: &Case) -> Self {
        let mut server = match (case.serial, case.fast_line) {
            (false, _) => Server::tcp(),
            (true, false) => Server::rtu(1200),
            (true, true) => Server::rtu(115_200),
        };
        server.set_decode_level(log::install(&case.log));
        let units: BTreeMap<_, _> = [1, 2, 255]
            .map(|id| (id, Memory::new(case.broken.0, case.exception)))
            .into();
        Self {
            serial: case.serial,
            server,
            pipe: Pipe::new(&case.pace),
            sent: Vec::new(),
            closed: false,
            expected: units.clone(),
            served: Served {
                units,
                denied: case.denied,
            },
            stream: Stream::default(),
            clear: true,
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
                    tx.written(now);
                }
                Action::Input { input, .. } => input.handle(&mut self.served).unwrap(),
                Action::Wait {
                    wait: Wait::Read { read, deadline, .. },
                    ..
                } => {
                    if self.pipe.read(read, skip) {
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
                    assert!(deadline > now, "a pause that's over");
                    self.pipe.wait_until(deadline);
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
            Step::Raw(bytes) => self.bytes(bytes),
            Step::Silence(ms) => {
                let silence = Duration::from_millis((*ms).into());
                self.run_until(silence);
                self.check_sent(None);
                self.clear |= silence >= LONG_SILENCE;
            }
        }
    }

    /// Send `pdu` in a valid frame
    fn pdu(&mut self, tx_id: u16, unit: u8, pdu: &[u8]) {
        if !self.serial {
            return self.bytes(&mbap(tx_id, unit, pdu));
        }
        // the session finds the end of a request by its function and byte count
        let whole = match pdu {
            [1..=6, _, _, _, _] => true,
            [15 | 16, _, _, _, _, count, data @ ..] => usize::from(*count) == data.len(),
            _ => false,
        };
        let served = self.expected.contains_key(&unit);
        if !(self.clear && whole && (served || unit == 0)) {
            return self.bytes(&rtu(unit, pdu));
        }
        let mut reply = reply(unit, pdu, &mut self.expected, self.served.denied);
        if unit == 0 {
            // every unit applies a broadcast write, authorized or not, and none answers
            for memory in self.expected.values_mut() {
                let _ = answer(pdu[0], &pdu[1..], memory, 0);
            }
            reply = None;
        }
        self.pipe.push(&rtu(unit, pdu));
        self.run_until(Duration::ZERO);
        self.check_sent(Some(reply.into_iter().map(|pdu| rtu(unit, &pdu)).collect()));
    }

    /// Send bytes that may be anything
    fn bytes(&mut self, bytes: &[u8]) {
        self.pipe.push(bytes);
        self.run_until(Duration::ZERO);
        if self.serial {
            self.clear = false;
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
        if self.serial && !self.clear {
            // what ran is unknown, so go on from what it did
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
    harness.clear = true;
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
            answer(1, &[0, 0, 0, 10], memory, 0),
            Ok(vec![2, 0b0100_1001, 0b10])
        );
        assert_eq!(
            answer(3, &[0, 1, 0, 2], memory, 0),
            Ok(vec![4, 0, 31, 0, 62])
        );
        assert_eq!(
            answer(3, &[0, 1, 0, 126], memory, 0),
            Err(ILLEGAL_DATA_VALUE)
        );
        assert_eq!(
            answer(3, &[0xFF, 0xFF, 0, 2], memory, 0),
            Err(ILLEGAL_DATA_ADDRESS)
        );
        assert_eq!(answer(3, &[0, 100, 0, 1], memory, 0), Err(4));
        assert_eq!(answer(3, &[0, 1, 0, 2], memory, 3), Err(ILLEGAL_FUNCTION));
        assert_eq!(
            answer(15, &[0, 1, 0, 2, 1, 0b01], memory, 0),
            Ok(vec![0, 1, 0, 2])
        );
        assert_eq!(answer(1, &[0, 1, 0, 2], memory, 0), Ok(vec![1, 0b01]));
        assert_eq!(answer(7, &[], memory, 0), Err(ILLEGAL_FUNCTION));
    }
}
