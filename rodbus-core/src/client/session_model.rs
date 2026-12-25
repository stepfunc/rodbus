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

use ::core::num::NonZeroUsize;
use ::core::time::Duration;

use proptest::prelude::*;
use proptest::strategy::ValueTree;
use proptest::test_runner::TestRunner;

use super::*;
use crate::app::error::{AduParseError, FrameParseError, RequestError, RequestErrorDetail};
use crate::app::exception::ExceptionCode;
use crate::app::types::Indexed;
use crate::driver::{EndReason, Fault};
use crate::test_support::{
    at, frame, register_value, Link, CHAR_TIME_AT_9600, READ_REGISTER, T3_5_AT_9600,
};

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
            Reply::Garbage if self.link != Link::Tcp => Err(TIMED_OUT),
            Reply::Garbage => {
                return Expected {
                    tx_id,
                    outcome: None,
                    closes: Some(Fault::from(UNKNOWN_PROTOCOL)),
                };
            }
            _ if self.is_broadcast(unit) => Err(TIMED_OUT),
            Reply::Silence | Reply::LateAfterTimeout(..) => Err(TIMED_OUT),
            Reply::Answer(value)
            | Reply::OtherUnitThenAnswer { value, .. }
            | Reply::OtherTxThenAnswer { value, .. } => holds(value),
            Reply::Exception(_, exception) => Err(RequestErrorDetail::Exception(exception).into()),
            Reply::WrongFunction => Err(RequestErrorDetail::BadResponse(
                AduParseError::UnknownResponseFunction(0x01, 0x03, 0x83),
            )
            .into()),
        };
        let closes = if outcome == Err(TIMED_OUT) {
            self.timeouts = self.timeouts.saturating_add(1);
            self.max_timeouts
                .filter(|max| self.timeouts >= max.get())
                .map(|max| Fault::max_timeouts(max.get()))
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
    /// how long a request takes on the line
    sending: Duration,
    /// how long the line must be quiet before a request
    gap: Duration,
    /// how long a request made now waits until it's written
    delay: Duration,
}

impl Run {
    fn new(link: Link, max_timeouts: Option<NonZeroUsize>) -> Self {
        let (client, sending, gap) = match link {
            Link::Tcp => (
                Client::tcp(max_timeouts, NonZeroUsize::MIN),
                Duration::ZERO,
                Duration::ZERO,
            ),
            Link::Rtu => (
                Client::rtu(9600, at(0)),
                // every request has 8 bytes
                CHAR_TIME_AT_9600.saturating_mul(8),
                T3_5_AT_9600,
            ),
        };
        Self {
            harness: Harness::new(client),
            reads: Reads::new(),
            model: Model::new(link, max_timeouts),
            sending,
            gap,
            delay: gap,
        }
    }

    /// Check that the session wrote nothing and completed nothing that wasn't taken yet
    fn assert_quiet(&mut self) {
        assert_eq!(self.harness.take_written(), []);
        assert_eq!(self.reads.take(), []);
    }

    /// The clock moves `by`, and the session does nothing before the end of that
    fn quiet_for(&mut self, by: Duration) {
        if let Some(just_before) = by.checked_sub(INSTANT) {
            self.harness.advance(just_before);
            self.assert_quiet();
            self.harness.advance(INSTANT);
        }
    }

    /// Make the request of `step`, which the peer replies to, and check what the session writes,
    /// what the request reports and when, against the model. Returns what the peer did, and why
    /// the session closed, if it did
    fn step(&mut self, step: Step) -> (Kind, Option<Fault>) {
        let link = self.model.link;
        let Expected {
            tx_id,
            outcome,
            closes,
        } = self.model.request(step);
        self.harness.send(read(&self.reads, step.unit));
        self.quiet_for(self.delay);
        let request = frame(link, tx_id, step.unit, &READ_REGISTER);
        assert_eq!(self.harness.take_written(), request);

        self.harness.receive(&reply_bytes(link, tx_id, step));
        // the reply came as the request was written, so the line is busy with the request until
        // then; a timeout outlasts both that and the gap
        self.delay = self.sending.saturating_add(self.gap);
        if outcome == Some(Err(TIMED_OUT)) {
            self.quiet_for(self.sending.saturating_add(TIMEOUT));
            self.delay = Duration::ZERO;
        }
        // the request of a session that closes fails once it ended, see [`Self::end`]
        let completed = outcome.filter(|_| closes.is_none());
        assert_eq!(self.reads.take(), Vec::from_iter(completed));
        assert_eq!(self.harness.closed(), closes);

        let mut kind = step.kind();
        if let Reply::LateAfterTimeout(value, pause) = step.reply {
            if closes.is_some() {
                // there is no session left to answer
                kind = Kind::Silence;
            } else {
                let late = frame(link, tx_id, step.unit, &register_value(value));
                self.harness.receive(&late);
                self.harness.advance(pause.duration());
                self.delay = self.gap.saturating_sub(pause.duration());
            }
        }
        self.assert_quiet();
        (kind, closes)
    }

    /// End the session, which closed for `fault`, and check what its last request fails with
    fn end(self, fault: Fault) {
        self.harness.end(EndReason::Fault(fault));
        let error = if fault == Fault::from(UNKNOWN_PROTOCOL) {
            RequestErrorDetail::BadFrame(UNKNOWN_PROTOCOL).into()
        } else {
            TIMED_OUT
        };
        assert_eq!(self.reads.take(), [Err(error)]);
    }
}

/// Run a session of `steps`, checking each against the model, and return the kinds of those that
/// ran, and why the session closed, if it did
fn check(
    link: Link,
    max_timeouts: Option<NonZeroUsize>,
    steps: &[Step],
) -> (Vec<Kind>, Option<Fault>) {
    let mut run = Run::new(link, max_timeouts);
    let mut kinds = vec![];
    for step in steps {
        let (kind, closes) = run.step(*step);
        kinds.push(kind);
        if let Some(fault) = closes {
            run.end(fault);
            return (kinds, closes);
        }
    }
    // the session is still open
    run.step(Step {
        unit: 1,
        reply: Reply::Answer(0x1234),
    });
    (kinds, None)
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
/// exactly these kinds of steps, and close for exactly these reasons or not at all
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
    let mut seen = alloc::collections::BTreeSet::new();
    let mut reached = vec![];
    for _ in 0..128 {
        let (max_timeouts, steps) = strategy.new_tree(&mut runner).unwrap().current();
        let (ran, closes) = check(link, max_timeouts, &steps);
        seen.extend(ran);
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
            Some(Fault::max_timeouts(1)),
            Some(Fault::max_timeouts(2)),
            Some(Fault::max_timeouts(3)),
            Some(Fault::max_timeouts(4)),
            Some(Fault::from(UNKNOWN_PROTOCOL)),
        ],
    );
}

/// The cases only RTU framing runs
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
