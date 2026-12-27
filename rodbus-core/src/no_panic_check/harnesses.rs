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
//!   request, parses it and completes the request with its values, an exception or a timeout.
//!   A request can be a run of a read set, whose sink takes each value of
//!   each response, then keeps them in a `ReadSetValues`
//! - every lookup in the values of a read set
//! - adding values to a write of several, and building it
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

use core::hint::black_box;
use core::num::NonZeroUsize;

use scursor::WriteCursor;

use crate::app::error::RequestError;
use crate::app::exception::ExceptionCode;
use crate::app::function::FunctionCode;
use crate::app::period::Period;
use crate::app::traits::Serialize;
use crate::app::types::{
    AddressRange, Bits, Indexed, ReadBitsRange, ReadRegistersRange, Registers, UnitId,
};
use crate::client::requests::write_multiple::{
    WriteCoils, WriteCoilsBuilder, WriteRegisters, WriteRegistersBuilder,
};
use crate::client::{
    self, Client, Complete, Completions, ReadSet, ReadSetResponse, ReadSetSink, ReadSetValues,
    TcpSessionOptions,
};
use crate::decode::DecodeLevel;
use crate::driver::{Core, EndReason, MonotonicTime, Read, Wait};
use crate::frame::constants::MAX_FRAME_LENGTH;
use crate::frame::{FrameHeader, FunctionField, TxId, format};
use crate::server::response::ReadReply;
use crate::server::{Action, Authorization, RequestHandler, RequestKind, Server, Unit, Units};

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
        Ok(pdu) => {
            black_box(pdu);
            cursor.position()
        }
        Err(_) => 0,
    }
}

/// a body framed for each transport
fn written<T: Serialize>(
    unit_id: UnitId,
    tx_id: TxId,
    function: FunctionField,
    body: &T,
    len: usize,
) {
    for header in [
        FrameHeader::Tcp { unit_id, tx_id },
        FrameHeader::Rtu(unit_id),
    ] {
        black_box(framed(header, function, body, len));
    }
}

/// a decode level the compiler can't know
fn decode_level() -> DecodeLevel {
    black_box(DecodeLevel::nothing())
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

    fn write_multiple_coils(&mut self, values: Bits) -> Result<(), ExceptionCode> {
        for value in values {
            self.bit(value.index)?;
        }
        Ok(())
    }

    fn write_multiple_registers(&mut self, values: Registers) -> Result<(), ExceptionCode> {
        for value in values {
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
    type ReadSet = RunSink;
}

/// takes the result of a write
struct InputSink;

impl<T> Complete<Result<T, RequestError>> for InputSink {
    fn complete(self, result: Result<T, RequestError>) {
        black_box(&result);
    }
}

/// takes each value of the responses of a run of a read set, and keeps them all. It may be
/// abandoned
struct RunSink(ReadSetValues);

impl ReadSetSink for RunSink {
    fn response(&mut self, response: ReadSetResponse<'_>) {
        for value in response.iter() {
            black_box(value);
        }
        self.0.update(response);
    }

    fn is_abandoned(&self) -> bool {
        black_box(false)
    }
}

impl Complete<Result<(), RequestError>> for RunSink {
    fn complete(self, result: Result<(), RequestError>) {
        black_box(&result);
        black_box(&self.0);
    }
}

/// takes a read's result, and each value in it
struct ValuesSink;

impl<I: IntoIterator> Complete<Result<I, RequestError>> for ValuesSink {
    fn complete(self, result: Result<I, RequestError>) {
        match result {
            Ok(values) => {
                let values = values.into_iter();
                // `collect` asks for it
                black_box(values.size_hint());
                for value in values {
                    black_box(value);
                }
            }
            Err(err) => {
                black_box(err);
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
            let coils = values.iter().map(|x| x & 1 == 1);
            let write = WriteCoils::try_new(start, coils).ok()?;
            client::Request::write_multiple_coils(unit, timeout, write, InputSink)
        }
        FunctionCode::WriteMultipleRegisters => {
            let (pairs, _) = values.as_chunks::<2>();
            let registers = pairs.iter().map(|x| u16::from_be_bytes(*x));
            let write = WriteRegisters::try_new(start, registers).ok()?;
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
                written(unit_id, tx_id, field, &ReadReply::new(range, bit), len);
            }
        }
        FunctionCode::ReadHoldingRegisters | FunctionCode::ReadInputRegisters => {
            if let Ok(range) = range.and_then(ReadRegistersRange::new) {
                written(unit_id, tx_id, field, &ReadReply::new(range, register), len);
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
    let data = black_box(input());
    let [
        len_0,
        len_1,
        unit,
        tx_0,
        tx_1,
        function,
        exception,
        start_0,
        start_1,
        count_0,
        count_1,
        values @ ..,
    ] = data.as_slice()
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
        black_box(request);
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
            black_box(tx.chunk());
            tx.written(done);
        }
        Action::Input { input } => {
            input.handle(units);
        }
        Action::Wait {
            wait: Wait::Read { read, deadline },
        } => {
            black_box(deadline);
            read_chunk(read, chunk, done);
        }
        Action::Wait {
            wait: Wait::Until { deadline },
        } => {
            black_box(deadline);
        }
        Action::Close { fault } => {
            black_box(&fault);
        }
    }
}

#[test]
fn server_session_with_unknown_input() {
    // each call is checked for any arguments of these types, since `black_box` hides these ones
    for mut server in servers(black_box(9600), decode_level()) {
        let mut units = InputUnit {
            id: UnitId::new(1),
            handler: InputHandler { values: Vec::new() },
            authorization: Authorization::Allow,
        };
        session_step(
            black_box(&mut server),
            black_box(&mut units),
            black_box(&[]),
            black_box(MonotonicTime::default()),
            black_box(MonotonicTime::default()),
        );
    }
}

/// a session for each transport, which log at `level`
#[no_panic::no_panic]
fn clients(
    baud_rate: u32,
    opened: MonotonicTime,
    max_timeouts: Option<NonZeroUsize>,
    max_in_flight: NonZeroUsize,
    level: DecodeLevel,
) -> [Client<InputSinks>; 2] {
    let mut clients = [
        Client::tcp(TcpSessionOptions {
            max_response_timeouts: max_timeouts,
            max_in_flight,
        }),
        Client::rtu(baud_rate, opened),
    ];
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
            black_box(tx.chunk());
            tx.written(done);
        }
        client::Action::Wait {
            wait: Wait::Read { read, deadline },
        } => {
            black_box((deadline, read.has_room()));
            read_chunk(read, chunk, done);
        }
        client::Action::Wait {
            wait: Wait::Until { deadline },
        } => {
            black_box(deadline);
        }
        client::Action::Close { fault } => {
            black_box(&fault);
        }
    }
}

/// a request the client takes, or gives back to fail for `reason`
#[no_panic::no_panic]
fn client_send(
    client: &mut Client<InputSinks>,
    request: client::Request<InputSinks>,
    reason: EndReason,
) {
    if let Err(request) = client.send(request) {
        request.fail(reason);
    }
}

/// the end of a session, for any reason
#[no_panic::no_panic]
fn client_end(client: Client<InputSinks>, reason: EndReason) {
    client.end(reason);
}

/// every lookup of the values of a run of a set, at `address`
#[no_panic::no_panic]
fn read_set_lookups(values: &ReadSetValues, address: u16) {
    black_box(values.coil(address));
    black_box(values.discrete_input(address));
    black_box(values.holding_register(address));
    black_box(values.input_register(address));
    black_box(values.holding_registers::<2>(address));
    black_box(values.input_registers::<125>(address));
}

/// one more value for a write of several coils and one of several registers, which are then built
#[no_panic::no_panic]
fn write_values(
    mut coils: WriteCoilsBuilder,
    mut registers: WriteRegistersBuilder,
    coil: bool,
    register: u16,
) {
    black_box(coils.push(coil).is_ok());
    black_box(registers.push(register).is_ok());
    // a push can't fail an empty write, so without this the optimizer knows that they aren't empty
    black_box(black_box(coils).build().is_ok());
    black_box(black_box(registers).build().is_ok());
}

#[test]
fn client_session_with_unknown_input() {
    // each call is checked for any arguments of these types, since `black_box` hides these ones
    let clients = clients(
        black_box(9600),
        black_box(MonotonicTime::default()),
        black_box(None),
        black_box(NonZeroUsize::MIN),
        decode_level(),
    );
    let coil = Indexed::new(0, true);
    for mut client in clients {
        let request = client::Request::write_single_coil(
            UnitId::new(1),
            Period::from_secs(1),
            coil,
            InputSink,
        );
        client_send(
            black_box(&mut client),
            black_box(request),
            black_box(EndReason::Shutdown),
        );
        client_step(
            black_box(&mut client),
            black_box(&[]),
            black_box(MonotonicTime::default()),
            black_box(MonotonicTime::default()),
        );
        client_end(black_box(client), black_box(EndReason::Shutdown));
    }
    // the values of a set are checked for any set and any values, as a run is, since the request
    // above stands for any request
    let set = ReadSet::builder().coils(0, 1).and_then(|x| x.build());
    if let Ok(set) = black_box(set) {
        let values = black_box(ReadSetValues::new(&set));
        read_set_lookups(black_box(&values), black_box(0));
    }
    // and so is adding to a write with any values in it already
    write_values(
        black_box(WriteCoils::builder(0)),
        black_box(WriteRegisters::builder(0)),
        black_box(true),
        black_box(0),
    );
}
