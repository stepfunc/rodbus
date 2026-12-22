// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::io::ErrorKind;
use std::num::NonZeroUsize;
use std::time::Duration;

use tokio::task::coop::consume_budget;

use crate::client::message::{Command, Promises, Setting};
use crate::client::session::{Action, Client, Fault};
use crate::common::io::{read_into, write_from};
use crate::common::phys::PhysLayer;
use crate::common::time::{sleep, MonotonicTime, TokioClock};
use crate::common::token::{Read, Wait};
use crate::decode::DecodeLevel;
use crate::error::{FrameParseError, RequestError, Shutdown};

/// How a session ends: the channel stopped it, or it failed
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum SessionEnd {
    /// The channel was disabled, or every handle was dropped. The transport closes the port or
    /// connection without a retry delay, then waits to be enabled or ends
    Stopped(StateChange),
    /// The transport closes the port or connection, then waits the retry strategy's
    /// `after_disconnect` delay, failing requests meanwhile, before opening it again
    Failed(SessionFailure),
}

impl std::fmt::Display for SessionEnd {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            SessionEnd::Stopped(StateChange::Disable) => f.write_str("Channel was disabled"),
            SessionEnd::Stopped(StateChange::Shutdown) => f.write_str("Shutdown was requested"),
            SessionEnd::Failed(SessionFailure::Io(err)) => write!(f, "I/O error: {err}"),
            SessionEnd::Failed(SessionFailure::BadFrame(_)) => {
                f.write_str("Parser encountered a bad frame")
            }
            SessionEnd::Failed(SessionFailure::MaxTimeouts(max)) => {
                write!(f, "Maximum number ({max}) of consecutive timeouts reached")
            }
        }
    }
}

/// Why a session failed
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum SessionFailure {
    /// the stream errors
    Io(ErrorKind),
    /// unrecoverable framing issue
    BadFrame(FrameParseError),
    /// maximum number of consecutive response timeouts reached
    MaxTimeouts(usize),
}

/// What stops a channel's session, or its waiting to open the next one
#[derive(Copy, Clone, Debug, PartialEq)]
pub(crate) enum StateChange {
    /// the channel was disabled
    Disable,
    /// the mpsc is closed (dropped) on the sender side
    Shutdown,
}

impl From<Shutdown> for StateChange {
    fn from(_: Shutdown) -> Self {
        StateChange::Shutdown
    }
}

impl From<Shutdown> for SessionEnd {
    fn from(_: Shutdown) -> Self {
        Self::Stopped(StateChange::Shutdown)
    }
}

impl From<std::io::Error> for SessionEnd {
    fn from(err: std::io::Error) -> Self {
        Self::Failed(SessionFailure::Io(err.kind()))
    }
}

impl From<Fault> for SessionEnd {
    fn from(fault: Fault) -> Self {
        Self::Failed(match fault {
            Fault::BadFrame(err) => SessionFailure::BadFrame(err),
            Fault::MaxTimeouts(max) => SessionFailure::MaxTimeouts(max),
        })
    }
}

/// What a request without an answer fails with when the session ends
impl From<SessionEnd> for RequestError {
    fn from(end: SessionEnd) -> Self {
        match end {
            SessionEnd::Stopped(StateChange::Shutdown) => Self::Shutdown,
            SessionEnd::Failed(SessionFailure::Io(kind)) => Self::Io(kind),
            SessionEnd::Failed(SessionFailure::BadFrame(err)) => Self::BadFrame(err),
            SessionEnd::Stopped(StateChange::Disable)
            | SessionEnd::Failed(SessionFailure::MaxTimeouts(_)) => Self::NoConnection,
        }
    }
}

/// How a client frames its requests and reads their responses, which each connection or port open
/// gets a new core for
#[derive(Clone, Copy)]
pub(crate) enum ClientFraming {
    /// MBAP framing, for TCP and TLS
    Tcp {
        /// how many consecutive response timeouts end a session, if there is a limit
        max_timeouts: Option<NonZeroUsize>,
    },
    /// RTU framing on a serial line
    #[cfg(feature = "serial")]
    Rtu {
        /// the rate the port is configured with
        baud_rate: u32,
    },
}

impl ClientFraming {
    /// The core of a session over a connection or port that opens at `now`
    fn client(self, now: MonotonicTime) -> Client<Promises> {
        match (self, now) {
            (Self::Tcp { max_timeouts }, _) => Client::tcp(max_timeouts),
            #[cfg(feature = "serial")]
            (Self::Rtu { baud_rate }, now) => Client::rtu(baud_rate, now),
        }
    }
}

/// Runs a channel's sessions over the connections or ports it's given, one at a time, and answers
/// the handles in between
pub(crate) struct ClientLoop {
    rx: crate::channel::Receiver<Command>,
    framing: ClientFraming,
    decode: DecodeLevel,
    enabled: bool,
}

impl ClientLoop {
    pub(crate) fn new(
        rx: crate::channel::Receiver<Command>,
        framing: ClientFraming,
        decode: DecodeLevel,
    ) -> Self {
        Self {
            rx,
            framing,
            decode,
            enabled: false,
        }
    }

    pub(crate) async fn shutdown(&mut self) {
        self.rx.close_and_drain().await;
    }

    pub(crate) async fn wait_for_enabled(&mut self) -> Result<(), Shutdown> {
        loop {
            if self.enabled {
                return Ok(());
            }

            if let Err(StateChange::Shutdown) = self.fail_next_request().await {
                return Err(Shutdown);
            }
        }
    }

    /// Run requests over `io`, which just opened, until the session ends. Its core goes with it,
    /// so nothing read on `io` carries over to the next
    pub(crate) async fn run(&mut self, io: &mut PhysLayer) -> SessionEnd {
        let clock = TokioClock::new();
        let mut client = self.framing.client(clock.now());
        let end = self.run_client(&mut client, io, clock).await;
        client.end(end.into());
        tracing::warn!("ending session: {end}");
        end
    }

    async fn run_client(
        &mut self,
        client: &mut Client<Promises>,
        io: &mut PhysLayer,
        clock: TokioClock,
    ) -> SessionEnd {
        loop {
            if let Err(end) = self.step(client, io, clock).await {
                return end;
            }
            // a step can complete without waiting on anything that spends the budget
            consume_budget().await;
        }
    }

    /// Poll `client` and do the one thing it returns: write the request it offers, or wait until
    /// something ends the wait
    async fn step(
        &mut self,
        client: &mut Client<Promises>,
        io: &mut PhysLayer,
        clock: TokioClock,
    ) -> Result<(), SessionEnd> {
        client.set_decode_level(self.decode);
        let command = match client.poll(clock.now()) {
            Action::Transmit { tx } => {
                write_from(io, self.decode.physical, clock, tx).await?;
                None
            }
            Action::Wait {
                wait: Wait::Read { read, deadline },
            } => self.wait(io, clock, read, deadline).await?,
            Action::Wait {
                wait: Wait::Until(deadline),
            } => {
                clock.sleep_until(deadline).await;
                None
            }
            Action::Close { fault } => return Err(fault.into()),
        };
        match command {
            Some(command) => self.apply(command, client),
            None => Ok(()),
        }
    }

    /// Wait for the first of bytes to read into `read`, a command if there is room for a request,
    /// and the deadline. Returns the command, to apply once the read no longer borrows the core
    ///
    /// Biased, in a fixed order: the read before the queue, so requests can't starve the peer, and
    /// before the deadline, so what arrived by its deadline counts. One ready command is taken with
    /// each read, so a peer that keeps the socket readable can't starve the handles either. A
    /// dropped read loses nothing: what was read stays in the core.
    async fn wait(
        &mut self,
        io: &mut PhysLayer,
        clock: TokioClock,
        read: Read<'_, Client<Promises>>,
        deadline: Option<MonotonicTime>,
    ) -> Result<Option<Command>, SessionEnd> {
        let has_room = read.has_room();
        tokio::select! {
            biased;
            result = read_into(io, self.decode.physical, clock, read) => {
                result?;
                if has_room {
                    Ok(self.rx.recv_ready().await?)
                } else {
                    Ok(None)
                }
            }
            command = self.rx.recv(), if has_room => Ok(Some(command?)),
            () = clock.wait(deadline) => Ok(None),
        }
    }

    /// Hand `client` a request, or change a setting, which ends the session if the channel isn't
    /// enabled
    fn apply(&mut self, command: Command, client: &mut Client<Promises>) -> Result<(), SessionEnd> {
        match command {
            Command::Request(request) => {
                // commands are only taken while there is room
                if let Err(request) = client.send(request) {
                    request.fail(RequestError::NoConnection);
                }
                Ok(())
            }
            Command::Setting(setting) => {
                self.change_setting(setting);
                if self.enabled {
                    Ok(())
                } else {
                    Err(SessionEnd::Stopped(StateChange::Disable))
                }
            }
        }
    }

    pub(crate) fn change_setting(&mut self, setting: Setting) {
        match setting {
            Setting::DecodeLevel(level) => {
                tracing::info!("Decode level changed: {:?}", level);
                self.decode = level;
            }
            Setting::Enable => {
                if !self.enabled {
                    self.enabled = true;
                    tracing::info!("channel enabled");
                }
            }
            Setting::Disable => {
                if self.enabled {
                    self.enabled = false;
                    tracing::info!("channel disabled");
                }
            }
        }
    }

    async fn fail_next_request(&mut self) -> Result<(), StateChange> {
        match self.rx.recv().await? {
            Command::Request(req) => {
                req.fail(RequestError::NoConnection);
                Ok(())
            }
            Command::Setting(x) => {
                self.change_setting(x);
                if self.enabled {
                    Ok(())
                } else {
                    Err(StateChange::Disable)
                }
            }
        }
    }

    pub(crate) async fn fail_requests(&mut self) -> StateChange {
        loop {
            if let Err(err) = self.fail_next_request().await {
                return err;
            }
        }
    }

    pub(crate) async fn fail_requests_for(
        &mut self,
        duration: Duration,
    ) -> Result<(), StateChange> {
        tokio::select! {
            () = sleep(duration) => {
                // Timeout occurred
                Ok(())
            }
            x = self.fail_requests() => {
                Err(x)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "serial")]
    mod rtu;

    use std::io::ErrorKind;

    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
    use tokio::task::JoinHandle;
    use tokio::time::Instant;

    use super::*;
    use crate::client::{Channel, RequestParam, WriteMultiple};
    use crate::common::test_support::{
        localhost_listener, mbap, register_value, watchdog, READ_REGISTER,
    };
    use crate::decode::AppDecodeLevel;
    use crate::error::{AduParseError, FrameParseError};
    use crate::types::{AddressRange, UnitId};
    use crate::Indexed;

    /// The response timeout of the requests the tests make
    const TIMEOUT: Duration = Duration::from_secs(1);

    /// The size of a pipe that holds any request or response, in each direction
    const PIPE: usize = 64;

    /// The size of a pipe smaller than any request, so a write stays pending until the peer reads
    const SMALL_PIPE: usize = 4;

    /// The PDU of a read of coils 7 and 8
    const READ_COILS: [u8; 5] = [0x01, 0x00, 0x07, 0x00, 0x02];

    /// The PDU of a response to [`READ_COILS`]: coil 7 on, coil 8 off
    const COILS_ON_OFF: [u8; 3] = [0x01, 0x01, 0b01];

    /// How to build a client loop under test
    struct Setup {
        framing: ClientFraming,
        capacity: usize,
        decode: DecodeLevel,
    }

    impl Setup {
        fn tcp() -> Self {
            Self::new(ClientFraming::Tcp { max_timeouts: None })
        }

        fn new(framing: ClientFraming) -> Self {
            Self {
                framing,
                capacity: PIPE,
                decode: DecodeLevel::nothing(),
            }
        }

        /// Run over a pipe of `capacity` bytes in each direction instead of [`PIPE`]
        fn capacity(self, capacity: usize) -> Self {
            Self { capacity, ..self }
        }

        fn decode(self, decode: DecodeLevel) -> Self {
            Self { decode, ..self }
        }

        /// End a TCP session after `max_timeouts` consecutive response timeouts, if there is a
        /// limit. An RTU session has none
        fn max_timeouts(self, max_timeouts: Option<NonZeroUsize>) -> Self {
            let framing = match self.framing {
                ClientFraming::Tcp { .. } => ClientFraming::Tcp { max_timeouts },
                #[cfg(feature = "serial")]
                rtu @ ClientFraming::Rtu { .. } => rtu,
            };
            Self { framing, ..self }
        }

        /// A client loop, and a channel to it, that isn't running
        fn build(self) -> (Channel, ClientLoop) {
            let (tx, rx) = crate::channel::bounded(16);
            let client_loop = ClientLoop::new(rx, self.framing, self.decode);
            let channel = Channel {
                tx,
                shutdown: crate::common::cancellation::pair().0,
            };
            (channel, client_loop)
        }

        /// A client loop running a session, and a channel to it
        fn spawn(self) -> (Channel, Session) {
            let capacity = self.capacity;
            let (channel, client_loop) = self.build();
            (channel, Session::run(client_loop, capacity))
        }
    }

    /// A client loop running a session over a pipe, and the peer at the other end of the pipe
    struct Session {
        peer: DuplexStream,
        task: JoinHandle<(SessionEnd, ClientLoop)>,
    }

    impl Session {
        /// Run a session of `client_loop` over a pipe of `capacity` bytes in each direction
        fn run(mut client_loop: ClientLoop, capacity: usize) -> Self {
            let (local, peer) = tokio::io::duplex(capacity);
            let task = tokio::spawn(async move {
                let mut phys = PhysLayer::new_duplex(local);
                let ended = client_loop.run(&mut phys).await;
                (ended, client_loop)
            });
            Self { peer, task }
        }

        /// The next `N` bytes the client wrote
        async fn read<const N: usize>(&mut self) -> [u8; N] {
            let mut bytes = [0; N];
            self.peer.read_exact(&mut bytes).await.unwrap();
            bytes
        }

        /// Check that the next bytes the client wrote are `expected`, and return when the last
        /// of them arrived
        async fn expect(&mut self, expected: &[u8]) -> Instant {
            let mut bytes = vec![0; expected.len()];
            self.peer.read_exact(&mut bytes).await.unwrap();
            assert_eq!(bytes, expected);
            Instant::now()
        }

        /// Read a TCP request of 12 bytes, as all the tests' requests are, and return its
        /// transaction id
        async fn tcp_request(&mut self) -> u16 {
            let [high, low, ..] = self.read::<12>().await;
            u16::from_be_bytes([high, low])
        }

        async fn send(&mut self, bytes: &[u8]) {
            self.peer.write_all(bytes).await.unwrap();
        }

        /// How the session ended, keeping the peer's end open until then
        async fn ended(self) -> SessionEnd {
            let (ended, _) = self.task.await.unwrap();
            ended
        }

        /// Close the peer's end, then return how the session ended and the loop to run the next
        async fn hang_up(self) -> (SessionEnd, ClientLoop) {
            drop(self.peer);
            self.task.await.unwrap()
        }
    }

    /// Read coils 7 and 8 from unit 1 in the background
    fn read_coils(channel: &Channel) -> JoinHandle<Result<Vec<Indexed<bool>>, RequestError>> {
        let channel = channel.clone();
        tokio::spawn(async move {
            channel
                .read_coils(
                    RequestParam::new(UnitId::new(1), TIMEOUT),
                    AddressRange::try_from(7, 2).unwrap(),
                )
                .await
        })
    }

    /// Read the holding register at 0x10 from `unit` in the background
    fn read_register(
        channel: &Channel,
        unit: u8,
    ) -> JoinHandle<Result<Vec<Indexed<u16>>, RequestError>> {
        read_register_within(channel, unit, TIMEOUT)
    }

    /// Read the holding register at 0x10 from `unit` in the background, with `timeout`
    fn read_register_within(
        channel: &Channel,
        unit: u8,
        timeout: Duration,
    ) -> JoinHandle<Result<Vec<Indexed<u16>>, RequestError>> {
        let channel = channel.clone();
        tokio::spawn(async move {
            channel
                .read_holding_registers(
                    RequestParam::new(UnitId::new(unit), timeout),
                    AddressRange::try_from(0x10, 1).unwrap(),
                )
                .await
        })
    }

    /// A read of coils that times out, unanswered
    async fn a_read_of_coils_times_out(channel: &Channel, session: &mut Session) {
        let request = read_coils(channel);
        session.tcp_request().await;
        assert_eq!(request.await.unwrap(), Err(RequestError::ResponseTimeout));
    }

    /// A read of coils that is answered
    async fn a_read_of_coils_is_answered(channel: &Channel, session: &mut Session) {
        let request = read_coils(channel);
        let tx_id = session.tcp_request().await;
        session.send(&mbap(tx_id, 1, &COILS_ON_OFF)).await;
        assert_eq!(
            request.await.unwrap(),
            Ok(vec![Indexed::new(7, true), Indexed::new(8, false)])
        );
    }

    #[tokio::test(start_paused = true)]
    async fn returns_io_error_when_write_fails() {
        watchdog(async {
            let (channel, mut session) = Setup::tcp().capacity(SMALL_PIPE).spawn();
            let request = read_coils(&channel);
            // the request doesn't fit in the pipe, so the write is pending once the peer has
            // something to read, and fails when the peer goes away
            session.read::<1>().await;
            drop(session);
            assert_eq!(
                request.await.unwrap(),
                Err(RequestError::Io(ErrorKind::BrokenPipe))
            );
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn returns_shutdown_when_task_dropped() {
        watchdog(async {
            let (channel, mut session) = Setup::tcp().spawn();
            let request = read_coils(&channel);
            // once the request is written, the loop is waiting for the response
            session.expect(&mbap(0, 1, &READ_COILS)).await;

            session.task.abort();
            assert!(session.task.await.is_err_and(|err| err.is_cancelled()));

            // dropping the loop drops the request's promise, which fails it with Shutdown
            assert_eq!(request.await.unwrap(), Err(RequestError::Shutdown));
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn framing_errors_kill_the_session_while_idle() {
        watchdog(async {
            let (_channel, mut session) = Setup::tcp().spawn();
            // a non-Modbus protocol id
            session
                .send(&[0x00, 0x00, 0xCA, 0xFE, 0x00, 0x01, 0x01])
                .await;
            assert_eq!(
                session.ended().await,
                SessionEnd::Failed(SessionFailure::BadFrame(
                    FrameParseError::UnknownProtocolId(0xCAFE)
                ))
            );
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn transmit_read_coils_when_requested() {
        watchdog(async {
            let (channel, mut session) = Setup::tcp()
                .decode(DecodeLevel::default().application(AppDecodeLevel::DataValues))
                .spawn();
            let request = read_coils(&channel);
            session.expect(&mbap(0, 1, &READ_COILS)).await;
            session.send(&mbap(0, 1, &COILS_ON_OFF)).await;
            assert_eq!(
                request.await.unwrap(),
                Ok(vec![Indexed::new(7, true), Indexed::new(8, false)])
            );
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn counter_resets_when_a_session_starts() {
        watchdog(async {
            let (channel, mut first) = Setup::tcp().max_timeouts(NonZeroUsize::new(2)).spawn();
            for _ in 0..2 {
                a_read_of_coils_times_out(&channel, &mut first).await;
            }
            let (ended, client_loop) = first.hang_up().await;
            assert_eq!(ended, SessionEnd::Failed(SessionFailure::MaxTimeouts(2)));

            let mut second = Session::run(client_loop, PIPE);
            a_read_of_coils_times_out(&channel, &mut second).await;
            // only one timeout in this session, so it is still running
            a_read_of_coils_is_answered(&channel, &mut second).await;
        })
        .await;
    }

    /// A request the peer doesn't take, made on a line that just opened, which waits `gap` before
    /// it's written
    async fn a_request_that_cant_be_written_ends_the_session_at_the_write_timeout(
        setup: Setup,
        gap: Duration,
    ) {
        watchdog(async {
            let (channel, mut session) = setup.capacity(SMALL_PIPE).spawn();
            let request = read_coils(&channel);

            // the request doesn't fit in the pipe, so the write is pending once the peer has
            // something to read
            tokio::time::sleep(gap).await;
            session.read::<1>().await;
            let writing_since = Instant::now();

            assert_eq!(
                request.await.unwrap(),
                Err(RequestError::Io(ErrorKind::TimedOut))
            );
            assert_eq!(writing_since.elapsed(), Duration::from_secs(30));
            assert_eq!(
                session.ended().await,
                SessionEnd::Failed(SessionFailure::Io(ErrorKind::TimedOut))
            );
        })
        .await;
    }

    // catches a write limited by the request's own timeout, or by nothing
    #[tokio::test(start_paused = true)]
    async fn a_tcp_request_that_cant_be_written_ends_the_session_at_the_write_timeout() {
        a_request_that_cant_be_written_ends_the_session_at_the_write_timeout(
            Setup::tcp(),
            Duration::ZERO,
        )
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn the_time_to_write_a_request_doesnt_count_against_its_timeout() {
        const WRITING: Duration = Duration::from_millis(600);
        watchdog(async {
            let (channel, mut session) = Setup::tcp().capacity(SMALL_PIPE).spawn();
            let start = Instant::now();
            let request = read_coils(&channel);

            // the peer takes the whole request, but only after a while, and never answers
            session.read::<1>().await;
            tokio::time::sleep(WRITING).await;
            session.read::<11>().await;

            assert_eq!(request.await.unwrap(), Err(RequestError::ResponseTimeout));
            assert_eq!(start.elapsed(), WRITING.checked_add(TIMEOUT).unwrap());
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_with_a_zero_timeout_is_sent_and_the_session_continues() {
        watchdog(async {
            let (channel, mut session) = Setup::tcp().spawn();
            let request = read_register_within(&channel, 1, Duration::ZERO);
            // the request fits in the pipe, and the peer takes it before time moves
            session.expect(&mbap(0, 1, &READ_REGISTER)).await;
            assert_eq!(request.await.unwrap(), Err(RequestError::ResponseTimeout));
            a_read_of_coils_is_answered(&channel, &mut session).await;
        })
        .await;
    }

    // catches a loop that waits for a timer or another frame before it takes a request queued
    // meanwhile, and one that takes it while the request before it is in flight
    #[tokio::test(start_paused = true)]
    async fn a_queued_request_is_sent_as_soon_as_the_one_before_it_is_answered_or_times_out() {
        const ANSWERED_AFTER: Duration = Duration::from_millis(100);
        watchdog(async {
            let (channel, mut session) = Setup::tcp().spawn();
            let answered = read_register(&channel, 1);
            let sent = session.expect(&mbap(0, 1, &READ_REGISTER)).await;
            let unanswered = read_register(&channel, 2);
            tokio::time::sleep(ANSWERED_AFTER).await;
            // in the queue behind the second
            let last = read_register(&channel, 3);
            session.send(&mbap(0, 1, &register_value(0x1234))).await;

            let second_sent = session.expect(&mbap(1, 2, &READ_REGISTER)).await;
            assert_eq!(second_sent.duration_since(sent), ANSWERED_AFTER);
            let last_sent = session.expect(&mbap(2, 3, &READ_REGISTER)).await;
            assert_eq!(last_sent.duration_since(second_sent), TIMEOUT);
            session.send(&mbap(2, 3, &register_value(0x5678))).await;

            assert_eq!(
                answered.await.unwrap(),
                Ok(vec![Indexed::new(0x10, 0x1234)])
            );
            assert_eq!(
                unanswered.await.unwrap(),
                Err(RequestError::ResponseTimeout)
            );
            assert_eq!(last.await.unwrap(), Ok(vec![Indexed::new(0x10, 0x5678)]));
        })
        .await;
    }

    // catches a session that reports a refused header as another error than the framing gave
    #[tokio::test(start_paused = true)]
    async fn a_response_with_a_length_no_frame_has_fails_the_request_with_that_error() {
        watchdog(async {
            let refused = [
                (0, FrameParseError::MbapLengthZero),
                (255, FrameParseError::FrameLengthTooBig(255, 254)),
            ];
            for (length, error) in refused {
                let (channel, mut session) = Setup::tcp().spawn();
                let request = read_register(&channel, 1);
                session.expect(&mbap(0, 1, &READ_REGISTER)).await;
                session.send(&[0, 0, 0, 0, 0, length, 1]).await;
                assert_eq!(request.await.unwrap(), Err(RequestError::BadFrame(error)));
                assert_eq!(
                    session.ended().await,
                    SessionEnd::Failed(SessionFailure::BadFrame(error))
                );
            }
        })
        .await;
    }

    // catches a loop that counts any frame it reads as an answer; the session model covers one
    // read while idle
    #[tokio::test(start_paused = true)]
    async fn a_frame_skipped_during_a_request_doesnt_reset_the_consecutive_timeouts() {
        watchdog(async {
            // from another transaction, then from another unit
            for (tx_id, unit) in [(7, 1), (1, 2)] {
                let (channel, mut session) =
                    Setup::tcp().max_timeouts(NonZeroUsize::new(2)).spawn();
                a_read_of_coils_times_out(&channel, &mut session).await;

                let request = read_coils(&channel);
                session.expect(&mbap(1, 1, &READ_COILS)).await;
                session.send(&mbap(tx_id, unit, &COILS_ON_OFF)).await;
                assert_eq!(request.await.unwrap(), Err(RequestError::ResponseTimeout));

                // a session still running ends with a shutdown instead
                drop(channel);
                assert_eq!(
                    session.ended().await,
                    SessionEnd::Failed(SessionFailure::MaxTimeouts(2))
                );
            }
        })
        .await;
    }

    // catches a loop that ends a session for any setting, or for none
    #[tokio::test(start_paused = true)]
    async fn disabling_the_channel_ends_the_session_and_other_settings_dont() {
        watchdog(async {
            let (channel, mut client_loop) = Setup::tcp().build();
            // a session runs once the channel is enabled; a setting received while disabled ends it
            client_loop.change_setting(Setting::Enable);
            let mut session = Session::run(client_loop, PIPE);

            let level = DecodeLevel::default().application(AppDecodeLevel::DataValues);
            channel.set_decode_level(level).await.unwrap();
            channel.enable().await.unwrap();
            a_read_of_coils_is_answered(&channel, &mut session).await;

            channel.disable().await.unwrap();
            let (ended, client_loop) = session.task.await.unwrap();
            assert_eq!(ended, SessionEnd::Stopped(StateChange::Disable));
            assert_eq!(client_loop.decode, level);
        })
        .await;
    }

    // catches a loop that loses a setting it takes with a read
    #[tokio::test(start_paused = true)]
    async fn a_decode_level_taken_with_a_read_is_set() {
        watchdog(async {
            let (channel, mut client_loop) = Setup::tcp().build();
            // a session runs once the channel is enabled; a setting received while disabled ends it
            client_loop.change_setting(Setting::Enable);
            let level = DecodeLevel::default().application(AppDecodeLevel::DataValues);
            channel.set_decode_level(level).await.unwrap();

            // the level is queued and the frame waits on the socket before the loop first runs
            let mut session = Session::run(client_loop, PIPE);
            session.send(&mbap(7, 1, &COILS_ON_OFF)).await;
            let (_, client_loop) = session.hang_up().await;
            assert_eq!(client_loop.decode, level);
        })
        .await;
    }

    /// A session whose peer keeps the socket readable for as long as the session runs
    struct Flooded {
        channel: Channel,
        from_client: tokio::io::ReadHalf<DuplexStream>,
        /// writes late answers to an earlier request, several times what the pipe holds, so it
        /// finishes only once the loop has read most of them
        flood: JoinHandle<std::io::Result<()>>,
        task: JoinHandle<(SessionEnd, ClientLoop)>,
    }

    impl Flooded {
        async fn new() -> Self {
            /// more than the loop reads before it yields to the peer
            const PIPE: usize = 1 << 16;
            const FLOOD: usize = 1 << 20;

            let (channel, client_loop) = Setup::tcp().build();
            channel.enable().await.unwrap();
            let Session { peer, task } = Session::run(client_loop, PIPE);
            let (from_client, mut to_client) = tokio::io::split(peer);
            let flood = tokio::spawn(async move {
                let late = mbap(0xFFFF, 1, &COILS_ON_OFF);
                let count = FLOOD.checked_div(late.len()).unwrap();
                to_client.write_all(&late.repeat(count)).await
            });
            // the loop takes the enable, and the flood fills the pipe
            tokio::task::yield_now().await;
            Self {
                channel,
                from_client,
                flood,
                task,
            }
        }
    }

    // catches a loop that looks at the queue only once there is nothing left to read, as does the
    // next test
    #[tokio::test(start_paused = true)]
    async fn a_request_is_sent_while_the_peer_keeps_the_socket_readable() {
        watchdog(async {
            let mut session = Flooded::new().await;
            let request = read_coils(&session.channel);
            let mut written = [0; 12];
            session.from_client.read_exact(&mut written).await.unwrap();
            assert_eq!(written.as_slice(), mbap(0, 1, &READ_COILS));
            assert!(!session.flood.is_finished(), "the loop read the flood");
            drop(request);
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_session_is_stopped_while_the_peer_keeps_the_socket_readable() {
        watchdog(async {
            for change in [StateChange::Disable, StateChange::Shutdown] {
                let Flooded {
                    channel,
                    from_client: _from_client,
                    flood,
                    task,
                } = Flooded::new().await;
                match change {
                    StateChange::Disable => channel.disable().await.unwrap(),
                    StateChange::Shutdown => drop(channel),
                }
                let (ended, _) = task.await.unwrap();
                assert_eq!(ended, SessionEnd::Stopped(change));
                // the session ended before it read the flood, which fails to write the rest
                assert!(flood.await.unwrap().is_err(), "{change:?}");
            }
        })
        .await;
    }

    // catches a read error reported as another kind; a pipe can't fail a read, so this one runs
    // over a socket
    #[tokio::test]
    async fn a_connection_the_peer_resets_fails_the_request_and_the_session_as_reset() {
        watchdog(async {
            let (listener, addr) = localhost_listener().await;
            let (local, accepted) =
                tokio::join!(tokio::net::TcpStream::connect(addr), listener.accept());
            let (mut peer, _) = accepted.unwrap();
            let (channel, mut client_loop) = Setup::tcp().build();
            let task = tokio::spawn(async move {
                client_loop
                    .run(&mut PhysLayer::new_tcp(local.unwrap()))
                    .await
            });

            let request = read_register_within(&channel, 1, Duration::from_secs(3600));
            // closing a socket that holds unread bytes resets the connection
            peer.read_u8().await.unwrap();
            drop(peer);

            assert_eq!(
                request.await.unwrap(),
                Err(RequestError::Io(ErrorKind::ConnectionReset))
            );
            assert_eq!(
                task.await.unwrap(),
                SessionEnd::Failed(SessionFailure::Io(ErrorKind::ConnectionReset))
            );
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn each_connection_numbers_its_requests_from_zero() {
        watchdog(async {
            let (channel, mut first) = Setup::tcp().spawn();
            a_read_of_coils_times_out(&channel, &mut first).await;
            let (_, client_loop) = first.hang_up().await;

            let mut second = Session::run(client_loop, PIPE);
            let request = read_coils(&channel);
            second.expect(&mbap(0, 1, &READ_COILS)).await;
            drop(request);
        })
        .await;
    }

    /// The first connection ends after the peer sent `partial` of a response; a request over the
    /// second connection is answered in full
    async fn a_partial_response_doesnt_reach_the_next_connection(partial: &[u8]) {
        watchdog(async {
            let (channel, mut first) = Setup::tcp().spawn();

            let request = read_register(&channel, 1);
            first.tcp_request().await;
            first.send(partial).await;
            // the client reads what was written before it sees the end of the connection
            let (ended, client_loop) = first.hang_up().await;
            assert_eq!(
                ended,
                SessionEnd::Failed(SessionFailure::Io(ErrorKind::UnexpectedEof))
            );
            assert_eq!(
                request.await.unwrap(),
                Err(RequestError::Io(ErrorKind::UnexpectedEof))
            );

            let mut second = Session::run(client_loop, PIPE);
            let request = read_register(&channel, 1);
            let tx_id = second.tcp_request().await;
            second.send(&mbap(tx_id, 1, &register_value(0x1234))).await;
            assert_eq!(request.await.unwrap(), Ok(vec![Indexed::new(0x10, 0x1234)]));
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn unparsed_bytes_dont_reach_the_next_connection() {
        // less than an MBAP header: the bytes stay in the buffer
        a_partial_response_doesnt_reach_the_next_connection(&[0x00, 0x00, 0x00, 0x00, 0x00]).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_parsed_header_doesnt_reach_the_next_connection() {
        // a whole MBAP header, which the parser takes, and part of the body
        a_partial_response_doesnt_reach_the_next_connection(&[
            0x00, 0x00, 0x00, 0x00, 0x00, 0x05, 0x01, 0x03,
        ])
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_tcp_response_with_another_transaction_id_is_skipped() {
        watchdog(async {
            let (channel, mut session) = Setup::tcp().spawn();
            let start = Instant::now();
            let request = read_register(&channel, 2);
            session.expect(&mbap(0, 2, &READ_REGISTER)).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
            session.send(&mbap(1, 2, &register_value(0x1111))).await;
            session.send(&mbap(0, 2, &register_value(0x2222))).await;
            assert_eq!(request.await.unwrap(), Ok(vec![Indexed::new(0x10, 0x2222)]));
            assert_eq!(start.elapsed(), Duration::from_millis(100));
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_tcp_read_response_whose_byte_count_disagrees_with_its_values_fails_the_read() {
        watchdog(async {
            let (channel, mut session) = Setup::tcp().spawn();
            let request = read_register(&channel, 1);
            let tx_id = session.tcp_request().await;
            // the one register, counted as three bytes
            session
                .send(&mbap(tx_id, 1, &[0x03, 0x03, 0x12, 0x34]))
                .await;
            assert_eq!(
                request.await.unwrap(),
                Err(RequestError::BadResponse(
                    AduParseError::InsufficientBytesForByteCount(3, 2)
                ))
            );
            // the session continues
            a_read_of_coils_is_answered(&channel, &mut session).await;
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_tcp_write_echo_of_a_range_no_request_has_is_a_bad_response() {
        watchdog(async {
            let (channel, mut session) = Setup::tcp().spawn();
            // no registers, and two from 0xFFFF
            let echoes = [
                [0x10, 0x00, 0x10, 0x00, 0x00],
                [0x10, 0xFF, 0xFF, 0x00, 0x02],
            ];
            for (tx_id, echo) in (0..).zip(echoes) {
                let channel = channel.clone();
                let request = tokio::spawn(async move {
                    channel
                        .write_multiple_registers(
                            RequestParam::new(UnitId::new(1), TIMEOUT),
                            WriteMultiple::from(0x10, vec![0x1234, 0x5678]).unwrap(),
                        )
                        .await
                });
                session
                    .expect(&mbap(
                        tx_id,
                        1,
                        &[0x10, 0x00, 0x10, 0x00, 0x02, 0x04, 0x12, 0x34, 0x56, 0x78],
                    ))
                    .await;
                session.send(&mbap(tx_id, 1, &echo)).await;
                assert_eq!(
                    request.await.unwrap(),
                    Err(RequestError::BadResponse(AduParseError::ReplyEchoMismatch))
                );
            }
            // the session continues
            a_read_of_coils_is_answered(&channel, &mut session).await;
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_with_a_timeout_too_long_to_represent_is_answered() {
        watchdog(async {
            let (channel, mut session) = Setup::tcp().spawn();
            let request = read_register_within(&channel, 1, Duration::MAX);
            session.expect(&mbap(0, 1, &READ_REGISTER)).await;
            session.send(&mbap(0, 1, &register_value(0x1234))).await;
            assert_eq!(request.await.unwrap(), Ok(vec![Indexed::new(0x10, 0x1234)]));
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn failing_requests_for_a_wait_too_long_to_represent_lasts_until_shutdown() {
        watchdog(async {
            let (channel, mut client_loop) = Setup::tcp().build();
            let task =
                tokio::spawn(async move { client_loop.fail_requests_for(Duration::MAX).await });
            assert_eq!(
                read_register(&channel, 1).await.unwrap(),
                Err(RequestError::NoConnection)
            );
            drop(channel);
            assert_eq!(task.await.unwrap(), Err(StateChange::Shutdown));
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn waiting_to_be_enabled_fails_requests_until_every_handle_is_dropped() {
        watchdog(async {
            let (channel, mut client_loop) = Setup::tcp().build();
            let task = tokio::spawn(async move {
                let waited = client_loop.wait_for_enabled().await;
                (waited, client_loop)
            });
            assert_eq!(
                read_register(&channel, 1).await.unwrap(),
                Err(RequestError::NoConnection)
            );

            let level = DecodeLevel::default().application(AppDecodeLevel::DataValues);
            channel.set_decode_level(level).await.unwrap();
            // the loop takes the setting and still waits, so it fails the next request too
            assert_eq!(
                read_register(&channel, 1).await.unwrap(),
                Err(RequestError::NoConnection)
            );

            drop(channel);
            let (waited, client_loop) = task.await.unwrap();
            assert_eq!(waited, Err(Shutdown));
            assert_eq!(client_loop.decode, level);
            assert!(!client_loop.enabled);
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn failing_requests_for_a_wait_too_long_to_represent_lasts_until_disabled() {
        watchdog(async {
            let (channel, mut client_loop) = Setup::tcp().build();
            let task =
                tokio::spawn(async move { client_loop.fail_requests_for(Duration::MAX).await });
            channel.disable().await.unwrap();
            assert_eq!(task.await.unwrap(), Err(StateChange::Disable));
        })
        .await;
    }
}
