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

/// How a server's connections become sessions: plain TCP, or TLS with or without authorization
pub(crate) enum TcpServerConnectionHandler {
    Tcp,
    #[cfg(feature = "enable-tls")]
    Tls(
        crate::tcp::tls::TlsServerConfig,
        Option<std::sync::Arc<dyn crate::server::AuthorizationHandler>>,
    ),
}

impl TcpServerConnectionHandler {
    /// The span a server's task runs in, which names the address it listens on when it's known
    pub(crate) fn span(&self, listen: Option<SocketAddr>) -> tracing::Span {
        let listen = listen.map(tracing::field::debug);
        match self {
            Self::Tcp => tracing::info_span!("Modbus-Server-TCP", listen),
            #[cfg(feature = "enable-tls")]
            Self::Tls(..) => tracing::info_span!("Modbus-Server-TLS", listen),
        }
    }

    /// What the connections are: plain, TLS, or TLS with authorization
    pub(crate) fn mode(&self) -> &'static str {
        match self {
            Self::Tcp => "plain",
            #[cfg(feature = "enable-tls")]
            Self::Tls(_, None) => "TLS",
            #[cfg(feature = "enable-tls")]
            Self::Tls(_, Some(_)) => "TLS with authorization",
        }
    }
}

/// How many sessions a server built without [`TcpServer::max_sessions`] serves together
///
/// [`TcpServer::max_sessions`]: crate::server::TcpServer::max_sessions
const DEFAULT_MAX_SESSIONS: NonZeroUsize = match NonZeroUsize::new(16) {
    Some(max) => max,
    None => NonZeroUsize::MIN,
};

/// What a TCP or TLS server is built from, once it has its listener
pub(crate) struct TcpOptions {
    pub(crate) max_sessions: NonZeroUsize,
    pub(crate) filter: AddressFilter,
    pub(crate) decode: DecodeLevel,
    pub(crate) connection: TcpServerConnectionHandler,
    /// how many handshakes a TLS server runs at once, which a plain one doesn't use
    #[cfg(feature = "enable-tls")]
    pub(crate) max_handshakes: NonZeroUsize,
}

impl TcpOptions {
    /// The defaults of a [`TcpServer`](crate::server::TcpServer): plain TCP from any peer
    pub(crate) fn new() -> Self {
        Self {
            max_sessions: DEFAULT_MAX_SESSIONS,
            filter: AddressFilter::Any,
            decode: DecodeLevel::default(),
            connection: TcpServerConnectionHandler::Tcp,
            #[cfg(feature = "enable-tls")]
            max_handshakes: crate::tcp::tls::DEFAULT_MAX_HANDSHAKES,
        }
    }

    /// Create a server handle and the task that serves `listener`, which observes the handle
    pub(crate) fn build<T: RequestHandler, L: Listen>(
        self,
        listener: L,
        handlers: ServerHandlerMap<T>,
    ) -> (ServerHandle, ServerTask<T, L>) {
        let (handle, control) = pair(self.decode);
        let connections = match self.connection {
            TcpServerConnectionHandler::Tcp => Connections::Plain,
            #[cfg(feature = "enable-tls")]
            TcpServerConnectionHandler::Tls(config, authorizer) => Connections::Tls(
                crate::tcp::tls::Handshakes::new(config, authorizer, self.max_handshakes),
            ),
        };
        let task = ServerTask {
            acceptor: Acceptor::new(listener),
            connections,
            filter: self.filter,
            sessions: Sessions::new(self.max_sessions, handlers, control),
        };
        (handle, task)
    }
}

/// A connection that becomes a session: its layer, how its requests are authorized, and its
/// peer
pub(crate) type Admission = (PhysLayer, AuthorizationType, SocketAddr);

/// How the server's task turns the connections it accepts into sessions
enum Connections {
    /// at once
    Plain,
    /// once their TLS handshakes, which run in a pool, complete
    #[cfg(feature = "enable-tls")]
    Tls(crate::tcp::tls::Handshakes),
}

impl Connections {
    /// The session of the next handshake to finish, if it produced one. Never completes for
    /// plain TCP, or while no handshake runs. Cancel safe.
    async fn completed(&mut self) -> Option<Admission> {
        match self {
            Self::Plain => std::future::pending().await,
            #[cfg(feature = "enable-tls")]
            Self::Tls(handshakes) => handshakes.completed().await,
        }
    }

    /// End every handshake still running, and wait until its connection is closed
    async fn end(self) {
        match self {
            Self::Plain => {}
            #[cfg(feature = "enable-tls")]
            Self::Tls(handshakes) => handshakes.end().await,
        }
    }

    /// The session to start for the connection from `addr` now, if any: plain TCP starts it, and
    /// TLS starts its handshake instead, or refuses it if too many are running
    fn accept<S: Socket>(&mut self, socket: S, addr: SocketAddr) -> Option<Admission> {
        match self {
            Self::Plain => Some((socket.into_phys(), AuthorizationType::None, addr)),
            #[cfg(feature = "enable-tls")]
            Self::Tls(handshakes) => handshakes.accept(socket, addr),
        }
    }
}

pub(crate) struct ServerTask<T: RequestHandler, L = TcpListener> {
    acceptor: Acceptor<L>,
    connections: Connections,
    filter: AddressFilter,
    sessions: Sessions<T>,
}

impl<T, L> ServerTask<T, L>
where
    T: RequestHandler,
    L: Listen,
{
    /// Run until the handle is dropped or shutdown is requested, and every session has ended
    ///
    /// The listener, and any TLS handshakes still running, are closed before the sessions are
    /// waited for, since a session ends only once the handler it's in returns.
    pub(crate) async fn run(mut self: Box<Self>)
    where
        T: Send + 'static,
    {
        self.serve().await;
        let Self {
            acceptor,
            connections,
            mut sessions,
            ..
        } = *self;
        drop(acceptor);
        connections.end().await;
        // the stop has reached every session, evicted ones included
        sessions.tasks.shutdown().await;
    }

    /// Accept connections and start their sessions until the stop is requested
    async fn serve(&mut self)
    where
        T: Send + 'static,
    {
        loop {
            // a finished handshake frees its place, and can't starve accepts since the
            // handshakes are bounded
            let admission = tokio::select! {
                biased;
                () = self.sessions.control.stopped() => return,
                admission = self.connections.completed() => admission,
                (socket, addr) = self.acceptor.accept() => self.accepted(socket, addr),
            };

            // a session's age, which decides who is evicted, starts when it is admitted here
            if let Some((phys, auth, addr)) = admission {
                self.sessions.start(phys, auth, addr);
            }
        }
    }

    /// The session to start for the connection the listener accepted from `addr` now, if any,
    /// unless the filter refuses it
    fn accepted(&mut self, socket: L::Stream, addr: SocketAddr) -> Option<Admission> {
        if !self.filter.matches(addr.ip()) {
            tracing::warn!(
                "IP address {:?} does not match filter {:?}, closing connection",
                addr.ip(),
                self.filter
            );
            return None;
        }

        socket.set_nodelay();
        self.connections.accept(socket, addr)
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
    fn new(
        max_sessions: NonZeroUsize,
        handlers: ServerHandlerMap<T>,
        control: ServerObserver,
    ) -> Self {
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
    fn start(&mut self, mut phys: PhysLayer, auth: AuthorizationType, addr: SocketAddr)
    where
        T: Send + 'static,
    {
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
    use crate::common::core_test_support::mbap;
    use crate::common::test_support::{
        decode_every_layer, handlers, localhost_listener, watchdog, DefaultHandler, Stop,
    };
    use crate::server::{create_tcp_server_task, TcpServer};
    use crate::tcp::accept::test_util::{
        expect_attempt_gaps, Fault, FaultyListener, RESET, UNKNOWN,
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

    /// Send [`READ_COILS`] and return the response
    async fn read_coils<S: AsyncRead + AsyncWrite + Unpin>(client: &mut S) -> [u8; 9] {
        client.write_all(&READ_COILS).await.unwrap();
        let mut response = [0u8; 9];
        client.read_exact(&mut response).await.unwrap();
        response
    }

    const ONE: NonZeroUsize = NonZeroUsize::MIN;
    const TWO: NonZeroUsize = NonZeroUsize::new(2).unwrap();

    /// A server to build over an in-memory listener, which never binds its address
    fn in_memory() -> TcpServer {
        TcpServer::new(SocketAddr::from(([127, 0, 0, 1], 502)))
    }

    /// Spawn a plain TCP server with the default options on `listener`
    fn spawn_server_on(
        listener: FaultyListener,
    ) -> (crate::server::ServerHandle, tokio::task::JoinHandle<()>) {
        spawn_server_for(in_memory(), listener, handlers())
    }

    /// Spawn the server that `server` configures for `handlers` on `listener`, in place of the
    /// address it would bind, assembled by [`TcpOptions::build`] and run by `ServerTask::run`
    fn spawn_server_for<T: RequestHandler + Send + 'static>(
        server: TcpServer,
        listener: FaultyListener,
        handlers: ServerHandlerMap<T>,
    ) -> (crate::server::ServerHandle, tokio::task::JoinHandle<()>) {
        let (handle, task) = server.options.build(listener, handlers);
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

    /// Spawn a plain TCP server with the default options, built by [`TcpServer`] on a real
    /// listener
    async fn spawn_server() -> (
        crate::server::ServerHandle,
        tokio::task::JoinHandle<()>,
        SocketAddr,
    ) {
        let (listener, addr) = localhost_listener().await;
        let (handle, task) = TcpServer::from_listener(listener)
            .bind(handlers())
            .await
            .unwrap();
        (handle, tokio::spawn(task.run()), addr)
    }

    /// The production server over real sockets: it serves the listener it was given
    #[tokio::test]
    async fn shutdown_terminates_an_established_session_over_tcp() {
        crate::common::test_support::watchdog(async {
            let (handle, task, addr) = spawn_server().await;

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

    // catches a server that admits fewer sessions than its maximum, and a stop that doesn't
    // reach every session
    #[tokio::test(start_paused = true)]
    async fn two_sessions_are_served_together_until_shutdown_or_dropping_the_handle_ends_both() {
        watchdog(async {
            for stop in Stop::ALL {
                let (listener, mut peers) = FaultyListener::new(&[]);
                let (handle, task) =
                    spawn_server_for(in_memory().max_sessions(TWO), listener, handlers());
                let (mut first, _) = peers.connect();
                assert_eq!(read_coils(&mut first).await, ILLEGAL_FUNCTION);
                let (mut second, _) = peers.connect();
                assert_eq!(read_coils(&mut second).await, ILLEGAL_FUNCTION);
                assert_eq!(read_coils(&mut first).await, ILLEGAL_FUNCTION);

                let _handle = stop.apply(handle);
                task.await.unwrap();
                assert_eq!(read_to_close(&mut first).await, [], "{stop:?}");
                assert_eq!(read_to_close(&mut second).await, [], "{stop:?}");
            }
        })
        .await;
    }

    // catches a bad frame that ends the session without freeing its slot, which the next
    // connection would then take by evicting the first, and a maximum that isn't the one set
    #[tokio::test(start_paused = true)]
    async fn a_session_ended_by_a_bad_frame_frees_its_slot_for_the_next_connection() {
        watchdog(async {
            let (listener, mut peers) = FaultyListener::new(&[]);
            let (_handle, _task) =
                spawn_server_for(in_memory().max_sessions(TWO), listener, handlers());
            let (mut first, _) = peers.connect();
            assert_eq!(read_coils(&mut first).await, ILLEGAL_FUNCTION);

            let (mut bad, _) = peers.connect();
            bad.write_all(&UNKNOWN_PROTOCOL).await.unwrap();
            assert_eq!(read_to_close(&mut bad).await, []);

            // fills the freed slot rather than displacing the first session
            let (mut next, _) = peers.connect();
            assert_eq!(read_coils(&mut next).await, ILLEGAL_FUNCTION);
            assert_eq!(read_coils(&mut first).await, ILLEGAL_FUNCTION);

            // the server is full, so a third displaces the first
            let (mut third, _) = peers.connect();
            assert_eq!(read_coils(&mut third).await, ILLEGAL_FUNCTION);
            // the paused clock only moves to the timeout once nothing else can run
            let received = tokio::time::timeout(TEST_TIMEOUT, read_to_close(&mut first)).await;
            assert_eq!(received.ok(), Some(Vec::new()));
            assert_eq!(read_coils(&mut next).await, ILLEGAL_FUNCTION);
        })
        .await;
    }

    // catches an accept error that ends the server or isn't delayed as its kind says, a wait for
    // the stop that a new level ends, which would stop the server, an accept whose delay a
    // wakeup restarts, and a delay that a stop doesn't end
    #[tokio::test(start_paused = true)]
    async fn accept_errors_are_retried_after_their_delays_through_a_new_level_until_a_stop() {
        // the last error comes after the client is accepted, so the stop ends its delay
        const FAULTS: &[Fault] = &[EMFILE, RESET, UNKNOWN, Fault::None, UNKNOWN];
        watchdog(async {
            for stop in Stop::ALL {
                let (listener, mut peers) = FaultyListener::new(FAULTS);
                let (mut client, addr) = peers.connect();
                let (mut handle, task) = spawn_server_on(listener);
                // sets a new level during the first delay, which keeps its deadline, and returns the
                // handle
                let level_set = tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    handle.set_decode_level(decode_every_layer()).await.unwrap();
                    handle
                });

                expect_attempt_gaps(
                    &mut peers.attempts,
                    &[ACCEPT_ERROR_DELAY, Duration::ZERO, ACCEPT_ERROR_DELAY],
                )
                .await;
                let handle = level_set.await.unwrap();
                peers.accepts(addr).await;
                assert_eq!(read_coils(&mut client).await, ILLEGAL_FUNCTION);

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

    // catches a server that compares addresses before the filter, which would refuse the mapped
    // form, a filter that is ignored or applied after the oldest session is evicted, an accept
    // loop that a refusal ends, and a maximum that isn't the one set
    #[tokio::test(start_paused = true)]
    async fn the_filter_admits_its_address_in_either_form_and_closes_a_refused_peer_alone() {
        // how a dual-stack listener, bound to [::], reports an IPv4 peer
        let mapped = IpAddr::V6(ADMITTED.to_ipv6_mapped());
        watchdog(async {
            let (listener, mut peers) = FaultyListener::new(&[]);
            let server = in_memory().max_sessions(ONE).filter(admits_one_address());
            let (_handle, _task) = spawn_server_for(server, listener, handlers());
            let (mut admitted, _) = peers.connect_from(mapped);
            assert_eq!(read_coils(&mut admitted).await, ILLEGAL_FUNCTION);

            let (mut refused, _) = peers.connect_from(REFUSED.into());
            refused.write_all(&READ_COILS).await.unwrap();
            assert_eq!(read_to_close(&mut refused).await, []);
            assert_eq!(read_coils(&mut admitted).await, ILLEGAL_FUNCTION);

            let (mut native, _) = peers.connect_from(ADMITTED.into());
            assert_eq!(read_coils(&mut native).await, ILLEGAL_FUNCTION);
            // the paused clock only moves to the timeout once nothing else can run
            let received = tokio::time::timeout(TEST_TIMEOUT, read_to_close(&mut admitted)).await;
            assert_eq!(received.ok(), Some(Vec::new()));
        })
        .await;
    }

    // catches a default maximum of fewer sessions, which evicts more than the oldest, and of
    // more, or none, which evicts no one, and a default filter that refuses a peer
    #[tokio::test(start_paused = true)]
    async fn a_server_built_with_the_defaults_serves_sixteen_peers_from_any_address_and_the_next_evicts_the_oldest(
    ) {
        watchdog(async {
            let (listener, mut peers) = FaultyListener::new(&[]);
            let (_handle, _task) = spawn_server_for(in_memory(), listener, handlers());
            let (mut oldest, _) = peers.connect_from(Ipv4Addr::new(10, 0, 0, 1).into());
            assert_eq!(read_coils(&mut oldest).await, ILLEGAL_FUNCTION);
            let mut others = Vec::new();
            for host in 2..=16 {
                let (mut peer, _) = peers.connect_from(Ipv4Addr::new(10, 0, 0, host).into());
                assert_eq!(read_coils(&mut peer).await, ILLEGAL_FUNCTION);
                others.push(peer);
            }

            let (mut newest, _) = peers.connect_from(REFUSED.into());
            assert_eq!(read_coils(&mut newest).await, ILLEGAL_FUNCTION);
            // the paused clock only moves to the timeout once nothing else can run
            let received = tokio::time::timeout(TEST_TIMEOUT, read_to_close(&mut oldest)).await;
            assert_eq!(received.ok(), Some(Vec::new()));
            for peer in &mut others {
                assert_eq!(read_coils(peer).await, ILLEGAL_FUNCTION);
            }
        })
        .await;
    }

    // catches a setter or an assembly that drops the level, and another default
    #[test]
    fn the_server_observes_the_decode_level_it_was_built_with() {
        for (server, level) in [
            (in_memory(), DecodeLevel::default()),
            (
                in_memory().decode_level(decode_every_layer()),
                decode_every_layer(),
            ),
        ] {
            let (listener, _peers) = FaultyListener::new(&[]);
            let (_handle, mut task) = server.options.build(listener, handlers());
            assert_eq!(task.sessions.control.decode(), level);
        }
    }

    // catches a server that binds another address than its own, or fails only once it runs
    #[tokio::test]
    async fn binding_an_address_in_use_fails() {
        let (_listener, addr) = localhost_listener().await;
        let result = TcpServer::new(addr).bind(handlers()).await;
        assert_eq!(
            result.err().map(|err| err.kind()),
            Some(std::io::ErrorKind::AddrInUse)
        );
    }

    // catches a maximum of zero taken as the builder's default, under which the second client
    // evicts no one, and a positive maximum that is clamped to one or otherwise changed
    #[tokio::test]
    async fn create_tcp_server_task_serves_its_maximum_and_treats_zero_as_one() {
        watchdog(async {
            for (max_sessions, served) in [(0, 1), (2, 2)] {
                let (listener, addr) = localhost_listener().await;
                let (_handle, task) = create_tcp_server_task(
                    max_sessions,
                    listener,
                    handlers(),
                    AddressFilter::Any,
                    DecodeLevel::nothing(),
                );
                tokio::spawn(task.run());

                // one more than the server serves
                let mut clients = Vec::new();
                for _ in 0..=served {
                    let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
                    assert_eq!(read_coils(&mut client).await, ILLEGAL_FUNCTION);
                    clients.push(client);
                }
                let received =
                    tokio::time::timeout(TEST_TIMEOUT, read_to_close(&mut clients[0])).await;
                assert_eq!(received.ok(), Some(Vec::new()), "{max_sessions}");
                for client in &mut clients[1..] {
                    assert_eq!(read_coils(client).await, ILLEGAL_FUNCTION, "{max_sessions}");
                }
            }
        })
        .await;
    }

    /// The size of the pipe under a session started by [`duplex_session`]
    const PIPE: usize = 4;

    /// Up to `max_sessions` sessions, and the handle, which keeps them from stopping
    fn sessions(max_sessions: NonZeroUsize) -> (ServerHandle, Sessions<DefaultHandler>) {
        sessions_of(max_sessions, handlers())
    }

    /// Up to `max_sessions` sessions serving `handlers`, and the handle, which keeps them from
    /// stopping
    fn sessions_of<T: RequestHandler>(
        max_sessions: NonZeroUsize,
        handlers: ServerHandlerMap<T>,
    ) -> (ServerHandle, Sessions<T>) {
        let (handle, control) = pair(DecodeLevel::nothing());
        (handle, Sessions::new(max_sessions, handlers, control))
    }

    /// Start a session over a pipe of [`PIPE`] bytes, and return its peer
    fn duplex_session<T: RequestHandler + Send + 'static>(
        sessions: &mut Sessions<T>,
    ) -> tokio::io::DuplexStream {
        duplex_session_of(sessions, PIPE)
    }

    /// Start a session over a pipe of `size` bytes, and return its peer
    fn duplex_session_of<T: RequestHandler + Send + 'static>(
        sessions: &mut Sessions<T>,
        size: usize,
    ) -> tokio::io::DuplexStream {
        let (local, peer) = tokio::io::duplex(size);
        let addr = SocketAddr::from(([127, 0, 0, 1], 502));
        sessions.start(PhysLayer::new_duplex(local), AuthorizationType::None, addr);
        peer
    }

    // catches a session whose stop isn't under the server's, which a shutdown then reaches only
    // once the accept loop ends and drops the sessions
    #[tokio::test(start_paused = true)]
    async fn a_session_started_after_a_shutdown_ends_at_once() {
        watchdog(async {
            let (handle, mut sessions) = sessions(ONE);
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
        let (_handle, mut sessions) = sessions_of(
            ONE,
            ServerHandlerMap::single(UnitId::new(1), handler.wrap()),
        );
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

    // catches a server that ends while a session is still in a handler, even one it evicted, and
    // a server that keeps its listener open until the handler returns
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stopped_server_closes_its_listener_and_ends_once_a_running_handler_returns() {
        watchdog(async {
            let (handler, mut hold) = HeldReads::new();
            let (listener, mut peers) = FaultyListener::new(&[]);
            let (handle, task) = spawn_server_for(
                in_memory().max_sessions(ONE),
                listener,
                ServerHandlerMap::single(UnitId::new(1), handler.wrap()),
            );
            let (mut peer, addr) = peers.connect();
            peers.accepts(addr).await;
            peer.write_all(&read_one_coil(1)).await.unwrap();
            hold.started.recv().await.unwrap();
            // evicts the session in the handler, and ends at once itself
            let (_newer, addr) = peers.connect();
            peers.accepts(addr).await;

            handle.shutdown();
            // the listener's end of the channel closes with it
            assert_eq!(peers.accepted.recv().await, None);
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(!task.is_finished());

            hold.release.send(()).unwrap();
            task.await.unwrap();
        })
        .await;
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
            let (_handle, mut sessions) = sessions_of(TWO, handlers);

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
        enum Op {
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
            max: usize,
            /// oldest first
            live: VecDeque<DuplexStream>,
            /// evicted or closed
            ended: Vec<DuplexStream>,
        }

        impl Model {
            fn new(max_sessions: NonZeroUsize) -> Self {
                Self {
                    max: max_sessions.get(),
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
        async fn check_sessions(max_sessions: NonZeroUsize, ops: &[Op]) {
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
                max_sessions in 1usize..=4,
                ops in ops(),
            ) {
                let max_sessions = NonZeroUsize::new(max_sessions).unwrap();
                run_paused(check_sessions(max_sessions, &ops));
            }
        }
    }

    #[cfg(feature = "enable-tls")]
    mod tls {
        use super::*;
        use crate::server::handler::test_util::{Check, Recorder};
        use crate::server::session::RequestKind;
        use crate::server::AuthorizationHandler;
        use crate::tcp::accept::test_util::Peers;
        use crate::tcp::tls::test_util::{
            authority_server, both_versions, handshake_as_client, handshake_with, operator,
            server_config, without_a_role, ROLE,
        };
        use crate::tcp::tls::MinTlsVersion;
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
        ///
        /// Both are set before TLS is selected, which keeps them.
        fn spawn_tls_server_with(filter: AddressFilter) -> Server {
            spawn(in_memory().max_sessions(ONE).filter(filter).tls(raw_tls()))
        }

        /// The configuration of a "raw" TLS server, which [`handshake_as_client`] completes a
        /// handshake with
        fn raw_tls() -> crate::tcp::tls::TlsServerConfig {
            server_config(MinTlsVersion::V1_2)
        }

        /// Spawn the server `server` configures over in-memory connections
        fn spawn(server: TcpServer) -> Server {
            spawn_with(server, handlers())
        }

        /// Spawn the server `server` configures for `handlers` over in-memory connections
        fn spawn_with<T: RequestHandler + Send + 'static>(
            server: TcpServer,
            handlers: ServerHandlerMap<T>,
        ) -> Server {
            let (listener, peers) = FaultyListener::new(&[]);
            let (handle, task) = spawn_server_for(server, listener, handlers);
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
            spawn_with(
                in_memory()
                    .max_sessions(ONE)
                    .tls_with_authorization(authority_server(), authorizer),
                ServerHandlerMap::single(UnitId::new(1), Values.wrap()),
            )
        }

        /// How many handshakes the TLS server `task` runs at once
        fn handshake_limit<T: RequestHandler, L>(task: &ServerTask<T, L>) -> NonZeroUsize {
            match &task.connections {
                Connections::Tls(handshakes) => handshakes.max,
                Connections::Plain => panic!("a plain server has no handshakes"),
            }
        }

        // catches a TLS setter that keeps the mode selected before it, and one that resets the
        // filter, the maximum, the decode level or the handshake limit set before it. And a
        // default handshake limit other than 16
        #[test]
        fn each_tls_setter_replaces_the_mode_and_keeps_the_other_options() {
            let (authorizer, _checks) = Recorder::denying(|_| false);
            let options = || {
                in_memory()
                    .filter(admits_one_address())
                    .max_sessions(TWO)
                    .decode_level(decode_every_layer())
                    .max_handshakes(ONE)
            };
            for (server, mode) in [
                (
                    options()
                        .tls(raw_tls())
                        .tls_with_authorization(authority_server(), authorizer.clone()),
                    "TLS with authorization",
                ),
                (
                    options()
                        .tls(raw_tls())
                        .tls_with_authorization(authority_server(), authorizer.clone())
                        .tls(raw_tls()),
                    "TLS",
                ),
            ] {
                assert_eq!(server.options.connection.mode(), mode);
                let (listener, _peers) = FaultyListener::new(&[]);
                let (_handle, mut task) = server.options.build(listener, handlers());
                // the default filter admits any address
                assert!(!task.filter.matches(REFUSED.into()), "{mode}");
                assert_eq!(task.sessions.max_sessions, TWO, "{mode}");
                assert_eq!(
                    task.sessions.control.decode(),
                    decode_every_layer(),
                    "{mode}"
                );
                assert_eq!(handshake_limit(&task), ONE, "{mode}");
            }

            let (listener, _peers) = FaultyListener::new(&[]);
            let (_handle, task) = in_memory()
                .tls(raw_tls())
                .options
                .build(listener, handlers());
            assert_eq!(handshake_limit(&task), NonZeroUsize::new(16).unwrap());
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
                unit: UnitId::new(1),
                request: RequestKind::ReadHoldingRegisters(
                    AddressRange::try_from(0x10, 1).unwrap(),
                ),
                role: ROLE.to_string(),
            }
        }

        /// The check of [`READ_COILS`] for the role [`ROLE`]
        fn coils_check() -> Check {
            Check {
                unit: UnitId::new(1),
                request: RequestKind::ReadCoils(AddressRange::try_from(7, 2).unwrap()),
                role: ROLE.to_string(),
            }
        }

        #[tokio::test(start_paused = true)]
        async fn a_client_without_a_role_is_closed_after_its_handshake_and_doesnt_displace_a_session(
        ) {
            watchdog(async {
                let (authorizer, checks) = Recorder::denying(|_| false);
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

        /// How a test builds an authorizing TLS server on a real listener
        #[derive(Clone, Copy, Debug)]
        enum Build {
            Builder,
            /// `create_tls_server_task_with_authz`
            Function,
        }

        // catches a builder or function that doesn't give the server the authorization, which
        // would then answer the coils
        #[tokio::test]
        async fn the_authorizing_tls_server_checks_requests_for_the_client_role_over_tcp() {
            watchdog(async {
                for build in [Build::Builder, Build::Function] {
                    let (listener, addr) = localhost_listener().await;
                    let (authorizer, checks) =
                        Recorder::denying(|request| matches!(request, RequestKind::ReadCoils(_)));
                    let handlers = ServerHandlerMap::single(UnitId::new(1), Values.wrap());
                    let (_handle, task) = match build {
                        Build::Builder => TcpServer::from_listener(listener)
                            .tls_with_authorization(authority_server(), authorizer)
                            .bind(handlers)
                            .await
                            .unwrap(),
                        Build::Function => crate::server::create_tls_server_task_with_authz(
                            1,
                            listener,
                            handlers,
                            authorizer,
                            authority_server(),
                            AddressFilter::Any,
                            DecodeLevel::nothing(),
                        ),
                    };
                    tokio::spawn(task.run());

                    let socket = tokio::net::TcpStream::connect(addr).await.unwrap();
                    let mut client = handshake_with(operator(), socket).await.unwrap();
                    assert_eq!(read_register(&mut client).await, REGISTER, "{build:?}");
                    // Values would answer the coils
                    assert_eq!(read_coils(&mut client).await, ILLEGAL_FUNCTION, "{build:?}");
                    assert_eq!(
                        *checks.lock().unwrap(),
                        [register_check(), coils_check()],
                        "{build:?}"
                    );
                }
            })
            .await;
        }

        // catches a handshake without a deadline, or with another than the five seconds the
        // constructors promise, one that a new level ends or whose timer it restarts, a session
        // that isn't served during a handshake, and a completed handshake that doesn't take a
        // slot. With one place: a limit set after TLS is selected that is lost, a place too many,
        // which would leave the refused peer to its own timeout, and a place that the timed-out
        // handshake doesn't free, which would refuse the newer client
        #[tokio::test(start_paused = true)]
        async fn a_session_is_served_through_a_handshake_that_stalls_for_five_seconds_and_the_next_displaces_it(
        ) {
            watchdog(async {
                let mut server = spawn(
                    in_memory()
                        .max_sessions(ONE)
                        .tls(raw_tls())
                        .max_handshakes(ONE),
                );
                let mut older = server.connect_tls().await;
                assert_eq!(read_coils(&mut older).await, ILLEGAL_FUNCTION);

                // a peer that never sends its ClientHello
                let (mut stalled, accepted_at) = server.connect().await;
                // the stalled handshake has started and can't have ended
                assert_eq!(read_coils(&mut older).await, ILLEGAL_FUNCTION);
                assert_eq!(accepted_at.elapsed(), Duration::ZERO);

                // it holds the only place, so the next peer is closed at once
                let (mut refused, refused_at) = server.connect().await;
                assert_eq!(read_to_close(&mut refused).await, []);
                assert_eq!(refused_at.elapsed(), Duration::ZERO);

                // a new level halfway through
                tokio::time::sleep(Duration::from_millis(2500)).await;
                server
                    .handle
                    .set_decode_level(decode_every_layer())
                    .await
                    .unwrap();

                // the handshake's timer is the only one, so the clock moves straight to it
                assert_eq!(read_to_close(&mut stalled).await, []);
                assert_eq!(accepted_at.elapsed(), Duration::from_secs(5));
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
                    // a handshake that outlived the task would hold its peer until its timeout
                    assert_eq!(read_to_close(&mut stalled).await, [], "{stop:?}");
                    assert_eq!(accepted_at.elapsed(), Duration::ZERO, "{stop:?}");
                }
            })
            .await;
        }

        // catches a handshake run on the accept loop, and handshakes joined in the order their
        // connections were accepted: either way the next peer would wait for the stalled one's
        // timeout
        #[tokio::test(start_paused = true)]
        async fn a_stalled_handshake_doesnt_hold_up_the_next_peer() {
            watchdog(async {
                let mut server = spawn_tls_server();
                // a peer that never sends its ClientHello
                let (_stalled, accepted_at) = server.connect().await;

                let mut client = server.connect_tls().await;
                assert_eq!(read_coils(&mut client).await, ILLEGAL_FUNCTION);
                assert_eq!(accepted_at.elapsed(), Duration::ZERO);
            })
            .await;
        }

        // catches a full pool that waits for a place, or has one more than configured: the peer
        // over the limit would be closed only by a timeout. And one with a place fewer: the
        // second peer's handshake would fail. And a session's age counted from when its
        // connection was accepted, under which the first peer's session would be the older one
        // and the newest would displace it. The limit is set before TLS is selected, which keeps
        // it.
        #[tokio::test(start_paused = true)]
        async fn a_peer_over_the_handshake_limit_is_closed_at_once_and_a_session_is_aged_from_its_handshake(
        ) {
            watchdog(async {
                let mut server = spawn(
                    in_memory()
                        .max_sessions(TWO)
                        .max_handshakes(TWO)
                        .tls(raw_tls()),
                );
                // two peers that hold their handshakes back
                let (first, start) = server.connect().await;
                let (second, _) = server.connect().await;

                let (mut refused, _) = server.connect().await;
                assert_eq!(read_to_close(&mut refused).await, []);
                assert_eq!(start.elapsed(), Duration::ZERO);

                // the second completes first, so its session is the older one
                let mut second = handshake_as_client(second, both_versions()).await.unwrap();
                assert_eq!(read_coils(&mut second).await, ILLEGAL_FUNCTION);
                let mut first = handshake_as_client(first, both_versions()).await.unwrap();
                assert_eq!(read_coils(&mut first).await, ILLEGAL_FUNCTION);

                // a session too many displaces the oldest, and the first is still served
                let mut newest = server.connect_tls().await;
                assert_eq!(read_coils(&mut newest).await, ILLEGAL_FUNCTION);
                assert_eq!(read_coils(&mut first).await, ILLEGAL_FUNCTION);
                // the second session ended without a close_notify
                let mut buffer = [0u8; 1];
                assert_eq!(
                    second.read(&mut buffer).await.map_err(|err| err.kind()),
                    Err(std::io::ErrorKind::UnexpectedEof)
                );
                assert_eq!(start.elapsed(), Duration::ZERO);
            })
            .await;
        }
    }
}
