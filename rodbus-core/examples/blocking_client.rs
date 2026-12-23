// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! A Modbus TCP client on a blocking socket, with only the standard library: the whole integration
//! of rodbus-core with your own I/O, in one loop that polls a session and does the one thing each
//! poll returns.
//!
//! It connects to 127.0.0.1:5020, makes a few requests, one after the other, and prints the result
//! of each. The last two fail on purpose: one reads a register the server doesn't have, and one
//! asks a unit that doesn't answer. Start `blocking_server` for it to talk to, then the client:
//!
//! ```text
//! cargo run -p rodbus-core --example blocking_server
//! cargo run -p rodbus-core --features std --example blocking_client
//! ```

#![expect(
    unused_crate_dependencies,
    reason = "an example gets every dependency of its package"
)]

use std::fmt::Display;
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::net::TcpStream;
use std::num::NonZeroUsize;
use std::thread;
use std::time::{Duration, Instant};
use std::vec;

use rodbus_core::app::{
    AddressRange, BitIterator, Indexed, InvalidRequest, Period, ReadBitsRange, ReadRegistersRange,
    RegisterIterator, RequestError, UnitId,
};
use rodbus_core::client::{
    Action, Client, Complete, Completions, LimitedWrite, Request, WriteMultiple,
};
use rodbus_core::driver::{EndReason, MonotonicTime, Read, Wait};

/// Where the server listens
const SERVER: &str = "127.0.0.1:5020";

/// How long the server has to answer a request, from when it was sent
const RESPONSE_TIMEOUT: Period = Period::from_secs(1);

/// How long the socket may take none of a request's bytes
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// How many requests in a row may time out before the session ends
const MAX_TIMEOUTS: Option<NonZeroUsize> = NonZeroUsize::new(3);

fn main() -> io::Result<()> {
    let mut stream = TcpStream::connect(SERVER)?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    println!("connected to {SERVER}");

    let mut requests = requests().map_err(io::Error::other)?;

    // a session lasts as long as its connection: a program that connects again makes a new one
    let mut client = Client::tcp(MAX_TIMEOUTS);
    let reason = run_session(&mut client, &mut stream, &mut requests);
    println!("session ended: {reason}");

    // every request gets a result: ending the session fails the one still waiting for its answer,
    // and the ones never sent fail here
    client.end(reason);
    for request in requests {
        request.fail(reason);
    }
    Ok(())
}

/// The requests to make, each with the sink that prints its result
fn requests() -> Result<vec::IntoIter<Request<Printed>>, InvalidRequest> {
    let unit = UnitId::new(1);
    let unknown_unit = UnitId::new(2);
    let registers = LimitedWrite::registers(WriteMultiple::try_new(0, vec![10, 20, 30])?)?;
    let first_registers = ReadRegistersRange::new(AddressRange::try_new(0, 4)?)?;
    let unknown_register = ReadRegistersRange::new(AddressRange::try_new(100, 1)?)?;
    let first_coils = ReadBitsRange::new(AddressRange::try_new(0, 4)?)?;

    let requests = vec![
        Request::write_multiple_registers(
            unit,
            RESPONSE_TIMEOUT,
            registers,
            Written("write registers 0 to 2"),
        ),
        Request::read_holding_registers(
            unit,
            RESPONSE_TIMEOUT,
            first_registers,
            Values("read registers 0 to 3"),
        ),
        Request::write_single_coil(
            unit,
            RESPONSE_TIMEOUT,
            Indexed::new(1, true),
            Written("write coil 1"),
        ),
        Request::read_coils(
            unit,
            RESPONSE_TIMEOUT,
            first_coils,
            Values("read coils 0 to 3"),
        ),
        Request::read_holding_registers(
            unit,
            RESPONSE_TIMEOUT,
            unknown_register,
            Values("read register 100"),
        ),
        Request::read_holding_registers(
            unknown_unit,
            RESPONSE_TIMEOUT,
            first_registers,
            Values("read from unit 2"),
        ),
    ];
    Ok(requests.into_iter())
}

/// Run a session of `client` on `stream` until `requests` are done or an error ends it, and return
/// why it ended
///
/// This is the whole I/O loop. The session decides the order of everything it sends, reads and
/// times out, so the loop keeps nothing between two steps.
fn run_session(
    client: &mut Client<Printed>,
    stream: &mut TcpStream,
    requests: &mut vec::IntoIter<Request<Printed>>,
) -> EndReason {
    let clock = Clock::new();
    loop {
        if let Err(reason) = step(client, stream, requests, &clock) {
            return reason;
        }
    }
}

/// Poll `client` and do the one thing the poll returns. Fails with the reason the session ends
fn step(
    client: &mut Client<Printed>,
    stream: &mut TcpStream,
    requests: &mut vec::IntoIter<Request<Printed>>,
    clock: &Clock,
) -> Result<(), EndReason> {
    match client.poll(clock.now()) {
        // a write that fails or times out may have sent part of the request, so it ends the session
        Action::Transmit { tx, .. } => {
            stream.write_all(tx.chunk()).map_err(io_fault)?;
            tx.written(clock.now());
        }
        // no request is waiting for its answer, so make the next one. A program that has none to
        // make yet waits for one here, and reads meanwhile to see the server close the connection
        Action::Wait {
            wait: Wait::Read { read, .. },
            ..
        } if read.has_room() => {
            let request = requests.next().ok_or(EndReason::Shutdown)?;
            // it comes back only without room for it
            if let Err(refused) = client.send(request) {
                refused.fail(EndReason::Disconnected);
            }
        }
        Action::Wait {
            wait: Wait::Read { read, deadline, .. },
            ..
        } => read_until(stream, read, deadline, clock)?,
        // the quiet time a serial line needs before a request, which TCP doesn't
        Action::Wait {
            wait: Wait::Until { deadline, .. },
            ..
        } => thread::sleep(clock.until(deadline)),
        Action::Close { fault, .. } => return Err(EndReason::Fault(fault)),
    }
    Ok(())
}

/// Read into the space `read` lends, waiting no later than `deadline`, and tell the client what was
/// read
///
/// If the deadline comes first, nothing was read, and the next poll fails the request that timed
/// out.
fn read_until(
    stream: &mut TcpStream,
    mut read: Read<'_, Client<Printed>>,
    deadline: Option<MonotonicTime>,
    clock: &Clock,
) -> Result<(), EndReason> {
    let timeout = deadline.map(|deadline| clock.until(deadline));
    // the socket refuses a timeout of zero, and there is nothing to wait for
    if timeout == Some(Duration::ZERO) {
        return Ok(());
    }
    stream.set_read_timeout(timeout).map_err(io_fault)?;
    match stream.read(read.space()) {
        Ok(0) => Err(EndReason::Disconnected),
        Ok(count) => {
            read.received(count, clock.now());
            Ok(())
        }
        Err(err) if is_retry(err.kind()) => Ok(()),
        Err(err) => Err(io_fault(err)),
    }
}

/// Whether a read failed only because its timeout passed or a signal interrupted it, which leaves
/// the connection as it was
///
/// Windows reports a timeout as `TimedOut` instead. It leaves the socket in a state that can lose
/// data, so there a response that comes too late ends the session. A program that has to go on
/// needs another way to wait there, such as a thread that reads.
fn is_retry(kind: ErrorKind) -> bool {
    matches!(kind, ErrorKind::WouldBlock | ErrorKind::Interrupted)
}

/// The reason a session ends for when a read or a write fails
fn io_fault(err: io::Error) -> EndReason {
    EndReason::Io(err.kind().into())
}

/// Sinks that print the result of a request as soon as the session has it, inside a poll
///
/// A program that needs the results elsewhere puts a channel or a shared cell in its sinks instead.
enum Printed {}

impl Completions for Printed {
    type Sink<T: 'static> = Written;
    type Bits = Values;
    type Registers = Values;
}

/// Prints whether the write it names succeeded
struct Written(&'static str);

impl<T> Complete<Result<T, RequestError>> for Written {
    fn complete(self, result: Result<T, RequestError>) {
        match result {
            Ok(_) => println!("{}: done", self.0),
            Err(err) => println!("{}: failed: {err}", self.0),
        }
    }
}

/// Prints the values the read it names returned
struct Values(&'static str);

impl Values {
    fn print<T, I>(self, result: Result<I, RequestError>)
    where
        T: Display,
        I: Iterator<Item = Indexed<T>>,
    {
        match result {
            Ok(values) => {
                println!("{}:", self.0);
                for value in values {
                    println!("  {} = {}", value.index, value.value);
                }
            }
            Err(err) => println!("{}: failed: {err}", self.0),
        }
    }
}

impl Complete<Result<BitIterator<'_>, RequestError>> for Values {
    fn complete(self, result: Result<BitIterator<'_>, RequestError>) {
        self.print(result);
    }
}

impl Complete<Result<RegisterIterator<'_>, RequestError>> for Values {
    fn complete(self, result: Result<RegisterIterator<'_>, RequestError>) {
        self.print(result);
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
