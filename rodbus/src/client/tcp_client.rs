// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::num::NonZeroUsize;

use crate::decode::DecodeLevel;

use crate::client::{Channel, ClientState, ClientTask, Endpoint, Listener};
use crate::retry::RetryStrategy;
use crate::tcp::client::{TcpChannelTask, TcpClientConfig};
use crate::tcp::connector::TcpConnector;
use crate::{ChannelLoggingMode, Period};

/// A Modbus TCP client, or a TLS one once `tls` selects it
///
/// The `tls` method needs the `tls` feature. Set the options, then create the
/// client's [`task`](Self::task) and run it:
///
/// ```no_run
/// # use rodbus::client::*;
/// # use rodbus::*;
/// # async fn start() -> Result<(), InvalidEndpoint> {
/// let (channel, task) = TcpClient::new(Endpoint::new("device.local", 502)?).task();
/// tokio::spawn(task.run());
/// // the channel is created disabled, and this only asks the client to connect
/// channel.enable();
/// // dropping every handle of the channel shuts the client down
/// # Ok(())
/// # }
/// ```
///
/// [`Channel::enable`] returns at once, not once the client is connected, and a request made before
/// the client is connected can fail with
/// [`RequestErrorKind::NoConnection`](crate::RequestErrorKind::NoConnection). To know when the
/// client is connected, set a [`listener`](Self::listener) and wait for [`ClientState::Connected`].
pub struct TcpClient {
    connector: TcpConnector,
    pub(crate) config: TcpClientConfig,
}

impl TcpClient {
    /// A client of the server at `endpoint`: an [`Endpoint`], or a
    /// [`SocketAddr`](std::net::SocketAddr)
    pub fn new<E: Into<Endpoint>>(endpoint: E) -> Self {
        Self {
            connector: TcpConnector {
                endpoint: endpoint.into(),
                timeout: None,
                no_delay: true,
            },
            config: TcpClientConfig::new(),
        }
    }

    /// Set when to reconnect after a connection attempt or a connection fails
    ///
    /// Note: defaults to [`default_retry_strategy()`](crate::default_retry_strategy)
    #[must_use]
    pub fn retry(mut self, retry: Box<dyn RetryStrategy>) -> Self {
        self.config.retry = retry;
        self
    }

    /// Set how long to wait for the server to accept a TCP connection
    ///
    /// A host name that resolves to several addresses gives each of them this long. The time to
    /// look up the name isn't included, nor is the TLS handshake, which has a limit of its own. The
    /// operating system can give up sooner, by its own limit.
    /// When no address connects in time, the attempt has failed, and the
    /// [`retry`](Self::retry) strategy sets when the next one starts.
    ///
    /// Note: defaults to the operating system's limit, which can be minutes
    #[must_use]
    pub fn connect_timeout(mut self, timeout: Period) -> Self {
        self.connector.timeout = Some(timeout);
        self
    }

    /// Set `TCP_NODELAY` on each connection
    ///
    /// True disables Nagle's algorithm, so the operating system sends each request as soon as it is
    /// written, which suits Modbus. False lets it combine small writes, which can send fewer packets
    /// when [`max_in_flight`](Self::max_in_flight) is above 1, but can delay requests.
    ///
    /// Note: defaults to true
    #[must_use]
    pub fn no_delay(mut self, value: bool) -> Self {
        self.connector.no_delay = value;
        self
    }

    /// Set the listener that is told each [`ClientState`] of the connection
    ///
    /// Note: defaults to none
    #[must_use]
    pub fn listener<L: Listener<ClientState> + 'static>(mut self, listener: L) -> Self {
        self.config.listener = Some(Box::new(listener));
        self
    }

    /// Set the decode level, which [`Channel::set_decode_level`] changes later
    ///
    /// Note: defaults to [`DecodeLevel::default()`]
    #[must_use]
    pub fn decode_level(mut self, level: DecodeLevel) -> Self {
        self.config.decode_level = level;
        self
    }

    /// Set the maximum number of queued requests
    ///
    /// The client handles one request or read set at a time, and one made while the queue is full
    /// waits for room. Values above what the runtime supports
    /// (`tokio::sync::Semaphore::MAX_PERMITS`) are treated as that maximum.
    ///
    /// Note: defaults to 16
    #[must_use]
    pub fn max_queued_requests(mut self, max: NonZeroUsize) -> Self {
        self.config.max_queued_requests = max;
        self
    }

    /// Set how many consecutive response timeouts make the client reconnect
    ///
    /// Useful for detecting dead TCP connections where the remote device stops responding
    /// but doesn't send a proper FIN/RST (e.g., due to network issues or third-party interference).
    /// The count starts at zero on each new connection, and resets whenever a request ends other
    /// than by a response timeout, including with an exception or a malformed response.
    ///
    /// Note: defaults to no limit
    #[must_use]
    pub fn max_response_timeouts(mut self, max: NonZeroUsize) -> Self {
        self.config.session = self.config.session.max_response_timeouts(max);
        self
    }

    /// Set how many requests of a read set may wait for a response at once
    ///
    /// A [`ReadSet`](crate::client::ReadSet) then sends its next requests without waiting for each
    /// response, which makes it faster on a connection with a delay. Single requests and writes are
    /// always sent one at a time.
    ///
    /// Set it no higher than the server accepts, and only for one that responds in the order of the
    /// requests. Many devices accept a single request, and the Modbus TCP guide suggests at most 16.
    /// If the server skips a request, the set fails with a response timeout. Values above 128 are
    /// treated as 128, whose responses fit in a TCP receive window of 64 KB.
    ///
    /// When a set is dropped or fails, the next request waits for the responses that are still on
    /// their way, or until one doesn't come in time. After a response timeout it doesn't wait.
    ///
    /// Note: defaults to 1
    #[must_use]
    pub fn max_in_flight(mut self, max: NonZeroUsize) -> Self {
        self.config.session = self.config.session.max_in_flight(max);
        self
    }

    /// Set how the client logs events of the connection, such as failed attempts
    ///
    /// Note: defaults to [`ChannelLoggingMode::Verbose`]
    #[must_use]
    pub fn channel_logging(mut self, mode: ChannelLoggingMode) -> Self {
        self.config.channel_logging = mode;
        self
    }

    /// Create the channel that makes requests, and the client's task
    ///
    /// The channel is created disabled, and the task connects once it runs and
    /// [`Channel::enable`] was called. That call doesn't wait for the connection: a request made
    /// before the [`listener`](Self::listener) is told [`ClientState::Connected`] can fail with
    /// [`RequestErrorKind::NoConnection`](crate::RequestErrorKind::NoConnection). The task stops
    /// when every handle of the [`Channel`] is dropped or [`Channel::shutdown`] is called.
    pub fn task(self) -> (Channel, ClientTask) {
        let (channel, task) = self.build();
        (channel, ClientTask::tcp(task))
    }

    /// Create a channel and the task that serves it
    pub(crate) fn build(self) -> (Channel, TcpChannelTask) {
        self.config.build(self.connector)
    }
}

impl std::fmt::Debug for TcpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TcpClient")
            .field("endpoint", &self.connector.endpoint)
            .field("connect_timeout", &self.connector.timeout)
            .field("no_delay", &self.connector.no_delay)
            .field("mode", &format_args!("{}", self.config.connection.mode()))
            .field("decode_level", &self.config.decode_level)
            .field("max_queued_requests", &self.config.max_queued_requests)
            .field("session", &self.config.session)
            .field("channel_logging", &self.config.channel_logging)
            .finish_non_exhaustive()
    }
}
