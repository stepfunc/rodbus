// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! Links the functions marked `no_panic`, here and in the crate, into the test binary with input the
//! compiler can't know, so that each is checked for every input. The link fails if the optimizer
//! can't remove every path to a panic from one of them.
//!
//! A clean link proves that none of these can panic:
//!
//! - a server session over TCP, or over RTU at any baud rate: making one, then any step of its I/O
//!   loop from any state and at any time. A step is a poll and what it asks for: writing a reply,
//!   reading, or handling a request, from its parsing and authorization to the formatted reply,
//!   broadcasts included
//! - a client session over the same: making one, giving it any request, any step of its I/O loop,
//!   and ending it for any reason. A step writes a request, or reads, matches a response to its
//!   request, parses it and completes the request with its values, an exception or a timeout
//! - framing a request or a reply into a buffer that is too small
//!
//! These are outside the check:
//!
//! - the application's handlers and authorizer and whatever locks a handler, which `InputHandler`
//!   and `InputUnit` stand in for, and whatever a client's results go to, which `InputSinks` stands
//!   in for. The sessions are generic over them, so they're proven with these stand-ins, not with
//!   the types `rodbus` uses
//! - logging, since formatting through `tracing` can't be checked: the check links the crate
//!   without a logging feature, so every log statement compiles to nothing
//! - making a request, which can allocate for the values it writes
//! - everything in `rodbus`: its I/O loops, connections, TLS and serial ports
//!
//! It links the test build, which differs from the library's in this crate's test-only code.
//!
//! Generic code is checked for each type the crate uses it with.
//!
//! Built by the `no-panic` CI job with `--cfg rodbus_no_panic`, in release with LTO and one
//! codegen unit, which the optimizer needs to see through calls into other crates. The job links
//! through `.github/scripts/no-panic-check.sh`, which then lists the binary's tests and compares
//! them with its own list of these harnesses, so a harness added or renamed here goes in that list
//! too. It also links the canary in `tests/no_panic_canary.rs`, which must fail, so that a check
//! that has stopped detecting panics doesn't pass.

// the check sees a panic path by its unwinding, so a binary built to abort would link one
#[cfg(not(panic = "unwind"))]
compile_error!("the no-panic check requires panic unwinding");

use core::num::NonZeroUsize;
use core::time::Duration;

use scursor::WriteCursor;

use crate::app::error::RequestError;
use crate::app::exception::ExceptionCode;
use crate::app::function::FunctionCode;
use crate::app::period::Period;
use crate::app::traits::Serialize;
use crate::app::types::{AddressRange, Indexed, ReadBitsRange, ReadRegistersRange, UnitId};
use crate::client::requests::write_multiple::{LimitedWrite, WriteMultiple};
use crate::client::{self, Client, Complete, Completions};
use crate::decode::DecodeLevel;
use crate::driver::{Core, EndReason, MonotonicTime, Read, Wait};
use crate::frame::constants::MAX_FRAME_LENGTH;
use crate::frame::{format, FrameDestination, FrameHeader, FunctionField, TxId};
use crate::server::response::{BitWriter, RegisterWriter};
use crate::server::{
    Action, Authorization, RequestHandler, RequestKind, Server, Unit, Units, WriteCoils,
    WriteRegisters,
};

fn input() -> Vec<u8> {
    match std::env::var_os("RODBUS_NO_PANIC_INPUT") {
        Some(path) => std::fs::read(path).unwrap_or_default(),
        None => Vec::new(),
    }
}

/// a body framed with `header` into the first `len` bytes of a frame-sized buffer, none if `len`
/// is longer, returning the frame's length
#[no_panic::no_panic]
fn framed<T: Serialize>(
    header: FrameHeader,
    function: FunctionField,
    body: &T,
    len: usize,
) -> usize {
    let mut buffer = [0; MAX_FRAME_LENGTH];
    let mut cursor = WriteCursor::new(buffer.get_mut(..len).unwrap_or_default());
    match format(&mut cursor, header, function, body) {
        Ok(info) => {
            core::hint::black_box(info.pdu);
            cursor.position()
        }
        Err(_) => 0,
    }
}

/// a header for each transport: TCP, RTU to the unit and RTU broadcast
fn headers(unit_id: UnitId, tx_id: TxId) -> Vec<FrameHeader> {
    vec![
        FrameHeader::new_tcp_header(unit_id, tx_id),
        FrameHeader::new_rtu_header(FrameDestination::UnitId(unit_id)),
        FrameHeader::new_rtu_header(FrameDestination::Broadcast),
    ]
}

/// a body framed for each transport
fn written<T: Serialize>(
    unit_id: UnitId,
    tx_id: TxId,
    function: FunctionField,
    body: &T,
    len: usize,
) {
    for header in headers(unit_id, tx_id) {
        core::hint::black_box(framed(header, function, body, len));
    }
}

/// a decode level the compiler can't know
fn decode_level() -> DecodeLevel {
    core::hint::black_box(DecodeLevel::nothing())
}

/// a handler that reads the input (a register from each two bytes), fails past its end, and
/// accepts a write to any address it can read
struct InputHandler {
    values: Vec<u8>,
}

impl InputHandler {
    fn bit(&self, address: u16) -> Result<bool, ExceptionCode> {
        let value = self.values.get(usize::from(address)).map(|x| x & 1 == 1);
        value.ok_or(ExceptionCode::IllegalDataAddress)
    }

    fn register(&self, address: u16) -> Result<u16, ExceptionCode> {
        let (pairs, _) = self.values.as_chunks::<2>();
        let value = pairs
            .get(usize::from(address))
            .map(|x| u16::from_be_bytes(*x));
        value.ok_or(ExceptionCode::IllegalDataAddress)
    }
}

impl RequestHandler for InputHandler {
    fn read_coil(&self, address: u16) -> Result<bool, ExceptionCode> {
        self.bit(address)
    }

    fn read_discrete_input(&self, address: u16) -> Result<bool, ExceptionCode> {
        self.bit(address)
    }

    fn read_holding_register(&self, address: u16) -> Result<u16, ExceptionCode> {
        self.register(address)
    }

    fn read_input_register(&self, address: u16) -> Result<u16, ExceptionCode> {
        self.register(address)
    }

    fn write_single_coil(&mut self, value: Indexed<bool>) -> Result<(), ExceptionCode> {
        self.bit(value.index).map(drop)
    }

    fn write_single_register(&mut self, value: Indexed<u16>) -> Result<(), ExceptionCode> {
        self.register(value.index).map(drop)
    }

    fn write_multiple_coils(&mut self, values: WriteCoils) -> Result<(), ExceptionCode> {
        for value in values.iterator {
            self.bit(value.index)?;
        }
        Ok(())
    }

    fn write_multiple_registers(&mut self, values: WriteRegisters) -> Result<(), ExceptionCode> {
        for value in values.iterator {
            self.register(value.index)?;
        }
        Ok(())
    }
}

/// the sinks of a client's requests, which take every value of a result
enum InputSinks {}

impl Completions for InputSinks {
    type Sink<T: 'static> = InputSink;
    type Bits = ValuesSink;
    type Registers = ValuesSink;
}

/// takes a write's result
struct InputSink;

impl<T> Complete<Result<T, RequestError>> for InputSink {
    fn complete(self, result: Result<T, RequestError>) {
        core::hint::black_box(&result);
    }
}

/// takes a read's result, and each value in it
struct ValuesSink;

impl<T, I: Iterator<Item = Indexed<T>>> Complete<Result<I, RequestError>> for ValuesSink {
    fn complete(self, result: Result<I, RequestError>) {
        match result {
            Ok(values) => {
                for value in values {
                    core::hint::black_box(value);
                }
            }
            Err(err) => {
                core::hint::black_box(err);
            }
        }
    }
}

/// the request a client sends for `function`, with a range or values from the input
fn client_request(
    unit: UnitId,
    function: FunctionCode,
    start: u16,
    count: u16,
    values: &[u8],
) -> Option<client::Request<InputSinks>> {
    let range = AddressRange::try_new(start, count).ok();
    let timeout = Period::from_secs(1);
    let request = match function {
        FunctionCode::ReadCoils => {
            let range = ReadBitsRange::new(range?).ok()?;
            client::Request::read_coils(unit, timeout, range, ValuesSink)
        }
        FunctionCode::ReadDiscreteInputs => {
            let range = ReadBitsRange::new(range?).ok()?;
            client::Request::read_discrete_inputs(unit, timeout, range, ValuesSink)
        }
        FunctionCode::ReadHoldingRegisters => {
            let range = ReadRegistersRange::new(range?).ok()?;
            client::Request::read_holding_registers(unit, timeout, range, ValuesSink)
        }
        FunctionCode::ReadInputRegisters => {
            let range = ReadRegistersRange::new(range?).ok()?;
            client::Request::read_input_registers(unit, timeout, range, ValuesSink)
        }
        FunctionCode::WriteSingleCoil => {
            let coil = Indexed::new(start, count != 0);
            client::Request::write_single_coil(unit, timeout, coil, InputSink)
        }
        FunctionCode::WriteSingleRegister => {
            let register = Indexed::new(start, count);
            client::Request::write_single_register(unit, timeout, register, InputSink)
        }
        FunctionCode::WriteMultipleCoils => {
            let coils = values.iter().map(|x| x & 1 == 1).collect();
            let write = LimitedWrite::coils(WriteMultiple::try_new(start, coils).ok()?).ok()?;
            client::Request::write_multiple_coils(unit, timeout, write, InputSink)
        }
        FunctionCode::WriteMultipleRegisters => {
            let (pairs, _) = values.as_chunks::<2>();
            let registers = pairs.iter().map(|x| u16::from_be_bytes(*x)).collect();
            let write =
                LimitedWrite::registers(WriteMultiple::try_new(start, registers).ok()?).ok()?;
            client::Request::write_multiple_registers(unit, timeout, write, InputSink)
        }
    };
    Some(request)
}

/// the reply a server sends to a request for `function`: values from getters that read the input
/// (a register from each two bytes) and fail past its end, or the echo of a write
fn reply(
    unit_id: UnitId,
    tx_id: TxId,
    function: FunctionCode,
    start: u16,
    count: u16,
    values: &[u8],
    len: usize,
) {
    let bit = |address: u16| {
        let value = values.get(usize::from(address)).map(|x| x & 1 == 1);
        value.ok_or(ExceptionCode::IllegalDataAddress)
    };
    let (pairs, _) = values.as_chunks::<2>();
    let register = |address: u16| {
        let value = pairs
            .get(usize::from(address))
            .map(|x| u16::from_be_bytes(*x));
        value.ok_or(ExceptionCode::IllegalDataAddress)
    };
    let field = FunctionField::Valid(function);
    let range = AddressRange::try_new(start, count);
    match function {
        FunctionCode::ReadCoils | FunctionCode::ReadDiscreteInputs => {
            if let Ok(range) = range.and_then(ReadBitsRange::new) {
                written(unit_id, tx_id, field, &BitWriter::new(range, bit), len);
            }
        }
        FunctionCode::ReadHoldingRegisters | FunctionCode::ReadInputRegisters => {
            if let Ok(range) = range.and_then(ReadRegistersRange::new) {
                written(
                    unit_id,
                    tx_id,
                    field,
                    &RegisterWriter::new(range, register),
                    len,
                );
            }
        }
        FunctionCode::WriteSingleCoil => {
            written(unit_id, tx_id, field, &Indexed::new(start, count != 0), len)
        }
        FunctionCode::WriteSingleRegister => {
            written(unit_id, tx_id, field, &Indexed::new(start, count), len)
        }
        FunctionCode::WriteMultipleCoils | FunctionCode::WriteMultipleRegisters => {
            if let Ok(range) = range {
                written(unit_id, tx_id, field, &range, len);
            }
        }
    }
}

#[test]
fn writers_with_unknown_input() {
    let data = core::hint::black_box(input());
    let [len_0, len_1, unit, tx_0, tx_1, function, exception, start_0, start_1, count_0, count_1, values @ ..] =
        data.as_slice()
    else {
        return;
    };
    let len = usize::from(u16::from_be_bytes([*len_0, *len_1]));
    let unit_id = UnitId::new(*unit);
    let tx_id = TxId::new(u16::from_be_bytes([*tx_0, *tx_1]));
    let start = u16::from_be_bytes([*start_0, *start_1]);
    let count = u16::from_be_bytes([*count_0, *count_1]);

    match FunctionCode::get(*function) {
        Some(function) => {
            if let Some(request) = client_request(unit_id, function, start, count, values) {
                let details = &request.details;
                let field = FunctionField::Valid(details.function());
                written(unit_id, tx_id, field, details, len);
            }
            reply(unit_id, tx_id, function, start, count, values, len);
            let field = FunctionField::Exception(function);
            written(unit_id, tx_id, field, &ExceptionCode::from(*exception), len);
        }
        None => {
            let field = FunctionField::UnknownFunction(*function);
            written(unit_id, tx_id, field, &ExceptionCode::IllegalFunction, len);
        }
    }
}

/// the one unit a session serves, whose authorizer allows or denies its requests as the input says
struct InputUnit {
    id: UnitId,
    handler: InputHandler,
    authorization: Authorization,
}

impl Units for InputUnit {
    type Handler = InputHandler;

    fn unit(&mut self, id: UnitId) -> Option<impl Unit<Handler = InputHandler> + '_> {
        (id == self.id).then_some(self)
    }

    fn with_each<F: FnMut(&mut InputHandler)>(&mut self, mut f: F) {
        f(&mut self.handler)
    }
}

impl Unit for &mut InputUnit {
    type Handler = InputHandler;

    fn authorize(&self, request: RequestKind) -> Authorization {
        core::hint::black_box(request);
        self.authorization
    }

    fn with_handler<R, F: FnOnce(&mut InputHandler) -> R>(self, f: F) -> R {
        f(&mut self.handler)
    }
}

/// a read of as much of `chunk` as the session has space for, which completes at `now`
fn read_chunk<C: Core>(mut read: Read<'_, C>, chunk: &[u8], now: MonotonicTime) {
    let mut count: usize = 0;
    for (to, from) in read.space().iter_mut().zip(chunk) {
        *to = *from;
        count = count.saturating_add(1);
    }
    read.received(count, now);
}

/// a session for each transport, which log at `level`
#[no_panic::no_panic]
fn servers(baud_rate: u32, level: DecodeLevel) -> [Server; 2] {
    let mut servers = [Server::tcp(), Server::rtu(baud_rate)];
    for server in &mut servers {
        server.set_decode_level(level);
    }
    servers
}

/// one step of a server's I/O loop: a poll at `polled`, then what it asks for, done at `done`
#[no_panic::no_panic]
fn session_step(
    server: &mut Server,
    units: &mut InputUnit,
    chunk: &[u8],
    polled: MonotonicTime,
    done: MonotonicTime,
) {
    match server.poll(polled) {
        Action::Transmit { tx } => {
            core::hint::black_box(tx.chunk());
            tx.written(done);
        }
        Action::Input { input } => {
            core::hint::black_box(input.handle(units).is_ok());
        }
        Action::Wait {
            wait: Wait::Read { read, deadline },
        } => {
            core::hint::black_box(deadline);
            read_chunk(read, chunk, done);
        }
        Action::Wait {
            wait: Wait::Until { deadline },
        } => {
            core::hint::black_box(deadline);
        }
        Action::Close { fault } => {
            core::hint::black_box(&fault);
        }
    }
}

/// a session that reads input-sized chunks of the input, at times from the input
fn session(mut server: Server, mut units: InputUnit, mut data: &[u8]) {
    use core::hint::black_box;

    while let [polled, done, length, rest @ ..] = data {
        let (chunk, next) = rest
            .split_at_checked(usize::from(*length))
            .unwrap_or((rest, &[]));
        let time = |ms: u8| MonotonicTime::from_elapsed(Duration::from_millis(u64::from(ms)));
        // the step is checked for any arguments, not only for the short reads and times made here
        session_step(
            black_box(&mut server),
            black_box(&mut units),
            black_box(chunk),
            black_box(time(*polled)),
            black_box(time(*done)),
        );
        data = next;
    }
}

#[test]
fn server_session_with_unknown_input() {
    let data = core::hint::black_box(input());
    let [b0, b1, b2, b3, unit, allow, values @ ..] = data.as_slice() else {
        return;
    };
    let baud_rate = u32::from_be_bytes([*b0, *b1, *b2, *b3]);
    for server in servers(baud_rate, decode_level()) {
        let units = InputUnit {
            id: UnitId::new(*unit),
            handler: InputHandler {
                values: values.to_vec(),
            },
            authorization: match allow {
                0 => Authorization::Deny,
                _ => Authorization::Allow,
            },
        };
        session(server, units, values);
    }
}

/// a session for each transport, which log at `level`
#[no_panic::no_panic]
fn clients(
    baud_rate: u32,
    opened: MonotonicTime,
    max_timeouts: Option<NonZeroUsize>,
    level: DecodeLevel,
) -> [Client<InputSinks>; 2] {
    let mut clients = [Client::tcp(max_timeouts), Client::rtu(baud_rate, opened)];
    for client in &mut clients {
        client.set_decode_level(level);
    }
    clients
}

/// one step of a client's I/O loop: a poll at `polled`, then what it asks for, done at `done`
#[no_panic::no_panic]
fn client_step(
    client: &mut Client<InputSinks>,
    chunk: &[u8],
    polled: MonotonicTime,
    done: MonotonicTime,
) {
    match client.poll(polled) {
        client::Action::Transmit { tx } => {
            core::hint::black_box(tx.chunk());
            tx.written(done);
        }
        client::Action::Wait {
            wait: Wait::Read { read, deadline },
        } => {
            core::hint::black_box((deadline, read.has_room()));
            read_chunk(read, chunk, done);
        }
        client::Action::Wait {
            wait: Wait::Until { deadline },
        } => {
            core::hint::black_box(deadline);
        }
        client::Action::Close { fault } => {
            core::hint::black_box(&fault);
        }
    }
}

/// a request the client takes, or gives back to fail
#[no_panic::no_panic]
fn client_send(client: &mut Client<InputSinks>, request: client::Request<InputSinks>) {
    if let Err(request) = client.send(request) {
        request.fail(EndReason::Disconnected);
    }
}

/// the end of a session, for any reason
#[no_panic::no_panic]
fn client_end(client: Client<InputSinks>, reason: EndReason) {
    client.end(reason);
}

/// a session that is given requests made from the input and reads chunks of it, at times from it
fn client_session(mut client: Client<InputSinks>, mut data: &[u8]) {
    use core::hint::black_box;

    while let [polled, done, unit, function, start, count, length, rest @ ..] = data {
        let (chunk, next) = rest
            .split_at_checked(usize::from(*length))
            .unwrap_or((rest, &[]));
        let time = |ms: u8| MonotonicTime::from_elapsed(Duration::from_millis(u64::from(ms)));
        let request = FunctionCode::get(*function).and_then(|function| {
            client_request(
                UnitId::new(*unit),
                function,
                (*start).into(),
                (*count).into(),
                chunk,
            )
        });
        if let Some(request) = request {
            client_send(black_box(&mut client), black_box(request));
        }
        client_step(
            black_box(&mut client),
            black_box(chunk),
            black_box(time(*polled)),
            black_box(time(*done)),
        );
        data = next;
    }
    client_end(black_box(client), black_box(EndReason::Shutdown));
}

#[test]
fn client_session_with_unknown_input() {
    let data = core::hint::black_box(input());
    let [b0, b1, b2, b3, opened, max_timeouts, steps @ ..] = data.as_slice() else {
        return;
    };
    let baud_rate = u32::from_be_bytes([*b0, *b1, *b2, *b3]);
    let opened = MonotonicTime::from_elapsed(Duration::from_millis(u64::from(*opened)));
    let max_timeouts = NonZeroUsize::new(usize::from(*max_timeouts));
    for client in clients(baud_rate, opened, max_timeouts, decode_level()) {
        client_session(client, steps);
    }
}
