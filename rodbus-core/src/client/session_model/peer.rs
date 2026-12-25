// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The peer, and what it sent that is on its way to the client
//!
//! Over RTU, bytes that follow a partial frame the client dropped, or join one it holds, would make its
//! reader search them for a frame, which the reader's own properties cover. So the rest of a dropped
//! frame never arrives, and what follows a partial one arrives only after the silence that ends it.

use core::time::Duration;

use alloc::collections::VecDeque;

use super::cases::Case;
use super::messages::{answer, exception, words};
use super::model::{Arrival, Partial, Sent};
use crate::driver::MonotonicTime;
use crate::test_support::{at, frame, plus, Link};

/// How long before its deadline the earliest answer around it comes
const BEFORE_DEADLINE: Duration = Duration::from_millis(45);

/// The start of a TCP frame with a protocol id that isn't Modbus
const BAD_HEADER: [u8; 7] = [0, 0, 0xCA, 0xFE, 0, 2, 1];

/// A byte that starts no RTU answer, since no function has this code
const NOISE: u8 = 0x7F;

/// What the peer sends
#[derive(Copy, Clone, Debug)]
pub(super) enum What {
    Answer,
    /// An exception response with this code
    Exception(u8),
    /// The answer to a request with another function
    OtherFunction,
    /// An answer with other values from this unit, which may be the request's
    FromUnit(u8),
    /// An answer with other values and a transaction id this far from the request's
    OtherTx(u16),
    /// Bytes that are no frame: over TCP a bad header, which ends the session, over RTU this much noise
    Garbage(usize),
}

#[derive(Copy, Clone, Debug)]
pub(super) enum When {
    /// This many ms after the frame was sent, or after what the peer sent before
    After(u64),
    /// This many ms after [`BEFORE_DEADLINE`]
    AroundDeadline(u64),
}

/// One thing the peer sends for a frame it got
#[derive(Copy, Clone, Debug)]
pub(super) struct Say {
    pub(super) what: What,
    pub(super) when: When,
    /// a frame comes in two parts: how many bytes the first has, and how many ms are between them
    pub(super) split: Option<(usize, u64)>,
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

pub(super) struct Peer<'a> {
    link: Link,
    /// what it sends for each frame, starting over when they run out
    says: &'a [Vec<Say>],
    /// how many frames it got
    frames: u16,
    /// in the order they arrive
    wire: VecDeque<Piece>,
}

impl<'a> Peer<'a> {
    /// The peer of `case`, which may send something before it gets a frame
    pub(super) fn new(case: &'a Case) -> Self {
        let mut peer = Self {
            link: case.link,
            says: &case.says,
            frames: 0,
            wire: VecDeque::new(),
        };
        if let Some(say) = &case.first {
            let request = Sent {
                tx_id: 0,
                unit: 1,
                timeout: Duration::ZERO,
                pdu: words(3, 0, 1),
            };
            peer.say(say, at(case.opened), &request);
        }
        peer
    }

    /// Whether something is on its way that it sent before it got a frame
    pub(super) fn speaks_first(&self) -> bool {
        self.frames == 0 && !self.wire.is_empty()
    }

    /// Reply to the frame `sent` at `sent_at`
    pub(super) fn reply(&mut self, sent: &Sent, sent_at: MonotonicTime) {
        let says = self.says.iter().cycle().nth(self.frames.into()).unwrap();
        self.frames = self.frames.wrapping_add(1);
        let around_deadline = sent.timeout.saturating_sub(BEFORE_DEADLINE);
        let mut time = sent_at;
        for say in says {
            time = match say.when {
                When::After(ms) => plus(time, Duration::from_millis(ms)),
                When::AroundDeadline(ms) => {
                    plus(plus(sent_at, around_deadline), Duration::from_millis(ms))
                }
            };
            self.say(say, time, sent);
        }
    }

    fn say(&mut self, say: &Say, time: MonotonicTime, sent: &Sent) {
        // no two answers have the same values
        let right = answer(&sent.pdu, self.frames);
        let wrong = answer(&sent.pdu, !self.frames);
        let (tx_id, unit, pdu) = match say.what {
            What::Answer => (sent.tx_id, sent.unit, right),
            What::Exception(code) => (sent.tx_id, sent.unit, exception(&sent.pdu, code)),
            What::OtherFunction => {
                let other = if sent.pdu[0] == 6 { 5 } else { 6 };
                (sent.tx_id, sent.unit, words(other, 0, 0))
            }
            What::FromUnit(unit) => (sent.tx_id, unit, wrong),
            What::OtherTx(by) => (sent.tx_id.wrapping_add(by), sent.unit, wrong),
            What::Garbage(count) => {
                return match self.link {
                    Link::Tcp => self.push(time, &BAD_HEADER, false, Some(Arrival::BadHeader)),
                    Link::Rtu => self.push(time, &vec![NOISE; count], false, None),
                };
            }
        };
        let bytes = frame(self.link, tx_id, unit, &pdu);
        let whole = Some(Arrival::Frame { tx_id, unit, pdu });
        let split = say
            .split
            .and_then(|(first, ms)| Some((bytes.split_at_checked(first)?, ms)));
        match split {
            Some(((first, rest @ [_, ..]), ms)) => {
                self.push(time, first, false, None);
                self.push(plus(time, Duration::from_millis(ms)), rest, true, whole);
            }
            _ => self.push(time, &bytes, false, whole),
        }
    }

    /// `bytes` arrive at `time`, or with those before them if that's later
    fn push(&mut self, time: MonotonicTime, bytes: &[u8], rest: bool, whole: Option<Arrival>) {
        self.wire.push_back(Piece {
            at: self.wire.back().map_or(time, |last| last.at.max(time)),
            bytes: bytes.to_vec(),
            rest,
            whole,
        });
    }

    /// When the next bytes arrive at a client that holds `partial`
    pub(super) fn next_arrival(&mut self, partial: Partial) -> Option<MonotonicTime> {
        while self.link == Link::Rtu && partial.0.is_none() && self.wire.front()?.rest {
            self.wire.pop_front();
        }
        let next = self.wire.front()?;
        let silent_at = partial.silent_at().filter(|_| !next.rest);
        Some(silent_at.map_or(next.at, |silent_at| silent_at.max(next.at)))
    }

    /// What arrived by `now`, at most `space` bytes of it, and what is whole with that
    pub(super) fn read(
        &mut self,
        now: MonotonicTime,
        space: usize,
        partial: &mut Partial,
    ) -> (Vec<u8>, Vec<Arrival>) {
        partial.expire(now);
        let (mut bytes, mut whole) = (vec![], vec![]);
        while self.next_arrival(*partial).is_some_and(|at| at <= now) && bytes.len() < space {
            let mut piece = self.wire.pop_front().unwrap();
            let room = space.checked_sub(bytes.len()).unwrap();
            if let Some((fits, later @ [_, ..])) = piece.bytes.split_at_checked(room) {
                self.wire.push_front(Piece {
                    at: piece.at,
                    bytes: later.to_vec(),
                    rest: true,
                    whole: piece.whole.take(),
                });
                piece.bytes = fits.to_vec();
            }
            if self.link == Link::Rtu {
                *partial = Partial(piece.whole.is_none().then_some(now));
            }
            bytes.extend(piece.bytes);
            whole.extend(piece.whole);
        }
        (bytes, whole)
    }
}
