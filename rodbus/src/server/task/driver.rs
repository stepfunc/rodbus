// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The loop that drives a server session's core over its port

use std::sync::{Arc, Mutex};

use tokio::task::coop::consume_budget;

use crate::common::frame::ReadError;
use crate::common::phys::PhysLayer;
use crate::common::time::{MonotonicTime, TokioClock};
use crate::common::token::{Action, Read, Transmit, Wait};
use crate::common::traits::FormatError;
use crate::decode::PhysDecodeLevel;
use crate::error::*;
use crate::server::control::ServerObserver;
use crate::server::handler::{lock_handler, RequestHandler, ServerHandlerMap};
use crate::server::session::{RequestKind, Server, Unit, Units};
use crate::server::Authorization;
use crate::{DecodeLevel, UnitId};

/// Runs a server's sessions over the connections or ports it's given, one at a time
pub(crate) struct SessionTask<T>
where
    T: RequestHandler,
{
    units: SessionUnits<T>,
    /// the decode level the handle set, and the session's stop
    pub(crate) control: ServerObserver,
    framing: Framing,
}

/// The units a session serves: its server's handlers, which its client's authorization may
/// restrict
pub(super) struct SessionUnits<T: RequestHandler> {
    /// shared by every session of the server
    handlers: Arc<ServerHandlerMap<T>>,
    auth: AuthorizationType,
}

impl<T: RequestHandler> SessionUnits<T> {
    pub(super) fn new(handlers: Arc<ServerHandlerMap<T>>, auth: AuthorizationType) -> Self {
        Self { handlers, auth }
    }
}

/// How a session frames its requests, which each connection or port open gets a new core for
#[derive(Clone, Copy)]
enum Framing {
    Tcp,
    #[cfg(feature = "serial")]
    Rtu {
        baud_rate: u32,
    },
}

impl Framing {
    /// The core of a session that starts now
    fn server(self) -> Server {
        match self {
            Self::Tcp => Server::tcp(),
            #[cfg(feature = "serial")]
            Self::Rtu { baud_rate } => Server::rtu(baud_rate),
        }
    }
}

impl<T> SessionTask<T>
where
    T: RequestHandler,
{
    /// A session over TCP or TLS, which frames requests with MBAP headers and whose requests
    /// `auth` authorizes
    pub(crate) fn tcp(
        handlers: Arc<ServerHandlerMap<T>>,
        auth: AuthorizationType,
        control: ServerObserver,
    ) -> Self {
        Self {
            units: SessionUnits::new(handlers, auth),
            control,
            framing: Framing::Tcp,
        }
    }

    /// A session reading the requests on a serial line at `baud_rate`, which nothing authorizes
    #[cfg(feature = "serial")]
    pub(crate) fn rtu(
        handlers: Arc<ServerHandlerMap<T>>,
        baud_rate: u32,
        control: ServerObserver,
    ) -> Self {
        Self {
            units: SessionUnits::new(handlers, AuthorizationType::None),
            control,
            framing: Framing::Rtu { baud_rate },
        }
    }

    /// Serve requests over `io` until the session ends. Its core goes with it, so nothing read
    /// on `io` carries over to the next
    pub(crate) async fn run(&mut self, io: &mut PhysLayer) -> SessionEnd {
        let end = self.serve(io).await;
        // a stop isn't an error
        if end != SessionEnd::Shutdown {
            tracing::warn!("session error: {}", end);
        }
        end
    }

    async fn serve(&mut self, io: &mut PhysLayer) -> SessionEnd {
        let clock = TokioClock::new();
        let mut server = self.framing.server();
        loop {
            if let Err(end) = self.step(&mut server, io, clock).await {
                return end;
            }
            // a step can complete without waiting on anything that spends the budget, as when it
            // handles a request that gets no reply
            consume_budget().await;
        }
    }

    /// Poll `server` and do the one thing it returns: write the reply it offers, handle the
    /// request it hands over, or wait until something ends the wait
    ///
    /// The step takes the decode level the handle set last; a wait also ends when the handle
    /// sets another, so the next step takes that one. A stop is seen where the step writes or
    /// waits.
    pub(super) async fn step(
        &mut self,
        server: &mut Server,
        io: &mut PhysLayer,
        clock: TokioClock,
    ) -> Result<(), SessionEnd> {
        let decode = self.control.decode();
        server.set_decode_level(decode);
        match server.poll(clock.now()) {
            Action::Transmit { tx } => self.transmit(io, clock, decode.physical, tx).await,
            Action::Input { input } => input.handle(&mut self.units).map_err(SessionEnd::Reply),
            Action::Wait {
                wait: Wait::Read { read, deadline },
            } => self.wait(io, clock, decode, read, deadline).await,
            Action::Wait {
                wait: Wait::Until(deadline),
            } => self.wait_until(clock, deadline).await,
            Action::Close { fault } => Err(SessionEnd::Read(ReadError::BadFrame(fault))),
        }
    }

    /// Write the bytes `tx` offers, unless the session is stopped first
    ///
    /// A write is only cut short by a stop: a level set meanwhile is taken at the next step.
    async fn transmit(
        &mut self,
        io: &mut PhysLayer,
        clock: TokioClock,
        level: PhysDecodeLevel,
        tx: Transmit<'_, Server>,
    ) -> Result<(), SessionEnd> {
        self.control
            .until_stopped(io.write_now(tx.chunk(), level))
            .await
            .ok_or(SessionEnd::Shutdown)?
            .map_err(|err| SessionEnd::Write(err.kind()))?;
        tx.written(clock.now());
        Ok(())
    }

    /// Wait for the first of a stop, a new level from the handle, bytes to read into `read`, and
    /// the deadline
    ///
    /// Biased, in a fixed order: the stop and the level first, so a stop ends the session before
    /// anything read after it reaches the core; then the read; then the deadline. A dropped read
    /// loses nothing: what was read stays in the core.
    async fn wait(
        &mut self,
        io: &mut PhysLayer,
        clock: TokioClock,
        decode: DecodeLevel,
        read: Read<'_, Server>,
        deadline: Option<MonotonicTime>,
    ) -> Result<(), SessionEnd> {
        tokio::select! {
            biased;
            changed = self.control.changed() => changed.map_err(SessionEnd::from),
            result = read_into(io, decode.physical, clock, read) => result,
            () = clock.wait(deadline) => Ok(()),
        }
    }

    /// Wait for the first of a stop, a new level from the handle, and the deadline, reading
    /// nothing
    async fn wait_until(
        &mut self,
        clock: TokioClock,
        deadline: MonotonicTime,
    ) -> Result<(), SessionEnd> {
        tokio::select! {
            biased;
            changed = self.control.changed() => changed.map_err(SessionEnd::from),
            () = clock.wait(Some(deadline)) => Ok(()),
        }
    }

    /// True once the session is stopped
    #[cfg(feature = "serial")]
    pub(crate) fn is_stopped(&self) -> bool {
        self.control.is_stopped()
    }

    /// Sleep for `duration`, unless the session is stopped first
    #[cfg(feature = "serial")]
    pub(crate) async fn sleep_for(
        &mut self,
        duration: std::time::Duration,
    ) -> Result<(), Shutdown> {
        self.control
            .until_stopped(tokio::time::sleep(duration))
            .await
            .ok_or(Shutdown)
    }
}

/// Read into the space `read` lends, and tell the core what was read and when the read completed
async fn read_into(
    io: &mut PhysLayer,
    level: PhysDecodeLevel,
    clock: TokioClock,
    mut read: Read<'_, Server>,
) -> Result<(), SessionEnd> {
    let count = io
        .read(read.space(), level)
        .await
        .map_err(|err| SessionEnd::Read(err.into()))?;
    if count == 0 {
        return Err(SessionEnd::Read(ReadError::Io(
            std::io::ErrorKind::UnexpectedEof,
        )));
    }
    read.received(count, clock.now());
    Ok(())
}

/// Why a session ended
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum SessionEnd {
    /// The session was stopped: by the server's handle, or by the server, which evicted it or
    /// ended
    Shutdown,
    /// Reading a request failed
    Read(ReadError),
    /// Writing a reply failed
    Write(std::io::ErrorKind),
    /// A reply couldn't be formatted
    Reply(FormatError),
}

impl From<Shutdown> for SessionEnd {
    fn from(_: Shutdown) -> Self {
        Self::Shutdown
    }
}

impl std::fmt::Display for SessionEnd {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::Shutdown => f.write_str("channel shutdown"),
            Self::Read(err) => RequestError::from(*err).fmt(f),
            Self::Write(kind) => std::io::Error::from(*kind).fmt(f),
            Self::Reply(err) => err.fmt(f),
        }
    }
}

impl<T: RequestHandler> Units for SessionUnits<T> {
    type Handler = T;

    fn unit(&mut self, id: UnitId) -> Option<impl Unit<Handler = T> + '_> {
        let handler = self.handlers.handler(id)?;
        Some(SessionUnit {
            id,
            handler,
            auth: &self.auth,
        })
    }

    #[cfg(feature = "serial")]
    fn with_each<F: FnMut(&mut T)>(&mut self, mut f: F) {
        for handler in self.handlers.iter() {
            f(lock_handler(handler).as_mut());
        }
    }
}

/// A unit a session serves, as its client may use it
struct SessionUnit<'a, T> {
    id: UnitId,
    handler: &'a Mutex<Box<T>>,
    auth: &'a AuthorizationType,
}

impl<T: RequestHandler> Unit for SessionUnit<'_, T> {
    type Handler = T;

    fn authorize(&self, request: RequestKind) -> Authorization {
        self.auth.is_authorized(self.id, request)
    }

    fn with_handler<R, F: FnOnce(&mut T) -> R>(self, f: F) -> R {
        f(lock_handler(self.handler).as_mut())
    }
}

/// Determines how authorization of user defined requests are handled
pub(crate) enum AuthorizationType {
    /// Requests do not require authorization checks (TCP / RTU)
    None,
    /// Requests are authorized for the client's role (TLS)
    #[cfg(feature = "enable-tls")]
    Handler(crate::tcp::tls::RoleAuthorizer),
}

impl AuthorizationType {
    pub(crate) fn is_authorized(&self, unit_id: UnitId, request: RequestKind) -> Authorization {
        match (self, unit_id, request) {
            (AuthorizationType::None, _, _) => Authorization::Allow,
            #[cfg(feature = "enable-tls")]
            (AuthorizationType::Handler(authorizer), unit_id, request) => {
                authorizer.is_authorized(unit_id, request)
            }
        }
    }
}
