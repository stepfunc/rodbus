// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::future::Future;
use std::time::Duration;

use tracing::{Instrument, Span};

use crate::client::message::{Command, Request, RequestDetails, Setting};
use crate::client::requests::write_multiple::{LimitedWrite, WriteMultiple};
use crate::common::cancellation::{ShutdownHandle, ShutdownSignal};
use crate::error::*;
use crate::types::{AddressRange, Indexed, UnitId};
use crate::DecodeLevel;

/// How many requests a client built without `max_queued_requests` queues
pub(crate) const DEFAULT_MAX_QUEUED_REQUESTS: usize = 16;

/// Async channel used to make requests. The associated task is shutdown when every handle is
/// dropped or [`Channel::shutdown`] is called.
#[derive(Debug, Clone)]
pub struct Channel {
    pub(crate) tx: tokio::sync::mpsc::Sender<Command>,
    pub(crate) shutdown: ShutdownHandle,
}

/// A client's task, which neither connects nor answers requests until it runs
///
/// [`TcpClient::task`](crate::client::TcpClient::task) and `RtuClient::task`, which needs the
/// `serial` feature, return it with its [`Channel`]. Drive it to completion by awaiting
/// [`ClientTask::run`], typically from within [`tokio::spawn`]. The task completes when every
/// associated [`Channel`] handle is dropped or [`Channel::shutdown`] is called.
///
/// The task runs in the client's tracing span: `Modbus-Client-TCP` or `Modbus-Client-TLS` with
/// the endpoint it connects to, or `Modbus-Client-RTU` with the serial port. `task` creates it, as
/// a child of the span that is current at that call. To log the client under a span of your own,
/// call `task` inside that span: one that instruments [`run`](ClientTask::run) isn't its parent.
pub struct ClientTask {
    inner: ClientTaskInner,
    shutdown: ShutdownSignal,
    span: Span,
}

impl std::fmt::Debug for ClientTask {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientTask").finish_non_exhaustive()
    }
}

enum ClientTaskInner {
    Tcp(crate::tcp::client::TcpChannelTask),
    #[cfg(test)]
    Memory(crate::tcp::client::TcpChannelTask<crate::tcp::client::test_util::MemoryConnector>),
    #[cfg(feature = "serial")]
    Serial(crate::serial::client::SerialChannelTask),
}

impl ClientTask {
    pub(crate) fn tcp(
        task: crate::tcp::client::TcpChannelTask,
        shutdown: ShutdownSignal,
        span: Span,
    ) -> Self {
        Self {
            inner: ClientTaskInner::Tcp(task),
            shutdown,
            span,
        }
    }

    #[cfg(test)]
    pub(crate) fn memory(
        task: crate::tcp::client::TcpChannelTask<crate::tcp::client::test_util::MemoryConnector>,
        shutdown: ShutdownSignal,
    ) -> Self {
        Self {
            inner: ClientTaskInner::Memory(task),
            shutdown,
            span: Span::none(),
        }
    }

    #[cfg(feature = "serial")]
    pub(crate) fn serial(
        task: crate::serial::client::SerialChannelTask,
        shutdown: ShutdownSignal,
        span: Span,
    ) -> Self {
        Self {
            inner: ClientTaskInner::Serial(task),
            shutdown,
            span,
        }
    }

    /// Run the channel task until every [`Channel`] handle is dropped or [`Channel::shutdown`] is
    /// called.
    pub fn run(self) -> impl Future<Output = ()> + Send {
        self.inner.run(self.shutdown).instrument(self.span)
    }
}

impl ClientTaskInner {
    async fn run(self, shutdown: ShutdownSignal) {
        match self {
            Self::Tcp(task) => task.run_until_shutdown(shutdown).await,
            #[cfg(test)]
            Self::Memory(task) => task.run_until_shutdown(shutdown).await,
            #[cfg(feature = "serial")]
            Self::Serial(task) => task.run_until_shutdown(shutdown).await,
        }
    }
}

/// Request parameters to dispatch the request to the proper device
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    feature = "serialization",
    derive(serde::Serialize, serde::Deserialize)
)]
pub struct RequestParam {
    /// Unit ID of the target device
    pub id: UnitId,
    /// Response timeout
    ///
    /// It starts once the request was sent, which on a serial port is after the delay between
    /// frames and the time the request takes on the line, estimated from the baud rate. A response
    /// that doesn't arrive in time is [`RequestError::ResponseTimeout`].
    ///
    /// Sending has a limit of its own: a request that can't be written within 30 seconds fails with
    /// [`RequestError::Io`] of kind [`std::io::ErrorKind::TimedOut`], and the connection (or serial
    /// port) is closed and reopened, whatever the channel's limit on consecutive response timeouts.
    ///
    /// A zero timeout is replaced by one millisecond; any other duration is used as given.
    pub response_timeout: Duration,
}

impl RequestParam {
    /// Create a new `RequestParam` from a `UnitId` and a [`response_timeout`](Self::response_timeout)
    pub fn new(id: UnitId, response_timeout: Duration) -> Self {
        Self {
            id,
            response_timeout,
        }
    }
}

impl Channel {
    /// Enable communications
    ///
    /// A channel is created disabled: it doesn't connect (or open its serial port) until this is
    /// called, and until then its requests fail with [`RequestError::NoConnection`].
    pub async fn enable(&self) -> Result<(), Shutdown> {
        self.send_setting(Setting::Enable).await
    }

    /// Disable communications
    pub async fn disable(&self) -> Result<(), Shutdown> {
        self.send_setting(Setting::Disable).await
    }

    /// Begin shutting down the channel task, even if one or more [`Channel`] handles are still alive
    ///
    /// Active work is cancelled at its next suspension point. A request already on the wire is
    /// abandoned, and every queued request fails with [`RequestError::Shutdown`]. A write that was
    /// already transmitted may still be applied by the server, so its outcome is indeterminate.
    ///
    /// The task reports the terminal state to its listener before completing, so a
    /// [`Listener`](crate::client::Listener) that never completes that update keeps the task alive.
    /// Calling this more than once, or after the task has already terminated, has no effect.
    pub fn shutdown(&self) {
        self.shutdown.cancel();
    }

    /// Read coils from the server
    ///
    /// On success, the result contains exactly `range.count` values in ascending address order
    /// starting at `range.start`. See [`Indexed`] for details.
    pub async fn read_coils(
        &self,
        param: RequestParam,
        range: AddressRange,
    ) -> Result<Vec<Indexed<bool>>, RequestError> {
        self.request(param, range.of_read_bits()?, RequestDetails::read_coils)
            .await
    }

    /// Read discrete inputs from the server
    ///
    /// On success, the result contains exactly `range.count` values in ascending address order
    /// starting at `range.start`. See [`Indexed`] for details.
    pub async fn read_discrete_inputs(
        &self,
        param: RequestParam,
        range: AddressRange,
    ) -> Result<Vec<Indexed<bool>>, RequestError> {
        self.request(
            param,
            range.of_read_bits()?,
            RequestDetails::read_discrete_inputs,
        )
        .await
    }

    /// Read holding registers from the server
    ///
    /// On success, the result contains exactly `range.count` values in ascending address order
    /// starting at `range.start`. See [`Indexed`] for details.
    pub async fn read_holding_registers(
        &self,
        param: RequestParam,
        range: AddressRange,
    ) -> Result<Vec<Indexed<u16>>, RequestError> {
        self.request(
            param,
            range.of_read_registers()?,
            RequestDetails::read_holding_registers,
        )
        .await
    }

    /// Read input registers from the server
    ///
    /// On success, the result contains exactly `range.count` values in ascending address order
    /// starting at `range.start`. See [`Indexed`] for details.
    pub async fn read_input_registers(
        &self,
        param: RequestParam,
        range: AddressRange,
    ) -> Result<Vec<Indexed<u16>>, RequestError> {
        self.request(
            param,
            range.of_read_registers()?,
            RequestDetails::read_input_registers,
        )
        .await
    }

    /// Write a single coil on the server
    pub async fn write_single_coil(
        &self,
        param: RequestParam,
        request: Indexed<bool>,
    ) -> Result<Indexed<bool>, RequestError> {
        self.request(param, request, RequestDetails::write_single_coil)
            .await
    }

    /// Write a single register on the server
    pub async fn write_single_register(
        &self,
        param: RequestParam,
        request: Indexed<u16>,
    ) -> Result<Indexed<u16>, RequestError> {
        self.request(param, request, RequestDetails::write_single_register)
            .await
    }

    /// Write multiple contiguous coils on the server
    pub async fn write_multiple_coils(
        &self,
        param: RequestParam,
        request: WriteMultiple<bool>,
    ) -> Result<AddressRange, RequestError> {
        self.request(
            param,
            LimitedWrite::coils(request)?,
            RequestDetails::write_multiple_coils,
        )
        .await
    }

    /// Write multiple contiguous registers on the server
    pub async fn write_multiple_registers(
        &self,
        param: RequestParam,
        request: WriteMultiple<u16>,
    ) -> Result<AddressRange, RequestError> {
        self.request(
            param,
            LimitedWrite::registers(request)?,
            RequestDetails::write_multiple_registers,
        )
        .await
    }

    /// Dynamically change the protocol decoding level of the channel
    pub async fn set_decode_level(&self, level: DecodeLevel) -> Result<(), Shutdown> {
        self.send_setting(Setting::DecodeLevel(level)).await
    }

    /// Queue a request made by `details` from its validated parameters `input` and a promise
    /// that completes a oneshot channel, then wait for its result
    async fn request<I, P, T>(
        &self,
        param: RequestParam,
        input: I,
        details: impl FnOnce(I, P) -> RequestDetails,
    ) -> Result<T, RequestError>
    where
        P: From<tokio::sync::oneshot::Sender<Result<T, RequestError>>>,
    {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tx
            .send(wrap(param, details(input, P::from(tx))))
            .await?;
        rx.await?
    }

    async fn send_setting(&self, setting: Setting) -> Result<(), Shutdown> {
        self.tx.send(Command::Setting(setting)).await?;
        Ok(())
    }
}

pub(crate) fn wrap(param: RequestParam, details: RequestDetails) -> Command {
    Command::Request(Request::new(param.id, param.response_timeout, details))
}

#[cfg(test)]
mod tests {
    use std::future::Future;

    use tokio::sync::mpsc::error::TryRecvError;

    use super::*;
    use crate::client::test_support::{self, pdu};
    use crate::common::test_support::watchdog;
    use crate::decode::AppDecodeLevel;

    fn param() -> RequestParam {
        RequestParam::new(UnitId::new(1), Duration::from_secs(1))
    }

    fn range(start: u16, count: u16) -> AddressRange {
        AddressRange::try_from(start, count).unwrap()
    }

    /// A [`Channel`] with no task: the test is the receiving end of its queue
    fn channel() -> (Channel, tokio::sync::mpsc::Receiver<Command>) {
        test_support::channel(1)
    }

    /// The next request in the queue
    async fn next_request(rx: &mut tokio::sync::mpsc::Receiver<Command>) -> Request {
        let Some(Command::Request(request)) = rx.recv().await else {
            panic!("expected a request");
        };
        request
    }

    /// Answers the next request in the queue with `payload`
    async fn answer(rx: &mut tokio::sync::mpsc::Receiver<Command>, payload: &[u8]) {
        let request = next_request(rx).await;
        assert_eq!(
            request.handle_response(payload, AppDecodeLevel::Nothing),
            Ok(())
        );
    }

    /// Takes the next request in the queue and drops it unanswered
    async fn drop_next_request(rx: &mut tokio::sync::mpsc::Receiver<Command>) {
        drop(next_request(rx).await);
    }

    /// The PDU of the request `call` queues; the request is then dropped unanswered
    async fn sent<T>(
        call: impl Future<Output = Result<T, RequestError>>,
        rx: &mut tokio::sync::mpsc::Receiver<Command>,
    ) -> Vec<u8> {
        let (_, pdu) = tokio::join!(call, async { pdu(&next_request(rx).await) });
        pdu
    }

    // MODBUS Application Protocol Specification V1.1b3 6.1-6.6, 6.11, 6.12: the request examples,
    // which the test below sends in this order
    const EXAMPLE_PDUS: [&[u8]; 8] = [
        &[0x01, 0x00, 0x13, 0x00, 0x13],
        &[0x02, 0x00, 0xC4, 0x00, 0x16],
        &[0x03, 0x00, 0x6B, 0x00, 0x03],
        &[0x04, 0x00, 0x08, 0x00, 0x01],
        &[0x05, 0x00, 0xAC, 0xFF, 0x00],
        &[0x06, 0x00, 0x01, 0x00, 0x03],
        &[0x0F, 0x00, 0x13, 0x00, 0x0A, 0x02, 0xCD, 0x01],
        &[0x10, 0x00, 0x01, 0x00, 0x02, 0x04, 0x00, 0x0A, 0x01, 0x02],
    ];

    fn example_coils() -> WriteMultiple<bool> {
        let coils = vec![
            true, false, true, true, false, false, true, true, true, false,
        ];
        WriteMultiple::from(0x13, coils).unwrap()
    }

    fn example_registers() -> WriteMultiple<u16> {
        WriteMultiple::from(0x01, vec![0x000A, 0x0102]).unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn each_method_sends_its_function_and_pdu() {
        watchdog(async {
            let (channel, mut rx) = channel();
            let pdus = [
                sent(channel.read_coils(param(), range(0x13, 0x13)), &mut rx).await,
                sent(
                    channel.read_discrete_inputs(param(), range(0xC4, 0x16)),
                    &mut rx,
                )
                .await,
                sent(
                    channel.read_holding_registers(param(), range(0x6B, 0x03)),
                    &mut rx,
                )
                .await,
                sent(
                    channel.read_input_registers(param(), range(0x08, 0x01)),
                    &mut rx,
                )
                .await,
                sent(
                    channel.write_single_coil(param(), Indexed::new(0xAC, true)),
                    &mut rx,
                )
                .await,
                sent(
                    channel.write_single_register(param(), Indexed::new(0x01, 0x03)),
                    &mut rx,
                )
                .await,
                sent(
                    channel.write_multiple_coils(param(), example_coils()),
                    &mut rx,
                )
                .await,
                sent(
                    channel.write_multiple_registers(param(), example_registers()),
                    &mut rx,
                )
                .await,
            ];
            assert_eq!(pdus, EXAMPLE_PDUS);
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_after_the_task_ended_fails_with_shutdown() {
        watchdog(async {
            let (channel, rx) = channel();
            drop(rx);
            assert_eq!(
                channel.read_coils(param(), range(0, 1)).await,
                Err(RequestError::Shutdown)
            );
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_the_task_drops_unanswered_fails_with_shutdown() {
        watchdog(async {
            let (channel, mut rx) = channel();
            let (result, ()) = tokio::join!(
                channel.read_coils(param(), range(0, 1)),
                drop_next_request(&mut rx)
            );
            assert_eq!(result, Err(RequestError::Shutdown));
            let (result, ()) = tokio::join!(
                channel.read_holding_registers(param(), range(0, 1)),
                drop_next_request(&mut rx)
            );
            assert_eq!(result, Err(RequestError::Shutdown));
            let (result, ()) = tokio::join!(
                channel.write_single_coil(param(), Indexed::new(0, true)),
                drop_next_request(&mut rx)
            );
            assert_eq!(result, Err(RequestError::Shutdown));
        })
        .await;
    }

    fn too_many(count: u16, limit: u16) -> RequestError {
        RequestError::BadRequest(InvalidRequest::BadRange(
            InvalidRange::CountTooLargeForType(count, limit),
        ))
    }

    // MODBUS Application Protocol Specification V1.1b3 6.11, 6.12
    #[tokio::test]
    async fn writes_past_their_limit_are_refused_and_not_queued() {
        watchdog(async {
            let (channel, mut rx) = channel();
            let coils = WriteMultiple::from(0, vec![true; 1969]).unwrap();
            assert_eq!(
                channel.write_multiple_coils(param(), coils).await,
                Err(too_many(1969, 1968))
            );
            let registers = WriteMultiple::from(0, vec![0u16; 124]).unwrap();
            assert_eq!(
                channel.write_multiple_registers(param(), registers).await,
                Err(too_many(124, 123))
            );
            assert_eq!(rx.try_recv().err(), Some(TryRecvError::Empty));
        })
        .await;
    }

    /// The timeout of the request a read with `response_timeout` puts in the queue
    async fn queued_timeout(response_timeout: Duration) -> Option<Duration> {
        let (channel, mut rx) = channel();
        let param = RequestParam::new(UnitId::new(1), response_timeout);
        let queued = async {
            // dropping the request fails the read with Shutdown
            match rx.recv().await {
                Some(Command::Request(request)) => Some(request.timeout()),
                _ => None,
            }
        };
        let (_, timeout) = tokio::join!(
            channel.read_coils(param, AddressRange::try_from(0, 1).unwrap()),
            queued
        );
        timeout
    }

    #[tokio::test]
    async fn a_zero_response_timeout_is_queued_as_one_millisecond() {
        watchdog(async {
            let cases = [
                (Duration::ZERO, Duration::from_millis(1)),
                (Duration::from_nanos(1), Duration::from_nanos(1)),
                (Duration::from_secs(1), Duration::from_secs(1)),
                (Duration::MAX, Duration::MAX),
            ];
            for (given, queued) in cases {
                assert_eq!(queued_timeout(given).await, Some(queued), "{given:?}");
            }
        })
        .await;
    }

    #[tokio::test]
    async fn writes_at_their_limit_are_made() {
        watchdog(async {
            let (channel, mut rx) = channel();
            let coils = WriteMultiple::from(0, vec![true; 1968]).unwrap();
            let (result, ()) = tokio::join!(
                channel.write_multiple_coils(param(), coils),
                answer(&mut rx, &[0x0F, 0x00, 0x00, 0x07, 0xB0])
            );
            assert_eq!(result, Ok(AddressRange::try_from(0, 1968).unwrap()));

            let registers = WriteMultiple::from(0, vec![0u16; 123]).unwrap();
            let (result, ()) = tokio::join!(
                channel.write_multiple_registers(param(), registers),
                answer(&mut rx, &[0x10, 0x00, 0x00, 0x00, 0x7B])
            );
            assert_eq!(result, Ok(AddressRange::try_from(0, 123).unwrap()));
        })
        .await;
    }
}
