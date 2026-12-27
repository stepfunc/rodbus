// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use core::fmt::{Display, from_fn};
use core::time::Duration;

use scursor::{ReadCursor, WriteCursor};

use crate::app::error::{AduParseError, RequestError, RequestErrorDetail, RequestErrorKind};
use crate::app::exception::ExceptionCode;
use crate::app::function::FunctionCode;
use crate::app::period::Period;
use crate::app::traits::{FormatError, Loggable, Serialize};
use crate::app::types::{AddressRange, Indexed, ReadBitsRange, ReadRegistersRange, UnitId};
use crate::client::Completions;
use crate::client::read_set::ReadSet;
use crate::client::requests::read::ReadRequest;
use crate::client::requests::read_set::ReadSetRequest;
use crate::client::requests::write::WriteRequest;
use crate::client::requests::write_multiple::{WriteCoils, WriteRegisters};
use crate::decode::AppDecodeLevel;
use crate::driver::EndReason;
use crate::frame::FunctionField;

/// One request, and where its result goes
///
/// Each is made from the unit it's for, its response timeout, its validated input and the sink that
/// completes it. Whoever makes one validates first, so an input that's refused reaches no sink.
///
/// The response timeout starts once the request was sent.
///
/// A request takes about 300 bytes, since it has room for the largest write.
pub struct Request<S: Completions> {
    pub(super) id: UnitId,
    timeout: Period,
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
///
/// `C` and `R` are what a write of several coils and of several registers holds: their values, or
/// only the range once the client took them.
pub(crate) enum RequestDetails<S: Completions, C = WriteCoils, R = WriteRegisters> {
    ReadCoils(ReadRequest<ReadBitsRange, S::Bits>),
    ReadDiscreteInputs(ReadRequest<ReadBitsRange, S::Bits>),
    ReadHoldingRegisters(ReadRequest<ReadRegistersRange, S::Registers>),
    ReadInputRegisters(ReadRequest<ReadRegistersRange, S::Registers>),
    WriteSingleCoil(WriteRequest<Indexed<bool>, S::Sink<Indexed<bool>>>),
    WriteSingleRegister(WriteRequest<Indexed<u16>, S::Sink<Indexed<u16>>>),
    WriteMultipleCoils(WriteRequest<C, S::Sink<AddressRange>>),
    WriteMultipleRegisters(WriteRequest<R, S::Sink<AddressRange>>),
    ReadSet(ReadSetRequest<S::ReadSet>),
}

/// A request that the client took, which holds what is needed for its responses
pub(super) struct Active<S: Completions> {
    pub(super) id: UnitId,
    timeout: Period,
    pub(super) details: RequestDetails<S, AddressRange, AddressRange>,
}

impl<S: Completions> Request<S> {
    fn new(id: UnitId, timeout: Period, details: RequestDetails<S>) -> Self {
        Self {
            id,
            timeout,
            details,
        }
    }

    /// A read of coils
    pub fn read_coils(unit: UnitId, timeout: Period, range: ReadBitsRange, sink: S::Bits) -> Self {
        let details = RequestDetails::ReadCoils(ReadRequest::new(range, sink));
        Self::new(unit, timeout, details)
    }

    /// A read of discrete inputs
    pub fn read_discrete_inputs(
        unit: UnitId,
        timeout: Period,
        range: ReadBitsRange,
        sink: S::Bits,
    ) -> Self {
        let details = RequestDetails::ReadDiscreteInputs(ReadRequest::new(range, sink));
        Self::new(unit, timeout, details)
    }

    /// A read of holding registers
    pub fn read_holding_registers(
        unit: UnitId,
        timeout: Period,
        range: ReadRegistersRange,
        sink: S::Registers,
    ) -> Self {
        let details = RequestDetails::ReadHoldingRegisters(ReadRequest::new(range, sink));
        Self::new(unit, timeout, details)
    }

    /// A read of input registers
    pub fn read_input_registers(
        unit: UnitId,
        timeout: Period,
        range: ReadRegistersRange,
        sink: S::Registers,
    ) -> Self {
        let details = RequestDetails::ReadInputRegisters(ReadRequest::new(range, sink));
        Self::new(unit, timeout, details)
    }

    /// A write of one coil
    pub fn write_single_coil(
        unit: UnitId,
        timeout: Period,
        coil: Indexed<bool>,
        sink: S::Sink<Indexed<bool>>,
    ) -> Self {
        let details = RequestDetails::WriteSingleCoil(WriteRequest::new(coil, sink));
        Self::new(unit, timeout, details)
    }

    /// A write of one register
    pub fn write_single_register(
        unit: UnitId,
        timeout: Period,
        register: Indexed<u16>,
        sink: S::Sink<Indexed<u16>>,
    ) -> Self {
        let details = RequestDetails::WriteSingleRegister(WriteRequest::new(register, sink));
        Self::new(unit, timeout, details)
    }

    /// A write of consecutive coils
    pub fn write_multiple_coils(
        unit: UnitId,
        timeout: Period,
        write: WriteCoils,
        sink: S::Sink<AddressRange>,
    ) -> Self {
        let details = RequestDetails::WriteMultipleCoils(WriteRequest::new(write, sink));
        Self::new(unit, timeout, details)
    }

    /// A write of consecutive registers
    pub fn write_multiple_registers(
        unit: UnitId,
        timeout: Period,
        write: WriteRegisters,
        sink: S::Sink<AddressRange>,
    ) -> Self {
        let details = RequestDetails::WriteMultipleRegisters(WriteRequest::new(write, sink));
        Self::new(unit, timeout, details)
    }

    /// A run of `reads`: its requests are sent in order, `timeout` is the time for the next response,
    /// and the sink gets each response, then the result of the run
    ///
    /// The first request that fails, fails the run with its error.
    pub fn read_set(unit: UnitId, timeout: Period, reads: &ReadSet, sink: S::ReadSet) -> Self {
        let details = RequestDetails::ReadSet(ReadSetRequest::new(reads, sink));
        Self::new(unit, timeout, details)
    }

    /// Fail the request for `reason`, without logging it
    pub fn fail(self, reason: EndReason) {
        self.into_active().fail(reason);
    }

    /// What is left to hold once the request is formatted
    pub(super) fn into_active(self) -> Active<S> {
        let details = match self.details {
            RequestDetails::ReadCoils(x) => RequestDetails::ReadCoils(x),
            RequestDetails::ReadDiscreteInputs(x) => RequestDetails::ReadDiscreteInputs(x),
            RequestDetails::ReadHoldingRegisters(x) => RequestDetails::ReadHoldingRegisters(x),
            RequestDetails::ReadInputRegisters(x) => RequestDetails::ReadInputRegisters(x),
            RequestDetails::WriteSingleCoil(x) => RequestDetails::WriteSingleCoil(x),
            RequestDetails::WriteSingleRegister(x) => RequestDetails::WriteSingleRegister(x),
            RequestDetails::WriteMultipleCoils(x) => {
                RequestDetails::WriteMultipleCoils(x.into_echo())
            }
            RequestDetails::WriteMultipleRegisters(x) => {
                RequestDetails::WriteMultipleRegisters(x.into_echo())
            }
            RequestDetails::ReadSet(x) => RequestDetails::ReadSet(x),
        };
        Active {
            id: self.id,
            timeout: self.timeout,
            details,
        }
    }
}

impl<S: Completions> Active<S> {
    /// What the request is, for the log: its function and unit
    pub(super) fn name(&self) -> impl Display + use<S> {
        let (function, unit) = (self.details.function(), self.id);
        from_fn(move |f| write!(f, "{function} to unit {unit}"))
    }

    /// The response timeout, which starts once the request was sent
    pub(super) fn timeout(&self) -> Duration {
        self.timeout.into()
    }

    /// Complete the request with the response in `payload`, or the error in it, which is also
    /// returned. A run of a set that has more to read isn't complete: it is returned at its next
    /// request, to send
    pub(super) fn handle_response(
        self,
        payload: &[u8],
        decode: AppDecodeLevel,
    ) -> Result<Option<Self>, RequestError> {
        let Self {
            id,
            timeout,
            details,
        } = self;
        let function = details.function();
        match Self::body(payload, function) {
            Ok(body) => {
                let next = details.handle_response(body, function, decode)?;
                Ok(next.map(|details| Self {
                    id,
                    timeout,
                    details,
                }))
            }
            Err(err) => {
                if let (true, RequestErrorKind::Exception(ex)) = (decode.enabled(), err.kind()) {
                    info!("PDU RX - {} {:?}", FunctionField::Exception(function), ex);
                }
                details.fail(err);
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

    /// Fail the request for `reason`, without logging it
    pub(super) fn fail(self, reason: EndReason) {
        self.details.fail(RequestErrorDetail::from(reason).into());
    }

    /// Fail the request, which a session took, with `error`, and log a warning
    pub(super) fn fail_in_session(self, error: RequestError) {
        warn!("{} failed: {error}", self.name());
        self.details.fail(error);
    }

    /// What follows the function code of the response in `payload`, which must be `expected`
    fn body(payload: &[u8], expected: FunctionCode) -> Result<ReadCursor<'_>, RequestError> {
        let mut cursor = ReadCursor::new(payload);
        let function = cursor
            .read_u8()
            .inspect_err(|_| debug!("unable to read function code"))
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
        if function != expected_function.as_error() {
            debug!(
                "function code {:#04X} does not match the expected {:#04X}",
                function,
                expected_function.get_value()
            );
            return AduParseError::UnknownResponseFunction(
                function,
                expected_function.get_value(),
                expected_function.as_error(),
            )
            .into();
        }
        let exception = match cursor.read_u8() {
            Ok(x) => ExceptionCode::from(x),
            Err(err) => return AduParseError::from(err).into(),
        };
        if !cursor.is_empty() {
            debug!("invalid modbus exception");
            return AduParseError::TrailingBytes(cursor.remaining()).into();
        }
        exception.into()
    }
}

impl<S: Completions, C, R> RequestDetails<S, C, R> {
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
            RequestDetails::ReadSet(x) => x.function(),
        }
    }
}

impl<S: Completions> RequestDetails<S, AddressRange, AddressRange> {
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
            RequestDetails::ReadSet(x) => x.fail(err),
        }
    }

    /// Complete the request with the response at `cursor`, unless it's a run of a set that has
    /// more to read, which is returned
    fn handle_response(
        self,
        cursor: ReadCursor,
        function: FunctionCode,
        decode: AppDecodeLevel,
    ) -> Result<Option<Self>, RequestError> {
        match self {
            RequestDetails::ReadCoils(x) | RequestDetails::ReadDiscreteInputs(x) => {
                x.handle_response(cursor, function, decode)?
            }
            RequestDetails::ReadHoldingRegisters(x) | RequestDetails::ReadInputRegisters(x) => {
                x.handle_response(cursor, function, decode)?
            }
            RequestDetails::WriteSingleCoil(x) => x.handle_response(cursor, function, decode)?,
            RequestDetails::WriteSingleRegister(x) => {
                x.handle_response(cursor, function, decode)?
            }
            RequestDetails::WriteMultipleCoils(x) => x.handle_response(cursor, function, decode)?,
            RequestDetails::WriteMultipleRegisters(x) => {
                x.handle_response(cursor, function, decode)?
            }
            RequestDetails::ReadSet(x) => {
                let next = x.handle_response(cursor, decode)?;
                return Ok(next.map(RequestDetails::ReadSet));
            }
        }
        Ok(None)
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
            RequestDetails::ReadSet(x) => x.serialize(cursor),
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
        match self {
            RequestDetails::ReadCoils(details) | RequestDetails::ReadDiscreteInputs(details) => {
                write!(f, "{}", details.range.get())
            }
            RequestDetails::ReadHoldingRegisters(details)
            | RequestDetails::ReadInputRegisters(details) => {
                write!(f, "{}", details.range.get())
            }
            RequestDetails::WriteSingleCoil(details) => write!(f, "{}", details.request),
            RequestDetails::WriteSingleRegister(details) => write!(f, "{}", details.request),
            RequestDetails::WriteMultipleCoils(details) => details.request.log(level, f),
            RequestDetails::WriteMultipleRegisters(details) => details.request.log(level, f),
            RequestDetails::ReadSet(details) => write!(f, "{}", details.range()),
        }
    }
}
