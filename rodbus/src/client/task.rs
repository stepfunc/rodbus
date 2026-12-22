// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::num::NonZeroUsize;
use std::time::Duration;

use tracing::Instrument;

use crate::common::deadline::Deadline;
use crate::common::phys::PhysLayer;

use crate::client::message::{Command, Request, Setting};
use crate::common::frame::{Frame, FrameHeader, FrameWriter, FramedReader, ReadError, TxId};
use crate::error::*;
use crate::types::UnitId;
use crate::DecodeLevel;

/// How a session ends: the channel stopped it, or it failed
#[derive(Debug, PartialEq)]
pub(crate) enum SessionEnd {
    /// The channel was disabled, or every handle was dropped. The transport closes the port or
    /// connection without a retry delay, then waits to be enabled or ends
    Stopped(StateChange),
    /// The transport closes the port or connection, then waits the retry strategy's
    /// `after_disconnect` delay, failing requests meanwhile, before opening it again
    Failed(SessionFailure),
}

impl From<Shutdown> for SessionEnd {
    fn from(_: Shutdown) -> Self {
        SessionEnd::Stopped(StateChange::Shutdown)
    }
}

impl std::fmt::Display for SessionEnd {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            SessionEnd::Stopped(StateChange::Disable) => f.write_str("Channel was disabled"),
            SessionEnd::Stopped(StateChange::Shutdown) => f.write_str("Shutdown was requested"),
            SessionEnd::Failed(SessionFailure::Io(err)) => write!(f, "I/O error: {err}"),
            SessionEnd::Failed(SessionFailure::BadFrame) => {
                f.write_str("Parser encountered a bad frame")
            }
            SessionEnd::Failed(SessionFailure::MaxTimeouts(max)) => {
                write!(f, "Maximum number ({max}) of consecutive timeouts reached")
            }
        }
    }
}

/// Why a session failed
#[derive(Debug, PartialEq)]
pub(crate) enum SessionFailure {
    /// the stream errors
    Io(std::io::ErrorKind),
    /// unrecoverable framing issue
    BadFrame,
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

impl From<ReadError> for SessionFailure {
    fn from(err: ReadError) -> Self {
        match err {
            ReadError::Io(kind) => SessionFailure::Io(kind),
            ReadError::BadFrame(_) => SessionFailure::BadFrame,
        }
    }
}

/// Why a request got no response, which decides whether its session goes on
#[derive(Clone, Copy)]
enum ExchangeError {
    /// Writing the request failed or timed out; the session ends
    Write(std::io::ErrorKind),
    /// Reading the response failed; the session ends
    Read(ReadError),
    /// No response arrived in time; the session goes on, unless it reached its limit of
    /// consecutive timeouts
    Timeout,
    /// The request failed on its own (an exception, a bad response, ...); the session goes on.
    /// The request handlers report a [`RequestError`], so the type doesn't rule out
    /// [`RequestError::ResponseTimeout`] here, but none of them reports one: only the deadline
    /// does, as [`ExchangeError::Timeout`]
    Rejected(RequestError),
}

impl From<ReadError> for ExchangeError {
    fn from(err: ReadError) -> Self {
        Self::Read(err)
    }
}

/// What the request fails with
impl From<ExchangeError> for RequestError {
    fn from(err: ExchangeError) -> Self {
        match err {
            ExchangeError::Write(kind) => Self::Io(kind),
            ExchangeError::Read(err) => err.into(),
            ExchangeError::Timeout => Self::ResponseTimeout,
            ExchangeError::Rejected(err) => err,
        }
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

    /// Count a response timeout, failing the session once it reaches the limit
    fn increment(&mut self) -> Result<(), SessionFailure> {
        match self {
            Self::Unlimited => Ok(()),
            Self::Limited { current, max } => {
                *current = current.saturating_add(1);
                if *current >= max.get() {
                    Err(SessionFailure::MaxTimeouts(max.get()))
                } else {
                    Ok(())
                }
            }
        }
    }
}

/// Whether a frame with `header` is the response to the request sent with `request`
///
/// The unit must match on TCP as well as RTU, since one TCP server may serve several units; TCP
/// also pairs by transaction id. No frame answers a broadcast: a request to address 0 has the
/// header `Rtu(UnitId(0))`, while a frame from address 0 is read as `Rtu(Broadcast)`.
fn answers(header: FrameHeader, request: FrameHeader) -> bool {
    header == request
}

/// The transport a client's requests are framed for
enum RequestFormat {
    Tcp,
    #[cfg(feature = "serial")]
    Rtu,
}

/// How a client frames its requests and reads their responses, chosen together for one transport
pub(crate) struct ClientFraming {
    format: RequestFormat,
    reader: FramedReader,
}

impl ClientFraming {
    /// MBAP framing, for TCP and TLS
    pub(crate) fn tcp() -> Self {
        Self {
            format: RequestFormat::Tcp,
            reader: FramedReader::tcp(),
        }
    }

    /// RTU framing on a serial line at `baud_rate`, whose reader sizes each frame as a response
    #[cfg(feature = "serial")]
    pub(crate) fn rtu(baud_rate: u32) -> Self {
        Self {
            format: RequestFormat::Rtu,
            reader: FramedReader::rtu_response(baud_rate),
        }
    }

    /// Whether a request to `unit_id` is a broadcast, which nothing answers: address 0 on a serial
    /// line. TCP has no broadcast
    fn is_broadcast(&self, unit_id: UnitId) -> bool {
        unit_id == UnitId::broadcast() && !matches!(self.format, RequestFormat::Tcp)
    }

    /// The header of a request to `unit_id`
    fn header(&self, unit_id: UnitId, tx_id: TxId) -> FrameHeader {
        match self.format {
            RequestFormat::Tcp => FrameHeader::new_tcp_header(unit_id, tx_id),
            // a request to address 0 is a broadcast, which nothing answers
            #[cfg(feature = "serial")]
            RequestFormat::Rtu => {
                FrameHeader::new_rtu_header(crate::common::frame::FrameDestination::UnitId(unit_id))
            }
        }
    }
}

pub(crate) struct ClientLoop {
    rx: crate::channel::Receiver<Command>,
    writer: FrameWriter,
    framing: ClientFraming,
    tx_id: TxId,
    timeout_counter: TimeoutCounter,
    decode: DecodeLevel,
    enabled: bool,
}

impl ClientLoop {
    pub(crate) fn new(
        rx: crate::channel::Receiver<Command>,
        framing: ClientFraming,
        decode: DecodeLevel,
        max_timeouts: Option<NonZeroUsize>,
    ) -> Self {
        Self {
            rx,
            writer: FrameWriter::new(),
            framing,
            tx_id: TxId::default(),
            timeout_counter: TimeoutCounter::new(max_timeouts),
            decode,
            enabled: false,
        }
    }

    pub(crate) async fn shutdown(&mut self) {
        self.rx.close_and_drain().await;
    }

    async fn run_cmd(&mut self, cmd: Command, io: &mut PhysLayer) -> Result<(), SessionEnd> {
        match cmd {
            Command::Setting(setting) => {
                self.change_setting(setting);
                if !self.enabled {
                    return Err(SessionEnd::Stopped(StateChange::Disable));
                }
                Ok(())
            }
            Command::Request(request) => self
                .run_one_request(io, request)
                .await
                .map_err(SessionEnd::Failed),
        }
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

    /// Run requests over `io` until the session ends, leaving no partial frame behind for the next
    pub(crate) async fn run(&mut self, io: &mut PhysLayer) -> SessionEnd {
        self.timeout_counter.reset();
        loop {
            if let Err(err) = self.poll(io).await {
                tracing::warn!("ending session: {err}");
                self.framing.reader.reset();
                return err;
            }
        }
    }

    async fn poll(&mut self, io: &mut PhysLayer) -> Result<(), SessionEnd> {
        tokio::select! {
            frame = self.framing.reader.next_frame(io, self.decode) => {
                match frame {
                    Ok(frame) => {
                        // a late answer to an earlier request, whose timeout was already reported
                        tracing::debug!("Received unexpected frame while idle: {:?}", frame.header);
                        Ok(())
                    }
                    Err(err) => Err(SessionEnd::Failed(err.into())),
                }
            }
            res = self.rx.recv() => {
                let cmd: Command = res?;
                self.run_cmd(cmd, io).await
            }
        }
    }

    async fn run_one_request(
        &mut self,
        io: &mut PhysLayer,
        request: Request,
    ) -> Result<(), SessionFailure> {
        let tx_id = self.tx_id.next();
        let result = if self.decode != DecodeLevel::nothing() {
            self.execute_request(io, request, tx_id)
                .instrument(tracing::info_span!("Transaction", tx_id = %tx_id))
                .await
        } else {
            self.execute_request(io, request, tx_id).await
        };

        match result {
            Ok(()) => self.timeout_counter.reset(),
            Err(err) => {
                tracing::warn!("request error: {}", RequestError::from(err));

                match err {
                    // the stream failed, so the session ends
                    ExchangeError::Write(kind) => return Err(SessionFailure::Io(kind)),
                    ExchangeError::Read(err) => return Err(err.into()),
                    // reaching the maximum number of consecutive timeouts ends the session
                    ExchangeError::Timeout => self.timeout_counter.increment()?,
                    // any other failure ends the run of timeouts, e.g. a Modbus exception
                    ExchangeError::Rejected(_) => self.timeout_counter.reset(),
                }
            }
        }

        Ok(())
    }

    /// Send `request` and complete it, whatever becomes of it, with the error returned if it fails
    ///
    /// If the future is dropped, the request goes with it and fails with `Shutdown`.
    async fn execute_request(
        &mut self,
        io: &mut PhysLayer,
        request: Request,
        tx_id: TxId,
    ) -> Result<(), ExchangeError> {
        match self.exchange(io, &request, tx_id).await {
            Ok(Some(response)) => request
                .handle_response(response.payload(), self.decode.app)
                .map_err(ExchangeError::Rejected),
            Ok(None) => {
                request.details.complete_unanswered();
                Ok(())
            }
            Err(err) => {
                request.details.fail(err.into());
                Err(err)
            }
        }
    }

    /// Send `request` and wait for its response, or for the turnaround delay after a broadcast
    /// write, which gets none
    async fn exchange(
        &mut self,
        io: &mut PhysLayer,
        request: &Request,
        tx_id: TxId,
    ) -> Result<Option<Frame>, ExchangeError> {
        let header = self.framing.header(request.id, tx_id);
        let bytes = self
            .writer
            .format_request(
                header,
                request.details.function(),
                &request.details,
                self.decode,
            )
            .map_err(|err| ExchangeError::Rejected(err.into()))?;

        // the timeout covers sending the request as well as receiving the response. Both phases
        // share one wait (a broadcast write replaces it once sent), so the request has at most one timer
        // at a time, and it is never polled once it completed: each branch that waits on it returns
        let mut deadline = std::pin::pin!(Deadline::after(request.timeout()).wait());

        tokio::select! {
            _ = deadline.as_mut() => {
                // part of the request may be on the wire, so the session can't continue
                return Err(ExchangeError::Write(std::io::ErrorKind::TimedOut));
            }
            res = io.write(bytes, self.decode.physical) => {
                res.map_err(|err| ExchangeError::Write(err.kind()))?
            }
        }

        // nothing answers a broadcast: after a write the master waits a turnaround delay, here the
        // request's timeout, from the end of the transmission (Serial Line V1.02 2.4.1). A read
        // can't be broadcast, so it keeps its deadline and times out
        let broadcast_write = self.framing.is_broadcast(request.id) && request.details.is_write();
        if broadcast_write {
            deadline.set(Deadline::after_from(io.quiet_from(), request.timeout()).wait());
        }

        // loop until we get the response to this request or we timeout
        loop {
            let frame = tokio::select! {
                _ = deadline.as_mut() => {
                    // after the turnaround delay a broadcast write is done
                    if broadcast_write {
                        return Ok(None);
                    }
                    return Err(ExchangeError::Timeout);
                }
                frame = self.framing.reader.next_frame(io, self.decode) => {
                    frame?
                }
            };

            if answers(frame.header, header) {
                return Ok(Some(frame));
            }

            // a late answer to an earlier request, whose timeout was already reported
            tracing::debug!(
                "ignoring {:?} while expecting a response from unit {} with {:?}",
                frame.header,
                request.id,
                tx_id
            );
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
                req.details.fail(RequestError::NoConnection);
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
            _ = Deadline::after(duration).wait() => {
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
    mod session_model;

    use std::io::ErrorKind;

    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
    use tokio::task::JoinHandle;
    use tokio::time::Instant;

    use super::*;
    use crate::client::{Channel, RequestParam, WriteMultiple};
    use crate::common::test_support::{mbap, watchdog};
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

    /// The PDU of a read of the holding register at 0x10
    const READ_REGISTER: [u8; 5] = [0x03, 0x00, 0x10, 0x00, 0x01];

    /// The PDU of a response to [`READ_REGISTER`] with `value`
    fn register_value(value: u16) -> [u8; 4] {
        let [high, low] = value.to_be_bytes();
        [0x03, 0x02, high, low]
    }

    /// How to build a client loop under test
    struct Setup {
        framing: ClientFraming,
        capacity: usize,
        decode: DecodeLevel,
        max_timeouts: Option<NonZeroUsize>,
    }

    impl Setup {
        fn tcp() -> Self {
            Self::new(ClientFraming::tcp())
        }

        fn new(framing: ClientFraming) -> Self {
            Self {
                framing,
                capacity: PIPE,
                decode: DecodeLevel::nothing(),
                max_timeouts: None,
            }
        }

        /// Run over a pipe of `capacity` bytes in each direction instead of [`PIPE`]
        fn capacity(self, capacity: usize) -> Self {
            Self { capacity, ..self }
        }

        fn decode(self, decode: DecodeLevel) -> Self {
            Self { decode, ..self }
        }

        /// End the session after `max_timeouts` consecutive response timeouts, if there is a limit
        fn max_timeouts(self, max_timeouts: Option<NonZeroUsize>) -> Self {
            Self {
                max_timeouts,
                ..self
            }
        }

        /// A client loop, and a channel to it, that isn't running
        fn build(self) -> (Channel, ClientLoop) {
            let (tx, rx) = crate::channel::bounded(16);
            let client_loop = ClientLoop::new(rx, self.framing, self.decode, self.max_timeouts);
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

    /// `pipe` as the client's end of its transport: a serial line opens now, and is timed at the
    /// baud rate of [`rtu::BAUD_RATE`]
    fn layer(format: &RequestFormat, pipe: DuplexStream) -> PhysLayer {
        match format {
            RequestFormat::Tcp => PhysLayer::new_duplex(pipe),
            #[cfg(feature = "serial")]
            RequestFormat::Rtu => PhysLayer::new_serial_duplex(pipe, rtu::BAUD_RATE),
        }
    }

    impl Session {
        /// Run a session of `client_loop` over a pipe of `capacity` bytes in each direction
        fn run(mut client_loop: ClientLoop, capacity: usize) -> Self {
            let (local, peer) = tokio::io::duplex(capacity);
            let task = tokio::spawn(async move {
                let mut phys = layer(&client_loop.framing.format, local);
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
                SessionEnd::Failed(SessionFailure::BadFrame)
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

    async fn a_request_that_cant_be_sent_fails_at_its_deadline(setup: Setup) {
        watchdog(async {
            let (channel, mut session) = setup.capacity(SMALL_PIPE).spawn();
            let start = Instant::now();
            let request = read_coils(&channel);

            // the request doesn't fit in the pipe, so the write is pending once the peer has
            // something to read
            session.read::<1>().await;

            assert_eq!(
                request.await.unwrap(),
                Err(RequestError::Io(ErrorKind::TimedOut))
            );
            assert_eq!(start.elapsed(), TIMEOUT);
            assert_eq!(
                session.ended().await,
                SessionEnd::Failed(SessionFailure::Io(ErrorKind::TimedOut))
            );
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_tcp_request_that_cant_be_sent_fails_at_its_deadline() {
        a_request_that_cant_be_sent_fails_at_its_deadline(Setup::tcp()).await;
    }

    #[tokio::test(start_paused = true)]
    async fn the_time_to_send_a_request_counts_against_its_timeout() {
        watchdog(async {
            let (channel, mut session) = Setup::tcp().capacity(SMALL_PIPE).spawn();
            let start = Instant::now();
            let request = read_coils(&channel);

            // the peer takes the whole request, but only after a while, and never answers
            session.read::<1>().await;
            tokio::time::sleep(Duration::from_millis(600)).await;
            session.read::<11>().await;

            assert_eq!(request.await.unwrap(), Err(RequestError::ResponseTimeout));
            assert_eq!(start.elapsed(), TIMEOUT);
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
                    SessionEnd::Failed(SessionFailure::BadFrame)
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
