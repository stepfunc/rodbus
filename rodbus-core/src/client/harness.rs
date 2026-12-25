// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! A synchronous harness for the client core, which polls it as the I/O loop does: it writes every
//! request at once, takes a queued request when a wait has room for one, and moves its clock only
//! when a test advances it

use alloc::collections::VecDeque;
use core::num::NonZeroUsize;
use core::time::Duration;

use crate::app::error::{RequestError, RequestErrorDetail};
use crate::app::period::Period;
use crate::app::types::{AddressRange, Indexed, ReadRegistersRange, UnitId};
use crate::client::{Action, Client, Recorded, Request, Results};
use crate::driver::{EndReason, Fault, MonotonicTime, Wait};
use crate::test_support::{fill, Outcome, Pace};

/// The response timeout of the requests, unless a test gives another
pub(super) const TIMEOUT: Duration = Duration::from_secs(1);

/// What a request without a response in time fails with
pub(super) const TIMED_OUT: RequestError = RequestError(RequestErrorDetail::ResponseTimeout);

/// The smallest step of the clock
pub(super) const INSTANT: Duration = Duration::from_nanos(1);

/// What reads of registers completed with, in order
pub(super) type Reads = Results<Vec<Indexed<u16>>>;

/// What a read of the register at 0x10 completes with when it holds `value`
pub(super) fn holds(value: u16) -> Result<Vec<Indexed<u16>>, RequestError> {
    Ok(vec![Indexed::new(0x10, value)])
}

/// A read of the holding register at 0x10 from `unit` with `timeout`, whose result goes to `reads`
pub(super) fn read_within(reads: &Reads, unit: u8, timeout: Period) -> Request<Recorded> {
    let range = AddressRange::try_new(0x10, 1).unwrap();
    Request::read_holding_registers(
        UnitId::new(unit),
        timeout,
        ReadRegistersRange::new(range).unwrap(),
        reads.sink(),
    )
}

/// [`read_within`] with [`TIMEOUT`]
pub(super) fn read(reads: &Reads, unit: u8) -> Request<Recorded> {
    read_within(reads, unit, Period::saturating(TIMEOUT))
}

/// A session over TCP without a limit on timeouts, which has one request in flight
pub(super) fn tcp_client() -> Client<Recorded> {
    Client::tcp(None, NonZeroUsize::MIN)
}

/// A client core, the requests queued for it, the bytes it wrote, and the time
pub(crate) struct Harness {
    session: Session,
    pace: Pace,
}

/// A client core and what it's run with
struct Session {
    client: Client<Recorded>,
    queue: VecDeque<Request<Recorded>>,
    written: Vec<u8>,
    /// why the core closed the session; it isn't polled again
    closed: Option<Fault>,
}

impl Harness {
    /// `client` at the epoch
    pub(crate) fn new(client: Client<Recorded>) -> Self {
        let mut harness = Self {
            session: Session {
                client,
                queue: VecDeque::new(),
                written: Vec::new(),
                closed: None,
            },
            pace: Pace::new(),
        };
        // an I/O loop polls a new core once before it waits
        harness.receive(&[]);
        harness
    }

    /// Queue `request`, which the core takes at the current instant if it has room
    pub(crate) fn send(&mut self, request: Request<Recorded>) {
        self.session.queue.push_back(request);
        self.receive(&[]);
    }

    /// `bytes` arrive at the current instant; returns once the core has read them all and waits
    /// for more or for a later time
    pub(crate) fn receive(&mut self, mut bytes: &[u8]) {
        let Self { session, pace } = self;
        pace.drain(|now| session.poll(now, &mut bytes));
    }

    /// The clock moves `by`, as [`Pace::advance`] moves it
    pub(crate) fn advance(&mut self, by: Duration) {
        let Self { session, pace } = self;
        pace.advance(by, |now| session.poll(now, &mut &[][..]));
    }

    /// The bytes the core wrote since the last call
    pub(crate) fn take_written(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.session.written)
    }

    /// Why the core closed the session, if it did
    pub(crate) fn closed(&self) -> Option<Fault> {
        self.session.closed
    }

    /// End the session for `reason`, as a driver does once it closed the connection
    pub(crate) fn end(self, reason: EndReason) {
        self.session.client.end(reason);
    }
}

impl Session {
    /// Poll the core once at `now` and do what it asks, reading what it has room for of `bytes`, and
    /// taking one queued request with the read or instead of it
    ///
    /// A core that lends no space to read into, stops reading before `bytes` are in or refuses a
    /// request it has room for fails the test.
    fn poll(&mut self, now: MonotonicTime, bytes: &mut &[u8]) -> Outcome {
        if self.closed.is_some() {
            return Outcome::Waits(None);
        }
        match self.client.poll(now) {
            Action::Transmit { tx } => {
                self.written.extend_from_slice(tx.chunk());
                tx.written(now);
                Outcome::Progressed
            }
            Action::Wait {
                wait: Wait::Read { read, deadline },
            } => {
                let request = if read.has_room() {
                    self.queue.pop_front()
                } else {
                    None
                };
                let count = fill(read, bytes, now);
                *bytes = &bytes[count..];
                if count == 0 && request.is_none() {
                    return Outcome::Waits(deadline);
                }
                if let Some(request) = request {
                    assert!(
                        self.client.send(request).is_ok(),
                        "the core refused a request it has room for"
                    );
                }
                Outcome::Progressed
            }
            Action::Wait {
                wait: Wait::Until { deadline },
            } => {
                assert_eq!(
                    *bytes,
                    [],
                    "bytes were sent while the core waits to write a request without reading"
                );
                Outcome::Waits(Some(deadline))
            }
            Action::Close { fault } => {
                self.closed = Some(fault);
                Outcome::Waits(None)
            }
        }
    }
}
