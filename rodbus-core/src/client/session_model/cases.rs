// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! What is generated: a list of requests, and how the peer and the I/O loop behave

use core::num::NonZeroUsize;
use core::time::Duration;

use proptest::prelude::*;

use super::messages::EXCEPTIONS;
use super::peer::{Say, What, When};
use super::requests::{Ask, Block};
use crate::app::types::strategies::{ranges, values};
use crate::app::types::AddressRange;
use crate::driver::EndReason;
use crate::test_support::Link;

/// A request, which is made once there is room for it
#[derive(Clone, Debug)]
pub(super) struct Asked {
    pub(super) unit: u8,
    pub(super) timeout: Duration,
    pub(super) ask: Ask,
    /// for a run, after how many events nothing waits for it any more
    pub(super) abandon_after: Option<usize>,
}

#[derive(Clone, Debug)]
pub(super) struct Case {
    pub(super) link: Link,
    /// over TCP, like `max_timeouts`
    pub(super) window: NonZeroUsize,
    pub(super) max_timeouts: Option<NonZeroUsize>,
    /// the transaction id of the first frame, unless it's the one a new session starts with
    pub(super) first_tx_id: Option<u16>,
    /// when the port opened, in ms
    pub(super) opened: u64,
    /// what the peer sends before the first request is made
    pub(super) first: Option<Say>,
    pub(super) asked: Vec<Asked>,
    /// what the peer sends for each frame, starting over when they run out
    pub(super) says: Vec<Vec<Say>>,
    /// a request comes in together with the next read, rather than as soon as there is room
    pub(super) asks_with_reads: bool,
    /// how many ms late every poll is that waited or read
    pub(super) late: u64,
    /// how many ms a write takes
    pub(super) writing: u64,
    /// the session ends after this many polls, unless it's over before
    pub(super) end: Option<(usize, EndReason)>,
}

pub(super) fn case(link: Link) -> impl Strategy<Value = Case> {
    let session = (
        prop::sample::select(vec![1, 2, 3, 4, 128]),
        prop::option::of(1..=3usize),
        prop::sample::select(vec![None, Some(0xFE), Some(0xFFFD)]),
        0..20u64,
        prop::option::weighted(0.2, (0..40usize, end_reason())),
    );
    let pace = (
        any::<bool>(),
        prop_oneof![2 => Just(0), 1 => 0..10u64, 1 => 0..70u64],
        prop_oneof![Just(0), 0..350u64],
    );
    let asked = (
        prop::option::weighted(0.3, say()),
        prop::collection::vec(asked(), 1..=6),
    );
    let says = prop::collection::vec(says(), 1..=12);
    (session, pace, asked, says).prop_map(move |(session, pace, (first, asked), says)| {
        let (asks_with_reads, late, writing) = pace;
        let (window, max_timeouts, first_tx_id, opened, end) = session;
        Case {
            link,
            window: NonZeroUsize::new(window).unwrap(),
            max_timeouts: max_timeouts.and_then(NonZeroUsize::new),
            first_tx_id,
            opened,
            first,
            asked,
            says: says.concat(),
            asks_with_reads,
            late,
            writing,
            end,
        }
    })
}

fn end_reason() -> impl Strategy<Value = EndReason> {
    prop_oneof![
        Just(EndReason::Disconnected),
        Just(EndReason::Disabled),
        Just(EndReason::Shutdown),
    ]
}

fn asked() -> impl Strategy<Value = Asked> {
    (
        prop::sample::select(vec![0, 1, 1, 1, 255]),
        prop::sample::select(vec![1, 200, 200, 1000]),
        ask(),
        prop::option::weighted(0.3, prop_oneof![Just(0), 1..6usize]),
    )
        .prop_map(|(unit, timeout, ask, abandon_after)| Asked {
            unit,
            timeout: Duration::from_millis(timeout),
            ask,
            abandon_after,
        })
}

fn ask() -> impl Strategy<Value = Ask> {
    prop_oneof![
        3 => block().prop_map(Ask::Read),
        1 => any::<(u16, bool)>().prop_map(|(index, on)| Ask::WriteCoil(index, on)),
        1 => any::<(u16, u16)>().prop_map(|(index, value)| Ask::WriteRegister(index, value)),
        1 => several().prop_map(|(start, coils)| Ask::WriteCoils(start, coils)),
        1 => several().prop_map(|(start, registers)| Ask::WriteRegisters(start, registers)),
        5 => run(),
    ]
}

/// The values of a write of several, which may be one
fn several<T: Arbitrary + Clone>() -> impl Strategy<Value = (u16, Vec<T>)> {
    prop_oneof![values(1..=1), values(2..=20)]
}

/// A few addresses of a table, or as many as one request can read
fn block() -> impl Strategy<Value = Block> {
    (1..=4u8).prop_flat_map(|function| {
        let most = if function <= 2 { 2000 } else { 125 };
        let range = prop_oneof![8 => ranges(1..=17), 1 => ranges(most..=most)];
        range.prop_map(move |range| Block { function, range })
    })
}

/// Blocks moved apart, so that none overlap and each is a request of its own, in any order
fn run() -> impl Strategy<Value = Ask> {
    let slots = Just([0u16, 1, 2, 3, 4, 5, 6, 7]).prop_shuffle();
    (prop::collection::vec(block(), 1..=8), slots).prop_map(|(mut blocks, slots)| {
        for (block, slot) in blocks.iter_mut().zip(slots) {
            let start = slot.saturating_mul(2001);
            block.range = AddressRange::try_new(start, block.range.count()).unwrap();
        }
        Ask::Run(blocks)
    })
}

/// What the peer sends for the next few frames
fn says() -> impl Strategy<Value = Vec<Vec<Say>>> {
    let soon = |what| {
        (what, 0..10u64).prop_map(|(what, ms)| Say {
            what,
            when: When::After(ms),
            split: None,
        })
    };
    let at_once = Say {
        what: What::Answer,
        when: When::After(0),
        split: None,
    };
    prop_oneof![
        3 => soon(Just(What::Answer).boxed()).prop_map(|x| vec![vec![x]]),
        3 => prop::collection::vec(say(), 0..=2).prop_map(|x| vec![x]),
        // something that may be the wrong answer, and the right one with it
        1 => say().prop_map(move |x| vec![vec![Say { split: None, ..x }, at_once]]),
        // whether it ends a row of timeouts
        1 => soon(what().boxed()).prop_map(|x| vec![vec![], vec![x], vec![]]),
    ]
}

fn what() -> impl Strategy<Value = What> {
    let codes = EXCEPTIONS.map(|(code, _)| code);
    prop_oneof![
        12 => Just(What::Answer),
        4 => prop::sample::select(codes.to_vec()).prop_map(What::Exception),
        2 => Just(What::OtherFunction),
        3 => prop::sample::select(vec![0, 1, 3, 255]).prop_map(What::FromUnit),
        2 => prop::sample::select(vec![1, 2, 0x100, u16::MAX]).prop_map(What::OtherTx),
        2 => (1..=5usize).prop_map(What::Garbage),
    ]
}

fn say() -> impl Strategy<Value = Say> {
    let when = prop_oneof![
        3 => (0..20u64).prop_map(When::After),
        2 => (0..=90u64).prop_map(When::AroundDeadline),
    ];
    let split = prop::option::weighted(0.3, (1..=12usize, 0..=60u64));
    (what(), when, split).prop_map(|(what, when, split)| Say { what, when, split })
}
