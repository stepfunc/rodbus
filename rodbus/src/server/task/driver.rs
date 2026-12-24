// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The loop that drives a server session's core over its port

use std::io::ErrorKind;
use std::sync::{Arc, Mutex};

use thiserror::Error;

use rodbus_core::app::Shutdown;
use rodbus_core::driver::{Fault, MonotonicTime, Read, Wait};
use rodbus_core::server::{Action, ReplyError, RequestKind, Server, Unit, Units};

use crate::common::clock::TokioClock;
use crate::common::io::{read_into, write_from};
use crate::common::phys::PhysLayer;
use crate::server::control::ServerObserver;
use crate::server::handler::lock_handler;
use crate::server::{Authorization, RequestHandler, ServerHandlerMap};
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
        // one race for the whole session, rather than one for each wait and write. A stop can drop a
        // request that was read, but not one that is being handled
        let Err(end) = tokio::select! {
            biased;
            () = self.control.stopped() => Err(SessionEnd::Shutdown),
            result = self.serve(io) => result,
        };
        match &end {
            SessionEnd::Shutdown => {}
            // clients come and go, and closing the connection is how one ends its session
            SessionEnd::Io(err) if err.kind() == ErrorKind::UnexpectedEof => {
                tracing::info!("session ended: {err}");
            }
            _ => tracing::warn!("session error: {end}"),
        }
        end
    }

    async fn serve(&mut self, io: &mut PhysLayer) -> Result<!, SessionEnd> {
        let clock = TokioClock::new();
        let mut server = self.framing.server();
        loop {
            self.step(&mut server, io, clock).await?;
        }
    }

    /// Poll `server` and do the one thing it returns: write the reply it offers, handle the
    /// request it hands over, or wait until something ends the wait
    ///
    /// The step takes the decode level the handle set last; a wait also ends when the handle
    /// sets another, so the next step takes that one.
    pub(super) async fn step(
        &mut self,
        server: &mut Server,
        io: &mut PhysLayer,
        clock: TokioClock,
    ) -> Result<(), SessionEnd> {
        // [`Self::run`] sees a stop once the task is polled again. One made since, as by a handler, is
        // seen here, before the session writes or handles anything more
        if self.control.is_stopped() {
            return Err(SessionEnd::Shutdown);
        }
        let decode = self.control.decode();
        server.set_decode_level(decode);
        match server.poll(clock.now()) {
            Action::Transmit { tx, .. } => write_from(io, decode.physical, clock, tx)
                .await
                .map_err(SessionEnd::Io),
            Action::Input { input, .. } => input.handle(&mut self.units).map_err(SessionEnd::Reply),
            Action::Wait {
                wait: Wait::Read { read, deadline, .. },
                ..
            } => self.wait(io, clock, decode, read, deadline).await,
            Action::Wait {
                wait: Wait::Until { deadline, .. },
                ..
            } => self.wait_until(clock, deadline).await,
            Action::Close { fault, .. } => Err(SessionEnd::Fault(fault)),
        }
    }

    /// Wait for the first of a new level from the handle, bytes to read into `read`, and the deadline
    ///
    /// Biased, in that order. A dropped read loses nothing: what was read stays in the core.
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
            changed = self.control.level_changed() => changed.map_err(SessionEnd::from),
            result = read_into(io, decode.physical, clock, read) => {
                result.map_err(SessionEnd::Io)
            }
            () = clock.wait(deadline) => Ok(()),
        }
    }

    /// Wait for the first of a new level from the handle and the deadline, reading nothing
    async fn wait_until(
        &mut self,
        clock: TokioClock,
        deadline: MonotonicTime,
    ) -> Result<(), SessionEnd> {
        tokio::select! {
            biased;
            changed = self.control.level_changed() => changed.map_err(SessionEnd::from),
            () = clock.wait(Some(deadline)) => Ok(()),
        }
    }
}

/// Why a session ended
#[derive(Debug, Error)]
pub(crate) enum SessionEnd {
    /// The session was stopped: by the server's handle, or by the server, which evicted it or
    /// ended
    #[error("channel shutdown")]
    Shutdown,
    /// The core closed the session
    #[error(transparent)]
    Fault(Fault),
    /// Reading or writing failed, or the I/O reached its end
    #[error(transparent)]
    Io(std::io::Error),
    /// A reply couldn't be formatted
    #[error(transparent)]
    Reply(ReplyError),
}

impl From<Shutdown> for SessionEnd {
    fn from(_: Shutdown) -> Self {
        Self::Shutdown
    }
}

impl<T: RequestHandler> Units for SessionUnits<T> {
    type Handler = T;

    fn unit(&mut self, id: UnitId) -> Option<impl Unit<Handler = T> + '_> {
        let handler = self.handlers.get(id)?;
        Some(SessionUnit {
            id,
            handler,
            auth: &self.auth,
        })
    }

    fn with_each<F: FnMut(&mut T)>(&mut self, mut f: F) {
        for handler in self.handlers.iter() {
            f(&mut lock_handler(handler));
        }
    }
}

/// A unit a session serves, as its client may use it
struct SessionUnit<'a, T> {
    id: UnitId,
    handler: &'a Mutex<T>,
    auth: &'a AuthorizationType,
}

impl<T: RequestHandler> Unit for SessionUnit<'_, T> {
    type Handler = T;

    fn authorize(&self, request: RequestKind) -> Authorization {
        self.auth.is_authorized(self.id, request)
    }

    fn with_handler<R, F: FnOnce(&mut T) -> R>(self, f: F) -> R {
        f(&mut lock_handler(self.handler))
    }
}

/// Determines how authorization of user defined requests are handled
pub(crate) enum AuthorizationType {
    /// Requests do not require authorization checks (TCP / RTU)
    None,
    /// Requests are authorized for the client's role (TLS)
    #[cfg(feature = "tls")]
    Handler(crate::tcp::tls::RoleAuthorizer),
}

impl AuthorizationType {
    pub(crate) fn is_authorized(&self, unit_id: UnitId, request: RequestKind) -> Authorization {
        match (self, unit_id, request) {
            (AuthorizationType::None, _, _) => Authorization::Allow,
            #[cfg(feature = "tls")]
            (AuthorizationType::Handler(authorizer), unit_id, request) => {
                authorizer.is_authorized(unit_id, request)
            }
        }
    }
}
