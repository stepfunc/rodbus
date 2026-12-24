// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::num::NonZeroUsize;
use std::time::Duration;

use rodbus_core::decode::DecodeLevel;

use crate::common::phys::PhysLayer;
use crate::serial::SerialSettings;

use crate::client::channel::DEFAULT_MAX_QUEUED_REQUESTS;
use crate::client::connection::{ChannelTask, Connection};
use crate::client::queue::bounded;
use crate::client::task::{ClientFraming, ClientLoop};
use crate::client::{Channel, ClientState, ClientTask, Listener, NullListener, PortState};
use crate::retry::{default_retry_strategy, RetryStrategy};

/// A Modbus RTU client on a serial port
///
/// Set the options, then create the client's [`task`](Self::task) and run it:
///
/// ```no_run
/// # use rodbus::client::*;
/// # use rodbus::*;
/// # async fn start() {
/// let (channel, task) = RtuClient::new("/dev/ttyS0", SerialSettings::default()).task();
/// tokio::spawn(task.run());
/// // the channel is created disabled, and this only asks the client to open the port
/// channel.enable();
/// // dropping every handle of the channel shuts the client down
/// # }
/// ```
///
/// [`Channel::enable`] returns at once, not once the port is open, and a request made before the
/// port is open can fail with
/// [`RequestErrorKind::NoConnection`](crate::RequestErrorKind::NoConnection). To know when the port
/// is open, set a [`listener`](Self::listener) and wait for [`PortState::Open`].
pub struct RtuClient {
    path: String,
    settings: SerialSettings,
    retry: Box<dyn RetryStrategy>,
    listener: Box<dyn Listener<PortState>>,
    decode: DecodeLevel,
    max_queued_requests: NonZeroUsize,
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
        self.max_queued_requests = max;
        self
    }

    /// Create the channel that makes requests, and the client's task
    ///
    /// The channel is created disabled, and the task opens the port once it runs and
    /// [`Channel::enable`] was called. That call doesn't wait for the port: a request made before
    /// the [`listener`](Self::listener) is told [`PortState::Open`] can fail with
    /// [`RequestErrorKind::NoConnection`](crate::RequestErrorKind::NoConnection). The task stops
    /// when every handle of the [`Channel`] is dropped or [`Channel::shutdown`] is called.
    pub fn task(self) -> (Channel, ClientTask) {
        let span = tracing::info_span!("Modbus-Client-RTU", "port" = ?self.path);
        let (channel, task) = self.build();
        (channel, ClientTask::serial(task, span))
    }

    /// Create a channel and the task that serves it
    fn build(self) -> (Channel, SerialChannelTask) {
        let (tx, rx) = bounded(self.max_queued_requests, self.decode);
        let framing = ClientFraming::Rtu {
            baud_rate: self.settings.baud_rate,
        };
        let task = ChannelTask {
            connection: SerialPort {
                path: self.path,
                settings: self.settings,
            },
            retry: self.retry,
            client_loop: ClientLoop::new(rx, framing),
            listener: self.listener,
        };
        (Channel { tx }, task)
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

/// The task of an RTU client
pub(crate) type SerialChannelTask = ChannelTask<SerialPort>;

/// The serial port an RTU client opens
pub(crate) struct SerialPort {
    path: String,
    settings: SerialSettings,
}

impl Connection for SerialPort {
    type State = PortState;

    async fn open(&mut self) -> std::io::Result<PhysLayer> {
        let port = crate::serial::open(self.path.as_str(), self.settings)?;
        tracing::info!("serial port open");
        Ok(PhysLayer::new_serial(port))
    }

    /// A port has no state for an attempt to open it, which never waits, and one for both waits
    fn state(state: ClientState) -> Option<PortState> {
        match state {
            ClientState::Disabled => Some(PortState::Disabled),
            ClientState::Connecting => None,
            ClientState::Connected => Some(PortState::Open),
            ClientState::WaitAfterFailedConnect(delay)
            | ClientState::WaitAfterDisconnect(delay) => Some(PortState::Wait(delay)),
            ClientState::Shutdown => Some(PortState::Shutdown),
        }
    }

    fn log_open_failed(&self, err: &std::io::Error, delay: Duration) {
        tracing::warn!("{err} - waiting {} ms to re-open port", delay.as_millis());
    }

    fn log_reopen(&self, delay: Duration) {
        tracing::warn!("waiting {} ms to re-open port", delay.as_millis());
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::mpsc::error::TryRecvError;
    use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
    use tokio::time::Instant;

    use rodbus_core::app::RequestErrorKind;

    use crate::client::RequestParam;
    use crate::common::test_support::{assert_default_retry, decode_every_layer, rtu, watchdog};
    use crate::maybe_async::MaybeAsync;
    use crate::{AddressRange, Indexed, Period, UnitId};

    use super::*;
    use crate::serial::test_util::{
        assert_waited, other_settings, PeerView, RecordingRetry, RetryCall, DELAY, UNOPENABLE,
    };

    /// A response timeout long enough that a request failing before it elapses wasn't timed out
    const NEVER: Duration = Duration::from_secs(3600);

    /// Records each state of a port
    struct StateRecorder {
        states: UnboundedSender<PortState>,
    }

    impl Listener<PortState> for StateRecorder {
        fn update(&mut self, state: PortState) -> MaybeAsync<()> {
            self.states.send(state).ok();
            MaybeAsync::ready(())
        }
    }

    /// A running channel whose port can't be opened
    struct UnopenablePort {
        channel: Channel,
        states: UnboundedReceiver<PortState>,
        retry: UnboundedReceiver<RetryCall>,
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
        tokio::spawn(task.run());
        let mut port = UnopenablePort {
            channel,
            states,
            retry,
        };

        assert_eq!(port.states.recv().await, Some(PortState::Disabled));
        port.channel.enable();
        assert_eq!(port.states.recv().await, Some(PortState::Wait(DELAY)));
        assert_eq!(port.retry.recv().await, Some(RetryCall::AfterFailedConnect));
        port
    }

    // catches another default queue capacity, decode level or retry strategy, or one already
    // advanced
    #[test]
    fn a_client_built_with_no_options_has_the_documented_defaults() {
        let (_channel, task) = RtuClient::new("unused", SerialSettings::default()).build();

        assert_eq!(task.client_loop.max_queued_requests(), 16);
        assert_eq!(task.client_loop.decode_level(), DecodeLevel::default());
        assert_default_retry(task.retry);
    }

    // catches a client that drops or replaces the path, the settings or an option, and a setter that
    // resets any other option: each of two setters is called after the other in one of the orders
    #[tokio::test]
    async fn the_task_has_every_option_in_whatever_order_they_are_set() {
        const PATH: &str = "/dev/ttyUSB7";
        const QUEUED: NonZeroUsize = NonZeroUsize::new(3).unwrap();
        for reversed in [false, true] {
            let (retry, mut retry_calls) = RecordingRetry::boxed();
            let (states_tx, mut states) = tokio::sync::mpsc::unbounded_channel();
            let listener = Box::new(StateRecorder { states: states_tx });
            let client = RtuClient::new(PATH, other_settings());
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

            let (_channel, mut task) = client.build();
            assert_eq!(task.connection.path, PATH);
            assert_eq!(task.connection.settings, other_settings());
            assert_eq!(task.client_loop.max_queued_requests(), QUEUED.get());
            assert_eq!(task.client_loop.decode_level(), decode_every_layer());
            task.retry.reset();
            assert_eq!(retry_calls.try_recv(), Ok(RetryCall::Reset));
            task.listener.update(PortState::Open).get().await;
            assert_eq!(states.try_recv(), Ok(PortState::Open));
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
                RequestParam::new(UnitId::new(1), Period::saturating(NEVER)),
                AddressRange::try_new(0, 1).unwrap(),
            );
            // bounded by the retry delay, so a request left queued fails here rather than hanging
            let result = tokio::time::timeout(DELAY, request).await;

            assert_eq!(
                result.unwrap().map_err(|err| err.kind()),
                Err(RequestErrorKind::NoConnection)
            );
            assert_eq!(waiting_since.elapsed(), Duration::ZERO);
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
            let settings = SerialSettings::default().baud_rate(BAUD_RATE);
            let (channel, mut task) = RtuClient::new("unused", settings).build();
            channel.enable();
            task.client_loop.wait_for_enabled().await.unwrap();
            let (port, mut peer) = tokio::io::duplex(64);
            tokio::spawn(async move { task.client_loop.run(PhysLayer::new_duplex(port)).await });
            let opened = Instant::now();

            let (result, ()) = tokio::join!(
                channel.read_holding_registers(
                    RequestParam::new(UnitId::new(1), Period::from_secs(1)),
                    AddressRange::try_new(0x10, 1).unwrap(),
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

    /// A port that opens once, as one end of an in-memory pipe
    struct PipePort(Option<PhysLayer>);

    impl Connection for PipePort {
        type State = PortState;

        async fn open(&mut self) -> std::io::Result<PhysLayer> {
            self.0
                .take()
                .ok_or_else(|| std::io::ErrorKind::NotFound.into())
        }

        fn state(state: ClientState) -> Option<PortState> {
            SerialPort::state(state)
        }

        fn log_open_failed(&self, _err: &std::io::Error, _delay: Duration) {}

        fn log_reopen(&self, _delay: Duration) {}
    }

    /// A running channel whose [`PipePort`] opened, and the only handle of it
    struct OpenPort {
        channel: Channel,
        states: UnboundedReceiver<(PortState, PeerView)>,
        retry: UnboundedReceiver<RetryCall>,
        task: tokio::task::JoinHandle<()>,
    }

    impl OpenPort {
        /// Open a port whose peer, watched by the listener, first closes its end if `peer_closes`
        async fn new(peer_closes: bool) -> Self {
            let (port, mut peer) = tokio::io::duplex(64);
            if peer_closes {
                tokio::io::AsyncWriteExt::shutdown(&mut peer).await.unwrap();
            }
            let (states_tx, states) = tokio::sync::mpsc::unbounded_channel();
            let (strategy, retry) = RecordingRetry::boxed();
            let (channel, task) = RtuClient::new(UNOPENABLE, SerialSettings::default())
                .retry(strategy)
                .listener(Box::new(PortWatcher {
                    states: states_tx,
                    peer,
                }))
                .build();
            channel.enable();
            let mut task = ChannelTask {
                connection: PipePort(Some(PhysLayer::new_duplex(port))),
                retry: task.retry,
                client_loop: task.client_loop,
                listener: task.listener,
            };
            let task = tokio::spawn(async move { task.run().await });
            let mut port = Self {
                channel,
                states,
                retry,
                task,
            };
            for state in [PortState::Disabled, PortState::Open] {
                assert_eq!(port.states.recv().await, Some((state, PeerView::Open)));
            }
            assert_eq!(port.retry.recv().await, Some(RetryCall::Reset));
            port
        }
    }

    // catches a port still open when the listener hears it failed, or while the task waits, and a
    // wait of another length
    #[tokio::test(start_paused = true)]
    async fn when_the_peer_closes_the_port_is_dropped_before_waiting_after_disconnect() {
        watchdog(async {
            // the end of file is an I/O error, which ends an RTU session; bad frames don't
            let opened_at = Instant::now();
            let mut port = OpenPort::new(true).await;
            let waiting = Some((PortState::Wait(DELAY), PeerView::Closed));
            assert_eq!(port.states.recv().await, waiting);
            assert_eq!(opened_at.elapsed(), Duration::ZERO);
            assert_eq!(port.retry.recv().await, Some(RetryCall::AfterDisconnect));

            // the port can't be opened again
            let waiting_since = Instant::now();
            assert_eq!(port.states.recv().await, waiting);
            assert_eq!(waiting_since.elapsed(), DELAY);
            assert_eq!(port.retry.recv().await, Some(RetryCall::AfterFailedConnect));

            drop(port.channel);
            let shutdown = Some((PortState::Shutdown, PeerView::Closed));
            assert_eq!(port.states.recv().await, shutdown);
            port.task.await.unwrap();
        })
        .await;
    }
}
