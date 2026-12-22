// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::num::NonZeroUsize;

use crate::client::session::action::{Action, Fault, Step};
use crate::client::session::{Completions, Request};
use crate::common::frame::{Frame, FrameHeader, FrameWriter, FramedReader, TxId};
use crate::common::line::Line;
use crate::common::time::MonotonicTime;
use crate::common::token::{Core, Read, Transmit, Wait};
use crate::decode::DecodeLevel;
use crate::error::RequestError;
#[cfg(feature = "serial")]
use crate::serial::timing::InterFrameGap;

/// One client session: a TCP connection, or a serial port from open to close
///
/// It takes requests while it has room, offers each to write, and completes it with the answer
/// that comes back or once its response timeout passes. One request is outstanding at a time.
pub(crate) struct Client<S: Completions> {
    reader: FramedReader,
    writer: FrameWriter,
    line: Line,
    decode: DecodeLevel,
    /// the transaction id of the next request
    tx_id: TxId,
    timeouts: TimeoutCounter,
    /// formatted, and waiting to be written
    staged: Option<Staged<S>>,
    /// written, and waiting for its answer
    sent: Option<Sent<S>>,
}

/// A request at the front of the writer's buffer, which waits to be written
struct Staged<S: Completions> {
    header: FrameHeader,
    /// how many bytes its frame takes
    length: usize,
    span: tracing::Span,
    request: Request<S>,
}

/// A request that was written, the only kind a frame answers or a deadline ends
struct Sent<S: Completions> {
    header: FrameHeader,
    /// when it's given up, or never when that's too far ahead to represent
    deadline: Option<MonotonicTime>,
    span: tracing::Span,
    request: Request<S>,
}

impl<S: Completions> Client<S> {
    /// A session over TCP or TLS, which frames requests with MBAP headers and ends after
    /// `max_timeouts` consecutive response timeouts, if there is a limit
    pub(crate) fn tcp(max_timeouts: Option<NonZeroUsize>) -> Self {
        Self::new(FramedReader::tcp(), Line::Tcp, max_timeouts)
    }

    /// A session on a serial line at `baud_rate`, over a port that `opened`
    ///
    /// Each request starts once the line has been quiet for t3.5 since the latest of the port's
    /// open, the last bytes received and the estimated end of the last request.
    #[cfg(feature = "serial")]
    pub(crate) fn rtu(baud_rate: u32, opened: MonotonicTime) -> Self {
        let gap = InterFrameGap::new(baud_rate, opened);
        Self::new(FramedReader::rtu_response(baud_rate), Line::Rtu(gap), None)
    }

    fn new(reader: FramedReader, line: Line, max_timeouts: Option<NonZeroUsize>) -> Self {
        Self {
            reader,
            writer: FrameWriter::new(),
            line,
            decode: DecodeLevel::nothing(),
            tx_id: TxId::default(),
            timeouts: TimeoutCounter::new(max_timeouts),
            staged: None,
            sent: None,
        }
    }

    /// Log what the session reads and writes at `level` from now on
    pub(crate) fn set_decode_level(&mut self, level: DecodeLevel) {
        self.decode = level;
    }

    /// Take `request` to send. Without room for it, see [`Read::has_room`], it comes back
    /// unchanged
    ///
    /// A request that can't be formatted fails at once, and nothing is sent.
    pub(crate) fn send(&mut self, request: Request<S>) -> Result<(), Request<S>> {
        if !self.has_room() {
            return Err(request);
        }
        let tx_id = self.tx_id.next();
        let header = self.line.request_header(request.id, tx_id);
        let span = if self.decode == DecodeLevel::nothing() {
            tracing::Span::none()
        } else {
            tracing::info_span!("Transaction", tx_id = %tx_id)
        };
        let formatted = span.in_scope(|| {
            let details = &request.details;
            self.writer
                .format_request(header, details.function(), details, self.decode)
                .map(<[u8]>::len)
        });
        match formatted {
            Ok(length) => {
                self.staged = Some(Staged {
                    header,
                    length,
                    span,
                    request,
                });
            }
            Err(err) => {
                fail(request, err.into());
                self.timeouts.reset();
            }
        }
        Ok(())
    }

    /// Whether [`Self::send`] would take a request now
    fn has_room(&self) -> bool {
        self.staged.is_none() && self.sent.is_none()
    }

    /// The one thing to do next, at `now`
    pub(crate) fn poll(&mut self, now: MonotonicTime) -> Action<'_, S> {
        match self.step(now) {
            Ok(Step::Transmit) => Action::Transmit {
                tx: Transmit::new(self),
            },
            Ok(Step::Read(deadline)) => Action::Wait {
                wait: Wait::Read {
                    read: Read::new(self),
                    deadline,
                },
            },
            Ok(Step::Until(deadline)) => Action::Wait {
                wait: Wait::Until(deadline),
            },
            Err(fault) => Action::Close { fault },
        }
    }

    /// Process what was read, then the deadlines, then the staged request, and only then read more
    ///
    /// What was read comes before the deadline, so an answer read in time counts however late the
    /// poll is. It comes before the staged request too: an RTU answer doesn't say which request it
    /// is for, so a whole late one is dropped here, before the next request counts as sent, and what
    /// was read of a partial one once the request was written.
    fn step(&mut self, now: MonotonicTime) -> Result<Step, Fault> {
        while let Some(frame) = self
            .reader
            .next(now, self.decode)
            .map_err(Fault::BadFrame)?
        {
            self.receive(&frame);
        }
        self.expire(now)?;
        if self.staged.is_some() {
            return Ok(match self.line.ready_at() {
                Some(ready_at) if now < ready_at => Step::Until(ready_at),
                _ => Step::Transmit,
            });
        }
        let deadline = self.sent.as_ref().and_then(|sent| sent.deadline);
        // the earliest of those there are
        let deadlines = [deadline, self.reader.silent_at()];
        Ok(Step::Read(deadlines.into_iter().flatten().min()))
    }

    /// Complete the request `frame` answers, or drop the frame if it answers none
    ///
    /// Any answer, one the request refuses included, ends a run of timeouts.
    fn receive(&mut self, frame: &Frame) {
        let answered = self.sent.take_if(|sent| answers(frame.header, sent.header));
        let Some(Sent { span, request, .. }) = answered else {
            // a late answer to an earlier request, whose timeout was already reported
            let expected = self.sent.as_ref().map(|sent| sent.header);
            tracing::debug!(
                "ignoring a frame that answers no request: {:?}, expected: {:?}",
                frame.header,
                expected
            );
            return;
        };
        let result = span.in_scope(|| request.handle_response(frame.payload(), self.decode.app));
        if let Err(err) = result {
            tracing::warn!("request error: {err}");
        }
        self.timeouts.reset();
    }

    /// Give up the sent request if its deadline passed by `now`
    fn expire(&mut self, now: MonotonicTime) -> Result<(), Fault> {
        let due = self
            .sent
            .take_if(|sent| sent.deadline.is_some_and(|deadline| deadline <= now));
        let Some(Sent { request, .. }) = due else {
            return Ok(());
        };
        let broadcast = self.line.is_broadcast(request.id);
        match request.expire(broadcast) {
            Ok(()) => Ok(()),
            Err(err) => {
                tracing::warn!("request error: {err}");
                self.timeouts.increment()
            }
        }
    }

    /// End the session, completing the request that has no answer yet, if there is one, with
    /// `error`
    pub(crate) fn end(self, error: RequestError) {
        let sent = self.sent.map(|sent| sent.request);
        let staged = self.staged.map(|staged| staged.request);
        for request in sent.into_iter().chain(staged) {
            fail(request, error);
        }
    }
}

impl<S: Completions> Core for Client<S> {
    fn staged(&self) -> &[u8] {
        match &self.staged {
            Some(staged) => self.writer.frame(staged.length),
            None => &[],
        }
    }

    fn written(&mut self, now: MonotonicTime) {
        let Some(staged) = self.staged.take() else {
            return;
        };
        let Staged {
            header,
            length,
            span,
            request,
        } = staged;
        // the response timeout starts when the request was sent (Serial Line V1.02 2.4.1), and so
        // does the turnaround delay after a broadcast, for which the timeout stands in
        let sent_at = self.line.written(length, now);
        self.reader.request_sent();
        self.sent = Some(Sent {
            header,
            deadline: sent_at.checked_add(request.timeout()),
            span,
            request,
        });
    }

    fn space(&mut self) -> &mut [u8] {
        self.reader.space()
    }

    fn received(&mut self, count: usize, now: MonotonicTime) {
        self.reader.received(count, now);
        self.line.received(count, now);
    }
}

impl<S: Completions> Read<'_, Client<S>> {
    /// Whether [`Client::send`] would take a request now
    ///
    /// Read it from the wait a poll returned, since the poll is what makes room.
    pub(crate) fn has_room(&self) -> bool {
        self.core().has_room()
    }
}

/// Fail `request` with `error`
fn fail<S: Completions>(request: Request<S>, error: RequestError) {
    tracing::warn!("request error: {error}");
    request.fail(error);
}

/// Whether a frame with `header` is the response to the request sent with `request`
///
/// The unit must match on TCP as well as RTU, since one TCP server may serve several units; TCP
/// also pairs by transaction id. No frame answers a broadcast: a request to address 0 has the
/// header `Rtu(UnitId(0))`, while a frame from address 0 is read as `Rtu(Broadcast)`.
pub(super) fn answers(header: FrameHeader, request: FrameHeader) -> bool {
    header == request
}

/// The consecutive response timeouts of a session, against the limit that ends it
enum TimeoutCounter {
    Unlimited,
    Limited { current: usize, max: NonZeroUsize },
}

impl TimeoutCounter {
    fn new(max_timeouts: Option<NonZeroUsize>) -> Self {
        match max_timeouts {
            None => Self::Unlimited,
            Some(max) => Self::Limited { current: 0, max },
        }
    }

    fn reset(&mut self) {
        if let Self::Limited { current, .. } = self {
            *current = 0;
        }
    }

    /// Count a response timeout, which ends the session once it reaches the limit
    fn increment(&mut self) -> Result<(), Fault> {
        match self {
            Self::Unlimited => Ok(()),
            Self::Limited { current, max } => {
                *current = current.saturating_add(1);
                if *current >= max.get() {
                    Err(Fault::MaxTimeouts(max.get()))
                } else {
                    Ok(())
                }
            }
        }
    }
}
