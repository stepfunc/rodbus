// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::net::{IpAddr, SocketAddr};

use crate::decode::DecodeLevel;

/// persistent communication channel such as a TCP connection
pub(crate) mod channel;
pub(crate) mod listener;
pub(crate) mod message;
pub(crate) mod requests;
pub(crate) mod session;
pub(crate) mod task;
#[cfg(test)]
pub(crate) mod test_support;

#[cfg(feature = "ffi")]
/// Only enabled for FFI builds
mod ffi_channel;

pub use crate::client::channel::*;
pub use crate::client::listener::*;
pub use crate::client::requests::write_multiple::WriteMultiple;
pub use crate::retry::*;
use crate::ClientOptions;

#[cfg(feature = "ffi")]
pub use ffi_channel::*;

#[cfg(feature = "enable-tls")]
pub use crate::tcp::tls::client::TlsClientConfig;
#[cfg(feature = "enable-tls")]
pub use crate::tcp::tls::*;

/// Represents the address of a remote host
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(
    feature = "serialization",
    derive(serde::Serialize, serde::Deserialize)
)]
pub struct HostAddr {
    addr: HostType,
    port: u16,
}

impl From<SocketAddr> for HostAddr {
    fn from(x: SocketAddr) -> Self {
        HostAddr::ip(x.ip(), x.port())
    }
}

impl std::fmt::Display for HostAddr {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match &self.addr {
            HostType::Dns(x) => write!(f, "{}:{}", x, self.port),
            HostType::IpAddr(x) => write!(f, "{}:{}", x, self.port),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(
    feature = "serialization",
    derive(serde::Serialize, serde::Deserialize)
)]
enum HostType {
    Dns(String),
    IpAddr(IpAddr),
}

impl HostAddr {
    /// Construct a `HostAddr` from an IP address and port
    pub fn ip(ip: IpAddr, port: u16) -> Self {
        Self {
            addr: HostType::IpAddr(ip),
            port,
        }
    }

    /// Construct a `HostAddr` from a DNS name and port
    pub fn dns(name: String, port: u16) -> Self {
        Self {
            addr: HostType::Dns(name),
            port,
        }
    }

    pub(crate) async fn connect_tcp(&self) -> std::io::Result<tokio::net::TcpStream> {
        match &self.addr {
            HostType::Dns(x) => tokio::net::TcpStream::connect((x.as_str(), self.port)).await,
            HostType::IpAddr(x) => tokio::net::TcpStream::connect((*x, self.port)).await,
        }
    }
}

/// Spawns a channel task onto the runtime that maintains a TCP connection and processes
/// requests. The task completes when the returned channel handle is dropped or
/// [`Channel::shutdown`] is called.
///
/// The channel uses the provided [`RetryStrategy`] to pause between failed connection attempts
///
/// The channel is created disabled: it doesn't connect until [`Channel::enable`] is called, and
/// requests made before that fail with [`RequestError::NoConnection`](crate::RequestError::NoConnection).
///
/// * `host` - Address/port of the remote server. Can be an IP address or name on which to perform DNS resolution.
/// * `max_queued_requests` - The maximum size of the request queue (clamped to at least 1 and at most what the runtime supports)
/// * `retry` - A boxed trait object that controls when the connection is retried on failure
/// * `decode_level` - Decode log level
/// * `listener` - Optional callback to monitor the TCP connection state
///
/// `WARNING`: This function must be called from within the context of the Tokio runtime or it will panic.
pub fn spawn_tcp_client_task(
    host: HostAddr,
    max_queued_requests: usize,
    retry: Box<dyn RetryStrategy>,
    decode_level: DecodeLevel,
    listener: Option<Box<dyn Listener<ClientState>>>,
) -> Channel {
    let options = ClientOptions::default()
        .decode_level(decode_level)
        .max_queued_requests(max_queued_requests);
    crate::tcp::client::spawn_tcp_channel(
        host,
        retry,
        listener.unwrap_or_else(|| NullListener::create()),
        options,
    )
}

/// Spawns a channel task onto the runtime that maintains a TCP connection and processes
/// requests. The task completes when the returned channel handle is dropped or
/// [`Channel::shutdown`] is called.
///
/// The channel uses the provided [`RetryStrategy`] to pause between failed connection attempts
///
/// The channel is created disabled: it doesn't connect until [`Channel::enable`] is called, and
/// requests made before that fail with [`RequestError::NoConnection`](crate::RequestError::NoConnection).
///
/// * `host` - Address/port of the remote server. Can be an IP address or name on which to perform DNS resolution.
/// * `retry` - A boxed trait object that controls when the connection is retried on failure
/// * `listener` - Optional callback to monitor the TCP connection state
/// * `client_options` - A builder that contains various client options.
///
/// `WARNING`: This function must be called from within the context of the Tokio runtime or it will panic.
pub fn spawn_tcp_client_task_with_options(
    host: HostAddr,
    retry: Box<dyn RetryStrategy>,
    listener: Option<Box<dyn Listener<ClientState>>>,
    client_options: ClientOptions,
) -> Channel {
    crate::tcp::client::spawn_tcp_channel(
        host,
        retry,
        listener.unwrap_or_else(|| NullListener::create()),
        client_options,
    )
}

/// Creates a channel task that maintains a TCP connection and processes requests, but does
/// **not** spawn it. It is the caller's responsibility to run the returned [`ClientTask`] onto a
/// runtime, e.g. `tokio::spawn(task.run())`. The task completes when the returned [`Channel`]
/// handle is dropped or [`Channel::shutdown`] is called.
///
/// Unlike [`spawn_tcp_client_task_with_options`], no tracing span is attached to the task, so the
/// caller may wrap [`ClientTask::run`] with their own instrumentation before spawning it.
///
/// The channel uses the provided [`RetryStrategy`] to pause between failed connection attempts
///
/// The channel is created disabled: it doesn't connect until [`Channel::enable`] is called, and
/// requests made before that fail with [`RequestError::NoConnection`](crate::RequestError::NoConnection).
///
/// * `host` - Address/port of the remote server. Can be an IP address or name on which to perform DNS resolution.
/// * `retry` - A boxed trait object that controls when the connection is retried on failure
/// * `listener` - Optional callback to monitor the TCP connection state
/// * `client_options` - A builder that contains various client options.
pub fn create_tcp_client_task_with_options(
    host: HostAddr,
    retry: Box<dyn RetryStrategy>,
    listener: Option<Box<dyn Listener<ClientState>>>,
    client_options: ClientOptions,
) -> (Channel, ClientTask) {
    crate::tcp::client::create_channel(
        host,
        crate::tcp::client::TcpTaskConnectionHandler::Tcp,
        retry,
        client_options,
        listener.unwrap_or_else(|| NullListener::create()),
    )
}

/// Spawns a channel task onto the runtime that opens a serial port and processes
/// requests. The task completes when the returned channel handle is dropped or
/// [`Channel::shutdown`] is called.
///
/// The channel uses the provided [`RetryStrategy`] to pause between failed attempts to open the
/// serial port or after the serial port fails.
///
/// The channel is created disabled: it doesn't open the serial port until [`Channel::enable`] is
/// called, and requests made before that fail with
/// [`RequestError::NoConnection`](crate::RequestError::NoConnection).
///
/// * `path` - Path to the serial device. Generally `/dev/tty0` on Linux and `COM1` on Windows.
/// * `serial_settings` - Serial port settings
/// * `max_queued_requests` - The maximum size of the request queue (clamped to at least 1 and at most what the runtime supports)
/// * `retry` - A boxed trait object that controls when opening the serial port is retried on failure
/// * `decode` - Decode log level
/// * `listener` - Optional callback to monitor the state of the serial port
///
/// `WARNING`: This function must be called from within the context of the Tokio runtime or it will panic.
#[cfg(feature = "serial")]
pub fn spawn_rtu_client_task(
    path: &str,
    serial_settings: crate::serial::SerialSettings,
    max_queued_requests: usize,
    retry: Box<dyn RetryStrategy>,
    decode: DecodeLevel,
    listener: Option<Box<dyn Listener<PortState>>>,
) -> Channel {
    crate::serial::client::spawn_rtu_channel(
        path,
        serial_settings,
        max_queued_requests,
        retry,
        decode,
        listener.unwrap_or_else(|| NullListener::create()),
    )
}

/// Creates a channel task that opens a serial port and processes requests, but does **not**
/// spawn it. It is the caller's responsibility to run the returned [`ClientTask`] onto a runtime,
/// e.g. `tokio::spawn(task.run())`. The task completes when the returned [`Channel`] handle is
/// dropped or [`Channel::shutdown`] is called.
///
/// Unlike [`spawn_rtu_client_task`], no tracing span is attached to the task, so the caller may
/// wrap [`ClientTask::run`] with their own instrumentation before spawning it.
///
/// The channel uses the provided [`RetryStrategy`] to pause between failed attempts to open the
/// serial port or after the serial port fails.
///
/// The channel is created disabled: it doesn't open the serial port until [`Channel::enable`] is
/// called, and requests made before that fail with
/// [`RequestError::NoConnection`](crate::RequestError::NoConnection).
///
/// * `path` - Path to the serial device. Generally `/dev/tty0` on Linux and `COM1` on Windows.
/// * `serial_settings` - Serial port settings
/// * `max_queued_requests` - The maximum size of the request queue (clamped to at least 1 and at most what the runtime supports)
/// * `retry` - A boxed trait object that controls when opening the serial port is retried on failure
/// * `decode` - Decode log level
/// * `listener` - Optional callback to monitor the state of the serial port
#[cfg(feature = "serial")]
pub fn create_rtu_client_task(
    path: &str,
    serial_settings: crate::serial::SerialSettings,
    max_queued_requests: usize,
    retry: Box<dyn RetryStrategy>,
    decode: DecodeLevel,
    listener: Option<Box<dyn Listener<PortState>>>,
) -> (Channel, ClientTask) {
    crate::serial::client::create_rtu_channel(
        path,
        serial_settings,
        max_queued_requests,
        retry,
        decode,
        listener.unwrap_or_else(|| NullListener::create()),
    )
}

/// Spawns a channel task onto the runtime that maintains a TLS connection and processes
/// requests. The task completes when the returned channel handle is dropped or
/// [`Channel::shutdown`] is called.
///
/// The channel uses the provided [`RetryStrategy`] to pause between failed connection attempts
///
/// The channel is created disabled: it doesn't connect until [`Channel::enable`] is called, and
/// requests made before that fail with [`RequestError::NoConnection`](crate::RequestError::NoConnection).
///
/// * `host` - Address/port of the remote server. Can be an IP address or name on which to perform DNS resolution.
/// * `max_queued_requests` - The maximum size of the request queue (clamped to at least 1 and at most what the runtime supports)
/// * `retry` - A boxed trait object that controls when the connection is retried on failure
/// * `tls_config` - TLS configuration
/// * `decode_level` - Decode log level
/// * `listener` - Optional callback to monitor the TLS connection state
///
/// `WARNING`: This function must be called from within the context of the Tokio runtime or it will panic.
#[cfg(feature = "enable-tls")]
pub fn spawn_tls_client_task(
    host: HostAddr,
    max_queued_requests: usize,
    retry: Box<dyn RetryStrategy>,
    tls_config: TlsClientConfig,
    decode_level: DecodeLevel,
    listener: Option<Box<dyn Listener<ClientState>>>,
) -> Channel {
    let options = ClientOptions::default()
        .decode_level(decode_level)
        .max_queued_requests(max_queued_requests);

    spawn_tls_channel(
        host,
        retry,
        tls_config,
        options,
        listener.unwrap_or_else(|| NullListener::create()),
    )
}

/// Creates a channel task that maintains a TLS connection and processes requests, but does
/// **not** spawn it. It is the caller's responsibility to run the returned [`ClientTask`] onto a
/// runtime, e.g. `tokio::spawn(task.run())`. The task completes when the returned [`Channel`]
/// handle is dropped or [`Channel::shutdown`] is called.
///
/// Unlike [`spawn_tls_client_task`], no tracing span is attached to the task, so the caller may
/// wrap [`ClientTask::run`] with their own instrumentation before spawning it.
///
/// The channel uses the provided [`RetryStrategy`] to pause between failed connection attempts
///
/// The channel is created disabled: it doesn't connect until [`Channel::enable`] is called, and
/// requests made before that fail with [`RequestError::NoConnection`](crate::RequestError::NoConnection).
///
/// * `host` - Address/port of the remote server. Can be an IP address or name on which to perform DNS resolution.
/// * `retry` - A boxed trait object that controls when the connection is retried on failure
/// * `tls_config` - TLS configuration
/// * `listener` - Optional callback to monitor the TLS connection state
/// * `client_options` - A builder that contains various client options.
#[cfg(feature = "enable-tls")]
pub fn create_tls_client_task_with_options(
    host: HostAddr,
    retry: Box<dyn RetryStrategy>,
    tls_config: TlsClientConfig,
    listener: Option<Box<dyn Listener<ClientState>>>,
    client_options: ClientOptions,
) -> (Channel, ClientTask) {
    crate::tcp::client::create_channel(
        host,
        crate::tcp::client::TcpTaskConnectionHandler::Tls(tls_config),
        retry,
        client_options,
        listener.unwrap_or_else(|| NullListener::create()),
    )
}
