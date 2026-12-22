// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! A Modbus TCP server on a blocking socket, with only the standard library: the whole integration
//! of rodbus-core with your own I/O, in one loop that polls a session and does the one thing each
//! poll returns.
//!
//! It listens on 127.0.0.1:5020 and serves unit 1, which has ten coils and ten holding registers
//! that a client can read and write. It serves one client at a time, and disconnects one that sends
//! nothing for a minute so that it can't keep the others out.
//!
//! ```text
//! cargo run -p rodbus-core --example blocking_server
//! ```

#![expect(
    unused_crate_dependencies,
    reason = "an example gets every dependency of its package"
)]

use std::io::{self, ErrorKind, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use rodbus_core::app::{ExceptionCode, Indexed, UnitId};
use rodbus_core::driver::{MonotonicTime, Read, Wait};
use rodbus_core::server::{
    Action, Authorization, RequestHandler, RequestKind, Server, Unit, Units, WriteCoils,
    WriteRegisters,
};

/// Where the server listens
const ADDRESS: &str = "127.0.0.1:5020";

/// How long a client may send nothing before it's disconnected
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);

/// How long the socket may take none of a reply's bytes
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

fn main() -> io::Result<()> {
    // the device outlives its connections, so what one client writes the next can read
    let mut device = Device::default();
    let listener = TcpListener::bind(ADDRESS)?;
    println!("listening on {ADDRESS}");
    loop {
        let (mut stream, peer) = listener.accept()?;
        stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
        println!("{peer} connected");
        let reason = run_session(&mut device, &mut stream);
        println!("session ended: {reason}");
    }
}

/// Run a session that serves `device` on `stream` until the client disconnects or an error ends it,
/// and return why it ended
///
/// This is the whole I/O loop. The session decides the order of everything it reads, handles and
/// sends, so the loop keeps nothing between two steps.
fn run_session(device: &mut Device, stream: &mut TcpStream) -> io::Error {
    let clock = Clock::new();
    // a session lasts as long as its connection
    let mut server = Server::tcp();
    loop {
        if let Err(reason) = step(&mut server, device, stream, &clock) {
            return reason;
        }
    }
}

/// Poll `server` and do the one thing the poll returns. Fails with the reason the session ends
fn step(
    server: &mut Server,
    device: &mut Device,
    stream: &mut TcpStream,
    clock: &Clock,
) -> io::Result<()> {
    match server.poll(clock.now()) {
        // a write that fails or times out may have sent part of the reply, so it ends the session
        Action::Transmit { tx, .. } => {
            stream.write_all(tx.chunk())?;
            tx.written(clock.now());
        }
        // a request: this calls the device below, and the next poll offers the reply
        Action::Input { input, .. } => input.handle(device).map_err(io::Error::other)?,
        Action::Wait {
            wait: Wait::Read { read, deadline, .. },
            ..
        } => read_until(stream, read, deadline, clock)?,
        // the quiet time a serial line needs before a reply, which TCP doesn't
        Action::Wait {
            wait: Wait::Until { deadline, .. },
            ..
        } => thread::sleep(clock.until(deadline)),
        // what the client sent isn't Modbus
        Action::Close { fault, .. } => return Err(io::Error::new(ErrorKind::InvalidData, fault)),
    }
    Ok(())
}

/// Read into the space `read` lends, waiting no later than `deadline`, and tell the server what was
/// read. Fails if the client disconnects, or sends nothing for [`IDLE_TIMEOUT`]
fn read_until(
    stream: &mut TcpStream,
    mut read: Read<'_, Server>,
    deadline: Option<MonotonicTime>,
    clock: &Clock,
) -> io::Result<()> {
    // over TCP a server session has no deadline of its own, so the idle timeout is the one that
    // counts
    let timeout = deadline.map_or(IDLE_TIMEOUT, |deadline| {
        clock.until(deadline).min(IDLE_TIMEOUT)
    });
    // the socket refuses a timeout of zero, and there is nothing to wait for
    if timeout.is_zero() {
        return Ok(());
    }
    stream.set_read_timeout(Some(timeout))?;
    match stream.read(read.space()) {
        Ok(0) => Err(io::Error::new(
            ErrorKind::UnexpectedEof,
            "the client disconnected",
        )),
        Ok(count) => {
            read.received(count, clock.now());
            Ok(())
        }
        Err(err) if err.kind() == ErrorKind::Interrupted => Ok(()),
        Err(err) if is_timeout(err.kind()) && timeout == IDLE_TIMEOUT => Err(io::Error::new(
            ErrorKind::TimedOut,
            "the client sent nothing for too long",
        )),
        // the deadline passed: dropping the read loses nothing, and the next poll acts on it
        Err(err) if is_timeout(err.kind()) => Ok(()),
        Err(err) => Err(err),
    }
}

/// Whether a read failed only because its timeout passed, which platforms report in two ways
fn is_timeout(kind: ErrorKind) -> bool {
    matches!(kind, ErrorKind::WouldBlock | ErrorKind::TimedOut)
}

/// The unit the server serves: its coils and holding registers, numbered from 0
#[derive(Default)]
struct Device {
    coils: [bool; 10],
    registers: [u16; 10],
}

/// What a client can read and write. The server answers any other request with an exception
impl RequestHandler for Device {
    fn read_coil(&self, address: u16) -> Result<bool, ExceptionCode> {
        let coil = self.coils.get(usize::from(address));
        coil.copied().ok_or(ExceptionCode::IllegalDataAddress)
    }

    fn read_holding_register(&self, address: u16) -> Result<u16, ExceptionCode> {
        let register = self.registers.get(usize::from(address));
        register.copied().ok_or(ExceptionCode::IllegalDataAddress)
    }

    fn write_single_coil(&mut self, value: Indexed<bool>) -> Result<(), ExceptionCode> {
        let coil = self.coils.get_mut(usize::from(value.index));
        *coil.ok_or(ExceptionCode::IllegalDataAddress)? = value.value;
        println!("coil {} = {}", value.index, value.value);
        Ok(())
    }

    fn write_single_register(&mut self, value: Indexed<u16>) -> Result<(), ExceptionCode> {
        let register = self.registers.get_mut(usize::from(value.index));
        *register.ok_or(ExceptionCode::IllegalDataAddress)? = value.value;
        println!("register {} = {}", value.index, value.value);
        Ok(())
    }

    // looks the whole range up first, so a write that is refused changes nothing
    fn write_multiple_coils(&mut self, values: WriteCoils<'_>) -> Result<(), ExceptionCode> {
        let coils = self.coils.get_mut(values.range.to_std_range());
        let coils = coils.ok_or(ExceptionCode::IllegalDataAddress)?;
        for (coil, value) in coils.iter_mut().zip(values.iterator) {
            *coil = value.value;
            println!("coil {} = {}", value.index, value.value);
        }
        Ok(())
    }

    fn write_multiple_registers(
        &mut self,
        values: WriteRegisters<'_>,
    ) -> Result<(), ExceptionCode> {
        let registers = self.registers.get_mut(values.range.to_std_range());
        let registers = registers.ok_or(ExceptionCode::IllegalDataAddress)?;
        for (register, value) in registers.iter_mut().zip(values.iterator) {
            *register = value.value;
            println!("register {} = {}", value.index, value.value);
        }
        Ok(())
    }
}

/// The units this server serves: only unit 1. A request to any other gets no answer
impl Units for Device {
    type Handler = Self;

    fn unit(&mut self, id: UnitId) -> Option<impl Unit<Handler = Self> + '_> {
        (id == UnitId::new(1)).then_some(self)
    }

    fn with_each<F: FnMut(&mut Self)>(&mut self, mut f: F) {
        f(self);
    }
}

/// Unit 1, for one request. A server that shares its device between threads locks it in
/// `with_handler`
impl Unit for &mut Device {
    type Handler = Device;

    fn authorize(&self, _request: RequestKind) -> Authorization {
        Authorization::Allow
    }

    fn with_handler<R, F: FnOnce(&mut Device) -> R>(self, f: F) -> R {
        f(self)
    }
}

/// The time the session runs on: the time since the clock started
struct Clock {
    start: Instant,
}

impl Clock {
    fn new() -> Self {
        Self {
            start: Instant::now(),
        }
    }

    fn now(&self) -> MonotonicTime {
        MonotonicTime::from_elapsed(self.start.elapsed())
    }

    /// How long it is until `deadline`: zero once it passed
    fn until(&self, deadline: MonotonicTime) -> Duration {
        deadline.elapsed().saturating_sub(self.start.elapsed())
    }
}
