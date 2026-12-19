// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The Tokio loop of a server's sessions, and the units it hands their cores

use std::sync::{Arc, Mutex};

use tokio::task::coop::consume_budget;

use crate::common::frame::ReadError;
use crate::common::phys::PhysLayer;
use crate::common::time::{MonotonicTime, TokioClock};
use crate::common::token::{Action, Read, Transmit, Wait};
use crate::common::traits::FormatError;
use crate::decode::PhysDecodeLevel;
use crate::error::*;
#[cfg(test)]
use crate::exception::ExceptionCode;
use crate::server::handler::{lock_handler, RequestHandler, ServerHandlerMap};
use crate::server::session::{RequestKind, Server, Unit, Units};
use crate::server::Authorization;
use crate::{DecodeLevel, UnitId};

/// Commands that can be sent to a running server task
#[derive(Copy, Clone)]
pub(crate) enum ServerCommand {
    /// Change the decoding level dynamically
    ChangeDecoding(DecodeLevel),
}

/// Runs a server's sessions over the connections or ports it's given, one at a time
pub(crate) struct SessionTask<T>
where
    T: RequestHandler,
{
    /// shared by every session of the server
    handlers: Arc<ServerHandlerMap<T>>,
    auth: AuthorizationType,
    /// commands from the handle, which closes when the handle is dropped
    commands: tokio::sync::mpsc::Receiver<ServerCommand>,
    framing: Framing,
    decode: DecodeLevel,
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
        commands: tokio::sync::mpsc::Receiver<ServerCommand>,
        decode: DecodeLevel,
    ) -> Self {
        Self {
            handlers,
            auth,
            commands,
            framing: Framing::Tcp,
            decode,
        }
    }

    /// A session reading the requests on a serial line at `baud_rate`, which nothing authorizes
    #[cfg(feature = "serial")]
    pub(crate) fn rtu(
        handlers: Arc<ServerHandlerMap<T>>,
        baud_rate: u32,
        commands: tokio::sync::mpsc::Receiver<ServerCommand>,
        decode: DecodeLevel,
    ) -> Self {
        Self {
            handlers,
            auth: AuthorizationType::None,
            commands,
            framing: Framing::Rtu { baud_rate },
            decode,
        }
    }

    /// Serve requests over `io` until the session ends. Its core goes with it, so nothing read
    /// on `io` carries over to the next
    pub(crate) async fn run(&mut self, io: &mut PhysLayer) -> SessionEnd {
        let end = self.serve(io).await;
        tracing::warn!("session error: {}", end);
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
    /// The handle is seen where the step writes or waits, and the decode level it sets is taken
    /// there too; the server takes it at the next step.
    async fn step(
        &mut self,
        server: &mut Server,
        io: &mut PhysLayer,
        clock: TokioClock,
    ) -> Result<(), SessionEnd> {
        server.set_decode_level(self.decode);
        match server.poll(clock.now()) {
            Action::Transmit { tx } => self.transmit(io, clock, tx).await,
            Action::Input { input } => input.handle(self).map_err(SessionEnd::Reply),
            Action::Wait {
                wait: Wait::Read { read, deadline },
            } => self.wait(io, clock, read, deadline).await,
            Action::Wait {
                wait: Wait::Until(deadline),
            } => self.wait_until(clock, deadline).await,
            Action::Close { fault } => Err(SessionEnd::Read(ReadError::BadFrame(fault))),
        }
    }

    /// Write the bytes `tx` offers, unless the handle is dropped first
    ///
    /// The handle's commands are the only way it can stop the session, so the write is raced
    /// against taking them: a decode level set meanwhile is applied, and a write is only cut
    /// short when the handle is gone.
    async fn transmit(
        &mut self,
        io: &mut PhysLayer,
        clock: TokioClock,
        tx: Transmit<'_, Server>,
    ) -> Result<(), SessionEnd> {
        let level = self.decode.physical;
        tokio::select! {
            biased;
            Shutdown = self.process_commands() => return Err(SessionEnd::Shutdown),
            result = io.write_now(tx.chunk(), level) => {
                result.map_err(|err| SessionEnd::Write(err.kind()))?;
            }
        }
        tx.written(clock.now());
        Ok(())
    }

    /// Wait for the first of a command from the handle, bytes to read into `read`, and the
    /// deadline, and apply the command
    ///
    /// Biased, in a fixed order: the handle's queue first, so a dropped handle ends the session
    /// before anything read after it reaches the core; then the read; then the deadline. A
    /// dropped read loses nothing: what was read stays in the core.
    async fn wait(
        &mut self,
        io: &mut PhysLayer,
        clock: TokioClock,
        read: Read<'_, Server>,
        deadline: Option<MonotonicTime>,
    ) -> Result<(), SessionEnd> {
        let level = self.decode.physical;
        tokio::select! {
            biased;
            command = self.commands.recv() => self.apply(command),
            result = read_into(io, level, clock, read) => result,
            () = clock.wait(deadline) => Ok(()),
        }
    }

    /// Wait for the first of a command from the handle and the deadline, reading nothing, and
    /// apply the command
    async fn wait_until(
        &mut self,
        clock: TokioClock,
        deadline: MonotonicTime,
    ) -> Result<(), SessionEnd> {
        tokio::select! {
            biased;
            command = self.commands.recv() => self.apply(command),
            () = clock.wait(Some(deadline)) => Ok(()),
        }
    }

    /// Apply a command the handle's queue gave, or end the session if the handle is gone
    fn apply(&mut self, command: Option<ServerCommand>) -> Result<(), SessionEnd> {
        let command = command.ok_or(SessionEnd::Shutdown)?;
        self.apply_command(command);
        Ok(())
    }

    #[cfg(feature = "serial")]
    pub(crate) async fn sleep_for(
        &mut self,
        duration: std::time::Duration,
    ) -> Result<(), Shutdown> {
        match tokio::time::timeout(duration, self.process_commands()).await {
            // mpsc closed
            Ok(_) => Err(Shutdown),
            // timeout elapsed
            Err(_) => Ok(()),
        }
    }

    /// Apply the handle's commands until it's dropped
    async fn process_commands(&mut self) -> Shutdown {
        loop {
            match self.commands.recv().await {
                None => return Shutdown,
                Some(command) => self.apply_command(command),
            }
        }
    }

    fn apply_command(&mut self, command: ServerCommand) {
        match command {
            ServerCommand::ChangeDecoding(level) => self.decode = level,
        }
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
    /// The server's handle was dropped
    Shutdown,
    /// Reading a request failed
    Read(ReadError),
    /// Writing a reply failed
    Write(std::io::ErrorKind),
    /// A reply couldn't be formatted
    Reply(FormatError),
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

/// A session serves its server's handlers, which its client's authorization may restrict
impl<T: RequestHandler> Units for SessionTask<T> {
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

#[cfg(test)]
mod tests {
    #[cfg(feature = "serial")]
    mod rtu;
    mod session_model;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;
    use crate::common::test_support::{mbap, watchdog, Link};
    #[cfg(feature = "enable-tls")]
    use crate::server::{AuthorizationHandler, ServerHandlerType};
    #[cfg(feature = "enable-tls")]
    use crate::tcp::tls::server::RoleAuthorizer;
    #[cfg(feature = "enable-tls")]
    use crate::AddressRange;

    /// Holding registers hold their address
    struct Values;

    impl RequestHandler for Values {
        fn read_holding_register(&self, address: u16) -> Result<u16, ExceptionCode> {
            Ok(address)
        }
    }

    /// A session over `link` serving `handlers`, which authorizes nothing
    fn unauthorized<T: RequestHandler>(
        link: Link,
        handlers: ServerHandlerMap<T>,
        commands: tokio::sync::mpsc::Receiver<ServerCommand>,
    ) -> SessionTask<T> {
        match link {
            Link::Tcp => SessionTask::tcp(
                Arc::new(handlers),
                AuthorizationType::None,
                commands,
                DecodeLevel::nothing(),
            ),
            #[cfg(feature = "serial")]
            Link::Rtu => SessionTask::rtu(
                Arc::new(handlers),
                crate::serial::SerialSettings::default().baud_rate,
                commands,
                DecodeLevel::nothing(),
            ),
        }
    }

    /// The session `new` makes from its commands, run over a pipe until the peer closes it;
    /// returns the peer
    fn serve<T: RequestHandler>(
        new: impl FnOnce(tokio::sync::mpsc::Receiver<ServerCommand>) -> SessionTask<T>,
    ) -> tokio::io::DuplexStream {
        run_session(new).0
    }

    /// Like [`serve`], also returning how the session ends
    fn run_session<T: RequestHandler>(
        new: impl FnOnce(tokio::sync::mpsc::Receiver<ServerCommand>) -> SessionTask<T>,
    ) -> (tokio::io::DuplexStream, tokio::task::JoinHandle<SessionEnd>) {
        let (commands_tx, commands) = tokio::sync::mpsc::channel(1);
        let mut session = new(commands);
        let (local, peer) = tokio::io::duplex(1024);
        let task = tokio::spawn(async move {
            let _commands_tx = commands_tx;
            session.run(&mut PhysLayer::new_duplex(local)).await
        });
        (peer, task)
    }

    #[tokio::test]
    async fn a_decode_level_command_reaches_a_running_session() {
        crate::common::test_support::watchdog(async {
            let (commands, rx) = tokio::sync::mpsc::channel(1);
            let mut session = SessionTask::tcp(
                Arc::new(ServerHandlerMap::<Values>::new()),
                AuthorizationType::None,
                rx,
                DecodeLevel::nothing(),
            );
            // the port stays open and quiet, so only the command can end the session
            let (local, _peer) = tokio::io::duplex(64);
            let task = tokio::spawn(async move {
                let ended = session.run(&mut PhysLayer::new_duplex(local)).await;
                (ended, session)
            });
            let level = DecodeLevel::nothing().application(crate::AppDecodeLevel::DataValues);
            commands
                .send(ServerCommand::ChangeDecoding(level))
                .await
                .unwrap();
            // the session receives the buffered command before it sees the handle is gone
            drop(commands);
            let (ended, session) = task.await.unwrap();
            assert_eq!(ended, SessionEnd::Shutdown);
            assert_eq!(session.decode, level);
        })
        .await;
    }

    /// The PDU of a read of the holding register at 0x10
    const READ_REGISTER_0X10: [u8; 5] = [0x03, 0x00, 0x10, 0x00, 0x01];

    /// The PDU of the reply to [`READ_REGISTER_0X10`] from [`Values`]
    const REGISTER_0X10: [u8; 4] = [0x03, 0x02, 0x00, 0x10];

    /// Counts the registers written to it
    struct CountsWrites(std::sync::Arc<std::sync::atomic::AtomicUsize>);

    impl RequestHandler for CountsWrites {
        fn write_single_register(
            &mut self,
            _: crate::types::Indexed<u16>,
        ) -> Result<(), ExceptionCode> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
    }

    // catches a failed reply write that ends the session as anything but a write error, or that
    // lets the next pipelined request run
    #[tokio::test]
    async fn a_reply_that_cant_be_written_ends_the_session_before_the_next_request_runs() {
        watchdog(async {
            let writes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let handlers =
                ServerHandlerMap::single(UnitId::new(1), CountsWrites(writes.clone()).wrap());
            let (mut peer, task) =
                run_session(|commands| unauthorized(Link::Tcp, handlers, commands));
            // two writes of the register at 0x10, then the peer is gone before any reply
            let write = [0x06, 0x00, 0x10, 0x00, 0x01];
            peer.write_all(&[mbap(1, 1, &write), mbap(2, 1, &write)].concat())
                .await
                .unwrap();
            drop(peer);

            assert_eq!(
                task.await.unwrap(),
                SessionEnd::Write(std::io::ErrorKind::BrokenPipe)
            );
            assert_eq!(writes.load(std::sync::atomic::Ordering::SeqCst), 1);
        })
        .await;
    }

    // catches a reply's write that isn't raced against the handle, which a peer that stops
    // reading would hold up forever
    #[tokio::test(start_paused = true)]
    async fn dropping_the_handle_ends_a_session_whose_reply_cant_be_written() {
        watchdog(async {
            let (commands, rx) = tokio::sync::mpsc::channel(1);
            let mut session = SessionTask::tcp(
                Arc::new(ServerHandlerMap::single(UnitId::new(1), Values.wrap())),
                AuthorizationType::None,
                rx,
                DecodeLevel::nothing(),
            );
            // the reply's 11 bytes don't fit, and the peer never reads them
            let (local, mut peer) = tokio::io::duplex(8);
            let task =
                tokio::spawn(async move { session.run(&mut PhysLayer::new_duplex(local)).await });
            peer.write_all(&mbap(1, 1, &READ_REGISTER_0X10))
                .await
                .unwrap();
            // the paused clock only moves once the session is stuck writing
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;

            drop(commands);
            let ended = tokio::time::timeout(std::time::Duration::from_secs(1), task).await;
            assert_eq!(ended.unwrap().unwrap(), SessionEnd::Shutdown);
        })
        .await;
    }

    #[tokio::test]
    async fn a_request_read_with_a_bad_header_after_it_is_answered_before_the_session_ends() {
        watchdog(async {
            let handlers = ServerHandlerMap::single(UnitId::new(1), Values.wrap());
            let (mut peer, task) =
                run_session(|commands| unauthorized(Link::Tcp, handlers, commands));

            // protocol id 1 isn't Modbus
            let bad_header = [0x00, 0x02, 0x00, 0x01, 0x00, 0x06, 0x01];
            let request = mbap(1, 1, &READ_REGISTER_0X10);
            // one write, so the session reads both before it answers
            peer.write_all(&[request.as_slice(), &bad_header].concat())
                .await
                .unwrap();

            let mut written = Vec::new();
            peer.read_to_end(&mut written).await.unwrap();
            assert_eq!(written, mbap(1, 1, &REGISTER_0X10));
            assert_eq!(
                task.await.unwrap(),
                SessionEnd::Read(ReadError::BadFrame(FrameParseError::UnknownProtocolId(1)))
            );
        })
        .await;
    }

    /// Allows a read of holding registers only while the handler of the unit it's for isn't
    /// locked
    #[cfg(feature = "enable-tls")]
    struct AllowsWhileUnlocked(ServerHandlerType<Values>);

    #[cfg(feature = "enable-tls")]
    impl AuthorizationHandler for AllowsWhileUnlocked {
        fn read_holding_registers(
            &self,
            _unit_id: UnitId,
            _range: AddressRange,
            _role: &str,
        ) -> Authorization {
            match self.0.try_lock() {
                Ok(_) => Authorization::Allow,
                Err(_) => Authorization::Deny,
            }
        }
    }

    /// An authorization handler that reaches the same handler, as an FFI callback updating the
    /// unit's values does, would deadlock if it were asked while the session holds the lock
    #[cfg(feature = "enable-tls")]
    #[tokio::test]
    async fn a_request_is_authorized_before_its_handler_is_locked() {
        watchdog(async {
            let handler = Values.wrap();
            let authorizer = AllowsWhileUnlocked(handler.clone());
            let auth = AuthorizationType::Handler(RoleAuthorizer::new(
                std::sync::Arc::new(authorizer),
                "operator".to_string(),
            ));
            let handlers = ServerHandlerMap::single(UnitId::new(1), handler);
            let mut peer = serve(|commands| {
                SessionTask::tcp(Arc::new(handlers), auth, commands, DecodeLevel::nothing())
            });

            peer.write_all(&mbap(1, 1, &READ_REGISTER_0X10))
                .await
                .unwrap();
            // the session ends once it has answered what it read
            peer.shutdown().await.unwrap();
            let mut written = Vec::new();
            peer.read_to_end(&mut written).await.unwrap();
            assert_eq!(written, mbap(1, 1, &REGISTER_0X10));
        })
        .await;
    }
}
