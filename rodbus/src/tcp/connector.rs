// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::future::Future;
use std::io::{Error, ErrorKind};
use std::net::SocketAddr;

use tokio::net::TcpStream;

use crate::client::HostAddr;
use crate::tcp::client::Connect;
use crate::Period;

/// Connects a TCP or TLS client to its host
pub(crate) struct TcpConnector {
    pub(crate) host: HostAddr,
    /// how long to try each address of the host, or until the OS gives up
    pub(crate) timeout: Option<Period>,
}

impl std::fmt::Display for TcpConnector {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        self.host.fmt(f)
    }
}

impl Connect for TcpConnector {
    type Stream = TcpStream;

    async fn connect(&self) -> std::io::Result<TcpStream> {
        self.connect_with(TcpStream::connect).await
    }
}

impl TcpConnector {
    /// Look up the host and connect to it with `connect`
    async fn connect_with<C, F, S>(&self, connect: C) -> std::io::Result<S>
    where
        C: Fn(SocketAddr) -> F,
        F: Future<Output = std::io::Result<S>>,
    {
        first_to_connect(self.host.resolve().await?, self.timeout, connect).await
    }
}

/// Try `addrs` in order, each for up to `timeout`, until one connects. If none does, the error is
/// that of the last.
async fn first_to_connect<C, F, S>(
    addrs: Vec<SocketAddr>,
    timeout: Option<Period>,
    connect: C,
) -> std::io::Result<S>
where
    C: Fn(SocketAddr) -> F,
    F: Future<Output = std::io::Result<S>>,
{
    let mut last = None;
    for addr in addrs {
        match connect_within(timeout, connect(addr)).await {
            Ok(stream) => return Ok(stream),
            Err(err) => last = Some(err),
        }
    }
    Err(last.unwrap_or_else(|| Error::new(ErrorKind::InvalidInput, "the host has no address")))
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
    use std::net::Ipv4Addr;
    use std::time::Duration;

    use tokio::time::Instant;

    use super::*;
    use crate::common::test_support::{localhost_listener, watchdog};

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
        let connected = first_to_connect(addrs, timeout, |addr| async move {
            match addr.port() {
                1 => std::future::pending().await,
                2 => {
                    tokio::time::sleep(ANSWER).await;
                    Err(ErrorKind::ConnectionRefused.into())
                }
                port => {
                    tokio::time::sleep(ANSWER).await;
                    Ok(port)
                }
            }
        })
        .await;
        (connected.map_err(|err| err.kind()), started.elapsed())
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
                host: HostAddr::ip(Ipv4Addr::LOCALHOST.into(), 502),
                timeout: Some(Period::from_millis(275)),
            };
            let started = Instant::now();
            let connected: std::io::Result<()> =
                connector.connect_with(|_| std::future::pending()).await;
            assert_eq!(connected.unwrap_err().kind(), ErrorKind::TimedOut);
            assert_eq!(started.elapsed(), Duration::from_millis(275));
        })
        .await;
    }

    // catches a name looked up without its port, and addresses that are never dialed. The name is
    // an address, so the test doesn't depend on the machine's resolver.
    #[tokio::test]
    async fn a_dns_name_is_looked_up_and_connected_to() {
        watchdog(async {
            let (_listener, addr) = localhost_listener().await;
            let connector = TcpConnector {
                host: HostAddr::dns(addr.ip().to_string(), addr.port()),
                timeout: None,
            };
            let stream = connector.connect().await.unwrap();
            assert_eq!(stream.peer_addr().unwrap(), addr);
        })
        .await;
    }
}
