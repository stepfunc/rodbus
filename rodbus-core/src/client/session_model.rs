// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! Any client session against a model of it: which frame it writes and when, how long it waits, when
//! it has room for a request, what every request completes with, and why the session closes
//!
//! A case is a list of requests of every kind, runs of read sets too, and what the peer sends for
//! each frame it gets: the answer, an exception, frames that answer something else, bytes that are no
//! frame, or nothing. They come soon, around the deadline or in two parts. The test is the I/O loop,
//! whose writes take time and whose polls may be late, so it checks each action the core returns.
//!
//! Over RTU, bytes that follow a partial frame the core dropped, or join one it holds, would make the
//! reader search them for a frame, which the reader's own properties cover. So the peer doesn't send
//! the rest of a dropped frame, and starts no frame before the silence that ends a partial one.

use ::core::mem::take;
use ::core::num::NonZeroUsize;
use ::core::ops::ControlFlow;
use ::core::time::Duration;
use alloc::collections::VecDeque;

use proptest::prelude::*;

use super::*;
use crate::app::error::{FrameParseError, RequestErrorKind};
use crate::app::exception::ExceptionCode;
use crate::app::period::Period;
use crate::app::types::strategies::{packed_bits, packed_registers};
use crate::app::types::{AddressRange, Indexed, ReadBitsRange, ReadRegistersRange, UnitId};
use crate::driver::{EndReason, Fault, MonotonicTime, Read, Transmit, Wait};
use crate::test_support::{at, fill, frame, plus, Link, CHAR_TIME_AT_9600, T3_5_AT_9600};

/// How long the line is silent before an RTU reader at 9600 baud drops a partial frame
const SILENCE: Duration = Duration::from_millis(50);

/// How long before its deadline the earliest answer around it comes
const BEFORE_DEADLINE: Duration = Duration::from_millis(45);

/// The bytes of a TCP header with a protocol id that isn't Modbus
const BAD_HEADER: [u8; 7] = [0, 0, 0xCA, 0xFE, 0, 2, 1];

/// A byte that starts no RTU answer: the function it would be before isn't one
const NOISE: u8 = 0x7F;

/// Values of one table, by the function that reads it
#[derive(Clone, Debug)]
struct Block {
    function: u8,
    start: u16,
    count: u16,
}

impl Block {
    fn pdu(&self) -> Vec<u8> {
        words(self.function, self.start, self.count)
    }

    fn range(&self) -> AddressRange {
        AddressRange::try_new(self.start, self.count).unwrap()
    }
}

/// What the application asks for
#[derive(Clone, Debug)]
enum Ask {
    Read(Block),
    WriteCoil(u16, bool),
    WriteRegister(u16, u16),
    WriteCoils(u16, Vec<bool>),
    WriteRegisters(u16, Vec<u16>),
    /// A run of a read set, which nothing waits for any more after this many responses
    Run(Vec<Block>, Option<usize>),
}

impl Ask {
    /// The PDUs of its requests (MODBUS Application Protocol Specification V1.1b3 6.1-6.6, 6.11, 6.12)
    fn pdus(&self) -> VecDeque<Vec<u8>> {
        let several = |function, start, count: usize, data: Vec<u8>| {
            let mut pdu = words(function, start, count.try_into().unwrap());
            pdu.push(data.len().try_into().unwrap());
            pdu.extend(data);
            pdu
        };
        match self {
            Self::Read(block) => [block.pdu()].into(),
            Self::WriteCoil(index, on) => [words(5, *index, if *on { 0xFF00 } else { 0 })].into(),
            Self::WriteRegister(index, value) => [words(6, *index, *value)].into(),
            Self::WriteCoils(start, x) => [several(15, *start, x.len(), packed_bits(x))].into(),
            Self::WriteRegisters(start, x) => {
                [several(16, *start, x.len(), packed_registers(x))].into()
            }
            Self::Run(blocks, _) => blocks.iter().map(Block::pdu).collect(),
        }
    }
}

/// A PDU of a function code and two words
fn words(function: u8, first: u16, second: u16) -> Vec<u8> {
    [&[function][..], &first.to_be_bytes(), &second.to_be_bytes()].concat()
}

/// The function code of `pdu`, and the two words after it
fn parts(pdu: &[u8]) -> (u8, u16, u16) {
    let &[function, a, b, c, d, ..] = pdu else {
        panic!("a request has at least 5 bytes: {pdu:?}");
    };
    (
        function,
        u16::from_be_bytes([a, b]),
        u16::from_be_bytes([c, d]),
    )
}

/// The addresses a read asks for
fn addresses(start: u16, count: u16) -> impl Iterator<Item = u16> {
    (start..=u16::MAX).take(count.into())
}

/// The answer to `request` of a device whose values depend on `seed`, so that no two answers of a
/// session are taken for each other
fn answer(request: &[u8], seed: u16) -> Vec<u8> {
    let (function, start, count) = parts(request);
    let values = addresses(start, count).map(|x| x.wrapping_mul(31) ^ seed.wrapping_mul(977));
    let data = match function {
        1 | 2 => packed_bits(&values.map(|x| x.count_ones() % 2 == 1).collect::<Vec<_>>()),
        3 | 4 => packed_registers(&values.collect::<Vec<_>>()),
        _ => return words(function, start, count),
    };
    let mut pdu = vec![function, data.len().try_into().unwrap()];
    pdu.extend(data);
    pdu
}

/// What a sink gets
#[derive(Clone, Debug, PartialEq)]
enum Event {
    /// The function, and each address with its value, a bit as 0 or 1. A write gives the two words of
    /// its request
    Values(u8, Vec<(u16, u16)>),
    /// A run succeeded
    Done,
    Failed(RequestErrorKind),
}

/// What `request` gets from `pdu`, which over RTU may be the late answer to another one
fn outcome(request: &[u8], pdu: &[u8]) -> Event {
    let (function, first, second) = parts(request);
    if let [code, exception] = *pdu {
        if code == function | 0x80 {
            assert_eq!(exception, 2);
            let exception = ExceptionCode::IllegalDataAddress;
            return Event::Failed(RequestErrorKind::Exception(exception));
        }
    }
    // the values don't matter for whether it fits
    if pdu.len() != answer(request, 0).len() || pdu[0] != function {
        return Event::Failed(RequestErrorKind::BadResponse);
    }
    let addresses = addresses(first, second);
    match function {
        1 | 2 => {
            let bits = pdu[2..]
                .iter()
                .flat_map(|byte| (0..8).map(move |bit| u16::from(byte >> bit & 1)));
            Event::Values(function, addresses.zip(bits).collect())
        }
        3 | 4 => {
            let words = pdu[2..].as_chunks().0.iter();
            let registers = words.map(|x| u16::from_be_bytes(*x));
            Event::Values(function, addresses.zip(registers).collect())
        }
        _ if request.starts_with(pdu) => wrote(request),
        _ => Event::Failed(RequestErrorKind::BadResponse),
    }
}

/// What a write that succeeds completes with
fn wrote(request: &[u8]) -> Event {
    let (function, first, second) = parts(request);
    Event::Values(function, vec![(first, second)])
}

/// The sinks of one request, of which it uses the one for its kind
struct Sinks {
    /// of the request, since a sink doesn't get it
    function: u8,
    bits: Results<Vec<Indexed<bool>>>,
    registers: Results<Vec<Indexed<u16>>>,
    coil: Results<Indexed<bool>>,
    register: Results<Indexed<u16>>,
    range: Results<AddressRange>,
    run: Results<RunEvent>,
}

impl Sinks {
    fn new(function: u8) -> Self {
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

    /// The events since the last call
    fn take(&self) -> Vec<Event> {
        fn events<T, F>(function: u8, sink: &Results<T>, words: F) -> Vec<Event>
        where
            F: Fn(T) -> Vec<(u16, u16)>,
        {
            let event = |x| Event::Values(function, words(x));
            let results = sink.take().into_iter();
            results
                .map(|x| x.map_or_else(|err| Event::Failed(err.kind()), event))
                .collect()
        }
        let bit = |x: &Indexed<bool>| (x.index, x.value.into());
        let register = |x: &Indexed<u16>| (x.index, x.value);
        let on = |x: Indexed<bool>| vec![(x.index, if x.value { 0xFF00 } else { 0 })];
        let run = self.run.take().into_iter().map(|x| match x {
            Ok(RunEvent::Response(values)) => response(&values),
            Ok(RunEvent::Done) => Event::Done,
            Err(err) => Event::Failed(err.kind()),
        });
        [
            events(self.function, &self.bits, |x| x.iter().map(bit).collect()),
            events(self.function, &self.registers, |x| {
                x.iter().map(register).collect()
            }),
            events(self.function, &self.coil, on),
            events(self.function, &self.register, |x| vec![register(&x)]),
            events(self.function, &self.range, |x| vec![(x.start(), x.count())]),
            run.collect(),
        ]
        .concat()
    }

    /// The request of `ask`
    fn request(&self, unit: u8, timeout: Duration, ask: &Ask) -> Request<Recorded> {
        let unit = UnitId::new(unit);
        let timeout = Period::saturating(timeout);
        match ask {
            Ask::Read(block) if block.function <= 2 => {
                let range = ReadBitsRange::new(block.range()).unwrap();
                let make = if block.function == 1 {
                    Request::read_coils
                } else {
                    Request::read_discrete_inputs
                };
                make(unit, timeout, range, self.bits.sink())
            }
            Ask::Read(block) => {
                let range = ReadRegistersRange::new(block.range()).unwrap();
                let make = if block.function == 3 {
                    Request::read_holding_registers
                } else {
                    Request::read_input_registers
                };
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
            Ask::Run(blocks, _) => {
                let builder = blocks.iter().fold(ReadSet::builder(), |builder, block| {
                    let add = match block.function {
                        1 => ReadSetBuilder::coils,
                        2 => ReadSetBuilder::discrete_inputs,
                        3 => ReadSetBuilder::holding_registers,
                        _ => ReadSetBuilder::input_registers,
                    };
                    add(builder, block.start, block.count).unwrap()
                });
                Request::read_set(unit, timeout, &builder.build().unwrap(), self.run.sink())
            }
        }
    }
}

/// The values of one response of a run, which all are of the table its first one names
fn response(values: &[ReadSetValue]) -> Event {
    let values: Vec<(u8, (u16, u16))> = values
        .iter()
        .map(|value| match value {
            ReadSetValue::Coil(x) => (1, (x.index, x.value.into())),
            ReadSetValue::DiscreteInput(x) => (2, (x.index, x.value.into())),
            ReadSetValue::HoldingRegister(x) => (3, (x.index, x.value)),
            ReadSetValue::InputRegister(x) => (4, (x.index, x.value)),
        })
        .collect();
    let function = values[0].0;
    assert!(values.iter().all(|x| x.0 == function));
    Event::Values(function, values.into_iter().map(|x| x.1).collect())
}

/// A request, made this many ms after the one before it completed
#[derive(Clone, Debug)]
struct Asked {
    pause: u64,
    unit: u8,
    timeout: Duration,
    ask: Ask,
}

/// What the peer sends
#[derive(Copy, Clone, Debug)]
enum What {
    Answer,
    Exception,
    /// The answer to a request with another function
    OtherFunction,
    /// The answer, but from another unit
    OtherUnit,
    /// The answer, but with a transaction id this far from the request's
    OtherTx(u16),
    /// Bytes that are no frame: a bad header, which ends a TCP session, or this much noise on a line
    Garbage(usize),
}

#[derive(Copy, Clone, Debug)]
enum When {
    /// This many ms after the frame was sent, or after what the peer sent before
    After(u64),
    /// This many ms after [`BEFORE_DEADLINE`]
    AroundDeadline(u64),
}

/// One thing the peer sends for a frame it got
#[derive(Copy, Clone, Debug)]
struct Say {
    what: What,
    when: When,
    /// it comes in two parts: how many bytes the first has at most, and how many ms are between them
    split: Option<(usize, u64)>,
}

#[derive(Clone, Debug)]
struct Case {
    link: Link,
    window: usize,
    /// over TCP
    max_timeouts: Option<NonZeroUsize>,
    first_tx_id: u16,
    /// when the port opened, in ms
    opened: u64,
    asked: Vec<Asked>,
    /// what the peer sends for each frame, starting over when they run out
    says: Vec<Vec<Say>>,
    /// how many ms late every poll is that waited, and how many a write takes
    late: u64,
    writing: u64,
    /// end the session after this many polls
    end: Option<(usize, EndReason)>,
}

/// What a read brought
#[derive(Clone, Debug)]
enum Arrival {
    Frame { tx_id: u16, unit: u8, pdu: Vec<u8> },
    BadHeader,
}

/// Bytes on their way to the client
struct Piece {
    at: MonotonicTime,
    bytes: Vec<u8>,
    /// it's the rest of the piece before it
    rest: bool,
    /// what is whole with it
    whole: Option<Arrival>,
}

/// A frame the client staged or sent
#[derive(Clone)]
struct Sent {
    unit: u8,
    timeout: Duration,
    pdu: Vec<u8>,
}

/// The request in progress
struct Active {
    unit: u8,
    timeout: Duration,
    run: bool,
    unsent: VecDeque<Vec<u8>>,
    unanswered: usize,
}

/// The session as its contract says it is
struct Model {
    link: Link,
    window: usize,
    max_timeouts: Option<NonZeroUsize>,
    /// the transaction id of the next frame
    tx_id: u16,
    /// response timeouts in a row
    timeouts: usize,
    active: Option<Active>,
    staged: Option<Sent>,
    /// the frames that wait for an answer, the oldest first, each with its transaction id
    in_flight: VecDeque<(u16, Sent)>,
    /// when those are given up
    deadline: MonotonicTime,
    /// since when the line is quiet
    quiet: MonotonicTime,
    /// when an RTU reader read the start of a frame that isn't whole
    partial: Option<MonotonicTime>,
}

impl Model {
    fn is_broadcast(&self, sent: &Sent) -> bool {
        self.link == Link::Rtu && sent.unit == 0
    }

    fn is_idle(&self) -> bool {
        self.active.is_none() && self.staged.is_none() && self.in_flight.is_empty()
    }

    fn silent_at(&self) -> Option<MonotonicTime> {
        self.partial.map(|since| plus(since, SILENCE))
    }

    /// When a wait to read ends without one
    fn waits_until(&self) -> Option<MonotonicTime> {
        let deadline = (!self.in_flight.is_empty()).then_some(self.deadline);
        [deadline, self.silent_at()].into_iter().flatten().min()
    }

    /// The silence drops a partial frame
    fn drop_partial(&mut self, now: MonotonicTime) {
        if self.silent_at().is_some_and(|at| at <= now) {
            self.partial = None;
        }
    }

    /// A poll at `now` with what was read since the last: the events it causes, and whether it closes
    /// the session. What was read counts before a deadline that passed
    fn poll(&mut self, now: MonotonicTime, read: Vec<Arrival>) -> (Vec<Event>, Option<Fault>) {
        let mut events = vec![];
        for arrival in read {
            match arrival {
                Arrival::Frame { tx_id, unit, pdu } => {
                    self.receive(now, (tx_id, unit), &pdu, &mut events);
                }
                Arrival::BadHeader => {
                    let fault = Fault::from(FrameParseError::UnknownProtocolId(0xCAFE));
                    return (events, Some(fault));
                }
            }
        }
        self.drop_partial(now);
        if self.staged.is_some() {
            return (events, None);
        }
        if !self.in_flight.is_empty() && self.deadline <= now {
            if let Some(fault) = self.time_out(&mut events) {
                return (events, Some(fault));
            }
        }
        if let Some(active) = &mut self.active {
            if self.in_flight.len() < self.window {
                self.staged = active.unsent.pop_front().map(|pdu| Sent {
                    unit: active.unit,
                    timeout: active.timeout,
                    pdu,
                });
            }
        }
        (events, None)
    }

    /// A frame answers the oldest one in flight, if it's from its unit, over TCP with its transaction
    /// id too, and that isn't a broadcast
    fn receive(
        &mut self,
        now: MonotonicTime,
        (tx_id, unit): (u16, u8),
        pdu: &[u8],
        events: &mut Vec<Event>,
    ) {
        let Some((oldest, sent)) = self.in_flight.front().cloned() else {
            return;
        };
        let matches = sent.unit == unit && (self.link == Link::Rtu || oldest == tx_id);
        if !matches || self.is_broadcast(&sent) {
            return;
        }
        self.in_flight.pop_front();
        self.deadline = plus(now, sent.timeout);
        self.timeouts = 0;
        let Some(active) = &mut self.active else {
            return;
        };
        let event = outcome(&sent.pdu, pdu);
        active.unanswered = active.unanswered.checked_sub(1).unwrap();
        let ends = active.unanswered == 0;
        let run = active.run;
        let failed = matches!(event, Event::Failed(_));
        events.push(event);
        if failed || ends {
            self.active = None;
        }
        if ends && run && !failed {
            events.push(Event::Done);
        }
    }

    /// Nothing answered in time: give up every frame in flight, and the request with them, as one
    /// timeout. A broadcast write succeeds with that
    fn time_out(&mut self, events: &mut Vec<Event>) -> Option<Fault> {
        let (_, sent) = self.in_flight[0].clone();
        self.in_flight.clear();
        self.timeouts = self.timeouts.saturating_add(1);
        if let Some(max) = self.max_timeouts.filter(|max| max.get() == self.timeouts) {
            return Some(Fault::max_timeouts(max.get()));
        }
        self.active.take()?;
        let write = parts(&sent.pdu).0 > 4;
        let broadcast = self.is_broadcast(&sent);
        events.push(if broadcast && write {
            wrote(&sent.pdu)
        } else {
            Event::Failed(RequestErrorKind::ResponseTimeout)
        });
        None
    }

    /// The staged frame was written by `now`; returns its transaction id, when it was sent, and what it
    /// is. Over RTU that's once its last bit is on the line, and what was read of a partial frame can't
    /// be the start of its answer
    fn written(&mut self, now: MonotonicTime, length: usize) -> (u16, MonotonicTime, Sent) {
        let sent = self.staged.take().unwrap();
        let tx_id = self.tx_id;
        self.tx_id = tx_id.wrapping_add(1);
        let mut sent_at = now;
        if self.link == Link::Rtu {
            let on_the_line = CHAR_TIME_AT_9600.saturating_mul(length.try_into().unwrap());
            sent_at = plus(now, on_the_line);
            self.quiet = sent_at;
            self.partial = None;
        }
        self.deadline = plus(sent_at, sent.timeout);
        self.in_flight.push_back((tx_id, sent.clone()));
        (tx_id, sent_at, sent)
    }
}

/// A session next to its model, with its application, its peer and its I/O loop
struct Run<'a> {
    case: &'a Case,
    model: Model,
    now: MonotonicTime,
    /// the requests not made yet
    asked: VecDeque<Asked>,
    /// when the next one is made, once the one before it completed
    ask_at: Option<MonotonicTime>,
    /// those of the request in progress, unless nothing waits for it any more
    sinks: Option<Sinks>,
    /// how many responses that is after, for a run
    abandon_after: Option<usize>,
    /// how many frames the peer got
    frames: usize,
    /// what is on its way to the client, in order
    wire: VecDeque<Piece>,
    /// what was read since the last poll
    read: Vec<Arrival>,
}

impl<'a> Run<'a> {
    fn new(case: &'a Case) -> Self {
        let now = at(case.opened);
        Self {
            case,
            model: Model {
                link: case.link,
                window: match case.link {
                    Link::Tcp => case.window,
                    Link::Rtu => 1,
                },
                max_timeouts: case.max_timeouts.filter(|_| case.link == Link::Tcp),
                tx_id: case.first_tx_id,
                timeouts: 0,
                active: None,
                staged: None,
                in_flight: VecDeque::new(),
                deadline: now,
                quiet: now,
                partial: None,
            },
            now,
            asked: case.asked.iter().cloned().collect(),
            ask_at: None,
            sinks: None,
            abandon_after: None,
            frames: 0,
            wire: VecDeque::new(),
            read: vec![],
        }
    }

    fn client(&self) -> Client<Recorded> {
        let window = NonZeroUsize::new(self.case.window).unwrap();
        match self.case.link {
            Link::Tcp => Client::tcp(self.case.max_timeouts, window),
            Link::Rtu => Client::rtu(9600, self.now),
        }
        .numbered_from(self.case.first_tx_id)
    }

    fn run(mut self) {
        let mut client = self.client();
        for polls in 0..5000 {
            if let Some((_, reason)) = self.case.end.filter(|(after, _)| *after == polls) {
                return self.end(client, reason);
            }
            match self.step(&mut client) {
                ControlFlow::Continue(()) => {}
                ControlFlow::Break(Some(fault)) => {
                    return self.end(client, EndReason::Fault(fault));
                }
                ControlFlow::Break(None) => return,
            }
        }
        panic!("the session never ends");
    }

    /// Poll the client and do what it asks, which must be what the model expects. Breaks once it closed
    /// the session for a fault, or once nothing more will happen
    fn step(&mut self, client: &mut Client<Recorded>) -> ControlFlow<Option<Fault>> {
        let read = take(&mut self.read);
        let (events, closes) = self.model.poll(self.now, read);
        let action = client.poll(self.now);
        self.check_events(&events);
        let wait = match action {
            Action::Close { fault } => {
                assert_eq!(Some(fault), closes);
                return ControlFlow::Break(Some(fault));
            }
            Action::Transmit { tx } => {
                self.write(tx);
                return ControlFlow::Continue(());
            }
            Action::Wait { wait } => wait,
        };
        assert_eq!(closes, None);
        match wait {
            Wait::Until { deadline } => {
                assert!(self.case.link == Link::Rtu && self.model.staged.is_some());
                assert_eq!(deadline, plus(self.model.quiet, T3_5_AT_9600));
                self.sleep_until(deadline);
            }
            Wait::Read { read, deadline } => {
                assert!(self.model.staged.is_none(), "a frame is to be sent");
                assert_eq!(deadline, self.model.waits_until());
                assert_eq!(read.has_room(), self.model.is_idle());
                match self.make_request() {
                    Some(request) => client.send(request).unwrap(),
                    None if self.wait(read) => {}
                    None => return ControlFlow::Break(None),
                }
            }
        }
        ControlFlow::Continue(())
    }

    /// Check what the sinks got, and stop waiting for a run after its last response that matters
    fn check_events(&mut self, expected: &[Event]) {
        let Some(sinks) = &self.sinks else {
            return assert_eq!(expected, []);
        };
        assert_eq!(sinks.take(), expected);
        self.abandon_after = self
            .abandon_after
            .map(|after| after.saturating_sub(expected.len()));
        if self.model.active.is_some() && self.abandon_after == Some(0) {
            self.abandon();
        }
    }

    /// Nothing waits for the run any more, so no more of its frames are staged. What its sinks still
    /// get doesn't matter
    fn abandon(&mut self) {
        self.sinks.take().unwrap().run.abandon();
        self.model.active = None;
    }

    /// The session ends for `reason`, which a request in progress fails with, once
    fn end(&mut self, client: Client<Recorded>, reason: EndReason) {
        client.end(reason);
        let kind = match reason {
            EndReason::Fault(x) if x.is_max_timeouts() => RequestErrorKind::ResponseTimeout,
            EndReason::Fault(_) => RequestErrorKind::BadFrame,
            EndReason::Shutdown => RequestErrorKind::Shutdown,
            _ => RequestErrorKind::NoConnection,
        };
        let failed = self.model.active.take().map(|_| Event::Failed(kind));
        self.check_events(failed.as_slice());
    }

    /// The I/O loop wakes at `time`, or somewhat later
    fn sleep_until(&mut self, time: MonotonicTime) {
        self.now = plus(self.now.max(time), Duration::from_millis(self.case.late));
    }

    /// Write the frame the client offers, which the peer then replies to
    fn write(&mut self, tx: Transmit<'_, Client<Recorded>>) {
        let staged = self.model.staged.as_ref().expect("nothing is to be sent");
        let expected = frame(self.case.link, self.model.tx_id, staged.unit, &staged.pdu);
        assert_eq!(tx.chunk(), expected);
        if self.case.link == Link::Rtu {
            assert!(self.now >= plus(self.model.quiet, T3_5_AT_9600));
        }
        self.now = plus(self.now, Duration::from_millis(self.case.writing));
        tx.written(self.now);
        let (tx_id, sent_at, sent) = self.model.written(self.now, expected.len());
        if self.model.active.is_some() && self.abandon_after == Some(0) {
            self.abandon();
        }

        let says = self.case.says.iter().cycle().nth(self.frames).unwrap();
        self.frames = self.frames.checked_add(1).unwrap();
        let mut time = sent_at;
        for say in says {
            time = match say.when {
                When::After(ms) => plus(time, Duration::from_millis(ms)),
                When::AroundDeadline(ms) => {
                    let earliest = sent.timeout.checked_sub(BEFORE_DEADLINE).unwrap();
                    time.max(plus(plus(sent_at, earliest), Duration::from_millis(ms)))
                }
            };
            time = self.say(say, time, tx_id, &sent);
        }
    }

    /// The peer sends `say` for the frame `sent` at `time`; returns when the last of it arrives
    fn say(&mut self, say: &Say, time: MonotonicTime, tx_id: u16, sent: &Sent) -> MonotonicTime {
        let right = answer(&sent.pdu, self.frames.try_into().unwrap());
        let function = sent.pdu[0];
        let (tx_id, unit, pdu) = match say.what {
            What::Answer => (tx_id, sent.unit, right),
            What::Exception => (tx_id, sent.unit, vec![function | 0x80, 2]),
            What::OtherFunction => {
                let other = if function == 6 { 5 } else { 6 };
                (tx_id, sent.unit, words(other, 0, 0))
            }
            What::OtherUnit => (tx_id, sent.unit ^ 2, right),
            What::OtherTx(by) => (tx_id.wrapping_add(by), sent.unit, right),
            What::Garbage(count) => {
                let (bytes, whole) = match self.case.link {
                    Link::Tcp => (BAD_HEADER.to_vec(), Some(Arrival::BadHeader)),
                    Link::Rtu => (vec![NOISE; count], None),
                };
                return self.push(time, bytes, false, whole);
            }
        };
        let bytes = frame(self.case.link, tx_id, unit, &pdu);
        let whole = Some(Arrival::Frame { tx_id, unit, pdu });
        let Some((first, ms)) = say.split else {
            return self.push(time, bytes, false, whole);
        };
        let first = first.min(bytes.len().checked_sub(1).unwrap());
        let (first, rest) = bytes.split_at_checked(first).unwrap();
        let time = self.push(time, first.to_vec(), false, None);
        let time = plus(time, Duration::from_millis(ms));
        self.push(time, rest.to_vec(), true, whole)
    }

    /// Put bytes on the wire that arrive at `time`, or with the last before them if that's later
    fn push(
        &mut self,
        time: MonotonicTime,
        bytes: Vec<u8>,
        rest: bool,
        whole: Option<Arrival>,
    ) -> MonotonicTime {
        let at = self.wire.back().map_or(time, |last| last.at.max(time));
        self.wire.push_back(Piece {
            at,
            bytes,
            rest,
            whole,
        });
        at
    }

    /// The next request, if it's time for it
    fn make_request(&mut self) -> Option<Request<Recorded>> {
        if !self.model.is_idle() {
            return None;
        }
        let pause = Duration::from_millis(self.asked.front()?.pause);
        let ask_at = *self.ask_at.get_or_insert(plus(self.now, pause));
        if self.now < ask_at {
            return None;
        }
        self.ask_at = None;
        let Asked {
            unit, timeout, ask, ..
        } = self.asked.pop_front()?;
        let unsent = ask.pdus();
        let sinks = Sinks::new(unsent[0][0]);
        let request = sinks.request(unit, timeout, &ask);
        self.model.active = Some(Active {
            unit,
            timeout,
            run: matches!(ask, Ask::Run(..)),
            unanswered: unsent.len(),
            unsent,
        });
        self.sinks = Some(sinks);
        self.abandon_after = match ask {
            Ask::Run(_, after) => after,
            _ => None,
        };
        Some(request)
    }

    /// Wait until the client wants to be polled, a request is made or bytes arrive, which are then
    /// read. Returns false if none of that will happen
    fn wait(&mut self, read: Read<'_, Client<Recorded>>) -> bool {
        let arrives = self.next_arrival();
        let wakes = [self.model.waits_until(), self.ask_at];
        let wakes = wakes.into_iter().flatten().min();
        match (arrives, wakes) {
            (Some(arrives), wakes) if wakes.is_none_or(|wakes| arrives <= wakes) => {
                self.sleep_until(arrives);
                self.receive(read);
            }
            (_, Some(wakes)) => self.sleep_until(wakes),
            (_, None) => return false,
        }
        true
    }

    /// When the next bytes arrive. The rest of a frame whose start the client dropped never does, and
    /// what follows a partial frame does only once the silence ended that
    fn next_arrival(&mut self) -> Option<MonotonicTime> {
        let rtu = self.case.link == Link::Rtu;
        while rtu && self.model.partial.is_none() && self.wire.front()?.rest {
            self.wire.pop_front();
        }
        let next = self.wire.front()?;
        let after = self.model.silent_at().filter(|_| !next.rest);
        Some(after.map_or(next.at, |silent_at| silent_at.max(next.at)))
    }

    /// Read what arrived by now, as much as there is space for
    fn receive(&mut self, mut read: Read<'_, Client<Recorded>>) {
        self.model.drop_partial(self.now);
        let space = read.space().len();
        let mut bytes = vec![];
        while bytes.len() < space && self.next_arrival().is_some_and(|at| at <= self.now) {
            let mut piece = self.wire.pop_front().unwrap();
            let room = space.checked_sub(bytes.len()).unwrap();
            if let Some((now, later @ [_, ..])) = piece.bytes.split_at_checked(room) {
                self.wire.push_front(Piece {
                    bytes: later.to_vec(),
                    rest: true,
                    whole: piece.whole.take(),
                    ..piece
                });
                piece.bytes = now.to_vec();
            }
            bytes.extend(piece.bytes);
            if self.case.link == Link::Rtu {
                self.model.partial = piece.whole.is_none().then_some(self.now);
            }
            self.read.extend(piece.whole);
        }
        if !bytes.is_empty() {
            assert_eq!(fill(read, &bytes, self.now), bytes.len());
            self.model.quiet = self.model.quiet.max(self.now);
        }
    }
}

/// The largest count of a read, and a few
fn count(function: u8) -> impl Strategy<Value = u16> {
    let largest = if function <= 2 { 2000 } else { 125 };
    prop_oneof![8 => 1..=17u16, 1 => Just(largest)]
}

fn block() -> impl Strategy<Value = Block> {
    (1..=4u8).prop_flat_map(|function| {
        (count(function), prop_oneof![0..50u16, Just(u16::MAX)]).prop_map(move |(count, start)| {
            // at most the start of the range that ends with the last address
            let last = u16::MAX.checked_sub(count).unwrap().checked_add(1).unwrap();
            Block {
                function,
                start: start.min(last),
                count,
            }
        })
    })
}

/// Blocks that don't overlap, so each is one request of the run
fn run() -> impl Strategy<Value = Ask> {
    let blocks = prop::collection::vec((1..=4u8).prop_flat_map(|x| (Just(x), count(x))), 1..=8);
    (blocks, prop::option::weighted(0.25, 0..6usize)).prop_map(|(blocks, abandon_after)| {
        let starts = (0..8u16).map(|x| x.saturating_mul(2001));
        let block = |((function, count), start)| Block {
            function,
            start,
            count,
        };
        Ask::Run(
            blocks.into_iter().zip(starts).map(block).collect(),
            abandon_after,
        )
    })
}

fn ask() -> impl Strategy<Value = Ask> {
    let start = || prop_oneof![any::<u16>(), Just(u16::MAX)].prop_map(|x| x.min(65_500));
    prop_oneof![
        3 => block().prop_map(Ask::Read),
        1 => any::<(u16, bool)>().prop_map(|(index, on)| Ask::WriteCoil(index, on)),
        1 => any::<(u16, u16)>().prop_map(|(index, value)| Ask::WriteRegister(index, value)),
        1 => (start(), prop::collection::vec(any::<bool>(), 1..=20)).prop_map(|(x, y)| Ask::WriteCoils(x, y)),
        1 => (start(), prop::collection::vec(any::<u16>(), 1..=20))
            .prop_map(|(x, y)| Ask::WriteRegisters(x, y)),
        5 => run(),
    ]
}

fn asked() -> impl Strategy<Value = Asked> {
    (
        prop_oneof![2 => Just(0), 1 => 0..100u64],
        prop::sample::select(vec![0u8, 1, 1, 1, 255]),
        prop::sample::select(vec![200u64, 1000]).prop_map(Duration::from_millis),
        ask(),
    )
        .prop_map(|(pause, unit, timeout, ask)| Asked {
            pause,
            unit,
            timeout,
            ask,
        })
}

fn say() -> impl Strategy<Value = Say> {
    let what = prop_oneof![
        12 => Just(What::Answer),
        3 => Just(What::Exception),
        1 => Just(What::OtherFunction),
        2 => Just(What::OtherUnit),
        2 => prop::sample::select(vec![1u16, 2, 0x100, u16::MAX]).prop_map(What::OtherTx),
        2 => (1..=5usize).prop_map(What::Garbage),
    ];
    let when = prop_oneof![
        3 => (0..20u64).prop_map(When::After),
        2 => (0..=90u64).prop_map(When::AroundDeadline),
    ];
    let split = prop::option::weighted(0.3, (1..=12usize, 0..=60u64));
    (what, when, split).prop_map(|(what, when, split)| Say { what, when, split })
}

/// An answer at once, or anything
fn says() -> impl Strategy<Value = Vec<Say>> {
    let answer = (0..10u64).prop_map(|ms| Say {
        what: What::Answer,
        when: When::After(ms),
        split: None,
    });
    prop_oneof![
        3 => answer.prop_map(|x| vec![x]),
        3 => prop::collection::vec(say(), 0..=2),
    ]
}

fn case(link: Link) -> impl Strategy<Value = Case> {
    let reasons = vec![
        EndReason::Disconnected,
        EndReason::Disabled,
        EndReason::Shutdown,
    ];
    let session = (
        prop::sample::select(vec![1usize, 2, 3, 4, 128]),
        prop::option::of(1..=3usize).prop_map(|max| max.and_then(NonZeroUsize::new)),
        prop::sample::select(vec![0u16, 0xFE, 0xFFFD]),
        0..20u64,
        prop::option::weighted(0.2, (0..40usize, prop::sample::select(reasons))),
    );
    let pace = (
        prop_oneof![Just(0), 0..10u64],
        prop_oneof![Just(0), 0..150u64],
    );
    (
        session,
        pace,
        prop::collection::vec(asked(), 1..=6),
        prop::collection::vec(says(), 1..=16),
    )
        .prop_map(move |(session, (late, writing), asked, says)| {
            let (window, max_timeouts, first_tx_id, opened, end) = session;
            Case {
                link,
                window,
                max_timeouts,
                first_tx_id,
                opened,
                asked,
                says,
                late,
                writing,
                end,
            }
        })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    // Catches a frame that is wrong, early or never sent, more in flight than the window or over RTU
    // than one, a deadline that starts from the wrong moment, an answer given to the wrong request, a
    // miscounted timeout, and a request that completes twice, never or with the wrong result
    #[test]
    fn tcp_sessions_match_the_model(case in case(Link::Tcp)) {
        Run::new(&case).run();
    }

    #[test]
    fn rtu_sessions_match_the_model(case in case(Link::Rtu)) {
        Run::new(&case).run();
    }
}
