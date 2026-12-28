// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::future::Future;
use std::io::{Error, ErrorKind};
use std::net::SocketAddr;

use tokio::net::TcpStream;

use crate::client::Endpoint;
use crate::common::phys::{PhysLayer, Socket};
use crate::tcp::client::{Connect, TcpTaskConnectionHandler};
use crate::{ChannelLoggingMode, Period};

/// Connects a TCP or TLS client to its endpoint
pub(crate) struct TcpConnector {
    pub(crate) endpoint: Endpoint,
    /// how long to try each address of the host, or until the OS gives up
    pub(crate) timeout: Option<Period>,
    /// the `TCP_NODELAY` of each connection
    pub(crate) no_delay: bool,
}

impl Connect for TcpConnector {
    fn connect(
        &self,
        handler: &TcpTaskConnectionHandler,
        logging: ChannelLoggingMode,
    ) -> impl Future<Output = std::io::Result<PhysLayer>> + Send {
        let no_delay = self.no_delay;
        self.connect_with(handler, logging, move |addr: SocketAddr| async move {
            let stream = TcpStream::connect(addr).await?;
            Socket::set_nodelay(&stream, no_delay);
            Ok(stream)
        })
    }
}

impl TcpConnector {
    /// Look up the host and connect to it with `connect`
    async fn connect_with<C, S>(
        &self,
        handler: &TcpTaskConnectionHandler,
        logging: ChannelLoggingMode,
        connect: C,
    ) -> std::io::Result<PhysLayer>
    where
        C: AsyncFn(SocketAddr) -> std::io::Result<S>,
        S: Socket,
    {
        first_to_connect(
            self.endpoint.resolve().await?,
            self.timeout,
            handler,
            logging,
            connect,
        )
        .await
    }
}

/// Try `addrs` in order until one connects within `timeout` and `handler` sets up its connection,
/// such as with a TLS handshake, which has its own timeout. If none does, the error is that of the
/// last, and the others are logged.
pub(super) async fn first_to_connect<C, S>(
    addrs: Vec<SocketAddr>,
    timeout: Option<Period>,
    handler: &TcpTaskConnectionHandler,
    logging: ChannelLoggingMode,
    connect: C,
) -> std::io::Result<PhysLayer>
where
    C: AsyncFn(SocketAddr) -> std::io::Result<S>,
    S: Socket,
{
    let mut addrs = addrs.into_iter();
    while let Some(addr) = addrs.next() {
        let result = match connect_within(timeout, connect(addr)).await {
            Ok(stream) => handler.handle(stream).await,
            Err(err) => Err(err),
        };
        let err = match result {
            Ok(phys) => return Ok(phys),
            Err(err) => Error::new(err.kind(), format!("failed to connect to {addr}: {err}")),
        };
        if addrs.as_slice().is_empty() {
            return Err(err);
        }
        logging.log_failed_attempt(format_args!("{err} - trying the next address"));
    }
    Err(Error::new(
        ErrorKind::InvalidInput,
        "the host has no address",
    ))
}

async fn connect_within<F, S>(timeout: Option<Period>, connect: F) -> std::io::Result<S>
where
    F: Future<Output = std::io::Result<S>>,
{
    let Some(timeout) = timeout else {
        return connect.await;
    };
    tokio::time::timeout(timeout.into(), connect)
        .await
        .unwrap_or_else(|_| {
            Err(Error::new(
                ErrorKind::TimedOut,
                format!("no connection within {timeout}"),
            ))
        })
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::net::Ipv4Addr;
    use std::time::Duration;

    use tokio::io::DuplexStream;
    use tokio::time::Instant;

    use super::*;
    use crate::common::test_support::watchdog;
    use crate::tcp::accept::test_util::PIPE;

    /// How long an address takes to answer
    const ANSWER: Duration = Duration::from_secs(2);

    /// Connect to the hosts at `ports`, of which 1 never answers, 2 refuses after [`ANSWER`] and
    /// any other connects after it. Returns the port connected to or the error, and the time it
    /// took.
    async fn connect_to(
        ports: &[u16],
        timeout: Option<Period>,
    ) -> (Result<u16, ErrorKind>, Duration) {
        let started = Instant::now();
        let addrs = ports
            .iter()
            .map(|port| SocketAddr::from((Ipv4Addr::LOCALHOST, *port)))
            .collect();
        let last = Cell::new(0);
        let connect = async |addr: SocketAddr| match addr.port() {
            1 => std::future::pending().await,
            2 => {
                tokio::time::sleep(ANSWER).await;
                Err(ErrorKind::ConnectionRefused.into())
            }
            port => {
                tokio::time::sleep(ANSWER).await;
                last.set(port);
                Ok(tokio::io::duplex(1).0)
            }
        };
        let connected = first_to_connect(
            addrs,
            timeout,
            &TcpTaskConnectionHandler::Tcp,
            ChannelLoggingMode::Verbose,
            connect,
        )
        .await;
        (
            connected.map(|_| last.get()).map_err(|err| err.kind()),
            started.elapsed(),
        )
    }

    // catches a timeout shared by the addresses, which the first would use up, one rounded to whole
    // seconds, and an attempt that goes on after an address connected
    #[tokio::test(start_paused = true)]
    async fn each_address_has_the_whole_timeout() {
        watchdog(async {
            let timeout = Some(Period::from_millis(3250));
            assert_eq!(
                connect_to(&[1, 1, 502, 503], timeout).await,
                (Ok(502), Duration::from_millis(3250 + 3250 + 2000))
            );
        })
        .await;
    }

    // catches the error of the first address in place of the last's, and a wait for the rest of the
    // timeout after an address refused
    #[tokio::test(start_paused = true)]
    async fn when_every_address_fails_the_error_is_that_of_the_last() {
        watchdog(async {
            let timeout = Some(Period::from_secs(3));
            assert_eq!(
                connect_to(&[2, 1], timeout).await,
                (Err(ErrorKind::TimedOut), Duration::from_secs(2 + 3))
            );
            assert_eq!(
                connect_to(&[1, 2], timeout).await,
                (
                    Err(ErrorKind::ConnectionRefused),
                    Duration::from_secs(3 + 2)
                )
            );
        })
        .await;
    }

    // catches a timeout the user didn't set, and without one, an attempt that ends at the first
    // address to refuse
    #[tokio::test(start_paused = true)]
    async fn without_a_timeout_each_address_is_tried_until_it_ends_by_itself() {
        assert_eq!(
            connect_to(&[2, 502], None).await,
            (Ok(502), ANSWER.saturating_mul(2))
        );
        let attempt = tokio::time::timeout(Duration::from_secs(3600), connect_to(&[1], None));
        attempt.await.unwrap_err();
    }

    // catches a connector that doesn't pass its timeout on
    #[tokio::test(start_paused = true)]
    async fn a_host_that_never_answers_times_out() {
        watchdog(async {
            let connector = TcpConnector {
                endpoint: SocketAddr::from((Ipv4Addr::LOCALHOST, 502)).into(),
                timeout: Some(Period::from_millis(275)),
                no_delay: true,
            };
            let started = Instant::now();
            let never = |_| std::future::pending::<std::io::Result<DuplexStream>>();
            let connected = connector
                .connect_with(
                    &TcpTaskConnectionHandler::Tcp,
                    ChannelLoggingMode::Verbose,
                    never,
                )
                .await;
            assert_eq!(connected.unwrap_err().kind(), ErrorKind::TimedOut);
            assert_eq!(started.elapsed(), Duration::from_millis(275));
        })
        .await;
    }

    // catches a name looked up without its port, and addresses that are never dialed
    #[tokio::test]
    async fn a_dns_name_is_looked_up_and_connected_to() {
        watchdog(async {
            let connector = TcpConnector {
                endpoint: Endpoint::new("localhost", 1502).unwrap(),
                timeout: None,
                no_delay: true,
            };
            let connect = async |addr: SocketAddr| {
                assert_eq!((addr.ip().is_loopback(), addr.port()), (true, 1502));
                Ok(tokio::io::duplex(PIPE).0)
            };
            let _connected = connector
                .connect_with(
                    &TcpTaskConnectionHandler::Tcp,
                    ChannelLoggingMode::Verbose,
                    connect,
                )
                .await
                .unwrap();
        })
        .await;
    }
}
