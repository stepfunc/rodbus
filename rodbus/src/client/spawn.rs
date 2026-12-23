// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The functions that created and spawned a client's task before the builders

#[cfg(feature = "serial")]
use std::num::NonZeroUsize;

use tracing::Span;

use rodbus_core::decode::DecodeLevel;

use crate::client::{
    Channel, ClientState, ClientTask, HostAddr, Listener, NullListener, RetryStrategy, TcpClient,
};
#[cfg(feature = "serial")]
use crate::client::{PortState, RtuClient};
#[cfg(feature = "enable-tls")]
use crate::tcp::tls::client::TlsClientConfig;
use crate::ClientOptions;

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
    spawn(tcp(host, max_queued_requests, retry, decode_level, listener).task())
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
    spawn(tcp_with_options(host, retry, listener, client_options).task())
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
    tcp_with_options(host, retry, listener, client_options).with_span(Span::none())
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
    let client = rtu(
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
    let client = rtu(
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
    let client = tls(
        host,
        max_queued_requests,
        retry,
        tls_config,
        decode_level,
        listener,
    );
    spawn(client.task())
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
    tls_with_options(host, retry, tls_config, listener, client_options).with_span(Span::none())
}

/// The client `spawn_tcp_client_task` creates
fn tcp(
    host: HostAddr,
    max_queued_requests: usize,
    retry: Box<dyn RetryStrategy>,
    decode_level: DecodeLevel,
    listener: Option<Box<dyn Listener<ClientState>>>,
) -> TcpClient {
    let options = ClientOptions::default()
        .decode_level(decode_level)
        .max_queued_requests(max_queued_requests);
    tcp_with_options(host, retry, listener, options)
}

/// The client the TCP functions that take [`ClientOptions`] create
fn tcp_with_options(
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

/// The client `spawn_tls_client_task` creates
#[cfg(feature = "enable-tls")]
fn tls(
    host: HostAddr,
    max_queued_requests: usize,
    retry: Box<dyn RetryStrategy>,
    tls_config: TlsClientConfig,
    decode_level: DecodeLevel,
    listener: Option<Box<dyn Listener<ClientState>>>,
) -> TcpClient {
    tcp(host, max_queued_requests, retry, decode_level, listener).tls(tls_config)
}

/// The client `create_tls_client_task_with_options` creates
#[cfg(feature = "enable-tls")]
fn tls_with_options(
    host: HostAddr,
    retry: Box<dyn RetryStrategy>,
    tls_config: TlsClientConfig,
    listener: Option<Box<dyn Listener<ClientState>>>,
    options: ClientOptions,
) -> TcpClient {
    tcp_with_options(host, retry, listener, options).tls(tls_config)
}

/// The client `spawn_rtu_client_task` and `create_rtu_client_task` create
#[cfg(feature = "serial")]
fn rtu(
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

#[cfg(test)]
mod tests {
    use crate::common::test_support::{decode_every_layer, watchdog};
    #[cfg(feature = "serial")]
    use crate::serial::client::test_util as port;
    #[cfg(feature = "serial")]
    use crate::serial::test_util::OTHER_SETTINGS;
    use crate::tcp::client::test_util::{assert_built_with, every_option, host, Event, Recorder};

    use super::*;

    // catches a TCP function that drops or replaces the host, its retry strategy, its listener or
    // one of its options, or connects with TLS
    #[tokio::test]
    async fn the_tcp_functions_configure_the_client_they_are_given() {
        let (recorder, events) = Recorder::new();
        let retry = Box::new(recorder.clone());
        let client = tcp(
            host(),
            3,
            retry,
            decode_every_layer(),
            Some(Box::new(recorder)),
        );
        let options = ClientOptions::default()
            .max_queued_requests(3)
            .decode_level(decode_every_layer());
        assert_built_with(client, events, options, None, "plain").await;

        let (recorder, events) = Recorder::new();
        let retry = Box::new(recorder.clone());
        let client = tcp_with_options(host(), retry, Some(Box::new(recorder)), every_option());
        assert_built_with(client, events, every_option(), None, "plain").await;
    }

    // catches a TLS function that connects without TLS, and what the test above does
    #[cfg(feature = "enable-tls")]
    #[tokio::test]
    async fn the_tls_functions_configure_the_client_they_are_given_and_select_tls() {
        use crate::tcp::tls::{test_util::client_config, MinTlsVersion};

        let (recorder, events) = Recorder::new();
        let retry = Box::new(recorder.clone());
        let client = tls(
            host(),
            3,
            retry,
            client_config(MinTlsVersion::V1_2),
            decode_every_layer(),
            Some(Box::new(recorder)),
        );
        let options = ClientOptions::default()
            .max_queued_requests(3)
            .decode_level(decode_every_layer());
        assert_built_with(client, events, options, None, "TLS").await;

        let (recorder, events) = Recorder::new();
        let retry = Box::new(recorder.clone());
        let client = tls_with_options(
            host(),
            retry,
            client_config(MinTlsVersion::V1_2),
            Some(Box::new(recorder)),
            every_option(),
        );
        assert_built_with(client, events, every_option(), None, "TLS").await;
    }

    // catches an RTU function that drops or replaces the path or a setting, or takes a queue of
    // zero as the builder's default
    #[cfg(feature = "serial")]
    #[tokio::test]
    async fn the_rtu_functions_configure_the_client_they_are_given_and_treat_a_queue_of_zero_as_one(
    ) {
        for (max_queued_requests, queued) in [(0, 1), (3, 3)] {
            let (retry, listener, recorded) = port::recorders();
            let client = rtu(
                port::PATH,
                OTHER_SETTINGS,
                max_queued_requests,
                retry,
                decode_every_layer(),
                Some(listener),
            );
            port::assert_built_with(client, recorded, queued).await;
        }
    }

    // catches a spawned task that doesn't run, or that its channel doesn't stop
    #[tokio::test(start_paused = true)]
    async fn a_spawned_task_runs_until_its_channel_shuts_it_down() {
        watchdog(async {
            let (recorder, mut events) = Recorder::new();
            let retry = Box::new(recorder.clone());
            let channel = spawn_tcp_client_task(
                host(),
                3,
                retry,
                DecodeLevel::nothing(),
                Some(Box::new(recorder)),
            );
            assert_eq!(
                events.recv().await,
                Some(Event::State(ClientState::Disabled))
            );
            channel.shutdown();
            assert_eq!(
                events.recv().await,
                Some(Event::State(ClientState::Shutdown))
            );
            // the listener and the strategy went with the task
            assert_eq!(events.recv().await, None);
        })
        .await;
    }
}
