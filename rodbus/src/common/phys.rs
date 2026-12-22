// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::fmt::Write;
use std::io::ErrorKind;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use rodbus_core::decode::PhysDecodeLevel;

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
    Serial(tokio_serial::SerialStream),
    // TLS type is boxed because its size is huge
    #[cfg(feature = "enable-tls")]
    Tls(Box<tokio_rustls::TlsStream<tokio::net::TcpStream>>),
    /// an in-memory pipe, whose writes stay pending while it's full
    #[cfg(test)]
    Duplex(tokio::io::DuplexStream),
    #[cfg(all(test, feature = "enable-tls"))]
    TlsDuplex(Box<tokio_rustls::TlsStream<tokio::io::DuplexStream>>),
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
            PhysLayerImpl::Duplex(_) => f.write_str("Duplex"),
            #[cfg(all(test, feature = "enable-tls"))]
            PhysLayerImpl::TlsDuplex(_) => f.write_str("TlsDuplex"),
        }
    }
}

impl PhysLayer {
    pub(crate) fn new_tcp(socket: tokio::net::TcpStream) -> Self {
        Self {
            layer: PhysLayerImpl::Tcp(socket),
        }
    }

    /// A layer on a serial port. The session's core keeps the silence between frames
    #[cfg(feature = "serial")]
    pub(crate) fn new_serial(stream: tokio_serial::SerialStream) -> Self {
        Self {
            layer: PhysLayerImpl::Serial(stream),
        }
    }

    #[cfg(feature = "enable-tls")]
    pub(crate) fn new_tls(socket: tokio_rustls::TlsStream<tokio::net::TcpStream>) -> Self {
        Self {
            layer: PhysLayerImpl::Tls(Box::new(socket)),
        }
    }

    #[cfg(test)]
    pub(crate) fn new_duplex(stream: tokio::io::DuplexStream) -> Self {
        Self {
            layer: PhysLayerImpl::Duplex(stream),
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
            PhysLayerImpl::Duplex(x) => x.read(buffer).await?,
            #[cfg(all(test, feature = "enable-tls"))]
            PhysLayerImpl::TlsDuplex(x) => x.read(buffer).await?,
        };

        if logs_reads_and_writes(decode_level) {
            if let Some(x) = buffer.get(0..length) {
                tracing::info!("PHYS RX - {}", PhysDisplay::new(decode_level, x))
            }
        }

        Ok(length)
    }

    /// Write all of `data`, logging it first, or fail with [`ErrorKind::TimedOut`] if that takes
    /// longer than [`WRITE_TIMEOUT`]. A TLS stream is flushed within the same time
    ///
    /// A write that fails, or is dropped before it completes, may have sent part of the data, so
    /// the session ends.
    pub(crate) async fn write(
        &mut self,
        data: &[u8],
        decode_level: PhysDecodeLevel,
    ) -> std::io::Result<()> {
        log_tx(decode_level, data);

        // a peer that stops reading would otherwise hold the session in this write for as long as the
        // connection lasts, since nothing else is done meanwhile
        match tokio::time::timeout(WRITE_TIMEOUT, self.write_all(data)).await {
            Ok(result) => result,
            Err(_) => {
                tracing::warn!("a write didn't complete within {WRITE_TIMEOUT:?}");
                Err(ErrorKind::TimedOut.into())
            }
        }
    }

    /// Write all of `data`, however long that takes
    async fn write_all(&mut self, data: &[u8]) -> std::io::Result<()> {
        match &mut self.layer {
            PhysLayerImpl::Tcp(x) => x.write_all(data).await,
            #[cfg(feature = "serial")]
            PhysLayerImpl::Serial(x) => x.write_all(data).await,
            #[cfg(feature = "enable-tls")]
            PhysLayerImpl::Tls(x) => write_flushed(x.as_mut(), data).await,
            #[cfg(test)]
            PhysLayerImpl::Duplex(x) => x.write_all(data).await,
            #[cfg(all(test, feature = "enable-tls"))]
            PhysLayerImpl::TlsDuplex(x) => write_flushed(x.as_mut(), data).await,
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

/// Whether `level` logs the length of what is read and written
fn logs_reads_and_writes(level: PhysDecodeLevel) -> bool {
    match level {
        PhysDecodeLevel::Nothing => false,
        PhysDecodeLevel::Length | PhysDecodeLevel::Data => true,
    }
}

/// Whether `level` logs the bytes read and written as well as their length
fn logs_data(level: PhysDecodeLevel) -> bool {
    match level {
        PhysDecodeLevel::Nothing | PhysDecodeLevel::Length => false,
        PhysDecodeLevel::Data => true,
    }
}

/// Log a write of `data` at `level`
fn log_tx(level: PhysDecodeLevel, data: &[u8]) {
    if logs_reads_and_writes(level) {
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
        if logs_data(self.level) {
            format_bytes(f, self.data)?;
        }
        Ok(())
    }
}

/// How many bytes a line of decoded bytes shows
const BYTES_PER_DECODE_LINE: usize = 18;

/// Write `bytes` in hex, on lines of their own of [`BYTES_PER_DECODE_LINE`] each
fn format_bytes(f: &mut std::fmt::Formatter, bytes: &[u8]) -> std::fmt::Result {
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
        })
        .await;
    }

    // catches a serial layer that keeps a gap of its own on top of the session core's, and covers
    // the serial reads and writes, over a pseudo-terminal
    #[cfg(all(unix, feature = "serial"))]
    #[tokio::test(start_paused = true)]
    async fn a_serial_port_is_written_at_once_after_a_read() {
        crate::common::test_support::watchdog(async {
            let (mut peer, port) = tokio_serial::SerialStream::pair().unwrap();
            let mut phys = PhysLayer::new_serial(port);
            let mut buffer = [0; 8];

            peer.write_all(&[0x01]).await.unwrap();
            let length = phys.read(&mut buffer, PhysDecodeLevel::Nothing).await;
            assert_eq!(length.unwrap(), 1);
            assert_eq!(buffer[0], 0x01);

            let started = tokio::time::Instant::now();
            phys.write(&[0x02], PhysDecodeLevel::Nothing).await.unwrap();
            assert_eq!(started.elapsed(), Duration::ZERO);
            assert_eq!(peer.read(&mut buffer).await.unwrap(), 1);
            assert_eq!(buffer[0], 0x02);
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
