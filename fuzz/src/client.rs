// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! A client session, given requests and sent answers: right, wrong, late, damaged and any other bytes
//!
//! The harness makes each request's frame itself, and the session must write exactly that.
//!
//! Over TCP the harness reads the answers' stream of bytes itself, and keeps each request's deadline, so
//! it knows how every request ends and when, and when the session does.
//!
//! On a serial line an answer doesn't say which request it's for, and only the silence says where a
//! frame starts again. So there the harness checks that the right answer, if it's all that arrived since
//! the request was written, completes the request, and that no request succeeds or gets an exception
//! unless the bytes that arrived since hold a whole valid frame that says so.
//!
//! In every case each request ends exactly once, the session never gets stuck, and everything it logs
//! is formatted.

use std::any::Any;
use std::cell::RefCell;
use std::io::ErrorKind;
use std::mem;
use std::num::NonZeroUsize;
use std::rc::Rc;
use std::time::Duration;

use arbitrary::Arbitrary;
use rodbus_core::app::{
    AddressRange, BitIterator, ExceptionCode, Indexed, Period, ReadBitsRange, ReadRegistersRange,
    RegisterIterator, RequestError, RequestErrorKind, UnitId,
};
use rodbus_core::client::{
    Action, Client, Complete, Completions, LimitedWrite, Request, WriteMultiple,
};
use rodbus_core::driver::{EndReason, MonotonicTime, Wait};

use crate::log::{self, Level};
use crate::wire::{
    coils, mbap, pack, padded, rtu, unpack, values, words, Address, Count, Pace, Pipe, Stream,
};

/// What the harness does in one run
#[derive(Arbitrary, Debug)]
pub struct Case {
    serial: bool,
    fast_line: bool,
    /// how many timeouts in a row end a TCP session, without a limit if it's zero
    max_timeouts: u8,
    log: Level,
    pace: Pace,
    steps: Vec<Step>,
    end: End,
}

#[derive(Arbitrary, Debug)]
enum Step {
    Send(Call),
    /// an answer to the request in progress, or to the last one
    Answer(Answer),
    /// any PDU in a valid frame
    Pdu {
        tx_id: u16,
        unit: u8,
        pdu: Vec<u8>,
        padding: u8,
    },
    /// any bytes
    Raw(Vec<u8>),
    /// nothing for this many milliseconds
    Silence(u16),
}

#[derive(Arbitrary, Debug)]
enum End {
    Disconnected,
    Disabled,
    Shutdown,
    Failed,
}

/// The right answer, or what is changed in it
#[derive(Arbitrary, Debug)]
enum Answer {
    Right {
        seed: u8,
    },
    Exception {
        code: u8,
    },
    OtherTransaction {
        seed: u8,
        offset: u16,
    },
    OtherUnit {
        seed: u8,
        unit: u8,
    },
    Damaged {
        seed: u8,
        index: u8,
        mask: u8,
    },
    Cut {
        seed: u8,
        length: u8,
    },
    /// the right answer or an exception, up to 3 bytes shorter or longer, in a valid frame
    Resized {
        seed: u8,
        exception: bool,
        change: u8,
    },
}

#[derive(Arbitrary, Clone, Debug)]
struct Call {
    unit: u8,
    timeout: u16,
    kind: Kind,
}

#[derive(Arbitrary, Clone, Debug)]
enum Kind {
    ReadBits {
        inputs: bool,
        start: Address,
        count: Count,
    },
    ReadRegisters {
        inputs: bool,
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

/// How a request ended
#[derive(Clone, Debug, PartialEq)]
enum Outcome {
    Bits(Vec<(u16, bool)>),
    Registers(Vec<(u16, u16)>),
    /// the two words a write returns: an address and its value, or a start and a count
    Written(u16, u16),
    Failed(RequestErrorKind),
    /// its sink was dropped
    Lost,
}

/// What an answer that isn't right gives
const BAD: Outcome = Outcome::Failed(RequestErrorKind::BadResponse);

/// Where the outcomes of a session's requests go, in order
type Outcomes = Rc<RefCell<Vec<Outcome>>>;

enum Sinks {}

impl Completions for Sinks {
    type Sink<T: 'static> = Sink;
    type Bits = ReadSink;
    type Registers = ReadSink;
}

struct Sink(Option<Outcomes>);

impl Sink {
    fn report(mut self, outcome: Outcome) {
        self.0.take().unwrap().borrow_mut().push(outcome);
    }
}

impl Drop for Sink {
    fn drop(&mut self) {
        if let Some(outcomes) = self.0.take() {
            outcomes.borrow_mut().push(Outcome::Lost);
        }
    }
}

fn failed(err: RequestError) -> Outcome {
    Outcome::Failed(err.kind())
}

impl<T: 'static> Complete<Result<T, RequestError>> for Sink {
    fn complete(self, result: Result<T, RequestError>) {
        self.report(result.map_or_else(failed, |value| written(&value)));
    }
}

/// The outcome of a write that returned `value`
fn written(value: &dyn Any) -> Outcome {
    if let Some(coil) = value.downcast_ref::<Indexed<bool>>() {
        Outcome::Written(coil.index, coil.value.into())
    } else if let Some(register) = value.downcast_ref::<Indexed<u16>>() {
        Outcome::Written(register.index, register.value)
    } else if let Some(range) = value.downcast_ref::<AddressRange>() {
        Outcome::Written(range.start(), range.count())
    } else {
        panic!("a write of an unknown type")
    }
}

/// The sink of a read
struct ReadSink(Sink);

impl<'a> Complete<Result<BitIterator<'a>, RequestError>> for ReadSink {
    fn complete(self, result: Result<BitIterator<'a>, RequestError>) {
        let bits = |bits: BitIterator| Outcome::Bits(bits.map(|x| (x.index, x.value)).collect());
        self.0.report(result.map_or_else(failed, bits));
    }
}

impl<'a> Complete<Result<RegisterIterator<'a>, RequestError>> for ReadSink {
    fn complete(self, result: Result<RegisterIterator<'a>, RequestError>) {
        let registers =
            |x: RegisterIterator| Outcome::Registers(x.map(|x| (x.index, x.value)).collect());
        self.0.report(result.map_or_else(failed, registers));
    }
}

impl Kind {
    fn function(&self) -> u8 {
        match self {
            Self::ReadBits { inputs, .. } => 1 + u8::from(*inputs),
            Self::ReadRegisters { inputs, .. } => 3 + u8::from(*inputs),
            Self::WriteCoil { .. } => 5,
            Self::WriteRegister { .. } => 6,
            Self::WriteCoils { .. } => 15,
            Self::WriteRegisters { .. } => 16,
        }
    }

    /// The request's first two words: an address and its value, or a start and a count
    fn head(&self) -> (u16, u16) {
        match self {
            Self::ReadBits { start, count, .. }
            | Self::ReadRegisters { start, count, .. }
            | Self::WriteCoils { start, count, .. }
            | Self::WriteRegisters { start, count, .. } => (start.0, count.0),
            Self::WriteCoil { address, on } => (address.0, if *on { 0xFF00 } else { 0 }),
            Self::WriteRegister { address, value } => (address.0, *value),
        }
    }

    /// The PDU of the request
    fn request(&self) -> Vec<u8> {
        let (first, second) = self.head();
        let mut pdu = vec![self.function()];
        pdu.extend(words(first, second));
        let data = match self {
            Self::WriteCoils { count, seed, .. } => pack(&coils(&values(*count, *seed))),
            Self::WriteRegisters { count, seed, .. } => values(*count, *seed)
                .iter()
                .flat_map(|x| x.to_be_bytes())
                .collect(),
            _ => return pdu,
        };
        pdu.push(data.len() as u8);
        pdu.extend(data);
        pdu
    }

    /// The PDU of the right answer, with values that `seed` gives a read
    fn answer(&self, seed: u8) -> Vec<u8> {
        let (first, second) = self.head();
        let size = match self {
            Self::ReadBits { .. } => usize::from(second).div_ceil(8),
            Self::ReadRegisters { .. } => usize::from(second) * 2,
            _ => 0,
        };
        let mut pdu = vec![self.function()];
        if size == 0 {
            pdu.extend(words(first, second));
        } else {
            pdu.push(size as u8);
            pdu.extend((0..size).map(|i| seed.wrapping_mul(i as u8 | 1)));
        }
        pdu
    }

    /// Whether `frame` is one valid RTU frame from `unit` that answers the request
    fn is_answer(&self, unit: u8, frame: &[u8]) -> bool {
        let Some(pdu) = frame.get(1..frame.len().saturating_sub(2)) else {
            return false;
        };
        self.outcome(pdu) != BAD && rtu(unit, pdu) == frame
    }

    /// How the request ends if it's answered with `pdu`
    fn outcome(&self, pdu: &[u8]) -> Outcome {
        let (first, second) = self.head();
        let addresses = (0..second).map(|i| first.wrapping_add(i));
        let Some((function, body)) = pdu.split_first() else {
            return BAD;
        };
        if *function == self.function() | 0x80 {
            return match body {
                [code] => Outcome::Failed(RequestErrorKind::Exception(ExceptionCode::from(*code))),
                _ => BAD,
            };
        }
        // a right answer has the length and the first bytes of any other
        let right = self.answer(0);
        if pdu.len() != right.len() || *function != right[0] {
            return BAD;
        }
        match self {
            Self::ReadBits { .. } if body[0] == right[1] => {
                Outcome::Bits(addresses.zip(unpack(&body[1..], second.into())).collect())
            }
            Self::ReadRegisters { .. } if body[0] == right[1] => {
                let values = body[1..]
                    .chunks(2)
                    .map(|x| u16::from_be_bytes([x[0], x[1]]));
                Outcome::Registers(addresses.zip(values).collect())
            }
            Self::WriteCoil { on, .. } if pdu == right => Outcome::Written(first, (*on).into()),
            Self::WriteRegister { .. } | Self::WriteCoils { .. } | Self::WriteRegisters { .. }
                if pdu == right =>
            {
                Outcome::Written(first, second)
            }
            _ => BAD,
        }
    }
}

impl Call {
    fn timeout(&self) -> Duration {
        Duration::from_millis(self.timeout.max(1).into())
    }

    /// The request, or `None` if its range or the number of its values isn't allowed
    fn request(&self, outcomes: &Outcomes) -> Option<Request<Sinks>> {
        let unit = UnitId::new(self.unit);
        let timeout = Period::saturating(self.timeout());
        // made last, since a sink that's dropped reports it
        let sink = || Sink(Some(outcomes.clone()));
        let (first, second) = self.kind.head();
        let range = AddressRange::try_new(first, second);
        Some(match &self.kind {
            Kind::ReadBits { inputs, .. } => {
                let range = ReadBitsRange::new(range.ok()?).ok()?;
                let sink = ReadSink(sink());
                match inputs {
                    false => Request::read_coils(unit, timeout, range, sink),
                    true => Request::read_discrete_inputs(unit, timeout, range, sink),
                }
            }
            Kind::ReadRegisters { inputs, .. } => {
                let range = ReadRegistersRange::new(range.ok()?).ok()?;
                let sink = ReadSink(sink());
                match inputs {
                    false => Request::read_holding_registers(unit, timeout, range, sink),
                    true => Request::read_input_registers(unit, timeout, range, sink),
                }
            }
            Kind::WriteCoil { address, on } => {
                Request::write_single_coil(unit, timeout, Indexed::new(address.0, *on), sink())
            }
            Kind::WriteRegister { address, value } => Request::write_single_register(
                unit,
                timeout,
                Indexed::new(address.0, *value),
                sink(),
            ),
            Kind::WriteCoils { start, count, seed } => {
                let write = LimitedWrite::coils(
                    WriteMultiple::try_new(start.0, coils(&values(*count, *seed))).ok()?,
                );
                Request::write_multiple_coils(unit, timeout, write.ok()?, sink())
            }
            Kind::WriteRegisters { start, count, seed } => {
                let write = WriteMultiple::try_new(start.0, values(*count, *seed)).ok()?;
                let write = LimitedWrite::registers(write).ok()?;
                Request::write_multiple_registers(unit, timeout, write, sink())
            }
        })
    }
}

/// A request the session wrote and that hasn't ended
struct Sent {
    call: Call,
    tx_id: u16,
    /// over TCP, when it times out
    deadline: MonotonicTime,
    /// everything that arrived since it was written
    arrived: Vec<u8>,
    /// in how many pieces, with time between them or not
    pieces: usize,
}

/// A session, and what the harness expects of it
struct Harness {
    serial: bool,
    max_timeouts: u8,
    client: Client<Sinks>,
    pipe: Pipe,
    outcomes: Outcomes,
    /// the frame the session must write next
    staged: Option<(Call, Vec<u8>)>,
    sent: Option<Sent>,
    /// the last request that was sent, and its transaction id
    last: Option<(Call, u16)>,
    next_tx_id: u16,
    /// what arrived over TCP and isn't yet a whole frame
    stream: Stream,
    timeouts: u8,
    /// how the session said it can't go on
    closed: Option<EndReason>,
}

impl Harness {
    fn new(case: &Case) -> Self {
        let mut client = match (case.serial, case.fast_line) {
            (false, _) => Client::tcp(NonZeroUsize::new(case.max_timeouts.into())),
            (true, false) => Client::rtu(1200, MonotonicTime::default()),
            (true, true) => Client::rtu(115_200, MonotonicTime::default()),
        };
        client.set_decode_level(log::install(&case.log));
        Self {
            serial: case.serial,
            max_timeouts: case.max_timeouts,
            client,
            pipe: Pipe::new(&case.pace),
            outcomes: Outcomes::default(),
            staged: None,
            sent: None,
            last: None,
            next_tx_id: 0,
            stream: Stream::default(),
            timeouts: 0,
            closed: None,
        }
    }

    /// Do what the session asks for while `wait` passes, then check a request that ended on a serial
    /// line. Only one can have, since the harness gives the session no other meanwhile
    fn run_for(&mut self, wait: Duration) {
        self.drive(wait);
        self.check_serial();
    }

    fn drive(&mut self, wait: Duration) {
        let end = self.pipe.after(wait);
        while self.closed.is_none() {
            let skip = self.pipe.count_poll();
            let now = self.pipe.now;
            match self.client.poll(now) {
                Action::Transmit { .. } if skip => {}
                Action::Transmit { tx, .. } => {
                    let (call, frame) = self.staged.take().expect("a frame without a request");
                    assert_eq!(tx.chunk(), frame, "the wrong request");
                    tx.written(now);
                    let deadline = self.pipe.after(call.timeout());
                    let (_, tx_id) = self.last.clone().unwrap();
                    self.sent = Some(Sent {
                        call,
                        tx_id,
                        deadline,
                        arrived: Vec::new(),
                        pieces: 0,
                    });
                }
                Action::Wait {
                    wait: Wait::Read { read, deadline, .. },
                    ..
                } => {
                    let has_room = read.has_room();
                    let idle = self.staged.is_none()
                        && (self.sent.is_none() || self.outcomes.borrow().len() == 1);
                    assert_eq!(has_room, idle, "the wrong room for a request");
                    if self.pipe.read(read, skip) {
                        continue;
                    }
                    match deadline {
                        Some(deadline) if deadline <= end => self.pipe.wait_until(deadline),
                        _ => return self.pipe.wait_until(end),
                    }
                }
                // a request waits for the line however long the harness waits
                Action::Wait {
                    wait: Wait::Until { deadline, .. },
                    ..
                } => {
                    assert!(self.serial, "a pause over TCP");
                    assert!(deadline > now, "a pause that's over");
                    self.pipe.wait_until(deadline);
                }
                Action::Close { fault, .. } => self.closed = Some(EndReason::Fault(fault)),
            }
        }
    }

    /// Whether every request has ended
    fn is_idle(&self) -> bool {
        self.staged.is_none() && (self.sent.is_none() || !self.outcomes.borrow().is_empty())
    }

    fn send(&mut self, call: &Call) {
        let Some(request) = call.request(&self.outcomes) else {
            return;
        };
        let idle = self.is_idle();
        if let Err(request) = self.client.send(request) {
            assert!(!idle, "a session with room refused a request");
            request.fail(EndReason::Disconnected);
            return self.expect(Outcome::Failed(RequestErrorKind::NoConnection));
        }
        assert!(idle, "a session without room took a request");
        let tx_id = self.next_tx_id;
        self.next_tx_id = tx_id.wrapping_add(1);
        let frame = self.frame(tx_id, call.unit, &call.kind.request());
        self.last = Some((call.clone(), tx_id));
        self.staged = Some((call.clone(), frame));
        self.run_for(Duration::ZERO);
        assert!(self.staged.is_none(), "a request that wasn't written");
    }

    fn frame(&self, tx_id: u16, unit: u8, pdu: &[u8]) -> Vec<u8> {
        match self.serial {
            true => rtu(unit, pdu),
            false => mbap(tx_id, unit, pdu),
        }
    }

    fn answer(&mut self, answer: &Answer) {
        let Some((call, tx_id)) = self.last.clone() else {
            return;
        };
        let right = |seed: &u8| call.kind.answer(*seed);
        let bytes = match answer {
            Answer::Right { seed } => self.frame(tx_id, call.unit, &right(seed)),
            Answer::Exception { code } => {
                self.frame(tx_id, call.unit, &[call.kind.function() | 0x80, *code])
            }
            Answer::OtherTransaction { seed, offset } => {
                self.frame(tx_id.wrapping_sub(*offset), call.unit, &right(seed))
            }
            Answer::OtherUnit { seed, unit } => self.frame(tx_id, *unit, &right(seed)),
            Answer::Damaged { seed, index, mask } => {
                let mut frame = self.frame(tx_id, call.unit, &right(seed));
                let index = usize::from(*index) % frame.len();
                frame[index] ^= mask;
                frame
            }
            Answer::Resized {
                seed,
                exception,
                change,
            } => {
                let mut pdu = match exception {
                    true => vec![call.kind.function() | 0x80, *seed],
                    false => right(seed),
                };
                let length = pdu.len() + usize::from(change % 7);
                pdu.resize(length.saturating_sub(3).min(253), *seed);
                self.frame(tx_id, call.unit, &pdu)
            }
            Answer::Cut { seed, length } => {
                let mut frame = self.frame(tx_id, call.unit, &right(seed));
                frame.truncate((*length).into());
                frame
            }
        };
        self.bytes(&bytes);
    }

    /// Hand the session bytes that may be anything
    fn bytes(&mut self, bytes: &[u8]) {
        if let Some(sent) = &mut self.sent {
            sent.arrived.extend(bytes);
            sent.pieces += 1;
        }
        self.pipe.push(bytes);
        self.run_for(Duration::ZERO);
        if self.serial {
            return;
        }
        self.stream.extend(bytes);
        let bad = loop {
            match self.stream.next() {
                Ok(Some(adu)) => {
                    let answers =
                        |sent: &mut Sent| (sent.tx_id, sent.call.unit) == (adu.tx_id, adu.unit);
                    if let Some(sent) = self.sent.take_if(answers) {
                        self.timeouts = 0;
                        self.expect(sent.call.kind.outcome(&adu.pdu));
                    }
                }
                Ok(None) => break false,
                Err(_) => break true,
            }
        };
        assert_eq!(
            self.closed.is_some(),
            bad,
            "the session is open or closed when it shouldn't be"
        );
        self.expect_nothing();
    }

    /// Let `wait` pass, in which a request may time out
    fn silence(&mut self, wait: Duration) {
        let end = self.pipe.after(wait);
        self.run_for(wait);
        if self.serial {
            return;
        }
        if let Some(sent) = self.sent.take_if(|sent| sent.deadline <= end) {
            self.timeouts += 1;
            if self.timeouts == self.max_timeouts {
                assert!(
                    self.closed.is_some(),
                    "a session past its limit of timeouts is open"
                );
                self.sent = Some(sent);
            } else {
                self.expect(Outcome::Failed(RequestErrorKind::ResponseTimeout));
            }
        }
        self.expect_nothing();
    }

    /// Check that `outcome` is the next, and forget it
    fn expect(&mut self, outcome: Outcome) {
        let mut outcomes = self.outcomes.borrow_mut();
        // a request the session refused fails while another is in progress
        let found = outcomes.pop();
        assert_eq!(found, Some(outcome), "a request ended wrongly");
    }

    fn expect_nothing(&self) {
        let outcomes = self.outcomes.borrow();
        assert!(
            outcomes.is_empty(),
            "a request ended that shouldn't have: {outcomes:?}"
        );
    }

    /// On a serial line, check how the request in progress ended, if it did
    fn check_serial(&mut self) {
        if !self.serial || self.outcomes.borrow().is_empty() {
            return;
        }
        let outcomes = mem::take(&mut *self.outcomes.borrow_mut());
        let sent = self.sent.take().expect("no request was in progress");
        let [outcome] = outcomes.as_slice() else {
            panic!("a request ended more than once: {outcomes:?}");
        };
        let Sent {
            call,
            arrived,
            pieces,
            ..
        } = sent;
        let broadcast = call.unit == 0 && call.kind.function() >= 5;
        match outcome {
            Outcome::Failed(RequestErrorKind::ResponseTimeout) => {
                assert!(!broadcast, "a broadcast timed out");
                let answered =
                    pieces == 1 && call.unit != 0 && call.kind.is_answer(call.unit, &arrived);
                assert!(!answered, "an answer didn't count: {arrived:02X?}");
            }
            Outcome::Written(..) if broadcast => {
                assert_eq!(*outcome, call.kind.outcome(&call.kind.answer(0)));
            }
            _ => {
                assert_ne!(call.unit, 0, "a broadcast was answered");
                assert!(
                    self.says(&call, &arrived, outcome),
                    "no frame says {outcome:?}"
                );
            }
        }
    }

    /// Whether `bytes` hold a whole valid frame that ends `call` with `outcome`
    fn says(&self, call: &Call, bytes: &[u8], outcome: &Outcome) -> bool {
        let frames = (0..bytes.len()).filter(|start| bytes[*start] == call.unit);
        frames.into_iter().any(|start| {
            let rest = &bytes[start..];
            (4..=rest.len().min(256)).any(|length| {
                let (frame, pdu) = (&rest[..length], &rest[1..length - 2]);
                call.kind.outcome(pdu) == *outcome && rtu(call.unit, pdu) == frame
            })
        })
    }

    fn step(&mut self, step: &Step) {
        match step {
            Step::Send(call) => self.send(call),
            Step::Answer(answer) => self.answer(answer),
            Step::Pdu {
                tx_id,
                unit,
                pdu,
                padding,
            } => {
                let frame = self.frame(*tx_id, *unit, &padded(pdu, *padding));
                self.bytes(&frame);
            }
            Step::Raw(bytes) => self.bytes(bytes),
            Step::Silence(ms) => self.silence(Duration::from_millis((*ms).into())),
        }
    }

    /// End the session, which fails the request in progress
    fn end(self, end: &End) {
        let reason = self.closed.unwrap_or(match end {
            End::Disconnected => EndReason::Disconnected,
            End::Disabled => EndReason::Disabled,
            End::Shutdown => EndReason::Shutdown,
            End::Failed => EndReason::Io(ErrorKind::BrokenPipe.into()),
        });
        self.client.end(reason);
        let expected = self.sent.map(|_| {
            Outcome::Failed(match reason {
                EndReason::Fault(_) if self.timeouts > 0 && self.timeouts == self.max_timeouts => {
                    RequestErrorKind::ResponseTimeout
                }
                EndReason::Fault(_) => RequestErrorKind::BadFrame,
                EndReason::Shutdown => RequestErrorKind::Shutdown,
                EndReason::Io(_) => RequestErrorKind::Io,
                _ => RequestErrorKind::NoConnection,
            })
        });
        let outcomes = self.outcomes.take();
        assert_eq!(
            outcomes,
            Vec::from_iter(expected),
            "the session's end failed the wrong requests"
        );
    }
}

/// Run `case`, and panic if the session misbehaves
pub fn run(case: &Case) {
    let mut harness = Harness::new(case);
    for step in &case.steps {
        harness.step(step);
        if harness.closed.is_some() {
            assert!(!harness.serial, "a session on a serial line closed");
            break;
        }
    }
    harness.end(&case.end);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_model_reads_answers_as_the_standard_says() {
        let read = Kind::ReadRegisters {
            inputs: false,
            start: Address(7),
            count: Count(2),
        };
        assert_eq!(read.request(), [3, 0, 7, 0, 2]);
        assert_eq!(
            read.outcome(&[3, 4, 0, 1, 2, 0]),
            Outcome::Registers(vec![(7, 1), (8, 0x200)])
        );
        assert_eq!(read.outcome(&[3, 2, 0, 1]), BAD);
        assert_eq!(read.outcome(&[4, 4, 0, 1, 2, 0]), BAD);
        let refused = RequestErrorKind::Exception(ExceptionCode::IllegalDataAddress);
        assert_eq!(read.outcome(&[0x83, 2]), Outcome::Failed(refused));
        let write = Kind::WriteCoils {
            start: Address(1),
            count: Count(3),
            seed: 0,
        };
        assert_eq!(write.request()[..6], [15, 0, 1, 0, 3, 1]);
        assert_eq!(write.outcome(&[15, 0, 1, 0, 3]), Outcome::Written(1, 3));
        assert_eq!(write.outcome(&[15, 0, 1, 0, 4]), BAD);
    }
}
