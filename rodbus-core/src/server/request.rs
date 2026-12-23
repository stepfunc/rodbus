// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use crate::app::bits::num_bytes_for_bits;
use crate::app::error::{AduParseError, InvalidRange};
use crate::app::exception::ExceptionCode;
use crate::app::function::FunctionCode;
use crate::app::traits::{FormatError, Loggable, Serialize};
use crate::app::types::*;
use crate::decode::AppDecodeLevel;
use crate::frame::{ExceptionFor, FrameHeader, FrameWriter, TxLog};
use crate::server::response::{BitWriter, RegisterWriter};
use crate::server::{RequestHandler, RequestKind, WriteCoils, WriteRegisters};

use scursor::ReadCursor;

#[derive(Debug)]
pub(crate) enum Request<'a> {
    ReadCoils(ReadBitsRange),
    ReadDiscreteInputs(ReadBitsRange),
    ReadHoldingRegisters(ReadRegistersRange),
    ReadInputRegisters(ReadRegistersRange),
    Write(WriteRequest<'a>),
}

/// The requests that write, which are the only ones that can be broadcast
#[derive(Debug)]
pub(crate) enum WriteRequest<'a> {
    SingleCoil(Indexed<bool>),
    SingleRegister(Indexed<u16>),
    MultipleCoils(WriteCoils<'a>),
    MultipleRegisters(WriteRegisters<'a>),
}

impl WriteRequest<'_> {
    /// Makes the write through the handler, the only place a write reaches it
    pub(crate) fn execute<T: RequestHandler + ?Sized>(
        &self,
        handler: &mut T,
    ) -> Result<(), ExceptionCode> {
        match self {
            WriteRequest::SingleCoil(x) => handler.write_single_coil(*x),
            WriteRequest::SingleRegister(x) => handler.write_single_register(*x),
            WriteRequest::MultipleCoils(x) => handler.write_multiple_coils(*x),
            WriteRequest::MultipleRegisters(x) => handler.write_multiple_registers(*x),
        }
    }
}

impl<'a> Request<'a> {
    pub(crate) fn get_function(&self) -> FunctionCode {
        self.kind().function()
    }

    /// What the request asks for, without its values
    pub(crate) fn kind(&self) -> RequestKind {
        match self {
            Request::ReadCoils(range) => RequestKind::ReadCoils(range.get()),
            Request::ReadDiscreteInputs(range) => RequestKind::ReadDiscreteInputs(range.get()),
            Request::ReadHoldingRegisters(range) => RequestKind::ReadHoldingRegisters(range.get()),
            Request::ReadInputRegisters(range) => RequestKind::ReadInputRegisters(range.get()),
            Request::Write(WriteRequest::SingleCoil(x)) => RequestKind::WriteSingleCoil(x.index),
            Request::Write(WriteRequest::SingleRegister(x)) => {
                RequestKind::WriteSingleRegister(x.index)
            }
            Request::Write(WriteRequest::MultipleCoils(x)) => {
                RequestKind::WriteMultipleCoils(x.range)
            }
            Request::Write(WriteRequest::MultipleRegisters(x)) => {
                RequestKind::WriteMultipleRegisters(x.range)
            }
        }
    }

    pub(crate) fn get_reply<'b, H, L>(
        &self,
        header: FrameHeader,
        handler: &mut H,
        writer: &'b mut FrameWriter,
        log: L,
    ) -> Result<&'b [u8], FormatError>
    where
        H: RequestHandler + ?Sized,
        L: TxLog,
    {
        fn write_result<T, L>(
            function: FunctionCode,
            header: FrameHeader,
            writer: &mut FrameWriter,
            result: Result<T, ExceptionCode>,
            log: L,
        ) -> Result<&[u8], FormatError>
        where
            T: Serialize + Loggable,
            L: TxLog,
        {
            match result {
                Ok(response) => writer.format_reply(header, function, &response, log),
                Err(ex) => writer.format_ex(header, ExceptionFor::Function(function), ex, log),
            }
        }

        let function = self.get_function();

        // make a first pass effort to serialize a response
        match self {
            Request::ReadCoils(range) => {
                let bits = BitWriter::new(*range, |i| handler.read_coil(i));
                writer.format_reply(header, function, &bits, log)
            }
            Request::ReadDiscreteInputs(range) => {
                let bits = BitWriter::new(*range, |i| handler.read_discrete_input(i));
                writer.format_reply(header, function, &bits, log)
            }
            Request::ReadHoldingRegisters(range) => {
                let registers = RegisterWriter::new(*range, |i| handler.read_holding_register(i));
                writer.format_reply(header, function, &registers, log)
            }
            Request::ReadInputRegisters(range) => {
                let registers = RegisterWriter::new(*range, |i| handler.read_input_register(i));
                writer.format_reply(header, function, &registers, log)
            }
            // a successful write is answered with what it wrote
            Request::Write(write) => {
                let result = write.execute(handler);
                match write {
                    WriteRequest::SingleCoil(x) => {
                        write_result(function, header, writer, result.map(|_| *x), log)
                    }
                    WriteRequest::SingleRegister(x) => {
                        write_result(function, header, writer, result.map(|_| *x), log)
                    }
                    WriteRequest::MultipleCoils(WriteCoils { range, .. })
                    | WriteRequest::MultipleRegisters(WriteRegisters { range, .. }) => {
                        write_result(function, header, writer, result.map(|_| *range), log)
                    }
                }
            }
        }
    }

    /// Decodes a request and checks it in the order of the function codes' state diagrams
    /// (MODBUS Application Protocol Specification V1.1b3 6.1-6.6, 6.11, 6.12): first the values
    /// it carries (its length, byte count, quantity and coil value), then the address range they
    /// reach
    ///
    /// A value check for a function goes before its range is validated, so that
    /// [`Rejection::Address`] only ever means the values were valid.
    #[cfg_attr(all(test, rodbus_no_panic), no_panic::no_panic)]
    pub(crate) fn parse(
        function: FunctionCode,
        cursor: &'a mut ReadCursor,
    ) -> Result<Self, Rejection> {
        match function {
            FunctionCode::ReadCoils => Ok(Request::ReadCoils(read_bits(cursor)?)),
            FunctionCode::ReadDiscreteInputs => Ok(Request::ReadDiscreteInputs(read_bits(cursor)?)),
            FunctionCode::ReadHoldingRegisters => {
                Ok(Request::ReadHoldingRegisters(read_registers(cursor)?))
            }
            FunctionCode::ReadInputRegisters => {
                Ok(Request::ReadInputRegisters(read_registers(cursor)?))
            }
            FunctionCode::WriteSingleCoil => {
                let index = cursor.read_u16_be()?;
                let value = cursor.read_u16_be()?;
                cursor.expect_empty()?;
                Ok(Request::Write(WriteRequest::SingleCoil(Indexed::new(
                    index,
                    coil_from_u16(value)?,
                ))))
            }
            FunctionCode::WriteSingleRegister => {
                let index = cursor.read_u16_be()?;
                let value = cursor.read_u16_be()?;
                cursor.expect_empty()?;
                Ok(Request::Write(WriteRequest::SingleRegister(Indexed::new(
                    index, value,
                ))))
            }
            FunctionCode::WriteMultipleCoils => {
                let (start, count) = decode_range(cursor)?;
                // the byte count and the length of the values, then their quantity
                let bytes = read_counted(cursor, num_bytes_for_bits(count))?;
                let range = LimitedRange::received(start, count, write_coils_byte_count)?.get();
                let values = BitIterator::new(range, bytes);
                Ok(Request::Write(WriteRequest::MultipleCoils(
                    WriteCoils::new(range, values),
                )))
            }
            FunctionCode::WriteMultipleRegisters => {
                let (start, count) = decode_range(cursor)?;
                // the byte count and the length of the values, then their quantity
                let bytes = read_counted(cursor, num_bytes_for_registers(count))?;
                let range = LimitedRange::received(start, count, write_registers_byte_count)?.get();
                let values = RegisterIterator::new(range, bytes);
                Ok(Request::Write(WriteRequest::MultipleRegisters(
                    WriteRegisters::new(range, values),
                )))
            }
        }
    }
}

/// A starting address and quantity as a request carries them, not yet checked
fn decode_range(cursor: &mut ReadCursor) -> Result<(u16, u16), Rejection> {
    let start = cursor.read_u16_be()?;
    let count = cursor.read_u16_be()?;
    Ok((start, count))
}

/// The range of a read of coils or discrete inputs, which is all the request carries
fn read_bits(cursor: &mut ReadCursor) -> Result<ReadBitsRange, Rejection> {
    let (start, count) = decode_range(cursor)?;
    cursor.expect_empty()?;
    Ok(ReadBitsRange::received(start, count)?)
}

/// The range of a read of registers, which is all the request carries
fn read_registers(cursor: &mut ReadCursor) -> Result<ReadRegistersRange, Rejection> {
    let (start, count) = decode_range(cursor)?;
    cursor.expect_empty()?;
    Ok(ReadRegistersRange::received(start, count)?)
}

/// Why [`Request::parse`] refused a request, which decides the exception it's answered with
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Rejection {
    /// A value the request carries isn't valid for its function, or its length doesn't match
    /// its function
    Value(BadValue),
    /// The values are valid, but the range they address runs past address 0xFFFF
    Address { start: u16, count: u16 },
}

/// What a refused request's values or length got wrong, which [`Rejection::Value`] reports
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum BadValue {
    /// Its quantity is zero or more than the function allows
    Range(InvalidRange),
    /// Its length, byte count or coil value doesn't fit its function
    Format(AduParseError),
}

impl Rejection {
    /// The exception a refused request is answered with (MODBUS Application Protocol
    /// Specification V1.1b3 7)
    pub(crate) fn exception(self) -> ExceptionCode {
        match self {
            Rejection::Value(_) => ExceptionCode::IllegalDataValue,
            Rejection::Address { .. } => ExceptionCode::IllegalDataAddress,
        }
    }
}

impl From<InvalidRange> for Rejection {
    fn from(err: InvalidRange) -> Self {
        match err {
            InvalidRange::AddressOverflow(start, count) => Rejection::Address { start, count },
            InvalidRange::CountOfZero | InvalidRange::CountTooLargeForType(..) => {
                Rejection::Value(BadValue::Range(err))
            }
        }
    }
}

impl From<AduParseError> for Rejection {
    fn from(err: AduParseError) -> Self {
        Rejection::Value(BadValue::Format(err))
    }
}

impl From<scursor::ReadError> for Rejection {
    fn from(err: scursor::ReadError) -> Self {
        AduParseError::from(err).into()
    }
}

impl From<scursor::TrailingBytes> for Rejection {
    fn from(err: scursor::TrailingBytes) -> Self {
        AduParseError::from(err).into()
    }
}

impl core::fmt::Display for Rejection {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Rejection::Value(BadValue::Range(err)) => write!(f, "{err}"),
            Rejection::Value(BadValue::Format(err)) => write!(f, "{err}"),
            Rejection::Address { start, count } => {
                write!(f, "{}", InvalidRange::AddressOverflow(*start, *count))
            }
        }
    }
}

pub(crate) struct RequestDisplay<'a, 'b> {
    request: &'a Request<'b>,
    level: AppDecodeLevel,
}

impl<'a, 'b> RequestDisplay<'a, 'b> {
    pub(crate) fn new(level: AppDecodeLevel, request: &'a Request<'b>) -> Self {
        Self { request, level }
    }
}

impl core::fmt::Display for RequestDisplay<'_, '_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}", self.request.get_function())?;

        if self.level.data_headers() {
            match self.request {
                Request::ReadCoils(range) | Request::ReadDiscreteInputs(range) => {
                    write!(f, " {}", range.get())?;
                }
                Request::ReadHoldingRegisters(range) | Request::ReadInputRegisters(range) => {
                    write!(f, " {}", range.get())?;
                }
                Request::Write(WriteRequest::SingleCoil(request)) => {
                    write!(f, " {request}")?;
                }
                Request::Write(WriteRequest::SingleRegister(request)) => {
                    write!(f, " {request}")?;
                }
                Request::Write(WriteRequest::MultipleCoils(items)) => {
                    write!(
                        f,
                        " {}",
                        BitIteratorDisplay::new(self.level, items.iterator)
                    )?;
                }
                Request::Write(WriteRequest::MultipleRegisters(items)) => {
                    write!(
                        f,
                        " {}",
                        RegisterIteratorDisplay::new(self.level, items.iterator)
                    )?;
                }
            }
        }

        Ok(())
    }
}
