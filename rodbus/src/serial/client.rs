// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use tracing::Instrument;

use crate::decode::DecodeLevel;
use crate::serial::OpenPort;
use crate::serial::SerialSettings;

use crate::client::message::Command;
use crate::client::task::{ClientFraming, ClientLoop, SessionEnd, StateChange};
use crate::client::{Channel, ClientTask, Listener, PortState, RetryStrategy};
use crate::common::cancellation::ShutdownSignal;
use crate::error::Shutdown;

/// Create a channel and the task that serves it, opening the serial port at `path`, and spawn the
/// task in a span naming the port
pub(crate) fn spawn_rtu_channel(
    path: &str,
    serial_settings: SerialSettings,
    max_queued_requests: usize,
    retry: Box<dyn RetryStrategy>,
    decode: DecodeLevel,
    listener: Box<dyn Listener<PortState>>,
) -> Channel {
    let (handle, task) = create_rtu_channel(
        path,
        serial_settings,
        max_queued_requests,
        retry,
        decode,
        listener,
    );
    tokio::spawn(
        task.run()
            .instrument(tracing::info_span!("Modbus-Client-RTU", "port" = ?path)),
    );
    handle
}

/// Create a channel and the task that serves it, opening the serial port at `path`
pub(crate) fn create_rtu_channel(
    path: &str,
    serial_settings: SerialSettings,
    max_queued_requests: usize,
    retry: Box<dyn RetryStrategy>,
    decode: DecodeLevel,
    listener: Box<dyn Listener<PortState>>,
) -> (Channel, ClientTask) {
    let (tx, rx) = crate::channel::bounded(max_queued_requests);
    let (shutdown, signal) = crate::common::cancellation::pair();
    let task = SerialChannelTask::new(path, serial_settings, rx, retry, decode, listener);
    (Channel { tx, shutdown }, ClientTask::serial(task, signal))
}

pub(crate) struct SerialChannelTask {
    path: String,
    serial_settings: SerialSettings,
    retry: Box<dyn RetryStrategy>,
    client_loop: ClientLoop,
    listener: Box<dyn Listener<PortState>>,
}

impl SerialChannelTask {
    pub(crate) fn new(
        path: &str,
        serial_settings: SerialSettings,
        rx: crate::channel::Receiver<Command>,
        retry: Box<dyn RetryStrategy>,
        decode: DecodeLevel,
        listener: Box<dyn Listener<PortState>>,
    ) -> Self {
        Self {
            path: path.to_string(),
            serial_settings,
            retry,
            client_loop: ClientLoop::new(
                rx,
                ClientFraming::Rtu {
                    baud_rate: serial_settings.baud_rate,
                },
                decode,
            ),
            listener,
        }
    }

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
            Ok(port) => self.run_port(port).await,
        }
    }

    /// Run a session on a port that just opened, and wait before reopening it if the session
    /// failed
    async fn run_port(&mut self, port: OpenPort) -> Result<(), StateChange> {
        self.retry.reset();
        self.listener.update(PortState::Open).get().await;
        tracing::info!("serial port open");
        let mut phys = port.into_phys();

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
mod tests {
    use std::time::Duration;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::mpsc::error::TryRecvError;
    use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
    use tokio::time::Instant;

    use crate::client::{Channel, NullListener, RequestParam};
    use crate::common::phys::PhysLayer;
    use crate::common::test_support::watchdog;
    use crate::maybe_async::MaybeAsync;
    use crate::retry::default_retry_strategy;
    use crate::{AddressRange, Indexed, RequestError, UnitId};

    use crate::client::message::Setting;

    use super::*;
    use crate::serial::test_util::{
        assert_waited, rtu, RecordingRetry, RetryCall, DELAY, UNOPENABLE,
    };

    /// A response timeout long enough that a request failing before it elapses wasn't timed out
    const NEVER: Duration = Duration::from_secs(3600);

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
        task: tokio::task::JoinHandle<()>,
    }

    /// Spawn a channel on [`UNOPENABLE`], enable it, and return once it has failed to open the port
    /// and started waiting to retry
    async fn enabled_unopenable_port() -> UnopenablePort {
        let (states_tx, states) = tokio::sync::mpsc::unbounded_channel();
        let (strategy, retry) = RecordingRetry::boxed();
        let (channel, task) = create_rtu_channel(
            UNOPENABLE,
            SerialSettings::default(),
            16,
            strategy,
            DecodeLevel::nothing(),
            Box::new(StateRecorder { states: states_tx }),
        );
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
            let (tx, rx) = crate::channel::bounded(1);
            let channel = Channel {
                tx,
                shutdown: crate::common::cancellation::pair().0,
            };
            let mut task = SerialChannelTask::new(
                "unused",
                SerialSettings {
                    baud_rate: BAUD_RATE,
                    ..SerialSettings::default()
                },
                rx,
                default_retry_strategy(),
                DecodeLevel::nothing(),
                NullListener::create(),
            );
            let (port, mut peer) = tokio::io::duplex(64);
            tokio::spawn(async move {
                let port = PhysLayer::new_duplex(port);
                task.run_port(OpenPort::Phys(port)).await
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
            let (_tx, rx) = crate::channel::bounded(1);
            let (states, mut state_rx) = tokio::sync::mpsc::unbounded_channel();
            let task = SerialChannelTask::new(
                "unused",
                SerialSettings::default(),
                rx,
                default_retry_strategy(),
                DecodeLevel::nothing(),
                Box::new(BlockingDisabledListener { states }),
            );
            let (cancellation, signal) = crate::common::cancellation::pair();
            let task = tokio::spawn(task.run_until_shutdown(signal));

            assert_eq!(state_rx.recv().await, Some(PortState::Disabled));
            cancellation.cancel();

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
            let (channel, task) = create_rtu_channel(
                UNOPENABLE,
                SerialSettings::default(),
                16,
                default_retry_strategy(),
                DecodeLevel::nothing(),
                Box::new(HoldingListener {
                    states: states_tx,
                    release: Some(release_rx),
                }),
            );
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

    /// What the peer at the other end of the port sees when it reads without waiting
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum PeerView {
        /// the read waits for data: the port is still open
        Open,
        /// the read returns end of file: the port was dropped
        Closed,
    }

    impl PeerView {
        fn of(peer: &mut tokio::io::DuplexStream) -> Self {
            let mut byte = [0u8; 1];
            match tokio_test::task::spawn(tokio::io::AsyncReadExt::read(peer, &mut byte)).poll() {
                std::task::Poll::Pending => Self::Open,
                std::task::Poll::Ready(Ok(0)) => Self::Closed,
                other => panic!("the peer read {other:?}"),
            }
        }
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
        port: OpenPort,
        states: UnboundedReceiver<(PortState, PeerView)>,
        retry: UnboundedReceiver<RetryCall>,
    }

    impl PipePort {
        /// A port whose peer, watched by the listener, first closes its end if `peer_closes`,
        /// and the only handle sending the task commands
        async fn new(peer_closes: bool) -> (Self, tokio::sync::mpsc::Sender<Command>) {
            let (port, mut peer) = tokio::io::duplex(64);
            if peer_closes {
                tokio::io::AsyncWriteExt::shutdown(&mut peer).await.unwrap();
            }
            let (commands, rx) = crate::channel::bounded(16);
            let (states_tx, states) = tokio::sync::mpsc::unbounded_channel();
            let (strategy, retry) = RecordingRetry::boxed();
            let task = SerialChannelTask::new(
                "unused",
                SerialSettings::default(),
                rx,
                strategy,
                DecodeLevel::nothing(),
                Box::new(PortWatcher {
                    states: states_tx,
                    peer,
                }),
            );
            let port = Self {
                task,
                port: OpenPort::Phys(PhysLayer::new_duplex(port)),
                states,
                retry,
            };
            (port, commands)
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
            let (port, _commands) = PipePort::new(true).await;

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
            let (port, commands) = PipePort::new(false).await;
            for setting in [Setting::Enable, Setting::Disable] {
                commands.send(Command::Setting(setting)).await.unwrap();
            }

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
            let (port, commands) = PipePort::new(false).await;
            drop(commands);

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
