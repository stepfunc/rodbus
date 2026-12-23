// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use std::future::Future;
use std::num::NonZeroUsize;

use tracing::{Instrument, Span};

use rodbus_core::app::{
    AddressRange, Indexed, ReadBitsRange, ReadRegistersRange, RequestError, UnitId,
};
use rodbus_core::client::{LimitedWrite, WriteMultiple};

use crate::client::connection::run_connection;
use crate::client::message::Request;
use crate::client::queue::Sender;
use crate::{DecodeLevel, Period};

/// How many requests a client built without `max_queued_requests` queues
pub(crate) const DEFAULT_MAX_QUEUED_REQUESTS: NonZeroUsize = NonZeroUsize::new(16).unwrap();

/// Async channel used to make requests. The associated task is shutdown when every handle is
/// dropped or [`Channel::shutdown`] is called.
#[derive(Debug, Clone)]
pub struct Channel {
    pub(crate) tx: Sender<Request>,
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
#[must_use = "a ClientTask does nothing unless you call .run()"]
pub struct ClientTask {
    inner: ClientTaskInner,
    span: Span,
}

impl std::fmt::Debug for ClientTask {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientTask").finish_non_exhaustive()
    }
}

enum ClientTaskInner {
    Tcp(crate::tcp::client::TcpChannelTask),
    #[cfg(feature = "serial")]
    Serial(crate::serial::client::SerialChannelTask),
}

impl ClientTask {
    pub(crate) fn tcp(task: crate::tcp::client::TcpChannelTask, span: Span) -> Self {
        Self {
            inner: ClientTaskInner::Tcp(task),
            span,
        }
    }

    #[cfg(feature = "serial")]
    pub(crate) fn serial(task: crate::serial::client::SerialChannelTask, span: Span) -> Self {
        Self {
            inner: ClientTaskInner::Serial(task),
            span,
        }
    }

    /// Run the channel task until every [`Channel`] handle is dropped or [`Channel::shutdown`] is
    /// called.
    pub fn run(self) -> impl Future<Output = ()> + Send {
        let Self { mut inner, span } = self;
        async move {
            match &mut inner {
                ClientTaskInner::Tcp(task) => run_connection(task).await,
                #[cfg(feature = "serial")]
                ClientTaskInner::Serial(task) => run_connection(task).await,
            }
        }
        .instrument(span)
    }
}

/// Request parameters: the unit ID of the target device, and the response timeout
///
/// The timeout starts once the request was sent, which on a serial port is after the delay between
/// frames and the time the request takes on the line, estimated from the baud rate. A response that
/// doesn't arrive in time is [`RequestErrorKind::ResponseTimeout`].
///
/// Sending has a limit of its own: a request that can't be written within 30 seconds fails with
/// [`RequestErrorKind::Io`], and the connection (or serial port) is closed and reopened, whatever
/// the channel's limit on consecutive response timeouts.
///
/// [`RequestErrorKind::ResponseTimeout`]: crate::RequestErrorKind::ResponseTimeout
/// [`RequestErrorKind::Io`]: crate::RequestErrorKind::Io
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestParam {
    pub(super) id: UnitId,
    pub(super) response_timeout: Period,
}

impl RequestParam {
    /// Create a new `RequestParam` from a `UnitId` and a response timeout
    pub const fn new(id: UnitId, response_timeout: Period) -> Self {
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
    /// called, and until then its requests fail with [`RequestErrorKind::NoConnection`]. One that
    /// is still queued at this call can be sent instead. This returns at once, without waiting for
    /// the connection. It has no effect on a channel that is enabled already or shut down.
    ///
    /// [`RequestErrorKind::NoConnection`]: crate::RequestErrorKind::NoConnection
    pub fn enable(&self) {
        self.tx.control().enable();
    }

    /// Disable communications
    ///
    /// This returns at once. The task then closes its connection (or serial port), or abandons its
    /// attempt to open one, without finishing what it was doing. Requests that are queued or
    /// waiting for a response fail with [`RequestErrorKind::NoConnection`], and the server may
    /// still execute one that was sent. To let them finish, await them before you call this. It has
    /// no effect on a channel that is disabled already or shut down.
    ///
    /// Don't enable the channel again right after this. A request that was still queued can then be
    /// sent on the next connection, and on a serial port a late response to a request that was cut
    /// short can be taken for the response to the next one.
    ///
    /// [`RequestErrorKind::NoConnection`]: crate::RequestErrorKind::NoConnection
    pub fn disable(&self) {
        self.tx.control().disable();
    }

    /// Begin shutting down the channel task, even if one or more [`Channel`] handles are still alive
    ///
    /// This returns at once. Requests that are queued or waiting for a response fail with
    /// [`RequestErrorKind::Shutdown`], as does every later one. A write that was already
    /// transmitted may still be applied by the server, so its outcome is indeterminate.
    ///
    /// The task reports the terminal state to its listener before completing. It awaits every
    /// update it makes, so a [`Listener`](crate::client::Listener) that never completes one keeps
    /// the task alive. Calling this more than once, or after the task has already terminated, has
    /// no effect.
    ///
    /// [`RequestErrorKind::Shutdown`]: crate::RequestErrorKind::Shutdown
    pub fn shutdown(&self) {
        self.tx.control().shutdown();
    }

    /// Read coils from the server
    ///
    /// On success, the result contains exactly `range.count()` values in ascending address order
    /// starting at `range.start()`. See [`Indexed`] for details.
    pub async fn read_coils(
        &self,
        param: RequestParam,
        range: AddressRange,
    ) -> Result<Vec<Indexed<bool>>, RequestError> {
        self.request(param, ReadBitsRange::new(range)?, Request::read_coils)
            .await
    }

    /// Read discrete inputs from the server
    ///
    /// On success, the result contains exactly `range.count()` values in ascending address order
    /// starting at `range.start()`. See [`Indexed`] for details.
    pub async fn read_discrete_inputs(
        &self,
        param: RequestParam,
        range: AddressRange,
    ) -> Result<Vec<Indexed<bool>>, RequestError> {
        self.request(
            param,
            ReadBitsRange::new(range)?,
            Request::read_discrete_inputs,
        )
        .await
    }

    /// Read holding registers from the server
    ///
    /// On success, the result contains exactly `range.count()` values in ascending address order
    /// starting at `range.start()`. See [`Indexed`] for details.
    pub async fn read_holding_registers(
        &self,
        param: RequestParam,
        range: AddressRange,
    ) -> Result<Vec<Indexed<u16>>, RequestError> {
        self.request(
            param,
            ReadRegistersRange::new(range)?,
            Request::read_holding_registers,
        )
        .await
    }

    /// Read input registers from the server
    ///
    /// On success, the result contains exactly `range.count()` values in ascending address order
    /// starting at `range.start()`. See [`Indexed`] for details.
    pub async fn read_input_registers(
        &self,
        param: RequestParam,
        range: AddressRange,
    ) -> Result<Vec<Indexed<u16>>, RequestError> {
        self.request(
            param,
            ReadRegistersRange::new(range)?,
            Request::read_input_registers,
        )
        .await
    }

    /// Write a single coil on the server
    pub async fn write_single_coil(
        &self,
        param: RequestParam,
        request: Indexed<bool>,
    ) -> Result<Indexed<bool>, RequestError> {
        self.request(param, request, Request::write_single_coil)
            .await
    }

    /// Write a single register on the server
    pub async fn write_single_register(
        &self,
        param: RequestParam,
        request: Indexed<u16>,
    ) -> Result<Indexed<u16>, RequestError> {
        self.request(param, request, Request::write_single_register)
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
            Request::write_multiple_coils,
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
            Request::write_multiple_registers,
        )
        .await
    }

    /// Change the decode level
    ///
    /// The channel takes the latest level at its next step: at once while it waits, or after the
    /// request it is writing. The call doesn't wait for that, and has no effect once the channel has
    /// shut down.
    pub fn set_decode_level(&self, level: DecodeLevel) {
        self.tx.set_decode_level(level);
    }

    /// Queue the request `make` makes from `param`, its validated `input` and a promise that
    /// completes a oneshot channel, then wait for its result
    async fn request<I, P, T, F>(
        &self,
        param: RequestParam,
        input: I,
        make: F,
    ) -> Result<T, RequestError>
    where
        P: From<tokio::sync::oneshot::Sender<Result<T, RequestError>>>,
        F: FnOnce(UnitId, Period, I, P) -> Request,
    {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let request = make(param.id, param.response_timeout, input, P::from(tx));
        self.tx.send(request).await?;
        self.tx.reply(rx).await
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::time::Duration;

    use tokio::sync::mpsc::error::TryRecvError;

    use rodbus_core::app::{InvalidRange, Shutdown};

    use super::*;
    use crate::client::queue::Receiver;
    use crate::client::test_support::{self, pdu};
    use crate::client::{HostAddr, TcpClient};
    use crate::common::test_support::{assert_fits, watchdog};

    fn param() -> RequestParam {
        RequestParam::new(UnitId::new(1), Period::from_secs(1))
    }

    fn range(start: u16, count: u16) -> AddressRange {
        AddressRange::try_new(start, count).unwrap()
    }

    /// A [`Channel`] with no task: the test is the receiving end of its queue
    fn channel() -> (Channel, Receiver<Request>) {
        test_support::channel(1)
    }

    /// The next request in the queue
    async fn next_request(rx: &mut Receiver<Request>) -> Request {
        let Some(request) = rx.queue.recv().await else {
            panic!("expected a request");
        };
        request
    }

    /// Answers the next request in the queue with `payload`
    async fn answer(rx: &mut Receiver<Request>, payload: &[u8]) {
        test_support::answer(next_request(rx).await, payload);
    }

    /// Takes the next request in the queue and drops it unanswered
    async fn drop_next_request(rx: &mut Receiver<Request>) {
        drop(next_request(rx).await);
    }

    /// The PDU of the request `call` queues; the request is then dropped unanswered
    async fn sent<T>(
        call: impl Future<Output = Result<T, RequestError>>,
        rx: &mut Receiver<Request>,
    ) -> Vec<u8> {
        let (_, pdu) = tokio::join!(call, async { pdu(next_request(rx).await) });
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
        WriteMultiple::try_new(0x13, coils).unwrap()
    }

    fn example_registers() -> WriteMultiple<u16> {
        WriteMultiple::try_new(0x01, vec![0x000A, 0x0102]).unwrap()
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
                Err(Shutdown.into())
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
            assert_eq!(result, Err(Shutdown.into()));
            let (result, ()) = tokio::join!(
                channel.read_holding_registers(param(), range(0, 1)),
                drop_next_request(&mut rx)
            );
            assert_eq!(result, Err(Shutdown.into()));
            let (result, ()) = tokio::join!(
                channel.write_single_coil(param(), Indexed::new(0, true)),
                drop_next_request(&mut rx)
            );
            assert_eq!(result, Err(Shutdown.into()));
        })
        .await;
    }

    fn too_many(count: u16, limit: u16) -> RequestError {
        InvalidRange::CountTooLargeForType(count.into(), limit).into()
    }

    // MODBUS Application Protocol Specification V1.1b3 6.11, 6.12
    #[tokio::test]
    async fn writes_past_their_limit_are_refused_and_not_queued() {
        watchdog(async {
            let (channel, mut rx) = channel();
            let coils = WriteMultiple::try_new(0, vec![true; 1969]).unwrap();
            assert_eq!(
                channel.write_multiple_coils(param(), coils).await,
                Err(too_many(1969, 1968))
            );
            let registers = WriteMultiple::try_new(0, vec![0u16; 124]).unwrap();
            assert_eq!(
                channel.write_multiple_registers(param(), registers).await,
                Err(too_many(124, 123))
            );
            assert_eq!(rx.queue.try_recv().err(), Some(TryRecvError::Empty));
        })
        .await;
    }

    // catches a request made for another unit or with another timeout than its parameters say, in the
    // one place every method makes its request
    #[tokio::test]
    async fn a_request_goes_to_the_unit_and_waits_for_the_timeout_of_its_parameters() {
        watchdog(async {
            // the longest one catches a cap
            for timeout in [Duration::from_millis(7300), Duration::MAX] {
                let (channel, mut rx) = channel();
                let param = RequestParam::new(UnitId::new(0x82), Period::saturating(timeout));
                let queued = async {
                    // the request, dropped unanswered, fails the read with Shutdown
                    match rx.queue.recv().await {
                        Some(request) => test_support::unit_and_timeout(request),
                        _ => panic!("the read queued no request"),
                    }
                };
                let (_, sent) = tokio::join!(channel.read_coils(param, range(0, 1)), queued);
                assert_eq!(sent, (0x82, Some(timeout)));
            }
        })
        .await;
    }

    #[tokio::test]
    async fn writes_at_their_limit_are_made() {
        watchdog(async {
            let (channel, mut rx) = channel();
            let coils = WriteMultiple::try_new(0, vec![true; 1968]).unwrap();
            let (result, ()) = tokio::join!(
                channel.write_multiple_coils(param(), coils),
                answer(&mut rx, &[0x0F, 0x00, 0x00, 0x07, 0xB0])
            );
            assert_eq!(result, Ok(AddressRange::try_new(0, 1968).unwrap()));

            let registers = WriteMultiple::try_new(0, vec![0u16; 123]).unwrap();
            let (result, ()) = tokio::join!(
                channel.write_multiple_registers(param(), registers),
                answer(&mut rx, &[0x10, 0x00, 0x00, 0x00, 0x7B])
            );
            assert_eq!(result, Ok(AddressRange::try_new(0, 123).unwrap()));
        })
        .await;
    }

    // catches a client whose future grows, as when an `async fn` takes the connection by value,
    // which its future then holds twice. An RTU client's task is the same type
    #[test]
    fn the_future_of_a_client_fits_its_budget() {
        let (_channel, task) = TcpClient::new(HostAddr::dns("localhost".to_owned(), 502)).task();
        assert_fits(&task.run(), 2432);
    }
}
