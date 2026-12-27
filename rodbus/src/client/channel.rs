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
use rodbus_core::client::{ReadSet, ReadSetValues};

use crate::client::WriteMultiple;
use crate::client::message::{ReadSetPromise, Request};
use crate::client::queue::Sender;
use crate::{DecodeLevel, Period};

/// How many requests a client built without `max_queued_requests` queues
pub(crate) const DEFAULT_MAX_QUEUED_REQUESTS: NonZeroUsize = NonZeroUsize::new(16).unwrap();

/// Async channel used to make requests. The associated task is shutdown when every handle is
/// dropped or [`Channel::shutdown`] is called.
#[derive(Debug, Clone)]
pub struct Channel {
    pub(crate) tx: Sender<Box<Request>>,
}

/// A client's task, which neither connects nor answers requests until it runs
///
/// [`TcpClient::task`](crate::client::TcpClient::task) and `RtuClient::task`, which needs the
/// `serial` feature, return it with its [`Channel`]. Drive it to completion by awaiting
/// [`ClientTask::run`], typically from within [`tokio::spawn`]. The task completes when every
/// associated [`Channel`] handle is dropped or [`Channel::shutdown`] is called.
///
/// The task runs in the client's tracing span: `Modbus-Client-TCP` or `Modbus-Client-TLS` with
/// the endpoint it connects to, or `Modbus-Client-RTU` with the serial port. To log the client
/// under a span of your own, instrument [`run`](ClientTask::run) with it.
#[must_use = "a ClientTask does nothing unless you call .run()"]
pub struct ClientTask {
    inner: ClientTaskInner,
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

impl ClientTaskInner {
    fn span(&self) -> Span {
        match self {
            Self::Tcp(task) => task.connection.span(),
            #[cfg(feature = "serial")]
            Self::Serial(task) => task.connection.span(),
        }
    }

    async fn run(&mut self) {
        match self {
            Self::Tcp(task) => task.run().await,
            #[cfg(feature = "serial")]
            Self::Serial(task) => task.run().await,
        }
    }
}

impl ClientTask {
    pub(crate) fn tcp(task: crate::tcp::client::TcpChannelTask) -> Self {
        Self {
            inner: ClientTaskInner::Tcp(task),
        }
    }

    #[cfg(feature = "serial")]
    pub(crate) fn serial(task: crate::serial::client::SerialChannelTask) -> Self {
        Self {
            inner: ClientTaskInner::Serial(task),
        }
    }

    /// Run the channel task until every [`Channel`] handle is dropped or [`Channel::shutdown`] is
    /// called.
    pub fn run(self) -> impl Future<Output = ()> + Send {
        let Self { mut inner } = self;
        async move {
            // made at the first poll, so that a span instrumenting this future is its parent
            let span = inner.span();
            inner.run().instrument(span).await;
        }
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
        self.request(param, request.encode()?, Request::write_multiple_coils)
            .await
    }

    /// Write multiple contiguous registers on the server
    pub async fn write_multiple_registers(
        &self,
        param: RequestParam,
        request: WriteMultiple<u16>,
    ) -> Result<AddressRange, RequestError> {
        self.request(param, request.encode()?, Request::write_multiple_registers)
            .await
    }

    /// Send the requests of `reads` to the server in order, and return the values of the whole set
    /// together
    ///
    /// `param` applies to each request, and its timeout is for the next response, not for the whole
    /// set. [`TcpClient::max_in_flight`](crate::client::TcpClient::max_in_flight) lets several
    /// requests of the set wait for a response at once.
    /// The first request that fails, fails the call with its error, and no values are returned.
    /// Dropping the future stops the set, though a request that is about to be written can still go
    /// out.
    ///
    /// Currently, other requests on the channel wait until the set is done.
    pub async fn read_set(
        &self,
        param: RequestParam,
        reads: &ReadSet,
    ) -> Result<ReadSetValues, RequestError> {
        self.request(param, reads, |unit, timeout, reads, tx| {
            Request::read_set(unit, timeout, reads, ReadSetPromise::new(reads, tx))
        })
        .await
    }

    /// Change the decode level
    ///
    /// The channel takes the latest level at its next step, so one more request can be logged at the old
    /// one. The call doesn't wait for that, and has no effect once the channel has shut down.
    pub fn set_decode_level(&self, level: DecodeLevel) {
        self.tx.set_decode_level(level);
    }

    /// Queue the request `make` makes from `param`, its validated `input` and a promise that
    /// completes a oneshot channel, then wait for its result
    ///
    /// It isn't an `async fn`, whose future would hold `input`, 252 bytes for a write of several
    /// values, as well as the request made from it.
    fn request<'a, I, P, T: 'a, F>(
        &'a self,
        param: RequestParam,
        input: I,
        make: F,
    ) -> impl Future<Output = Result<T, RequestError>> + 'a
    where
        P: From<tokio::sync::oneshot::Sender<Result<T, RequestError>>>,
        F: FnOnce(UnitId, Period, I, P) -> Request,
    {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let request = make(param.id, param.response_timeout, input, P::from(tx));
        // a request has room for the largest write, which would make every slot of the queue as big
        let request = Box::new(request);
        async move {
            self.tx.send(request).await?;
            self.tx.reply(rx).await
        }
    }
}

#[cfg(test)]
mod tests {

    use tokio::sync::mpsc::error::TryRecvError;

    use rodbus_core::app::{InvalidRange, Shutdown};

    use super::*;
    use crate::client::queue::Receiver;
    use crate::client::test_support;
    use crate::client::{Endpoint, TcpClient};
    use crate::common::test_support::{assert_fits, watchdog};

    fn param() -> RequestParam {
        RequestParam::new(UnitId::new(1), Period::from_secs(1))
    }

    /// A [`Channel`] with no task: the test is the receiving end of its queue
    fn channel() -> (Channel, Receiver<Box<Request>>) {
        test_support::channel(1)
    }

    /// Answers the next request in the queue with `payload`
    async fn answer(rx: &mut Receiver<Box<Request>>, payload: &[u8]) {
        test_support::answer(*rx.queue.recv().await.unwrap(), payload);
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_after_the_task_ended_fails_with_shutdown() {
        watchdog(async {
            let (channel, rx) = channel();
            drop(rx);
            let range = AddressRange::try_new(0, 1).unwrap();
            assert_eq!(
                channel.read_coils(param(), range).await,
                Err(Shutdown.into())
            );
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
            // one past the limit, and further, since the core's own error stops counting there
            for count in [1969, 3000] {
                let coils = WriteMultiple::try_new(0, vec![true; count.into()]).unwrap();
                assert_eq!(
                    channel.write_multiple_coils(param(), coils).await,
                    Err(too_many(count, 1968))
                );
            }
            for count in [124, 200] {
                let registers = WriteMultiple::try_new(0, vec![0u16; count.into()]).unwrap();
                assert_eq!(
                    channel.write_multiple_registers(param(), registers).await,
                    Err(too_many(count, 123))
                );
            }
            assert_eq!(rx.queue.try_recv().err(), Some(TryRecvError::Empty));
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
        let (_channel, task) = TcpClient::new(Endpoint::new("localhost", 502).unwrap()).task();
        assert_fits(&task.run(), 2432);
    }
}
