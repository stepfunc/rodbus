// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The session as its contract says it is

use core::num::NonZeroUsize;
use core::time::Duration;

use alloc::collections::VecDeque;

use super::cases::Case;
use super::messages::{is_write, outcome, wrote, Event};
use crate::app::error::{FrameParseError, RequestErrorKind};
use crate::driver::{Fault, MonotonicTime};
use crate::test_support::{at, plus, Link, CHAR_TIME_AT_9600, T3_5_AT_9600};

/// How long the line is silent before an RTU reader at 9600 baud drops a partial frame
const SILENCE: Duration = Duration::from_millis(50);

/// What the client reads
#[derive(Debug)]
pub(super) enum Arrival {
    Frame {
        tx_id: u16,
        unit: u8,
        pdu: Vec<u8>,
    },
    /// A TCP header with the protocol id 0xCAFE
    BadHeader,
}

/// When an RTU reader read the start of a frame that isn't whole, if it did. Over TCP it doesn't matter
#[derive(Copy, Clone)]
pub(super) struct Partial(pub(super) Option<MonotonicTime>);

impl Partial {
    /// When the silence drops it
    pub(super) fn silent_at(self) -> Option<MonotonicTime> {
        self.0.map(|since| plus(since, SILENCE))
    }

    pub(super) fn expire(&mut self, now: MonotonicTime) {
        self.0 = self.0.filter(|since| plus(*since, SILENCE) > now);
    }
}

/// A frame the client staged or sent
#[derive(Clone)]
pub(super) struct Sent {
    pub(super) tx_id: u16,
    pub(super) unit: u8,
    pub(super) timeout: Duration,
    pub(super) pdu: Vec<u8>,
}

/// The request in progress
pub(super) struct Active {
    pub(super) unit: u8,
    pub(super) timeout: Duration,
    /// it's a run of a read set, which completes after its last response
    pub(super) run: bool,
    pub(super) unsent: VecDeque<Vec<u8>>,
}

pub(super) struct Model {
    link: Link,
    window: usize,
    max_timeouts: Option<NonZeroUsize>,
    next_tx_id: u16,
    /// response timeouts in a row
    timeouts: usize,
    pub(super) active: Option<Active>,
    pub(super) staged: Option<Sent>,
    /// the frames that wait for an answer, the oldest first
    in_flight: VecDeque<Sent>,
    /// when those are given up
    deadline: MonotonicTime,
    /// since when the line is quiet
    pub(super) quiet: MonotonicTime,
    pub(super) partial: Partial,
}

impl Model {
    pub(super) fn new(case: &Case) -> Self {
        let (window, max_timeouts) = match case.link {
            Link::Tcp => (case.window.get(), case.max_timeouts),
            Link::Rtu => (1, None),
        };
        Self {
            link: case.link,
            window,
            max_timeouts,
            next_tx_id: case.first_tx_id.unwrap_or(0),
            timeouts: 0,
            active: None,
            staged: None,
            in_flight: VecDeque::new(),
            deadline: at(case.opened),
            quiet: at(case.opened),
            partial: Partial(None),
        }
    }

    /// Whether there is room for a request
    pub(super) fn is_idle(&self) -> bool {
        self.active.is_none() && self.staged.is_none() && self.in_flight.is_empty()
    }

    /// When a wait to read ends without one
    pub(super) fn waits_until(&self) -> Option<MonotonicTime> {
        let deadline = (!self.in_flight.is_empty()).then_some(self.deadline);
        [deadline, self.partial.silent_at()]
            .into_iter()
            .flatten()
            .min()
    }

    /// When the line has been quiet long enough for the staged frame
    pub(super) fn line_ready_at(&self) -> MonotonicTime {
        plus(self.quiet, T3_5_AT_9600)
    }

    /// A poll at `now` with what was read since the last, which counts before a deadline that passed:
    /// the events it causes, and whether it closes the session
    pub(super) fn poll(
        &mut self,
        now: MonotonicTime,
        read: Vec<Arrival>,
    ) -> (Vec<Event>, Option<Fault>) {
        let mut events = vec![];
        for arrival in read {
            let Arrival::Frame { tx_id, unit, pdu } = arrival else {
                let fault = FrameParseError::UnknownProtocolId(0xCAFE).into();
                return (events, Some(fault));
            };
            if self.answers(tx_id, unit) {
                self.receive(now, &pdu, &mut events);
            }
        }
        self.partial.expire(now);
        if self.staged.is_some() {
            return (events, None);
        }
        let fault = self.time_out(now, &mut events);
        if fault.is_none() {
            self.stage();
        }
        (events, fault)
    }

    /// Whether a frame answers the oldest one in flight: it's from its unit, over TCP with its
    /// transaction id too, and that isn't a broadcast
    fn answers(&self, tx_id: u16, unit: u8) -> bool {
        self.in_flight.front().is_some_and(|sent| {
            sent.unit == unit
                && match self.link {
                    Link::Tcp => sent.tx_id == tx_id,
                    Link::Rtu => unit != 0,
                }
        })
    }

    /// The oldest frame in flight is answered with `pdu`
    fn receive(&mut self, now: MonotonicTime, pdu: &[u8], events: &mut Vec<Event>) {
        let sent = self.in_flight.pop_front().unwrap();
        self.deadline = plus(now, sent.timeout);
        self.timeouts = 0;
        // nothing wants the answers to a run that ended early
        let Some(active) = &self.active else {
            return;
        };
        let event = outcome(&sent.pdu, pdu);
        let failed = matches!(event, Event::Failed(_));
        let last = active.unsent.is_empty() && self.in_flight.is_empty();
        events.push(event);
        if active.run && last && !failed {
            events.push(Event::Done);
        }
        if failed || last {
            self.active = None;
        }
    }

    /// If nothing answered in time, give up every frame in flight, and the request with them, as one
    /// timeout, which closes the session if it reaches the limit. A broadcast write succeeds with that
    fn time_out(&mut self, now: MonotonicTime, events: &mut Vec<Event>) -> Option<Fault> {
        if self.deadline > now {
            return None;
        }
        let sent = self.in_flight.pop_front()?;
        self.in_flight.clear();
        self.timeouts = self.timeouts.saturating_add(1);
        if let Some(max) = self.max_timeouts.filter(|max| max.get() == self.timeouts) {
            return Some(Fault::max_timeouts(max.get()));
        }
        self.active.take()?;
        let broadcast = self.link == Link::Rtu && sent.unit == 0;
        events.push(if broadcast && is_write(&sent.pdu) {
            wrote(&sent.pdu)
        } else {
            Event::Failed(RequestErrorKind::ResponseTimeout)
        });
        None
    }

    /// The next frame of the request in progress is staged if there is room for it in the window
    fn stage(&mut self) {
        let Some(active) = self
            .active
            .as_mut()
            .filter(|_| self.in_flight.len() < self.window)
        else {
            return;
        };
        self.staged = active.unsent.pop_front().map(|pdu| Sent {
            tx_id: self.next_tx_id,
            unit: active.unit,
            timeout: active.timeout,
            pdu,
        });
    }

    /// The staged frame of `length` bytes was written by `now`; returns it and when it was sent. Over
    /// RTU that's once its last bit is on the line, and what was read of a partial frame can't be the
    /// start of its answer
    pub(super) fn written(&mut self, now: MonotonicTime, length: usize) -> (Sent, MonotonicTime) {
        let sent = self.staged.take().unwrap();
        self.next_tx_id = sent.tx_id.wrapping_add(1);
        let mut sent_at = now;
        if self.link == Link::Rtu {
            sent_at = plus(
                now,
                CHAR_TIME_AT_9600.saturating_mul(length.try_into().unwrap()),
            );
            self.quiet = sent_at;
            self.partial = Partial(None);
        }
        self.deadline = plus(sent_at, sent.timeout);
        self.in_flight.push_back(sent.clone());
        (sent, sent_at)
    }
}
