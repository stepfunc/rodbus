// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! A client session against generated replies, checked step by step against a model of the request
//! each step writes, the result it reports, when it does both, and whether the session closes
//!
//! Each case runs the session's core on its harness. Every request reads the holding register at
//! 0x10 with [`TIMEOUT`]. The peer replies the instant the request is written, or once it timed
//! out, and the next request is made as soon as the one before it completes, but for the pause
//! after a late answer. An RTU request then waits for the gap between frames before it's written.
//!
//! A session the model expects to be open after the last step must answer one more request.

use std::num::NonZeroUsize;
use std::time::Duration;

use proptest::prelude::*;
use proptest::strategy::ValueTree;
use proptest::test_runner::TestRunner;

use super::*;
#[cfg(feature = "serial")]
use crate::common::core_harness::at;
use crate::common::test_support::{frame, register_value, Link, READ_REGISTER};
use crate::error::{AduParseError, FrameParseError, RequestError};
use crate::exception::ExceptionCode;
#[cfg(feature = "serial")]
use crate::serial::test_util::{CHAR_TIME_AT_9600, T3_5_AT_9600};
use crate::types::Indexed;

/// How long after a late answer the next step follows
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Pause {
    /// less than the gap a serial line keeps between frames, so a request then waits
    WithinGap,
    PastGap,
}

impl Pause {
    fn duration(self) -> Duration {
        match self {
            Pause::WithinGap => Duration::from_millis(1),
            Pause::PastGap => Duration::from_millis(7),
        }
    }
}

/// A transaction id next to a request's
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Adjacent {
    /// the previous request's, which a late answer to it carries
    Previous,
    Next,
}

impl Adjacent {
    /// The transaction id next to `tx_id`
    fn of(self, tx_id: u16) -> u16 {
        match self {
            Adjacent::Previous => tx_id.wrapping_sub(1),
            Adjacent::Next => tx_id.wrapping_add(1),
        }
    }
}

/// What the peer does once a request is written
#[derive(Copy, Clone, Debug)]
enum Reply {
    /// the response with this value
    Answer(u16),
    /// an exception response with this code, and the exception the client reports for it
    Exception(u8, ExceptionCode),
    /// a response with another function code: one to a read of coils
    WrongFunction,
    /// a response with another value from unit `from`, which isn't the request's, then the
    /// answer with `value`
    OtherUnitThenAnswer { from: u8, value: u16 },
    /// a response with another value and a transaction id next to the request's, then the answer
    /// with `value`; TCP only, since RTU frames carry no transaction id
    OtherTxThenAnswer { tx: Adjacent, value: u16 },
    /// nothing, so the request times out
    Silence,
    /// nothing until the request timed out, then the answer, while no request is outstanding, and
    /// then a pause
    LateAfterTimeout(u16, Pause),
    /// a frame the client can't parse: a non-Modbus protocol id over TCP, which closes the session,
    /// or a wrong CRC over RTU, whose bytes the client drops, so the request times out
    Garbage,
}

/// A read of the register at 0x10 from `unit`, and what the peer does
#[derive(Copy, Clone, Debug)]
struct Step {
    unit: u8,
    reply: Reply,
}

/// The kinds of steps, to check the generator reaches each one
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Answer,
    Exception,
    WrongFunction,
    OtherUnitThenAnswer,
    OtherTxThenAnswer(Adjacent),
    Silence,
    LateAfterTimeout(Pause),
    Garbage,
}

impl Step {
    fn kind(self) -> Kind {
        match self.reply {
            Reply::Answer(_) => Kind::Answer,
            Reply::Exception(..) => Kind::Exception,
            Reply::WrongFunction => Kind::WrongFunction,
            Reply::OtherUnitThenAnswer { .. } => Kind::OtherUnitThenAnswer,
            Reply::OtherTxThenAnswer { tx, .. } => Kind::OtherTxThenAnswer(tx),
            Reply::Silence => Kind::Silence,
            Reply::LateAfterTimeout(_, pause) => Kind::LateAfterTimeout(pause),
            Reply::Garbage => Kind::Garbage,
        }
    }
}

/// What a request reports
type Outcome = Result<Vec<Indexed<u16>>, RequestError>;

/// When the model expects a session to write its requests, in the time since the session began
enum Line {
    /// at once
    Tcp,
    /// once the line has been quiet for t3.5
    #[cfg(feature = "serial")]
    Rtu { quiet_from: Duration },
}

impl Line {
    fn new(link: Link) -> Self {
        match link {
            Link::Tcp => Self::Tcp,
            #[cfg(feature = "serial")]
            Link::Rtu => Self::Rtu {
                quiet_from: Duration::ZERO,
            },
        }
    }

    /// When a request made at `now` is written, unless that has passed
    fn ready_at(&self, now: Duration) -> Duration {
        match self {
            Self::Tcp => now,
            #[cfg(feature = "serial")]
            Self::Rtu { quiet_from } => quiet_from.checked_add(T3_5_AT_9600).unwrap(),
        }
    }

    /// `length` bytes were written at `now`; returns when the last of them is sent
    fn wrote(&mut self, length: usize, now: Duration) -> Duration {
        match (self, length) {
            (Self::Tcp, _) => now,
            #[cfg(feature = "serial")]
            (Self::Rtu { quiet_from }, length) => {
                let length = u32::try_from(length).unwrap();
                let sending = CHAR_TIME_AT_9600.checked_mul(length).unwrap();
                *quiet_from = now.checked_add(sending).unwrap();
                *quiet_from
            }
        }
    }

    /// The client read a frame at `now`, with none of its own on the line
    fn read(&mut self, now: Duration) {
        match (self, now) {
            (Self::Tcp, _) => {}
            #[cfg(feature = "serial")]
            (Self::Rtu { quiet_from }, now) => *quiet_from = now,
        }
    }
}

/// What the model expects of a request
struct Expected {
    /// the transaction id it's written with
    tx_id: u16,
    /// what it reports, or nothing if the session closes before it has an answer
    outcome: Option<Outcome>,
    /// why the session closes with it, if it does
    closes: Option<Fault>,
}

/// The session as the model sees it
struct Model {
    link: Link,
    max_timeouts: Option<NonZeroUsize>,
    /// the transaction id of the next request, whatever became of the earlier ones
    next_tx_id: u16,
    /// response timeouts since the session started or since a request ended otherwise
    timeouts: usize,
}

impl Model {
    fn new(link: Link, max_timeouts: Option<NonZeroUsize>) -> Self {
        Self {
            link,
            max_timeouts,
            next_tx_id: 0,
            timeouts: 0,
        }
    }

    /// No frame answers a broadcast, which RTU sends to address 0; TCP has no broadcast
    fn is_broadcast(&self, unit: u8) -> bool {
        unit == 0 && self.link != Link::Tcp
    }

    fn request(&mut self, Step { unit, reply }: Step) -> Expected {
        let tx_id = self.next_tx_id;
        self.next_tx_id = tx_id.wrapping_add(1);
        let outcome = match reply {
            Reply::Garbage if self.link != Link::Tcp => Err(RequestError::ResponseTimeout),
            Reply::Garbage => {
                return Expected {
                    tx_id,
                    outcome: None,
                    closes: Some(Fault::BadFrame(UNKNOWN_PROTOCOL)),
                };
            }
            _ if self.is_broadcast(unit) => Err(RequestError::ResponseTimeout),
            Reply::Silence | Reply::LateAfterTimeout(..) => Err(RequestError::ResponseTimeout),
            Reply::Answer(value)
            | Reply::OtherUnitThenAnswer { value, .. }
            | Reply::OtherTxThenAnswer { value, .. } => holds(value),
            Reply::Exception(_, exception) => Err(RequestError::Exception(exception)),
            Reply::WrongFunction => Err(RequestError::BadResponse(
                AduParseError::UnknownResponseFunction(0x01, 0x03, 0x83),
            )),
        };
        let closes = if outcome == Err(RequestError::ResponseTimeout) {
            self.timeouts = self.timeouts.saturating_add(1);
            self.max_timeouts
                .filter(|max| self.timeouts >= max.get())
                .map(|max| Fault::MaxTimeouts(max.get()))
        } else {
            self.timeouts = 0;
            None
        };
        Expected {
            tx_id,
            outcome: Some(outcome),
            closes,
        }
    }
}

/// The steps a session of `steps` runs, through the one that closes it, and why the model expects
/// it to close, if it does
fn predict(
    link: Link,
    max_timeouts: Option<NonZeroUsize>,
    steps: &[Step],
) -> (&[Step], Option<Fault>) {
    let mut model = Model::new(link, max_timeouts);
    for (index, step) in steps.iter().enumerate() {
        if let Some(fault) = model.request(*step).closes {
            return (&steps[..=index], Some(fault));
        }
    }
    (steps, None)
}

/// The error of the header [`garbage`] has over TCP
const UNKNOWN_PROTOCOL: FrameParseError = FrameParseError::UnknownProtocolId(0xCAFE);

/// A frame from `unit` the client can't parse
fn garbage(link: Link, tx_id: u16, unit: u8) -> Vec<u8> {
    let mut frame = frame(link, tx_id, unit, &register_value(0));
    match link {
        Link::Tcp => {
            // the protocol id
            frame[2] = 0xCA;
            frame[3] = 0xFE;
        }
        #[cfg(feature = "serial")]
        Link::Rtu => *frame.last_mut().unwrap() ^= 0xFF,
    }
    frame
}

/// What the peer writes once the request with `tx_id` to `unit` is written, before its deadline
fn reply_bytes(link: Link, tx_id: u16, Step { unit, reply }: Step) -> Vec<u8> {
    let answer = |value| frame(link, tx_id, unit, &register_value(value));
    match reply {
        Reply::Answer(value) => answer(value),
        Reply::Exception(code, _) => frame(link, tx_id, unit, &[0x83, code]),
        Reply::WrongFunction => frame(link, tx_id, unit, &[0x01, 0x01, 0b01]),
        Reply::OtherUnitThenAnswer { from, value } => [
            frame(link, tx_id, from, &register_value(!value)),
            answer(value),
        ]
        .concat(),
        Reply::OtherTxThenAnswer { tx, value } => [
            frame(link, tx.of(tx_id), unit, &register_value(!value)),
            answer(value),
        ]
        .concat(),
        Reply::Silence | Reply::LateAfterTimeout(..) => vec![],
        Reply::Garbage => garbage(link, tx_id, unit),
    }
}

/// A session on its harness, next to the model of it
struct Run {
    harness: Harness,
    reads: Reads,
    model: Model,
    line: Line,
    /// the time since the session began
    now: Duration,
}

impl Run {
    fn new(link: Link, max_timeouts: Option<NonZeroUsize>) -> Self {
        let client = match link {
            Link::Tcp => Client::tcp(max_timeouts),
            #[cfg(feature = "serial")]
            Link::Rtu => Client::rtu(9600, at(0)),
        };
        Self {
            harness: Harness::new(client),
            reads: Reads::new(),
            model: Model::new(link, max_timeouts),
            line: Line::new(link),
            now: Duration::ZERO,
        }
    }

    fn advance(&mut self, by: Duration) {
        self.harness.advance(by);
        self.now = self.now.checked_add(by).unwrap();
    }

    /// Check that the session wrote nothing and completed nothing that wasn't taken yet
    fn assert_quiet(&mut self) {
        assert_eq!(self.harness.take_written(), []);
        assert_eq!(self.reads.take(), []);
    }

    /// The clock moves to `time`, unless that has passed, and the session does nothing before then
    fn quiet_until(&mut self, time: Duration) {
        let Some(just_before) = time.saturating_sub(self.now).checked_sub(INSTANT) else {
            return;
        };
        self.advance(just_before);
        self.assert_quiet();
        self.advance(INSTANT);
    }

    /// Make the request of `step`, which the peer replies to, and check what the session writes,
    /// what the request reports and when, against the model
    fn step(&mut self, step: Step) -> Expected {
        let link = self.model.link;
        let expected = self.model.request(step);
        self.harness.send(read(&self.reads, step.unit));
        self.quiet_until(self.line.ready_at(self.now));
        let request = frame(link, expected.tx_id, step.unit, &READ_REGISTER);
        assert_eq!(self.harness.take_written(), request);
        let sent_at = self.line.wrote(request.len(), self.now);

        self.harness
            .receive(&reply_bytes(link, expected.tx_id, step));
        if expected.outcome == Some(Err(RequestError::ResponseTimeout)) {
            self.quiet_until(sent_at.checked_add(TIMEOUT).unwrap());
        }
        assert_eq!(self.reads.take(), Vec::from_iter(expected.outcome.clone()));
        assert_eq!(self.harness.closed(), expected.closes);

        // a late answer reaches only a session that is still open
        if let (Reply::LateAfterTimeout(value, pause), None) = (step.reply, expected.closes) {
            let late = frame(link, expected.tx_id, step.unit, &register_value(value));
            self.harness.receive(&late);
            self.line.read(self.now);
            self.advance(pause.duration());
        }
        self.assert_quiet();
        expected
    }
}

/// Run a session of `steps`, checking each against the model, and return why it closed, if it did
fn check(link: Link, max_timeouts: Option<NonZeroUsize>, steps: &[Step]) -> Option<Fault> {
    let mut run = Run::new(link, max_timeouts);
    for step in steps {
        let expected = run.step(*step);
        if expected.closes.is_some() {
            // the request without an answer, and only that one, fails with the session
            let error = RequestError::NoConnection;
            run.harness.end(error);
            let failed = expected.outcome.is_none().then_some(Err(error));
            assert_eq!(run.reads.take(), Vec::from_iter(failed));
            return expected.closes;
        }
    }
    run.step(ANSWERED);
    None
}

/// Exception codes, and the exceptions the client reports for them
const EXCEPTIONS: [(u8, ExceptionCode); 4] = [
    (0x02, ExceptionCode::IllegalDataAddress),
    (0x04, ExceptionCode::ServerDeviceFailure),
    (0x0B, ExceptionCode::GatewayTargetDeviceFailedToRespond),
    (0x7F, ExceptionCode::Unknown(0x7F)),
];

fn unit() -> impl Strategy<Value = u8> {
    prop::sample::select(vec![0u8, 1, 2, 255])
}

/// A reply that lets the request time out
fn timeout() -> impl Strategy<Value = Reply> {
    prop_oneof![
        Just(Reply::Silence),
        (
            any::<u16>(),
            prop::sample::select(vec![Pause::WithinGap, Pause::PastGap]),
        )
            .prop_map(|(value, pause)| Reply::LateAfterTimeout(value, pause)),
    ]
}

/// What the peer does once it read a request to `unit`
fn reply(link: Link, unit: u8) -> BoxedStrategy<Reply> {
    let reply = prop_oneof![
        4 => any::<u16>().prop_map(Reply::Answer),
        2 => prop::sample::select(EXCEPTIONS.to_vec())
            .prop_map(|(code, exception)| Reply::Exception(code, exception)),
        1 => Just(Reply::WrongFunction),
        2 => (1..=u8::MAX, any::<u16>()).prop_map(move |(offset, value)| {
            Reply::OtherUnitThenAnswer {
                from: unit.wrapping_add(offset),
                value,
            }
        }),
        4 => timeout(),
        1 => Just(Reply::Garbage),
    ];
    match link {
        Link::Tcp => prop_oneof![
            14 => reply,
            2 => (
                prop::sample::select(vec![Adjacent::Previous, Adjacent::Next]),
                any::<u16>(),
            )
                .prop_map(|(tx, value)| Reply::OtherTxThenAnswer { tx, value }),
        ]
        .boxed(),
        #[cfg(feature = "serial")]
        Link::Rtu => reply.boxed(),
    }
}

fn step(link: Link) -> impl Strategy<Value = Step> {
    unit().prop_flat_map(move |unit| reply(link, unit).prop_map(move |reply| Step { unit, reply }))
}

/// 1 to 12 steps, with runs of timeouts as long as the largest maximum, which few runs of single
/// steps reach
fn steps(link: Link) -> impl Strategy<Value = Vec<Step>> {
    let timeouts = prop::collection::vec(
        (unit(), timeout()).prop_map(|(unit, reply)| Step { unit, reply }),
        1..=4,
    );
    let chunk = prop_oneof![
        4 => step(link).prop_map(|step| vec![step]),
        1 => timeouts,
    ];
    prop::collection::vec(chunk, 1..=12).prop_map(|chunks| {
        let mut steps = chunks.concat();
        steps.truncate(12);
        steps
    })
}

fn max_timeouts() -> impl Strategy<Value = Option<NonZeroUsize>> {
    prop::sample::select(vec![
        None,
        NonZeroUsize::new(1),
        NonZeroUsize::new(2),
        NonZeroUsize::new(3),
        NonZeroUsize::new(4),
    ])
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn tcp_sessions_match_the_model(max_timeouts in max_timeouts(), steps in steps(Link::Tcp)) {
        check(Link::Tcp, max_timeouts, &steps);
    }
}

/// Check that cases drawn as the property tests draw them, with limits from `max_timeouts`, run
/// exactly these kinds of steps, and close for exactly these reasons or not at all, by the model
fn assert_generator_reaches<M>(
    link: Link,
    max_timeouts: M,
    kinds: &[Kind],
    closings: &[Option<Fault>],
) where
    M: Strategy<Value = Option<NonZeroUsize>>,
{
    let mut runner = TestRunner::deterministic();
    let strategy = (max_timeouts, steps(link));
    let mut seen = std::collections::BTreeSet::new();
    let mut reached = vec![];
    for _ in 0..128 {
        let (max_timeouts, steps) = strategy.new_tree(&mut runner).unwrap().current();
        // the session runs no step after the one that closes it
        let (run, closes) = predict(link, max_timeouts, &steps);
        // nor does the peer answer that one late
        let answered_late = |step: &Step| matches!(step.reply, Reply::LateAfterTimeout(..));
        let run = match run.split_last() {
            Some((last, before)) if closes.is_some() && answered_late(last) => before,
            _ => run,
        };
        seen.extend(run.iter().map(|step| step.kind()));
        if !reached.contains(&closes) {
            reached.push(closes);
        }
    }
    assert_eq!(seen.into_iter().collect::<Vec<_>>(), kinds);
    for closes in closings {
        assert!(reached.contains(closes), "no case closes with {closes:?}");
    }
    assert_eq!(reached.len(), closings.len(), "{reached:?}");
}

#[test]
fn the_tcp_generator_reaches_every_step_and_ending() {
    assert_generator_reaches(
        Link::Tcp,
        max_timeouts(),
        &[
            Kind::Answer,
            Kind::Exception,
            Kind::WrongFunction,
            Kind::OtherUnitThenAnswer,
            Kind::OtherTxThenAnswer(Adjacent::Previous),
            Kind::OtherTxThenAnswer(Adjacent::Next),
            Kind::Silence,
            Kind::LateAfterTimeout(Pause::WithinGap),
            Kind::LateAfterTimeout(Pause::PastGap),
            Kind::Garbage,
        ],
        &[
            None,
            Some(Fault::MaxTimeouts(1)),
            Some(Fault::MaxTimeouts(2)),
            Some(Fault::MaxTimeouts(3)),
            Some(Fault::MaxTimeouts(4)),
            Some(Fault::BadFrame(UNKNOWN_PROTOCOL)),
        ],
    );
}

/// A read from unit 1 that times out
const SILENCE: Step = Step {
    unit: 1,
    reply: Reply::Silence,
};

/// A read from unit 1 that is answered
const ANSWERED: Step = Step {
    unit: 1,
    reply: Reply::Answer(0x1234),
};

#[test]
fn a_session_without_a_limit_stays_open_through_any_number_of_timeouts() {
    assert_eq!(check(Link::Tcp, None, &[SILENCE; 10]), None);
}

#[test]
fn an_answer_ends_a_run_of_timeouts() {
    let steps = [SILENCE, SILENCE, ANSWERED, SILENCE, SILENCE];
    // only two consecutive timeouts, so the session is still open
    assert_eq!(check(Link::Tcp, NonZeroUsize::new(3), &steps), None);
}

/// The cases only RTU framing runs
#[cfg(feature = "serial")]
mod rtu_cases {
    use super::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(128))]

        #[test]
        fn rtu_sessions_match_the_model(steps in steps(Link::Rtu)) {
            check(Link::Rtu, None, &steps);
        }
    }

    /// RTU sessions have no limit on consecutive timeouts, and drop the bytes of a bad frame
    /// rather than close
    #[test]
    fn the_rtu_generator_reaches_every_step_but_another_transaction_and_never_closes() {
        assert_generator_reaches(
            Link::Rtu,
            Just(None),
            &[
                Kind::Answer,
                Kind::Exception,
                Kind::WrongFunction,
                Kind::OtherUnitThenAnswer,
                Kind::Silence,
                Kind::LateAfterTimeout(Pause::WithinGap),
                Kind::LateAfterTimeout(Pause::PastGap),
                Kind::Garbage,
            ],
            &[None],
        );
    }
}
