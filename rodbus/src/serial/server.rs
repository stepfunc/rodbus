// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::sync::Arc;

use crate::serial::OpenPort;
use crate::server::control::pair;
use crate::server::task::{SessionEnd, SessionTask};
use crate::server::{RequestHandler, ServerHandle, ServerHandlerMap, ServerTask};
use crate::{default_retry_strategy, DecodeLevel, RetryStrategy, SerialSettings, Shutdown};

/// A Modbus RTU server on a serial port
///
/// Set the options, then create the server's [`task`](Self::task) and run it:
///
/// ```no_run
/// # use rodbus::server::*;
/// # use rodbus::*;
/// # struct Handler;
/// # impl RequestHandler for Handler {}
/// # fn start() {
/// let map = ServerHandlerMap::single(UnitId::new(1), Handler.wrap());
/// let (handle, task) = RtuServer::new("/dev/ttyS0", SerialSettings::default()).task(map);
/// tokio::spawn(task.run());
/// // dropping the handle shuts the server down
/// # }
/// ```
pub struct RtuServer {
    path: String,
    settings: SerialSettings,
    retry: Box<dyn RetryStrategy>,
    decode: DecodeLevel,
}

impl RtuServer {
    /// A server on the serial port at `path`, generally `/dev/ttyS0` on Linux and `COM1` on
    /// Windows, opened with `settings`
    pub fn new<P: Into<String>>(path: P, settings: SerialSettings) -> Self {
        Self {
            path: path.into(),
            settings,
            retry: default_retry_strategy(),
            decode: DecodeLevel::default(),
        }
    }

    /// Set when to reopen the port after it can't be opened or fails
    ///
    /// Note: defaults to [`default_retry_strategy()`]
    #[must_use]
    pub fn retry(mut self, retry: Box<dyn RetryStrategy>) -> Self {
        self.retry = retry;
        self
    }

    /// Set the decode level, which [`ServerHandle::set_decode_level`] changes later
    ///
    /// Note: defaults to [`DecodeLevel::default()`]
    #[must_use]
    pub fn decode_level(mut self, level: DecodeLevel) -> Self {
        self.decode = level;
        self
    }

    /// Create the server's task for `handlers`, keyed by unit ID
    ///
    /// The task opens the port once it runs, and stops when the [`ServerHandle`] is dropped or
    /// [`ServerHandle::shutdown`] is called.
    pub fn task<T: RequestHandler>(
        self,
        handlers: ServerHandlerMap<T>,
    ) -> (ServerHandle, ServerTask<T>) {
        let span = tracing::info_span!("Modbus-Server-RTU", "port" = ?self.path);
        let (handle, task) = self.build(handlers);
        (handle, ServerTask::rtu(task, span))
    }

    /// Create the task serving `handlers`, and its handle
    pub(crate) fn build<T: RequestHandler>(
        self,
        handlers: ServerHandlerMap<T>,
    ) -> (ServerHandle, RtuServerTask<T>) {
        let (handle, control) = pair(self.decode);
        let task = RtuServerTask {
            port: self.path,
            retry: self.retry,
            settings: self.settings,
            session: SessionTask::rtu(Arc::new(handlers), self.settings.baud_rate, control),
        };
        (handle, task)
    }
}

impl std::fmt::Debug for RtuServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RtuServer")
            .field("path", &self.path)
            .field("settings", &self.settings)
            .field("decode", &self.decode)
            .finish_non_exhaustive()
    }
}

pub(crate) struct RtuServerTask<T>
where
    T: RequestHandler,
{
    port: String,
    retry: Box<dyn RetryStrategy>,
    settings: SerialSettings,
    /// sees the handle's stop, which every wait of the task watches
    session: SessionTask<T>,
}

impl<T> RtuServerTask<T>
where
    T: RequestHandler,
{
    /// Run until the handle is dropped or shutdown is requested
    ///
    /// A port isn't opened once the handle has stopped the task, even before the task first runs.
    pub(crate) async fn run(&mut self) {
        loop {
            if self.session.control.is_stopped() {
                return;
            }
            match crate::serial::open(&self.port, self.settings) {
                Ok(port) => {
                    if let Err(Shutdown) = self.run_port(port).await {
                        return;
                    }
                }
                Err(err) => {
                    let delay = self.retry.after_failed_connect();
                    tracing::warn!(
                        "unable to open serial port, retrying in {:?} - error: {}",
                        delay,
                        err
                    );
                    if let Err(Shutdown) = self.session.control.sleep_for(delay).await {
                        return;
                    }
                }
            }
        }
    }

    /// Serve a port that just opened until shutdown or failure, then wait before it's reopened
    async fn run_port(&mut self, port: OpenPort) -> Result<(), Shutdown> {
        self.retry.reset();
        tracing::info!("opened port");
        // run an open port until shutdown or failure
        let mut phys = port.into_phys();
        if let SessionEnd::Shutdown = self.session.run(&mut phys).await {
            return Err(Shutdown);
        }
        // closed before the wait, which would otherwise hold the port open for as long as it lasts
        drop(phys);
        // we wait here to prevent any kind of rapid retry scenario if the port opens and immediately fails
        let delay = self.retry.after_disconnect();
        tracing::warn!("waiting {:?} to reopen port", delay);
        self.session.control.sleep_for(delay).await
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::mpsc::error::TryRecvError;
    use tokio::sync::mpsc::UnboundedReceiver;
    use tokio::time::Instant;

    use crate::common::phys::PhysLayer;
    use crate::common::test_support::{
        decode_every_layer, handlers, watchdog, DefaultHandler, Stop,
    };
    use crate::serial::test_util::{
        assert_waited, rtu, PeerView, RecordingRetry, RetryCall, DELAY, T3_5_AT_1200, UNOPENABLE,
    };
    use crate::server::{create_rtu_server_task, spawn_rtu_server_task};
    use crate::{DataBits, FlowControl, Parity, StopBits};

    use super::*;

    /// A server for a port that can't be opened, so every attempt fails and the task falls into
    /// its retry delay, and the calls the task makes on its retry strategy
    fn unopenable_port() -> (
        ServerHandle,
        ServerTask<DefaultHandler>,
        UnboundedReceiver<RetryCall>,
    ) {
        let (strategy, retry) = RecordingRetry::boxed();
        let (handle, task) = RtuServer::new(UNOPENABLE, SerialSettings::default())
            .retry(strategy)
            .task(handlers());
        (handle, task, retry)
    }

    // catches a builder that drops or replaces the path, the settings or the decode level,
    // another default level, and another default retry strategy, or one already advanced
    #[test]
    fn the_task_has_the_path_settings_and_decode_level_it_was_built_with() {
        const PATH: &str = "/dev/ttyUSB7";
        let settings = SerialSettings {
            baud_rate: 19200,
            data_bits: DataBits::Seven,
            flow_control: FlowControl::Hardware,
            stop_bits: StopBits::Two,
            parity: Parity::Even,
        };
        for (server, level) in [
            (RtuServer::new(PATH, settings), DecodeLevel::default()),
            (
                RtuServer::new(PATH, settings).decode_level(decode_every_layer()),
                decode_every_layer(),
            ),
        ] {
            let (_handle, mut task) = server.build(handlers());
            assert_eq!(task.port, PATH);
            assert_eq!(task.settings, settings);
            assert_eq!(task.session.control.decode(), level);
            assert_eq!(
                task.retry.after_failed_connect(),
                default_retry_strategy().after_failed_connect()
            );
        }
    }

    /// How a test makes a server with the functions the builders replace
    #[derive(Clone, Copy, Debug)]
    enum Function {
        Spawn,
        Create,
    }

    // catches a function that doesn't give the task its retry strategy, and a spawned task that
    // the returned handle doesn't stop
    #[tokio::test(start_paused = true)]
    async fn the_functions_give_the_task_their_retry_strategy_and_the_handle_stops_it() {
        watchdog(async {
            for (function, stop) in [
                (Function::Spawn, Stop::Shutdown),
                (Function::Create, Stop::DropHandle),
            ] {
                let (strategy, mut retry) = RecordingRetry::boxed();
                let decode = DecodeLevel::nothing();
                let settings = SerialSettings::default();
                let handle = match function {
                    Function::Spawn => {
                        spawn_rtu_server_task(UNOPENABLE, settings, strategy, handlers(), decode)
                            .unwrap()
                    }
                    Function::Create => {
                        let (handle, task) = create_rtu_server_task(
                            UNOPENABLE,
                            settings,
                            strategy,
                            handlers(),
                            decode,
                        );
                        tokio::spawn(task.run());
                        handle
                    }
                };
                assert_eq!(
                    retry.recv().await,
                    Some(RetryCall::AfterFailedConnect),
                    "{function:?}"
                );

                let _handle = stop.apply(handle);
                // the strategy goes with the task, which the paused clock would otherwise move
                // through the delay to the next attempt
                assert_eq!(retry.recv().await, None, "{function:?}");
            }
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_stop_interrupts_the_wait_before_reopening_the_port() {
        watchdog(async {
            for stop in Stop::ALL {
                let (handle, task, mut retry) = unopenable_port();
                let task = tokio::spawn(task.run());

                // wait until opening the port has actually failed, otherwise the task might be
                // stopped before it ever reaches the delay and the test would prove nothing
                assert_eq!(retry.recv().await, Some(RetryCall::AfterFailedConnect));
                let waiting_since = Instant::now();

                let _handle = stop.apply(handle);

                task.await.unwrap();
                // the paused clock would advance through the delay if nothing interrupted it
                assert_eq!(waiting_since.elapsed(), Duration::ZERO, "{stop:?}");
                // the strategy goes with the task, without being asked for another delay
                assert_eq!(
                    retry.try_recv(),
                    Err(TryRecvError::Disconnected),
                    "{stop:?}"
                );
            }
        })
        .await;
    }

    // catches a task that opens the port before it looks at the handle, where a server stopped
    // before it first runs would still open (and here fail to open) its port
    #[tokio::test(start_paused = true)]
    async fn a_task_stopped_before_it_runs_doesnt_open_the_port() {
        watchdog(async {
            for stop in Stop::ALL {
                let (handle, task, mut retry) = unopenable_port();

                let _handle = stop.apply(handle);
                task.run().await;
                // a failed open would have asked the strategy for a delay
                assert_eq!(retry.recv().await, None, "{stop:?}");
            }
        })
        .await;
    }

    /// The baud rate of a [`PipePort`], slower than the default so a session timed by the
    /// default rate shows
    const BAUD_RATE: u32 = 1200;

    /// A task configured for [`BAUD_RATE`] whose port is one end of an in-memory pipe, run with
    /// [`RtuServerTask::run_port`] as it is once a serial port opens
    struct PipePort {
        task: RtuServerTask<DefaultHandler>,
        port: OpenPort,
        /// the other end of the port
        peer: tokio::io::DuplexStream,
        /// the task's only handle
        handle: ServerHandle,
        retry: UnboundedReceiver<RetryCall>,
    }

    impl PipePort {
        fn new() -> Self {
            let (port, peer) = tokio::io::duplex(64);
            let (strategy, retry) = RecordingRetry::boxed();
            let settings = SerialSettings {
                baud_rate: BAUD_RATE,
                ..SerialSettings::default()
            };
            let (handle, task) = RtuServer::new("unused", settings)
                .retry(strategy)
                .build(handlers());
            Self {
                task,
                port: OpenPort::Phys(PhysLayer::new_duplex(port)),
                peer,
                handle,
                retry,
            }
        }
    }

    /// Spawn [`RtuServerTask::run_port`], which returns the result with the time it returned
    fn spawn_run_port(
        mut task: RtuServerTask<DefaultHandler>,
        port: OpenPort,
    ) -> tokio::task::JoinHandle<(Result<(), Shutdown>, Instant)> {
        tokio::spawn(async move {
            let result = task.run_port(port).await;
            (result, Instant::now())
        })
    }

    /// Read from `peer` until the port is dropped
    async fn read_until_closed(peer: &mut tokio::io::DuplexStream) {
        let mut byte = [0u8; 1];
        assert_eq!(peer.read(&mut byte).await.unwrap(), 0);
    }

    // catches a task that doesn't wait after a disconnect, or waits the failed connect's delay,
    // that doesn't reset its strategy once the port opens, that ends instead of returning to
    // reopen the port, and that writes to the port after the session ends
    #[tokio::test(start_paused = true)]
    async fn when_the_peer_closes_the_port_is_closed_without_more_bytes_after_the_disconnect_delay()
    {
        watchdog(async {
            let PipePort {
                task,
                port,
                mut peer,
                handle: _handle,
                mut retry,
            } = PipePort::new();
            let started = Instant::now();
            // the end of file is an I/O error, which ends an RTU session; bad frames don't
            peer.shutdown().await.unwrap();
            let run = spawn_run_port(task, port);

            assert_eq!(retry.recv().await, Some(RetryCall::Reset));
            assert_eq!(retry.recv().await, Some(RetryCall::AfterDisconnect));
            assert_eq!(started.elapsed(), Duration::ZERO);

            let (result, returned_at) = run.await.unwrap();
            assert_eq!(result, Ok(()));
            assert_eq!(returned_at - started, DELAY);
            assert_eq!(retry.try_recv(), Err(TryRecvError::Disconnected));
            read_until_closed(&mut peer).await;
        })
        .await;
    }

    /// Records what the peer sees of the port when the task asks for a delay after a disconnect
    struct PeerWatcher {
        peer: tokio::io::DuplexStream,
        seen: tokio::sync::mpsc::UnboundedSender<PeerView>,
    }

    impl RetryStrategy for PeerWatcher {
        fn reset(&mut self) {}

        fn after_failed_connect(&mut self) -> Duration {
            DELAY
        }

        fn after_disconnect(&mut self) -> Duration {
            self.seen.send(PeerView::of(&mut self.peer)).unwrap();
            DELAY
        }
    }

    // catches a task that holds the failed port open while it waits to reopen it
    #[tokio::test(start_paused = true)]
    async fn the_port_is_closed_before_the_wait_to_reopen_it() {
        watchdog(async {
            let (port, mut peer) = tokio::io::duplex(64);
            // the end of file ends the session
            peer.shutdown().await.unwrap();
            let (seen, mut views) = tokio::sync::mpsc::unbounded_channel();
            let (_handle, mut task) = RtuServer::new("unused", SerialSettings::default())
                .retry(Box::new(PeerWatcher { peer, seen }))
                .build(handlers());

            let port = OpenPort::Phys(PhysLayer::new_duplex(port));
            assert_eq!(task.run_port(port).await, Ok(()));
            assert_eq!(views.try_recv(), Ok(PeerView::Closed));
        })
        .await;
    }

    // catches a session timed by another baud rate than the port's settings, a wait for a
    // request that doesn't watch the stop, and a stop that ends the session but not the task
    #[tokio::test(start_paused = true)]
    async fn an_open_port_is_served_at_its_baud_rate_until_a_stop_ends_the_wait_for_a_request() {
        watchdog(async {
            for stop in Stop::ALL {
                let PipePort {
                    task,
                    port,
                    mut peer,
                    handle,
                    mut retry,
                } = PipePort::new();
                let run = spawn_run_port(task, port);
                assert_eq!(retry.recv().await, Some(RetryCall::Reset));
                // long after the port opened, so only the request decides the wait
                tokio::time::sleep(Duration::from_millis(100)).await;

                // a read of a holding register, which the default handler refuses
                peer.write_all(&rtu(1, &[0x03, 0x00, 0x10, 0x00, 0x01]))
                    .await
                    .unwrap();
                let sent = Instant::now();
                let mut reply = [0u8; 5];
                peer.read_exact(&mut reply[..1]).await.unwrap();
                let started = Instant::now();
                peer.read_exact(&mut reply[1..]).await.unwrap();
                assert_eq!(reply.to_vec(), rtu(1, &[0x83, 0x01]), "{stop:?}");
                assert_waited(started.duration_since(sent), T3_5_AT_1200);

                // the session waits for a request on a quiet port
                tokio::time::sleep(Duration::from_secs(1)).await;
                let stopped = Instant::now();
                let _handle = stop.apply(handle);

                let (result, returned_at) = run.await.unwrap();
                assert_eq!(result, Err(Shutdown), "{stop:?}");
                assert_eq!(returned_at - stopped, Duration::ZERO, "{stop:?}");
                read_until_closed(&mut peer).await;
                assert_eq!(retry.recv().await, None, "{stop:?}");
            }
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn dropping_every_handle_while_waiting_after_disconnect_shuts_down_at_once() {
        watchdog(async {
            let PipePort {
                task,
                port,
                mut peer,
                handle,
                mut retry,
            } = PipePort::new();
            peer.shutdown().await.unwrap();
            let run = spawn_run_port(task, port);
            assert_eq!(retry.recv().await, Some(RetryCall::Reset));
            assert_eq!(retry.recv().await, Some(RetryCall::AfterDisconnect));
            let waiting_since = Instant::now();

            drop(handle);

            let (result, returned_at) = run.await.unwrap();
            assert_eq!(result, Err(Shutdown));
            assert_eq!(returned_at - waiting_since, Duration::ZERO);
            read_until_closed(&mut peer).await;
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_port_that_cannot_open_is_retried_after_the_failed_connect_delay() {
        watchdog(async {
            let (_handle, task, mut retry) = unopenable_port();
            tokio::spawn(task.run());

            assert_eq!(retry.recv().await, Some(RetryCall::AfterFailedConnect));
            let waiting_since = Instant::now();
            assert_eq!(retry.recv().await, Some(RetryCall::AfterFailedConnect));
            assert_eq!(waiting_since.elapsed(), DELAY);
            // the retry strategy is only reset once the port opens
            assert_eq!(retry.try_recv(), Err(TryRecvError::Empty));
        })
        .await;
    }
}
