// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use crate::client::{Channel, ClientState, HostAddr, Listener, NullListener};
use crate::common::phys::{PhysLayer, Socket};

use crate::client::connection::{Connection, OpenError};
use crate::client::run_state::StopReason;
use crate::client::task::{ClientFraming, ClientLoop};
use crate::maybe_async::MaybeAsync;
use crate::retry::{default_retry_strategy, RetryStrategy};
use crate::{ChannelLoggingMode, ClientOptions};

use std::future::Future;
use std::pin::pin;
use std::time::Duration;
use tokio::net::TcpStream;

fn log_channel_event(mode: ChannelLoggingMode, args: std::fmt::Arguments<'_>) {
    match mode {
        ChannelLoggingMode::Verbose => tracing::info!("{args}"),
        ChannelLoggingMode::StateChanges => tracing::debug!("{args}"),
    }
}

/// What a TCP or TLS client is built from, besides the host it connects to
pub(crate) struct TcpClientConfig {
    pub(crate) connection: TcpTaskConnectionHandler,
    pub(crate) retry: Box<dyn RetryStrategy>,
    pub(crate) listener: Box<dyn Listener<ClientState>>,
    pub(crate) options: ClientOptions,
}

impl TcpClientConfig {
    /// The defaults of a [`TcpClient`](crate::client::TcpClient): plain TCP without a listener
    pub(crate) fn new() -> Self {
        Self {
            connection: TcpTaskConnectionHandler::Tcp,
            retry: default_retry_strategy(),
            listener: NullListener::create(),
            options: ClientOptions::default(),
        }
    }

    /// Create a channel, and the task that serves it by connecting to `host`
    pub(crate) fn build<C: Connect>(self, host: C) -> (Channel, TcpChannelTask<C>) {
        let (tx, rx) = crate::channel::bounded(self.options.max_queued_requests);
        let framing = ClientFraming::Tcp {
            max_timeouts: self.options.max_timeouts,
        };
        let task = TcpChannelTask {
            host,
            connect_retry: self.retry,
            connection_handler: self.connection,
            client_loop: ClientLoop::new(rx, framing, self.options.decode_level),
            listener: self.listener,
            channel_logging: self.options.channel_logging,
        };
        (Channel { tx }, task)
    }
}

/// Where a channel connects to: a host in production, an in-memory peer in tests
pub(crate) trait Connect: std::fmt::Display + Send + Sync + 'static {
    type Stream: Socket;

    fn connect(&self) -> impl Future<Output = std::io::Result<Self::Stream>> + Send;
}

impl Connect for HostAddr {
    type Stream = TcpStream;

    fn connect(&self) -> impl Future<Output = std::io::Result<TcpStream>> + Send {
        self.connect_tcp()
    }
}

pub(crate) enum TcpTaskConnectionHandler {
    Tcp,
    #[cfg(feature = "enable-tls")]
    Tls(crate::tcp::tls::TlsClientConfig),
}

impl TcpTaskConnectionHandler {
    /// The span a client's task runs in, which names the host it connects to
    pub(crate) fn span(&self, host: &HostAddr) -> tracing::Span {
        match self {
            Self::Tcp => tracing::info_span!("Modbus-Client-TCP", endpoint = ?host),
            #[cfg(feature = "enable-tls")]
            Self::Tls(_) => tracing::info_span!("Modbus-Client-TLS", endpoint = ?host),
        }
    }

    /// What the connections are: plain or TLS
    pub(crate) fn mode(&self) -> &'static str {
        match self {
            Self::Tcp => "plain",
            #[cfg(feature = "enable-tls")]
            Self::Tls(_) => "TLS",
        }
    }

    async fn handle<S: Socket>(
        &self,
        socket: S,
        _endpoint: &impl std::fmt::Display,
    ) -> std::io::Result<PhysLayer> {
        match self {
            Self::Tcp => Ok(socket.into_phys()),
            #[cfg(feature = "enable-tls")]
            Self::Tls(config) => config.handle_connection(socket, _endpoint).await,
        }
    }
}

pub(crate) struct TcpChannelTask<C = HostAddr> {
    host: C,
    connect_retry: Box<dyn RetryStrategy>,
    connection_handler: TcpTaskConnectionHandler,
    client_loop: ClientLoop,
    listener: Box<dyn Listener<ClientState>>,
    channel_logging: ChannelLoggingMode,
}

impl<C: Connect> TcpChannelTask<C> {
    /// Establish a connection, meanwhile failing requests with `NoConnection`. A disable or a
    /// shutdown abandons the attempt.
    async fn connect(&mut self) -> Result<std::io::Result<PhysLayer>, StopReason> {
        let attempt = pin!(Self::establish(&self.host, &self.connection_handler));
        self.client_loop.offline_until(attempt).await
    }

    /// Connect to `host` and run the connection handler, e.g. a TLS handshake
    async fn establish(
        host: &C,
        connection_handler: &TcpTaskConnectionHandler,
    ) -> std::io::Result<PhysLayer> {
        let stream = host.connect().await?;
        if let Ok(addr) = stream.peer_addr() {
            // State transition from DISCONNECTED -> CONNECTED so we always log it at INFO
            tracing::info!("connected to: {}", addr);
        }
        stream.set_nodelay();
        connection_handler.handle(stream, host).await
    }

    async fn connected(&mut self) {
        self.listener.update(ClientState::Connected).get().await;
        // reset the retry strategy now that we have a successful connection
        // we do this here so that the reset happens after a TLS handshake
        self.connect_retry.reset();
    }

    /// Report the failed attempt, and return the delay before the next
    async fn connect_failed(&mut self, err: std::io::Error) -> Duration {
        let delay = self.connect_retry.after_failed_connect();

        log_channel_event(
            self.channel_logging,
            format_args!(
                "failed to connect: {err} - waiting {} ms before next attempt",
                delay.as_millis()
            ),
        );

        self.listener
            .update(ClientState::WaitAfterFailedConnect(delay))
            .get()
            .await;
        delay
    }
}

impl<C: Connect> Connection for TcpChannelTask<C> {
    fn client(&mut self) -> &mut ClientLoop {
        &mut self.client_loop
    }

    fn stopped(&mut self, reason: StopReason) -> MaybeAsync<()> {
        self.listener.update(match reason {
            StopReason::Disable => ClientState::Disabled,
            StopReason::Shutdown => ClientState::Shutdown,
        })
    }

    async fn open(&mut self) -> Result<PhysLayer, OpenError> {
        self.listener.update(ClientState::Connecting).get().await;
        match self.connect().await.map_err(OpenError::Stop)? {
            Ok(phys) => {
                self.connected().await;
                Ok(phys)
            }
            Err(err) => {
                // a stop requested as the attempt failed isn't a failure to report
                if let Some(reason) = self.client_loop.rx.run.stop() {
                    return Err(OpenError::Stop(reason));
                }
                Err(OpenError::Retry(self.connect_failed(err).await))
            }
        }
    }

    async fn failed(&mut self) -> Duration {
        let delay = self.connect_retry.after_disconnect();
        log_channel_event(
            self.channel_logging,
            format_args!("waiting {delay:?} to reconnect"),
        );
        self.listener
            .update(ClientState::WaitAfterDisconnect(delay))
            .get()
            .await;
        delay
    }
}

#[cfg(test)]
pub(crate) mod test_util {
    use super::*;
    use crate::client::connection::run_connection;
    use crate::client::TcpClient;
    use crate::common::test_support::decode_every_layer;
    use crate::maybe_async::MaybeAsync;
    use crate::tcp::accept::test_util::{Fault, PIPE};
    use std::num::NonZeroUsize;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::DuplexStream;
    use tokio::sync::mpsc;

    /// Connects a channel to in-memory peers. Each attempt applies the next entry of a script:
    /// an error fails the attempt, while [`Fault::None`] and every attempt past the end of the
    /// script hand the test the other end of a new pipe, failing if the test dropped the receiver.
    pub(crate) struct MemoryConnector {
        faults: Vec<Fault>,
        attempts: AtomicUsize,
        peers: mpsc::UnboundedSender<DuplexStream>,
    }

    impl MemoryConnector {
        pub(crate) fn new(faults: Vec<Fault>) -> (Self, mpsc::UnboundedReceiver<DuplexStream>) {
            let (peers, rx) = mpsc::unbounded_channel();
            (
                Self {
                    faults,
                    attempts: AtomicUsize::new(0),
                    peers,
                },
                rx,
            )
        }

        fn attempt(&self) -> std::io::Result<DuplexStream> {
            let attempt = self.attempts.fetch_add(1, Ordering::Relaxed);
            if let Some(err) = self.faults.get(attempt).and_then(|fault| fault.error()) {
                return Err(err);
            }
            let (local, peer) = tokio::io::duplex(PIPE);
            match self.peers.send(peer) {
                Ok(()) => Ok(local),
                Err(_) => Err(std::io::ErrorKind::ConnectionRefused.into()),
            }
        }
    }

    impl std::fmt::Display for MemoryConnector {
        fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("memory")
        }
    }

    impl Connect for MemoryConnector {
        type Stream = DuplexStream;

        fn connect(&self) -> impl Future<Output = std::io::Result<DuplexStream>> + Send {
            std::future::ready(self.attempt())
        }
    }

    /// The host of the clients that tests build without dialing it
    pub(crate) fn host() -> HostAddr {
        HostAddr::dns("device".to_string(), 1502)
    }

    /// A client to build over an in-memory connector, which never dials its host
    pub(crate) fn in_memory() -> TcpClient {
        TcpClient::new(host())
    }

    /// Options that all differ from their defaults
    pub(crate) fn every_option() -> ClientOptions {
        ClientOptions {
            channel_logging: ChannelLoggingMode::StateChanges,
            max_queued_requests: 3,
            decode_level: decode_every_layer(),
            max_timeouts: NonZeroUsize::new(5),
        }
    }

    /// Check that `client`, a client of [`host`], builds a task with `options` that connects as
    /// `mode` says, and whose retry strategy and listener are the [`Recorder`] of `events`
    pub(crate) async fn assert_built_with(
        client: TcpClient,
        mut events: mpsc::UnboundedReceiver<Event>,
        options: ClientOptions,
        mode: &str,
    ) {
        let (_channel, mut task) = client.build();
        assert_eq!(task.host, host());
        assert_eq!(task.connection_handler.mode(), mode);
        assert_eq!(
            task.client_loop.rx.queue.max_capacity(),
            options.max_queued_requests
        );
        assert_eq!(max_timeouts(&task.client_loop), options.max_timeouts);
        assert_eq!(task.client_loop.decode, options.decode_level);
        assert_eq!(task.channel_logging, options.channel_logging);
        assert_eq!(task.connect_retry.after_failed_connect(), FAILED);
        assert_eq!(events.try_recv(), Ok(Event::AfterFailedConnect));
        task.listener.update(ClientState::Connected).get().await;
        assert_eq!(events.try_recv(), Ok(Event::State(ClientState::Connected)));
    }

    /// The limit on consecutive response timeouts of the sessions `client_loop` runs
    pub(crate) fn max_timeouts(client_loop: &ClientLoop) -> Option<NonZeroUsize> {
        match client_loop.framing {
            ClientFraming::Tcp { max_timeouts } => max_timeouts,
            #[cfg(feature = "serial")]
            ClientFraming::Rtu { .. } => panic!("a TCP client frames its requests as RTU"),
        }
    }

    /// The delay a [`Recorder`] returns after a failed connection attempt
    pub(crate) const FAILED: Duration = Duration::from_secs(3);
    /// The delay a [`Recorder`] returns after a disconnect, distinct from [`FAILED`]
    pub(crate) const DISCONNECT: Duration = Duration::from_millis(100);

    /// What a channel told its listener, or asked of its retry strategy
    #[derive(Copy, Clone, Debug, PartialEq)]
    pub(crate) enum Event {
        State(ClientState),
        Reset,
        AfterFailedConnect,
        AfterDisconnect,
    }

    /// Records, in order, the states a channel reports and the calls it makes to its retry
    /// strategy
    #[derive(Clone)]
    pub(crate) struct Recorder {
        tx: mpsc::UnboundedSender<Event>,
    }

    impl Recorder {
        /// A recorder, and the events it records
        pub(crate) fn new() -> (Self, mpsc::UnboundedReceiver<Event>) {
            let (tx, events) = mpsc::unbounded_channel();
            (Self { tx }, events)
        }
    }

    impl Listener<ClientState> for Recorder {
        fn update(&mut self, value: ClientState) -> MaybeAsync<()> {
            self.tx.send(Event::State(value)).ok();
            MaybeAsync::ready(())
        }
    }

    impl RetryStrategy for Recorder {
        fn reset(&mut self) {
            self.tx.send(Event::Reset).ok();
        }

        fn after_failed_connect(&mut self) -> Duration {
            self.tx.send(Event::AfterFailedConnect).ok();
            FAILED
        }

        fn after_disconnect(&mut self) -> Duration {
            self.tx.send(Event::AfterDisconnect).ok();
            DISCONNECT
        }
    }

    /// The channel that `client` configures, and the run of the task that serves it, which connects
    /// through `connector` in place of the client's host
    pub(crate) fn memory_channel<C: Connect>(
        connector: C,
        client: TcpClient,
    ) -> (Channel, impl Future<Output = ()> + Send) {
        let (channel, mut task) = client.config.build(connector);
        (channel, async move { run_connection(&mut task).await })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::channel::wrap;
    use crate::client::message::{Promise, RequestDetails};
    use crate::client::{RequestParam, TcpClient};
    use crate::common::test_support::assert_default_retry;
    use crate::maybe_async::MaybeAsync;
    use crate::tcp::accept::test_util::Fault;
    use crate::{AddressRange, DecodeLevel, RequestError, RetryStrategy, UnitId};
    use proptest::prelude::*;
    use std::num::NonZeroUsize;
    use std::sync::{Arc, OnceLock};
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

    use super::test_util::{
        assert_built_with, every_option, in_memory, max_timeouts, Event, Recorder, DISCONNECT,
        FAILED,
    };

    /// A request timeout long enough that any test which observes a request completing before it
    /// elapses has necessarily observed cancellation rather than a timeout
    const NEVER: Duration = Duration::from_secs(3600);

    struct StateRecorder {
        tx: tokio::sync::mpsc::UnboundedSender<ClientState>,
    }

    impl Listener<ClientState> for StateRecorder {
        fn update(&mut self, value: ClientState) -> MaybeAsync<()> {
            self.tx.send(value).ok();
            MaybeAsync::ready(())
        }
    }

    struct BlockingShutdownListener {
        tx: tokio::sync::mpsc::UnboundedSender<ClientState>,
        release: Option<tokio::sync::oneshot::Receiver<()>>,
    }

    impl Listener<ClientState> for BlockingShutdownListener {
        fn update(&mut self, value: ClientState) -> MaybeAsync<()> {
            self.tx.send(value).ok();
            match value {
                ClientState::Shutdown => {
                    let release = self.release.take().unwrap();
                    MaybeAsync::asynchronous(async move {
                        release.await.ok();
                    })
                }
                _ => MaybeAsync::ready(()),
            }
        }
    }

    struct NeverRetry;

    impl RetryStrategy for NeverRetry {
        fn reset(&mut self) {}

        fn after_failed_connect(&mut self) -> Duration {
            NEVER
        }

        fn after_disconnect(&mut self) -> Duration {
            NEVER
        }
    }

    /// What a channel connects over
    #[derive(Copy, Clone, Debug)]
    enum Transport {
        Tcp,
        #[cfg(feature = "enable-tls")]
        Tls,
    }

    impl Transport {
        /// `client`, connecting over this transport
        fn select(self, client: TcpClient) -> TcpClient {
            match self {
                Self::Tcp => client,
                #[cfg(feature = "enable-tls")]
                Self::Tls => client.tls(crate::tcp::tls::test_util::client_config(
                    crate::tcp::tls::MinTlsVersion::V1_2,
                )),
            }
        }

        /// The outcomes a connection attempt over this transport can have
        fn outcomes(self) -> &'static [Outcome] {
            match self {
                Self::Tcp => &TCP_OUTCOMES,
                #[cfg(feature = "enable-tls")]
                Self::Tls => &TLS_OUTCOMES,
            }
        }
    }

    /// How one connection attempt of a channel goes
    #[derive(Copy, Clone, Debug, PartialEq)]
    enum Outcome {
        /// the connection is refused
        Refused,
        /// the peer hangs up during the TLS handshake
        #[cfg(feature = "enable-tls")]
        HandshakeFails,
        /// the channel connects, and the session then ends this way
        Connected(Ending),
    }

    /// How a peer, or the test, ends an established session
    #[derive(Copy, Clone, Debug, PartialEq)]
    enum Ending {
        /// the peer closes the connection
        PeerCloses,
        /// the peer sends something that isn't a frame, and stays open
        BadFrame,
        /// the peer reads a request and never answers it, which reaches the maximum of one
        /// response timeout
        MaxTimeouts,
        /// the test disables the channel, then enables it again once it reports `Disabled`
        DisabledAndReenabled,
    }

    const TCP_OUTCOMES: [Outcome; 5] = [
        Outcome::Refused,
        Outcome::Connected(Ending::PeerCloses),
        Outcome::Connected(Ending::BadFrame),
        Outcome::Connected(Ending::MaxTimeouts),
        Outcome::Connected(Ending::DisabledAndReenabled),
    ];

    #[cfg(feature = "enable-tls")]
    const TLS_OUTCOMES: [Outcome; 6] = [
        Outcome::Refused,
        Outcome::HandshakeFails,
        Outcome::Connected(Ending::PeerCloses),
        Outcome::Connected(Ending::BadFrame),
        Outcome::Connected(Ending::MaxTimeouts),
        Outcome::Connected(Ending::DisabledAndReenabled),
    ];

    /// The response timeout of the request that [`Ending::MaxTimeouts`] leaves unanswered
    const TIMEOUT: Duration = Duration::from_secs(1);

    /// What a peer sends that isn't a frame: protocol id 0xCAFE
    const BAD_FRAME: [u8; 7] = [0x00, 0x01, 0xCA, 0xFE, 0x00, 0x01, 0x01];

    const FAILED_CONNECT: [Event; 2] = [
        Event::AfterFailedConnect,
        Event::State(ClientState::WaitAfterFailedConnect(FAILED)),
    ];

    /// The peer of a connection acts once the test observes this rather than the reset that
    /// follows, so a missing reset fails an assertion instead of waiting for an event that never
    /// comes
    const CONNECTED: [Event; 1] = [Event::State(ClientState::Connected)];

    const DISCONNECTED: [Event; 3] = [
        Event::Reset,
        Event::AfterDisconnect,
        Event::State(ClientState::WaitAfterDisconnect(DISCONNECT)),
    ];

    const DISABLED: [Event; 2] = [Event::Reset, Event::State(ClientState::Disabled)];

    /// What a channel does in one connection attempt, which it begins by reporting `Connecting`
    struct Expected {
        /// the events that follow `Connecting` before the peer acts
        opening: &'static [Event],
        /// the events after the peer acts
        closing: &'static [Event],
        /// how long after `closing` the channel reports `Connecting` again
        delay: Duration,
    }

    impl Outcome {
        /// The model: what the channel does when an attempt has this outcome
        fn expected(self) -> Expected {
            match self {
                Self::Refused => Expected {
                    opening: &FAILED_CONNECT,
                    closing: &[],
                    delay: FAILED,
                },
                #[cfg(feature = "enable-tls")]
                Self::HandshakeFails => Expected {
                    opening: &[],
                    closing: &FAILED_CONNECT,
                    delay: FAILED,
                },
                Self::Connected(Ending::DisabledAndReenabled) => Expected {
                    opening: &CONNECTED,
                    closing: &DISABLED,
                    delay: Duration::ZERO,
                },
                Self::Connected(Ending::PeerCloses | Ending::BadFrame | Ending::MaxTimeouts) => {
                    Expected {
                        opening: &CONNECTED,
                        closing: &DISCONNECTED,
                        delay: DISCONNECT,
                    }
                }
            }
        }

        /// What the channel's connector does on this attempt
        fn fault(self) -> Fault {
            match self {
                Self::Refused => Fault::Kind(std::io::ErrorKind::ConnectionRefused),
                #[cfg(feature = "enable-tls")]
                Self::HandshakeFails => Fault::None,
                Self::Connected(_) => Fault::None,
            }
        }
    }

    /// A running channel that connects through a scripted [`test_util::MemoryConnector`]
    struct Recorded {
        channel: Channel,
        events: tokio::sync::mpsc::UnboundedReceiver<Event>,
        peers: tokio::sync::mpsc::UnboundedReceiver<tokio::io::DuplexStream>,
    }

    impl Recorded {
        fn start(transport: Transport, faults: Vec<Fault>) -> Self {
            let (connector, peers) = test_util::MemoryConnector::new(faults);
            let (recorder, events) = Recorder::new();
            let client = transport
                .select(in_memory())
                .retry(Box::new(recorder.clone()))
                .max_response_timeouts(NonZeroUsize::MIN)
                .listener(Box::new(recorder));
            let (channel, task) = test_util::memory_channel(connector, client);
            tokio::spawn(task);
            Self {
                channel,
                events,
                peers,
            }
        }

        /// The next events are exactly `expected`
        async fn expect(&mut self, expected: &[Event]) {
            for event in expected {
                assert_eq!(self.events.recv().await, Some(*event));
            }
        }

        /// The next event is `Connecting`, exactly `delay` after `since`. Returns when it came.
        async fn expect_connecting(
            &mut self,
            since: tokio::time::Instant,
            delay: Duration,
        ) -> tokio::time::Instant {
            self.expect(&[Event::State(ClientState::Connecting)]).await;
            assert_eq!(since.elapsed(), delay);
            tokio::time::Instant::now()
        }

        /// The peer of the connection the channel made as soon as it reported `Connecting`
        async fn dialed(&mut self, connecting: tokio::time::Instant) -> tokio::io::DuplexStream {
            let peer = self.peers.recv().await.unwrap();
            assert_eq!(connecting.elapsed(), Duration::ZERO);
            peer
        }

        /// The next events are `closing`, with which the channel begins to wait, and they come
        /// as soon as the peer acted at `acted`. Returns when the wait began.
        async fn expect_closing(
            &mut self,
            acted: tokio::time::Instant,
            closing: &[Event],
        ) -> tokio::time::Instant {
            self.expect(closing).await;
            assert_eq!(acted.elapsed(), Duration::ZERO);
            acted
        }

        /// Play one connection attempt, which the channel began by reporting `Connecting` at
        /// `connecting`, with `outcome` as its peer, checking what the channel does until it
        /// begins to wait. Returns when the wait began.
        async fn attempt(
            &mut self,
            connecting: tokio::time::Instant,
            transport: Transport,
            outcome: Outcome,
        ) -> tokio::time::Instant {
            let expected = outcome.expected();
            match outcome {
                Outcome::Refused => {
                    self.expect(expected.opening).await;
                    self.expect_closing(connecting, expected.closing).await
                }
                #[cfg(feature = "enable-tls")]
                Outcome::HandshakeFails => {
                    drop(self.dialed(connecting).await);
                    self.expect(expected.opening).await;
                    self.expect_closing(connecting, expected.closing).await
                }
                Outcome::Connected(ending) => {
                    let peer = self.dialed(connecting).await;
                    match transport {
                        Transport::Tcp => self.session(&expected, ending, peer).await,
                        #[cfg(feature = "enable-tls")]
                        Transport::Tls => {
                            let peer = tls::accept(peer).await;
                            self.session(&expected, ending, peer).await
                        }
                    }
                }
            }
        }

        /// Play the peer of an established session, which it ends with `ending` once the test
        /// has observed the channel connect. Returns when the channel began to wait.
        async fn session<S: AsyncRead + AsyncWrite + Unpin>(
            &mut self,
            expected: &Expected,
            ending: Ending,
            mut peer: S,
        ) -> tokio::time::Instant {
            self.expect(expected.opening).await;
            match ending {
                Ending::PeerCloses => drop(peer),
                Ending::BadFrame => {
                    peer.write_all(&BAD_FRAME).await.unwrap();
                    peer.flush().await.unwrap();
                }
                Ending::MaxTimeouts => {
                    let requester = self.channel.clone();
                    let coils = tokio::spawn(async move {
                        requester
                            .read_coils(
                                RequestParam::new(UnitId::new(1), TIMEOUT),
                                AddressRange::try_from(7, 2).unwrap(),
                            )
                            .await
                    });
                    let mut request = [0u8; 12];
                    peer.read_exact(&mut request).await.unwrap();
                    let sent = tokio::time::Instant::now();
                    assert_eq!(coils.await.unwrap(), Err(RequestError::ResponseTimeout));
                    assert_eq!(sent.elapsed(), TIMEOUT);
                }
                Ending::DisabledAndReenabled => self.channel.disable(),
            }
            // a peer that stayed open closes only after the channel has ended the session
            let waiting_since = self
                .expect_closing(tokio::time::Instant::now(), expected.closing)
                .await;
            if ending == Ending::DisabledAndReenabled {
                self.channel.enable();
            }
            waiting_since
        }
    }

    /// Drive a channel through one connection attempt per entry of `outcomes`, checking every
    /// state it reports and every call it makes to its retry strategy, in order. Each wait
    /// begins as soon as the peer acts, and each next attempt dials exactly the expected delay
    /// after that.
    async fn check(transport: Transport, outcomes: &[Outcome]) {
        let mut client = Recorded::start(
            transport,
            outcomes.iter().map(|outcome| outcome.fault()).collect(),
        );
        client.channel.enable();
        client.expect(&[Event::State(ClientState::Disabled)]).await;

        let mut waiting_since = tokio::time::Instant::now();
        let mut delay = Duration::ZERO;
        for &outcome in outcomes {
            let connecting = client.expect_connecting(waiting_since, delay).await;
            waiting_since = client.attempt(connecting, transport, outcome).await;
            delay = outcome.expected().delay;
        }
        // the connector connects every attempt past the script
        let connecting = client.expect_connecting(waiting_since, delay).await;
        drop(client.dialed(connecting).await);
    }

    /// Generates a transport and a sequence of attempts it can have
    fn reconnects() -> impl Strategy<Value = (Transport, Vec<Outcome>)> {
        proptest::sample::select(TRANSPORTS).prop_flat_map(|transport| {
            (
                Just(transport),
                proptest::collection::vec(proptest::sample::select(transport.outcomes()), 1..8),
            )
        })
    }

    const TRANSPORTS: &[Transport] = &[
        Transport::Tcp,
        #[cfg(feature = "enable-tls")]
        Transport::Tls,
    ];

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        #[test]
        fn the_channel_follows_the_reconnect_model((transport, outcomes) in reconnects()) {
            crate::common::test_support::run_paused(check(transport, &outcomes));
        }
    }

    // catches another default of any option but the listener: a queue of another capacity, a limit
    // on response timeouts, another decode level or logging mode, TLS, and other retry delays or a
    // strategy already advanced
    #[test]
    fn a_client_built_with_no_options_has_the_documented_defaults() {
        let (_channel, task) = in_memory().build();

        assert_eq!(task.client_loop.rx.queue.max_capacity(), 16);
        assert_eq!(max_timeouts(&task.client_loop), None);
        assert_eq!(task.client_loop.decode, DecodeLevel::default());
        assert_eq!(task.channel_logging, ChannelLoggingMode::Verbose);
        assert_eq!(task.connection_handler.mode(), "plain");
        assert_default_retry(task.connect_retry);
    }

    // catches a setter or an assembly that drops an option or gives it to another, and a setter that
    // resets any other option: each of two setters is called after the other in one of the orders
    #[tokio::test]
    async fn the_task_has_every_option_in_whatever_order_they_are_set() {
        type Setter = fn(TcpClient, &Recorder) -> TcpClient;
        const TIMEOUTS: NonZeroUsize = NonZeroUsize::new(5).unwrap();
        const QUEUED: NonZeroUsize = NonZeroUsize::new(3).unwrap();
        let mode = if cfg!(feature = "enable-tls") {
            "TLS"
        } else {
            "plain"
        };
        let mut setters: Vec<Setter> = vec![
            |client, recorder| client.retry(Box::new(recorder.clone())),
            |client, recorder| client.listener(Box::new(recorder.clone())),
            |client, _| client.decode_level(every_option().decode_level),
            |client, _| client.max_queued_requests(QUEUED),
            |client, _| client.max_response_timeouts(TIMEOUTS),
            |client, _| client.channel_logging(ChannelLoggingMode::StateChanges),
            #[cfg(feature = "enable-tls")]
            |client, _| Transport::Tls.select(client),
        ];
        for _ in 0..2 {
            let (recorder, events) = Recorder::new();
            let client = setters
                .iter()
                .fold(in_memory(), |client, set| set(client, &recorder));
            assert_built_with(client, events, every_option(), mode).await;
            setters.reverse();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_channel_reconnects_after_the_retry_delay_when_the_peer_closes() {
        crate::common::test_support::watchdog(check(
            Transport::Tcp,
            &[Outcome::Connected(Ending::PeerCloses)],
        ))
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_connection_is_retried_after_the_failed_connect_delay() {
        crate::common::test_support::watchdog(check(
            Transport::Tcp,
            &[Outcome::Refused, Outcome::Connected(Ending::PeerCloses)],
        ))
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_bad_frame_from_the_peer_reconnects_after_the_disconnect_delay() {
        crate::common::test_support::watchdog(check(
            Transport::Tcp,
            &[
                Outcome::Connected(Ending::BadFrame),
                Outcome::Connected(Ending::PeerCloses),
            ],
        ))
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn reaching_max_timeouts_reconnects_after_the_disconnect_delay() {
        crate::common::test_support::watchdog(check(
            Transport::Tcp,
            &[
                Outcome::Connected(Ending::MaxTimeouts),
                Outcome::Connected(Ending::PeerCloses),
            ],
        ))
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn disabling_a_connected_channel_neither_consults_the_retry_strategy_nor_waits() {
        crate::common::test_support::watchdog(check(
            Transport::Tcp,
            &[
                Outcome::Connected(Ending::DisabledAndReenabled),
                Outcome::Connected(Ending::PeerCloses),
            ],
        ))
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn reports_shutdown_state_when_shutdown_requested() {
        crate::common::test_support::watchdog(async {
            let (tx, mut states) = tokio::sync::mpsc::unbounded_channel();
            // the channel is never enabled, so the host is never dialed
            let (channel, task) = in_memory().listener(Box::new(StateRecorder { tx })).task();
            let task = tokio::spawn(task.run());

            assert_eq!(states.recv().await, Some(ClientState::Disabled));
            let shutdown_at = tokio::time::Instant::now();
            channel.shutdown();
            task.await.unwrap();
            assert_eq!(shutdown_at.elapsed(), Duration::ZERO);

            // the task announced its own termination on the way out
            assert_eq!(states.recv().await, Some(ClientState::Shutdown));
        })
        .await;
    }

    // catches a task that reports `Disabled`, or dials, before it looks for a shutdown
    #[tokio::test(start_paused = true)]
    async fn a_channel_shut_down_before_its_task_runs_reports_shutdown_alone() {
        crate::common::test_support::watchdog(async {
            let (connector, mut peers) = test_util::MemoryConnector::new(Vec::new());
            let (recorder, mut events) = Recorder::new();
            let client = in_memory().listener(Box::new(recorder));
            let (channel, task) = test_util::memory_channel(connector, client);
            channel.enable();
            channel.shutdown();
            task.await;

            let shutdown = Event::State(ClientState::Shutdown);
            assert_eq!(events.recv().await, Some(shutdown));
            assert_eq!(events.recv().await, None);
            assert!(peers.recv().await.is_none());
        })
        .await;
    }

    /// Shut a connected channel down with `shutdown` while a request is waiting for its response
    async fn shutdown_abandons_the_request_in_flight_with(shutdown: impl FnOnce(&Channel)) {
        let (connector, mut peers) = test_util::MemoryConnector::new(Vec::new());
        let (tx, mut states) = tokio::sync::mpsc::unbounded_channel();
        let (channel, task) = test_util::memory_channel(
            connector,
            in_memory().listener(Box::new(StateRecorder { tx })),
        );
        let task = tokio::spawn(task);
        channel.enable();

        // the peer reads the request, but never answers it
        let mut peer = peers.recv().await.unwrap();
        // a request sent while the channel is still connecting would fail at once
        for state in [
            ClientState::Disabled,
            ClientState::Connecting,
            ClientState::Connected,
        ] {
            assert_eq!(states.recv().await, Some(state));
        }
        let coils = read_coils(&channel);
        let mut request = [0u8; 12];
        peer.read_exact(&mut request)
            .await
            .expect("the request never reached the wire");

        // the loop is now parked awaiting a response that will never arrive
        let shutdown_at = tokio::time::Instant::now();
        shutdown(&channel);

        assert_eq!(coils.await.unwrap(), Err(RequestError::Shutdown));
        task.await.unwrap();
        // neither the request's timeout nor any other timer ended the task
        assert_eq!(shutdown_at.elapsed(), Duration::ZERO);

        // the peer sees the connection go away rather than a lingering half-open one
        assert_eq!(peer.read(&mut request).await.unwrap(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_abandons_the_request_in_flight() {
        crate::common::test_support::watchdog(async {
            shutdown_abandons_the_request_in_flight_with(Channel::shutdown).await;
        })
        .await;
    }

    #[cfg(feature = "ffi")]
    #[tokio::test(start_paused = true)]
    async fn ffi_channel_shutdown_abandons_the_request_in_flight() {
        crate::common::test_support::watchdog(async {
            // the test keeps its own handle, so only the shutdown can end the task
            shutdown_abandons_the_request_in_flight_with(|channel| {
                crate::client::FfiChannel::new(channel.clone()).shutdown()
            })
            .await;
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_interrupts_the_wait_before_reconnecting() {
        const REFUSED: Fault = Fault::Kind(std::io::ErrorKind::ConnectionRefused);
        crate::common::test_support::watchdog(async {
            // the first attempt is refused, so the task enters its retry delay
            let (connector, mut peers) = test_util::MemoryConnector::new(vec![REFUSED]);
            let (tx, mut states) = tokio::sync::mpsc::unbounded_channel();
            let (channel, task) = test_util::memory_channel(
                connector,
                in_memory()
                    .retry(Box::new(NeverRetry))
                    .listener(Box::new(StateRecorder { tx })),
            );
            let task = tokio::spawn(task);
            channel.enable();

            // wait until the task is actually sleeping on the retry delay
            for state in [
                ClientState::Disabled,
                ClientState::Connecting,
                ClientState::WaitAfterFailedConnect(NEVER),
            ] {
                assert_eq!(states.recv().await, Some(state));
            }

            let shutdown_at = tokio::time::Instant::now();
            channel.shutdown();

            task.await.unwrap();
            assert_eq!(shutdown_at.elapsed(), Duration::ZERO);
            assert_eq!(states.recv().await, Some(ClientState::Shutdown));
            // the task ended without attempting another connection
            assert!(peers.recv().await.is_none());
        })
        .await;
    }

    /// A spawned channel task that connects through a [`test_util::MemoryConnector`] with no
    /// faults, the states it reports and the peers of the connections it makes
    fn spawn_memory_channel() -> (
        Channel,
        tokio::task::JoinHandle<()>,
        tokio::sync::mpsc::UnboundedReceiver<ClientState>,
        tokio::sync::mpsc::UnboundedReceiver<tokio::io::DuplexStream>,
    ) {
        let (connector, peers) = test_util::MemoryConnector::new(Vec::new());
        let (tx, states) = tokio::sync::mpsc::unbounded_channel();
        let (channel, task) = test_util::memory_channel(
            connector,
            in_memory().listener(Box::new(StateRecorder { tx })),
        );
        (channel, tokio::spawn(task), states, peers)
    }

    /// Read coils 7 and 8 from unit 1 in the background, without a timeout that matters
    fn read_coils(
        channel: &Channel,
    ) -> tokio::task::JoinHandle<Result<Vec<crate::Indexed<bool>>, RequestError>> {
        let channel = channel.clone();
        tokio::spawn(async move {
            channel
                .read_coils(
                    RequestParam::new(UnitId::new(1), NEVER),
                    AddressRange::try_from(7, 2).unwrap(),
                )
                .await
        })
    }

    // catches a disable that lets the requests queued before it go first, one that leaves them in
    // the queue, and one that fails them as a shutdown does
    #[tokio::test(start_paused = true)]
    async fn disabling_a_connected_channel_fails_the_requests_in_flight_and_queued() {
        crate::common::test_support::watchdog(async {
            let (channel, _task, _states, mut peers) = spawn_memory_channel();
            channel.enable();
            let mut peer = peers.recv().await.unwrap();
            let in_flight = read_coils(&channel);
            peer.read_exact(&mut [0u8; 12]).await.unwrap();
            let queued = read_coils(&channel);
            tokio::task::yield_now().await;

            let disabled_at = tokio::time::Instant::now();
            channel.disable();
            assert_eq!(in_flight.await.unwrap(), Err(RequestError::NoConnection));
            assert_eq!(queued.await.unwrap(), Err(RequestError::NoConnection));
            assert_eq!(disabled_at.elapsed(), Duration::ZERO);
            // the connection closed without the queued request
            assert_eq!(peer.read(&mut [0u8; 1]).await.unwrap(), 0);
        })
        .await;
    }

    // catches a task that sees only the final state, which would keep the connection
    #[tokio::test(start_paused = true)]
    async fn a_disable_then_an_enable_before_the_task_looks_closes_the_connection_and_opens_another(
    ) {
        crate::common::test_support::watchdog(async {
            let (channel, _task, mut states, mut peers) = spawn_memory_channel();
            channel.enable();
            let mut first = peers.recv().await.unwrap();
            for state in [
                ClientState::Disabled,
                ClientState::Connecting,
                ClientState::Connected,
            ] {
                assert_eq!(states.recv().await, Some(state));
            }

            channel.disable();
            channel.enable();

            let _second = peers.recv().await.unwrap();
            assert_eq!(first.read(&mut [0u8; 1]).await.unwrap(), 0);
            for state in [
                ClientState::Disabled,
                ClientState::Connecting,
                ClientState::Connected,
            ] {
                assert_eq!(states.recv().await, Some(state));
            }
            assert!(states.is_empty());
        })
        .await;
    }

    // catches an attempt that looks at the queue before the connection it just made
    #[tokio::test(start_paused = true)]
    async fn a_request_ready_together_with_the_connection_is_sent() {
        crate::common::test_support::watchdog(async {
            let (connector, mut peers) = test_util::MemoryConnector::new(Vec::new());
            let (channel, task) = test_util::memory_channel(connector, in_memory());
            channel.enable();
            // the request is queued before the task runs, and the connector connects at once
            let _request = read_coils(&channel);
            tokio::task::yield_now().await;
            tokio::spawn(task);

            let mut peer = peers.recv().await.unwrap();
            let mut request = [0u8; 12];
            peer.read_exact(&mut request).await.unwrap();
            assert_eq!(request, [0, 0, 0, 0, 0, 6, 1, 1, 0, 7, 0, 2]);
        })
        .await;
    }

    /// Stop `channel` for `reason`, and return the state its listener is then told
    fn stop(channel: &Channel, reason: StopReason) -> ClientState {
        match reason {
            StopReason::Disable => {
                channel.disable();
                ClientState::Disabled
            }
            StopReason::Shutdown => {
                channel.shutdown();
                ClientState::Shutdown
            }
        }
    }

    /// Stops the channel it's given as it refuses a connection
    struct StoppingConnector {
        channel: Arc<OnceLock<Channel>>,
        reason: StopReason,
    }

    impl std::fmt::Display for StoppingConnector {
        fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("stopping")
        }
    }

    impl Connect for StoppingConnector {
        type Stream = tokio::io::DuplexStream;

        async fn connect(&self) -> std::io::Result<Self::Stream> {
            stop(self.channel.get().unwrap(), self.reason);
            Err(std::io::ErrorKind::ConnectionRefused.into())
        }
    }

    // catches a failed attempt that consults the retry strategy, or is reported as failed, before
    // the task looks for a stop
    #[tokio::test(start_paused = true)]
    async fn a_stop_found_as_an_attempt_fails_is_not_a_failed_attempt() {
        crate::common::test_support::watchdog(async {
            for (reason, state) in [
                (StopReason::Disable, ClientState::Disabled),
                (StopReason::Shutdown, ClientState::Shutdown),
            ] {
                let handle = Arc::new(OnceLock::new());
                let connector = StoppingConnector {
                    channel: handle.clone(),
                    reason,
                };
                let (recorder, mut events) = Recorder::new();
                let client = in_memory()
                    .retry(Box::new(recorder.clone()))
                    .listener(Box::new(recorder));
                let (channel, task) = test_util::memory_channel(connector, client);
                channel.enable();
                handle.set(channel).unwrap();
                tokio::spawn(task);

                for state in [ClientState::Disabled, ClientState::Connecting, state] {
                    assert_eq!(events.recv().await, Some(Event::State(state)));
                }
            }
        })
        .await;
    }

    // catches a failed session that consults the retry strategy, or is reported as a disconnect,
    // before the task looks for a stop that the failed request's own callback made
    #[tokio::test(start_paused = true)]
    async fn a_stop_made_as_a_session_fails_is_not_a_disconnect() {
        crate::common::test_support::watchdog(async {
            for reason in [StopReason::Disable, StopReason::Shutdown] {
                let mut client = Recorded::start(Transport::Tcp, Vec::new());
                client.channel.enable();
                let mut peer = client.peers.recv().await.unwrap();
                client
                    .expect(&[
                        Event::State(ClientState::Disabled),
                        Event::State(ClientState::Connecting),
                        Event::State(ClientState::Connected),
                        Event::Reset,
                    ])
                    .await;
                let handle = client.channel.clone();
                let (told_tx, told) = tokio::sync::oneshot::channel();
                let promise = Promise::new(move |_| {
                    told_tx.send(stop(&handle, reason)).ok();
                });
                let details =
                    RequestDetails::write_single_coil(crate::Indexed::new(7, true), promise);
                let param = RequestParam::new(UnitId::new(1), NEVER);
                client.channel.tx.send(wrap(param, details)).await.unwrap();
                peer.read_exact(&mut [0u8; 12]).await.unwrap();

                drop(peer);
                client.expect(&[Event::State(told.await.unwrap())]).await;
            }
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn dropping_every_handle_of_a_connected_channel_ends_the_task_and_closes_the_connection()
    {
        crate::common::test_support::watchdog(async {
            let (channel, task, mut states, mut peers) = spawn_memory_channel();
            channel.enable();
            let mut peer = peers.recv().await.unwrap();
            for state in [
                ClientState::Disabled,
                ClientState::Connecting,
                ClientState::Connected,
            ] {
                assert_eq!(states.recv().await, Some(state));
            }

            let dropped_at = tokio::time::Instant::now();
            drop(channel);

            // the task reports its end rather than connecting again
            assert_eq!(states.recv().await, Some(ClientState::Shutdown));
            task.await.unwrap();
            assert_eq!(dropped_at.elapsed(), Duration::ZERO);
            // the listener went with the task, so `Shutdown` was the last state
            assert_eq!(states.recv().await, None);
            // the peer sees the connection go away rather than a lingering half-open one
            let mut buffer = [0u8; 1];
            assert_eq!(peer.read(&mut buffer).await.unwrap(), 0);
            // the task ended without attempting another connection
            assert!(peers.recv().await.is_none());
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn dropping_every_handle_of_a_channel_never_enabled_ends_the_task_without_connecting() {
        crate::common::test_support::watchdog(async {
            let (channel, task, mut states, mut peers) = spawn_memory_channel();
            assert_eq!(states.recv().await, Some(ClientState::Disabled));

            let dropped_at = tokio::time::Instant::now();
            drop(channel);

            assert_eq!(states.recv().await, Some(ClientState::Shutdown));
            task.await.unwrap();
            assert_eq!(dropped_at.elapsed(), Duration::ZERO);
            // the listener went with the task, so `Shutdown` was the last state
            assert_eq!(states.recv().await, None);
            // nothing was ever dialed
            assert!(peers.recv().await.is_none());
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn queued_requests_fail_before_shutdown_listener_completes() {
        crate::common::test_support::watchdog(async {
            let (connector, mut peers) = test_util::MemoryConnector::new(Vec::new());
            let (tx, mut states) = tokio::sync::mpsc::unbounded_channel();
            let (release_tx, release_rx) = tokio::sync::oneshot::channel();

            let (channel, task) = test_util::memory_channel(
                connector,
                in_memory().listener(Box::new(BlockingShutdownListener {
                    tx,
                    release: Some(release_rx),
                })),
            );
            let task = tokio::spawn(task);
            channel.enable();

            let mut peer = peers.recv().await.unwrap();
            for state in [
                ClientState::Disabled,
                ClientState::Connecting,
                ClientState::Connected,
            ] {
                assert_eq!(states.recv().await, Some(state));
            }

            // one request occupies the loop, the rest sit in the queue behind it
            let queued: Vec<_> = (0..4).map(|_| read_coils(&channel)).collect();

            let mut buffer = [0u8; 32];
            assert!(peer.read(&mut buffer).await.unwrap() > 0);

            let shutdown_at = tokio::time::Instant::now();
            channel.shutdown();
            assert_eq!(states.recv().await, Some(ClientState::Shutdown));

            // requests fail before the terminal listener is allowed to complete
            for handle in queued {
                assert_eq!(handle.await.unwrap(), Err(RequestError::Shutdown));
            }
            assert!(!task.is_finished());
            release_tx.send(()).unwrap();

            task.await.unwrap();
            // no request timed out: shutdown failed them all
            assert_eq!(shutdown_at.elapsed(), Duration::ZERO);

            // the handle outlives the task it terminated
            channel.shutdown();
            assert_eq!(
                read_coils(&channel).await.unwrap(),
                Err(RequestError::Shutdown)
            );
        })
        .await;
    }

    #[cfg(feature = "enable-tls")]
    mod tls {
        use super::super::test_util::{memory_channel, MemoryConnector};
        use super::*;
        use crate::common::test_support::{handlers, localhost_listener, watchdog};
        use crate::server::TcpServer;
        use crate::tcp::tls::test_util::{both_versions, cert, client_config, server_config};
        use crate::tcp::tls::{MinTlsVersion, TLS_HANDSHAKE_TIMEOUT};
        use tokio::time::Instant;

        /// An enabled TLS channel whose peer reads the ClientHello and never answers
        struct Stalled {
            channel: Channel,
            task: tokio::task::JoinHandle<()>,
            states: tokio::sync::mpsc::UnboundedReceiver<ClientState>,
            _peer: tokio::io::DuplexStream,
            peers: tokio::sync::mpsc::UnboundedReceiver<tokio::io::DuplexStream>,
            /// when the peer received the start of the ClientHello
            hello_at: Instant,
        }

        /// Start a channel over an in-memory connection and return once its handshake is stalled
        async fn stalled_handshake() -> Stalled {
            let (connector, mut peers) = MemoryConnector::new(Vec::new());
            let (tx, mut states) = tokio::sync::mpsc::unbounded_channel();
            let (channel, task) = memory_channel(
                connector,
                in_memory()
                    .tls(client_config(MinTlsVersion::V1_2))
                    .retry(Box::new(NeverRetry))
                    .listener(Box::new(StateRecorder { tx })),
            );
            let task = tokio::spawn(task);
            channel.enable();
            assert_eq!(states.recv().await, Some(ClientState::Disabled));
            assert_eq!(states.recv().await, Some(ClientState::Connecting));

            let mut peer = peers.recv().await.unwrap();
            let mut first = [0u8; 1];
            peer.read_exact(&mut first).await.unwrap();
            Stalled {
                channel,
                task,
                states,
                _peer: peer,
                peers,
                hello_at: Instant::now(),
            }
        }

        /// The production client and server over a real socket
        #[tokio::test]
        async fn tls_client_and_server_exchange_a_request() {
            watchdog(async {
                let (listener, addr) = localhost_listener().await;
                let (_server, server_task) = TcpServer::from_listener(listener)
                    .tls(server_config(MinTlsVersion::V1_2))
                    .bind(handlers())
                    .await
                    .unwrap();
                tokio::spawn(server_task.run());

                let (tx, mut states) = tokio::sync::mpsc::unbounded_channel();
                let (channel, task) = TcpClient::new(addr.into())
                    .tls(client_config(MinTlsVersion::V1_2))
                    .listener(Box::new(StateRecorder { tx }))
                    .task();
                tokio::spawn(task.run());
                channel.enable();
                // a request sent while the channel is still connecting would fail at once
                while states.recv().await.unwrap() != ClientState::Connected {}

                let result = channel
                    .read_coils(
                        RequestParam::new(UnitId::new(1), NEVER),
                        AddressRange::try_from(7, 2).unwrap(),
                    )
                    .await;
                assert_eq!(
                    result,
                    Err(RequestError::Exception(
                        crate::ExceptionCode::IllegalFunction
                    ))
                );
            })
            .await;
        }

        #[tokio::test(start_paused = true)]
        async fn a_stalled_handshake_fails_the_connection_attempt_after_the_timeout() {
            watchdog(async {
                let mut stalled = stalled_handshake().await;

                assert_eq!(
                    stalled.states.recv().await,
                    Some(ClientState::WaitAfterFailedConnect(NEVER))
                );
                // the client's timer started before it sent the ClientHello, and no time had
                // passed since
                assert_eq!(stalled.hello_at.elapsed(), TLS_HANDSHAKE_TIMEOUT);
            })
            .await;
        }

        // catches a request held until the attempt ends, and an attempt that a request restarts
        #[tokio::test(start_paused = true)]
        async fn requests_fail_at_once_during_a_stalled_handshake_which_goes_on() {
            watchdog(async {
                let mut stalled = stalled_handshake().await;
                tokio::time::sleep(Duration::from_secs(1)).await;
                let requested_at = Instant::now();

                let result = stalled
                    .channel
                    .read_coils(
                        RequestParam::new(UnitId::new(1), NEVER),
                        AddressRange::try_from(7, 2).unwrap(),
                    )
                    .await;

                assert_eq!(result, Err(RequestError::NoConnection));
                assert_eq!(requested_at.elapsed(), Duration::ZERO);

                // the one attempt ends when it would have without the request
                assert_eq!(
                    stalled.states.recv().await,
                    Some(ClientState::WaitAfterFailedConnect(NEVER))
                );
                assert_eq!(stalled.hello_at.elapsed(), TLS_HANDSHAKE_TIMEOUT);
                assert!(stalled.peers.is_empty());
            })
            .await;
        }

        #[tokio::test(start_paused = true)]
        async fn disabling_the_channel_abandons_a_stalled_handshake() {
            watchdog(async {
                let mut stalled = stalled_handshake().await;

                stalled.channel.disable();

                assert_eq!(stalled.states.recv().await, Some(ClientState::Disabled));
                assert_eq!(stalled.hello_at.elapsed(), Duration::ZERO);
            })
            .await;
        }

        #[tokio::test(start_paused = true)]
        async fn dropping_every_handle_ends_the_task_during_a_stalled_handshake() {
            watchdog(async {
                let mut stalled = stalled_handshake().await;

                drop(stalled.channel);

                stalled.task.await.unwrap();
                assert_eq!(stalled.states.recv().await, Some(ClientState::Shutdown));
                assert_eq!(stalled.hello_at.elapsed(), Duration::ZERO);
            })
            .await;
        }

        /// Complete the handshake over `pipe` as the server a channel with [`client_config`]
        /// expects
        pub(super) async fn accept(
            pipe: tokio::io::DuplexStream,
        ) -> tokio_rustls::server::TlsStream<tokio::io::DuplexStream> {
            let server = sfio_rustls_config::server::self_signed(
                both_versions(),
                &cert("entity2_cert.pem"),
                &cert("entity1_cert.pem"),
                &cert("entity1_key.pem"),
                None,
            )
            .unwrap();
            tokio_rustls::TlsAcceptor::from(std::sync::Arc::new(server))
                .accept(pipe)
                .await
                .unwrap()
        }

        #[tokio::test(start_paused = true)]
        async fn a_failed_handshake_waits_as_a_failed_connect_and_a_completed_one_resets_the_retry()
        {
            watchdog(check(
                Transport::Tls,
                &[
                    Outcome::HandshakeFails,
                    Outcome::Connected(Ending::PeerCloses),
                ],
            ))
            .await;
        }
    }
}
