// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use core::time::Duration;

use scursor::{ReadCursor, WriteCursor};

use crate::client::requests::read::ReadRequest;
use crate::client::requests::read_bits::Bits;
use crate::client::requests::read_registers::Registers;
use crate::client::requests::write_multiple::{LimitedWrite, MultipleWriteRequest};
use crate::client::requests::write_single::SingleWrite;
use crate::client::session::Completions;
use crate::common::end::EndReason;
use crate::common::function::FunctionCode;
use crate::common::traits::{FormatError, Loggable, Serialize};
use crate::decode::AppDecodeLevel;
use crate::error::{AduParseError, RequestError, RequestErrorDetail};
use crate::exception::ExceptionCode;
use crate::types::{AddressRange, Indexed, ReadBitsRange, ReadRegistersRange, UnitId};

/// One request, and where its result goes
///
/// Each is made from the unit it's for, its response timeout, its validated input and the sink that
/// completes it. Whoever makes one validates first, so an input that's refused reaches no sink.
///
/// The response timeout starts once the request was sent. A zero one, whose deadline would already
/// be due then, is replaced by one millisecond.
pub(crate) struct Request<S: Completions> {
    pub(super) id: UnitId,
    /// never zero
    timeout: Duration,
    pub(crate) details: RequestDetails<S>,
}

impl<S: Completions> core::fmt::Debug for Request<S> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Request")
            .field("unit", &self.id)
            .field("function", &self.details.function())
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

/// What a request asks for, by its function, and the sink that completes it
pub(crate) enum RequestDetails<S: Completions> {
    ReadCoils(ReadRequest<Bits, S::Bits>),
    ReadDiscreteInputs(ReadRequest<Bits, S::Bits>),
    ReadHoldingRegisters(ReadRequest<Registers, S::Registers>),
    ReadInputRegisters(ReadRequest<Registers, S::Registers>),
    WriteSingleCoil(SingleWrite<Indexed<bool>, S::Sink<Indexed<bool>>>),
    WriteSingleRegister(SingleWrite<Indexed<u16>, S::Sink<Indexed<u16>>>),
    WriteMultipleCoils(MultipleWriteRequest<bool, S::Sink<AddressRange>>),
    WriteMultipleRegisters(MultipleWriteRequest<u16, S::Sink<AddressRange>>),
}

impl<S: Completions> Request<S> {
    /// The response timeout that replaces a zero one
    const ZERO_TIMEOUT_REPLACEMENT: Duration = Duration::from_millis(1);

    fn new(id: UnitId, timeout: Duration, details: RequestDetails<S>) -> Self {
        let timeout = if timeout.is_zero() {
            Self::ZERO_TIMEOUT_REPLACEMENT
        } else {
            timeout
        };
        Self {
            id,
            timeout,
            details,
        }
    }

    /// A read of coils
    pub(crate) fn read_coils(
        unit: UnitId,
        timeout: Duration,
        range: ReadBitsRange,
        sink: S::Bits,
    ) -> Self {
        let details = RequestDetails::ReadCoils(ReadRequest::new(range, sink));
        Self::new(unit, timeout, details)
    }

    /// A read of discrete inputs
    pub(crate) fn read_discrete_inputs(
        unit: UnitId,
        timeout: Duration,
        range: ReadBitsRange,
        sink: S::Bits,
    ) -> Self {
        let details = RequestDetails::ReadDiscreteInputs(ReadRequest::new(range, sink));
        Self::new(unit, timeout, details)
    }

    /// A read of holding registers
    pub(crate) fn read_holding_registers(
        unit: UnitId,
        timeout: Duration,
        range: ReadRegistersRange,
        sink: S::Registers,
    ) -> Self {
        let details = RequestDetails::ReadHoldingRegisters(ReadRequest::new(range, sink));
        Self::new(unit, timeout, details)
    }

    /// A read of input registers
    pub(crate) fn read_input_registers(
        unit: UnitId,
        timeout: Duration,
        range: ReadRegistersRange,
        sink: S::Registers,
    ) -> Self {
        let details = RequestDetails::ReadInputRegisters(ReadRequest::new(range, sink));
        Self::new(unit, timeout, details)
    }

    /// A write of one coil
    pub(crate) fn write_single_coil(
        unit: UnitId,
        timeout: Duration,
        coil: Indexed<bool>,
        sink: S::Sink<Indexed<bool>>,
    ) -> Self {
        let details = RequestDetails::WriteSingleCoil(SingleWrite::new(coil, sink));
        Self::new(unit, timeout, details)
    }

    /// A write of one register
    pub(crate) fn write_single_register(
        unit: UnitId,
        timeout: Duration,
        register: Indexed<u16>,
        sink: S::Sink<Indexed<u16>>,
    ) -> Self {
        let details = RequestDetails::WriteSingleRegister(SingleWrite::new(register, sink));
        Self::new(unit, timeout, details)
    }

    /// A write of consecutive coils
    pub(crate) fn write_multiple_coils(
        unit: UnitId,
        timeout: Duration,
        write: LimitedWrite<bool>,
        sink: S::Sink<AddressRange>,
    ) -> Self {
        let details = RequestDetails::WriteMultipleCoils(MultipleWriteRequest::new(write, sink));
        Self::new(unit, timeout, details)
    }

    /// A write of consecutive registers
    pub(crate) fn write_multiple_registers(
        unit: UnitId,
        timeout: Duration,
        write: LimitedWrite<u16>,
        sink: S::Sink<AddressRange>,
    ) -> Self {
        let details =
            RequestDetails::WriteMultipleRegisters(MultipleWriteRequest::new(write, sink));
        Self::new(unit, timeout, details)
    }

    /// The response timeout, which starts once the request was sent
    pub(super) fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Complete the request with the response in `payload`, or the error in it, which is also
    /// returned
    pub(super) fn handle_response(
        self,
        payload: &[u8],
        decode: AppDecodeLevel,
    ) -> Result<(), RequestError> {
        let function = self.details.function();
        match Self::body(payload, function) {
            Ok(body) => self.details.handle_response(body, function, decode),
            Err(err) => {
                self.details.fail(err);
                Err(err)
            }
        }
    }

    /// Complete the request, whose deadline passed without an answer, as a timeout, which is also
    /// returned
    ///
    /// Nothing answers a `broadcast`, so a write sent as one succeeds instead, with what a response
    /// would have given. A read has no result without a response.
    pub(super) fn expire(self, broadcast: bool) -> Result<(), RequestError> {
        match self.details {
            RequestDetails::WriteSingleCoil(x) if broadcast => x.complete_unanswered(),
            RequestDetails::WriteSingleRegister(x) if broadcast => x.complete_unanswered(),
            RequestDetails::WriteMultipleCoils(x) if broadcast => x.complete_unanswered(),
            RequestDetails::WriteMultipleRegisters(x) if broadcast => x.complete_unanswered(),
            details => {
                let error = RequestErrorDetail::ResponseTimeout.into();
                details.fail(error);
                return Err(error);
            }
        }
        Ok(())
    }

    /// Fail the request, which no session took, for `reason`
    pub(crate) fn fail(self, reason: EndReason) {
        self.details.fail(RequestErrorDetail::from(reason).into());
    }

    /// Fail the request, which a session took, with `error`
    pub(super) fn fail_in_session(self, error: RequestError) {
        tracing::warn!("request error: {error}");
        self.details.fail(error);
    }

    /// What follows the function code of the response in `payload`, which must be `expected`
    fn body(payload: &[u8], expected: FunctionCode) -> Result<ReadCursor<'_>, RequestError> {
        let mut cursor = ReadCursor::new(payload);
        let function = cursor
            .read_u8()
            .inspect_err(|_| tracing::debug!("unable to read function code"))
            .map_err(AduParseError::from)?;

        if function != expected.get_value() {
            return Err(Self::get_error_for(function, expected, cursor));
        }
        Ok(cursor)
    }

    fn get_error_for(
        function: u8,
        expected_function: FunctionCode,
        mut cursor: ReadCursor,
    ) -> RequestError {
        if function == expected_function.as_error() {
            match cursor.read_u8() {
                Ok(x) => {
                    let exception = ExceptionCode::from(x);
                    if cursor.is_empty() {
                        tracing::debug!(
                            "PDU RX - Modbus exception {:?} ({:#04X})",
                            exception,
                            u8::from(exception)
                        );
                        exception.into()
                    } else {
                        tracing::debug!("invalid modbus exception");
                        AduParseError::TrailingBytes(cursor.remaining()).into()
                    }
                }
                Err(err) => AduParseError::from(err).into(),
            }
        } else {
            tracing::debug!(
                "function code {:#04X} does not match the expected {:#04X}",
                function,
                expected_function.get_value()
            );
            AduParseError::UnknownResponseFunction(
                function,
                expected_function.get_value(),
                expected_function.as_error(),
            )
            .into()
        }
    }
}

impl<S: Completions> RequestDetails<S> {
    pub(crate) fn function(&self) -> FunctionCode {
        match self {
            RequestDetails::ReadCoils(_) => FunctionCode::ReadCoils,
            RequestDetails::ReadDiscreteInputs(_) => FunctionCode::ReadDiscreteInputs,
            RequestDetails::ReadHoldingRegisters(_) => FunctionCode::ReadHoldingRegisters,
            RequestDetails::ReadInputRegisters(_) => FunctionCode::ReadInputRegisters,
            RequestDetails::WriteSingleCoil(_) => FunctionCode::WriteSingleCoil,
            RequestDetails::WriteSingleRegister(_) => FunctionCode::WriteSingleRegister,
            RequestDetails::WriteMultipleCoils(_) => FunctionCode::WriteMultipleCoils,
            RequestDetails::WriteMultipleRegisters(_) => FunctionCode::WriteMultipleRegisters,
        }
    }

    fn fail(self, err: RequestError) {
        match self {
            RequestDetails::ReadCoils(x) | RequestDetails::ReadDiscreteInputs(x) => x.fail(err),
            RequestDetails::ReadHoldingRegisters(x) | RequestDetails::ReadInputRegisters(x) => {
                x.fail(err)
            }
            RequestDetails::WriteSingleCoil(x) => x.fail(err),
            RequestDetails::WriteSingleRegister(x) => x.fail(err),
            RequestDetails::WriteMultipleCoils(x) => x.fail(err),
            RequestDetails::WriteMultipleRegisters(x) => x.fail(err),
        }
    }

    fn handle_response(
        self,
        cursor: ReadCursor,
        function: FunctionCode,
        decode: AppDecodeLevel,
    ) -> Result<(), RequestError> {
        match self {
            RequestDetails::ReadCoils(x) | RequestDetails::ReadDiscreteInputs(x) => {
                x.handle_response(cursor, function, decode)
            }
            RequestDetails::ReadHoldingRegisters(x) | RequestDetails::ReadInputRegisters(x) => {
                x.handle_response(cursor, function, decode)
            }
            RequestDetails::WriteSingleCoil(x) => x.handle_response(cursor, function, decode),
            RequestDetails::WriteSingleRegister(x) => x.handle_response(cursor, function, decode),
            RequestDetails::WriteMultipleCoils(x) => x.handle_response(cursor, function, decode),
            RequestDetails::WriteMultipleRegisters(x) => {
                x.handle_response(cursor, function, decode)
            }
        }
    }
}

impl<S: Completions> Serialize for RequestDetails<S> {
    fn serialize(&self, cursor: &mut WriteCursor) -> Result<(), FormatError> {
        match self {
            RequestDetails::ReadCoils(x) => x.serialize(cursor),
            RequestDetails::ReadDiscreteInputs(x) => x.serialize(cursor),
            RequestDetails::ReadHoldingRegisters(x) => x.serialize(cursor),
            RequestDetails::ReadInputRegisters(x) => x.serialize(cursor),
            RequestDetails::WriteSingleCoil(x) => x.serialize(cursor),
            RequestDetails::WriteSingleRegister(x) => x.serialize(cursor),
            RequestDetails::WriteMultipleCoils(x) => x.serialize(cursor),
            RequestDetails::WriteMultipleRegisters(x) => x.serialize(cursor),
        }
    }
}

impl<S: Completions> Loggable for RequestDetails<S> {
    fn log(
        &self,
        _payload: &[u8],
        level: AppDecodeLevel,
        f: &mut core::fmt::Formatter,
    ) -> core::fmt::Result {
        write!(f, "{}", RequestDetailsDisplay::new(level, self))
    }
}

struct RequestDetailsDisplay<'a, S: Completions> {
    request: &'a RequestDetails<S>,
    level: AppDecodeLevel,
}

impl<'a, S: Completions> RequestDetailsDisplay<'a, S> {
    fn new(level: AppDecodeLevel, request: &'a RequestDetails<S>) -> Self {
        Self { request, level }
    }
}

impl<S: Completions> core::fmt::Display for RequestDetailsDisplay<'_, S> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        if self.level.data_headers() {
            match self.request {
                RequestDetails::ReadCoils(details) => {
                    write!(f, "{}", details.request.get())?;
                }
                RequestDetails::ReadDiscreteInputs(details) => {
                    write!(f, "{}", details.request.get())?;
                }
                RequestDetails::ReadHoldingRegisters(details) => {
                    write!(f, "{}", details.request.get())?;
                }
                RequestDetails::ReadInputRegisters(details) => {
                    write!(f, "{}", details.request.get())?;
                }
                RequestDetails::WriteSingleCoil(details) => {
                    write!(f, "{}", details.request)?;
                }
                RequestDetails::WriteSingleRegister(details) => {
                    write!(f, "{}", details.request)?;
                }
                RequestDetails::WriteMultipleCoils(details) => {
                    write!(f, "{}", details.request.range())?;
                    if self.level.data_values() {
                        for x in details.request.iter() {
                            write!(f, "\n{x}")?;
                        }
                    }
                }
                RequestDetails::WriteMultipleRegisters(details) => {
                    write!(f, "{}", details.request.range())?;
                    if self.level.data_values() {
                        for x in details.request.iter() {
                            write!(f, "\n{x}")?;
                        }
                    }
                }
            }
        }

        Ok(())
    }
}
