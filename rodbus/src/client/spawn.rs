// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The functions that created and spawned a client's task before the builders

#[cfg(feature = "serial")]
use std::num::NonZeroUsize;

use tracing::Span;

use crate::client::{
    Channel, ClientState, ClientTask, HostAddr, Listener, NullListener, RetryStrategy, TcpClient,
};
#[cfg(feature = "serial")]
use crate::client::{PortState, RtuClient};
use crate::decode::DecodeLevel;
#[cfg(feature = "enable-tls")]
use crate::tcp::tls::client::TlsClientConfig;
use crate::ClientOptions;

/// The client the TCP and TLS functions below create, before TLS is selected
fn tcp_client(
    host: HostAddr,
    retry: Box<dyn RetryStrategy>,
    listener: Option<Box<dyn Listener<ClientState>>>,
    options: ClientOptions,
) -> TcpClient {
    let mut client = TcpClient::new(host)
        .retry(retry)
        .listener(listener.unwrap_or_else(|| NullListener::create()));
    client.config.options = options;
    client
}

/// Spawn the task of a client that was just built, and return its channel
fn spawn((channel, task): (Channel, ClientTask)) -> Channel {
    tokio::spawn(task.run());
    channel
}

/// Spawns a TCP client task, as `TcpClient::new(host)` with these settings does once its task is
/// spawned. A `max_queued_requests` of zero is treated as one.
///
/// `WARNING`: This function must be called from within the context of the Tokio runtime or it will panic.
#[doc(hidden)]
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
    spawn_tcp_client_task_with_options(host, retry, listener, options)
}

/// Spawns a TCP client task, as `TcpClient::new(host)` with these settings does once its task is
/// spawned.
///
/// `WARNING`: This function must be called from within the context of the Tokio runtime or it will panic.
#[doc(hidden)]
pub fn spawn_tcp_client_task_with_options(
    host: HostAddr,
    retry: Box<dyn RetryStrategy>,
    listener: Option<Box<dyn Listener<ClientState>>>,
    client_options: ClientOptions,
) -> Channel {
    spawn(tcp_client(host, retry, listener, client_options).task())
}

/// Creates a TCP client task, as `TcpClient::new(host)` with these settings and `task` do, but
/// with no tracing span.
#[doc(hidden)]
pub fn create_tcp_client_task_with_options(
    host: HostAddr,
    retry: Box<dyn RetryStrategy>,
    listener: Option<Box<dyn Listener<ClientState>>>,
    client_options: ClientOptions,
) -> (Channel, ClientTask) {
    tcp_client(host, retry, listener, client_options).with_span(Span::none())
}

/// The client the RTU functions below create
#[cfg(feature = "serial")]
fn rtu_client(
    path: &str,
    serial_settings: crate::serial::SerialSettings,
    max_queued_requests: usize,
    retry: Box<dyn RetryStrategy>,
    decode: DecodeLevel,
    listener: Option<Box<dyn Listener<PortState>>>,
) -> RtuClient {
    let max_queued_requests = NonZeroUsize::new(max_queued_requests).unwrap_or(NonZeroUsize::MIN);
    RtuClient::new(path, serial_settings)
        .max_queued_requests(max_queued_requests)
        .retry(retry)
        .decode_level(decode)
        .listener(listener.unwrap_or_else(|| NullListener::create()))
}

/// Spawns an RTU client task, as `RtuClient::new(path, serial_settings)` with these settings does
/// once its task is spawned. A `max_queued_requests` of zero is treated as one.
///
/// `WARNING`: This function must be called from within the context of the Tokio runtime or it will panic.
#[cfg(feature = "serial")]
#[doc(hidden)]
pub fn spawn_rtu_client_task(
    path: &str,
    serial_settings: crate::serial::SerialSettings,
    max_queued_requests: usize,
    retry: Box<dyn RetryStrategy>,
    decode: DecodeLevel,
    listener: Option<Box<dyn Listener<PortState>>>,
) -> Channel {
    let client = rtu_client(
        path,
        serial_settings,
        max_queued_requests,
        retry,
        decode,
        listener,
    );
    spawn(client.task())
}

/// Creates an RTU client task, as `RtuClient::new(path, serial_settings)` with these settings and
/// `task` do, but with no tracing span. A `max_queued_requests` of zero is treated as one.
#[cfg(feature = "serial")]
#[doc(hidden)]
pub fn create_rtu_client_task(
    path: &str,
    serial_settings: crate::serial::SerialSettings,
    max_queued_requests: usize,
    retry: Box<dyn RetryStrategy>,
    decode: DecodeLevel,
    listener: Option<Box<dyn Listener<PortState>>>,
) -> (Channel, ClientTask) {
    let client = rtu_client(
        path,
        serial_settings,
        max_queued_requests,
        retry,
        decode,
        listener,
    );
    client.with_span(Span::none())
}

/// Spawns a TLS client task, as `TcpClient::new(host)` with these settings and `tls(tls_config)`
/// does once its task is spawned. A `max_queued_requests` of zero is treated as one.
///
/// `WARNING`: This function must be called from within the context of the Tokio runtime or it will panic.
#[cfg(feature = "enable-tls")]
#[doc(hidden)]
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
    spawn(
        tcp_client(host, retry, listener, options)
            .tls(tls_config)
            .task(),
    )
}

/// Creates a TLS client task, as `TcpClient::new(host)` with these settings, `tls(tls_config)`
/// and `task` do, but with no tracing span.
#[cfg(feature = "enable-tls")]
#[doc(hidden)]
pub fn create_tls_client_task_with_options(
    host: HostAddr,
    retry: Box<dyn RetryStrategy>,
    tls_config: TlsClientConfig,
    listener: Option<Box<dyn Listener<ClientState>>>,
    client_options: ClientOptions,
) -> (Channel, ClientTask) {
    tcp_client(host, retry, listener, client_options)
        .tls(tls_config)
        .with_span(Span::none())
}
