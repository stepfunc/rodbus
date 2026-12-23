// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! A client session, given requests and sent answers: right, wrong, late, damaged and any other bytes
//!
//! The harness makes each request's frame itself, and the session must write exactly that.
//!
//! The harness predicts what each poll does. Over TCP it reads the answers' stream of bytes itself, and
//! keeps each request's deadline, so it knows how every request ends, at which poll, and when the session
//! does.
//!
//! On a serial line only the silence says where a frame starts again after bytes that aren't one. So the
//! harness knows the frames that arrived since the request was written up to the first bytes that aren't
//! one, and the first of them from the request's unit must end it. After that, the request succeeds or
//! gets an exception only if a whole valid frame that says so arrived. It times out exactly at its
//! deadline, which counts from the end of its transmission, and the pause before each request is exact.
//!
//! Time passes while the session reads and writes, and before it's polled. In every case each request
//! ends exactly once, the session never gets stuck, and everything it logs is formatted.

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
    coils, later, mbap, pack, padded, rtu, unpack, values, words, Address, Arrived, Count, Pace,
    Pipe, Stream,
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
    /// a request the session takes and has no time to write
    last: Option<Call>,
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
    /// the right answer right behind another unit's
    Behind {
        seed: u8,
        unit: u8,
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
    deadline: MonotonicTime,
    /// what arrived on a serial line since it was written
    arrived: Arrived,
}

const TIMEOUT: Outcome = Outcome::Failed(RequestErrorKind::ResponseTimeout);

impl Sent {
    /// On a serial line, the first answer from its unit, if nothing before it can be misread. Unit 0 is
    /// every unit, and none answers
    fn answer(&self) -> Option<Outcome> {
        let answers = self.arrived.answers();
        let mut mine = answers
            .iter()
            .filter(|(unit, _)| *unit == self.call.unit && *unit != 0);
        mine.next().map(|(_, pdu)| self.call.kind.outcome(pdu))
    }

    /// Check what a poll of a session on a serial line did at `now`, and return whether it ended the
    /// request
    fn check_poll(&self, outcomes: &[Outcome], now: MonotonicTime) -> bool {
        if let Some(answer) = self.answer() {
            assert_eq!(outcomes, [answer], "an answer didn't count");
            return true;
        }
        let due = self.deadline <= now;
        // a write to every unit succeeds once its time has passed
        let expired = match (self.call.unit, self.call.kind.function()) {
            (0, 5..) => self.call.kind.outcome(&self.call.kind.answer(0)),
            _ => TIMEOUT,
        };
        match outcomes {
            [] => assert!(!due, "a request past its deadline is in progress"),
            [outcome] if *outcome == expired => assert!(due, "a request timed out early"),
            [outcome] => {
                let frames = self.arrived.frames();
                let mut mine = frames
                    .iter()
                    .filter(|(unit, _)| *unit == self.call.unit && *unit != 0);
                let said = mine.any(|(_, pdu)| self.call.kind.outcome(pdu) == *outcome);
                assert!(said, "no frame says {outcome:?}");
            }
            _ => panic!("a request ended more than once: {outcomes:?}"),
        }
        !outcomes.is_empty()
    }
}

/// What a poll must do over TCP
#[derive(Default)]
struct Expected {
    outcomes: Vec<Outcome>,
    /// if it closes the session, what the request in progress then fails with
    close: Option<RequestErrorKind>,
}

/// A session, and what the harness expects of it
struct Harness {
    serial: bool,
    max_timeouts: u32,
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
    timeouts: u32,
    /// how the session said it can't go on, and what a request in progress fails with
    closed: Option<(EndReason, RequestErrorKind)>,
}

impl Harness {
    fn new(case: &Case) -> Self {
        let baud_rate = case
            .serial
            .then_some(if case.fast_line { 115_200 } else { 1200 });
        let mut client = match baud_rate {
            None => Client::tcp(NonZeroUsize::new(case.max_timeouts.into())),
            Some(rate) => Client::rtu(rate, MonotonicTime::default()),
        };
        client.set_decode_level(log::install(&case.log));
        Self {
            serial: case.serial,
            max_timeouts: case.max_timeouts.into(),
            client,
            pipe: Pipe::new(&case.pace, baud_rate),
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

    /// Do what the session asks for while `wait` passes
    fn run_for(&mut self, wait: Duration) {
        let end = self.pipe.after(wait);
        while self.closed.is_none() {
            let skip = self.pipe.count_poll();
            let now = self.pipe.now;
            let expected = self.expect_poll(now);
            let action = self.client.poll(now);
            let outcomes = mem::take(&mut *self.outcomes.borrow_mut());
            match &self.sent {
                Some(sent) if self.serial => {
                    if sent.check_poll(&outcomes, now) {
                        self.sent = None;
                    }
                }
                _ => assert_eq!(outcomes, expected.outcomes, "requests ended wrongly"),
            }
            assert_eq!(
                matches!(action, Action::Close { .. }),
                expected.close.is_some(),
                "the session is open or closed when it shouldn't be"
            );
            match action {
                Action::Transmit { .. } if skip => {}
                Action::Transmit { tx, .. } => {
                    let (call, frame) = self.staged.take().expect("a frame without a request");
                    assert_eq!(tx.chunk(), frame, "the wrong request");
                    let sent_at = self.pipe.write(frame.len());
                    tx.written(self.pipe.now);
                    let (_, tx_id) = self.last.clone().unwrap();
                    self.sent = Some(Sent {
                        deadline: later(sent_at, call.timeout()),
                        call,
                        tx_id,
                        arrived: Arrived::new(),
                    });
                }
                Action::Wait {
                    wait: Wait::Read { read, deadline, .. },
                    ..
                } => {
                    let idle = self.staged.is_none() && self.sent.is_none();
                    assert_eq!(read.has_room(), idle, "the wrong room for a request");
                    let due = self.sent.as_ref().map(|sent| sent.deadline);
                    let in_time = due.is_none_or(|due| deadline.is_some_and(|x| x <= due));
                    assert!(in_time, "a wait past a request's deadline");
                    if let Some(bytes) = self.pipe.read(read, skip) {
                        self.stream.extend(&bytes);
                        if let Some(sent) = &mut self.sent {
                            sent.arrived.extend(&bytes, now);
                        }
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
                    self.pipe.wait_for_line(deadline);
                }
                Action::Close { fault, .. } => {
                    self.closed = expected.close.map(|kind| (EndReason::Fault(fault), kind));
                }
            }
        }
    }

    /// What a poll at `now` must do over TCP: read every whole frame that arrived, then time out the
    /// request in progress
    fn expect_poll(&mut self, now: MonotonicTime) -> Expected {
        let mut expected = Expected::default();
        if self.serial {
            return expected;
        }
        loop {
            match self.stream.next() {
                Ok(Some(adu)) => {
                    let answers =
                        |sent: &mut Sent| (sent.tx_id, sent.call.unit) == (adu.tx_id, adu.unit);
                    if let Some(sent) = self.sent.take_if(answers) {
                        self.timeouts = 0;
                        expected.outcomes.push(sent.call.kind.outcome(&adu.pdu));
                    }
                }
                Ok(None) => break,
                Err(_) => {
                    expected.close = Some(RequestErrorKind::BadFrame);
                    return expected;
                }
            }
        }
        if let Some(sent) = self.sent.take_if(|sent| sent.deadline <= now) {
            self.timeouts += 1;
            if self.timeouts == self.max_timeouts {
                expected.close = Some(RequestErrorKind::ResponseTimeout);
                self.sent = Some(sent);
            } else {
                expected.outcomes.push(TIMEOUT);
            }
        }
        expected
    }

    /// Give the session a request, and return whether it took it
    fn stage(&mut self, call: &Call) -> bool {
        let Some(request) = call.request(&self.outcomes) else {
            return false;
        };
        let idle = self.staged.is_none() && self.sent.is_none();
        if let Err(request) = self.client.send(request) {
            assert!(!idle, "a session with room refused a request");
            request.fail(EndReason::Disconnected);
            let outcomes = mem::take(&mut *self.outcomes.borrow_mut());
            let refused = Outcome::Failed(RequestErrorKind::NoConnection);
            assert_eq!(outcomes, [refused], "a refused request ended wrongly");
            return false;
        }
        assert!(idle, "a session without room took a request");
        let tx_id = self.next_tx_id;
        self.next_tx_id = tx_id.wrapping_add(1);
        let frame = self.frame(tx_id, call.unit, &call.kind.request());
        self.last = Some((call.clone(), tx_id));
        self.staged = Some((call.clone(), frame));
        true
    }

    fn send(&mut self, call: &Call) {
        if self.stage(call) {
            self.run_for(Duration::ZERO);
            assert!(self.staged.is_none(), "a request that wasn't written");
        }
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
            Answer::Behind { seed, unit } => {
                let other = self.frame(tx_id, *unit, &right(seed));
                [other, self.frame(tx_id, call.unit, &right(&!seed))].concat()
            }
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
        self.pipe.push(bytes);
        self.run_for(Duration::ZERO);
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
            Step::Silence(ms) => self.run_for(Duration::from_millis((*ms).into())),
        }
    }

    /// End the session, which fails the request in progress or not written yet
    fn end(self, end: &End) {
        let (reason, kind) = self.closed.unwrap_or(match end {
            End::Disconnected => (EndReason::Disconnected, RequestErrorKind::NoConnection),
            End::Disabled => (EndReason::Disabled, RequestErrorKind::NoConnection),
            End::Shutdown => (EndReason::Shutdown, RequestErrorKind::Shutdown),
            End::Failed => {
                let reason = EndReason::Io(ErrorKind::BrokenPipe.into());
                (reason, RequestErrorKind::Io)
            }
        });
        self.client.end(reason);
        let unfinished = self.sent.is_some() || self.staged.is_some();
        let expected = unfinished.then_some(Outcome::Failed(kind));
        assert_eq!(
            self.outcomes.take(),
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
    if let (Some(call), None) = (&case.last, &harness.closed) {
        harness.stage(call);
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
