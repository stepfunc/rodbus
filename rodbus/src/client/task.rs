// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::future::Future;
use std::num::NonZeroUsize;
use std::pin::{pin, Pin};
use std::time::Duration;

use thiserror::Error;

use rodbus_core::app::Shutdown;
use rodbus_core::client::{Action, Client};
use rodbus_core::decode::DecodeLevel;
use rodbus_core::driver::{EndReason, Fault, MonotonicTime, Read, Wait};

use crate::client::message::{Promises, Request};
use crate::client::queue::Receiver;
use crate::client::run_state::StopReason;
use crate::common::clock::{sleep, TokioClock};
use crate::common::io::{read_into, write_from};
use crate::common::phys::PhysLayer;

/// How a session ends: the channel stopped it, or it failed
#[derive(Debug, Error)]
pub(crate) enum SessionEnd {
    /// The channel was disabled or shut down. The transport waits to be enabled, or ends
    #[error(transparent)]
    Stopped(StopReason),
    /// Reading or writing failed, or the stream ended. The transport waits the retry strategy's
    /// `after_disconnect` delay, failing requests meanwhile, before opening the port or connection
    /// again
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// The core closed the session. The transport retries as after [`Self::Io`]
    #[error(transparent)]
    Fault(#[from] Fault),
}

impl From<&SessionEnd> for EndReason {
    fn from(end: &SessionEnd) -> Self {
        match end {
            SessionEnd::Stopped(StopReason::Disable) => Self::Disabled,
            SessionEnd::Stopped(StopReason::Shutdown) => Self::Shutdown,
            SessionEnd::Io(err) => Self::Io(err.kind().into()),
            SessionEnd::Fault(fault) => Self::Fault(*fault),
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
    rx: Receiver<Request>,
    pub(crate) framing: ClientFraming,
}

impl ClientLoop {
    pub(crate) fn new(rx: Receiver<Request>, framing: ClientFraming) -> Self {
        Self { rx, framing }
    }

    /// What stops the channel now, if anything
    pub(crate) fn stop(&self) -> Option<StopReason> {
        self.rx.run.stop()
    }

    /// Fail everything still queued, and every request made from now on, with `Shutdown`
    pub(crate) async fn shutdown(&mut self) {
        self.rx.close_and_drain().await;
    }

    /// Wait until the channel is enabled, which allows it to run, meanwhile failing requests with
    /// `NoConnection`
    pub(crate) async fn wait_for_enabled(&mut self) -> Result<(), Shutdown> {
        loop {
            let request = tokio::select! {
                // an enable isn't held up by the requests queued behind it
                biased;
                result = self.rx.run.enabled() => return result,
                request = self.rx.queue.recv() => request.ok_or(Shutdown)?,
            };
            request.fail(EndReason::Disconnected);
        }
    }

    /// Wait `delay` before opening the connection or port again, meanwhile failing requests with
    /// `NoConnection`. `Err` is what stopped the channel first
    pub(crate) async fn wait_to_retry(&mut self, delay: Duration) -> Result<(), StopReason> {
        self.offline_until(pin!(sleep(delay))).await
    }

    /// Wait for `operation`, such as an attempt to connect, meanwhile failing requests with
    /// `NoConnection`. `Err` is what stopped the channel first
    ///
    /// The caller pins the operation, so the requests taken meanwhile don't restart it. Biased: the
    /// operation completes once, so it can't starve the queue, and a request queued by the time it
    /// completes is left there, for the session if it connected.
    pub(crate) async fn offline_until<F: Future>(
        &mut self,
        mut operation: Pin<&mut F>,
    ) -> Result<F::Output, StopReason> {
        loop {
            let request = tokio::select! {
                biased;
                reason = self.rx.run.stopped() => return Err(reason),
                output = operation.as_mut() => return Ok(output),
                request = self.rx.queue.recv() => request.ok_or(StopReason::Shutdown)?,
            };
            request.fail(EndReason::Disconnected);
        }
    }

    /// Run requests over `io`, which just opened, until the session ends, and close it. The core
    /// goes with it, so nothing read on `io` carries over to the next
    ///
    /// `io` is closed before the request in progress fails, since its callback can be slow
    pub(crate) async fn run(&mut self, io: PhysLayer) -> SessionEnd {
        let clock = TokioClock::new();
        let mut client = self.framing.client(clock.now());
        // moved here, after the client, so it's dropped first even if this future is
        let mut io = io;
        // one race for the whole session, rather than one for each wait and write. A step never yields
        // between reading an answer and delivering it, so a stop can't lose one
        let Err(end) = tokio::select! {
            biased;
            reason = self.rx.run.stopped() => Err(SessionEnd::Stopped(reason)),
            result = self.run_client(&mut client, &mut io, clock) => result,
        };
        drop(io);
        client.end((&end).into());
        match end {
            // the application asked for it
            SessionEnd::Stopped(_) => tracing::info!("ending session: {end}"),
            SessionEnd::Io(_) | SessionEnd::Fault(_) => tracing::warn!("ending session: {end}"),
        }
        end
    }

    async fn run_client(
        &mut self,
        client: &mut Client<Promises>,
        io: &mut PhysLayer,
        clock: TokioClock,
    ) -> Result<!, SessionEnd> {
        loop {
            self.step(client, io, clock).await?;
        }
    }

    /// Poll `client` and do the one thing it returns: write the request it offers, or wait until
    /// something ends the wait
    ///
    /// Whatever stops the channel ends either at once, and a write it cuts short is the last on this
    /// connection.
    async fn step(
        &mut self,
        client: &mut Client<Promises>,
        io: &mut PhysLayer,
        clock: TokioClock,
    ) -> Result<(), SessionEnd> {
        let decode = *self.rx.level.borrow_and_update();
        client.set_decode_level(decode);
        let action = client.poll(clock.now());
        // [`Self::run`] sees a stop once the task is polled again. One made since, as by a callback the
        // poll ran, is seen here, before the session writes anything more or takes a request
        if let Some(reason) = self.rx.run.stop() {
            return Err(SessionEnd::Stopped(reason));
        }
        let request = match action {
            Action::Transmit { tx, .. } => {
                write_from(io, decode.physical, clock, tx).await?;
                None
            }
            Action::Wait {
                wait: Wait::Read { read, deadline, .. },
                ..
            } => self.wait(io, clock, decode, read, deadline).await?,
            Action::Wait {
                wait: Wait::Until { deadline, .. },
                ..
            } => {
                clock.sleep_until(deadline).await;
                None
            }
            Action::Close { fault, .. } => return Err(fault.into()),
        };
        if let Some(request) = request {
            // it is formatted and logged here, and the level can have changed since the step began
            client.set_decode_level(*self.rx.level.borrow());
            // requests are only taken while there is room
            if let Err(request) = client.send(request) {
                request.fail(EndReason::Disconnected);
            }
        }
        Ok(())
    }

    /// Wait for the first of bytes to read into `read`, a request if there is room for one, a new
    /// decode level, and the deadline. Returns the request, to send once the read no longer
    /// borrows the core
    ///
    /// Biased, in a fixed order: the read before the queue, so requests can't starve the peer, and
    /// before the level and the deadline, so what arrived by its deadline counts, even if a new level
    /// comes with it. One ready request is taken with each read, so a peer that keeps the socket
    /// readable can't starve the handles either; the next step takes the level anyway. A dropped read
    /// loses nothing: what was read stays in the core.
    async fn wait(
        &mut self,
        io: &mut PhysLayer,
        clock: TokioClock,
        decode: DecodeLevel,
        read: Read<'_, Client<Promises>>,
        deadline: Option<MonotonicTime>,
    ) -> Result<Option<Request>, SessionEnd> {
        let has_room = read.has_room();
        tokio::select! {
            biased;
            result = read_into(io, decode.physical, clock, read) => {
                result?;
                if has_room {
                    // this can yield, but with room for a request none waits for what was read
                    Ok(self.rx.recv_ready().await)
                } else {
                    Ok(None)
                }
            }
            // the queue and the watch close only with the last handle, whose drop is a shutdown
            request = self.rx.queue.recv(), if has_room => {
                request.map(Some).ok_or(SessionEnd::Stopped(StopReason::Shutdown))
            }
            changed = self.rx.level.changed() => {
                changed.map(|()| None).map_err(|_| SessionEnd::Stopped(StopReason::Shutdown))
            }
            () = clock.wait(deadline) => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "serial")]
    mod rtu;

    use std::assert_matches;
    use std::future::Future;
    use std::io::ErrorKind;
    use std::task::Poll;

    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
    use tokio::sync::oneshot;
    use tokio::task::coop::{consume_budget, has_budget_remaining};
    use tokio::task::JoinHandle;
    use tokio::time::Instant;
    use tokio_test::task::spawn;

    use rodbus_core::app::{
        AddressRange, ExceptionCode, Period, RequestError, RequestErrorKind, UnitId,
    };

    use super::*;
    use crate::client::message::Promise;
    use crate::client::test_support::{self, io_error, read_coils, stop};
    #[cfg(feature = "ffi")]
    use crate::client::{test_support::Completions, FfiChannel};
    use crate::client::{Channel, RequestParam, WriteMultiple};
    use crate::common::test_support::{
        decode_every_layer, localhost_listener, mbap, register_value, watchdog, READ_REGISTER,
    };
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

    impl ClientLoop {
        /// How many requests the channel queues
        pub(crate) fn max_queued_requests(&self) -> usize {
            self.rx.queue.max_capacity()
        }

        /// The decode level the handles set last
        pub(crate) fn decode_level(&self) -> DecodeLevel {
            *self.rx.level.borrow()
        }
    }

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

        /// A client loop that isn't running, and a channel to it, which is enabled
        fn build(self) -> (Channel, ClientLoop) {
            let (channel, mut rx) = test_support::channel(16);
            channel.enable();
            assert!(rx.run.begin());
            channel.set_decode_level(self.decode);
            (channel, ClientLoop::new(rx, self.framing))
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
                let ended = client_loop.run(PhysLayer::new_duplex(local)).await;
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

        async fn send(&mut self, bytes: &[u8]) {
            self.peer.write_all(bytes).await.unwrap();
        }

        /// What `call` returns once the peer read `request` and wrote `response`
        async fn exchange<T, F: Future<Output = T>>(
            &mut self,
            call: F,
            request: &[u8],
            response: &[u8],
        ) -> T {
            let (result, ()) = tokio::join!(call, async {
                self.expect(request).await;
                self.send(response).await;
            });
            result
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
                    RequestParam::new(UnitId::new(unit), Period::saturating(timeout)),
                    AddressRange::try_new(0x10, 1).unwrap(),
                )
                .await
        })
    }

    /// A read of coils, sent with `tx_id`, that times out
    async fn a_read_of_coils_times_out(channel: &Channel, session: &mut Session, tx_id: u16) {
        let request = read_coils(channel, TIMEOUT);
        session.expect(&mbap(tx_id, 1, &READ_COILS)).await;
        assert_eq!(
            request.await.unwrap().map_err(|err| err.kind()),
            Err(RequestErrorKind::ResponseTimeout)
        );
    }

    /// A read of coils, sent with `tx_id`, that is answered
    async fn a_read_of_coils_is_answered(channel: &Channel, session: &mut Session, tx_id: u16) {
        let result = session
            .exchange(
                read_coils(channel, TIMEOUT),
                &mbap(tx_id, 1, &READ_COILS),
                &mbap(tx_id, 1, &COILS_ON_OFF),
            )
            .await;
        assert_eq!(
            result.unwrap(),
            Ok(vec![Indexed::new(7, true), Indexed::new(8, false)])
        );
    }

    // catches a method that sends another request than its own, or to another unit, the first and
    // the last included, and a result that isn't the answer's
    #[tokio::test(start_paused = true)]
    async fn each_request_method_sends_its_request_and_returns_what_was_answered() {
        watchdog(async {
            let (channel, mut session) = Setup::tcp().decode(decode_every_layer()).spawn();
            let to = |unit| RequestParam::new(UnitId::new(unit), Period::saturating(TIMEOUT));
            let range = |start, count| AddressRange::try_new(start, count).unwrap();

            let result = session
                .exchange(
                    channel.read_coils(to(0), range(0x0107, 2)),
                    &mbap(0, 0, &[0x01, 0x01, 0x07, 0x00, 0x02]),
                    &mbap(0, 0, &[0x01, 0x01, 0b01]),
                )
                .await;
            let coils = vec![Indexed::new(0x0107, true), Indexed::new(0x0108, false)];
            assert_eq!(result, Ok(coils));

            let result = session
                .exchange(
                    channel.read_discrete_inputs(to(0xFF), range(0x0207, 2)),
                    &mbap(1, 0xFF, &[0x02, 0x02, 0x07, 0x00, 0x02]),
                    &mbap(1, 0xFF, &[0x02, 0x01, 0b10]),
                )
                .await;
            let inputs = vec![Indexed::new(0x0207, false), Indexed::new(0x0208, true)];
            assert_eq!(result, Ok(inputs));

            let result = session
                .exchange(
                    channel.read_holding_registers(to(4), range(0x0307, 2)),
                    &mbap(2, 4, &[0x03, 0x03, 0x07, 0x00, 0x02]),
                    &mbap(2, 4, &[0x03, 0x04, 0x12, 0x34, 0x56, 0x78]),
                )
                .await;
            let registers = vec![Indexed::new(0x0307, 0x1234), Indexed::new(0x0308, 0x5678)];
            assert_eq!(result, Ok(registers));

            let result = session
                .exchange(
                    channel.read_input_registers(to(5), range(0x0407, 1)),
                    &mbap(3, 5, &[0x04, 0x04, 0x07, 0x00, 0x01]),
                    &mbap(3, 5, &[0x04, 0x02, 0x9A, 0xBC]),
                )
                .await;
            assert_eq!(result, Ok(vec![Indexed::new(0x0407, 0x9ABC)]));

            let coil = Indexed::new(0x0507, true);
            let written = mbap(4, 6, &[0x05, 0x05, 0x07, 0xFF, 0x00]);
            let result = session
                .exchange(channel.write_single_coil(to(6), coil), &written, &written)
                .await;
            assert_eq!(result, Ok(coil));

            let register = Indexed::new(0x0607, 0x1234);
            let written = mbap(5, 7, &[0x06, 0x06, 0x07, 0x12, 0x34]);
            let result = session
                .exchange(
                    channel.write_single_register(to(7), register),
                    &written,
                    &written,
                )
                .await;
            assert_eq!(result, Ok(register));

            let coils = WriteMultiple::try_new(0x0707, vec![true, false, true]).unwrap();
            let result = session
                .exchange(
                    channel.write_multiple_coils(to(8), coils),
                    &mbap(6, 8, &[0x0F, 0x07, 0x07, 0x00, 0x03, 0x01, 0b101]),
                    &mbap(6, 8, &[0x0F, 0x07, 0x07, 0x00, 0x03]),
                )
                .await;
            assert_eq!(result, Ok(range(0x0707, 3)));

            let registers = WriteMultiple::try_new(0x0807, vec![0x1234, 0x5678]).unwrap();
            let pdu = [0x10, 0x08, 0x07, 0x00, 0x02, 0x04, 0x12, 0x34, 0x56, 0x78];
            let result = session
                .exchange(
                    channel.write_multiple_registers(to(9), registers),
                    &mbap(7, 9, &pdu),
                    &mbap(7, 9, &pdu[..5]),
                )
                .await;
            assert_eq!(result, Ok(range(0x0807, 2)));
        })
        .await;
    }

    // catches a loop that ends the session, or a handle that reports another error, when a response
    // is refused or carries an exception the library doesn't know
    #[tokio::test(start_paused = true)]
    async fn a_refused_response_fails_its_request_with_its_error_and_the_session_goes_on() {
        watchdog(async {
            let (channel, mut session) = Setup::tcp().spawn();

            // the one register, counted as three bytes
            let result = session
                .exchange(
                    read_register(&channel, 1),
                    &mbap(0, 1, &READ_REGISTER),
                    &mbap(0, 1, &[0x03, 0x03, 0x12, 0x34]),
                )
                .await;
            assert_eq!(
                result.unwrap().map_err(|err| err.kind()),
                Err(RequestErrorKind::BadResponse)
            );

            // the echo of a write of no registers
            let registers = WriteMultiple::try_new(0x10, vec![0x1234]).unwrap();
            let param = RequestParam::new(UnitId::new(1), Period::saturating(TIMEOUT));
            let result = session
                .exchange(
                    channel.write_multiple_registers(param, registers),
                    &mbap(1, 1, &[0x10, 0x00, 0x10, 0x00, 0x01, 0x02, 0x12, 0x34]),
                    &mbap(1, 1, &[0x10, 0x00, 0x10, 0x00, 0x00]),
                )
                .await;
            assert_eq!(
                result.map_err(|err| err.kind()),
                Err(RequestErrorKind::BadResponse)
            );

            let result = session
                .exchange(
                    read_register(&channel, 1),
                    &mbap(2, 1, &READ_REGISTER),
                    &mbap(2, 1, &[0x83, 0x7F]),
                )
                .await;
            let unknown = ExceptionCode::Unknown(0x7F);
            assert_eq!(
                result.unwrap().map_err(|err| err.kind()),
                Err(RequestErrorKind::Exception(unknown))
            );

            a_read_of_coils_is_answered(&channel, &mut session, 3).await;
        })
        .await;
    }

    // catches a loop that limits the timeouts of a session without a limit, that gives up a request
    // with the shortest timeout before it's written, and that ends the session over a deadline too
    // far ahead to represent
    #[tokio::test(start_paused = true)]
    async fn a_session_without_a_limit_goes_on_however_many_requests_time_out() {
        watchdog(async {
            let (channel, mut session) = Setup::tcp().spawn();
            let request = read_register_within(&channel, 1, Duration::ZERO);
            // the request fits in the pipe, and the peer takes it before time moves
            session.expect(&mbap(0, 1, &READ_REGISTER)).await;
            assert_eq!(
                request.await.unwrap().map_err(|err| err.kind()),
                Err(RequestErrorKind::ResponseTimeout)
            );
            for tx_id in 1..10 {
                a_read_of_coils_times_out(&channel, &mut session, tx_id).await;
            }

            // the first ends past what a session's time can represent, the other only past Tokio's
            let day = Duration::from_secs(86_400);
            for (tx_id, timeout) in [(10, Duration::MAX), (11, Duration::MAX.saturating_sub(day))] {
                let result = session
                    .exchange(
                        read_register_within(&channel, 1, timeout),
                        &mbap(tx_id, 1, &READ_REGISTER),
                        &mbap(tx_id, 1, &register_value(0x1234)),
                    )
                    .await;
                assert_eq!(result.unwrap(), Ok(vec![Indexed::new(0x10, 0x1234)]));
            }
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_lost_during_a_write_fails_the_request_and_the_session() {
        watchdog(async {
            let (channel, mut session) = Setup::tcp().capacity(SMALL_PIPE).spawn();
            let request = read_coils(&channel, TIMEOUT);
            // the request doesn't fit in the pipe, so the write is pending once the peer has
            // something to read, and fails when the peer goes away
            session.read::<1>().await;
            let (ended, _) = session.hang_up().await;
            assert_matches!(ended, SessionEnd::Io(err) if err.kind() == ErrorKind::BrokenPipe);
            assert_eq!(
                request.await.unwrap().map_err(|err| err.kind()),
                Err(RequestErrorKind::Io)
            );
        })
        .await;
    }

    // catches a write limited by the request's own timeout, or by nothing, on either transport, and
    // an end that keeps only the error's kind
    #[tokio::test(start_paused = true)]
    async fn a_request_that_cant_be_written_ends_the_session_at_the_write_timeout() {
        let setups = [
            Setup::tcp(),
            #[cfg(feature = "serial")]
            Setup::rtu(),
        ];
        watchdog(async {
            for setup in setups {
                let (channel, mut session) = setup.capacity(SMALL_PIPE).spawn();
                let request = read_coils(&channel, TIMEOUT);
                // the request doesn't fit in the pipe, so the write is pending once the peer has
                // something to read
                session.read::<1>().await;
                let writing_since = Instant::now();

                assert_eq!(request.await.unwrap(), Err(io_error(ErrorKind::TimedOut)));
                assert_eq!(writing_since.elapsed(), Duration::from_secs(30));
                assert_matches!(
                    session.ended().await,
                    SessionEnd::Io(err)
                        if err.kind() == ErrorKind::TimedOut && err.get_ref().is_some()
                );
            }
        })
        .await;
    }

    // catches a loop that reports a refused header as another error than the core gave
    #[tokio::test(start_paused = true)]
    async fn a_bad_header_fails_the_request_and_the_session_with_its_error() {
        watchdog(async {
            // an unknown protocol id, a length of zero and one too long for a frame
            let refused = [
                [0, 0, 0xCA, 0xFE, 0, 1, 1],
                [0, 0, 0, 0, 0, 0, 1],
                [0, 0, 0, 0, 0, 255, 1],
            ];
            for header in refused {
                let (channel, mut session) = Setup::tcp().spawn();
                let request = read_coils(&channel, TIMEOUT);
                session.expect(&mbap(0, 1, &READ_COILS)).await;
                session.send(&header).await;

                assert_eq!(
                    request.await.unwrap().map_err(|err| err.kind()),
                    Err(RequestErrorKind::BadFrame)
                );
                assert_matches!(session.ended().await, SessionEnd::Fault(_));
            }
        })
        .await;
    }

    // catches a loop that keeps anything of a session for the next: what was read of a response,
    // the next transaction id or the count of timeouts; one that loses any of them to a setting,
    // which stays with the session; and one that has another limit than it's given
    #[tokio::test(start_paused = true)]
    async fn each_connection_gets_a_new_session_that_settings_dont_replace() {
        watchdog(async {
            let framing = ClientFraming::Tcp {
                max_timeouts: NonZeroUsize::new(3),
            };
            let (channel, mut first) = Setup::new(framing).spawn();
            a_read_of_coils_times_out(&channel, &mut first, 0).await;
            a_read_of_coils_times_out(&channel, &mut first, 1).await;
            let request = read_coils(&channel, TIMEOUT);
            first.expect(&mbap(2, 1, &READ_COILS)).await;
            // a whole MBAP header, which the parser takes, and part of the body
            first.send(&mbap(2, 1, &COILS_ON_OFF)[..8]).await;
            // the client reads what was written before it sees the end of the connection
            let (ended, client_loop) = first.hang_up().await;
            assert_matches!(ended, SessionEnd::Io(err) if err.kind() == ErrorKind::UnexpectedEof);
            assert_eq!(
                request.await.unwrap(),
                Err(io_error(ErrorKind::UnexpectedEof))
            );

            let mut second = Session::run(client_loop, PIPE);
            a_read_of_coils_times_out(&channel, &mut second, 0).await;
            // the first timeout of this session, so it's still running
            a_read_of_coils_is_answered(&channel, &mut second, 1).await;

            a_read_of_coils_times_out(&channel, &mut second, 2).await;
            channel.enable();
            channel.set_decode_level(decode_every_layer());
            a_read_of_coils_times_out(&channel, &mut second, 3).await;
            a_read_of_coils_times_out(&channel, &mut second, 4).await;
            // a session still running ends with a shutdown instead
            drop(channel);
            assert_matches!(second.ended().await, SessionEnd::Fault(_));
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_fails_with_shutdown_when_the_task_is_dropped() {
        watchdog(async {
            let (channel, mut session) = Setup::tcp().spawn();
            let request = read_coils(&channel, TIMEOUT);
            // once the request is written, the loop is waiting for the response
            session.expect(&mbap(0, 1, &READ_COILS)).await;

            session.task.abort();
            assert!(session.task.await.is_err_and(|err| err.is_cancelled()));

            // dropping the loop drops the request's promise, which fails it with Shutdown
            assert_eq!(request.await.unwrap(), Err(Shutdown.into()));
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn the_time_to_write_a_request_doesnt_count_against_its_timeout() {
        const WRITING: Duration = Duration::from_millis(600);
        watchdog(async {
            let (channel, mut session) = Setup::tcp().capacity(SMALL_PIPE).spawn();
            let start = Instant::now();
            let request = read_coils(&channel, TIMEOUT);

            // the peer takes the whole request, but only after a while, and never answers
            session.read::<1>().await;
            tokio::time::sleep(WRITING).await;
            session.read::<11>().await;

            assert_eq!(
                request.await.unwrap().map_err(|err| err.kind()),
                Err(RequestErrorKind::ResponseTimeout)
            );
            assert_eq!(start.elapsed(), WRITING.checked_add(TIMEOUT).unwrap());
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
                unanswered.await.unwrap().map_err(|err| err.kind()),
                Err(RequestErrorKind::ResponseTimeout)
            );
            assert_eq!(last.await.unwrap(), Ok(vec![Indexed::new(0x10, 0x5678)]));
        })
        .await;
    }

    /// Stop `channel` for `reason`, and check that this ends `session` at once and fails `request`,
    /// which it left without an answer. Returns what the client had written that the peer hadn't
    /// read
    async fn assert_stopped_at_once<T: std::fmt::Debug + PartialEq>(
        reason: StopReason,
        channel: &Channel,
        mut session: Session,
        request: JoinHandle<Result<T, RequestError>>,
    ) -> Vec<u8> {
        let stopped_at = Instant::now();
        stop(channel, reason);
        let error = match reason {
            StopReason::Disable => RequestErrorKind::NoConnection,
            StopReason::Shutdown => RequestErrorKind::Shutdown,
        };
        assert_eq!(request.await.unwrap().map_err(|err| err.kind()), Err(error));
        let (ended, _) = session.task.await.unwrap();
        assert_matches!(ended, SessionEnd::Stopped(stopped) if stopped == reason);
        assert_eq!(stopped_at.elapsed(), Duration::ZERO);
        let mut unread = Vec::new();
        session.peer.read_to_end(&mut unread).await.unwrap();
        unread
    }

    // catches a write or a wait for a response that a stop doesn't end, which would last until its
    // timeout, a write that goes on before it looks for a stop, and a stop that waits in the queue
    // behind a request
    #[tokio::test(start_paused = true)]
    async fn a_stop_ends_a_write_partly_made_and_a_wait_for_a_response() {
        watchdog(async {
            for reason in [StopReason::Disable, StopReason::Shutdown] {
                let (channel, mut session) = Setup::tcp().capacity(SMALL_PIPE).spawn();
                let request = read_coils(&channel, TIMEOUT);
                let _queued = read_register(&channel, 1);
                // the request doesn't fit in the pipe, so the write is pending once the peer has
                // something to read, and has room again when the stop comes
                session.read::<1>().await;
                let unread = assert_stopped_at_once(reason, &channel, session, request).await;
                assert_eq!(unread, mbap(0, 1, &READ_COILS)[1..SMALL_PIPE]);

                let (channel, mut session) = Setup::tcp().spawn();
                let request = read_coils(&channel, TIMEOUT);
                session.expect(&mbap(0, 1, &READ_COILS)).await;
                let _queued = read_register(&channel, 1);
                tokio::task::yield_now().await;
                assert_stopped_at_once(reason, &channel, session, request).await;
            }
        })
        .await;
    }

    // catches a session that sees a stop only once its task is polled again: the callback runs in the
    // poll that would go on to take the request queued behind it, and fail or write it
    #[cfg(feature = "ffi")]
    #[tokio::test(start_paused = true)]
    async fn a_request_queued_behind_a_callback_that_stops_the_session_is_sent_by_the_next() {
        watchdog(async {
            let (channel, mut session) = Setup::tcp().spawn();
            let ffi = FfiChannel::new(channel.clone());
            let param = RequestParam::new(UnitId::new(1), Period::saturating(TIMEOUT));
            let range = AddressRange::try_new(7, 2).unwrap();
            let second = Completions::new();
            ffi.read_coils(param, range, move |_| {
                channel.disable();
                channel.enable();
            })
            .unwrap();
            ffi.read_coils(param, range, second.bits()).unwrap();

            session.expect(&mbap(0, 1, &READ_COILS)).await;
            session.send(&mbap(0, 1, &COILS_ON_OFF)).await;
            let mut rest = Vec::new();
            session.peer.read_to_end(&mut rest).await.unwrap();
            assert_eq!(rest, [], "the session wrote after its stop");
            let (ended, mut client_loop) = session.task.await.unwrap();
            assert_matches!(ended, SessionEnd::Stopped(StopReason::Disable));
            assert_eq!(second.take(), []);

            assert!(client_loop.rx.run.begin());
            let mut session = Session::run(client_loop, PIPE);
            session.expect(&mbap(0, 1, &READ_COILS)).await;
        })
        .await;
    }

    // catches a session that yields between reading a response and delivering it, where a stop would
    // drop the response and fail its request
    #[tokio::test(start_paused = true)]
    async fn a_response_is_delivered_in_the_poll_that_reads_it_however_little_budget_is_left() {
        let response = mbap(0, 1, &COILS_ON_OFF);
        let mut delivered_any = false;
        for budget in 1..=8 {
            let (channel, mut client_loop) = Setup::tcp().build();
            // full once the response is written, so more can be written only once it was read
            let (local, mut peer) = tokio::io::duplex(response.len());
            let mut session = spawn(client_loop.run(PhysLayer::new_duplex(local)));
            let mut call = spawn(channel.read_coils(
                RequestParam::new(UnitId::new(1), Period::saturating(TIMEOUT)),
                AddressRange::try_new(7, 2).unwrap(),
            ));
            assert!(call.poll().is_pending());
            let mut request = vec![0; mbap(0, 1, &READ_COILS).len()];
            let mut read = spawn(peer.read_exact(&mut request));
            while read.poll().is_pending() {
                assert!(session.poll().is_pending());
            }
            drop(read);
            peer.write_all(&response).await.unwrap();

            leave_budget(budget).await;
            assert!(session.poll().is_pending());
            tokio::task::yield_now().await;

            let was_read = match spawn(peer.write_all(&[0])).poll() {
                Poll::Ready(result) => result.map(|()| true).unwrap(),
                Poll::Pending => false,
            };
            let delivered = match call.poll() {
                Poll::Ready(result) => Some(result.unwrap()),
                Poll::Pending => None,
            };
            let coils = vec![Indexed::new(7, true), Indexed::new(8, false)];
            assert_eq!(delivered, was_read.then_some(coils), "budget: {budget}");
            delivered_any |= was_read;
        }
        assert!(delivered_any);
    }

    /// Spend this task's cooperative budget until `left` of it is left
    async fn leave_budget(left: usize) {
        tokio::task::yield_now().await;
        let mut budget: usize = 0;
        while has_budget_remaining() {
            consume_budget().await;
            budget = budget.saturating_add(1);
        }
        tokio::task::yield_now().await;
        for _ in left..budget {
            consume_budget().await;
        }
    }

    // catches a session that ends when its decode level changes or its channel is enabled again
    #[tokio::test(start_paused = true)]
    async fn a_decode_level_or_an_enable_leaves_the_session_running_until_it_is_disabled() {
        watchdog(async {
            let (channel, mut session) = Setup::tcp().spawn();

            channel.set_decode_level(decode_every_layer());
            channel.enable();
            a_read_of_coils_is_answered(&channel, &mut session, 0).await;

            channel.disable();
            let (ended, client_loop) = session.task.await.unwrap();
            assert_matches!(ended, SessionEnd::Stopped(StopReason::Disable));
            assert_eq!(client_loop.decode_level(), decode_every_layer());
        })
        .await;
    }

    /// Check that the step waits, and that setting `level` ends it
    fn assert_a_level_ends_the_wait<F>(step: F, channel: &Channel, level: DecodeLevel)
    where
        F: Future<Output = Result<(), SessionEnd>>,
    {
        let mut step = spawn(step);
        assert!(step.poll().is_pending());
        channel.set_decode_level(level);
        assert!(step.is_woken());
        assert_matches!(step.poll(), Poll::Ready(Ok(())));
    }

    // catches a wait, for a request or for a response, that a new level doesn't end, so what arrives
    // next is logged at the old one
    #[tokio::test(start_paused = true)]
    async fn a_new_level_ends_a_wait() {
        let (channel, mut client_loop) = Setup::tcp().build();
        let clock = TokioClock::new();
        let mut client = client_loop.framing.client(clock.now());
        let (local, _peer) = tokio::io::duplex(PIPE);
        let mut io = PhysLayer::new_duplex(local);

        let idle = client_loop.step(&mut client, &mut io, clock);
        assert_a_level_ends_the_wait(idle, &channel, decode_every_layer());

        let _request = read_coils(&channel, TIMEOUT);
        tokio::task::yield_now().await;
        // one step takes the request and the next writes it
        for _ in 0..2 {
            client_loop.step(&mut client, &mut io, clock).await.unwrap();
        }
        let waiting = client_loop.step(&mut client, &mut io, clock);
        assert_a_level_ends_the_wait(waiting, &channel, DecodeLevel::nothing());
    }

    // catches a wait that looks for a new level before it reads, so the next step finds the deadline
    // passed and times the request out
    #[tokio::test(start_paused = true)]
    async fn a_response_that_arrives_with_a_new_level_by_its_deadline_counts() {
        watchdog(async {
            let (channel, mut session) = Setup::tcp().spawn();
            let request = read_coils(&channel, TIMEOUT);
            session.expect(&mbap(0, 1, &READ_COILS)).await;
            // the session sees all three at once
            session.send(&mbap(0, 1, &COILS_ON_OFF)).await;
            channel.set_decode_level(decode_every_layer());
            tokio::time::advance(TIMEOUT).await;
            request.await.unwrap().unwrap();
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
            let Session { peer, task } = Session::run(client_loop, PIPE);
            let (from_client, mut to_client) = tokio::io::split(peer);
            let flood = tokio::spawn(async move {
                let late = mbap(0xFFFF, 1, &COILS_ON_OFF);
                let count = FLOOD.checked_div(late.len()).unwrap();
                to_client.write_all(&late.repeat(count)).await
            });
            // the flood fills the pipe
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
            let request = read_coils(&session.channel, TIMEOUT);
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
            for reason in [StopReason::Disable, StopReason::Shutdown] {
                let Flooded {
                    channel,
                    from_client: _from_client,
                    flood,
                    task,
                } = Flooded::new().await;
                match reason {
                    StopReason::Disable => channel.disable(),
                    StopReason::Shutdown => drop(channel),
                }
                let (ended, _) = task.await.unwrap();
                assert_matches!(ended, SessionEnd::Stopped(stopped) if stopped == reason);
                // the session ended before it read the flood, which fails to write the rest
                assert!(flood.await.unwrap().is_err(), "{reason:?}");
            }
        })
        .await;
    }

    /// What the callback of a request in progress saw
    #[derive(Debug, PartialEq)]
    struct Failed {
        error: RequestErrorKind,
        /// how many bytes the peer had received
        received: usize,
        closed: bool,
    }

    /// Run a session with a request in progress, then `end` it. Returns what the request's callback
    /// saw.
    async fn end_in_progress<F: FnOnce(&Channel, &JoinHandle<(SessionEnd, ClientLoop)>)>(
        end: F,
    ) -> Failed {
        let (channel, session) = Setup::new(ClientFraming::Tcp {
            max_timeouts: NonZeroUsize::new(1),
        })
        .spawn();
        let mut peer = session.peer;
        let (tx, failed) = oneshot::channel();
        let callback = move |result: Result<Indexed<bool>, RequestError>| {
            let mut received = Vec::new();
            let read = tokio_test::task::spawn(peer.read_to_end(&mut received)).poll();
            let closed = read.is_ready();
            let failed = Failed {
                error: result.unwrap_err().kind(),
                received: received.len(),
                closed,
            };
            tx.send(failed).unwrap();
        };
        let request = Request::write_single_coil(
            UnitId::new(1),
            Period::saturating(TIMEOUT),
            Indexed::new(0, true),
            Promise::new(callback),
        );
        channel.tx.send(request).await.unwrap();
        // the request is written once nothing else can run
        tokio::time::sleep(Duration::from_millis(1)).await;
        end(&channel, &session.task);
        failed.await.unwrap()
    }

    // catches a request failed before the connection is closed, which a slow callback then holds
    // open: by the session's end, by the poll that finds the timeout limit reached, or by dropping
    // the task
    #[tokio::test(start_paused = true)]
    async fn the_connection_is_closed_before_the_request_in_progress_fails() {
        watchdog(async {
            let failed = |error| Failed {
                error,
                received: 12,
                closed: true,
            };
            assert_eq!(
                end_in_progress(|channel, _| channel.disable()).await,
                failed(RequestErrorKind::NoConnection)
            );
            assert_eq!(
                end_in_progress(|_, _| ()).await,
                failed(RequestErrorKind::ResponseTimeout)
            );
            assert_eq!(
                end_in_progress(|_, task| task.abort()).await,
                failed(RequestErrorKind::Shutdown)
            );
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
            let task =
                tokio::spawn(
                    async move { client_loop.run(PhysLayer::new_tcp(local.unwrap())).await },
                );

            let request = read_register_within(&channel, 1, Duration::from_secs(3600));
            // closing a socket that holds unread bytes resets the connection
            peer.read_u8().await.unwrap();
            drop(peer);

            assert_eq!(
                request.await.unwrap(),
                Err(io_error(ErrorKind::ConnectionReset))
            );
            assert_matches!(
                task.await.unwrap(),
                SessionEnd::Io(err) if err.kind() == ErrorKind::ConnectionReset
            );
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn failing_requests_for_a_wait_too_long_to_represent_lasts_until_shutdown() {
        watchdog(async {
            let (channel, mut client_loop) = Setup::tcp().build();
            let task = tokio::spawn(async move { client_loop.wait_to_retry(Duration::MAX).await });
            assert_eq!(
                read_register(&channel, 1)
                    .await
                    .unwrap()
                    .map_err(|err| err.kind()),
                Err(RequestErrorKind::NoConnection)
            );
            drop(channel);
            assert_eq!(task.await.unwrap(), Err(StopReason::Shutdown));
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn waiting_to_be_enabled_fails_requests_until_every_handle_is_dropped() {
        watchdog(async {
            let (channel, mut client_loop) = Setup::tcp().build();
            channel.disable();
            let task = tokio::spawn(async move { client_loop.wait_for_enabled().await });
            // it still waits after it failed one
            for _ in 0..2 {
                assert_eq!(
                    read_register(&channel, 1)
                        .await
                        .unwrap()
                        .map_err(|err| err.kind()),
                    Err(RequestErrorKind::NoConnection)
                );
            }

            drop(channel);
            assert_eq!(task.await.unwrap(), Err(Shutdown));
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn failing_requests_for_a_wait_too_long_to_represent_lasts_until_disabled() {
        watchdog(async {
            let (channel, mut client_loop) = Setup::tcp().build();
            let task = tokio::spawn(async move { client_loop.wait_to_retry(Duration::MAX).await });
            channel.disable();
            assert_eq!(task.await.unwrap(), Err(StopReason::Disable));
        })
        .await;
    }
}
