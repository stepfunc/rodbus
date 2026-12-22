// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use crate::client::requests::{read_bits, read_registers};
use crate::client::session::{self, Complete, Completions};
use crate::error::{RequestError, Shutdown};
use crate::DecodeLevel;

pub(crate) enum Command {
    /// Execute a Modbus request
    Request(Request),
    /// Change the decode level
    DecodeLevel(DecodeLevel),
}

/// The requests of both front ends ([`Channel`](crate::client::Channel) and
/// `FfiChannel`), whose results go to their promises
pub(crate) type Request = session::Request<Promises>;

/// The promises that complete the requests of both front ends
pub(crate) enum Promises {}

impl Completions for Promises {
    type Sink<T: 'static> = Promise<T>;
    type Bits = read_bits::Promise;
    type Registers = read_registers::Promise;
}

pub(crate) trait Callback<T>:
    FnOnce(Result<T, RequestError>) + Send + Sync + 'static
{
}

impl<F, T> Callback<T> for F where F: FnOnce(Result<T, RequestError>) + Send + Sync + 'static {}

enum PromiseInner<T>
where
    T: 'static,
{
    Oneshot(tokio::sync::oneshot::Sender<Result<T, RequestError>>),
    #[cfg_attr(
        all(not(feature = "ffi"), not(test)),
        expect(dead_code, reason = "only `FfiChannel` takes callbacks")
    )]
    Boxed(Box<dyn Callback<T>>),
}

pub(crate) struct Promise<T>
where
    T: 'static,
{
    inner: Option<PromiseInner<T>>,
}

impl<T> Promise<T>
where
    T: 'static,
{
    #[cfg_attr(
        all(not(feature = "ffi"), not(test)),
        expect(dead_code, reason = "only `FfiChannel` takes callbacks")
    )]
    pub(crate) fn new<F>(callback: F) -> Self
    where
        F: Callback<T>,
    {
        Self {
            inner: Some(PromiseInner::Boxed(Box::new(callback))),
        }
    }

    pub(crate) fn channel(tx: tokio::sync::oneshot::Sender<Result<T, RequestError>>) -> Self {
        Self {
            inner: Some(PromiseInner::Oneshot(tx)),
        }
    }

    /// Deliver `result`, unless a result was delivered already
    fn deliver(&mut self, result: Result<T, RequestError>) {
        if let Some(inner) = self.inner.take() {
            match inner {
                PromiseInner::Oneshot(tx) => {
                    tx.send(result).ok();
                }
                PromiseInner::Boxed(callback) => callback(result),
            }
        }
    }
}

impl<T> Complete<Result<T, RequestError>> for Promise<T>
where
    T: 'static,
{
    fn complete(mut self, result: Result<T, RequestError>) {
        self.deliver(result);
    }
}

impl<T> From<tokio::sync::oneshot::Sender<Result<T, RequestError>>> for Promise<T>
where
    T: 'static,
{
    fn from(tx: tokio::sync::oneshot::Sender<Result<T, RequestError>>) -> Self {
        Self::channel(tx)
    }
}

impl<T> Drop for Promise<T>
where
    T: 'static,
{
    fn drop(&mut self) {
        self.deliver(Err(Shutdown.into()));
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::sync::oneshot;

    use super::*;
    use crate::client::test_support::{answer, Completions};
    use crate::{AddressRange, Indexed, UnitId};

    const UNIT: UnitId = UnitId { value: 1 };
    const TIMEOUT: Duration = Duration::from_secs(1);

    fn read_coils(promise: read_bits::Promise) -> Request {
        let range = AddressRange::try_from(7, 2).unwrap();
        Request::read_coils(UNIT, TIMEOUT, range.of_read_bits().unwrap(), promise)
    }

    fn read_registers(promise: read_registers::Promise) -> Request {
        let range = AddressRange::try_from(7, 2).unwrap();
        let range = range.of_read_registers().unwrap();
        Request::read_holding_registers(UNIT, TIMEOUT, range, promise)
    }

    fn write_coil(promise: Promise<Indexed<bool>>) -> Request {
        Request::write_single_coil(UNIT, TIMEOUT, Indexed::new(7, true), promise)
    }

    #[test]
    fn a_dropped_request_invokes_its_callback() {
        let bits = Completions::new();
        drop(read_coils(read_bits::Promise::new(bits.bits())));
        assert_eq!(bits.take(), [Err(Shutdown.into())]);

        let registers = Completions::new();
        let promise = read_registers::Promise::new(registers.registers());
        drop(read_registers(promise));
        assert_eq!(registers.take(), [Err(Shutdown.into())]);

        let coil = Completions::new();
        drop(write_coil(Promise::new(coil.callback())));
        assert_eq!(coil.take(), [Err(Shutdown.into())]);
    }

    // catches a promise that delivers other values through a oneshot than through a callback, or
    // that delivers again when it drops
    #[test]
    fn an_answer_is_delivered_once_through_a_oneshot_or_a_callback() {
        let response = [0x01, 0x01, 0b0000_0010];
        let expected = Ok(vec![Indexed::new(7, false), Indexed::new(8, true)]);
        let (tx, mut rx) = oneshot::channel();
        answer(read_coils(tx.into()), &response);
        assert_eq!(rx.try_recv(), Ok(expected.clone()));
        let bits = Completions::new();
        answer(read_coils(read_bits::Promise::new(bits.bits())), &response);
        assert_eq!(bits.take(), [expected]);

        let response = [0x03, 0x04, 0x12, 0x34, 0x56, 0x78];
        let expected = Ok(vec![Indexed::new(7, 0x1234), Indexed::new(8, 0x5678)]);
        let (tx, mut rx) = oneshot::channel();
        answer(read_registers(tx.into()), &response);
        assert_eq!(rx.try_recv(), Ok(expected.clone()));
        let registers = Completions::new();
        let promise = read_registers::Promise::new(registers.registers());
        answer(read_registers(promise), &response);
        assert_eq!(registers.take(), [expected]);

        let response = [0x05, 0x00, 0x07, 0xFF, 0x00];
        let expected = Ok(Indexed::new(7, true));
        let (tx, mut rx) = oneshot::channel();
        answer(write_coil(tx.into()), &response);
        assert_eq!(rx.try_recv(), Ok(expected));
        let coil = Completions::new();
        answer(write_coil(Promise::new(coil.callback())), &response);
        assert_eq!(coil.take(), [expected]);
    }
}
