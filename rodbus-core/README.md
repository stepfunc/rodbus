Commercial library by [Step Function I/O](https://stepfunc.io/)

# Modbus core

The sans-I/O Modbus client and server sessions that the [rodbus] crate runs on
[Tokio](https://tokio.rs/). A session frames what it sends, checks what it receives and keeps the
protocol's timers, over TCP or RTU. It does no I/O, reads no clock and spawns nothing, so you can run
it on any runtime: Tokio, an embedded executor, or a blocking loop on bare metal.

Most applications use [rodbus] instead. It runs both roles over TCP, TLS and serial ports, opens and
reopens the connections, and the bindings for C, C++, .NET and Java are built on it. Use this crate
when you need Modbus where rodbus doesn't run, or on I/O of your own. Connecting, listening, TLS,
opening the serial port and retrying are then up to your code.

# How it runs

Make a `Client` or a `Server` for each connection, or each time you open a serial port. Your I/O loop
calls its `poll` with the time, and does the one thing the poll returns:

- **Transmit**: write the bytes it offers, then report that they were written.
- **Input** (server only): handle a request, which calls your `RequestHandler`.
- **Wait**: read into the space it lends until bytes arrive or the deadline passes, then report what
  was read. A client also says here whether it has room for a request. On a serial line, the wait can
  also be for a quiet line, without reading.
- **Close**: the session can't go on, and the fault says why. Close the connection.

This runs a server session on a connection of your own:

```rust
use std::io;

use rodbus_core::driver::{MonotonicTime, Wait};
use rodbus_core::server::{Action, Server, Units};

/// Your connection and your clock
trait Connection {
    fn now(&self) -> MonotonicTime;
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()>;
    /// Returns how many bytes were read, or `None` if the deadline came first
    fn read(
        &mut self,
        space: &mut [u8],
        deadline: Option<MonotonicTime>,
    ) -> io::Result<Option<usize>>;
    fn sleep_until(&mut self, deadline: MonotonicTime);
}

/// Serve `units` until the connection closes or fails, or the client sends something that isn't Modbus
fn serve<C: Connection, U: Units>(connection: &mut C, units: &mut U) -> io::Result<()> {
    let mut server = Server::tcp();
    loop {
        match server.poll(connection.now()) {
            Action::Transmit { tx, .. } => {
                connection.write_all(tx.chunk())?;
                tx.written(connection.now());
            }
            Action::Input { input, .. } => input.handle(units),
            Action::Wait { wait: Wait::Read { mut read, deadline, .. }, .. } => {
                match connection.read(read.space(), deadline)? {
                    // the client closed the connection
                    Some(0) => return Ok(()),
                    Some(count) => read.received(count, connection.now()),
                    None => {}
                }
            }
            Action::Wait { wait: Wait::Until { deadline, .. }, .. } => {
                connection.sleep_until(deadline);
            }
            Action::Close { fault, .. } => return Err(io::Error::other(fault)),
        }
    }
}
```

A client's loop is the same without the input. It hands the client a request with `send` when a wait
has room for one, and the client completes the request inside a later poll, or at once if it can't be sent, through
the sink you made it with. When the session ends, `end` fails the request that has no answer yet.
The [guide to writing the loop][driver] shows a client's.

Two examples each run the whole integration on a blocking TCP socket, using only the standard
library. Start the server, then the client:

- [`examples/blocking_server.rs`][blocking-server]
- [`examples/blocking_client.rs`][blocking-client]

```sh
cargo run -p rodbus-core --example blocking_server
cargo run -p rodbus-core --features std --example blocking_client
```

# Cargo features and targets

The crate is `no_std` and needs a global allocator. A client uses it only while you set it up: to build
a `ReadSet`, and to make the `ReadSetValues` that a poll keeps its values in. After that it allocates
nothing, also when a request fails or times out. A server never allocates. What your own sinks,
handlers and logger do is up to them.

Its Cargo features, none of them on by default:

- **std**: I/O errors from `std::io`, and `RequestHandler::wrap`.
- **tracing**: log through the [tracing](https://crates.io/crates/tracing) crate.
- **log**: log through the [log](https://crates.io/crates/log) crate instead. It has no spans, so
  the records of a request don't carry its transaction id. It can't be enabled with the tracing
  feature, which the rodbus crate enables.

With neither logging feature, nothing is logged.

It builds for targets without atomic compare-and-swap, such as Cortex-M0 and M0+ (thumbv6m), with
the tracing feature off. On those targets a `ReadSet` isn't `Send`.

The minimum supported Rust version is 1.100.

# Security

Written in safe Rust, with sources of panics restricted by lints, and client and server sessions,
from the bytes they receive to the bytes they send, proven panic-free at link time. See the
[security page](https://docs.stepfunc.io/rodbus/2.0.0-M1/guide/docs/security) of the guide for what is
enforced and proven, and what isn't covered.

# Where to start

- [`client`][client] has the `Client`, its requests, and the `Completions` that take their results.
- [`server`][server] has the `Server`, the `Units` it serves and the `RequestHandler` of each.
- [`driver`][driver] is the guide to writing your I/O loop, and has what the loop and a session pass
  between them.
- [`app`][app] has what both roles share: addresses, values, exceptions and errors.
- [`decode`][decode] sets how much of what is sent and received is logged.

[rodbus]: https://docs.rs/rodbus
[blocking-server]: https://github.com/stepfunc/rodbus/blob/main/rodbus-core/examples/blocking_server.rs
[blocking-client]: https://github.com/stepfunc/rodbus/blob/main/rodbus-core/examples/blocking_client.rs
[client]: https://docs.rs/rodbus-core/latest/rodbus_core/client/
[server]: https://docs.rs/rodbus-core/latest/rodbus_core/server/
[driver]: https://docs.rs/rodbus-core/latest/rodbus_core/driver/
[app]: https://docs.rs/rodbus-core/latest/rodbus_core/app/
[decode]: https://docs.rs/rodbus-core/latest/rodbus_core/decode/

# License

This crate is made available under a non-commercial / non-production license.
Refer to [`LICENSE.txt`](https://raw.githubusercontent.com/stepfunc/rodbus/main/LICENSE.txt) for the terms
of this non-commercial license.

This software is publicly available, but is not "open source".
__You must purchase a commercial license to use this software for profit.__

Please inquire about commercial licensing on our website:

[https://stepfunc.io/contact/](https://stepfunc.io/contact/)

### AI-assisted development

Subject to the applicable license, AI assistants are welcome for evaluating, integrating, debugging,
and testing this library and for authorized maintenance. Section 2.6 prohibits using the library,
its source, documentation, tests, binaries, or derived materials to design, develop, specify, test,
validate, or improve any other implementation of a protocol it implements, including through
requirement extraction or use as a reference, oracle, or test peer. This applies regardless of
commercial, open-source, private, or competitive status, subject to the exceptions in the agreement.
The license does not permit redistributing the software, including sending it to an AI service for
any of those purposes. Text and data mining rights, including for AI training, are reserved subject
to the permissions and exceptions stated in Section 3.3. This summary does not amend the license.
The `LICENSE.txt` included with each release governs that release; the latest versions are
[`LICENSE.txt`](https://github.com/stepfunc/rodbus/blob/main/LICENSE.txt) and
[`AGENTS.md`](https://github.com/stepfunc/rodbus/blob/main/AGENTS.md).
