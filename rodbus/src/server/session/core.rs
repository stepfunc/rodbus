// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use scursor::ReadCursor;
use thiserror::Error;

use crate::common::frame::{
    ExceptionFor, Frame, FrameDestination, FrameHeader, FrameWriter, FramedReader,
};
use crate::common::function::FunctionCode;
use crate::common::line::Line;
use crate::common::time::MonotonicTime;
#[cfg(feature = "serial")]
use crate::common::timing::InterFrameGap;
use crate::common::token::{Core, CoreOps, Read, Transmit, Wait};
use crate::common::traits::FormatError;
use crate::decode::DecodeLevel;
use crate::exception::ExceptionCode;
use crate::server::request::{Request, RequestDisplay};
use crate::server::session::action::{Action, Input, Step};
use crate::server::session::units::{Unit, Units};
use crate::server::Authorization;

/// One server session: a TCP connection, or a serial port from open to close
///
/// It reads requests, hands each to [`Input::handle`] in turn, and offers each reply to write
/// before it takes the next request, so pipelined requests are answered in order.
pub(crate) struct Server {
    reader: FramedReader,
    writer: FrameWriter,
    phase: Phase,
    decode: DecodeLevel,
    line: Line,
}

impl core::fmt::Debug for Server {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Server").finish_non_exhaustive()
    }
}

/// What the session is doing
#[expect(
    clippy::large_enum_variant,
    reason = "a session keeps one phase in place, and boxing the held request would allocate one per request"
)]
enum Phase {
    /// Reading: the reader holds no request that hasn't been handed over
    Receiving,
    /// A request was read and not yet handled
    Held(Frame),
    /// A reply of this many bytes, at the front of the writer's buffer, waits to be written
    Staged(usize),
}

impl Server {
    /// A session over TCP or TLS, which frames requests with MBAP headers
    pub(crate) fn tcp() -> Self {
        Self::new(FramedReader::tcp(), Line::Tcp)
    }

    /// A session reading the requests on a serial line at `baud_rate`
    ///
    /// Each reply starts once the line has been quiet for t3.5 since the latest of the last bytes
    /// received and the estimated end of the last reply.
    #[cfg(feature = "serial")]
    pub(crate) fn rtu(baud_rate: u32) -> Self {
        // the port's open never decides a reply's gap: every reply follows the bytes of its
        // request, which arrive after it
        let gap = InterFrameGap::new(baud_rate, MonotonicTime::default());
        Self::new(FramedReader::rtu_request(baud_rate), Line::Rtu(gap))
    }

    fn new(reader: FramedReader, line: Line) -> Self {
        Self {
            reader,
            writer: FrameWriter::new(),
            phase: Phase::Receiving,
            decode: DecodeLevel::nothing(),
            line,
        }
    }

    /// Log what the session reads and writes at `level` from now on
    pub(crate) fn set_decode_level(&mut self, level: DecodeLevel) {
        self.decode = level;
    }

    /// The one thing to do next, at `now`
    pub(crate) fn poll(&mut self, now: MonotonicTime) -> Action<'_> {
        match self.step(now) {
            Step::Transmit => Action::Transmit {
                tx: Transmit::new(self),
            },
            Step::Input => Action::Input {
                input: Input::new(self),
            },
            Step::Read(deadline) => Action::Wait {
                wait: Wait::Read {
                    read: Read::new(self),
                    deadline,
                },
            },
            Step::Until(deadline) => Action::Wait {
                wait: Wait::Until(deadline),
            },
            Step::Close(fault) => Action::Close { fault },
        }
    }

    /// Run the phase at `now`: one that takes input first processes what was read so far, and only
    /// then waits
    fn step(&mut self, now: MonotonicTime) -> Step {
        match &self.phase {
            Phase::Staged(_) => match self.line.ready_at() {
                Some(ready_at) if now < ready_at => Step::Until(ready_at),
                _ => Step::Transmit,
            },
            Phase::Held(_) => Step::Input,
            Phase::Receiving => match self.reader.next(now, self.decode) {
                Ok(Some(frame)) => {
                    self.phase = Phase::Held(frame);
                    Step::Input
                }
                Ok(None) => Step::Read(self.reader.silent_at()),
                Err(err) => Step::Close(err.into()),
            },
        }
    }

    /// Answer the request held, if there is one, and stage the reply. A reply that can't be
    /// formatted is dropped with the request, which is never handled again
    fn handle<U: Units>(&mut self, units: &mut U) -> Result<(), FormatError> {
        let Phase::Held(frame) = &self.phase else {
            return Ok(());
        };
        let reply = answer(frame, &mut self.writer, self.decode, units);
        self.phase = match reply {
            Ok(Some(length)) => Phase::Staged(length),
            Ok(None) | Err(_) => Phase::Receiving,
        };
        reply.map(|_| ())
    }
}

impl Core for Server {}

impl CoreOps for Server {
    fn staged(&self) -> &[u8] {
        match self.phase {
            Phase::Staged(length) => self.writer.frame(length),
            Phase::Receiving | Phase::Held(_) => &[],
        }
    }

    fn written(&mut self, now: MonotonicTime) {
        if let Phase::Staged(length) = self.phase {
            self.line.written(length, now);
        }
        self.phase = Phase::Receiving;
    }

    fn space(&mut self) -> &mut [u8] {
        self.reader.space()
    }

    fn received(&mut self, count: usize, now: MonotonicTime) {
        self.reader.received(count, now);
        self.line.received(count, now);
    }
}

impl Input<'_> {
    /// Look up the request's unit, parse the request, authorize it, run it on the unit's handler
    /// (every unit's, for a broadcast write) and stage the reply, if it gets one
    ///
    /// A reply that can't be formatted ends the session.
    pub(crate) fn handle<U: Units>(self, units: &mut U) -> Result<(), ReplyError> {
        self.into_core().handle(units).map_err(ReplyError)
    }
}

/// A reply couldn't be formatted, which is a fault of the library
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
#[error("{0}")]
pub(crate) struct ReplyError(FormatError);

/// Answer the request in `frame` from `units`, formatting the reply into `writer`; returns its
/// length, or `None` if nothing replies
///
/// A request to a unit this session doesn't serve is ignored, whatever it holds.
fn answer<U: Units>(
    frame: &Frame,
    writer: &mut FrameWriter,
    decode: DecodeLevel,
    units: &mut U,
) -> Result<Option<usize>, FormatError> {
    let mut pdu = ReadCursor::new(frame.payload());
    match frame.header.destination() {
        FrameDestination::UnitId(unit_id) => {
            let Some(unit) = units.unit(unit_id) else {
                match frame.header {
                    // on a shared serial line every server sees the requests to the others
                    #[cfg(feature = "serial")]
                    FrameHeader::Rtu(_) => {
                        tracing::debug!("ignoring a request for unit id: {}", unit_id)
                    }
                    FrameHeader::Tcp { .. } => {
                        tracing::warn!("received frame for unmapped unit id: {}", unit_id)
                    }
                }
                return Ok(None);
            };
            reply(unit, frame.header, &mut pdu, writer, decode)
        }
        #[cfg(feature = "serial")]
        FrameDestination::Broadcast => {
            broadcast(&mut pdu, decode, units);
            Ok(None)
        }
    }
}

/// Answer the request in `pdu`, framed by `header`, from `unit`
///
/// The request is parsed and authorized before the unit's handler is locked, and the handler
/// stays locked for the whole request, so a read of many values is one snapshot.
fn reply<N: Unit>(
    unit: N,
    header: FrameHeader,
    pdu: &mut ReadCursor,
    writer: &mut FrameWriter,
    decode: DecodeLevel,
) -> Result<Option<usize>, FormatError> {
    let reply = match parse(pdu, decode) {
        Ok(request) => match unit.authorize(request.kind()) {
            Authorization::Allow => unit.with_handler(|handler| {
                request
                    .get_reply(header, handler, writer, decode)
                    .map(<[u8]>::len)
            }),
            Authorization::Deny => writer
                .format_ex(
                    header,
                    ExceptionFor::Function(request.get_function()),
                    ExceptionCode::IllegalFunction,
                    decode,
                )
                .map(<[u8]>::len),
        },
        Err(Refusal::Empty) => return Ok(None),
        Err(Refusal::Exception(function, ex)) => writer
            .format_ex(header, function, ex, decode)
            .map(<[u8]>::len),
    };
    reply.map(Some)
}

/// Run the broadcast request in `pdu` on every unit: a write, which nothing answers, so a refused
/// one is only dropped and a handler's exception goes nowhere; a broadcast read is dropped
#[cfg(feature = "serial")]
fn broadcast<U: Units>(pdu: &mut ReadCursor, decode: DecodeLevel, units: &mut U) {
    let Ok(request) = parse(pdu, decode) else {
        return;
    };
    match request {
        Request::Write(write) => units.with_each(|handler| {
            let _: Result<(), ExceptionCode> = write.execute(handler);
        }),
        read => tracing::warn!("broadcast is not supported for {}", read.get_function()),
    }
}

/// Why a request is refused before any handler sees it
enum Refusal {
    /// The frame holds no function code, so there is nothing to answer
    Empty,
    /// Answered, unless broadcast, with this exception
    Exception(ExceptionFor, ExceptionCode),
}

/// Parses the request in a frame's `pdu`
fn parse<'a>(pdu: &'a mut ReadCursor, decode: DecodeLevel) -> Result<Request<'a>, Refusal> {
    let Ok(value) = pdu.read_u8() else {
        tracing::warn!("received an empty frame");
        return Err(Refusal::Empty);
    };
    let Some(function) = FunctionCode::get(value) else {
        tracing::warn!("received unknown function code: {}", value);
        return Err(Refusal::Exception(
            ExceptionFor::Unknown(value),
            ExceptionCode::IllegalFunction,
        ));
    };

    let request = match Request::parse(function, pdu) {
        Ok(x) => x,
        Err(rejection) => {
            tracing::warn!("error parsing {:?} request: {}", function, rejection);
            return Err(Refusal::Exception(
                ExceptionFor::Function(function),
                rejection.exception(),
            ));
        }
    };

    if decode.app.enabled() {
        tracing::info!("PDU RX - {}", RequestDisplay::new(decode.app, &request));
    }

    Ok(request)
}
