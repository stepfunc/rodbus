// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use tokio::sync::mpsc::error::TrySendError;

use rodbus_core::app::{ReadBitsRange, ReadRegistersRange};
use rodbus_core::client::LimitedWrite;

use crate::client::message::{BitsPromise, Command, Promise, RegistersPromise, Request};
use crate::client::queue::Sender;
use crate::client::{Channel, RequestParam, WriteMultiple};
use crate::{
    AddressRange, BitIterator, DecodeLevel, Indexed, InvalidRange, Period, RegisterIterator,
    RequestError, UnitId,
};

/// Callback-based, non-async session used only in combination with the FFI library.
///
/// A request is refused with an error if its range is too large for its function, the queue is full
/// or the channel is closed. It calls `make_callback` only once there is room for the request, so a
/// callback that reports being dropped isn't made for a refused one.
///
/// No semver guarantees are applied to this type.
#[derive(Debug, Clone)]
pub struct FfiChannel {
    tx: Sender<Command>,
}

/// Errors returned on methods of the [`FfiChannel`]
#[derive(Copy, Clone, Debug)]
pub enum FfiChannelError {
    /// Channel is full
    ChannelFull,
    /// Channel is closed
    ChannelClosed,
    /// Bad range value
    BadRange(InvalidRange),
}

impl FfiChannel {
    /// Create a [FfiChannel] from a [Channel]
    pub fn new(channel: Channel) -> Self {
        Self { tx: channel.tx }
    }

    /// Shut down the channel's task, as [`Channel::shutdown`] does
    pub fn shutdown(&self) {
        self.tx.control().shutdown();
    }

    /// Enable the channel, as [`Channel::enable`] does. This never fails
    pub fn enable(&self) -> Result<(), FfiChannelError> {
        self.tx.control().enable();
        Ok(())
    }

    /// Disable the channel, as [`Channel::disable`] does. This never fails
    pub fn disable(&self) -> Result<(), FfiChannelError> {
        self.tx.control().disable();
        Ok(())
    }

    /// Set the decode level for the channel
    pub fn set_decode_level(&self, level: DecodeLevel) -> Result<(), FfiChannelError> {
        self.send(|| Command::DecodeLevel(level))
    }

    /// Read coils from the server
    ///
    /// On success, the result contains exactly `range.count()` values in ascending address order
    /// starting at `range.start()`. See [`Indexed`] for details.
    pub fn read_coils<M, C>(
        &self,
        param: RequestParam,
        range: AddressRange,
        make_callback: M,
    ) -> Result<(), FfiChannelError>
    where
        M: FnOnce() -> C,
        C: FnOnce(Result<BitIterator, RequestError>) + Send + Sync + 'static,
    {
        let range = ReadBitsRange::new(range)?;
        self.queue(param, |unit, timeout| {
            Request::read_coils(unit, timeout, range, BitsPromise::new(make_callback()))
        })
    }

    /// Read discrete inputs from the server
    ///
    /// On success, the result contains exactly `range.count()` values in ascending address order
    /// starting at `range.start()`. See [`Indexed`] for details.
    pub fn read_discrete_inputs<M, C>(
        &self,
        param: RequestParam,
        range: AddressRange,
        make_callback: M,
    ) -> Result<(), FfiChannelError>
    where
        M: FnOnce() -> C,
        C: FnOnce(Result<BitIterator, RequestError>) + Send + Sync + 'static,
    {
        let range = ReadBitsRange::new(range)?;
        self.queue(param, |unit, timeout| {
            Request::read_discrete_inputs(unit, timeout, range, BitsPromise::new(make_callback()))
        })
    }

    /// Read holding registers from the server
    ///
    /// On success, the result contains exactly `range.count()` values in ascending address order
    /// starting at `range.start()`. See [`Indexed`] for details.
    pub fn read_holding_registers<M, C>(
        &self,
        param: RequestParam,
        range: AddressRange,
        make_callback: M,
    ) -> Result<(), FfiChannelError>
    where
        M: FnOnce() -> C,
        C: FnOnce(Result<RegisterIterator, RequestError>) + Send + Sync + 'static,
    {
        let range = ReadRegistersRange::new(range)?;
        self.queue(param, |unit, timeout| {
            Request::read_holding_registers(
                unit,
                timeout,
                range,
                RegistersPromise::new(make_callback()),
            )
        })
    }

    /// Read input registers from the server
    ///
    /// On success, the result contains exactly `range.count()` values in ascending address order
    /// starting at `range.start()`. See [`Indexed`] for details.
    pub fn read_input_registers<M, C>(
        &self,
        param: RequestParam,
        range: AddressRange,
        make_callback: M,
    ) -> Result<(), FfiChannelError>
    where
        M: FnOnce() -> C,
        C: FnOnce(Result<RegisterIterator, RequestError>) + Send + Sync + 'static,
    {
        let range = ReadRegistersRange::new(range)?;
        self.queue(param, |unit, timeout| {
            Request::read_input_registers(
                unit,
                timeout,
                range,
                RegistersPromise::new(make_callback()),
            )
        })
    }

    /// Write a single coil to the server
    pub fn write_single_coil<M, C>(
        &self,
        param: RequestParam,
        value: Indexed<bool>,
        make_callback: M,
    ) -> Result<(), FfiChannelError>
    where
        M: FnOnce() -> C,
        C: FnOnce(Result<Indexed<bool>, RequestError>) + Send + Sync + 'static,
    {
        self.queue(param, |unit, timeout| {
            Request::write_single_coil(unit, timeout, value, Promise::new(make_callback()))
        })
    }

    /// Write a single register to the server
    pub fn write_single_register<M, C>(
        &self,
        param: RequestParam,
        value: Indexed<u16>,
        make_callback: M,
    ) -> Result<(), FfiChannelError>
    where
        M: FnOnce() -> C,
        C: FnOnce(Result<Indexed<u16>, RequestError>) + Send + Sync + 'static,
    {
        self.queue(param, |unit, timeout| {
            Request::write_single_register(unit, timeout, value, Promise::new(make_callback()))
        })
    }

    /// Write multiple contiguous registers to the server
    pub fn write_multiple_registers<M, C>(
        &self,
        param: RequestParam,
        value: WriteMultiple<u16>,
        make_callback: M,
    ) -> Result<(), FfiChannelError>
    where
        M: FnOnce() -> C,
        C: FnOnce(Result<AddressRange, RequestError>) + Send + Sync + 'static,
    {
        let value = LimitedWrite::registers(value)?;
        self.queue(param, |unit, timeout| {
            Request::write_multiple_registers(unit, timeout, value, Promise::new(make_callback()))
        })
    }

    /// Write multiple contiguous coils to the server
    pub fn write_multiple_coils<M, C>(
        &self,
        param: RequestParam,
        value: WriteMultiple<bool>,
        make_callback: M,
    ) -> Result<(), FfiChannelError>
    where
        M: FnOnce() -> C,
        C: FnOnce(Result<AddressRange, RequestError>) + Send + Sync + 'static,
    {
        let value = LimitedWrite::coils(value)?;
        self.queue(param, |unit, timeout| {
            Request::write_multiple_coils(unit, timeout, value, Promise::new(make_callback()))
        })
    }

    /// Queue the request `make` makes for the unit and timeout of `param`, as [`Self::send`] does.
    /// `make` runs only once there is room for the request
    fn queue<F>(&self, param: RequestParam, make: F) -> Result<(), FfiChannelError>
    where
        F: FnOnce(UnitId, Period) -> Request,
    {
        self.send(|| Command::Request(make(param.id, param.response_timeout)))
    }

    /// Queue the command `build` makes. A callback is only made, and becomes a promise that completes
    /// it however the request ends, inside `build`, so a refused request never calls it.
    fn send<F: FnOnce() -> Command>(&self, build: F) -> Result<(), FfiChannelError> {
        self.tx.try_send_with(build).map_err(|err| match err {
            TrySendError::Full(()) => FfiChannelError::ChannelFull,
            TrySendError::Closed(()) => FfiChannelError::ChannelClosed,
        })
    }
}

impl From<InvalidRange> for FfiChannelError {
    fn from(err: InvalidRange) -> FfiChannelError {
        Self::BadRange(err)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::sync::mpsc::error::TryRecvError;

    use rodbus_core::decode::AppDecodeLevel;

    use crate::server::ServerHandle;

    use super::*;
    use crate::client::queue::Receiver;
    use crate::client::run_state::StopReason;
    use crate::client::test_support::{self, pdu, Completions};
    use crate::Shutdown;

    /// An [`FfiChannelError`] in a form the tests can compare
    #[derive(Debug, PartialEq)]
    enum Rejected {
        ChannelFull,
        ChannelClosed,
        BadRange(InvalidRange),
    }

    fn outcome(result: Result<(), FfiChannelError>) -> Result<(), Rejected> {
        result.map_err(|err| match err {
            FfiChannelError::ChannelFull => Rejected::ChannelFull,
            FfiChannelError::ChannelClosed => Rejected::ChannelClosed,
            FfiChannelError::BadRange(err) => Rejected::BadRange(err),
        })
    }

    fn param() -> RequestParam {
        RequestParam::new(UnitId::new(1), Period::from_secs(1))
    }

    fn range(start: u16, count: u16) -> AddressRange {
        AddressRange::try_new(start, count).unwrap()
    }

    /// An [`FfiChannel`] with no task: the test is the receiving end of its queue
    fn channel(capacity: usize) -> (FfiChannel, Receiver<Command>) {
        let (channel, rx) = test_support::channel(capacity);
        (FfiChannel::new(channel), rx)
    }

    fn next_request(rx: &mut Receiver<Command>) -> Request {
        match rx.queue.try_recv() {
            Ok(Command::Request(request)) => request,
            Ok(Command::DecodeLevel(_)) => panic!("expected a request, got a decode level"),
            Err(err) => panic!("expected a request, got {err:?}"),
        }
    }

    fn fill(channel: &mut FfiChannel) -> Completions<Vec<Indexed<bool>>> {
        let queued = Completions::new();
        assert_eq!(
            outcome(channel.read_coils(param(), range(0, 1), || queued.bits())),
            Ok(())
        );
        queued
    }

    /// A request made by a method of [`FfiChannel`]
    type Call = fn(&mut FfiChannel) -> Result<(), FfiChannelError>;

    /// The callback of a refused request, which must not even be made: the bindings' callback
    /// reports a failure when it's dropped
    fn not_made<T>() -> fn(Result<T, RequestError>) {
        panic!("made the callback of a refused request")
    }

    /// As [`not_made`], for a read of bits
    fn no_bits() -> fn(Result<BitIterator, RequestError>) {
        panic!("made the callback of a refused read")
    }

    /// As [`not_made`], for a read of registers
    fn no_registers() -> fn(Result<RegisterIterator, RequestError>) {
        panic!("made the callback of a refused read")
    }

    /// Check that `channel` refuses every kind of request, and doesn't make its callback
    fn assert_refuses_every_request(channel: &mut FfiChannel, expected: fn() -> Rejected) {
        let calls: [Call; 8] = [
            |channel| channel.read_coils(param(), range(0, 1), no_bits),
            |channel| channel.read_discrete_inputs(param(), range(0, 1), no_bits),
            |channel| channel.read_holding_registers(param(), range(0, 1), no_registers),
            |channel| channel.read_input_registers(param(), range(0, 1), no_registers),
            |channel| channel.write_single_coil(param(), Indexed::new(0, true), not_made),
            |channel| channel.write_single_register(param(), Indexed::new(0, 7), not_made),
            |channel| {
                let coils = WriteMultiple::try_new(0, vec![true]).unwrap();
                channel.write_multiple_coils(param(), coils, not_made)
            },
            |channel| {
                let registers = WriteMultiple::try_new(0, vec![7]).unwrap();
                channel.write_multiple_registers(param(), registers, not_made)
            },
        ];
        for call in calls {
            assert_eq!(outcome(call(channel)), Err(expected()));
        }
    }

    // catches a request whose callback is made before there is room for it, which then completes it
    // as well as refusing the call
    #[test]
    fn a_full_queue_refuses_every_request_without_making_its_callback() {
        let (mut channel, mut rx) = channel(1);
        let queued = fill(&mut channel);

        assert_refuses_every_request(&mut channel, || Rejected::ChannelFull);

        // the queued request is untouched and is the only thing queued
        assert_eq!(queued.take(), []);
        let _request = next_request(&mut rx);
        assert_eq!(rx.queue.try_recv().err(), Some(TryRecvError::Empty));
    }

    // catches an enable or a disable that waits behind the queue
    #[test]
    fn a_full_queue_still_takes_an_enable_and_a_disable_but_not_a_decode_level() {
        let (mut channel, mut rx) = channel(1);
        let _queued = fill(&mut channel);

        assert_eq!(outcome(channel.enable()), Ok(()));
        assert!(rx.run.begin());
        assert_eq!(outcome(channel.disable()), Ok(()));
        assert_eq!(rx.run.stop(), Some(StopReason::Disable));
        assert_eq!(
            outcome(channel.set_decode_level(DecodeLevel::nothing())),
            Err(Rejected::ChannelFull)
        );

        // once there is room, a decode level is queued
        let _request = next_request(&mut rx);
        let level = DecodeLevel::default().application(AppDecodeLevel::DataValues);
        assert_eq!(outcome(channel.set_decode_level(level)), Ok(()));
        let Ok(Command::DecodeLevel(queued)) = rx.queue.try_recv() else {
            panic!("expected a decode level");
        };
        assert_eq!(queued, level);
    }

    // catches a refused request whose callback is made, and an enable or a disable that fails
    // where they no longer can
    #[test]
    fn requests_after_the_receiver_is_dropped_are_refused_without_making_their_callbacks() {
        let (mut channel, rx) = channel(1);
        drop(rx);

        assert_refuses_every_request(&mut channel, || Rejected::ChannelClosed);
        assert_eq!(outcome(channel.enable()), Ok(()));
        assert_eq!(outcome(channel.disable()), Ok(()));
    }

    // catches a request accepted because the task hasn't closed its queue yet
    #[test]
    fn requests_after_a_shutdown_the_task_hasnt_seen_are_rejected() {
        let (mut channel, mut rx) = channel(1);
        channel.clone().shutdown();

        assert_refuses_every_request(&mut channel, || Rejected::ChannelClosed);
        assert_eq!(rx.queue.try_recv().err(), Some(TryRecvError::Empty));
    }

    #[test]
    fn dropping_the_receiver_completes_queued_requests_with_shutdown() {
        let (mut channel, rx) = channel(1);
        let queued = fill(&mut channel);
        assert_eq!(queued.take(), []);

        drop(rx);
        assert_eq!(queued.take(), [Err(Shutdown.into())]);
    }

    // MODBUS Application Protocol Specification V1.1b3 6.1-6.6, 6.11, 6.12: the request examples
    #[test]
    fn each_method_sends_its_function_and_pdu() {
        let cases: [(Call, &[u8]); 8] = [
            (
                |channel| channel.read_coils(param(), range(0x13, 0x13), || |_| {}),
                &[0x01, 0x00, 0x13, 0x00, 0x13],
            ),
            (
                |channel| channel.read_discrete_inputs(param(), range(0xC4, 0x16), || |_| {}),
                &[0x02, 0x00, 0xC4, 0x00, 0x16],
            ),
            (
                |channel| channel.read_holding_registers(param(), range(0x6B, 0x03), || |_| {}),
                &[0x03, 0x00, 0x6B, 0x00, 0x03],
            ),
            (
                |channel| channel.read_input_registers(param(), range(0x08, 0x01), || |_| {}),
                &[0x04, 0x00, 0x08, 0x00, 0x01],
            ),
            (
                |channel| channel.write_single_coil(param(), Indexed::new(0xAC, true), || |_| {}),
                &[0x05, 0x00, 0xAC, 0xFF, 0x00],
            ),
            (
                |channel| {
                    channel.write_single_register(param(), Indexed::new(0x01, 0x03), || |_| {})
                },
                &[0x06, 0x00, 0x01, 0x00, 0x03],
            ),
            (
                |channel| {
                    let coils = vec![
                        true, false, true, true, false, false, true, true, true, false,
                    ];
                    channel.write_multiple_coils(
                        param(),
                        WriteMultiple::try_new(0x13, coils).unwrap(),
                        || |_| {},
                    )
                },
                &[0x0F, 0x00, 0x13, 0x00, 0x0A, 0x02, 0xCD, 0x01],
            ),
            (
                |channel| {
                    channel.write_multiple_registers(
                        param(),
                        WriteMultiple::try_new(0x01, vec![0x000A, 0x0102]).unwrap(),
                        || |_| {},
                    )
                },
                &[0x10, 0x00, 0x01, 0x00, 0x02, 0x04, 0x00, 0x0A, 0x01, 0x02],
            ),
        ];

        let (mut channel, mut rx) = channel(1);
        for (call, expected) in cases {
            assert_eq!(outcome(call(&mut channel)), Ok(()), "{expected:02X?}");
            assert_eq!(pdu(next_request(&mut rx)), expected);
        }
    }

    // catches a request made for another unit or with another timeout than its parameters say, in the
    // one place every method makes its request
    #[test]
    fn a_request_goes_to_the_unit_and_waits_for_the_timeout_of_its_parameters() {
        let timeout = Duration::from_millis(7300);
        let param = RequestParam::new(UnitId::new(0x82), Period::saturating(timeout));
        let (channel, mut rx) = channel(1);
        assert_eq!(
            outcome(channel.read_coils(param, range(0, 1), || |_| {})),
            Ok(())
        );
        let sent = test_support::unit_and_timeout(next_request(&mut rx));
        assert_eq!(sent, (0x82, Some(timeout)));
    }

    #[test]
    fn reads_past_their_limit_are_rejected_before_queueing_without_a_callback() {
        let (channel, mut rx) = channel(1);

        let too_many_bits = InvalidRange::CountTooLargeForType(2001, 2000);
        assert_eq!(
            outcome(channel.read_coils(param(), range(0, 2001), no_bits)),
            Err(Rejected::BadRange(too_many_bits))
        );
        assert_eq!(
            outcome(channel.read_discrete_inputs(param(), range(0, 2001), no_bits)),
            Err(Rejected::BadRange(too_many_bits))
        );

        let too_many_registers = InvalidRange::CountTooLargeForType(126, 125);
        assert_eq!(
            outcome(channel.read_holding_registers(param(), range(0, 126), no_registers)),
            Err(Rejected::BadRange(too_many_registers))
        );
        assert_eq!(
            outcome(channel.read_input_registers(param(), range(0, 126), no_registers)),
            Err(Rejected::BadRange(too_many_registers))
        );

        assert_eq!(rx.queue.try_recv().err(), Some(TryRecvError::Empty));
    }

    // MODBUS Application Protocol Specification V1.1b3 6.11, 6.12
    #[test]
    fn writes_past_their_limit_are_rejected_before_queueing_without_a_callback() {
        let (channel, mut rx) = channel(2);

        assert_eq!(
            outcome(channel.write_multiple_coils(
                param(),
                WriteMultiple::try_new(0, vec![true; 1969]).unwrap(),
                not_made
            )),
            Err(Rejected::BadRange(InvalidRange::CountTooLargeForType(
                1969, 1968
            )))
        );

        assert_eq!(
            outcome(channel.write_multiple_registers(
                param(),
                WriteMultiple::try_new(0, vec![0; 124]).unwrap(),
                not_made
            )),
            Err(Rejected::BadRange(InvalidRange::CountTooLargeForType(
                124, 123
            )))
        );
        assert_eq!(rx.queue.try_recv().err(), Some(TryRecvError::Empty));

        // the most each write carries is queued
        let coils = Completions::new();
        let registers = Completions::new();
        assert_eq!(
            outcome(channel.write_multiple_coils(
                param(),
                WriteMultiple::try_new(0, vec![true; 1968]).unwrap(),
                || coils.callback()
            )),
            Ok(())
        );
        assert_eq!(
            outcome(channel.write_multiple_registers(
                param(),
                WriteMultiple::try_new(0, vec![0; 123]).unwrap(),
                || registers.callback()
            )),
            Ok(())
        );
        test_support::answer(next_request(&mut rx), &[0x0F, 0x00, 0x00, 0x07, 0xB0]);
        assert_eq!(coils.take(), [Ok(AddressRange::try_new(0, 1968).unwrap())]);
        test_support::answer(next_request(&mut rx), &[0x10, 0x00, 0x00, 0x00, 0x7B]);
        assert_eq!(
            registers.take(),
            [Ok(AddressRange::try_new(0, 123).unwrap())]
        );
    }

    // catches a type that threads can't share: the bindings share both through raw pointers, where
    // the compiler doesn't check it
    #[test]
    fn threads_can_share_a_channel_and_a_server_handle() {
        fn shared<T: Send + Sync>() {}
        shared::<FfiChannel>();
        shared::<ServerHandle>();
    }
}
