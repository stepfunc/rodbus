// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::num::NonZeroUsize;

use tracing::Span;

use crate::common::phys::PhysLayer;
use crate::decode::DecodeLevel;
use crate::serial::SerialSettings;

use crate::client::channel::DEFAULT_MAX_QUEUED_REQUESTS;
use crate::client::task::{ClientFraming, ClientLoop, SessionEnd, StateChange};
use crate::client::{Channel, ClientTask, Listener, NullListener, PortState};
use crate::common::cancellation::ShutdownSignal;
use crate::error::Shutdown;
use crate::retry::{default_retry_strategy, RetryStrategy};

/// A Modbus RTU client on a serial port
///
/// Set the options, then create the client's [`task`](Self::task) and run it:
///
/// ```no_run
/// # use rodbus::client::*;
/// # use rodbus::*;
/// # async fn start() -> Result<(), Shutdown> {
/// let (channel, task) = RtuClient::new("/dev/ttyS0", SerialSettings::default()).task();
/// tokio::spawn(task.run());
/// // the channel is created disabled, and this only asks the client to open the port
/// channel.enable().await?;
/// // dropping every handle of the channel shuts the client down
/// # Ok(())
/// # }
/// ```
///
/// [`Channel::enable`] returns once it is queued for the task, not once the port is open, and a
/// request made before the port is open can fail with
/// [`RequestError::NoConnection`](crate::RequestError::NoConnection). To know when the port is
/// open, set a [`listener`](Self::listener) and wait for [`PortState::Open`].
pub struct RtuClient {
    path: String,
    settings: SerialSettings,
    retry: Box<dyn RetryStrategy>,
    listener: Box<dyn Listener<PortState>>,
    decode: DecodeLevel,
    max_queued_requests: usize,
}

impl RtuClient {
    /// A client on the serial port at `path`, generally `/dev/ttyS0` on Linux and `COM1` on
    /// Windows, opened with `settings`
    pub fn new<P: Into<String>>(path: P, settings: SerialSettings) -> Self {
        Self {
            path: path.into(),
            settings,
            retry: default_retry_strategy(),
            listener: NullListener::create(),
            decode: DecodeLevel::default(),
            max_queued_requests: DEFAULT_MAX_QUEUED_REQUESTS,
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

    /// Set the listener that is told each [`PortState`] of the serial port
    ///
    /// Note: defaults to none
    #[must_use]
    pub fn listener(mut self, listener: Box<dyn Listener<PortState>>) -> Self {
        self.listener = listener;
        self
    }

    /// Set the decode level, which [`Channel::set_decode_level`] changes later
    ///
    /// Note: defaults to [`DecodeLevel::default()`]
    #[must_use]
    pub fn decode_level(mut self, level: DecodeLevel) -> Self {
        self.decode = level;
        self
    }

    /// Set the maximum number of queued requests
    ///
    /// The client sends one request at a time, and a request made while the queue is full waits
    /// for room. Values above what the runtime supports
    /// (`tokio::sync::Semaphore::MAX_PERMITS`) are treated as that maximum.
    ///
    /// Note: defaults to 16
    #[must_use]
    pub fn max_queued_requests(mut self, max: NonZeroUsize) -> Self {
        self.max_queued_requests = max.get();
        self
    }

    /// Create the channel that makes requests, and the client's task
    ///
    /// The channel is created disabled, and the task opens the port once it runs and
    /// [`Channel::enable`] was called. That call doesn't wait for the port: a request made before
    /// the [`listener`](Self::listener) is told [`PortState::Open`] can fail with
    /// [`RequestError::NoConnection`](crate::RequestError::NoConnection). The task stops when
    /// every handle of the [`Channel`] is dropped or [`Channel::shutdown`] is called.
    pub fn task(self) -> (Channel, ClientTask) {
        let span = tracing::info_span!("Modbus-Client-RTU", "port" = ?self.path);
        self.with_span(span)
    }

    /// Create the channel and its task, which runs in `span`
    pub(crate) fn with_span(self, span: Span) -> (Channel, ClientTask) {
        let (channel, task, shutdown) = self.build();
        (channel, ClientTask::serial(task, shutdown, span))
    }

    /// Create a channel, the task that serves it, and the signal by which the channel stops the
    /// task
    fn build(self) -> (Channel, SerialChannelTask, ShutdownSignal) {
        let (tx, rx) = crate::channel::bounded(self.max_queued_requests);
        let (shutdown, signal) = crate::common::cancellation::pair();
        let framing = ClientFraming::Rtu {
            baud_rate: self.settings.baud_rate,
        };
        let task = SerialChannelTask {
            path: self.path,
            serial_settings: self.settings,
            retry: self.retry,
            client_loop: ClientLoop::new(rx, framing, self.decode),
            listener: self.listener,
        };
        (Channel { tx, shutdown }, task, signal)
    }
}

impl std::fmt::Debug for RtuClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RtuClient")
            .field("path", &self.path)
            .field("settings", &self.settings)
            .field("decode_level", &self.decode)
            .field("max_queued_requests", &self.max_queued_requests)
            .finish_non_exhaustive()
    }
}

pub(crate) struct SerialChannelTask {
    path: String,
    serial_settings: SerialSettings,
    retry: Box<dyn RetryStrategy>,
    client_loop: ClientLoop,
    listener: Box<dyn Listener<PortState>>,
}

impl SerialChannelTask {
    /// Run until every handle is dropped or shutdown is requested, then fail everything still
    /// queued and report the terminal state
    pub(crate) async fn run_until_shutdown(mut self, shutdown: ShutdownSignal) {
        shutdown.run_until_cancelled(self.run()).await;
        self.shutdown().await;
    }

    /// Run until every handle is dropped. Cancellation is applied by the caller.
    async fn run(&mut self) -> Shutdown {
        self.listener.update(PortState::Disabled).get().await;
        loop {
            // wait for the channel to be enabled
            if let Err(Shutdown) = self.client_loop.wait_for_enabled().await {
                return Shutdown;
            }

            match self.try_open_and_run().await {
                Ok(()) => {}
                Err(StateChange::Disable) => {
                    self.listener.update(PortState::Disabled).get().await;
                }
                Err(StateChange::Shutdown) => return Shutdown,
            }
        }
    }

    /// Fail everything still queued and report the terminal state. Called after `run` completes or
    /// is cancelled.
    async fn shutdown(&mut self) {
        self.client_loop.shutdown().await;
        self.listener.update(PortState::Shutdown).get().await;
    }

    /// Open the port and run a session, then wait out any retry delay. `Ok` means open it again;
    /// `Err` is what stopped the channel meanwhile.
    async fn try_open_and_run(&mut self) -> Result<(), StateChange> {
        match crate::serial::open(self.path.as_str(), self.serial_settings) {
            Err(err) => {
                let delay = self.retry.after_failed_connect();
                self.listener.update(PortState::Wait(delay)).get().await;
                tracing::warn!("{} - waiting {} ms to re-open port", err, delay.as_millis());
                self.client_loop.fail_requests_for(delay).await
            }
            Ok(port) => self.run_port(PhysLayer::new_serial(port)).await,
        }
    }

    /// Run a session on a port that just opened, and wait before reopening it if the session
    /// failed
    async fn run_port(&mut self, mut phys: PhysLayer) -> Result<(), StateChange> {
        self.retry.reset();
        self.listener.update(PortState::Open).get().await;
        tracing::info!("serial port open");

        match self.client_loop.run(&mut phys).await {
            SessionEnd::Stopped(change) => Err(change),
            SessionEnd::Failed(_) => {
                drop(phys);
                let delay = self.retry.after_disconnect();
                self.listener.update(PortState::Wait(delay)).get().await;
                tracing::warn!("waiting {} ms to re-open port", delay.as_millis());
                self.client_loop.fail_requests_for(delay).await
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod test_util {
    use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

    use crate::common::test_support::decode_every_layer;
    use crate::maybe_async::MaybeAsync;
    use crate::serial::test_util::{RecordingRetry, RetryCall, OTHER_SETTINGS};

    use super::*;

    /// The path of the clients that tests build without opening it
    pub(crate) const PATH: &str = "/dev/ttyUSB7";

    /// Records each state of a port
    pub(crate) struct StateRecorder {
        pub(crate) states: UnboundedSender<PortState>,
    }

    impl Listener<PortState> for StateRecorder {
        fn update(&mut self, state: PortState) -> MaybeAsync<()> {
            self.states.send(state).ok();
            MaybeAsync::ready(())
        }
    }

    /// What a retry strategy and a listener of [`recorders`] record
    pub(crate) struct Recorded {
        retry: UnboundedReceiver<RetryCall>,
        states: UnboundedReceiver<PortState>,
    }

    /// A retry strategy and a listener, and what they record
    pub(crate) fn recorders() -> (
        Box<dyn RetryStrategy>,
        Box<dyn Listener<PortState>>,
        Recorded,
    ) {
        let (strategy, retry) = RecordingRetry::boxed();
        let (states_tx, states) = tokio::sync::mpsc::unbounded_channel();
        let listener = Box::new(StateRecorder { states: states_tx });
        (strategy, listener, Recorded { retry, states })
    }

    /// Check that `client`, a client on [`PATH`] with [`OTHER_SETTINGS`], builds a task that decodes
    /// every layer, with a queue of `queued` requests and the [`recorders`] of `recorded`
    pub(crate) async fn assert_built_with(
        client: RtuClient,
        mut recorded: Recorded,
        queued: usize,
    ) {
        let (channel, mut task, _signal) = client.build();
        assert_eq!(task.path, PATH);
        assert_eq!(task.serial_settings, OTHER_SETTINGS);
        assert_eq!(channel.tx.max_capacity(), queued);
        assert_eq!(task.client_loop.decode, decode_every_layer());
        task.retry.reset();
        assert_eq!(recorded.retry.try_recv(), Ok(RetryCall::Reset));
        task.listener.update(PortState::Open).get().await;
        assert_eq!(recorded.states.try_recv(), Ok(PortState::Open));
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::mpsc::error::TryRecvError;
    use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
    use tokio::time::Instant;

    use crate::client::RequestParam;
    use crate::common::test_support::{assert_default_retry, decode_every_layer, watchdog};
    use crate::maybe_async::MaybeAsync;
    use crate::{AddressRange, Indexed, RequestError, UnitId};

    use super::*;
    use crate::serial::test_util::{
        assert_waited, rtu, PeerView, RecordingRetry, RetryCall, DELAY, OTHER_SETTINGS, UNOPENABLE,
    };

    use super::test_util::StateRecorder;

    /// A response timeout long enough that a request failing before it elapses wasn't timed out
    const NEVER: Duration = Duration::from_secs(3600);

    /// A running channel whose port can't be opened
    struct UnopenablePort {
        channel: Channel,
        states: UnboundedReceiver<PortState>,
        retry: UnboundedReceiver<RetryCall>,
        task: tokio::task::JoinHandle<()>,
    }

    /// Spawn a channel on [`UNOPENABLE`], enable it, and return once it has failed to open the port
    /// and started waiting to retry
    async fn enabled_unopenable_port() -> UnopenablePort {
        let (states_tx, states) = tokio::sync::mpsc::unbounded_channel();
        let (strategy, retry) = RecordingRetry::boxed();
        let (channel, task) = RtuClient::new(UNOPENABLE, SerialSettings::default())
            .retry(strategy)
            .listener(Box::new(StateRecorder { states: states_tx }))
            .task();
        let task = tokio::spawn(task.run());
        let mut port = UnopenablePort {
            channel,
            states,
            retry,
            task,
        };

        assert_eq!(port.states.recv().await, Some(PortState::Disabled));
        port.channel.enable().await.unwrap();
        assert_eq!(port.states.recv().await, Some(PortState::Wait(DELAY)));
        assert_eq!(port.retry.recv().await, Some(RetryCall::AfterFailedConnect));
        port
    }

    // catches another default queue capacity, decode level or retry strategy, or one already
    // advanced
    #[test]
    fn a_client_built_with_no_options_has_the_documented_defaults() {
        let (channel, task, _signal) = RtuClient::new("unused", SerialSettings::default()).build();

        assert_eq!(channel.tx.max_capacity(), 16);
        assert_eq!(task.client_loop.decode, DecodeLevel::default());
        assert_default_retry(task.retry);
    }

    // catches a client that drops or replaces the path, the settings or an option, and a setter that
    // resets any other option: each of two setters is called after the other in one of the orders
    #[tokio::test]
    async fn the_task_has_every_option_in_whatever_order_they_are_set() {
        const QUEUED: NonZeroUsize = NonZeroUsize::new(3).unwrap();
        for reversed in [false, true] {
            let (retry, listener, recorded) = test_util::recorders();
            let client = RtuClient::new(test_util::PATH, OTHER_SETTINGS);
            let client = if reversed {
                client
                    .max_queued_requests(QUEUED)
                    .decode_level(decode_every_layer())
                    .listener(listener)
                    .retry(retry)
            } else {
                client
                    .retry(retry)
                    .listener(listener)
                    .decode_level(decode_every_layer())
                    .max_queued_requests(QUEUED)
            };
            test_util::assert_built_with(client, recorded, QUEUED.get()).await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_port_that_cannot_open_is_retried_after_the_failed_connect_delay() {
        watchdog(async {
            let mut port = enabled_unopenable_port().await;
            let waiting_since = Instant::now();

            assert_eq!(port.states.recv().await, Some(PortState::Wait(DELAY)));
            assert_eq!(waiting_since.elapsed(), DELAY);
            assert_eq!(port.retry.recv().await, Some(RetryCall::AfterFailedConnect));
            // the retry strategy is only reset once the port opens
            assert_eq!(port.retry.try_recv(), Err(TryRecvError::Empty));
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_while_waiting_to_reopen_the_port_fails_at_once_with_no_connection() {
        watchdog(async {
            let port = enabled_unopenable_port().await;
            let waiting_since = Instant::now();

            let request = port.channel.read_coils(
                RequestParam::new(UnitId::new(1), NEVER),
                AddressRange::try_from(0, 1).unwrap(),
            );
            // bounded by the retry delay, so a request left queued fails here rather than hanging
            let result = tokio::time::timeout(DELAY, request).await;

            assert_eq!(result, Ok(Err(RequestError::NoConnection)));
            assert_eq!(waiting_since.elapsed(), Duration::ZERO);
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn disabling_while_waiting_to_reopen_the_port_reports_disabled_at_once_and_stops_retrying(
    ) {
        watchdog(async {
            let mut port = enabled_unopenable_port().await;
            let waiting_since = Instant::now();

            port.channel.disable().await.unwrap();

            assert_eq!(port.states.recv().await, Some(PortState::Disabled));
            assert_eq!(waiting_since.elapsed(), Duration::ZERO);

            // well past the retry delay, the port still isn't reopened
            tokio::time::sleep(10 * DELAY).await;
            assert_eq!(port.states.try_recv(), Err(TryRecvError::Empty));
            assert_eq!(port.retry.try_recv(), Err(TryRecvError::Empty));
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn dropping_every_handle_while_waiting_to_reopen_the_port_ends_the_task_at_once() {
        watchdog(async {
            let UnopenablePort {
                channel,
                mut states,
                mut retry,
                task,
            } = enabled_unopenable_port().await;
            let waiting_since = Instant::now();

            drop(channel);

            // the task reports its end rather than trying the port again
            assert_eq!(states.recv().await, Some(PortState::Shutdown));
            task.await.unwrap();
            assert_eq!(waiting_since.elapsed(), Duration::ZERO);
            // the listener and the strategy went with the task, so nothing followed
            assert_eq!(states.recv().await, None);
            assert_eq!(retry.recv().await, None);
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn dropping_every_handle_while_disabled_ends_the_task_without_opening_the_port() {
        watchdog(async {
            let UnopenablePort {
                channel,
                mut states,
                mut retry,
                task,
            } = enabled_unopenable_port().await;
            channel.disable().await.unwrap();
            assert_eq!(states.recv().await, Some(PortState::Disabled));
            let disabled_at = Instant::now();

            drop(channel);

            assert_eq!(states.recv().await, Some(PortState::Shutdown));
            task.await.unwrap();
            assert_eq!(disabled_at.elapsed(), Duration::ZERO);
            // the listener and the strategy went with the task, so nothing followed
            assert_eq!(states.recv().await, None);
            assert_eq!(retry.recv().await, None);
        })
        .await;
    }

    // catches a session timed for another baud rate than the port's settings, in the gap before a
    // request or in the silence that ends a partial frame: that one is t3.5, 128 ms at 300 baud and
    // 64 ms at 600, but never less than 50 ms
    #[tokio::test(start_paused = true)]
    async fn an_open_port_is_written_and_read_at_the_baud_rate_of_its_settings() {
        const BAUD_RATE: u32 = 600;
        // t3.5 at that rate, in whole nanoseconds
        const T3_5: Duration = Duration::from_nanos(64_166_665);
        watchdog(async {
            let settings = SerialSettings {
                baud_rate: BAUD_RATE,
                ..SerialSettings::default()
            };
            let (channel, mut task, _signal) = RtuClient::new("unused", settings).build();
            let (port, mut peer) = tokio::io::duplex(64);
            tokio::spawn(async move {
                let port = PhysLayer::new_duplex(port);
                task.run_port(port).await
            });
            let opened = Instant::now();

            let (result, ()) = tokio::join!(
                channel.read_holding_registers(
                    RequestParam::new(UnitId::new(1), Duration::from_secs(1)),
                    AddressRange::try_from(0x10, 1).unwrap(),
                ),
                async {
                    peer.read_exact(&mut [0; 8]).await.unwrap();
                    assert_waited(opened.elapsed(), T3_5);
                    // a response that never completes, dropped before the next bytes
                    peer.write_all(&[1, 0x03, 0xFB]).await.unwrap();
                    tokio::time::sleep(Duration::from_millis(70)).await;
                    // a response whose two parts are read as one
                    let response = rtu(1, &[0x03, 0x02, 0x12, 0x34]);
                    peer.write_all(&response[..3]).await.unwrap();
                    tokio::time::sleep(Duration::from_millis(57)).await;
                    peer.write_all(&response[3..]).await.unwrap();
                }
            );
            assert_eq!(result, Ok(vec![Indexed::new(0x10, 0x1234)]));
        })
        .await;
    }

    struct BlockingDisabledListener {
        states: UnboundedSender<PortState>,
    }

    impl Listener<PortState> for BlockingDisabledListener {
        fn update(&mut self, state: PortState) -> MaybeAsync<()> {
            self.states.send(state).unwrap();
            match state {
                PortState::Disabled => MaybeAsync::asynchronous(std::future::pending()),
                _ => MaybeAsync::ready(()),
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_interrupts_a_pending_listener_notification() {
        watchdog(async {
            let (states, mut state_rx) = tokio::sync::mpsc::unbounded_channel();
            let (channel, task) = RtuClient::new("unused", SerialSettings::default())
                .listener(Box::new(BlockingDisabledListener { states }))
                .task();
            let task = tokio::spawn(task.run());

            assert_eq!(state_rx.recv().await, Some(PortState::Disabled));
            channel.shutdown();

            task.await.unwrap();
            assert_eq!(state_rx.recv().await, Some(PortState::Shutdown));
        })
        .await;
    }

    /// Holds the task in its first `Disabled` notification, and in its `Shutdown` notification
    /// until released
    struct HoldingListener {
        states: UnboundedSender<PortState>,
        release: Option<tokio::sync::oneshot::Receiver<()>>,
    }

    impl Listener<PortState> for HoldingListener {
        fn update(&mut self, state: PortState) -> MaybeAsync<()> {
            self.states.send(state).ok();
            match state {
                PortState::Disabled => MaybeAsync::asynchronous(std::future::pending()),
                PortState::Shutdown => {
                    let release = self.release.take();
                    MaybeAsync::asynchronous(async move {
                        if let Some(release) = release {
                            release.await.ok();
                        }
                    })
                }
                _ => MaybeAsync::ready(()),
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_fails_queued_requests_before_reporting_shutdown_completes() {
        watchdog(async {
            let (states_tx, mut states) = tokio::sync::mpsc::unbounded_channel();
            let (release_tx, release_rx) = tokio::sync::oneshot::channel();
            let (channel, task) = RtuClient::new(UNOPENABLE, SerialSettings::default())
                .listener(Box::new(HoldingListener {
                    states: states_tx,
                    release: Some(release_rx),
                }))
                .task();
            let task = tokio::spawn(task.run());
            // the task is held in its first notification, so requests stay queued
            assert_eq!(states.recv().await, Some(PortState::Disabled));

            let mut queued: Vec<_> = (0..4)
                .map(|_| {
                    tokio_test::task::spawn(channel.read_coils(
                        RequestParam::new(UnitId::new(1), NEVER),
                        AddressRange::try_from(0, 1).unwrap(),
                    ))
                })
                .collect();
            for request in &mut queued {
                // the first poll puts the request in the queue, and it then waits for an answer
                assert!(request.poll().is_pending());
            }

            let shutdown_at = Instant::now();
            channel.shutdown();

            assert_eq!(states.recv().await, Some(PortState::Shutdown));
            // requests fail before the terminal notification is allowed to complete
            for request in queued {
                assert_eq!(request.await, Err(RequestError::Shutdown));
            }
            assert!(!task.is_finished());
            release_tx.send(()).unwrap();

            task.await.unwrap();
            // no request timed out: shutdown failed them all
            assert_eq!(shutdown_at.elapsed(), Duration::ZERO);
            // the listener went with the task, so `Shutdown` was the last state
            assert_eq!(states.recv().await, None);

            // the handle outlives the task it ended
            assert_eq!(channel.enable().await, Err(Shutdown));
        })
        .await;
    }

    /// Records each state with what the peer sees of the port at the moment it's reported
    struct PortWatcher {
        states: UnboundedSender<(PortState, PeerView)>,
        peer: tokio::io::DuplexStream,
    }

    impl Listener<PortState> for PortWatcher {
        fn update(&mut self, state: PortState) -> MaybeAsync<()> {
            self.states.send((state, PeerView::of(&mut self.peer))).ok();
            MaybeAsync::ready(())
        }
    }

    /// A task whose port is one end of an in-memory pipe, run with
    /// [`SerialChannelTask::run_port`] as it is once a serial port opens
    struct PipePort {
        task: SerialChannelTask,
        port: PhysLayer,
        states: UnboundedReceiver<(PortState, PeerView)>,
        retry: UnboundedReceiver<RetryCall>,
    }

    impl PipePort {
        /// A port whose peer, watched by the listener, first closes its end if `peer_closes`,
        /// and the only handle of its channel
        async fn new(peer_closes: bool) -> (Self, Channel) {
            let (port, mut peer) = tokio::io::duplex(64);
            if peer_closes {
                tokio::io::AsyncWriteExt::shutdown(&mut peer).await.unwrap();
            }
            let (states_tx, states) = tokio::sync::mpsc::unbounded_channel();
            let (strategy, retry) = RecordingRetry::boxed();
            let (channel, task, _signal) = RtuClient::new("unused", SerialSettings::default())
                .retry(strategy)
                .listener(Box::new(PortWatcher {
                    states: states_tx,
                    peer,
                }))
                .build();
            let port = Self {
                task,
                port: PhysLayer::new_duplex(port),
                states,
                retry,
            };
            (port, channel)
        }

        /// Run the port until `run_port` returns, and return the result with how long it took
        async fn run(self) -> (Result<(), StateChange>, Duration, Recorded) {
            let Self {
                mut task,
                port,
                states,
                retry,
            } = self;
            let started = Instant::now();
            let result = task.run_port(port).await;
            let elapsed = started.elapsed();
            (
                result,
                elapsed,
                Recorded {
                    states: drain(states),
                    retry: drain(retry),
                },
            )
        }
    }

    /// Everything the task reported to its listener and retry strategy
    #[derive(Debug, PartialEq)]
    struct Recorded {
        states: Vec<(PortState, PeerView)>,
        retry: Vec<RetryCall>,
    }

    fn drain<T>(mut rx: UnboundedReceiver<T>) -> Vec<T> {
        let mut items = Vec::new();
        while let Ok(item) = rx.try_recv() {
            items.push(item);
        }
        items
    }

    #[tokio::test(start_paused = true)]
    async fn when_the_peer_closes_the_port_is_dropped_before_waiting_after_disconnect() {
        watchdog(async {
            let (port, _channel) = PipePort::new(true).await;

            // the end of file is an I/O error, which ends an RTU session; bad frames don't
            let (result, elapsed, recorded) = port.run().await;

            assert_eq!(result, Ok(()));
            assert_eq!(elapsed, DELAY);
            assert_eq!(
                recorded,
                Recorded {
                    states: vec![
                        (PortState::Open, PeerView::Open),
                        (PortState::Wait(DELAY), PeerView::Closed),
                    ],
                    retry: vec![RetryCall::Reset, RetryCall::AfterDisconnect],
                }
            );
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn disabling_an_open_port_returns_at_once_without_waiting_to_reopen_it() {
        watchdog(async {
            let (port, channel) = PipePort::new(false).await;
            channel.enable().await.unwrap();
            channel.disable().await.unwrap();

            let (result, elapsed, recorded) = port.run().await;

            assert_eq!(result, Err(StateChange::Disable));
            assert_eq!(elapsed, Duration::ZERO);
            assert_eq!(
                recorded,
                Recorded {
                    states: vec![(PortState::Open, PeerView::Open)],
                    retry: vec![RetryCall::Reset],
                }
            );
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn dropping_every_handle_while_the_port_is_open_shuts_down_at_once() {
        watchdog(async {
            let (port, channel) = PipePort::new(false).await;
            drop(channel);

            let (result, elapsed, recorded) = port.run().await;

            assert_eq!(result, Err(StateChange::Shutdown));
            assert_eq!(elapsed, Duration::ZERO);
            assert_eq!(
                recorded,
                Recorded {
                    states: vec![(PortState::Open, PeerView::Open)],
                    retry: vec![RetryCall::Reset],
                }
            );
        })
        .await;
    }
}
