// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The I/O loop: it runs a client next to the model and compares each step

use core::mem::take;
use core::ops::ControlFlow;
use core::time::Duration;

use super::cases::{Asked, Case};
use super::messages::Event;
use super::model::{Active, Arrival, Model};
use super::peer::Peer;
use super::requests::{Ask, Sinks};
use crate::app::error::RequestErrorKind;
use crate::app::period::Period;
use crate::app::types::UnitId;
use crate::client::{Action, Client, Recorded, Request, TcpSessionOptions};
use crate::driver::{EndReason, Fault, MonotonicTime, Read, Transmit, Wait};
use crate::test_support::{Link, at, fill, frame, plus};

/// A session next to its model, with its application, its peer and its I/O loop
pub(super) struct Session<'a> {
    case: &'a Case,
    model: Model,
    peer: Peer<'a>,
    now: MonotonicTime,
    /// the requests not made yet
    asked: core::slice::Iter<'a, Asked>,
    /// those of the last request, unless nothing waits for it any more
    sinks: Option<Sinks>,
    /// how many more events until that is so
    abandon_after: Option<usize>,
    /// what was read since the last poll
    read: Vec<Arrival>,
}

impl<'a> Session<'a> {
    pub(super) fn new(case: &'a Case) -> Self {
        Self {
            case,
            model: Model::new(case),
            peer: Peer::new(case),
            now: at(case.opened),
            asked: case.asked.iter(),
            sinks: None,
            abandon_after: None,
            read: vec![],
        }
    }

    pub(super) fn run(mut self) {
        let client = match self.case.link {
            Link::Tcp => Client::tcp(TcpSessionOptions {
                max_response_timeouts: self.case.max_timeouts,
                max_in_flight: self.case.window,
            }),
            Link::Rtu => Client::rtu(9600, self.now),
        };
        let mut client = match self.case.first_tx_id {
            Some(tx_id) => client.numbered_from(tx_id),
            None => client,
        };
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
        let (events, closes) = self.model.poll(self.now, take(&mut self.read));
        let action = client.poll(self.now);
        self.check_events(&events);
        match action {
            Action::Close { fault } => {
                assert_eq!(Some(fault), closes);
                return ControlFlow::Break(Some(fault));
            }
            _ => assert_eq!(closes, None),
        }
        match action {
            Action::Close { .. } => {}
            Action::Transmit { tx } => self.write(tx),
            Action::Wait {
                wait: Wait::Until { deadline },
            } => {
                assert!(self.case.link == Link::Rtu && self.model.staged.is_some());
                assert_eq!(deadline, self.model.line_ready_at());
                self.sleep_until(deadline);
            }
            Action::Wait {
                wait: Wait::Read { read, deadline },
            } => {
                assert!(self.model.staged.is_none(), "a frame is to be sent");
                assert_eq!(deadline, self.model.waits_until());
                assert_eq!(read.has_room(), self.model.is_idle());
                let request = self.next_request();
                // a request may come in together with what is read
                let waited = if request.is_none() || self.case.asks_with_reads {
                    self.wait(read)
                } else {
                    ControlFlow::Continue(())
                };
                match request {
                    Some(request) => client.send(request).unwrap(),
                    None => return waited,
                }
            }
        }
        ControlFlow::Continue(())
    }

    /// Check what the sinks got, which doesn't matter once nothing waits for it. A run that had as many
    /// events as it's to have is abandoned while no frame of it is staged, since it doesn't matter
    /// whether one that is still goes out
    fn check_events(&mut self, expected: &[Event]) {
        let Some(sinks) = &self.sinks else {
            return assert_eq!(expected, []);
        };
        assert_eq!(sinks.take(), expected);
        if let Some(after) = &mut self.abandon_after {
            *after = after.saturating_sub(expected.len());
        }
        let staged = self.model.staged.is_some();
        if self.abandon_after == Some(0) && self.model.active.is_some() && !staged {
            self.model.active = None;
            self.sinks.take().unwrap().abandon();
        }
    }

    /// The session ends for `reason`, which a request in progress fails with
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

    /// Write the frame the client offers, which takes a while, and have the peer reply to it
    fn write(&mut self, tx: Transmit<'_, Client<Recorded>>) {
        let staged = self.model.staged.as_ref().expect("nothing is to be sent");
        let expected = frame(self.case.link, staged.tx_id, staged.unit, &staged.pdu);
        assert_eq!(tx.chunk(), expected);
        assert!(self.case.link == Link::Tcp || self.now >= self.model.line_ready_at());
        self.now = plus(self.now, Duration::from_millis(self.case.writing));
        tx.written(self.now);
        let (sent, sent_at) = self.model.written(self.now, expected.len());
        self.peer.reply(&sent, sent_at);
    }

    /// The application's next request, once there is room for it and what the peer sent first was read
    fn next_request(&mut self) -> Option<Request<Recorded>> {
        if !self.model.is_idle() || self.peer.speaks_first() {
            return None;
        }
        let Asked {
            unit,
            timeout,
            ask,
            abandon_after,
        } = self.asked.next()?;
        let unsent = ask.pdus();
        let sinks = Sinks::new(unsent[0][0]);
        let request = sinks.request(UnitId::new(*unit), Period::saturating(*timeout), ask);
        let run = matches!(ask, Ask::Run(_));
        self.model.active = Some(Active {
            unit: *unit,
            timeout: *timeout,
            run,
            unsent,
        });
        self.sinks = Some(sinks);
        self.abandon_after = abandon_after.filter(|_| run);
        Some(request)
    }

    /// Wait until bytes arrive, which are then read, or until the client wants to be polled. Breaks if
    /// neither will happen
    fn wait(&mut self, mut read: Read<'_, Client<Recorded>>) -> ControlFlow<Option<Fault>> {
        let arrives = self.peer.next_arrival(self.model.partial);
        let until = self.model.waits_until();
        let Some(wakes) = arrives.into_iter().chain(until).min() else {
            return ControlFlow::Break(None);
        };
        self.sleep_until(wakes);
        if arrives == Some(wakes) {
            let space = read.space().len();
            let (bytes, whole) = self.peer.read(self.now, space, &mut self.model.partial);
            self.read = whole;
            if !bytes.is_empty() {
                assert_eq!(fill(read, &bytes, self.now), bytes.len());
                self.model.quiet = self.model.quiet.max(self.now);
                // the next poll may be later than the read
                self.sleep_until(self.now);
            }
        }
        ControlFlow::Continue(())
    }
}
