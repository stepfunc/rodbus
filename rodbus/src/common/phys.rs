// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::fmt::Write;
use std::future::Future;
use std::io::ErrorKind;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::decode::PhysDecodeLevel;

/// How long a write may take
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) struct PhysLayer {
    layer: PhysLayerImpl,
}

/// A connected stream that a TCP or TLS session runs over
///
/// Production uses only `TcpStream`; tests also use in-memory pipes, so that the paused clock of a
/// test advances only when nothing can make progress.
pub(crate) trait Socket:
    tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static
{
    /// Send each frame as soon as it is written
    fn set_nodelay(&self);

    fn peer_addr(&self) -> std::io::Result<std::net::SocketAddr>;

    fn into_phys(self) -> PhysLayer;

    #[cfg(feature = "enable-tls")]
    fn into_tls_phys(stream: tokio_rustls::TlsStream<Self>) -> PhysLayer
    where
        Self: Sized;
}

impl Socket for tokio::net::TcpStream {
    fn set_nodelay(&self) {
        if let Err(err) = tokio::net::TcpStream::set_nodelay(self, true) {
            tracing::warn!("unable to enable TCP_NODELAY: {}", err);
        }
    }

    fn peer_addr(&self) -> std::io::Result<std::net::SocketAddr> {
        tokio::net::TcpStream::peer_addr(self)
    }

    fn into_phys(self) -> PhysLayer {
        PhysLayer::new_tcp(self)
    }

    #[cfg(feature = "enable-tls")]
    fn into_tls_phys(stream: tokio_rustls::TlsStream<Self>) -> PhysLayer {
        PhysLayer::new_tls(stream)
    }
}

#[cfg(test)]
impl Socket for tokio::io::DuplexStream {
    fn set_nodelay(&self) {}

    fn peer_addr(&self) -> std::io::Result<std::net::SocketAddr> {
        Ok(std::net::SocketAddr::from(([127, 0, 0, 1], 502)))
    }

    fn into_phys(self) -> PhysLayer {
        PhysLayer::new_duplex(self)
    }

    #[cfg(feature = "enable-tls")]
    fn into_tls_phys(stream: tokio_rustls::TlsStream<Self>) -> PhysLayer {
        PhysLayer {
            layer: PhysLayerImpl::TlsDuplex(Box::new(stream)),
        }
    }
}

// encapsulates all possible physical layers as an enum
pub(crate) enum PhysLayerImpl {
    Tcp(tokio::net::TcpStream),
    #[cfg(feature = "serial")]
    Serial(crate::serial::timing::SerialPort),
    // TLS type is boxed because its size is huge
    #[cfg(feature = "enable-tls")]
    Tls(Box<tokio_rustls::TlsStream<tokio::net::TcpStream>>),
    #[cfg(test)]
    Mock(sfio_tokio_mock_io::Mock),
    /// unlike `Mock`, writes stay pending while the pipe is full
    #[cfg(test)]
    Duplex(tokio::io::DuplexStream),
    #[cfg(all(test, feature = "enable-tls"))]
    TlsDuplex(Box<tokio_rustls::TlsStream<tokio::io::DuplexStream>>),
    /// a pipe timed as a serial line at a baud rate
    #[cfg(all(test, feature = "serial"))]
    SerialDuplex(crate::serial::timing::SerialPort<tokio::io::DuplexStream>),
}

impl std::fmt::Debug for PhysLayer {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match &self.layer {
            PhysLayerImpl::Tcp(_) => f.write_str("Tcp"),
            #[cfg(feature = "serial")]
            PhysLayerImpl::Serial(_) => f.write_str("Serial"),
            #[cfg(feature = "enable-tls")]
            PhysLayerImpl::Tls(_) => f.write_str("Tls"),
            #[cfg(test)]
            PhysLayerImpl::Mock(_) => f.write_str("Mock"),
            #[cfg(test)]
            PhysLayerImpl::Duplex(_) => f.write_str("Duplex"),
            #[cfg(all(test, feature = "enable-tls"))]
            PhysLayerImpl::TlsDuplex(_) => f.write_str("TlsDuplex"),
            #[cfg(all(test, feature = "serial"))]
            PhysLayerImpl::SerialDuplex(_) => f.write_str("SerialDuplex"),
        }
    }
}

impl PhysLayer {
    pub(crate) fn new_tcp(socket: tokio::net::TcpStream) -> Self {
        Self {
            layer: PhysLayerImpl::Tcp(socket),
        }
    }

    /// A layer on a serial port, timed for the `baud_rate` the port was configured with
    #[cfg(feature = "serial")]
    pub(crate) fn new_serial(stream: tokio_serial::SerialStream, baud_rate: u32) -> Self {
        Self {
            layer: PhysLayerImpl::Serial(crate::serial::timing::SerialPort::new(stream, baud_rate)),
        }
    }

    #[cfg(feature = "enable-tls")]
    pub(crate) fn new_tls(socket: tokio_rustls::TlsStream<tokio::net::TcpStream>) -> Self {
        Self {
            layer: PhysLayerImpl::Tls(Box::new(socket)),
        }
    }

    #[cfg(test)]
    pub(crate) fn new_mock(mock: sfio_tokio_mock_io::Mock) -> Self {
        Self {
            layer: PhysLayerImpl::Mock(mock),
        }
    }

    #[cfg(test)]
    pub(crate) fn new_duplex(stream: tokio::io::DuplexStream) -> Self {
        Self {
            layer: PhysLayerImpl::Duplex(stream),
        }
    }

    /// A pipe timed as a serial line at `baud_rate` that opens now
    #[cfg(all(test, feature = "serial"))]
    pub(crate) fn new_serial_duplex(stream: tokio::io::DuplexStream, baud_rate: u32) -> Self {
        Self {
            layer: PhysLayerImpl::SerialDuplex(crate::serial::timing::SerialPort::new(
                stream, baud_rate,
            )),
        }
    }

    pub(crate) async fn read(
        &mut self,
        buffer: &mut [u8],
        decode_level: PhysDecodeLevel,
    ) -> Result<usize, std::io::Error> {
        let length = match &mut self.layer {
            PhysLayerImpl::Tcp(x) => x.read(buffer).await?,
            #[cfg(feature = "serial")]
            PhysLayerImpl::Serial(x) => x.read(buffer).await?,
            #[cfg(feature = "enable-tls")]
            PhysLayerImpl::Tls(x) => x.read(buffer).await?,
            #[cfg(test)]
            PhysLayerImpl::Mock(x) => x.read(buffer).await?,
            #[cfg(test)]
            PhysLayerImpl::Duplex(x) => x.read(buffer).await?,
            #[cfg(all(test, feature = "enable-tls"))]
            PhysLayerImpl::TlsDuplex(x) => x.read(buffer).await?,
            #[cfg(all(test, feature = "serial"))]
            PhysLayerImpl::SerialDuplex(x) => x.read(buffer).await?,
        };

        if decode_level.enabled() {
            if let Some(x) = buffer.get(0..length) {
                tracing::info!("PHYS RX - {}", PhysDisplay::new(decode_level, x))
            }
        }

        Ok(length)
    }

    /// When the line went, or is expected to go, quiet after the last write: for a serial port,
    /// the estimated end of the transmission, which its driver may still be sending; otherwise now
    pub(crate) fn quiet_from(&self) -> tokio::time::Instant {
        #[cfg(feature = "serial")]
        if let PhysLayerImpl::Serial(port) = &self.layer {
            return port.quiet_from();
        }
        #[cfg(all(test, feature = "serial"))]
        if let PhysLayerImpl::SerialDuplex(port) = &self.layer {
            return port.quiet_from();
        }
        tokio::time::Instant::now()
    }

    /// Write all of `data`, logging it first, or fail with [`ErrorKind::TimedOut`] if that takes
    /// longer than [`WRITE_TIMEOUT`]. A TLS stream is flushed within the same time
    ///
    /// On a serial port the write starts once the line has been quiet for t3.5. A write that
    /// fails, or is dropped before it completes, may have sent part of the data, so the session
    /// ends.
    pub(crate) fn write<'a>(
        &'a mut self,
        data: &'a [u8],
        decode_level: PhysDecodeLevel,
    ) -> impl Future<Output = std::io::Result<()>> + 'a {
        log_tx(decode_level, data);
        within_write_timeout(self.write_all(data))
    }

    /// [`Self::write`] without waiting for a serial line's gap: a server session's core keeps it
    pub(crate) fn write_now<'a>(
        &'a mut self,
        data: &'a [u8],
        decode_level: PhysDecodeLevel,
    ) -> impl Future<Output = std::io::Result<()>> + 'a {
        log_tx(decode_level, data);
        within_write_timeout(self.write_all_now(data))
    }

    async fn write_all(&mut self, data: &[u8]) -> std::io::Result<()> {
        match &mut self.layer {
            #[cfg(feature = "serial")]
            PhysLayerImpl::Serial(x) => x.write(data).await,
            #[cfg(all(test, feature = "serial"))]
            PhysLayerImpl::SerialDuplex(x) => x.write(data).await,
            _ => self.write_all_now(data).await,
        }
    }

    async fn write_all_now(&mut self, data: &[u8]) -> std::io::Result<()> {
        match &mut self.layer {
            PhysLayerImpl::Tcp(x) => x.write_all(data).await,
            #[cfg(feature = "serial")]
            PhysLayerImpl::Serial(x) => x.write_now(data).await,
            #[cfg(feature = "enable-tls")]
            PhysLayerImpl::Tls(x) => write_flushed(x.as_mut(), data).await,
            #[cfg(test)]
            PhysLayerImpl::Mock(x) => x.write_all(data).await,
            #[cfg(test)]
            PhysLayerImpl::Duplex(x) => x.write_all(data).await,
            #[cfg(all(test, feature = "enable-tls"))]
            PhysLayerImpl::TlsDuplex(x) => write_flushed(x.as_mut(), data).await,
            #[cfg(all(test, feature = "serial"))]
            PhysLayerImpl::SerialDuplex(x) => x.write_now(data).await,
        }
    }
}

/// Run `write` for up to [`WRITE_TIMEOUT`]: a peer that stops reading would otherwise hold a session
/// in it for as long as the connection lasts, since nothing else is done meanwhile
async fn within_write_timeout<F>(write: F) -> std::io::Result<()>
where
    F: Future<Output = std::io::Result<()>>,
{
    match tokio::time::timeout(WRITE_TIMEOUT, write).await {
        Ok(result) => result,
        Err(_) => {
            tracing::warn!("a write didn't complete within {WRITE_TIMEOUT:?}");
            Err(ErrorKind::TimedOut.into())
        }
    }
}

/// Write all of `data` to a TLS stream, then flush it: tokio-rustls returns from a write once rustls
/// took the data, which can leave part of it unsent, and a later read doesn't send it
#[cfg(feature = "enable-tls")]
async fn write_flushed<S: tokio::io::AsyncWrite + Unpin>(
    stream: &mut S,
    data: &[u8],
) -> std::io::Result<()> {
    stream.write_all(data).await?;
    stream.flush().await
}

/// Log a write of `data` at `level`
fn log_tx(level: PhysDecodeLevel, data: &[u8]) {
    if level.enabled() {
        tracing::info!("PHYS TX - {}", PhysDisplay::new(level, data));
    }
}

pub(crate) struct PhysDisplay<'a> {
    level: PhysDecodeLevel,
    data: &'a [u8],
}

impl<'a> PhysDisplay<'a> {
    pub(crate) fn new(level: PhysDecodeLevel, data: &'a [u8]) -> Self {
        PhysDisplay { level, data }
    }
}

impl<'a> std::fmt::Display for PhysDisplay<'a> {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{} bytes", self.data.len())?;
        if self.level.data_enabled() {
            format_bytes(f, self.data)?;
        }
        Ok(())
    }
}

const BYTES_PER_DECODE_LINE: usize = 18;

pub(crate) fn format_bytes(f: &mut std::fmt::Formatter, bytes: &[u8]) -> std::fmt::Result {
    let (lines, last) = bytes.as_chunks::<BYTES_PER_DECODE_LINE>();
    // the bytes after the whole lines, if there are any, make a shorter last line
    let last = (!last.is_empty()).then_some(last);
    for line in lines.iter().map(|line| line.as_slice()).chain(last) {
        writeln!(f)?;
        let mut first = true;
        for byte in line {
            if !first {
                f.write_char(' ')?;
            }
            first = false;
            write!(f, "{byte:02X?}")?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(level: PhysDecodeLevel, count: u8) -> Vec<String> {
        let bytes: Vec<u8> = (0..count).collect();
        PhysDisplay::new(level, &bytes)
            .to_string()
            .split('\n')
            .map(String::from)
            .collect()
    }

    #[tokio::test]
    async fn tcp_streams_get_nodelay() {
        crate::common::test_support::watchdog(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let (stream, _accepted) =
                tokio::try_join!(tokio::net::TcpStream::connect(addr), listener.accept()).unwrap();
            stream.set_nodelay(false).unwrap();

            <tokio::net::TcpStream as Socket>::set_nodelay(&stream);
            assert!(stream.nodelay().unwrap());
        })
        .await;
    }

    /// The server's end of a TLS connection over a pipe that holds less than a frame, and the client
    #[cfg(feature = "enable-tls")]
    async fn tls_over_a_small_pipe() -> (
        PhysLayer,
        tokio_rustls::client::TlsStream<tokio::io::DuplexStream>,
    ) {
        use crate::tcp::tls::test_util::{handshake_as_client, server_config};
        use crate::tcp::tls::{handshake_timeout, MinTlsVersion};

        let (local, peer) = tokio::io::duplex(64);
        let config = server_config(MinTlsVersion::V1_2);
        // a TLS 1.3 server sends session tickets after the client is done, which would fill the pipe
        let versions = sfio_rustls_config::ProtocolVersions::new().enable_v12();
        let (server, client) = tokio::join!(
            config.handle_connection(handshake_timeout(), local, None),
            handshake_as_client(peer, versions)
        );
        let Ok((phys, _)) = server else {
            panic!("the handshake failed");
        };
        (phys, client.unwrap())
    }

    // catches a write that returns once rustls took the frame: what didn't fit the socket then
    // stays in its buffer, since reading never sends it
    #[cfg(feature = "enable-tls")]
    #[tokio::test(start_paused = true)]
    async fn a_tls_write_returns_once_the_whole_frame_is_on_the_socket() {
        const FRAME: [u8; 260] = [0xAB; 260];
        const LEVEL: PhysDecodeLevel = PhysDecodeLevel::Nothing;

        crate::common::test_support::watchdog(async {
            let (mut phys, mut client) = tls_over_a_small_pipe().await;
            let mut received = [0; FRAME.len()];

            let mut write = tokio_test::task::spawn(phys.write(&FRAME, LEVEL));
            assert!(write.poll().is_pending());
            let (written, read) = tokio::join!(write, client.read_exact(&mut received));
            written.unwrap();
            read.unwrap();
            assert_eq!(received, FRAME);

            let mut write = tokio_test::task::spawn(phys.write_now(&FRAME, LEVEL));
            assert!(write.poll().is_pending());
            let (written, read) = tokio::join!(write, client.read_exact(&mut received));
            written.unwrap();
            read.unwrap();
            assert_eq!(received, FRAME);
        })
        .await;
    }

    // catches a write with no timeout, which a peer that stops reading stalls for good, and a
    // timeout reported as another kind of error
    #[tokio::test(start_paused = true)]
    async fn a_write_that_outlasts_the_write_timeout_fails_as_timed_out() {
        crate::common::test_support::watchdog(async {
            // room for part of the data, and a peer that reads nothing
            let (stream, _peer) = tokio::io::duplex(4);
            let mut phys = PhysLayer::new_duplex(stream);

            let started = tokio::time::Instant::now();
            let result = phys.write(&[0; 8], PhysDecodeLevel::Nothing).await;
            assert_eq!(result.map_err(|err| err.kind()), Err(ErrorKind::TimedOut));
            assert_eq!(started.elapsed(), Duration::from_secs(30));
        })
        .await;
    }

    // catches a timeout that covers a TLS write and not its flush, which is what a peer that
    // stops reading stalls once rustls took the data
    #[cfg(feature = "enable-tls")]
    #[tokio::test(start_paused = true)]
    async fn a_tls_flush_that_outlasts_the_write_timeout_fails_as_timed_out() {
        crate::common::test_support::watchdog(async {
            let (mut phys, _client) = tls_over_a_small_pipe().await;

            let started = tokio::time::Instant::now();
            let result = phys.write(&[0; 260], PhysDecodeLevel::Nothing).await;
            assert_eq!(result.map_err(|err| err.kind()), Err(ErrorKind::TimedOut));
            assert_eq!(started.elapsed(), Duration::from_secs(30));
        })
        .await;
    }

    const FIRST: &str = "00 01 02 03 04 05 06 07 08 09 0A 0B 0C 0D 0E 0F 10 11";
    const SECOND: &str = "12 13 14 15 16 17 18 19 1A 1B 1C 1D 1E 1F 20 21 22 23";

    #[test]
    fn data_is_shown_in_hex_eighteen_bytes_to_a_line() {
        assert_eq!(lines(PhysDecodeLevel::Data, 0), ["0 bytes"]);
        assert_eq!(lines(PhysDecodeLevel::Data, 1), ["1 bytes", "00"]);
        assert_eq!(lines(PhysDecodeLevel::Data, 18), ["18 bytes", FIRST]);
        assert_eq!(lines(PhysDecodeLevel::Data, 19), ["19 bytes", FIRST, "12"]);
        assert_eq!(
            lines(PhysDecodeLevel::Data, 36),
            ["36 bytes", FIRST, SECOND]
        );
        assert_eq!(lines(PhysDecodeLevel::Length, 36), ["36 bytes"]);
    }
}
