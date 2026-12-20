// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::num::NonZeroUsize;
use std::sync::Arc;

use tokio::net::TcpListener;
use tokio::task::JoinSet;
use tokio_util::sync::DropGuard;
use tracing::Instrument;

use crate::common::phys::{PhysLayer, Socket};
use crate::decode::DecodeLevel;
use crate::server::control::{pair, ServerObserver};
use crate::server::handler::{RequestHandler, ServerHandlerMap};
use crate::server::task::{AuthorizationType, SessionTask};
use crate::server::{AddressFilter, ServerHandle};
use crate::tcp::accept::{Acceptor, Listen};

pub(crate) enum TcpServerConnectionHandler {
    Tcp,
    #[cfg(feature = "enable-tls")]
    Tls(
        crate::tcp::tls::TlsServerConfig,
        Option<std::sync::Arc<dyn crate::server::AuthorizationHandler>>,
    ),
}

impl TcpServerConnectionHandler {
    /// The session layer for the connection from `addr`, or `None` if it's refused
    async fn handle<S: Socket>(
        &self,
        socket: S,
        addr: SocketAddr,
    ) -> Option<(PhysLayer, AuthorizationType)> {
        match (self, addr) {
            (Self::Tcp, _) => Some((socket.into_phys(), AuthorizationType::None)),
            #[cfg(feature = "enable-tls")]
            (Self::Tls(config, auth_handler), addr) => {
                match config.handle_connection(socket, auth_handler.clone()).await {
                    Ok(session) => {
                        tracing::info!("completed TLS handshake");
                        Some(session)
                    }
                    Err(err) => {
                        tracing::warn!("error from {}: {}", addr, err);
                        None
                    }
                }
            }
        }
    }
}

/// Create a server handle and the task that serves `listener`, which observes the handle
pub(crate) fn new_server<T: RequestHandler, L: Listen>(
    max_sessions: usize,
    listener: L,
    handlers: ServerHandlerMap<T>,
    connection_handler: TcpServerConnectionHandler,
    filter: AddressFilter,
    decode: DecodeLevel,
) -> (ServerHandle, ServerTask<T, L>) {
    let (handle, control) = pair(decode);
    let task = ServerTask {
        acceptor: Acceptor::new(listener),
        connection_handler,
        filter,
        sessions: Sessions::new(max_sessions, handlers, control),
    };
    (handle, task)
}

pub(crate) struct ServerTask<T: RequestHandler, L = TcpListener> {
    acceptor: Acceptor<L>,
    connection_handler: TcpServerConnectionHandler,
    filter: AddressFilter,
    sessions: Sessions<T>,
}

impl<T, L> ServerTask<T, L>
where
    T: RequestHandler,
    L: Listen,
{
    /// Run until the handle is dropped or shutdown is requested. The sessions end with the task.
    pub(crate) async fn run(&mut self) {
        loop {
            let Some((socket, addr)) = self
                .sessions
                .control
                .until_stopped(self.acceptor.accept())
                .await
            else {
                return;
            };

            if !self.filter.matches(addr.ip()) {
                tracing::warn!(
                    "IP address {:?} does not match filter {:?}, closing connection",
                    addr.ip(),
                    self.filter
                );
                continue;
            }

            socket.set_nodelay();

            // A TLS handshake runs here, before the connection becomes a session, so only a
            // completed handshake can displace a session. Each handshake is limited to
            // TLS_HANDSHAKE_TIMEOUT.
            //
            // Handshakes run one at a time on purpose; don't replace this with a pool of
            // concurrent handshakes. A Modbus server typically has a handful of known clients,
            // and while more slots could reduce how long a connection waits, no number of them
            // guarantees availability when handshakes arrive faster than the server can complete
            // them. One at a time gives:
            // - the tightest bound on what handshakes cost: one in progress, with every other
            //   connection left in the listener's backlog, outside the library
            // - established sessions are served throughout, even while a handshake stalls
            // - because of the timeout, a peer that stalls its handshake delays the next
            //   connection by at most TLS_HANDSHAKE_TIMEOUT
            // A future version may make the number of simultaneous handshakes configurable; until
            // then, it stays one.
            let Some(admitted) = self
                .sessions
                .control
                .until_stopped(self.connection_handler.handle(socket, addr))
                .await
            else {
                return;
            };

            if let Some((phys, auth)) = admitted {
                self.sessions.start(phys, auth, addr);
            }
        }
    }
}

/// The server's sessions, and what a new session starts with
struct Sessions<T: RequestHandler> {
    /// shared by every session
    handlers: Arc<ServerHandlerMap<T>>,
    /// the handle's stop, and the level a session steps with; each session observes the level
    /// and a stop of its own under this one
    control: ServerObserver,
    max_sessions: NonZeroUsize,
    next_id: u128,
    /// the sessions admitted and not yet seen to end, oldest first, which the maximum counts;
    /// dropping an entry's guard stops its session
    ///
    /// Declared before `tasks`, so dropping the sessions stops every session before their tasks
    /// are aborted.
    admitted: BTreeMap<u128, DropGuard>,
    /// every session's task, which returns the session's id; dropping it aborts them
    tasks: JoinSet<u128>,
}

impl<T> Sessions<T>
where
    T: RequestHandler,
{
    fn new(max_sessions: usize, handlers: ServerHandlerMap<T>, control: ServerObserver) -> Self {
        let max_sessions = NonZeroUsize::new(max_sessions).unwrap_or_else(|| {
            tracing::warn!("Max sessions to 0, defaulting to 1");
            NonZeroUsize::MIN
        });
        Self {
            handlers: Arc::new(handlers),
            control,
            max_sessions,
            next_id: 0,
            admitted: BTreeMap::new(),
            tasks: JoinSet::new(),
        }
    }

    /// Start a session over `phys`, ending the oldest if the server is full
    ///
    /// The sessions whose end has been seen are forgotten before anyone is evicted, so they don't
    /// count.
    fn start(&mut self, mut phys: PhysLayer, auth: AuthorizationType, addr: SocketAddr) {
        let id = self.next_id;
        self.next_id = id.wrapping_add(1);
        tracing::info!(
            "accepted connection from: {} - assigned session id: {}",
            addr,
            id
        );

        self.forget_ended();
        if self.admitted.len() >= self.max_sessions.get() {
            // dropping its guard stops the session at its next write or wait
            if let Some((oldest, _stop)) = self.admitted.pop_first() {
                tracing::warn!(
                    "exceeded max connections, closing oldest session: {}",
                    oldest
                );
            }
        }

        let (stop, control) = self.control.session();
        let mut task = SessionTask::tcp(self.handlers.clone(), auth, control);
        let session = async move {
            task.run(&mut phys).await;
            tracing::info!("session shutdown");
            id
        };
        let session =
            session.instrument(tracing::info_span!("Session", "id" = ?id, "remote" = ?addr));
        self.tasks.spawn(session);
        self.admitted.insert(id, stop);
    }

    /// Forget every session whose task has ended
    ///
    /// An evicted session's id was removed when it was evicted, so its result, when it comes, is
    /// a no-op.
    fn forget_ended(&mut self) {
        while let Some(ended) = self.tasks.try_join_next() {
            if let Ok(id) = ended {
                self.admitted.remove(&id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::test_support::{decode_every_layer, mbap, watchdog, Stop};
    use crate::server::create_tcp_server_task;
    use crate::tcp::accept::test_util::{
        expect_attempt_gaps, Fault, FaultyListener, Peers, RESET, UNKNOWN,
    };
    use crate::tcp::accept::ACCEPT_ERROR_DELAY;
    use crate::UnitId;
    use std::net::{IpAddr, Ipv4Addr};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

    /// Bounds how long a test will hang if shutdown stops being immediate
    const TEST_TIMEOUT: Duration = Duration::from_secs(5);

    /// Read two coils from unit 1, which the default handler answers with an exception
    const READ_COILS: [u8; 12] = [0, 1, 0, 0, 0, 6, 1, 1, 0, 7, 0, 2];
    /// The answer to [`READ_COILS`]: exception 0x01, illegal function
    const ILLEGAL_FUNCTION: [u8; 9] = [0, 1, 0, 0, 0, 3, 1, 0x81, 0x01];
    /// [`READ_COILS`] with a protocol identifier other than Modbus, which ends the session
    const UNKNOWN_PROTOCOL: [u8; 12] = [0, 1, 0xCA, 0xFE, 0, 6, 1, 1, 0, 7, 0, 2];

    struct DefaultHandler;
    impl RequestHandler for DefaultHandler {}

    fn handlers() -> ServerHandlerMap<DefaultHandler> {
        ServerHandlerMap::single(UnitId::new(1), DefaultHandler.wrap())
    }

    /// Send [`READ_COILS`] and return the response
    async fn read_coils<S: AsyncRead + AsyncWrite + Unpin>(client: &mut S) -> [u8; 9] {
        client.write_all(&READ_COILS).await.unwrap();
        let mut response = [0u8; 9];
        client.read_exact(&mut response).await.unwrap();
        response
    }

    /// Spawn a plain TCP server on `listener` with one session
    fn spawn_server_on(
        listener: FaultyListener,
    ) -> (crate::server::ServerHandle, tokio::task::JoinHandle<()>) {
        spawn_server_for(
            1,
            listener,
            TcpServerConnectionHandler::Tcp,
            AddressFilter::Any,
            handlers(),
        )
    }

    /// Spawn a server for `handlers` with up to `max_sessions` on `listener` that admits the peers
    /// `filter` matches, wired by [`new_server`] and run by `ServerTask::run`
    fn spawn_server_for<T: RequestHandler>(
        max_sessions: usize,
        listener: FaultyListener,
        connection_handler: TcpServerConnectionHandler,
        filter: AddressFilter,
        handlers: ServerHandlerMap<T>,
    ) -> (crate::server::ServerHandle, tokio::task::JoinHandle<()>) {
        let (handle, task) = new_server(
            max_sessions,
            listener,
            handlers,
            connection_handler,
            filter,
            DecodeLevel::nothing(),
        );
        let task = crate::server::ServerTask::memory(task);
        (handle, tokio::spawn(task.run()))
    }

    /// Read `peer` until the other end closes it
    async fn read_to_close<S: AsyncRead + Unpin>(peer: &mut S) -> Vec<u8> {
        let mut received = Vec::new();
        peer.read_to_end(&mut received).await.unwrap();
        received
    }

    /// A descriptor-limit error, retried after the delay
    #[cfg(unix)]
    const EMFILE: Fault = Fault::Os(24);
    #[cfg(windows)]
    const EMFILE: Fault = Fault::Os(10024);
    #[cfg(not(any(unix, windows)))]
    const EMFILE: Fault = UNKNOWN;

    fn spawn_server() -> (
        crate::server::ServerHandle,
        tokio::task::JoinHandle<()>,
        SocketAddr,
    ) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let listener = TcpListener::from_std(listener).unwrap();

        let (handle, task) = create_tcp_server_task(
            1,
            listener,
            handlers(),
            AddressFilter::Any,
            DecodeLevel::nothing(),
        );

        (handle, tokio::spawn(task.run()), addr)
    }

    /// The production server over real sockets
    #[tokio::test]
    async fn shutdown_terminates_an_established_session_over_tcp() {
        crate::common::test_support::watchdog(async {
            let (handle, task, addr) = spawn_server();

            let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
            // exchanging a frame proves the session task is running before we shut it down; otherwise
            // the connection could still be sitting in the accept queue and the EOF below would only
            // show that the listener closed. The default handler answers with an exception, which is
            // all we need here -- the reply's contents are irrelevant.
            tokio::time::timeout(TEST_TIMEOUT, read_coils(&mut client))
                .await
                .expect("the server never answered, so the session was not established");

            handle.shutdown();

            // the session drops its socket, which the peer observes as EOF
            let mut buffer = [0u8; 8];
            assert_eq!(
                tokio::time::timeout(TEST_TIMEOUT, client.read(&mut buffer))
                    .await
                    .expect("shutdown did not terminate the session")
                    .unwrap(),
                0
            );
            tokio::time::timeout(TEST_TIMEOUT, task)
                .await
                .unwrap()
                .unwrap();

            // the handle outlived the task it terminated
            handle.shutdown();
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_or_dropping_the_handle_ends_every_session() {
        watchdog(async {
            for stop in Stop::ALL {
                let (listener, mut peers) = FaultyListener::new(&[]);
                let (handle, task) = spawn_server_for(
                    2,
                    listener,
                    TcpServerConnectionHandler::Tcp,
                    AddressFilter::Any,
                    handlers(),
                );
                let (mut first, _) = peers.connect();
                assert_eq!(read_coils(&mut first).await, ILLEGAL_FUNCTION);
                let (mut second, _) = peers.connect();
                assert_eq!(read_coils(&mut second).await, ILLEGAL_FUNCTION);

                let _handle = stop.apply(handle);
                task.await.unwrap();
                assert_eq!(read_to_close(&mut first).await, [], "{stop:?}");
                assert_eq!(read_to_close(&mut second).await, [], "{stop:?}");
            }
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_session_ended_by_a_bad_frame_frees_its_slot_for_the_next_connection() {
        watchdog(async {
            let (listener, mut peers) = FaultyListener::new(&[]);
            let (_handle, _task) = spawn_server_for(
                2,
                listener,
                TcpServerConnectionHandler::Tcp,
                AddressFilter::Any,
                handlers(),
            );
            let (mut first, _) = peers.connect();
            assert_eq!(read_coils(&mut first).await, ILLEGAL_FUNCTION);

            let (mut bad, _) = peers.connect();
            bad.write_all(&UNKNOWN_PROTOCOL).await.unwrap();
            assert_eq!(read_to_close(&mut bad).await, []);

            // fills the freed slot rather than displacing the first session
            let (mut next, _) = peers.connect();
            assert_eq!(read_coils(&mut next).await, ILLEGAL_FUNCTION);
            assert_eq!(read_coils(&mut first).await, ILLEGAL_FUNCTION);
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn accepts_after_accept_errors() {
        watchdog(async {
            let (listener, mut peers) = FaultyListener::new(&[EMFILE, RESET, UNKNOWN]);
            let (mut client, addr) = peers.connect();
            let (handle, task) = spawn_server_on(listener);

            expect_attempt_gaps(
                &mut peers.attempts,
                &[ACCEPT_ERROR_DELAY, Duration::ZERO, ACCEPT_ERROR_DELAY],
            )
            .await;
            peers.accepts(addr).await;
            assert_eq!(read_coils(&mut client).await, ILLEGAL_FUNCTION);
            assert!(!task.is_finished());

            handle.shutdown();
            task.await.unwrap();
        })
        .await;
    }

    // catches a wait for the stop that a new level ends, which would stop the server, and an
    // accept whose delay a wakeup restarts
    #[tokio::test(start_paused = true)]
    async fn a_new_level_during_the_accept_error_delay_keeps_its_deadline() {
        watchdog(async {
            let (listener, mut peers) = FaultyListener::new(&[UNKNOWN]);
            let (mut handle, _task) = spawn_server_on(listener);

            let failed_at = peers.attempts.recv().await.unwrap();
            // wakes the server during the delay
            tokio::time::advance(Duration::from_millis(300)).await;
            handle.set_decode_level(decode_every_layer()).await.unwrap();

            let retried_at = peers.attempts.recv().await.unwrap();
            assert_eq!(retried_at.duration_since(failed_at), ACCEPT_ERROR_DELAY);
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_or_dropping_the_handle_during_the_accept_error_delay_stops_the_server() {
        watchdog(async {
            for stop in Stop::ALL {
                let (listener, mut peers) = FaultyListener::new(&[UNKNOWN]);
                let (handle, task) = spawn_server_on(listener);

                let failed_at = peers.attempts.recv().await.unwrap();
                tokio::time::advance(Duration::from_millis(500)).await;
                assert!(!task.is_finished(), "{stop:?}");

                let _handle = stop.apply(handle);
                task.await.unwrap();
                assert!(failed_at.elapsed() < ACCEPT_ERROR_DELAY, "{stop:?}");
                assert_eq!(peers.attempts.recv().await, None, "{stop:?}");
            }
        })
        .await;
    }

    #[tokio::test]
    async fn dropping_the_handle_during_connection_errors_stops_the_server() {
        static RESETS: [Fault; 1000] = [RESET; 1000];
        watchdog(async {
            let (listener, mut peers) = FaultyListener::new(&RESETS);
            let (handle, task) = spawn_server_on(listener);

            peers.attempts.recv().await.unwrap();
            drop(handle);
            task.await.unwrap();
            let mut count = 1;
            while peers.attempts.recv().await.is_some() {
                count += 1;
            }
            assert!(count < RESETS.len(), "{count}");
        })
        .await;
    }

    /// The address that [`admits_one_address`] admits
    const ADMITTED: Ipv4Addr = Ipv4Addr::LOCALHOST;
    /// An address that [`admits_one_address`] refuses
    const REFUSED: Ipv4Addr = Ipv4Addr::new(192, 168, 0, 9);

    /// A filter that admits only [`ADMITTED`]
    fn admits_one_address() -> AddressFilter {
        AddressFilter::Exact(IpAddr::V4(ADMITTED))
    }

    /// A plain TCP server with one session, filtered by [`admits_one_address`]
    fn spawn_filtered_server() -> (
        crate::server::ServerHandle,
        tokio::task::JoinHandle<()>,
        Peers,
    ) {
        let (listener, peers) = FaultyListener::new(&[]);
        let (handle, task) = spawn_server_for(
            1,
            listener,
            TcpServerConnectionHandler::Tcp,
            admits_one_address(),
            handlers(),
        );
        (handle, task, peers)
    }

    #[tokio::test(start_paused = true)]
    async fn a_peer_the_filter_refuses_is_closed_without_an_answer() {
        watchdog(async {
            let (_handle, _task, mut peers) = spawn_filtered_server();
            let (mut refused, _) = peers.connect_from(REFUSED.into());
            refused.write_all(&READ_COILS).await.unwrap();
            assert_eq!(read_to_close(&mut refused).await, []);

            let (mut admitted, _) = peers.connect_from(ADMITTED.into());
            assert_eq!(read_coils(&mut admitted).await, ILLEGAL_FUNCTION);
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_peer_the_filter_refuses_doesnt_displace_a_session() {
        watchdog(async {
            let (_handle, _task, mut peers) = spawn_filtered_server();
            let (mut admitted, _) = peers.connect_from(ADMITTED.into());
            assert_eq!(read_coils(&mut admitted).await, ILLEGAL_FUNCTION);

            let (mut refused, _) = peers.connect_from(REFUSED.into());
            refused.write_all(&READ_COILS).await.unwrap();
            assert_eq!(read_to_close(&mut refused).await, []);

            assert_eq!(read_coils(&mut admitted).await, ILLEGAL_FUNCTION);
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn an_ipv4_filter_admits_the_ipv4_mapped_form_of_its_address() {
        // how a dual-stack listener, bound to [::], reports an IPv4 peer
        let mapped = IpAddr::V6(ADMITTED.to_ipv6_mapped());
        watchdog(async {
            let (_handle, _task, mut peers) = spawn_filtered_server();
            let (mut admitted, _) = peers.connect_from(mapped);
            assert_eq!(read_coils(&mut admitted).await, ILLEGAL_FUNCTION);
        })
        .await;
    }

    /// The size of the pipe under a session started by [`start_a_blocked_session`]
    const PIPE: usize = 4;

    /// Up to `max_sessions` sessions, and the handle, which keeps them from stopping
    fn sessions(max_sessions: usize) -> (ServerHandle, Sessions<DefaultHandler>) {
        sessions_of(max_sessions, handlers())
    }

    /// Up to `max_sessions` sessions serving `handlers`, and the handle, which keeps them from
    /// stopping
    fn sessions_of<T: RequestHandler>(
        max_sessions: usize,
        handlers: ServerHandlerMap<T>,
    ) -> (ServerHandle, Sessions<T>) {
        let (handle, control) = pair(DecodeLevel::nothing());
        (handle, Sessions::new(max_sessions, handlers, control))
    }

    /// Start a session over a pipe of [`PIPE`] bytes, and return its peer
    fn duplex_session<T: RequestHandler>(sessions: &mut Sessions<T>) -> tokio::io::DuplexStream {
        duplex_session_of(sessions, PIPE)
    }

    /// Start a session over a pipe of `size` bytes, and return its peer
    fn duplex_session_of<T: RequestHandler>(
        sessions: &mut Sessions<T>,
        size: usize,
    ) -> tokio::io::DuplexStream {
        let (local, peer) = tokio::io::duplex(size);
        let addr = SocketAddr::from(([127, 0, 0, 1], 502));
        sessions.start(PhysLayer::new_duplex(local), AuthorizationType::None, addr);
        peer
    }

    /// Start a session and leave it blocked writing its answer to [`READ_COILS`]
    ///
    /// The answer doesn't fit in the pipe, and the peer reads one byte of it, which shows that
    /// the session got to the write. Returns the peer and that byte.
    async fn start_a_blocked_session(
        sessions: &mut Sessions<DefaultHandler>,
    ) -> (tokio::io::DuplexStream, u8) {
        let mut peer = duplex_session(sessions);
        peer.write_all(&READ_COILS).await.unwrap();
        let mut first = [0u8; 1];
        peer.read_exact(&mut first).await.unwrap();
        (peer, first[0])
    }

    /// What the peer of a session blocked by [`start_a_blocked_session`] receives if the session
    /// ends without writing anything more
    async fn received_by_a_blocked_session(
        peer: &mut tokio::io::DuplexStream,
        first: u8,
    ) -> Vec<u8> {
        let mut received = vec![first];
        received.extend(read_to_close(peer).await);
        received
    }

    #[tokio::test]
    async fn an_evicted_session_ends_while_its_write_is_pending() {
        watchdog(async {
            let (_handle, mut sessions) = sessions(1);
            let (mut evicted, first) = start_a_blocked_session(&mut sessions).await;

            let mut newer = duplex_session(&mut sessions);

            assert_eq!(
                received_by_a_blocked_session(&mut evicted, first).await,
                ILLEGAL_FUNCTION[..PIPE]
            );
            assert_eq!(read_coils(&mut newer).await, ILLEGAL_FUNCTION);
        })
        .await;
    }

    #[tokio::test]
    async fn dropping_the_sessions_ends_a_session_whose_write_is_pending() {
        watchdog(async {
            let (_handle, mut sessions) = sessions(1);
            let (mut peer, first) = start_a_blocked_session(&mut sessions).await;

            drop(sessions);

            assert_eq!(
                received_by_a_blocked_session(&mut peer, first).await,
                ILLEGAL_FUNCTION[..PIPE]
            );
        })
        .await;
    }

    // catches a session whose stop isn't under the server's, which a shutdown then reaches only
    // once the accept loop ends and drops the sessions
    #[tokio::test(start_paused = true)]
    async fn a_session_started_after_a_shutdown_ends_at_once() {
        watchdog(async {
            let (handle, mut sessions) = sessions(1);
            handle.shutdown();

            let mut peer = duplex_session(&mut sessions);
            // the paused clock only moves to the timeout once nothing else can run
            let received = tokio::time::timeout(TEST_TIMEOUT, read_to_close(&mut peer)).await;
            assert_eq!(received.ok(), Some(Vec::new()));
        })
        .await;
    }

    /// A read of the coil at 7 from `unit`
    fn read_one_coil(unit: u8) -> Vec<u8> {
        mbap(1, unit, &[0x01, 0x00, 0x07, 0x00, 0x01])
    }

    /// The answer to [`read_one_coil`] from a [`HeldReads`]: the coil is on
    fn coil_on(unit: u8) -> Vec<u8> {
        mbap(1, unit, &[0x01, 0x01, 0x01])
    }

    /// Send [`read_one_coil`] to `unit` and check the answer from a [`HeldReads`]
    async fn expect_coil_on(peer: &mut tokio::io::DuplexStream, unit: u8) {
        peer.write_all(&read_one_coil(unit)).await.unwrap();
        let mut answer = vec![0u8; coil_on(unit).len()];
        peer.read_exact(&mut answer).await.unwrap();
        assert_eq!(answer, coil_on(unit));
    }

    /// Answers every coil read with the coil on, and holds the first: it tells the [`Hold`] that
    /// the read started, then waits until the [`Hold`] releases it or is dropped
    ///
    /// The wait blocks its worker, so a test that holds a read needs a second one.
    struct HeldReads {
        reads: Arc<AtomicUsize>,
        started: tokio::sync::mpsc::UnboundedSender<()>,
        release: std::sync::mpsc::Receiver<()>,
    }

    /// The test's end of a [`HeldReads`]
    struct Hold {
        reads: Arc<AtomicUsize>,
        started: tokio::sync::mpsc::UnboundedReceiver<()>,
        release: std::sync::mpsc::Sender<()>,
    }

    impl HeldReads {
        fn new() -> (Self, Hold) {
            let reads = Arc::new(AtomicUsize::new(0));
            let (started, started_rx) = tokio::sync::mpsc::unbounded_channel();
            let (release_tx, release) = std::sync::mpsc::channel();
            let handler = Self {
                reads: reads.clone(),
                started,
                release,
            };
            let hold = Hold {
                reads,
                started: started_rx,
                release: release_tx,
            };
            (handler, hold)
        }
    }

    impl RequestHandler for HeldReads {
        fn read_coil(&self, _address: u16) -> Result<bool, crate::ExceptionCode> {
            let first = self.reads.fetch_add(1, Ordering::SeqCst) == 0;
            // a read nothing holds, because the hold is gone, answers at once
            if first && self.started.send(()).is_ok() {
                // an error means the hold is gone
                let _released = self.release.recv();
            }
            Ok(true)
        }
    }

    /// How a test stops a session that is inside a handler
    #[derive(Clone, Copy, Debug)]
    enum StopInAHandler {
        /// a new session evicts it
        Evict,
        /// the sessions are dropped, as when the accept loop ends
        DropTheSessions,
    }

    /// Stop a session that has several requests buffered while it handles the first, and return
    /// how many its handler saw and the bytes it answered
    ///
    /// The peer closes its side once the requests are written, so a session that isn't stopped
    /// answers them all and ends at once.
    async fn stop_in_a_handler(how: StopInAHandler) -> (usize, Vec<u8>) {
        let (handler, mut hold) = HeldReads::new();
        let (_handle, mut sessions) =
            sessions_of(1, ServerHandlerMap::single(UnitId::new(1), handler.wrap()));
        // the pipe holds every request and every answer
        let mut peer = duplex_session_of(&mut sessions, 1024);
        peer.write_all(&read_one_coil(1).repeat(8)).await.unwrap();
        peer.shutdown().await.unwrap();
        hold.started.recv().await.unwrap();

        // the newer session's peer stays open and quiet
        let _newer = match how {
            StopInAHandler::Evict => Some(duplex_session(&mut sessions)),
            StopInAHandler::DropTheSessions => {
                drop(sessions);
                None
            }
        };
        hold.release.send(()).unwrap();

        let answered = read_to_close(&mut peer).await;
        (hold.reads.load(Ordering::SeqCst), answered)
    }

    // catches an eviction that doesn't reach the session's stop, as an abort alone, which a
    // session mid-poll on another worker sees only once it waits, and a session that observes
    // the server's stop instead of its own
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_session_evicted_in_a_handler_handles_and_answers_nothing_more() {
        let stopped = watchdog(stop_in_a_handler(StopInAHandler::Evict)).await;
        assert_eq!(stopped, (1, Vec::new()));
    }

    // catches sessions that only the abort of the dropped tasks ends, as when the map holds a
    // bare token, which dropping doesn't cancel
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_session_whose_sessions_are_dropped_in_a_handler_handles_and_answers_nothing_more() {
        let stopped = watchdog(stop_in_a_handler(StopInAHandler::DropTheSessions)).await;
        assert_eq!(stopped, (1, Vec::new()));
    }

    /// Forget the sessions whose end has been seen, until no more than `live` are left
    ///
    /// A session's peer sees it end before its task does, so this waits for the tasks.
    async fn forget_all_but(sessions: &mut Sessions<HeldReads>, live: usize) {
        sessions.forget_ended();
        while sessions.admitted.len() > live {
            tokio::task::yield_now().await;
            sessions.forget_ended();
        }
    }

    // catches admission that counts the sessions' tasks instead of the sessions admitted: an
    // evicted session that is still in a handler keeps its task, which would then count against
    // the newest sessions and evict one of them
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_evicted_session_still_in_a_handler_doesnt_count_against_the_maximum() {
        watchdog(async {
            let (held, mut hold) = HeldReads::new();
            // nothing holds unit 2's reads
            let (free, _) = HeldReads::new();
            let mut handlers = ServerHandlerMap::single(UnitId::new(1), held.wrap());
            handlers.add(UnitId::new(2), free.wrap());
            let (_handle, mut sessions) = sessions_of(2, handlers);

            let mut evicted = duplex_session(&mut sessions);
            evicted.write_all(&read_one_coil(1)).await.unwrap();
            hold.started.recv().await.unwrap();
            let mut closed = duplex_session(&mut sessions);
            expect_coil_on(&mut closed, 2).await;
            let mut older = duplex_session(&mut sessions);
            expect_coil_on(&mut older, 2).await;

            closed.shutdown().await.unwrap();
            assert_eq!(read_to_close(&mut closed).await, []);
            forget_all_but(&mut sessions, 1).await;

            let mut newer = duplex_session(&mut sessions);
            expect_coil_on(&mut older, 2).await;
            expect_coil_on(&mut newer, 2).await;
            hold.release.send(()).unwrap();
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_maximum_of_zero_sessions_admits_one() {
        watchdog(admission::check_sessions(
            0,
            &[
                admission::Op::Open,
                admission::Op::Open,
                admission::Op::Open,
            ],
        ))
        .await;
    }

    /// Sessions against a model of admission: the newest session wins, and a close frees a slot
    mod admission {
        use std::collections::VecDeque;

        use proptest::prelude::*;
        use proptest::sample::Index;
        use tokio::io::DuplexStream;

        use super::*;
        use crate::common::test_support::run_paused;

        /// Something that happens to a server's sessions
        #[derive(Clone, Debug)]
        pub(super) enum Op {
            /// A new session starts
            Open,
            /// The live session at this position, oldest first, closes
            Close(Index),
        }

        fn ops() -> impl Strategy<Value = Vec<Op>> {
            let op = prop_oneof![
                2 => Just(Op::Open),
                1 => any::<Index>().prop_map(Op::Close),
            ];
            prop::collection::vec(op, 0..=32)
        }

        /// The sessions a server should have, each represented by its peer
        struct Model {
            /// zero is treated as one
            max: usize,
            /// oldest first
            live: VecDeque<DuplexStream>,
            /// evicted or closed
            ended: Vec<DuplexStream>,
        }

        impl Model {
            fn new(max_sessions: usize) -> Self {
                Self {
                    max: max_sessions.max(1),
                    live: VecDeque::new(),
                    ended: Vec::new(),
                }
            }

            /// Admit a session, evicting the oldest if the server is full
            fn open(&mut self, session: DuplexStream) {
                if self.live.len() >= self.max {
                    self.ended.extend(self.live.pop_front());
                }
                self.live.push_back(session);
            }

            /// End the live session at `index`, if there is one, and return it
            fn close(&mut self, index: &Index) -> Option<&mut DuplexStream> {
                if self.live.is_empty() {
                    return None;
                }
                let session = self.live.remove(index.index(self.live.len()))?;
                self.ended.push(session);
                self.ended.last_mut()
            }
        }

        /// A live session's peer is answered, an ended session's peer reads the close
        async fn expect_served(model: &mut Model) {
            for peer in &mut model.live {
                assert_eq!(read_coils(peer).await, ILLEGAL_FUNCTION);
            }
            for peer in &mut model.ended {
                // the paused clock only moves to the timeout once nothing else can run
                let received = tokio::time::timeout(TEST_TIMEOUT, read_to_close(peer)).await;
                assert_eq!(received.ok(), Some(Vec::new()));
            }
        }

        /// Close a session from its peer, and return once the session has ended
        async fn close(peer: &mut DuplexStream) {
            peer.shutdown().await.unwrap();
            // a session's task ends in the poll that drops its socket
            assert_eq!(read_to_close(peer).await, []);
        }

        /// Apply `ops` to [`Sessions`] over pipes and to the model, and compare them after each
        pub(super) async fn check_sessions(max_sessions: usize, ops: &[Op]) {
            let (_handle, mut sessions) = sessions(max_sessions);
            let mut model = Model::new(max_sessions);
            for op in ops {
                match op {
                    Op::Open => model.open(duplex_session(&mut sessions)),
                    Op::Close(index) => {
                        if let Some(peer) = model.close(index) {
                            close(peer).await;
                        }
                    }
                }
                expect_served(&mut model).await;
            }

            // dropping the sessions ends every session
            drop(sessions);
            model.ended.extend(std::mem::take(&mut model.live));
            expect_served(&mut model).await;
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(64))]

            #[test]
            fn the_newest_sessions_are_served_until_they_close(
                max_sessions in 0usize..=4,
                ops in ops(),
            ) {
                run_paused(check_sessions(max_sessions, &ops));
            }
        }
    }

    #[cfg(feature = "enable-tls")]
    mod tls {
        use super::*;
        use crate::common::function::FunctionCode;
        use crate::server::handler::test_util::{Check, Recorder, Target};
        use crate::server::AuthorizationHandler;
        use crate::tcp::tls::test_util::{
            authority_server, both_versions, handshake_as_client, handshake_with, operator,
            server_config, without_a_role, ROLE,
        };
        use crate::tcp::tls::{MinTlsVersion, TLS_HANDSHAKE_TIMEOUT};
        use crate::AddressRange;
        use std::sync::Arc;
        use tokio::io::DuplexStream;
        use tokio::time::Instant;
        use tokio_rustls::rustls;

        /// Answers coil and holding register reads from the address itself: odd coils are on,
        /// holding registers hold their address
        struct Values;

        impl RequestHandler for Values {
            fn read_coil(&self, address: u16) -> Result<bool, crate::ExceptionCode> {
                Ok(address % 2 == 1)
            }

            fn read_holding_register(&self, address: u16) -> Result<u16, crate::ExceptionCode> {
                Ok(address)
            }
        }

        struct Server {
            handle: crate::server::ServerHandle,
            task: tokio::task::JoinHandle<()>,
            peers: Peers,
        }

        /// A TLS server with one session, over in-memory connections
        fn spawn_tls_server() -> Server {
            spawn_tls_server_with(AddressFilter::Any)
        }

        /// A TLS server with one session that admits the peers `filter` matches
        fn spawn_tls_server_with(filter: AddressFilter) -> Server {
            let (listener, peers) = FaultyListener::new(&[]);
            let (handle, task) = spawn_server_for(
                1,
                listener,
                TcpServerConnectionHandler::Tls(server_config(MinTlsVersion::V1_2), None),
                filter,
                handlers(),
            );
            Server {
                handle,
                task,
                peers,
            }
        }

        impl Server {
            /// Connect a peer from 127.0.0.1, and return it once the server has accepted it,
            /// with when it did
            async fn connect(&mut self) -> (DuplexStream, Instant) {
                self.connect_from(Ipv4Addr::LOCALHOST.into()).await
            }

            /// Connect a peer from `ip`, and return it once the server has accepted it, with
            /// when it did
            async fn connect_from(&mut self, ip: IpAddr) -> (DuplexStream, Instant) {
                let (stream, addr) = self.peers.connect_from(ip);
                let accepted_at = self.peers.accepts(addr).await;
                (stream, accepted_at)
            }

            /// Connect a client and complete its handshake
            async fn connect_tls(&mut self) -> tokio_rustls::client::TlsStream<DuplexStream> {
                let (stream, _) = self.connect().await;
                handshake_as_client(stream, both_versions()).await.unwrap()
            }

            /// Connect a client configured by `client` and complete its handshake
            async fn connect_as(
                &mut self,
                client: rustls::ClientConfig,
            ) -> tokio_rustls::client::TlsStream<DuplexStream> {
                let (stream, _) = self.connect().await;
                handshake_with(client, stream).await.unwrap()
            }
        }

        /// A TLS server with one session that checks requests with `authorizer` and answers
        /// them from [`Values`]
        fn spawn_authorizing_server(authorizer: Arc<dyn AuthorizationHandler>) -> Server {
            let (listener, peers) = FaultyListener::new(&[]);
            let (handle, task) = spawn_server_for(
                1,
                listener,
                TcpServerConnectionHandler::Tls(authority_server(), Some(authorizer)),
                AddressFilter::Any,
                ServerHandlerMap::single(UnitId::new(1), Values.wrap()),
            );
            Server {
                handle,
                task,
                peers,
            }
        }

        /// A read of the holding register at 0x10 from unit 1, which [`Values`] answers with 0x10
        const READ_REGISTER: [u8; 12] = [0, 1, 0, 0, 0, 6, 1, 3, 0, 0x10, 0, 1];
        /// The answer to [`READ_REGISTER`]
        const REGISTER: [u8; 11] = [0, 1, 0, 0, 0, 5, 1, 3, 2, 0, 0x10];

        /// Send [`READ_REGISTER`] and return the response
        async fn read_register<S: AsyncRead + AsyncWrite + Unpin>(client: &mut S) -> [u8; 11] {
            client.write_all(&READ_REGISTER).await.unwrap();
            let mut response = [0u8; 11];
            client.read_exact(&mut response).await.unwrap();
            response
        }

        /// The check of [`READ_REGISTER`] for the role [`ROLE`]
        fn register_check() -> Check {
            Check {
                function: FunctionCode::ReadHoldingRegisters,
                unit: UnitId::new(1),
                target: Target::Range(AddressRange::try_from(0x10, 1).unwrap()),
                role: ROLE.to_string(),
            }
        }

        /// The check of [`READ_COILS`] for the role [`ROLE`]
        fn coils_check() -> Check {
            Check {
                function: FunctionCode::ReadCoils,
                unit: UnitId::new(1),
                target: Target::Range(AddressRange::try_from(7, 2).unwrap()),
                role: ROLE.to_string(),
            }
        }

        #[tokio::test(start_paused = true)]
        async fn the_client_role_reaches_the_authorization_and_a_denied_request_gets_illegal_function(
        ) {
            watchdog(async {
                let (authorizer, checks) = Recorder::denying(&[FunctionCode::ReadCoils]);
                let mut server = spawn_authorizing_server(authorizer);
                let mut client = server.connect_as(operator()).await;

                assert_eq!(read_register(&mut client).await, REGISTER);
                // Values would answer the coils
                assert_eq!(read_coils(&mut client).await, ILLEGAL_FUNCTION);
                assert_eq!(*checks.lock().unwrap(), [register_check(), coils_check()]);
            })
            .await;
        }

        #[tokio::test(start_paused = true)]
        async fn a_client_without_a_role_is_closed_after_its_handshake_and_doesnt_displace_a_session(
        ) {
            watchdog(async {
                let (authorizer, checks) = Recorder::denying(&[]);
                let mut server = spawn_authorizing_server(authorizer);
                let mut client = server.connect_as(operator()).await;
                assert_eq!(read_register(&mut client).await, REGISTER);

                let mut refused = server.connect_as(without_a_role()).await;
                refused.write_all(&READ_REGISTER).await.unwrap();
                // closed without a close_notify, and without an answer
                let mut buffer = [0u8; 1];
                assert_eq!(
                    refused.read(&mut buffer).await.map_err(|err| err.kind()),
                    Err(std::io::ErrorKind::UnexpectedEof)
                );

                assert_eq!(read_register(&mut client).await, REGISTER);
                assert_eq!(
                    *checks.lock().unwrap(),
                    [register_check(), register_check()]
                );
            })
            .await;
        }

        /// The production constructor over real sockets: it gives the server the authorization
        #[tokio::test]
        async fn the_authorizing_tls_server_checks_requests_over_tcp() {
            watchdog(async {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let addr = listener.local_addr().unwrap();
                let (authorizer, checks) = Recorder::denying(&[FunctionCode::ReadCoils]);
                let (_handle, task) = crate::server::create_tls_server_task_with_authz(
                    1,
                    listener,
                    ServerHandlerMap::single(UnitId::new(1), Values.wrap()),
                    authorizer,
                    authority_server(),
                    AddressFilter::Any,
                    DecodeLevel::nothing(),
                );
                tokio::spawn(task.run());

                let socket = tokio::net::TcpStream::connect(addr).await.unwrap();
                let mut client = handshake_with(operator(), socket).await.unwrap();
                // Values would answer the coils
                assert_eq!(read_coils(&mut client).await, ILLEGAL_FUNCTION);
                assert_eq!(*checks.lock().unwrap(), [coils_check()]);
            })
            .await;
        }

        // catches a handshake that a new level ends, or whose timer it restarts
        #[tokio::test(start_paused = true)]
        async fn a_stalled_handshake_ends_after_the_timeout_and_the_next_connection_is_served() {
            watchdog(async {
                let mut server = spawn_tls_server();
                // a peer that never sends its ClientHello
                let (mut stalled, accepted_at) = server.connect().await;

                // a new level halfway through
                tokio::time::sleep(TLS_HANDSHAKE_TIMEOUT / 2).await;
                server
                    .handle
                    .set_decode_level(decode_every_layer())
                    .await
                    .unwrap();

                // the handshake's timer is the only one, so the clock moves straight to it
                assert_eq!(read_to_close(&mut stalled).await, []);
                assert_eq!(accepted_at.elapsed(), TLS_HANDSHAKE_TIMEOUT);

                let mut client = server.connect_tls().await;
                assert_eq!(read_coils(&mut client).await, ILLEGAL_FUNCTION);
            })
            .await;
        }

        #[tokio::test(start_paused = true)]
        async fn a_session_is_served_while_another_connection_stalls_its_handshake() {
            watchdog(async {
                let mut server = spawn_tls_server();
                let mut client = server.connect_tls().await;
                assert_eq!(read_coils(&mut client).await, ILLEGAL_FUNCTION);

                let (mut stalled, accepted_at) = server.connect().await;

                // the stalled handshake has started and can't have ended
                assert_eq!(read_coils(&mut client).await, ILLEGAL_FUNCTION);
                assert_eq!(accepted_at.elapsed(), Duration::ZERO);

                assert_eq!(read_to_close(&mut stalled).await, []);
                assert_eq!(accepted_at.elapsed(), TLS_HANDSHAKE_TIMEOUT);
                assert_eq!(read_coils(&mut client).await, ILLEGAL_FUNCTION);
            })
            .await;
        }

        #[tokio::test(start_paused = true)]
        async fn a_connection_that_fails_its_handshake_doesnt_displace_a_session() {
            watchdog(async {
                let mut server = spawn_tls_server();
                let mut client = server.connect_tls().await;
                assert_eq!(read_coils(&mut client).await, ILLEGAL_FUNCTION);

                // Modbus instead of a ClientHello; the server closes it once the handshake fails
                let (mut plain, accepted_at) = server.connect().await;
                plain.write_all(&READ_COILS).await.unwrap();
                read_to_close(&mut plain).await;
                assert_eq!(accepted_at.elapsed(), Duration::ZERO);

                assert_eq!(read_coils(&mut client).await, ILLEGAL_FUNCTION);
            })
            .await;
        }

        #[tokio::test(start_paused = true)]
        async fn a_peer_the_filter_refuses_is_closed_before_a_handshake() {
            watchdog(async {
                let mut server = spawn_tls_server_with(admits_one_address());
                // a peer that never sends its ClientHello is closed without waiting for one
                let (mut refused, accepted_at) = server.connect_from(REFUSED.into()).await;
                assert_eq!(read_to_close(&mut refused).await, []);
                assert_eq!(accepted_at.elapsed(), Duration::ZERO);

                let mut client = server.connect_tls().await;
                assert_eq!(read_coils(&mut client).await, ILLEGAL_FUNCTION);
            })
            .await;
        }

        #[tokio::test(start_paused = true)]
        async fn a_completed_handshake_displaces_the_oldest_session() {
            watchdog(async {
                let mut server = spawn_tls_server();
                let mut older = server.connect_tls().await;
                assert_eq!(read_coils(&mut older).await, ILLEGAL_FUNCTION);

                let mut newer = server.connect_tls().await;
                assert_eq!(read_coils(&mut newer).await, ILLEGAL_FUNCTION);

                // the older session ended without a close_notify
                let mut buffer = [0u8; 1];
                assert_eq!(
                    older.read(&mut buffer).await.map_err(|err| err.kind()),
                    Err(std::io::ErrorKind::UnexpectedEof)
                );
            })
            .await;
        }

        #[tokio::test(start_paused = true)]
        async fn shutdown_or_dropping_the_handle_during_a_stalled_handshake_stops_the_server() {
            watchdog(async {
                for stop in Stop::ALL {
                    let mut server = spawn_tls_server();
                    let (mut stalled, accepted_at) = server.connect().await;

                    // a new level during the handshake doesn't end it
                    server
                        .handle
                        .set_decode_level(decode_every_layer())
                        .await
                        .unwrap();
                    tokio::task::yield_now().await;
                    assert!(!server.task.is_finished(), "{stop:?}");

                    let _handle = stop.apply(server.handle);
                    server.task.await.unwrap();
                    assert_eq!(accepted_at.elapsed(), Duration::ZERO, "{stop:?}");
                    assert_eq!(read_to_close(&mut stalled).await, [], "{stop:?}");
                }
            })
            .await;
        }
    }
}
