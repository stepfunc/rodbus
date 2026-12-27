// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use core::num::NonZeroUsize;
use core::time::Duration;

use crate::app::error::RequestErrorDetail;
use crate::app::function::FunctionCode;
use crate::app::traits::{FormatError, Loggable, Serialize};
use crate::app::types::UnitId;
use crate::client::action::{Action, Step};
use crate::client::{Active, Completions, Request, RequestDetails};
use crate::decode::DecodeLevel;
use crate::driver::{Core, CoreOps, EndReason, Fault, MonotonicTime, Read, Transmit, Wait};
use crate::fmt::Span;
use crate::frame::FunctionField;
use crate::frame::line::Line;
use crate::frame::timing::InterFrameGap;
use crate::frame::{Frame, FrameWriter, FramedReader, TxId};

/// One client session: a TCP connection, or a serial port from open to close
///
/// It takes a request while it has room, offers it to write, and completes it with the answer that
/// comes back or once its response timeout passes. It has one request at a time, and only a run of a
/// read set can have several of its requests in flight.
pub struct Client<S: Completions> {
    reader: FramedReader,
    writer: FrameWriter,
    line: Line,
    decode: DecodeLevel,
    /// the transaction id of the next frame written, which takes it then
    tx_id: TxId,
    timeouts: TimeoutCounter,
    /// how many frames of a run may wait for an answer at once
    window: u16,
    /// the request taken, until it completes
    active: Option<Active<S>>,
    /// the length of its next frame, which is at the front of the writer's buffer
    staged: Option<usize>,
    /// the frames that wait for an answer. A run that ends early leaves its own here, and the next
    /// request waits for them: a device that is still busy with them couldn't answer it in time
    sent: Option<Sent>,
}

/// The most frames of a run that wait for an answer at once
///
/// Nothing is read during a write, so answers that don't fit in the TCP receive window could block
/// both ends. This is the largest power of two whose answers, of at most 259 bytes and a little more
/// with TLS, fit in 65,535 bytes, the largest window without window scaling.
const MAX_WINDOW: u16 = 128;

/// Frames to one unit that were written and wait for an answer. They were written one after the
/// other, so their transaction ids follow each other
#[derive(Clone, Copy)]
struct Sent {
    unit: UnitId,
    /// the transaction id of the oldest, the only one an answer is accepted for
    oldest: TxId,
    count: u16,
    timeout: Duration,
    /// when they're given up, or never when that's too far ahead to represent. It starts again at
    /// each write and each answer, so it's the time a device has for its next answer
    deadline: Option<MonotonicTime>,
}

impl Sent {
    /// One more was written at `sent_at`
    fn add(&mut self, sent_at: MonotonicTime) {
        self.count = self.count.saturating_add(1);
        self.deadline = sent_at.checked_add(self.timeout);
    }

    /// Those that still wait after the oldest was answered at `now`, if any
    fn answered(mut self, now: MonotonicTime) -> Option<Self> {
        self.oldest.next();
        self.count = self.count.saturating_sub(1);
        self.deadline = now.checked_add(self.timeout);
        (self.count > 0).then_some(self)
    }
}

impl<S: Completions> core::fmt::Debug for Client<S> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Client").finish_non_exhaustive()
    }
}

impl<S: Completions> Client<S> {
    /// A session over TCP or TLS, which frames requests with MBAP headers and ends after
    /// `max_timeouts` consecutive response timeouts, if there is a limit
    ///
    /// A run of a read set has up to `max_in_flight` of its requests in flight, for a server that
    /// answers in the order of the requests. Values above 128 are treated as 128.
    pub fn tcp(max_timeouts: Option<NonZeroUsize>, max_in_flight: NonZeroUsize) -> Self {
        let window = u16::try_from(max_in_flight.get()).unwrap_or(MAX_WINDOW);
        Self {
            window: window.min(MAX_WINDOW),
            ..Self::new(FramedReader::tcp(), Line::Tcp, max_timeouts)
        }
    }

    /// A session on a serial line at `baud_rate`, over a port that `opened`
    ///
    /// Each request starts once the line has been quiet for t3.5 since the latest of the port's
    /// open, the last bytes received and the estimated end of the last request.
    pub fn rtu(baud_rate: u32, opened: MonotonicTime) -> Self {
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
            window: 1,
            active: None,
            staged: None,
            sent: None,
        }
    }

    /// Log what the session reads and writes at `level` from now on
    pub fn set_decode_level(&mut self, level: DecodeLevel) {
        self.decode = level;
    }

    /// Take `request` to send. Without room for it, see [`Read::has_room`], it comes back
    /// unchanged
    ///
    /// A request that can't be formatted fails at once, and nothing is sent.
    #[expect(
        clippy::result_large_err,
        reason = "it comes back as it was, and boxing it would allocate"
    )]
    pub fn send(&mut self, request: Request<S>) -> Result<(), Request<S>> {
        if !self.has_room() {
            return Err(request);
        }
        if matches!(&request.details, RequestDetails::ReadSet(run) if run.is_abandoned()) {
            return Ok(());
        }
        let result = self.format(request.id, request.details.function(), &request.details);
        self.active = Some(request.into_active());
        self.stage(result);
        Ok(())
    }

    /// Format the next frame of a run of a read set, if it has one and there is room for it in the
    /// window. Every other request has only the frame that [`Self::send`] formats
    ///
    /// A run that nothing waits for any more ends here, with the rest of its requests unsent.
    fn stage_next(&mut self) {
        let Some(request) = &self.active else {
            return;
        };
        let RequestDetails::ReadSet(run) = &request.details else {
            return;
        };
        let in_flight = self.sent.as_ref().map_or(0, |sent| sent.count);
        if in_flight >= self.window {
            return;
        }
        if run.is_abandoned() {
            self.active = None;
            return;
        }
        let Some(block) = run.block_after(in_flight) else {
            return;
        };
        let result = self.format(request.id, block.table.function(), &block.range);
        self.stage(result);
    }

    /// Format a frame for `unit` into the writer's buffer, and return its length
    fn format<T: Serialize + Loggable>(
        &mut self,
        unit: UnitId,
        function: FunctionCode,
        body: &T,
    ) -> Result<usize, FormatError> {
        let header = self.line.request_header(unit, self.tx_id);
        let function = FunctionField::Valid(function);
        transaction(self.decode, self.tx_id).in_scope(|| {
            self.writer
                .format_and_log(header, function, body, self.decode)
        })
    }

    /// Offer the frame that was formatted, or fail the request if it couldn't be
    fn stage(&mut self, result: Result<usize, FormatError>) {
        match result {
            Ok(length) => self.staged = Some(length),
            Err(err) => {
                if let Some(request) = self.active.take() {
                    request.fail_in_session(err.into());
                }
                self.timeouts.reset();
            }
        }
    }

    /// Whether [`Self::send`] would take a request now
    fn has_room(&self) -> bool {
        self.active.is_none() && self.sent.is_none()
    }

    /// The one thing to do next, at `now`
    pub fn poll(&mut self, now: MonotonicTime) -> Action<'_, S> {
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
                wait: Wait::Until { deadline },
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
        while let Some(frame) = self.reader.next(now, self.decode)? {
            self.receive(&frame, now);
        }
        if self.staged.is_none() {
            self.expire(now)?;
            self.stage_next();
        }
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

    /// Complete the request `frame` answers, or drop the frame if it isn't the answer to the oldest
    /// frame that waits for one
    ///
    /// The unit must match on TCP as well as RTU, since one TCP server may serve several units; TCP
    /// also pairs by transaction id. No frame answers a broadcast, not even one from address 0.
    ///
    /// Any answer, one the request refuses included, ends a run of timeouts.
    fn receive(&mut self, frame: &Frame, now: MonotonicTime) {
        let Some(sent) = self.sent else {
            // such as a late answer to an earlier request, whose timeout was already reported
            debug!(
                "ignoring a frame that answers no request: {:?}",
                frame.header
            );
            return;
        };
        let tx_id = sent.oldest;
        let expected = self.line.request_header(sent.unit, tx_id);
        if expected.is_broadcast() || frame.header != expected {
            debug!(
                "ignoring a frame that answers no request: {:?}, expected: {:?}",
                frame.header, expected
            );
            return;
        }
        self.sent = sent.answered(now);
        self.timeouts.reset();
        // a run that ended early wants no more answers
        let Some(request) = self.active.take() else {
            return;
        };
        let name = request.name();
        let result = transaction(self.decode, tx_id)
            .in_scope(|| request.handle_response(frame.payload(), self.decode.application));
        match result {
            // a run of a set goes on, and any other request is complete
            Ok(next) => self.active = next,
            Err(err) => warn!("{name} failed: {err}"),
        }
    }

    /// Give up the frames that wait for an answer, and with them the request, if the deadline passed
    /// by `now`
    ///
    /// A timeout that reaches the limit leaves its request to [`Self::end`], like every request of
    /// a session that is over, so the driver can close the connection before it fails.
    fn expire(&mut self, now: MonotonicTime) -> Result<(), Fault> {
        let due = self
            .sent
            .take_if(|sent| sent.deadline.is_some_and(|deadline| deadline <= now));
        let Some(sent) = due else {
            return Ok(());
        };
        let header = self.line.request_header(sent.unit, self.tx_id);
        let broadcast = header.is_broadcast();
        if !broadcast {
            self.timeouts.increment()?;
        }
        if let Some(request) = self.active.take() {
            let name = request.name();
            if let Err(err) = request.expire(broadcast) {
                warn!("{name} failed: {err}");
            }
        }
        Ok(())
    }

    /// End the session for `reason`, which the request that has no answer yet, if there is one,
    /// fails with. If the session reached its limit of response timeouts, that request is the last
    /// that timed out, and fails with a response timeout.
    ///
    /// Close the connection or port first, since failing the request can run application code.
    pub fn end(self, reason: EndReason) {
        let error = match reason {
            EndReason::Fault(fault) if fault.is_max_timeouts() => {
                RequestErrorDetail::ResponseTimeout
            }
            _ => reason.into(),
        }
        .into();
        if let Some(request) = self.active {
            match reason {
                // the application asked for it, so there is nothing to warn about
                EndReason::Disabled | EndReason::Shutdown => request.fail(reason),
                _ => request.fail_in_session(error),
            }
        }
    }
}

impl<S: Completions> Core for Client<S> {}

impl<S: Completions> CoreOps for Client<S> {
    fn staged(&self) -> &[u8] {
        match self.staged {
            Some(length) => self.writer.frame(length),
            None => &[],
        }
    }

    fn written(&mut self, now: MonotonicTime) {
        let (Some(request), Some(length)) = (&self.active, self.staged.take()) else {
            return;
        };
        // the response timeout starts when the request was sent (Serial Line V1.02 2.4.1), and so
        // does the turnaround delay after a broadcast, for which the timeout stands in
        let sent_at = self.line.written(length, now);
        self.reader.request_sent();
        let tx_id = self.tx_id.next();
        let first = || Sent {
            unit: request.id,
            oldest: tx_id,
            count: 0,
            timeout: request.timeout(),
            deadline: None,
        };
        self.sent.get_or_insert_with(first).add(sent_at);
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
    pub fn has_room(&self) -> bool {
        self.core().has_room()
    }
}

/// The span of what is logged about the frame with `tx_id` and about its answer
fn transaction(decode: DecodeLevel, tx_id: TxId) -> Span {
    if decode == DecodeLevel::nothing() {
        Span::none()
    } else {
        info_span!("Transaction", tx_id = %tx_id)
    }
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
                    Err(Fault::max_timeouts(max.get()))
                } else {
                    Ok(())
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl<S: Completions> Client<S> {
        /// Number the frames from `tx_id`, as a session does that wrote that many before
        pub(in crate::client) fn numbered_from(mut self, tx_id: u16) -> Self {
            self.tx_id = TxId::new(tx_id);
            self
        }
    }
}
